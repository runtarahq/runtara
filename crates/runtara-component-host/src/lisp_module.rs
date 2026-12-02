// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runs a workflow compiled by the Runtara Lisp compiler.
//!
//! Such a workflow is a plain wasm core module, not a component. It exports
//! `memory`, `alloc` and `run`, and imports plain functions:
//!
//! - what its runtime module's plug needs (`runtara-lisp-module`): the run's
//!   checkpoints and a sink for step events;
//! - one function for each effect it calls, and where calls may overlap a
//!   function that starts each, with `wait` and `take`.
//!
//! This module satisfies those imports. A checkpoint is the run's
//! and an effect is answered by a [`ModuleHost`], which is where an agent
//! call, a delay or a wait becomes the host's own calls. The
//! module is told nothing else: it has no WASI, no network and no clock but
//! the effect declared as one.
//!
//! The module carries its description (its steps, effect sites and imports)
//! in a custom section, [`DESCRIPTION_SECTION`], which the compile step
//! writes. Not yet stable: it follows the compiler's interface, which is not
//! frozen.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use wasmtime::{Caller, Engine, Extern, Linker, Memory, Module, Store};

use crate::lifecycle::{SignalWait, WorkflowErrorInfo, WorkflowWake};
use crate::workflow::{InvokeExit, InvokeRunResult};

/// The runner's own errors are wasmtime's, which its imports must give.
type WResult<T> = wasmtime::Result<T>;

/// `context`, for wasmtime's error type.
trait WContext<T> {
    fn wcontext(self, what: &'static str) -> WResult<T>;
}

impl<T, E: std::fmt::Display> WContext<T> for std::result::Result<T, E> {
    fn wcontext(self, what: &'static str) -> WResult<T> {
        self.map_err(|error| wasmtime::format_err!("{what}: {error}"))
    }
}

impl<T> WContext<T> for Option<T> {
    fn wcontext(self, what: &'static str) -> WResult<T> {
        self.ok_or_else(|| wasmtime::format_err!("{what}"))
    }
}

/// The custom section a compiled module carries its description in, as JSON:
/// what `runtara_compiler::workflow::Description::to_json` gives.
pub const DESCRIPTION_SECTION: &str = "runtara.lisp_module.description";

/// The module the runtime module's own imports are in.
pub const HOST_MODULE: &str = "runtara_host";

/// What an import is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportRole {
    /// One of the runtime module's plug.
    Plug,
    /// Call an effect and wait for its answer.
    Call,
    /// Start a call of an effect; the answer is taken later.
    Start,
    /// Wait for calls that were started.
    Wait,
    /// Take the answer of a call that was started.
    Take,
}

/// One function a compiled module imports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleImport {
    pub module: String,
    pub name: String,
    pub role: ImportRole,
    /// The effect a call or a start import reaches.
    pub effect: Option<String>,
}

/// A step: a group of a compiled module that has an id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleStep {
    pub step_id: String,
    pub kind: String,
    pub name: Option<String>,
    /// For each entry of the step's path, outermost first, the id of the step
    /// whose loop, mapping form or parallel bodies count it; `None` where no
    /// step is around that form.
    pub path: Vec<Option<String>>,
    /// The place, among the module's steps, of the step this one is directly
    /// inside; `None` for a step no other is around, and for a description
    /// written before a step said.
    pub parent: Option<u32>,
}

/// What stands in a [`RetriedRecords`] key for the pass a checkpoint was
/// recorded on (`runtara_core::persistence::RETRY_RECORD_PASS`).
pub const RECORD_PASS: &str = "{path}";

/// What a run compiled to a module recorded of one place, for a retry from a
/// step to clear: the checkpoints under a prefix, and for each of them what
/// the same pass recorded elsewhere, under a key in which [`RECORD_PASS`]
/// stands for the pass (`runtara_core::persistence::RetryRecordTarget`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetriedRecords {
    pub checkpoint_prefix: String,
    /// The key of the state write a `set-state` made.
    pub state_key: Option<String>,
    /// The signal id of the request a wait for a signal made.
    pub signal_id: Option<String>,
    /// The key of the wait a wait for other runs made.
    pub wait_key: Option<String>,
}

/// The first of the steps a retry from the step at `from` runs again: the
/// outermost step around it. A step's recorded outcome stands for those of
/// the steps inside it, so a step is run again only with every step around
/// it; and the steps are listed in the program's order, a step before those
/// inside it, so everything from that outermost step on is at or after the
/// step in the program. It is the rule of the way in use, which clears a
/// step's whole root step and every root step after it.
pub fn first_retried_step(parents: &[Option<u32>], from: usize) -> usize {
    let mut first = from;
    // A parent is earlier in the list; anything else is no parent.
    while let Some(parent) = parents
        .get(first)
        .copied()
        .flatten()
        .map(|parent| parent as usize)
        .filter(|parent| *parent < first)
    {
        first = parent;
    }
    first
}

/// What a run recorded of the steps from `first` on, each by its place among
/// the module's steps: `step_ids` names every step, and `sites` every effect
/// site by its effect and the step it is in. `instance_id` is the run's.
///
/// The keys are those `runtara-lisp-component` writes: the durable plug's
/// `g/<step>` and `e/<site>`, the runtime module's own `lisp/delay/<site>`,
/// `lisp/wait/<site>`, `lisp/deadline/<site>` and `lisp/state/<step>`, and the canonical keys it gives the state service,
/// the input service and the wait service (its `state_key` and `wait_key`).
/// A site in no step is not cleared: nothing says where in the program it is.
pub fn retried_records(
    step_ids: &[String],
    sites: &[(String, Option<u32>)],
    first: usize,
    instance_id: &str,
) -> Vec<RetriedRecords> {
    let prefix = crate::run_state_host::DURABLE_KEY_V2_PREFIX;
    let text = |text: &str| Value::String(text.to_string()).to_string();
    let mut records: Vec<RetriedRecords> = (first..step_ids.len())
        .map(|step| RetriedRecords {
            checkpoint_prefix: format!("g/{step}"),
            ..Default::default()
        })
        .collect();
    // The state of a child workflow run in place, which is kept by the step
    // that runs the child: run again, the child begins with none.
    records.extend((first..step_ids.len()).map(|step| RetriedRecords {
        checkpoint_prefix: format!("lisp/state/{step}"),
        ..Default::default()
    }));
    for (site, (effect, step)) in sites.iter().enumerate() {
        let Some(step_id) = step
            .map(|step| step as usize)
            .filter(|step| *step >= first)
            .and_then(|step| step_ids.get(step))
        else {
            continue;
        };
        let step_id = text(step_id);
        let mut outcome = RetriedRecords {
            checkpoint_prefix: format!("e/{site}"),
            ..Default::default()
        };
        match effect.as_str() {
            "runtara.core/set-state" => {
                outcome.state_key = Some(format!(
                    r#"{prefix}["state","",[],[{RECORD_PASS}],[[],{step_id}]]"#
                ));
            }
            "runtara.core/delay" => records.push(RetriedRecords {
                checkpoint_prefix: format!("lisp/delay/{site}"),
                ..Default::default()
            }),
            "runtara.core/wait-for-signal" | "runtara.core/wait-request" => {
                records.push(RetriedRecords {
                    checkpoint_prefix: format!("lisp/wait/{site}"),
                    signal_id: Some(format!(
                        r#"{prefix}["wait","",[],[{RECORD_PASS}],[[],{step_id},{}]]"#,
                        text(instance_id)
                    )),
                    ..Default::default()
                });
            }
            "runtara.core/wait-for-instances" => records.push(RetriedRecords {
                checkpoint_prefix: format!("lisp/wait/{site}"),
                wait_key: Some(format!(
                    r#"{prefix}["wait-instances","",[],[{RECORD_PASS}],[[],{step_id}]]"#
                )),
                ..Default::default()
            }),
            // An agent's call: where one that suspended keeps when its
            // time is up, and where a call of a workflow published as an
            // agent keeps which child run it started, with the wait it
            // registered on that child. With the record gone, the call
            // starts another child.
            agent if !agent.starts_with("runtara.core/") => records.push(RetriedRecords {
                checkpoint_prefix: format!("lisp/deadline/{site}"),
                wait_key: Some(format!(
                    r#"{prefix}["agent","",[],[{RECORD_PASS}],[[],{step_id}]]"#
                )),
                ..Default::default()
            }),
            _ => {}
        }
        records.push(outcome);
    }
    records
}

/// The id of the pass a step is in: `sc_<step>_<index>` for each entry of its
/// path, outermost first, where `<step>` is the step that counts the entry
/// (`run` where none does). `None` at the root. It is what the way in use
/// calls a scope: a step's start and end are paired within one, and the
/// server finds the step's loops in it. The runtime module of a component
/// makes the same (`runtara-lisp-component`).
pub fn scope_id(counted_in: &[Option<String>], path: &[u32]) -> Option<String> {
    if path.is_empty() {
        return None;
    }
    let mut scope = String::from("sc");
    for (depth, index) in path.iter().enumerate() {
        let step = counted_in
            .get(depth)
            .and_then(|step| step.as_deref())
            .unwrap_or("run");
        scope.push_str(&format!("_{step}_{index}"));
    }
    Some(scope)
}

impl ModuleStep {
    /// The pass the step is in at `path` and the pass around that one, as an
    /// event names them. A call inside the step may be deeper than the step
    /// (an attempt of a retried call), and that is no pass of the step's.
    pub fn scopes(&self, path: &[u32]) -> (Option<String>, Option<String>) {
        let path = &path[..path.len().min(self.path.len())];
        let parent = &path[..path.len().saturating_sub(1)];
        (scope_id(&self.path, path), scope_id(&self.path, parent))
    }
}

/// An effect site: one place in a workflow where an effect is called.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleSite {
    pub effect: String,
    /// The step the call is in: an index into [`ModuleDescription::steps`].
    pub step: Option<u32>,
}

/// What a compiled module says of itself.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModuleDescription {
    pub steps: Vec<ModuleStep>,
    pub sites: Vec<ModuleSite>,
    pub imports: Vec<ModuleImport>,
    pub has_plug: bool,
    pub fingerprint: String,
}

impl ModuleDescription {
    /// The steps of a description, from the JSON the compiler gives: all a
    /// reader needs who runs nothing.
    pub fn steps_of(value: &Value) -> Result<Vec<ModuleStep>> {
        let listed = value["steps"]
            .as_array()
            .context("the description has no `steps`")?;
        let text = |step: &Value, key: &str| -> Result<String> {
            step[key]
                .as_str()
                .map(str::to_string)
                .with_context(|| format!("a step of the description has no `{key}`"))
        };
        let mut steps = Vec::with_capacity(listed.len());
        for step in listed {
            // Each entry of a step's path names the step that counts it by
            // its place in this list.
            let path = step["path"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|counted_in| {
                    counted_in
                        .as_u64()
                        .and_then(|at| listed.get(at as usize))
                        .and_then(|step| step["stepId"].as_str())
                        .map(str::to_string)
                })
                .collect();
            steps.push(ModuleStep {
                step_id: text(step, "stepId")?,
                kind: text(step, "kind")?,
                name: step["name"].as_str().map(str::to_string),
                path,
                parent: step["parent"].as_u64().map(|parent| parent as u32),
            });
        }
        Ok(steps)
    }

    /// Read a description from the JSON the compiler gives.
    pub fn from_json(value: &Value) -> Result<Self> {
        let text = |value: &Value, key: &str| -> Result<String> {
            value[key]
                .as_str()
                .map(str::to_string)
                .with_context(|| format!("the description has no `{key}`"))
        };
        let list = |key: &str| -> Result<&Vec<Value>> {
            value[key]
                .as_array()
                .with_context(|| format!("the description has no `{key}`"))
        };
        let steps = Self::steps_of(value)?;
        let mut sites = Vec::new();
        for site in list("sites")? {
            sites.push(ModuleSite {
                effect: text(site, "effect")?,
                step: site["group"].as_u64().map(|g| g as u32),
            });
        }
        let mut imports = Vec::new();
        for import in list("imports")? {
            let role = match import["role"].as_str() {
                Some("plug") => ImportRole::Plug,
                Some("call") => ImportRole::Call,
                Some("start") => ImportRole::Start,
                Some("wait") => ImportRole::Wait,
                Some("take") => ImportRole::Take,
                other => bail!("an import of the description has the role {other:?}"),
            };
            imports.push(ModuleImport {
                module: text(import, "module")?,
                name: text(import, "name")?,
                role,
                effect: import["effect"].as_str().map(str::to_string),
            });
        }
        Ok(Self {
            steps,
            sites,
            imports,
            has_plug: value["hasPlug"].as_bool().unwrap_or(false),
            fingerprint: value["fingerprint"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        })
    }

    /// The description a compiled module carries, or `None` for a module
    /// that carries none: it is then no workflow of this kind.
    pub fn of_module(bytes: &[u8]) -> Result<Option<Self>> {
        for payload in wasmparser::Parser::new(0).parse_all(bytes) {
            if let wasmparser::Payload::CustomSection(section) = payload?
                && section.name() == DESCRIPTION_SECTION
            {
                let value: Value = serde_json::from_slice(section.data())
                    .context("a module's description is not JSON")?;
                return Self::from_json(&value).map(Some);
            }
        }
        Ok(None)
    }
}

/// Whether `bytes` is a workflow compiled by the Runtara Lisp compiler: a
/// core module that carries a description.
pub fn is_lisp_module(bytes: &[u8]) -> bool {
    wasmparser::Parser::is_core_wasm(bytes)
        && matches!(ModuleDescription::of_module(bytes), Ok(Some(_)))
}

/// A call of an effect, as the host is asked to answer it.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectCall {
    /// The effect's name, `namespace/member`.
    pub effect: String,
    /// Which place in the workflow the call is at.
    pub site: u32,
    /// The iteration of every loop around the call, outermost first.
    pub path: Vec<u32>,
    /// The step the call is in.
    pub step: Option<ModuleStep>,
    /// The effect's inputs.
    pub input: Value,
    /// The call's options, as the workflow wrote them.
    pub options: Value,
    /// The deadline the call is under, in milliseconds since the epoch.
    pub expiry: Option<i64>,
}

impl EffectCall {
    /// A key for what the host keeps of this call across launches: the same
    /// for the same place on the same pass, and for no other.
    pub fn key(&self, what: &str) -> String {
        let path: Vec<String> = self.path.iter().map(u32::to_string).collect();
        format!("lisp/{what}/{}/{}", self.site, path.join("."))
    }
}

/// What an effect gave.
#[derive(Debug, Clone, PartialEq)]
pub enum EffectAnswer {
    Value(Value),
    /// An error: by convention an object with `code`, `message`, `category`
    /// and `severity`.
    Error(Value),
    /// No answer in this launch: the run is to suspend until one of these.
    NotYet(Vec<WorkflowWake>),
}

/// What a compiled workflow is given by its host: its effects answered, its
/// checkpoints kept, its steps reported.
#[async_trait::async_trait]
pub trait ModuleHost: Send + Sync {
    /// Answer a call of an effect.
    async fn call(&self, call: EffectCall) -> EffectAnswer;

    /// A recorded outcome of the run, by the key the module's plug chose.
    async fn checkpoint_get(&self, key: &str) -> Result<Option<Vec<u8>>, String>;

    /// Record an outcome of the run. A key is written once.
    async fn checkpoint_put(&self, key: &str, value: Vec<u8>) -> Result<(), String>;

    /// A step started, finished, failed or was replayed.
    async fn step_event(&self, event: StepEvent) -> Result<(), String>;
}

/// What the module's plug says of a step.
#[derive(Debug, Clone, PartialEq)]
pub struct StepEvent {
    pub what: StepEventKind,
    pub step: ModuleStep,
    /// The iteration of every loop around the step, outermost first.
    pub path: Vec<u32>,
    /// What the step gave, when it ended: its value, or its error.
    pub outcome: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepEventKind {
    Started,
    /// Not run in this launch: its recorded outcome was used.
    Replayed,
    Finished,
    Failed,
}

/// How a wake crosses the module, which only carries it: the run gives it
/// back when it ends suspended.
fn wake_to_json(wake: &WorkflowWake) -> Value {
    match wake {
        WorkflowWake::At(at) => json!({"at": at}),
        WorkflowWake::OnSignal(signal) => json!({"onSignal": {
            "checkpointId": signal.checkpoint_id,
            "deadline": signal.deadline_ms,
        }}),
        WorkflowWake::OnResume => json!({"onResume": true}),
        WorkflowWake::Instances(id) => json!({"instances": id}),
    }
}

fn wake_from_json(value: &Value) -> Option<WorkflowWake> {
    if let Some(at) = value["at"].as_u64() {
        return Some(WorkflowWake::At(at));
    }
    if let Some(signal) = value.get("onSignal") {
        return Some(WorkflowWake::OnSignal(SignalWait {
            checkpoint_id: signal["checkpointId"].as_str()?.to_string(),
            deadline_ms: signal["deadline"].as_u64(),
        }));
    }
    if value["onResume"].as_bool() == Some(true) {
        return Some(WorkflowWake::OnResume);
    }
    value["instances"]
        .as_str()
        .map(|id| WorkflowWake::Instances(id.to_string()))
}

/// The wakes a suspended run named: every one, without repeats.
fn wakes_of(value: &Value) -> Vec<WorkflowWake> {
    fn collect(value: &Value, wakes: &mut Vec<WorkflowWake>) {
        match value {
            Value::Array(items) => items.iter().for_each(|item| collect(item, wakes)),
            other => {
                if let Some(wake) = wake_from_json(other)
                    && !wakes.contains(&wake)
                {
                    wakes.push(wake);
                }
            }
        }
    }
    let mut wakes = Vec::new();
    collect(value, &mut wakes);
    wakes
}

/// A run's error as the host records one, from the error value a workflow
/// ended with.
fn error_info(error: &Value) -> WorkflowErrorInfo {
    let text = |key: &str, default: &str| {
        error[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(default)
            .to_string()
    };
    WorkflowErrorInfo {
        code: text("code", "WORKFLOW_ERROR"),
        message: match error {
            Value::String(message) => message.clone(),
            _ => text("message", "the workflow failed"),
        },
        category: text("category", "unknown"),
        severity: text("severity", "error"),
        retryable: error["retryable"].as_bool().unwrap_or(false),
        retry_after_ms: error["retryAfterMs"].as_u64(),
        attributes: error
            .get("attributes")
            .filter(|a| !a.is_null())
            .map(Value::to_string),
        details: Some(error.to_string()),
    }
}

/// What a run's store holds.
struct RunState {
    host: Arc<dyn ModuleHost>,
    description: Arc<ModuleDescription>,
    /// Calls that were started and not yet taken, by ticket.
    started: HashMap<u32, Started>,
    next_ticket: u32,
    /// Why the run cannot go on, from an import that could not do its work.
    /// The import traps, and this is the reason reported.
    fault: Option<String>,
    limits: wasmtime::StoreLimits,
}

enum Started {
    Running(tokio::task::JoinHandle<EffectAnswer>),
    Answered(EffectAnswer),
}

fn memory_of(caller: &mut Caller<'_, RunState>) -> WResult<Memory> {
    match caller.get_export("memory") {
        Some(Extern::Memory(memory)) => Ok(memory),
        _ => wasmtime::bail!("the module exports no memory"),
    }
}

fn read(caller: &mut Caller<'_, RunState>, at: i32, len: i32) -> WResult<Vec<u8>> {
    let memory = memory_of(caller)?;
    let mut bytes = vec![0; len as u32 as usize];
    memory
        .read(&*caller, at as u32 as usize, &mut bytes)
        .wcontext("the module passed bytes outside its memory")?;
    Ok(bytes)
}

fn read_path(caller: &mut Caller<'_, RunState>, at: i32, len: i32) -> WResult<Vec<u32>> {
    let bytes = read(caller, at, len.saturating_mul(4))?;
    Ok(bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| u32::from_le_bytes(*chunk))
        .collect())
}

/// Write `bytes` into memory the module allocates, and their address and
/// length at `out`.
async fn give(caller: &mut Caller<'_, RunState>, bytes: &[u8], out: i32) -> WResult<()> {
    let alloc = match caller.get_export("alloc") {
        Some(Extern::Func(alloc)) => alloc.typed::<i32, i32>(&*caller)?,
        _ => wasmtime::bail!("the module exports no `alloc`"),
    };
    let at = alloc.call_async(&mut *caller, bytes.len() as i32).await?;
    let memory = memory_of(caller)?;
    memory.write(&mut *caller, at as u32 as usize, bytes)?;
    let mut pair = [0; 8];
    pair[..4].copy_from_slice(&at.to_le_bytes());
    pair[4..].copy_from_slice(&(bytes.len() as i32).to_le_bytes());
    memory.write(&mut *caller, out as u32 as usize, &pair)?;
    Ok(())
}

/// Hand an answer to the module: its bytes at `out`, and its status.
async fn answered(
    caller: &mut Caller<'_, RunState>,
    answer: EffectAnswer,
    out: i32,
) -> WResult<i32> {
    let (status, value) = match answer {
        EffectAnswer::Value(value) => (0, value),
        EffectAnswer::Error(error) => (1, error),
        EffectAnswer::NotYet(wakes) => (2, Value::Array(wakes.iter().map(wake_to_json).collect())),
    };
    give(caller, value.to_string().as_bytes(), out).await?;
    Ok(status)
}

/// The call an effect import was made with.
fn effect_call(
    caller: &mut Caller<'_, RunState>,
    effect: &str,
    (site, path, path_len, args, args_len, expiry): (i32, i32, i32, i32, i32, i64),
) -> WResult<EffectCall> {
    let path = read_path(caller, path, path_len)?;
    let arguments: Value = serde_json::from_slice(&read(caller, args, args_len)?)
        .wcontext("an effect's arguments are not JSON")?;
    let description = &caller.data().description;
    let step = description
        .sites
        .get(site as usize)
        .and_then(|site| site.step)
        .and_then(|step| description.steps.get(step as usize))
        .cloned();
    Ok(EffectCall {
        effect: effect.to_string(),
        site: site as u32,
        path,
        step,
        input: arguments.get("input").cloned().unwrap_or(Value::Null),
        options: arguments.get("options").cloned().unwrap_or(Value::Null),
        // Under no deadline the module passes -1.
        expiry: (expiry >= 0).then_some(expiry),
    })
}

/// Record why an import could not do its work, and trap.
fn fault<T>(caller: &mut Caller<'_, RunState>, error: impl std::fmt::Display) -> WResult<T> {
    let reason = error.to_string();
    caller.data_mut().fault.get_or_insert(reason.clone());
    Err(wasmtime::format_err!("{reason}"))
}

/// A step event as the plug wrote it.
fn step_event(
    description: &ModuleDescription,
    event: &[u8],
) -> std::result::Result<StepEvent, String> {
    let event: Value = serde_json::from_slice(event).map_err(|e| e.to_string())?;
    let step = event["group"]
        .as_u64()
        .and_then(|group| description.steps.get(group as usize))
        .cloned()
        .ok_or_else(|| format!("a step event names no step: {event}"))?;
    Ok(StepEvent {
        what: match event["event"].as_str() {
            Some("started") => StepEventKind::Started,
            Some("replayed") => StepEventKind::Replayed,
            Some("finished") => StepEventKind::Finished,
            Some("failed") => StepEventKind::Failed,
            other => return Err(format!("a step event of the kind {other:?}")),
        },
        step,
        path: event["path"]
            .as_array()
            .map(|path| {
                path.iter()
                    .filter_map(|index| index.as_u64().map(|index| index as u32))
                    .collect()
            })
            .unwrap_or_default(),
        outcome: event.get("outcome").cloned(),
    })
}

fn link(linker: &mut Linker<RunState>, description: &ModuleDescription) -> WResult<()> {
    for import in &description.imports {
        let (module, name) = (import.module.as_str(), import.name.as_str());
        match import.role {
            ImportRole::Plug if name == "checkpoint_get" => {
                linker.func_wrap_async(
                    module,
                    name,
                    |mut caller: Caller<'_, RunState>, (key, key_len, out): (i32, i32, i32)| {
                        Box::new(async move {
                            let key = String::from_utf8_lossy(&read(&mut caller, key, key_len)?)
                                .into_owned();
                            let host = Arc::clone(&caller.data().host);
                            match host.checkpoint_get(&key).await {
                                Ok(Some(value)) => {
                                    give(&mut caller, &value, out).await?;
                                    Ok(1)
                                }
                                Ok(None) => Ok(0),
                                Err(error) => fault(&mut caller, error),
                            }
                        })
                    },
                )?;
            }
            ImportRole::Plug if name == "checkpoint_put" => {
                linker.func_wrap_async(
                    module,
                    name,
                    |mut caller: Caller<'_, RunState>,
                     (key, key_len, value, value_len): (i32, i32, i32, i32)| {
                        Box::new(async move {
                            let key = String::from_utf8_lossy(&read(&mut caller, key, key_len)?)
                                .into_owned();
                            let value = read(&mut caller, value, value_len)?;
                            let host = Arc::clone(&caller.data().host);
                            match host.checkpoint_put(&key, value).await {
                                Ok(()) => Ok(()),
                                Err(error) => fault(&mut caller, error),
                            }
                        })
                    },
                )?;
            }
            ImportRole::Plug if name == "step_event" => {
                linker.func_wrap_async(
                    module,
                    name,
                    |mut caller: Caller<'_, RunState>, (event, event_len): (i32, i32)| {
                        Box::new(async move {
                            let event = read(&mut caller, event, event_len)?;
                            let host = Arc::clone(&caller.data().host);
                            let reported = match step_event(&caller.data().description, &event) {
                                Ok(event) => host.step_event(event).await,
                                Err(error) => Err(error),
                            };
                            match reported {
                                Ok(()) => Ok(()),
                                Err(error) => fault(&mut caller, error),
                            }
                        })
                    },
                )?;
            }
            ImportRole::Plug => wasmtime::bail!(
                "the module's plug imports `{module}.{name}`, which this host does not have"
            ),
            ImportRole::Call => {
                let effect = import
                    .effect
                    .clone()
                    .wcontext("a call import names no effect")?;
                linker.func_wrap_async(
                    module,
                    name,
                    move |mut caller: Caller<'_, RunState>,
                          (site, path, path_len, args, args_len, expiry, out): (
                        i32,
                        i32,
                        i32,
                        i32,
                        i32,
                        i64,
                        i32,
                    )| {
                        let effect = effect.clone();
                        Box::new(async move {
                            let call = effect_call(
                                &mut caller,
                                &effect,
                                (site, path, path_len, args, args_len, expiry),
                            )?;
                            let effects = Arc::clone(&caller.data().host);
                            let answer = effects.call(call).await;
                            answered(&mut caller, answer, out).await
                        })
                    },
                )?;
            }
            ImportRole::Start => {
                let effect = import
                    .effect
                    .clone()
                    .wcontext("a start import names no effect")?;
                linker.func_wrap(
                    module,
                    name,
                    move |mut caller: Caller<'_, RunState>,
                          site: i32,
                          path: i32,
                          path_len: i32,
                          args: i32,
                          args_len: i32,
                          expiry: i64|
                          -> WResult<i32> {
                        let call = effect_call(
                            &mut caller,
                            &effect,
                            (site, path, path_len, args, args_len, expiry),
                        )?;
                        let effects = Arc::clone(&caller.data().host);
                        let task = tokio::spawn(async move { effects.call(call).await });
                        let state = caller.data_mut();
                        state.next_ticket += 1;
                        let ticket = state.next_ticket;
                        state.started.insert(ticket, Started::Running(task));
                        Ok(ticket as i32)
                    },
                )?;
            }
            ImportRole::Wait => {
                linker.func_wrap_async(
                    module,
                    name,
                    |mut caller: Caller<'_, RunState>, (tickets, count): (i32, i32)| {
                        Box::new(async move {
                            for ticket in read_path(&mut caller, tickets, count)? {
                                let Some(Started::Running(task)) =
                                    caller.data_mut().started.remove(&ticket)
                                else {
                                    continue;
                                };
                                let answer = match task.await {
                                    Ok(answer) => answer,
                                    Err(error) => return fault(&mut caller, error),
                                };
                                caller
                                    .data_mut()
                                    .started
                                    .insert(ticket, Started::Answered(answer));
                            }
                            Ok(())
                        })
                    },
                )?;
            }
            ImportRole::Take => {
                linker.func_wrap_async(
                    module,
                    name,
                    |mut caller: Caller<'_, RunState>, (ticket, out): (i32, i32)| {
                        Box::new(async move {
                            let answer = match caller.data_mut().started.remove(&(ticket as u32)) {
                                Some(Started::Answered(answer)) => answer,
                                Some(Started::Running(task)) => match task.await {
                                    Ok(answer) => answer,
                                    Err(error) => return fault(&mut caller, error),
                                },
                                None => {
                                    return fault(
                                        &mut caller,
                                        "the module took a ticket it was not given",
                                    );
                                }
                            };
                            answered(&mut caller, answer, out).await
                        })
                    },
                )?;
            }
        }
    }
    Ok(())
}

/// A compiled workflow, ready to run: compiled by wasmtime once.
#[derive(Clone)]
pub struct PreparedLispModule {
    module: Module,
    description: Arc<ModuleDescription>,
}

impl PreparedLispModule {
    pub fn description(&self) -> &ModuleDescription {
        &self.description
    }
}

/// What one run is given.
pub struct LispModuleRun {
    pub host: Arc<dyn ModuleHost>,
    /// The run's input: `{"data": ..., "variables": ...}`.
    pub input: Vec<u8>,
    pub timeout: Duration,
    /// The most linear memory the module may have, in bytes.
    pub memory_max_bytes: usize,
}

/// Runs workflows compiled by the Runtara Lisp compiler.
#[derive(Clone)]
pub struct LispModuleExecutor {
    engine: Arc<Engine>,
}

impl LispModuleExecutor {
    pub fn new(engine: Arc<Engine>) -> Self {
        Self { engine }
    }

    /// Compile a module for this machine. Its description is the one it
    /// carries.
    pub fn prepare(&self, bytes: &[u8]) -> Result<PreparedLispModule> {
        let description = ModuleDescription::of_module(bytes)?
            .context("the module carries no description: it is not a compiled Lisp workflow")?;
        Ok(PreparedLispModule {
            module: Module::new(&self.engine, bytes).map_err(anyhow::Error::from)?,
            description: Arc::new(description),
        })
    }

    /// Run a workflow once, in an instance of its own. A suspended run is
    /// resumed by running it again over the same checkpoints.
    pub async fn execute(
        &self,
        prepared: &PreparedLispModule,
        run: LispModuleRun,
    ) -> InvokeRunResult {
        let started = Instant::now();
        let timeout = run.timeout;
        let mut peak = 0;
        let exit = match tokio::time::timeout(timeout, self.run(prepared, run, &mut peak)).await {
            Ok(Ok(exit)) => exit,
            Ok(Err(error)) => InvokeExit::Trapped {
                reason: format!("{error:#}"),
            },
            Err(_) => InvokeExit::Timeout,
        };
        InvokeRunResult {
            exit,
            memory_peak_bytes: peak,
            duration: started.elapsed(),
            instance_waits: Vec::new(),
        }
    }

    async fn run(
        &self,
        prepared: &PreparedLispModule,
        run: LispModuleRun,
        peak: &mut u64,
    ) -> WResult<InvokeExit> {
        let mut linker: Linker<RunState> = Linker::new(&self.engine);
        link(&mut linker, &prepared.description)?;
        let mut store = Store::new(
            &self.engine,
            RunState {
                host: run.host,
                description: Arc::clone(&prepared.description),
                started: HashMap::new(),
                next_ticket: 0,
                fault: None,
                limits: wasmtime::StoreLimitsBuilder::new()
                    .memory_size(run.memory_max_bytes)
                    .build(),
            },
        );
        store.limiter(|state| &mut state.limits);
        // Give way to the executor at every epoch tick, so a workflow that
        // never calls out can still be timed out.
        store.epoch_deadline_async_yield_and_update(1);
        let outcome = Self::entry(&mut store, &linker, &prepared.module, &run.input).await;
        // Calls a failed parallel form started and never took.
        for (_, started) in store.data_mut().started.drain() {
            if let Started::Running(task) = started {
                task.abort();
            }
        }
        match outcome {
            Ok((exit, memory)) => {
                *peak = memory;
                Ok(exit)
            }
            Err(error) => match store.data_mut().fault.take() {
                Some(reason) => Ok(InvokeExit::Trapped { reason }),
                None => Err(error),
            },
        }
    }

    async fn entry(
        store: &mut Store<RunState>,
        linker: &Linker<RunState>,
        module: &Module,
        input: &[u8],
    ) -> WResult<(InvokeExit, u64)> {
        let instance = linker.instantiate_async(&mut *store, module).await?;
        let memory = instance
            .get_memory(&mut *store, "memory")
            .wcontext("the module exports no memory")?;
        let alloc = instance.get_typed_func::<i32, i32>(&mut *store, "alloc")?;
        let at = alloc.call_async(&mut *store, input.len() as i32).await?;
        memory.write(&mut *store, at as u32 as usize, input)?;
        let entry = instance.get_typed_func::<(i32, i32), i32>(&mut *store, "run")?;
        let record = entry
            .call_async(&mut *store, (at, input.len() as i32))
            .await? as u32 as usize;
        let mut words = [0; 12];
        memory.read(&*store, record, &mut words)?;
        let word = |i: usize| {
            u32::from_le_bytes(words[i * 4..i * 4 + 4].try_into().expect("four bytes")) as usize
        };
        let (status, ptr, len) = (word(0), word(1), word(2));
        let mut text = vec![0; len];
        memory.read(&*store, ptr, &mut text)?;
        let size = memory.data_size(&*store) as u64;
        let exit = match status {
            1 => InvokeExit::Completed(text),
            0 => {
                let error: Value = serde_json::from_slice(&text)
                    .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&text).into()));
                InvokeExit::Failed(error_info(&error))
            }
            2 => {
                let wakes: Value = serde_json::from_slice(&text)
                    .wcontext("a suspended run's wakes are not JSON")?;
                InvokeExit::Suspended(wakes_of(&wakes))
            }
            other => wasmtime::bail!("`run` gave the status {other}"),
        };
        Ok((exit, size))
    }
}

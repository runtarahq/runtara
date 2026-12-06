// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The host of a dry run.
//!
//! A dry run runs a workflow compiled as deploy compiles it, with each agent
//! it does not keep real replaced by the mock agent (`runtara-dry-run-mock`).
//! The mock agent asks `runtara:dry-run/mocks.answer` for every call; the
//! dry-run host links that import ([`add_mocks_to_linker`]) and forwards each
//! call to the workflow API (`POST /v1/dry-run/answer`), where the run's
//! [`DryRunHost`] answers it. On an executor the run's process forwards the
//! same request over its socket, so the mocks never leave this process.
//!
//! [`DryRunHost`] is the run's runtime: it keeps nothing past the run (its
//! checkpoints and state are in memory), answers each agent call from the
//! mock table under the effect key of the step making it, answers signals
//! and actions from the same table, makes every wait end at once on a
//! virtual clock that starts at [`DryRunSetup::clock_ms`], and records what
//! happened in a trace.
//!
//! # Effect keys
//!
//! The key of an effect is the runtime step id the lowering gave the step
//! making it, as its step events carry it; inside an embedded child it is
//! `<child-workflow-id>/<step-id>` (nested children join theirs with `/`). A
//! dry-run build always emits step events and runs Split bodies one item at
//! a time, so the step that started last is the one calling.

pub mod schema;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use runtara_workflow_api::ErrorInfo;
use runtara_workflow_api::dry_run::{Answer, AnswerRequest};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::runtime_host::{
    CallWithNoRun, RuntimeCheckpointResult, RuntimeHost, RuntimeInputState, RuntimeSignalInfo,
};

/// How a dry run answers an effect the mock table has no entry for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnmockedMode {
    /// Fail the run at that effect.
    #[default]
    Error,
    /// Answer with the capability's example output, or a value made from its
    /// output schema (a signal's from its response schema), and record it.
    Synthesize,
    /// Run the agent for real: the dry-run compile keeps the agents it is
    /// told to keep real, so a mocked agent never reaches this.
    Real,
}

/// What a dry run knows of one capability (`"agent/capability"`), for the
/// checks and for [`UnmockedMode::Synthesize`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DryRunCapability {
    #[serde(default)]
    pub input_schema: Option<Value>,
    #[serde(default)]
    pub output_schema: Option<Value>,
    #[serde(default)]
    pub example_output: Option<Value>,
    #[serde(default)]
    pub has_side_effects: bool,
}

/// How to dry-run one workflow.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DryRunSetup {
    /// The mock of each effect, by effect key. A JSON value is the answer as
    /// it is. `{"fn": "(fn [input] …)"}` (an object of that one field) is a
    /// pure function of the effect's input, evaluated by the DSL's pure
    /// evaluator. `{"error": {"code", "message", "retryable"?, "category"?,
    /// "severity"?, "attributes"?}}` is returned as the agent's error.
    #[serde(default)]
    pub mocks: Map<String, Value>,
    /// Where the virtual clock starts: what `wf/now` answers before any wait.
    pub clock_ms: u64,
    /// What `wf/rand`, `wf/rand-int` and `wf/random-uuid` draw from.
    pub seed: u64,
    #[serde(default)]
    pub unmocked: UnmockedMode,
    /// Schemas and side-effect flags by `"agent/capability"`.
    #[serde(default)]
    pub capabilities: BTreeMap<String, DryRunCapability>,
    /// The child workflow each embedding step embeds (embed step id to child
    /// workflow id), so effects inside a child are keyed
    /// `<child-workflow-id>/<step-id>`. A step missing here keys its child's
    /// effects by the embedding step's id instead.
    #[serde(default)]
    pub child_workflows: BTreeMap<String, String>,
}

/// One effect a dry run answered or passed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DryRunTraceEntry {
    /// The effect key.
    pub key: String,
    /// `agent`, `ai-agent`, `signal`, `action`, `delay` or `journal`.
    pub kind: String,
    /// The innermost loop index the effect ran at, inside a Split or While.
    pub iteration: Option<u64>,
    /// What the effect was given: an agent's input (without its
    /// `_connection`), a signal's request, a delay's duration.
    pub input: Value,
    /// Where `input` breaks the capability's input schema.
    pub input_check: Vec<String>,
    /// What it answered: the output, `{"error": …}` for an error mock, a
    /// signal's response, a journal value; none for a delay.
    pub output: Option<Value>,
    /// Where `output` breaks the capability's output schema.
    pub output_check: Vec<String>,
    /// How: `value`, `fn`, `error`, `synthesized`, `real`; `skipped` for a
    /// delay, `journal` for a journal value.
    pub mocked: String,
}

/// Why a dry run failed of itself (rather than as its workflow failed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DryRunFailure {
    pub code: String,
    pub message: String,
}

/// The step that started last, which is the one making a call.
#[derive(Clone, Debug)]
struct Current {
    step_id: String,
    key: String,
    iteration: Option<u64>,
    step_type: String,
}

/// An embedded child the run is inside: its embedding step and the scope id
/// its steps' scopes start with.
#[derive(Clone, Debug)]
struct Embed {
    step_id: String,
    scope: String,
}

#[derive(Clone, Debug)]
struct Signal {
    key: String,
    iteration: Option<u64>,
    kind: &'static str,
    request: Value,
    response_schema: Option<Value>,
    /// How the wait ended: its mock's answer, or closed as expired by a timeout mock.
    answer: Option<RuntimeInputState>,
}

#[derive(Default)]
struct State {
    clock_ms: u64,
    round: u64,
    current: Option<Current>,
    embeds: Vec<Embed>,
    signals: HashMap<String, Signal>,
    /// WaitForInstances waits answered, by wait id.
    waits: HashMap<String, crate::instance_wait_host::InstanceWaitPoll>,
    trace: Vec<DryRunTraceEntry>,
    recorded: HashSet<(String, Option<u64>, &'static str)>,
    failure: Option<DryRunFailure>,
}

/// The runtime of one dry run. See the module docs.
pub struct DryRunHost {
    call: CallWithNoRun,
    setup: DryRunSetup,
    state: Mutex<State>,
}

/// The error codes a dry run fails with of itself.
pub mod codes {
    /// An effect had no mock and the unmocked mode is `error`.
    pub const UNMOCKED: &str = "DRY_RUN_UNMOCKED";
    /// A mock was malformed, or its function failed.
    pub const BAD_MOCK: &str = "DRY_RUN_BAD_MOCK";
}

enum Mock<'a> {
    Value(&'a Value),
    Fn(&'a str),
    Error(&'a Map<String, Value>),
}

/// The code a wait fails with when no answer comes by its deadline.
const WAIT_TIMEOUT: &str = "WAIT_TIMEOUT";

fn classify(mock: &Value) -> Mock<'_> {
    if let Value::Object(object) = mock
        && object.len() == 1
    {
        if let Some(Value::String(source)) = object.get("fn") {
            return Mock::Fn(source);
        }
        if let Some(Value::Object(error)) = object.get("error") {
            return Mock::Error(error);
        }
    }
    Mock::Value(mock)
}

fn mock_error(error: &Map<String, Value>) -> ErrorInfo {
    let text = |name: &str| error.get(name).and_then(Value::as_str).map(str::to_owned);
    let category = text("category").unwrap_or_else(|| "permanent".into());
    ErrorInfo {
        code: text("code").unwrap_or_else(|| "MOCK_ERROR".into()),
        message: text("message").unwrap_or_default(),
        retryable: error
            .get("retryable")
            .and_then(Value::as_bool)
            .unwrap_or(category == "transient"),
        category,
        severity: text("severity").unwrap_or_else(|| "error".into()),
        retry_after_ms: error.get("retryAfterMs").and_then(Value::as_u64),
        attributes: error.get("attributes").cloned(),
        details: None,
    }
}

/// Evaluate the function mock `source`, `(fn [input] body)`, on `input`: the
/// body is compiled with `input` read from outside, and run with the plain
/// runtime module ([`crate::expression`]). A mock called again is not
/// compiled again.
pub fn eval_fn_mock(source: &str, input: &Value) -> Result<Value, String> {
    use runtara_lisp::sexpr::{SExpr, parse_single_sexpr};
    let shape = "a function mock is `(fn [input] body)`";
    let form = parse_single_sexpr(source).map_err(|diagnostic| diagnostic.to_string())?;
    let SExpr::List(items) = &form.node else {
        return Err(shape.into());
    };
    let [head, params, body] = items.as_slice() else {
        return Err(shape.into());
    };
    if !matches!(&head.node, SExpr::Symbol(symbol) if symbol == "fn") {
        return Err(shape.into());
    }
    let param = match &params.node {
        SExpr::Vector(params) => match params.as_slice() {
            [
                Spanned {
                    node: SExpr::Symbol(name),
                    ..
                },
            ] => name.clone(),
            [] => String::new(),
            _ => return Err(shape.into()),
        },
        _ => return Err(shape.into()),
    };
    let body_source = source
        .get(body.span.start..body.span.end)
        .ok_or_else(|| shape.to_owned())?;
    let mut bound = crate::expression::ExpressionInput {
        data: input.clone(),
        variables: json!({}),
        run: json!({}),
        ..Default::default()
    };
    if !param.is_empty() && param != "data" {
        bound.bindings.insert(param, input.clone());
    }
    crate::expression::Evaluator::shared()
        .and_then(|evaluator| {
            evaluator.evaluate(body_source, &bound, crate::expression::Limits::default())
        })
        .map_err(|error| error.to_string())
}

use runtara_lisp::Spanned;

/// The fields of an agent's input that are the platform's, not the
/// capability's: left out of the checks, the trace and a function mock's
/// input.
const PLATFORM_INPUT_FIELDS: &[&str] = &["_connection", "_operation"];

fn capability_input(mut input: Value) -> Value {
    if let Value::Object(object) = &mut input {
        for field in PLATFORM_INPUT_FIELDS {
            object.remove(*field);
        }
    }
    input
}

/// A WaitForSignal response schema as the step declares it: a JSON Schema,
/// or the DSL's map of field schemas, which is read as an object's
/// properties.
fn response_json_schema(schema: &Value) -> Option<Value> {
    let object = schema.as_object()?;
    if object.is_empty() {
        return None;
    }
    if object.contains_key("type") || object.contains_key("properties") {
        return Some(schema.clone());
    }
    let required: Vec<Value> = object
        .iter()
        .filter(|(_, field)| field.get("required").and_then(Value::as_bool) == Some(true))
        .map(|(name, _)| Value::String(name.clone()))
        .collect();
    Some(json!({"type": "object", "properties": schema, "required": required}))
}

fn loop_iteration(payload: &Value) -> Option<u64> {
    payload
        .get("loop_indices")
        .and_then(Value::as_array)
        .and_then(|indices| indices.last())
        .and_then(Value::as_u64)
}

/// A SplitMix64 generator: what a dry run's `wasi:random` draws from.
pub struct SeededRandom(u64);

impl SeededRandom {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn draw(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

impl rand_core::TryRng for SeededRandom {
    type Error = std::convert::Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        Ok((self.draw() >> 32) as u32)
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        Ok(self.draw())
    }

    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Self::Error> {
        for chunk in dst.chunks_mut(8) {
            let bytes = self.draw().to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
        Ok(())
    }
}

/// The seed of the `round`th invocation of a dry run seeded `seed`: each
/// invocation (a run resumes after each wait) draws afresh, the same way
/// every time.
pub fn round_seed(seed: u64, round: u64) -> u64 {
    SeededRandom::new(seed ^ round.wrapping_mul(0xD1B5_4A32_D192_ED03)).draw()
}

impl DryRunHost {
    /// The runtime of one dry run: `initial_state` is the run's published
    /// state, `track_events` keeps the step events for
    /// [`Self::take_events`], `control` is the control a test call is given.
    pub fn new(
        setup: DryRunSetup,
        initial_state: Option<Map<String, Value>>,
        track_events: bool,
        control: crate::api_launches::StandaloneControl,
    ) -> Self {
        let clock_ms = setup.clock_ms;
        Self {
            call: CallWithNoRun::for_ephemeral(initial_state, track_events, control),
            setup,
            state: Mutex::new(State {
                clock_ms,
                ..State::default()
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The setup it runs.
    pub fn setup(&self) -> &DryRunSetup {
        &self.setup
    }

    /// What the run did, in order.
    pub fn trace(&self) -> Vec<DryRunTraceEntry> {
        self.lock().trace.clone()
    }

    /// Why the run failed of itself, if it did.
    pub fn failure(&self) -> Option<DryRunFailure> {
        self.lock().failure.clone()
    }

    /// The virtual clock.
    pub fn clock_ms(&self) -> u64 {
        self.lock().clock_ms
    }

    /// Move the virtual clock forward to `ms` (never back), as a wait that
    /// ended at once would have.
    pub fn advance_clock_to(&self, ms: u64) {
        let mut state = self.lock();
        state.clock_ms = state.clock_ms.max(ms);
    }

    /// Start the next invocation of the run, after it parked.
    pub fn next_round(&self) {
        self.lock().round += 1;
    }

    /// The step events, when kept.
    pub fn take_events(&self) -> Vec<(String, Vec<u8>)> {
        self.call.take_events()
    }

    /// The run's published state after it ran.
    pub fn state_snapshot(&self) -> Option<Map<String, Value>> {
        self.call.state_snapshot()
    }

    fn fail(state: &mut State, code: &str, message: String) -> String {
        if state.failure.is_none() {
            state.failure = Some(DryRunFailure {
                code: code.to_owned(),
                message: message.clone(),
            });
        }
        message
    }

    fn key_of(&self, state: &State, step_id: &str) -> String {
        let mut key = String::new();
        for embed in &state.embeds {
            let child = self
                .setup
                .child_workflows
                .get(&embed.step_id)
                .unwrap_or(&embed.step_id);
            key.push_str(child);
            key.push('/');
        }
        key.push_str(step_id);
        key
    }

    fn record_once(state: &mut State, entry: DryRunTraceEntry, kind: &'static str) {
        if state
            .recorded
            .insert((entry.key.clone(), entry.iteration, kind))
        {
            state.trace.push(entry);
        }
    }

    /// Follow the run's steps from its step events.
    fn observe(&self, kind: &str, payload: &[u8]) {
        let start = match kind {
            "step_debug_start" => true,
            "step_debug_end" => false,
            _ => return,
        };
        let Ok(payload) = serde_json::from_slice::<Value>(payload) else {
            return;
        };
        let Some(step_id) = payload.get("step_id").and_then(Value::as_str) else {
            return;
        };
        let step_type = payload
            .get("step_type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let scope = payload.get("scope_id").and_then(Value::as_str);
        let mut state = self.lock();
        // Leave every embedded child this step is not inside: a child's
        // steps have scopes that are the child's frame path, or start with
        // it and a separator.
        while let Some(embed) = state.embeds.last() {
            let inside = scope.is_some_and(|scope| {
                scope == embed.scope
                    || runtara_durable_keys::inside(&embed.scope)
                        .iter()
                        .any(|range| range.contains(scope))
            });
            if inside {
                break;
            }
            state.embeds.pop();
        }
        let iteration = loop_iteration(&payload);
        let key = self.key_of(&state, step_id);
        if start {
            state.current = Some(Current {
                step_id: step_id.to_owned(),
                key: key.clone(),
                iteration,
                step_type: step_type.clone(),
            });
            match step_type.as_str() {
                "EmbedWorkflow" => {
                    let child_scope = scope
                        .map(|parent| format!("{parent}.{step_id}"))
                        .unwrap_or_else(|| step_id.to_owned());
                    state.embeds.push(Embed {
                        step_id: step_id.to_owned(),
                        scope: child_scope,
                    });
                }
                "Delay" => {
                    let entry = DryRunTraceEntry {
                        key,
                        kind: "delay".into(),
                        iteration,
                        input: payload.get("inputs").cloned().unwrap_or(Value::Null),
                        input_check: Vec::new(),
                        output: None,
                        output_check: Vec::new(),
                        mocked: "skipped".into(),
                    };
                    Self::record_once(&mut state, entry, "delay");
                }
                _ => {}
            }
        } else if step_type == "Journal" {
            let entry = DryRunTraceEntry {
                key,
                kind: "journal".into(),
                iteration,
                input: Value::Null,
                input_check: Vec::new(),
                output: payload.get("outputs").cloned(),
                output_check: Vec::new(),
                mocked: "journal".into(),
            };
            Self::record_once(&mut state, entry, "journal");
        }
    }

    /// Answer one agent call of the mock agent.
    fn answer(&self, request: AnswerRequest) -> Result<Answer, String> {
        let mut state = self.lock();
        let (key, iteration, kind) = match &state.current {
            Some(current) => (
                current.key.clone(),
                current.iteration,
                if current.step_type == "AiAgent" {
                    "ai-agent"
                } else {
                    "agent"
                },
            ),
            None => (String::new(), None, "agent"),
        };
        let capability_key = format!("{}/{}", request.agent_id, request.capability_id);
        let capability = self.setup.capabilities.get(&capability_key);
        let input = capability_input(request.input);
        let input_check = capability
            .and_then(|capability| capability.input_schema.as_ref())
            .map(|schema| schema::check(schema, &input))
            .unwrap_or_default();
        let (answer, mocked) = match self.setup.mocks.get(&key).map(classify) {
            Some(Mock::Value(value)) => (Answer::Output(value.clone()), "value"),
            Some(Mock::Fn(source)) => match eval_fn_mock(source, &input) {
                Ok(value) => (Answer::Output(value), "fn"),
                Err(error) => {
                    return Err(Self::fail(
                        &mut state,
                        codes::BAD_MOCK,
                        format!("the mock function of `{key}` failed: {error}"),
                    ));
                }
            },
            Some(Mock::Error(error)) => (Answer::Error(mock_error(error)), "error"),
            None => match self.setup.unmocked {
                UnmockedMode::Synthesize => {
                    let value = capability
                        .and_then(|capability| {
                            capability.example_output.clone().or_else(|| {
                                capability.output_schema.as_ref().map(schema::synthesize)
                            })
                        })
                        .unwrap_or(Value::Null);
                    (Answer::Output(value), "synthesized")
                }
                UnmockedMode::Error | UnmockedMode::Real => {
                    return Err(Self::fail(
                        &mut state,
                        codes::UNMOCKED,
                        format!(
                            "effect `{key}` ({capability_key}) has no mock{}",
                            if self.setup.unmocked == UnmockedMode::Real {
                                ", and its agent was not kept real"
                            } else {
                                ""
                            }
                        ),
                    ));
                }
            },
        };
        let (output, output_check) = match &answer {
            Answer::Output(value) => (
                Some(value.clone()),
                capability
                    .and_then(|capability| capability.output_schema.as_ref())
                    .map(|schema| schema::check(schema, value))
                    .unwrap_or_default(),
            ),
            Answer::Error(error) => (
                Some(json!({ "error": serde_json::to_value(error).unwrap_or(Value::Null) })),
                Vec::new(),
            ),
        };
        state.trace.push(DryRunTraceEntry {
            key,
            kind: kind.into(),
            iteration,
            input,
            input_check,
            output,
            output_check,
            mocked: mocked.into(),
        });
        Ok(answer)
    }

    fn signal_answer(&self, signal_id: &str) -> Result<Option<RuntimeInputState>, String> {
        let mut state = self.lock();
        let Some(signal) = state.signals.get(signal_id).cloned() else {
            return Ok(None);
        };
        if let Some(answer) = signal.answer {
            return Ok(Some(answer));
        }
        let (value, mocked) = match self.setup.mocks.get(&signal.key).map(classify) {
            Some(Mock::Value(value)) => (value.clone(), "value"),
            Some(Mock::Fn(source)) => match eval_fn_mock(source, &signal.request) {
                Ok(value) => (value, "fn"),
                Err(error) => {
                    return Err(Self::fail(
                        &mut state,
                        codes::BAD_MOCK,
                        format!("the mock function of `{}` failed: {error}", signal.key),
                    ));
                }
            },
            // A wait fails one way only: no answer by its deadline. That mock closes it as
            // expired, as the deadline does, and the run sees `WAIT_TIMEOUT`.
            Some(Mock::Error(error))
                if error.get("code").and_then(Value::as_str) == Some(WAIT_TIMEOUT) =>
            {
                let expired = RuntimeInputState::Closed("expired".into());
                if let Some(stored) = state.signals.get_mut(signal_id) {
                    stored.answer = Some(expired.clone());
                }
                state.trace.push(DryRunTraceEntry {
                    key: signal.key,
                    kind: signal.kind.into(),
                    iteration: signal.iteration,
                    input: signal.request,
                    input_check: Vec::new(),
                    output: None,
                    output_check: Vec::new(),
                    mocked: "timeout".into(),
                });
                return Ok(Some(expired));
            }
            Some(Mock::Error(_)) => {
                return Err(Self::fail(
                    &mut state,
                    codes::BAD_MOCK,
                    format!(
                        "`{}` is a wait for an {}: its mock is the answer, or \
                         {{\"error\": {{\"code\": \"{WAIT_TIMEOUT}\"}}}} to time it out",
                        signal.key,
                        if signal.kind == "action" {
                            "action"
                        } else {
                            "answer"
                        }
                    ),
                ));
            }
            None if self.setup.unmocked == UnmockedMode::Synthesize => (
                signal
                    .response_schema
                    .as_ref()
                    .map(schema::synthesize)
                    .unwrap_or_else(|| json!({})),
                "synthesized",
            ),
            None => {
                return Err(Self::fail(
                    &mut state,
                    codes::UNMOCKED,
                    format!("{} `{}` has no mock", signal.kind, signal.key),
                ));
            }
        };
        let output_check = signal
            .response_schema
            .as_ref()
            .map(|schema| schema::check(schema, &value))
            .unwrap_or_default();
        let bytes = serde_json::to_vec(&value).map_err(|error| error.to_string())?;
        if let Some(stored) = state.signals.get_mut(signal_id) {
            stored.answer = Some(RuntimeInputState::Accepted(bytes.clone()));
        }
        state.trace.push(DryRunTraceEntry {
            key: signal.key,
            kind: signal.kind.into(),
            iteration: signal.iteration,
            input: signal.request,
            input_check: Vec::new(),
            output: Some(value),
            output_check,
            mocked: mocked.into(),
        });
        Ok(Some(RuntimeInputState::Accepted(bytes)))
    }
}

#[async_trait::async_trait]
impl RuntimeHost for DryRunHost {
    fn instance_id(&self) -> Result<String, String> {
        self.call.instance_id()
    }
    fn run_state_override(&self) -> Option<Arc<dyn crate::run_state_host::RunStateHost>> {
        self.call.run_state_override()
    }
    fn standalone_control(&self) -> Option<crate::api_launches::StandaloneControl> {
        self.call.standalone_control()
    }
    async fn custom_event(&self, kind: String, payload: Vec<u8>) -> Result<(), String> {
        self.observe(&kind, &payload);
        self.call.custom_event(kind, payload).await
    }
    /// No breakpoint stops a dry run.
    fn debug_mode_enabled(&self) -> Result<bool, String> {
        Ok(false)
    }
    async fn breakpoint_pause(&self) -> Result<(), String> {
        Ok(())
    }
    async fn heartbeat(&self) -> Result<(), String> {
        Ok(())
    }
    async fn poll_signal(&self) -> Result<Option<RuntimeSignalInfo>, String> {
        Ok(None)
    }
    async fn is_cancelled(&self) -> Result<bool, String> {
        Ok(false)
    }
    async fn check_signals(&self) -> Result<bool, String> {
        Ok(false)
    }
    async fn poll_custom_signal(&self, checkpoint_id: String) -> Result<Option<Vec<u8>>, String> {
        self.call.poll_custom_signal(checkpoint_id).await
    }
    async fn register_input(
        &self,
        descriptor: Vec<u8>,
        _deadline_ms: Option<u64>,
    ) -> Result<(), String> {
        let descriptor: Value = serde_json::from_slice(&descriptor)
            .map_err(|error| format!("managed input descriptor: {error}"))?;
        let signal_id = descriptor
            .get("signal_id")
            .and_then(Value::as_str)
            .ok_or("managed input descriptor names no signal_id")?
            .to_owned();
        let step_id = descriptor
            .get("step_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let kind = if descriptor
            .get("action_key")
            .is_some_and(|key| !key.is_null())
        {
            "action"
        } else {
            "signal"
        };
        let response_schema = descriptor
            .get("response_schema")
            .and_then(response_json_schema);
        let mut state = self.lock();
        let key = self.key_of(&state, &step_id);
        let iteration = state
            .current
            .as_ref()
            .filter(|current| current.step_id == step_id)
            .and_then(|current| current.iteration);
        let mut request = descriptor;
        if let Value::Object(object) = &mut request {
            object.remove("signal_id");
            object.remove("type");
        }
        state.signals.entry(signal_id).or_insert(Signal {
            key,
            iteration,
            kind,
            request,
            response_schema,
            answer: None,
        });
        Ok(())
    }
    async fn poll_input(&self, signal_id: String) -> Result<RuntimeInputState, String> {
        match self.signal_answer(&signal_id)? {
            Some(state) => Ok(state),
            None => Err(format!("no managed input `{signal_id}` is registered")),
        }
    }
    async fn close_input(&self, signal_id: String) -> Result<RuntimeInputState, String> {
        let answered = self
            .lock()
            .signals
            .get(&signal_id)
            .and_then(|signal| signal.answer.clone());
        Ok(answered.unwrap_or_else(|| RuntimeInputState::Closed("closed".into())))
    }
    async fn get_checkpoint(&self, checkpoint_id: String) -> Result<Option<Vec<u8>>, String> {
        self.call.get_checkpoint(checkpoint_id).await
    }
    async fn has_checkpoints(&self) -> Result<Option<bool>, String> {
        self.call.has_checkpoints().await
    }
    async fn checkpoint(
        &self,
        checkpoint_id: String,
        state: Vec<u8>,
    ) -> Result<RuntimeCheckpointResult, String> {
        self.call.checkpoint(checkpoint_id, state).await
    }
    async fn handle_checkpoint_signal(
        &self,
        signal_type: String,
        command_id: String,
    ) -> Result<bool, String> {
        self.call
            .handle_checkpoint_signal(signal_type, command_id)
            .await
    }
    async fn record_retry_attempt(
        &self,
        checkpoint_id: String,
        attempt_number: u32,
        error_message: Option<String>,
    ) -> Result<(), String> {
        self.call
            .record_retry_attempt(checkpoint_id, attempt_number, error_message)
            .await
    }
    /// The wait ends at once: the checkpoint is kept and the clock moves on.
    async fn durable_sleep_checkpoint(
        &self,
        checkpoint_id: String,
        state: Vec<u8>,
        ms: u64,
    ) -> Result<(), String> {
        self.call.checkpoint(checkpoint_id, state).await?;
        let mut current = self.lock();
        current.clock_ms = current.clock_ms.saturating_add(ms);
        Ok(())
    }
    fn now_ms(&self) -> Result<u64, String> {
        Ok(self.lock().clock_ms)
    }
    fn random_seed(&self) -> Option<u64> {
        let state = self.lock();
        Some(round_seed(self.setup.seed, state.round))
    }
    fn virtual_sleep(&self, ms: u64) -> bool {
        let mut state = self.lock();
        state.clock_ms = state.clock_ms.saturating_add(ms);
        true
    }
    async fn dry_run_answer(&self, request: AnswerRequest) -> Result<Answer, String> {
        self.answer(request)
    }

    fn dry_run_instance_wait(
        &self,
        wait_id: &str,
        request: Option<&crate::instance_wait_host::InstanceWaitRequest>,
    ) -> Option<
        Result<
            crate::instance_wait_host::InstanceWaitPoll,
            crate::instance_wait_host::InstanceWaitError,
        >,
    > {
        Some(self.instance_wait(wait_id, request))
    }
}

impl DryRunHost {
    /// Settle a WaitForInstances wait from the mock under the waiting step's
    /// key. The mock is what the wait observed:
    /// - `{"finished": [{instanceId?, status?, output?, error?}], "resolution"?, "remaining"?}`,
    ///   the step's own output shape (a missing `instanceId` is the request's
    ///   in order; `status` defaults to `completed`);
    /// - an array: one output per waited-on run, in the request's order;
    /// - any other value: every run completed with that output;
    /// - `{"fn": "(fn [input] ...)"}`: called with the request
    ///   (`{instanceIds, mode, deadlineMs}`), its value read as above;
    /// - `{"error": {code, message}}`: the wait fails with that wait error.
    fn instance_wait(
        &self,
        wait_id: &str,
        request: Option<&crate::instance_wait_host::InstanceWaitRequest>,
    ) -> Result<
        crate::instance_wait_host::InstanceWaitPoll,
        crate::instance_wait_host::InstanceWaitError,
    > {
        use crate::instance_wait_host::{
            InstanceWaitError, InstanceWaitErrorCode, InstanceWaitOutcome, InstanceWaitPoll,
            InstanceWaitResolution, InstanceWaitStatus,
        };
        let mut state = self.lock();
        if let Some(poll) = state.waits.get(wait_id) {
            return Ok(poll.clone());
        }
        let Some(request) = request else {
            return Err(InstanceWaitError::new(
                InstanceWaitErrorCode::NotFound,
                "the dry run registered no such wait",
            ));
        };
        let (key, iteration) = match &state.current {
            Some(current) => (current.key.clone(), current.iteration),
            None => (String::new(), None),
        };
        let input = serde_json::to_value(request).unwrap_or(Value::Null);
        let bad = |state: &mut State, message: String| {
            InstanceWaitError::new(
                InstanceWaitErrorCode::Invalid,
                Self::fail(state, codes::BAD_MOCK, message),
            )
        };
        let (observed, mocked) = match self.setup.mocks.get(&key).map(classify) {
            Some(Mock::Value(value)) => (value.clone(), "value"),
            Some(Mock::Fn(source)) => match eval_fn_mock(source, &input) {
                Ok(value) => (value, "fn"),
                Err(error) => {
                    return Err(bad(
                        &mut state,
                        format!("the mock function of `{key}` failed: {error}"),
                    ));
                }
            },
            Some(Mock::Error(error)) => {
                let code = error
                    .get("code")
                    .cloned()
                    .and_then(|code| serde_json::from_value::<InstanceWaitErrorCode>(code).ok())
                    .unwrap_or(InstanceWaitErrorCode::Invalid);
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("mocked wait error")
                    .to_owned();
                state.trace.push(DryRunTraceEntry {
                    key,
                    kind: "wait-instances".into(),
                    iteration,
                    input,
                    input_check: Vec::new(),
                    output: Some(json!({ "error": Value::Object(error.clone()) })),
                    output_check: Vec::new(),
                    mocked: "error".into(),
                });
                return Err(InstanceWaitError::new(code, message));
            }
            None if self.setup.unmocked == UnmockedMode::Synthesize => (Value::Null, "synthesized"),
            None => {
                let message = Self::fail(
                    &mut state,
                    codes::UNMOCKED,
                    format!("wait-instances `{key}` has no mock"),
                );
                return Err(InstanceWaitError::new(
                    InstanceWaitErrorCode::Invalid,
                    message,
                ));
            }
        };

        let ids = &request.instance_ids;
        let clock = state.clock_ms;
        let outcome = |index: usize, entry: &Value| -> Result<InstanceWaitOutcome, String> {
            let object = entry.as_object();
            let field = |name: &str| object.and_then(|o| o.get(name));
            let explicit = object.is_some_and(|o| {
                o.contains_key("status") || o.contains_key("output") || o.contains_key("error")
            });
            let instance_id = field("instanceId")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| ids.get(index).cloned())
                .ok_or_else(|| format!("finished[{index}] names no instance"))?;
            let status = match field("status") {
                Some(status) => serde_json::from_value::<InstanceWaitStatus>(status.clone())
                    .map_err(|e| format!("finished[{index}].status: {e}"))?,
                None => InstanceWaitStatus::Completed,
            };
            let (output, error) = if explicit {
                (field("output").cloned(), field("error").cloned())
            } else {
                (Some(entry.clone()), None)
            };
            let bytes =
                |value: Option<Value>| value.map(|v| serde_json::to_vec(&v).unwrap_or_default());
            let output = bytes(output);
            Ok(InstanceWaitOutcome {
                instance_id,
                status,
                finished_at_ms: Some(clock),
                output_bytes: output.as_ref().map(|o| o.len() as u64),
                output,
                output_omitted: false,
                error: bytes(error),
                error_omitted: false,
            })
        };
        let built: Result<InstanceWaitPoll, String> = (|| {
            let finished_entries: Vec<Value> = match &observed {
                Value::Object(o) if o.contains_key("finished") => o
                    .get("finished")
                    .and_then(Value::as_array)
                    .cloned()
                    .ok_or("`finished` must be an array")?,
                Value::Array(items) => items.clone(),
                other => vec![other.clone(); ids.len()],
            };
            let mut finished = Vec::with_capacity(finished_entries.len());
            for (index, entry) in finished_entries.iter().enumerate() {
                finished.push(outcome(index, entry)?);
            }
            let object = observed.as_object();
            let remaining = match object.and_then(|o| o.get("remaining")) {
                Some(remaining) => serde_json::from_value(remaining.clone())
                    .map_err(|e| format!("remaining: {e}"))?,
                None => ids
                    .iter()
                    .filter(|id| !finished.iter().any(|f| &f.instance_id == *id))
                    .cloned()
                    .collect(),
            };
            let resolution = match object.and_then(|o| o.get("resolution")) {
                Some(resolution) => {
                    serde_json::from_value::<InstanceWaitResolution>(resolution.clone())
                        .map_err(|e| format!("resolution: {e}"))?
                }
                None => InstanceWaitResolution::Satisfied,
            };
            Ok(InstanceWaitPoll {
                mode: request.mode,
                resolution: Some(resolution),
                finished,
                remaining,
                deadline_ms: request.deadline_ms,
            })
        })();
        let poll = match built {
            Ok(poll) => poll,
            Err(error) => {
                return Err(bad(&mut state, format!("the mock of `{key}`: {error}")));
            }
        };
        state.trace.push(DryRunTraceEntry {
            key,
            kind: "wait-instances".into(),
            iteration,
            input,
            input_check: Vec::new(),
            output: serde_json::to_value(&poll).ok(),
            output_check: Vec::new(),
            mocked: mocked.into(),
        });
        state.waits.insert(wait_id.to_owned(), poll.clone());
        Ok(poll)
    }
}

/// Link `runtara:dry-run/mocks` into `linker`: each `answer` is sent to the
/// workflow API of the run's launch (`POST /v1/dry-run/answer`), whose
/// runtime ([`DryRunHost`]) answers it. Only a dry run's linker has it, so
/// an artifact with a mock agent links nowhere else. A refused call (no
/// mock, a failing mock) traps: the dry run fails at that effect.
pub(crate) fn add_mocks_to_linker(
    linker: &mut wasmtime::component::Linker<crate::workflow::WorkflowState>,
) -> anyhow::Result<()> {
    use http_body_util::BodyExt;
    static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut instance = linker.instance(runtara_wit::dry_run::MOCKS)?;
    instance.func_wrap_async(
        runtara_wit::dry_run::ANSWER,
        |store, (agent_id, capability_id, input): (String, String, Vec<u8>)| {
            let route = store.data().api_route();
            Box::new(async move {
                let (transport, binding) = route.ok_or_else(|| {
                    wasmtime::format_err!("a dry run's mocks need the run's workflow API")
                })?;
                let body =
                    runtara_workflow_api::dry_run::request_body(&agent_id, &capability_id, &input)
                        .map_err(wasmtime::Error::msg)?;
                let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let mut request = http::Request::builder()
                    .method(http::Method::POST)
                    .uri(runtara_workflow_api::dry_run::ANSWER_PATH)
                    .header(http::header::CONTENT_TYPE, "application/json")
                    .header(
                        runtara_workflow_api::headers::IDEMPOTENCY_KEY,
                        format!("dry-run-answer-{call}"),
                    )
                    .body(bytes::Bytes::from(body))
                    .map_err(|error| wasmtime::format_err!("dry-run call: {error}"))?;
                request.extensions_mut().insert(binding);
                let response = transport.call(request).await;
                let status = response.status().as_u16();
                let body = response
                    .into_body()
                    .collect()
                    .await
                    .map_err(|error| wasmtime::format_err!("dry-run answer: {error:?}"))?
                    .to_bytes();
                let answer = runtara_workflow_api::dry_run::read_answer(status, &body)
                    .map_err(wasmtime::Error::msg)?;
                Ok(
                    (answer.map_err(|error| crate::lifecycle::WorkflowErrorInfo {
                        code: error.code,
                        message: error.message,
                        category: error.category,
                        severity: error.severity,
                        retryable: error.retryable,
                        retry_after_ms: error.retry_after_ms,
                        attributes: error.attributes.map(|attributes| attributes.to_string()),
                        details: None,
                    }),),
                )
            })
        },
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(mocks: Value, unmocked: UnmockedMode) -> DryRunHost {
        let mut capabilities = BTreeMap::new();
        capabilities.insert(
            "shop/get-order".to_owned(),
            DryRunCapability {
                input_schema: Some(json!({
                    "type": "object", "required": ["id"],
                    "properties": {"id": {"type": "string"}}
                })),
                output_schema: Some(json!({
                    "type": "object", "required": ["total"],
                    "properties": {"total": {"type": "number"}}
                })),
                example_output: None,
                has_side_effects: false,
            },
        );
        DryRunHost::new(
            DryRunSetup {
                mocks: mocks.as_object().cloned().unwrap_or_default(),
                clock_ms: 1_000,
                seed: 7,
                unmocked,
                capabilities,
                child_workflows: BTreeMap::from([("embed".into(), "child-wf".into())]),
            },
            None,
            false,
            crate::api_launches::StandaloneControl::Denied,
        )
    }

    async fn start(host: &DryRunHost, step: &str, ty: &str, scope: Value, indices: Value) {
        let payload = json!({"step_id": step, "step_type": ty, "scope_id": scope,
                             "loop_indices": indices});
        host.custom_event(
            "step_debug_start".into(),
            serde_json::to_vec(&payload).unwrap(),
        )
        .await
        .unwrap();
    }

    fn call(input: Value) -> AnswerRequest {
        AnswerRequest {
            agent_id: "shop".into(),
            capability_id: "get-order".into(),
            input,
        }
    }

    #[tokio::test]
    async fn a_value_mock_answers_under_the_calling_step() {
        let host = host(json!({"fetch": {"total": 3}}), UnmockedMode::Error);
        start(&host, "fetch", "Agent", Value::Null, json!([])).await;
        let answer = host
            .dry_run_answer(call(json!({"id": "o-1", "_connection": {"id": "c"}})))
            .await
            .unwrap();
        assert_eq!(answer, Answer::Output(json!({"total": 3})));
        let trace = host.trace();
        assert_eq!(trace.len(), 1);
        assert_eq!(trace[0].key, "fetch");
        assert_eq!(trace[0].input, json!({"id": "o-1"}));
        assert!(trace[0].input_check.is_empty() && trace[0].output_check.is_empty());
        assert_eq!(trace[0].mocked, "value");
    }

    #[tokio::test]
    async fn a_function_mock_answers_each_item() {
        if crate::expression::test_evaluator().is_none() {
            return;
        }
        let host = host(
            json!({"fetch": {"fn": "(fn [input] {:total (count (:id input))})"}}),
            UnmockedMode::Error,
        );
        start(&host, "each", "Split", Value::Null, json!([])).await;
        start(&host, "fetch", "Agent", json!("each~1"), json!([1])).await;
        let answer = host
            .dry_run_answer(call(json!({"id": "abc"})))
            .await
            .unwrap();
        assert_eq!(answer, Answer::Output(json!({"total": 3})));
        assert_eq!(host.trace()[0].iteration, Some(1));
        assert_eq!(host.trace()[0].mocked, "fn");
    }

    #[tokio::test]
    async fn effects_in_an_embedded_child_carry_its_id() {
        let host = host(json!({"child-wf/fetch": {"total": 1}}), UnmockedMode::Error);
        start(&host, "embed", "EmbedWorkflow", Value::Null, json!([])).await;
        start(&host, "fetch", "Agent", json!("embed"), json!([])).await;
        host.dry_run_answer(call(json!({"id": "x"}))).await.unwrap();
        assert_eq!(host.trace()[0].key, "child-wf/fetch");
        // Back in the root, the child is left.
        start(&host, "after", "Agent", Value::Null, json!([])).await;
        assert!(host.dry_run_answer(call(json!({"id": "x"}))).await.is_err());
        assert_eq!(host.failure().unwrap().code, codes::UNMOCKED);
    }

    #[tokio::test]
    async fn mismatches_are_reported_not_failed() {
        let host = host(json!({"fetch": {"total": "lots"}}), UnmockedMode::Error);
        start(&host, "fetch", "Agent", Value::Null, json!([])).await;
        host.dry_run_answer(call(json!({"id": 5}))).await.unwrap();
        let entry = &host.trace()[0];
        assert_eq!(entry.input_check, ["$.id: expected string, got integer"]);
        assert_eq!(entry.output_check, ["$.total: expected number, got string"]);
        assert!(host.failure().is_none());
    }

    #[tokio::test]
    async fn an_error_mock_is_the_agents_error() {
        let host = host(
            json!({"fetch": {"error": {"code": "NOT_FOUND", "message": "gone"}}}),
            UnmockedMode::Error,
        );
        start(&host, "fetch", "Agent", Value::Null, json!([])).await;
        let Answer::Error(error) = host.dry_run_answer(call(json!({"id": "x"}))).await.unwrap()
        else {
            panic!("an error");
        };
        assert_eq!((error.code.as_str(), error.retryable), ("NOT_FOUND", false));
    }

    #[tokio::test]
    async fn an_unmocked_call_is_synthesized_when_asked() {
        let host = host(json!({}), UnmockedMode::Synthesize);
        start(&host, "fetch", "Agent", Value::Null, json!([])).await;
        let answer = host.dry_run_answer(call(json!({"id": "x"}))).await.unwrap();
        assert_eq!(answer, Answer::Output(json!({"total": 0.0})));
        assert_eq!(host.trace()[0].mocked, "synthesized");
    }

    #[tokio::test]
    async fn a_signal_takes_its_mock_and_waits_end_at_once() {
        let host = host(json!({"approve": {"ok": true}}), UnmockedMode::Error);
        start(&host, "approve", "WaitForSignal", Value::Null, json!([])).await;
        let descriptor = json!({"type": "external_input_requested", "signal_id": "s-1",
                                "step_id": "approve", "action_key": null,
                                "response_schema": {"ok": {"type": "boolean", "required": true}}});
        host.register_input(serde_json::to_vec(&descriptor).unwrap(), Some(5))
            .await
            .unwrap();
        let read = host.poll_input("s-1".into()).await.unwrap();
        assert_eq!(
            read,
            RuntimeInputState::Accepted(br#"{"ok":true}"#.to_vec())
        );
        let entry = &host.trace()[0];
        assert_eq!(
            (entry.key.as_str(), entry.kind.as_str()),
            ("approve", "signal")
        );
        assert!(entry.output_check.is_empty());

        assert_eq!(host.now_ms().unwrap(), 1_000);
        assert!(host.virtual_sleep(500));
        assert_eq!(host.now_ms().unwrap(), 1_500);
        host.advance_clock_to(1_200);
        assert_eq!(host.now_ms().unwrap(), 1_500);
    }

    #[test]
    fn the_same_seed_draws_the_same() {
        assert_eq!(round_seed(7, 0), round_seed(7, 0));
        assert_ne!(round_seed(7, 0), round_seed(7, 1));
        assert_ne!(round_seed(7, 0), round_seed(8, 0));
    }

    #[test]
    fn a_function_mock_must_be_a_function() {
        if crate::expression::test_evaluator().is_none() {
            return;
        }
        assert_eq!(
            eval_fn_mock("(fn [x] (+ (:a x) 1))", &json!({"a": 2})).unwrap(),
            json!(3)
        );
        assert!(eval_fn_mock("(+ 1 2)", &Value::Null).is_err());
        assert!(eval_fn_mock("(fn [x] (wf/now))", &Value::Null).is_err());
    }
}

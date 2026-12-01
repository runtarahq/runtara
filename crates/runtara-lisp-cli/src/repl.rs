// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Interactive REPL session for Runtara Lisp (DSL 4.0) backed exclusively by
//! ephemeral `DirectStdlibMode::Linked` WASM compilation and Wasmtime execution.
//!
//! Every expression, `(def name expr)`, inline `(ns ...)` workflow, and `:run`
//! executes inside the exact same WASM sandbox and `runtara-workflow-stdlib`
//! as compiled production workflows — zero host-side interpreter divergence.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use anyhow::Result;
use runtara_dsl::lisp_steps::parse_workflow;
use runtara_dsl::lisp_steps::repl_wrap::{
    ReplInputKind, ReplRequire, ReplSessionContext, helper_name_of, unwrap_repl_output,
    wrap_repl_input,
};
use runtara_lisp::ast::{DataType, RequireKind};
use runtara_lisp::{DiagnosticSeverity, parse_require_specs};
use runtara_workflows::direct_wasm::DirectStdlibMode;
use runtara_workflows::lisp_compile::{LispCompileOptions, compile_lisp_workflow};
use serde_json::{Value, json};

use crate::wasm_repl::{WasmReplExecutor, read_child_lisp_sources};

/// Stateful REPL session executing every evaluation inside an isolated
/// `DirectStdlibMode::Linked` WASM sandbox.
pub struct ReplSession {
    pub agents_dirs: Vec<PathBuf>,
    pub runtime_components_dir: Option<PathBuf>,
    pub workflows_dir: Option<PathBuf>,
    pub requires: Vec<ReplRequire>,
    pub helpers: Vec<String>,
    pub data: Value,
    pub variables: BTreeMap<String, Value>,
    pub locals: BTreeMap<String, Value>,
    pub state: BTreeMap<String, Value>,
    pub state_schema: BTreeMap<String, DataType>,
    pub executor: WasmReplExecutor,
    pub last_trace: Vec<(String, Value)>,
    pub loaded_workflow: Option<(PathBuf, String)>,
}

impl ReplSession {
    pub fn new(
        rt_handle: tokio::runtime::Handle,
        agents_dirs: Vec<PathBuf>,
        runtime_components_dir: Option<PathBuf>,
        workflows_dir: Option<PathBuf>,
    ) -> Result<Self> {
        let executor = WasmReplExecutor::new(
            rt_handle,
            agents_dirs.clone(),
            runtime_components_dir.clone(),
            workflows_dir.clone(),
        )?;
        Ok(Self {
            agents_dirs,
            runtime_components_dir,
            workflows_dir,
            requires: Vec::new(),
            helpers: Vec::new(),
            data: json!({}),
            variables: BTreeMap::new(),
            locals: BTreeMap::new(),
            state: BTreeMap::new(),
            state_schema: BTreeMap::new(),
            executor,
            last_trace: Vec::new(),
            loaded_workflow: None,
        })
    }

    /// Evaluate a single REPL input (meta-command, `(require ...)`, `(def ...)`,
    /// `(defn- ...)`, `(ns ...)` workflow, or expression).
    /// Returns `Ok(Some(text))` to print, `Ok(None)` when `:quit` is requested, or `Err(msg)`.
    pub fn eval_input(&mut self, raw: &str) -> Result<Option<String>, String> {
        let input = raw.trim();
        if input.is_empty() || input.starts_with(';') {
            return Ok(Some(String::new()));
        }
        if input.starts_with(':') {
            return self.handle_meta_command(input);
        }
        if input.starts_with("(require") {
            return self.handle_require(input).map(Some);
        }
        self.handle_wasm_eval(input).map(Some)
    }

    fn handle_require(&mut self, input: &str) -> Result<String, String> {
        let specs = parse_require_specs(input).map_err(|d| d.to_string())?;
        let catalog = self.executor.catalog();
        for spec in &specs {
            // A namespace of effects is an agent's, unless it is the engine's
            // own or a child workflow's.
            let an_agent = matches!(spec.kind, RequireKind::Effects)
                && spec.namespace != runtara_dsl::lisp_steps::CORE_NAMESPACE
                && !spec
                    .namespace
                    .starts_with(runtara_dsl::lisp_steps::WORKFLOW_NAMESPACE_PREFIX);
            if an_agent && catalog.agent(&spec.namespace).is_none() {
                return Err(format!(
                    "unknown agent namespace `{}` (check `:agents` or `:reload`)",
                    spec.namespace
                ));
            }
        }
        let mut loaded = Vec::new();
        for spec in specs {
            if spec.kind.is_builtin() {
                continue;
            }
            let req = ReplRequire::from_spec(&spec);
            let desc = match &req.alias {
                Some(a) => format!("{} as {}", req.namespace, a),
                None => req.namespace.clone(),
            };
            self.requires.retain(|r| r.call_name() != req.call_name());
            self.requires.push(req);
            loaded.push(desc);
        }
        Ok(format!("required: {}", loaded.join(", ")))
    }

    fn session_context(&self) -> ReplSessionContext {
        ReplSessionContext {
            requires: self.requires.clone(),
            helpers: self.helpers.clone(),
            data: self.data.clone(),
            variables: self.variables.clone(),
            locals: self.locals.clone(),
            state: self.state.clone(),
            state_schema: self.state_schema.clone(),
        }
    }

    fn handle_wasm_eval(&mut self, input: &str) -> Result<String, String> {
        let ctx = self.session_context();
        let wrapped = wrap_repl_input(input, &ctx).map_err(|d| d.to_string())?;

        // Pure `(defn- ...)` helper: validated by `wrap_repl_input`, stored in session.
        if let ReplInputKind::Helper { name, source } = wrapped.kind {
            self.helpers
                .retain(|h| helper_name_of(h).as_deref() != Some(name.as_str()));
            self.helpers.push(source);
            return Ok(format!("defined helper `{name}`"));
        }

        let initial_state = if self.state.is_empty() {
            None
        } else {
            Some(
                self.state
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            )
        };

        let run = self.executor.eval_workflow_source(
            &wrapped.lisp_source,
            wrapped.input_data.clone(),
            &self.variables,
            initial_state,
            true,
        )?;
        self.last_trace = run.events;

        let outcome = unwrap_repl_output(run.value, &wrapped, run.state)?;
        if let Some((name, val)) = outcome.binding {
            self.locals.insert(name, val);
        }
        if let Some(new_state) = outcome.state {
            self.state = new_state;
        }
        Ok(serde_json::to_string_pretty(&outcome.value)
            .unwrap_or_else(|_| outcome.value.to_string()))
    }

    fn handle_meta_command(&mut self, input: &str) -> Result<Option<String>, String> {
        let mut parts = input.splitn(2, char::is_whitespace);
        let cmd = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("").trim();

        match cmd {
            ":quit" | ":q" | ":exit" => Ok(None),
            ":help" | ":h" => Ok(Some(HELP_TEXT.to_string())),
            ":agents" => {
                let catalog = self.executor.catalog();
                if catalog.is_empty() {
                    return Ok(Some(
                        "(no agents loaded; pass --agents-dir <dir>)".to_string(),
                    ));
                }
                let mut lines = Vec::new();
                for a in catalog.agents() {
                    let caps: Vec<&str> = a.capabilities.iter().map(|c| c.id.as_str()).collect();
                    lines.push(format!("  {}  [{}]", a.id, caps.join(", ")));
                }
                Ok(Some(lines.join("\n")))
            }
            ":doc" => {
                if rest.is_empty() {
                    return Err("usage: :doc <namespace> or :doc <namespace>/<capability>".into());
                }
                if let Some(doc) = runtara_dsl::lisp_steps::reference::namespace_doc(rest) {
                    return Ok(Some(doc));
                }
                let catalog = self.executor.catalog();
                if let Some((ns_or_alias, cap_id)) = rest.split_once('/') {
                    let ns = self.resolve_ns(ns_or_alias);
                    let cap = catalog
                        .capability(&ns, cap_id)
                        .ok_or_else(|| format!("capability `{ns}/{cap_id}` not found"))?;
                    let mut out = format!(
                        "{ns}/{}\n  {}",
                        cap.id,
                        cap.description.as_deref().unwrap_or("")
                    );
                    for f in &cap.inputs {
                        let req = if f.required { "required" } else { "optional" };
                        out.push_str(&format!("\n  - {}: {} ({req})", f.name, f.type_name));
                    }
                    Ok(Some(out))
                } else {
                    let ns = self.resolve_ns(rest);
                    let agent = catalog
                        .agent(&ns)
                        .ok_or_else(|| format!("agent `{ns}` not found"))?;
                    let mut out = format!("{} — {}", agent.id, agent.description);
                    for c in &agent.capabilities {
                        out.push_str(&format!(
                            "\n  {}/{} — {}",
                            agent.id,
                            c.id,
                            c.description.as_deref().unwrap_or("")
                        ));
                    }
                    Ok(Some(out))
                }
            }
            ":data" => {
                if rest.is_empty() {
                    return Ok(Some(
                        serde_json::to_string_pretty(&self.data).unwrap_or_default(),
                    ));
                }
                let val: Value = serde_json::from_str(rest)
                    .map_err(|e| format!("invalid JSON for :data: {e}"))?;
                self.data = val;
                Ok(Some("data updated".to_string()))
            }
            ":vars" => {
                if rest.is_empty() {
                    return Ok(Some(
                        serde_json::to_string_pretty(&self.variables).unwrap_or_default(),
                    ));
                }
                let val: BTreeMap<String, Value> = serde_json::from_str(rest)
                    .map_err(|e| format!("invalid JSON object for :vars: {e}"))?;
                self.variables = val;
                Ok(Some("variables updated".to_string()))
            }
            ":locals" => {
                if rest == "clear" {
                    self.locals.clear();
                    return Ok(Some("locals cleared".to_string()));
                }
                Ok(Some(
                    serde_json::to_string_pretty(&self.locals).unwrap_or_default(),
                ))
            }
            ":helpers" => {
                if rest == "clear" {
                    self.helpers.clear();
                    return Ok(Some("helpers cleared".to_string()));
                }
                if self.helpers.is_empty() {
                    return Ok(Some("(no helpers defined)".to_string()));
                }
                let names: Vec<String> = self
                    .helpers
                    .iter()
                    .filter_map(|h| helper_name_of(h))
                    .map(|n| format!("  {n}"))
                    .collect();
                Ok(Some(names.join("\n")))
            }
            ":state" => {
                if rest.is_empty() {
                    return Ok(Some(
                        serde_json::to_string_pretty(&self.state).unwrap_or_default(),
                    ));
                }
                let val: BTreeMap<String, Value> = serde_json::from_str(rest)
                    .map_err(|e| format!("invalid JSON object for :state: {e}"))?;
                self.state = val;
                Ok(Some("state updated".to_string()))
            }
            ":load" => {
                if rest.is_empty() {
                    return Err("usage: :load <file.rt>".into());
                }
                let path = PathBuf::from(rest);
                let src = std::fs::read_to_string(&path)
                    .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
                let wf = parse_workflow(&src).map_err(|d| d.to_string())?;
                let catalog = self.executor.catalog();
                let diags = runtara_workflows::lisp_check::check_lisp_workflow_against(
                    &wf,
                    (!catalog.is_empty()).then_some(catalog.as_ref()),
                );
                let errs: Vec<String> = diags
                    .iter()
                    .filter(|d| d.severity == DiagnosticSeverity::Error)
                    .map(ToString::to_string)
                    .collect();
                if !errs.is_empty() {
                    return Err(errs.join("\n"));
                }
                let name = wf.name.clone();
                self.loaded_workflow = Some((path, src));
                Ok(Some(format!("loaded workflow `{name}`")))
            }
            ":run" => {
                let src = if !rest.is_empty() {
                    let path = PathBuf::from(rest);
                    let src = std::fs::read_to_string(&path)
                        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
                    self.loaded_workflow = Some((path, src.clone()));
                    src
                } else if let Some((_, src)) = &self.loaded_workflow {
                    src.clone()
                } else {
                    return Err(
                        "no workflow loaded; use `:run <file.rt>` or `:load <file.rt>`".into(),
                    );
                };
                self.handle_wasm_eval(&src).map(Some)
            }
            ":trace" => {
                if self.last_trace.is_empty() {
                    return Ok(Some("(no step trace recorded yet)".to_string()));
                }
                let lines: Vec<String> = self
                    .last_trace
                    .iter()
                    .map(|(kind, payload)| format!("  [{kind}] {payload}"))
                    .collect();
                Ok(Some(lines.join("\n")))
            }
            ":compile" => {
                let mut cparts = rest.split_whitespace();
                let src_path = cparts
                    .next()
                    .ok_or_else(|| "usage: :compile <file.rt> <out.wasm>".to_string())?;
                let out_path = cparts
                    .next()
                    .ok_or_else(|| "usage: :compile <file.rt> <out.wasm>".to_string())?;
                let runtime_dir = self.executor.runtime_dir().to_path_buf();
                let src = std::fs::read_to_string(src_path)
                    .map_err(|e| format!("failed to read {src_path}: {e}"))?;
                let children = match &self.workflows_dir {
                    Some(dir) => read_child_lisp_sources(dir).map_err(|e| e.to_string())?,
                    None => HashMap::new(),
                };
                let out_file = PathBuf::from(out_path);
                let build_dir = out_file
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| std::path::Path::new("."))
                    .join(".runtara-lisp-build");
                let stem = std::path::Path::new(src_path)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("workflow")
                    .to_string();
                let res = compile_lisp_workflow(
                    &src,
                    &children,
                    LispCompileOptions {
                        output_dir: build_dir,
                        runtime_components_dir: runtime_dir,
                        agents_dirs: self.agents_dirs.clone(),
                        workflow_id: stem,
                        tenant_id: "local".to_string(),
                        version: 1,
                        track_events: false,
                        stdlib: Some(DirectStdlibMode::Fused),
                    },
                )?;
                std::fs::copy(&res.binary_path, &out_file)
                    .map_err(|e| format!("failed to copy compiled wasm to {out_path}: {e}"))?;
                Ok(Some(format!(
                    "compiled {} -> {}",
                    src_path,
                    out_file.display()
                )))
            }
            ":reload" => {
                let count = self.executor.reload().map_err(|e| e.to_string())?;
                Ok(Some(format!("reloaded {count} agent(s)")))
            }
            other => Err(format!("unknown meta-command `{other}` (try `:help`)")),
        }
    }

    fn resolve_ns(&self, ns_or_alias: &str) -> String {
        self.requires
            .iter()
            .find(|r| r.alias.as_deref() == Some(ns_or_alias) || r.namespace == ns_or_alias)
            .map(|r| r.namespace.clone())
            .unwrap_or_else(|| ns_or_alias.to_string())
    }
}

const HELP_TEXT: &str = r#"Runtara Lisp WASM REPL commands (`wf` -> `runtara.core`, `str` -> `runtara.string`, `math` -> `runtara.math`, `time` -> `runtara.time` pre-required):
  (require '[common.utils :as utils])    Import agent or workflow.* namespace
  (def x (+ 1 2))                        Bind a session local variable
  (defn- helper [x] (* x 2))             Register a pure file-local helper
  (utils/country-name-to-iso-code {:country_name "Poland"})  Call a required WASM agent in the sandbox
  (ns my.wf ...) (defn run [data] ...)   Compile & run a workflow inline in Linked WASM
  :agents                                List discovered agent namespaces & capabilities
  :doc <ns>[/<cap>]                      Show agent or capability input schema
  :data [json]                           Show or set `data` input object
  :vars [json]                           Show or set `variables` object
  :locals [clear]                        Show or clear `(def ...)` session locals
  :helpers [clear]                       Show or clear `(defn- ...)` session helpers
  :state [json]                          Show or set persistent workflow `state`
  :load <file.rt>                       Parse & validate a workflow file
  :run [file.rt]                        Compile & execute loaded or specified workflow in WASM
  :trace                                 Show captured step events from last WASM execution
  :compile <file.rt> <out.wasm>         Compile workflow to composed workflow.wasm
  :reload                                Hot-reload agents & child workflows from disk
  :quit                                  Exit REPL"#;

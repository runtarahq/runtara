// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Warm `DirectStdlibMode::Linked` WASM executor for the local `runtara-lisp` CLI
//! and interactive REPL.
//!
//! Every expression, `(def ...)`, inline `(ns ...)` workflow, and `runtara-lisp run`
//! invocation compiles through the exact same `compile_lisp_workflow(..., DirectStdlibMode::Linked)`
//! pipeline and runs inside a warm `wasmtime::Engine` (`WorkflowExecutor` + `WorkflowLimits` +
//! epoch ticker + `CallWithNoRun::for_ephemeral`), giving 100% parity and identical
//! WASM isolation with compiled production workflows.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use runtara_component_host::api_launches::StandaloneControl;
use runtara_component_host::runtime_host::{CallWithNoRun, RuntimeHost};
use runtara_component_host::{
    EngineConfig, InvokeExit, WorkflowExecutor, WorkflowLimits, WorkflowRunSpec, build_engine,
    spawn_epoch_ticker,
};
use runtara_dsl::agent_meta::AgentCatalog;
use runtara_dsl::lisp_steps::parse_workflow;
use runtara_dsl::lisp_steps::repl_wrap::find_ephemeral_disallowed_primitive;
use runtara_workflows::direct_wasm::DirectStdlibMode;
use runtara_workflows::lisp_compile::{
    LispCompileOptions, compile_lisp_workflow, discover_lisp_agents,
};
use serde_json::{Value, json};

/// Default memory cap for local REPL WASM execution (128 MiB).
pub const DEFAULT_REPL_MEMORY_BYTES: usize = 128 * 1024 * 1024;
/// Default wall-clock timeout for local REPL WASM execution (30s).
pub const DEFAULT_REPL_TIMEOUT: Duration = Duration::from_secs(30);

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// RAII temporary build directory removed immediately after reading the compiled `.wasm`.
struct TempBuildDir(PathBuf);

impl TempBuildDir {
    fn new() -> Self {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("runtara-lisp-repl-{}-{seq}", std::process::id()));
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempBuildDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Structured output of one ephemeral Linked-WASM REPL evaluation.
#[derive(Debug, Clone)]
pub struct WasmReplEvalOutput {
    pub value: Value,
    pub state: Option<BTreeMap<String, Value>>,
    pub events: Vec<(String, Value)>,
    pub compile_ms: f64,
    pub exec_ms: f64,
}

/// Warm WASM executor for local REPL and `runtara-lisp run`.
pub struct WasmReplExecutor {
    rt_handle: tokio::runtime::Handle,
    executor: Arc<WorkflowExecutor>,
    agents_dirs: Vec<PathBuf>,
    runtime_dir: PathBuf,
    workflows_dir: Option<PathBuf>,
    catalog: Arc<AgentCatalog>,
    child_sources: HashMap<String, String>,
    pub limits: WorkflowLimits,
    pub timeout: Duration,
}

impl WasmReplExecutor {
    /// Create a warm WASM REPL executor backed by a persistent `wasmtime::Engine`
    /// with epoch interruption and `runtara_workflow_stdlib.wasm` linked once in memory.
    pub fn new(
        rt_handle: tokio::runtime::Handle,
        agents_dirs: Vec<PathBuf>,
        runtime_components_dir: Option<PathBuf>,
        workflows_dir: Option<PathBuf>,
    ) -> Result<Self> {
        let runtime_dir = resolve_runtime_dir(runtime_components_dir, &agents_dirs)?;

        let engine = build_engine(&EngineConfig::default())?;
        spawn_epoch_ticker(Arc::clone(&engine));
        let executor = WorkflowExecutor::new(engine)?;
        executor.set_workflow_stdlib_source(runtara_component_host::stdlib_link::from_dir(
            runtime_dir.clone(),
        ));

        let catalog = load_catalog(&agents_dirs)?;
        let child_sources = match workflows_dir.as_deref() {
            Some(dir) => read_child_lisp_sources(dir)?,
            None => HashMap::new(),
        };

        let limits = WorkflowLimits {
            max_memory_bytes: DEFAULT_REPL_MEMORY_BYTES,
            ..Default::default()
        };

        Ok(Self {
            rt_handle,
            executor: Arc::new(executor),
            agents_dirs,
            runtime_dir,
            workflows_dir,
            catalog,
            child_sources,
            limits,
            timeout: DEFAULT_REPL_TIMEOUT,
        })
    }

    /// Hot-reload agent metadata from `--agents-dir`s and `.rt` child
    /// workflows from `--workflows-dir`.
    pub fn reload(&mut self) -> Result<usize> {
        self.catalog = load_catalog(&self.agents_dirs)?;
        if let Some(dir) = self.workflows_dir.as_deref() {
            self.child_sources = read_child_lisp_sources(dir)?;
        }
        Ok(self.catalog.len())
    }

    /// Return the live `AgentCatalog` discovered from `--agents-dir`s.
    pub fn catalog(&self) -> Arc<AgentCatalog> {
        Arc::clone(&self.catalog)
    }

    /// Return the resolved directory containing `runtara_workflow_stdlib.wasm`.
    pub fn runtime_dir(&self) -> &Path {
        &self.runtime_dir
    }

    /// Register an in-memory child workflow source for `(require [workflow.<id> :as ...])`.
    pub fn register_child_source(&mut self, id: impl Into<String>, source: impl Into<String>) {
        self.child_sources.insert(id.into(), source.into());
    }

    /// Compile `lisp_source` in `DirectStdlibMode::Linked` and execute it inside the
    /// warm Wasmtime sandbox under `self.limits` and `self.timeout`.
    pub fn eval_workflow_source(
        &self,
        lisp_source: &str,
        data: Value,
        variables: &BTreeMap<String, Value>,
        initial_state: Option<serde_json::Map<String, Value>>,
        track_events: bool,
    ) -> Result<WasmReplEvalOutput, String> {
        let parsed = parse_workflow(lisp_source).map_err(|d| d.to_string())?;
        if let Some(prim) = find_ephemeral_disallowed_primitive(&parsed) {
            return Err(format!(
                "`{prim}` parks a durable run and cannot execute in the ephemeral REPL"
            ));
        }

        let build_dir = TempBuildDir::new();
        let compile_start = Instant::now();
        let compiled = compile_lisp_workflow(
            lisp_source,
            &self.child_sources,
            LispCompileOptions {
                output_dir: build_dir.path().to_path_buf(),
                runtime_components_dir: self.runtime_dir.clone(),
                agents_dirs: self.agents_dirs.clone(),
                workflow_id: "repl".to_string(),
                tenant_id: "local".to_string(),
                version: 1,
                track_events,
                stdlib: Some(DirectStdlibMode::Linked),
            },
        )?;
        let wasm_bytes = std::fs::read(&compiled.binary_path)
            .map_err(|e| format!("failed to read compiled REPL wasm: {e}"))?;
        drop(build_dir);
        let compile_ms = compile_start.elapsed().as_secs_f64() * 1000.0;

        let guest_input = serde_json::to_vec(&json!({
            "data": data,
            "variables": variables,
        }))
        .map_err(|e| format!("failed to serialize REPL input: {e}"))?;

        let executor = Arc::clone(&self.executor);
        let limits = self.limits.clone();
        let timeout = self.timeout;
        let exec_start = Instant::now();
        let (exit, state_snap, raw_events) = self.rt_handle.block_on(async move {
            let prepared = executor
                .prepare_from_bytes(wasm_bytes)
                .await
                .map_err(|e| format!("failed to prepare REPL component: {e:#}"))?;
            let call_runtime = Arc::new(CallWithNoRun::for_ephemeral(
                initial_state,
                track_events,
                StandaloneControl::Denied,
            ));
            let runtime_dyn: Arc<dyn RuntimeHost> = call_runtime.clone();
            let spec = WorkflowRunSpec {
                trusted_tenant: Some("local".to_string()),
                trusted_instance: Some("repl-local".to_string()),
                env: HashMap::new(),
                stderr: None,
                timeout,
                cancel: None,
                limits,
                runtime: Some(runtime_dyn),
            };
            let run = executor
                .execute_prepared_invoke(&prepared, spec, guest_input)
                .await;
            Ok::<_, String>((
                run.exit,
                call_runtime.state_snapshot(),
                call_runtime.take_events(),
            ))
        })?;
        let exec_ms = exec_start.elapsed().as_secs_f64() * 1000.0;

        match exit {
            InvokeExit::Completed(bytes) => {
                let value: Value = serde_json::from_slice(&bytes)
                    .map_err(|e| format!("REPL guest returned invalid JSON: {e}"))?;
                let state = state_snap.map(|m| m.into_iter().collect());
                let events = raw_events
                    .into_iter()
                    .map(|(kind, payload)| {
                        let parsed = serde_json::from_slice(&payload).unwrap_or_else(|_| {
                            Value::String(String::from_utf8_lossy(&payload).into_owned())
                        });
                        (kind, parsed)
                    })
                    .collect();
                Ok(WasmReplEvalOutput {
                    value,
                    state,
                    events,
                    compile_ms,
                    exec_ms,
                })
            }
            InvokeExit::Failed(err) => Err(format!("{}: {}", err.code, err.message)),
            InvokeExit::Suspended(_) => {
                Err("TEST_SUSPENDED: ephemeral REPL cannot suspend or sleep durably".to_string())
            }
            InvokeExit::Trapped { reason } => Err(format!("TRAPPED: {reason}")),
            InvokeExit::Timeout => Err(format!(
                "TIMEOUT: REPL execution exceeded {}s limit",
                self.timeout.as_secs()
            )),
            InvokeExit::Cancelled | InvokeExit::CleanupAborted => {
                Err("CANCELLED: REPL execution was cancelled".to_string())
            }
        }
    }
}

fn load_catalog(agents_dirs: &[PathBuf]) -> Result<Arc<AgentCatalog>> {
    if agents_dirs.is_empty() {
        return Ok(Arc::new(AgentCatalog::new()));
    }
    let discovered =
        discover_lisp_agents(agents_dirs).map_err(|e| anyhow::anyhow!("discover agents: {e}"))?;
    let catalog =
        AgentCatalog::from_agents(discovered.into_iter().map(|a| a.namespace_info).collect());
    Ok(Arc::new(catalog))
}

fn resolve_runtime_dir(explicit: Option<PathBuf>, agents_dirs: &[PathBuf]) -> Result<PathBuf> {
    if let Some(dir) = explicit {
        return Ok(dir);
    }
    for var in [
        "RUNTARA_DIRECT_WASM_COMPONENTS_DIR",
        "RUNTARA_AGENT_COMPONENTS_DIR",
    ] {
        if let Ok(val) = std::env::var(var)
            && !val.trim().is_empty()
        {
            let p = PathBuf::from(val);
            if p.join("runtara_workflow_stdlib.wasm").exists() {
                return Ok(p);
            }
        }
    }
    for dir in agents_dirs {
        if dir.join("runtara_workflow_stdlib.wasm").exists() {
            return Ok(dir.clone());
        }
    }
    // Convenience fallback for local workspace checkouts.
    let workspace_release = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .map(|root| root.join("target/wasm32-wasip2/release"));
    if let Some(dir) = workspace_release
        && dir.join("runtara_workflow_stdlib.wasm").exists()
    {
        return Ok(dir);
    }
    anyhow::bail!(
        "runtara_workflow_stdlib.wasm not found; pass --runtime-dir <dir> or set \
         RUNTARA_AGENT_COMPONENTS_DIR (run `RUNTARA_ONLY_WORKFLOW_COMPONENTS=1 ./scripts/build-agent-components.sh`)"
    )
}

/// Read raw `.rt` child workflow sources from `dir` for compilation.
pub fn read_child_lisp_sources(dir: &Path) -> Result<HashMap<String, String>> {
    let mut map = HashMap::new();
    for entry in
        std::fs::read_dir(dir).with_context(|| format!("read workflows dir {}", dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if !matches!(path.extension().and_then(|s| s.to_str()), Some("rt")) {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let src = std::fs::read_to_string(&path)
            .with_context(|| format!("read child workflow {}", path.display()))?;
        map.insert(stem.to_string(), src);
    }
    Ok(map)
}

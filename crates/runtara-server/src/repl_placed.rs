// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Ephemeral WASM Lisp REPL evaluation, placed on the workflow runner with no
//! durable run or approval behind it.
//!
//! Every REPL input goes through the exact same pipeline as a compiled
//! production workflow:
//! 1. Wrap expression / `(def ...)` / inline workflow via [`runtara_dsl::lisp_steps::repl_wrap::wrap_repl_input`].
//! 2. Reject durable-parking primitives (`wf/wait-for-signal`, `wf/wait-for-instances`).
//! 3. Load any embedded Lisp child workflows and verify each against
//!    [`crate::engine::approvals`] so tampered/unapproved children never run.
//! 4. Run full closure validation (through `validation_placed` / `validation_sandbox`).
//! 5. Enforce tenant agent allowlist entitlements and static connection ownership.
//! 6. Compile via [`crate::compile_executor::compile_lisp`] (`DirectStdlibMode::Linked`
//!    whenever the runner links the workflow stdlib) in the existing compile sandbox.
//! 7. Execute inside the workflow runner via [`Runner::test_elsewhere`] under tight
//!    REPL memory/timeout bounds, with sealed host credentials and in-memory state.
//!
//! Ephemeral REPL artifacts are NEVER inserted into `workflow_definitions` or
//! `engine/approvals.rs`, so no trigger, schedule, or other caller can ever invoke them.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use runtara_dsl::agent_meta::{AgentCatalog, CONTROL_AGENT_ID, canonical_agent_id};
use runtara_dsl::lisp_steps::parse_workflow;
use runtara_dsl::lisp_steps::repl_wrap::{
    ReplInputKind, ReplSessionContext, find_ephemeral_disallowed_primitive, unwrap_repl_output,
    wrap_repl_input,
};
use runtara_environment::runner::{Runner, TestElsewhere, TestedElsewhere};
use runtara_lisp::{Diagnostic, Span};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::api::dto::repl::{
    ReplBindingUpdate, ReplEvalError, ReplEvalRequest, ReplEvalResponse, ReplTraceEvent,
};
use crate::api::utils::connection_validation::{
    ConnectionRef, validate_lisp_connections_with_candidates,
};

/// Default memory cap for an ephemeral REPL guest (128 MiB).
const DEFAULT_REPL_MEMORY_MB: u64 = 128;
/// Hard ceiling for `RUNTARA_REPL_MEMORY_MB` (512 MiB).
const MAX_REPL_MEMORY_MB: u64 = 512;
/// Default wall-clock timeout per REPL eval (30s).
const DEFAULT_REPL_TIMEOUT_SECS: u64 = 30;
/// Hard ceiling for per-request timeout overrides (60s).
const MAX_REPL_TIMEOUT_SECS: u64 = 60;
/// Default concurrent ephemeral REPL evaluations per engine process.
const DEFAULT_MAX_CONCURRENT_REPL: usize = 4;
/// Default per-tenant REPL evals per 60s sliding window.
const DEFAULT_RATE_LIMIT_PER_MIN: usize = 60;
/// Sliding rate-limit window duration.
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);

struct Placement {
    runner: Arc<dyn Runner>,
    artifacts: Arc<dyn runtara_artifact_store::ArtifactStore>,
}

static PLACED: OnceLock<Placement> = OnceLock::new();

/// The runner and artifact store ephemeral guests are placed on, once up.
pub(crate) fn placement() -> Option<(
    Arc<dyn Runner>,
    Arc<dyn runtara_artifact_store::ArtifactStore>,
)> {
    PLACED
        .get()
        .map(|p| (p.runner.clone(), p.artifacts.clone()))
}
static REPL_SEMAPHORE: OnceLock<Semaphore> = OnceLock::new();
static RATE_LIMITER: OnceLock<Mutex<HashMap<String, VecDeque<Instant>>>> = OnceLock::new();

/// Register the workflow runner and artifact store for ephemeral REPL execution.
///
/// Called unconditionally from [`crate::embedded_runtara::EmbeddedRuntara::start`]
/// so ephemeral REPL eval works identically on both `EmbeddedWasmRunner` and
/// `ProviderRunner` (`runtara-executor` / `runtara-run`).
pub fn runner_is_up(
    runner: Arc<dyn Runner>,
    artifacts: Arc<dyn runtara_artifact_store::ArtifactStore>,
) {
    let _ = PLACED.set(Placement { runner, artifacts });
}

pub(crate) fn repl_semaphore() -> &'static Semaphore {
    REPL_SEMAPHORE.get_or_init(|| {
        let max = std::env::var("RUNTARA_REPL_MAX_CONCURRENT")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_MAX_CONCURRENT_REPL);
        Semaphore::new(max)
    })
}

pub(crate) fn repl_memory_bytes() -> u64 {
    let mb = std::env::var("RUNTARA_REPL_MEMORY_MB")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_REPL_MEMORY_MB)
        .min(MAX_REPL_MEMORY_MB);
    mb * 1024 * 1024
}

pub(crate) fn repl_timeout(requested: Option<u64>) -> Duration {
    let max_secs = std::env::var("RUNTARA_REPL_MAX_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(MAX_REPL_TIMEOUT_SECS);
    let secs = requested
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_REPL_TIMEOUT_SECS)
        .min(max_secs);
    Duration::from_secs(secs)
}

fn rate_limit_per_min() -> usize {
    std::env::var("RUNTARA_REPL_RATE_LIMIT_PER_MIN")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_RATE_LIMIT_PER_MIN)
}

pub(crate) fn check_rate_limit(tenant_id: &str) -> Result<(), ReplEvalError> {
    let limit = rate_limit_per_min();
    let map = RATE_LIMITER.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = Instant::now();
    let window = guard.entry(tenant_id.to_owned()).or_default();
    while window
        .front()
        .is_some_and(|t| now.saturating_duration_since(*t) >= RATE_LIMIT_WINDOW)
    {
        window.pop_front();
    }
    if window.len() >= limit {
        let retry_after = window
            .front()
            .map(|oldest| {
                RATE_LIMIT_WINDOW
                    .saturating_sub(now.saturating_duration_since(*oldest))
                    .as_secs()
                    .max(1)
            })
            .unwrap_or(1);
        return Err(ReplEvalError::RateLimitExceeded(retry_after));
    }
    window.push_back(now);
    Ok(())
}

fn stdlib_mode_label(mode: runtara_workflows::direct_wasm::DirectStdlibMode) -> String {
    match mode {
        runtara_workflows::direct_wasm::DirectStdlibMode::Linked => "linked".to_owned(),
        runtara_workflows::direct_wasm::DirectStdlibMode::Fused => "fused".to_owned(),
    }
}

fn failed_diagnostics_response(
    diagnostics: Vec<Diagnostic>,
    error: String,
    stdlib_mode: String,
) -> ReplEvalResponse {
    ReplEvalResponse {
        success: false,
        value: None,
        binding: None,
        helper_added: None,
        state: None,
        trace: Vec::new(),
        diagnostics,
        error: Some(error),
        compile_ms: 0.0,
        exec_ms: 0.0,
        stdlib_mode,
    }
}

fn check_ephemeral_primitives(wf: &runtara_lisp::ast::LispWorkflow) -> Result<(), ReplEvalError> {
    if let Some(prim) = find_ephemeral_disallowed_primitive(wf) {
        return Err(ReplEvalError::InvalidInput(format!(
            "`{prim}` parks a durable run and cannot execute in the ephemeral REPL"
        )));
    }
    Ok(())
}

/// Evaluate one Runtara Lisp REPL request for `tenant_id` in the isolated
/// WASM sandbox.
pub async fn eval_lisp_repl(
    tenant_id: &str,
    req: ReplEvalRequest,
    pool: &sqlx::PgPool,
    catalog: Arc<AgentCatalog>,
    tenant_connections: &[ConnectionRef],
) -> Result<ReplEvalResponse, ReplEvalError> {
    check_rate_limit(tenant_id)?;

    let stdlib_mode = match PLACED.get() {
        Some(p) if p.runner.links_workflow_stdlib() => {
            runtara_workflows::direct_wasm::DirectStdlibMode::current()
        }
        Some(_) => runtara_workflows::direct_wasm::DirectStdlibMode::Fused,
        None => crate::compile_executor::workflow_stdlib(),
    };
    let stdlib_label = stdlib_mode_label(stdlib_mode);

    // 1. Wrap REPL snippet / (def ...) / (defn- ...) / inline workflow.
    let session_ctx = ReplSessionContext {
        requires: req.requires.clone(),
        helpers: req.helpers.clone(),
        data: req.data.clone(),
        variables: req.variables.clone(),
        locals: req.locals.clone(),
        state: req.state.clone(),
        state_schema: req.state_schema.clone(),
    };
    let wrapped = match wrap_repl_input(&req.source, &session_ctx) {
        Ok(wrapped) => wrapped,
        Err(diag) => {
            let msg = diag.to_string();
            return Ok(failed_diagnostics_response(vec![diag], msg, stdlib_label));
        }
    };

    // Pure (defn- ...) helper registration needs no compilation or execution.
    if let ReplInputKind::Helper { name, .. } = wrapped.kind {
        return Ok(ReplEvalResponse {
            success: true,
            value: None,
            binding: None,
            helper_added: Some(name),
            state: None,
            trace: Vec::new(),
            diagnostics: Vec::new(),
            error: None,
            compile_ms: 0.0,
            exec_ms: 0.0,
            stdlib_mode: stdlib_label,
        });
    }

    // 2. Parse wrapped workflow AST & reject durable-parking primitives.
    let parsed_root = match parse_workflow(&wrapped.lisp_source) {
        Ok(wf) => wf,
        Err(diag) => {
            let msg = diag.to_string();
            return Ok(failed_diagnostics_response(vec![diag], msg, stdlib_label));
        }
    };
    check_ephemeral_primitives(&parsed_root)?;

    // 3. Load embedded child workflows (if any) and verify engine/approvals.rs.
    let loaded_children =
        if runtara_dsl::lisp_steps::summary::collect_embed_steps(&parsed_root).is_empty() {
            Vec::new()
        } else {
            crate::compiler::child_workflows::load_lisp_child_workflows(
                pool,
                tenant_id,
                "__repl__",
                1,
                &parsed_root,
            )
            .await
            .map_err(ReplEvalError::InvalidInput)?
        };

    let mut parsed_children = Vec::with_capacity(loaded_children.len());
    for child in &loaded_children {
        if let Some(approvals) = crate::engine::approvals::installed() {
            let verdict = approvals
                .verdict(
                    tenant_id,
                    &child.workflow_ref.workflow_id,
                    child.workflow_ref.version,
                    None,
                )
                .await
                .map_err(|e| {
                    ReplEvalError::ExecutionFailed(format!("approval check failed: {e}"))
                })?;
            if verdict == crate::engine::approvals::Verdict::Refuse {
                return Err(ReplEvalError::NotApproved(format!(
                    "embedded child workflow '{}' version {} is not approved: {}",
                    child.workflow_ref.workflow_id,
                    child.workflow_ref.version,
                    crate::engine::approvals::NOT_APPROVED,
                )));
            }
        }
        let cwf = parse_workflow(&child.lisp_source).map_err(|d| {
            ReplEvalError::InvalidInput(format!(
                "child workflow '{}' parse error: {d}",
                child.workflow_ref.workflow_id
            ))
        })?;
        check_ephemeral_primitives(&cwf)?;
        parsed_children.push(cwf);
    }

    // 4. Full closure validation (sandboxed / placed validator, same as save/compile).
    let closure_children: Vec<runtara_workflows::LispClosureChild> = loaded_children
        .iter()
        .map(|c| runtara_workflows::LispClosureChild {
            workflow_id: c.workflow_ref.workflow_id.clone(),
            version: c.workflow_ref.version,
            lisp_source: c.lisp_source.clone(),
        })
        .collect();
    let report = if crate::validation_placed::installed() {
        let vreq = runtara_workflows::ClosureValidationRequest {
            root_workflow_id: "__repl__".to_owned(),
            root: runtara_dsl::ExecutionGraph::default(),
            catalog: (*catalog).clone(),
            children: Vec::new(),
            lisp: Some(runtara_workflows::LispClosureValidationInput {
                root_source: wrapped.lisp_source.clone(),
                children: closure_children,
            }),
        };
        crate::validation_placed::validate(tenant_id, &vreq)
            .await
            .map_err(ReplEvalError::ExecutionFailed)?
    } else {
        crate::validation_sandbox::validate_lisp_workflow_closure(
            "__repl__",
            &wrapped.lisp_source,
            &catalog,
            &closure_children,
        )
    };
    if !report.is_ok() {
        let all_errors: Vec<&runtara_workflows::ValidationError> = report
            .root
            .errors
            .iter()
            .chain(report.children.iter().flat_map(|c| c.result.errors.iter()))
            .collect();
        let diags: Vec<Diagnostic> = all_errors
            .iter()
            .map(|e| Diagnostic::error(e.code(), e.to_string(), Span::default()))
            .collect();
        let summary = all_errors
            .iter()
            .map(|e| format!("[{}] {}", e.code(), e))
            .collect::<Vec<_>>()
            .join("; ");
        return Ok(failed_diagnostics_response(diags, summary, stdlib_label));
    }

    // 5. Tenant per-agent entitlement allowlist check.
    let snapshot = crate::config::entitlements_for(tenant_id);
    let exempt_agents = crate::workflow_agents::published_agent_ids(tenant_id);
    if let Err(denial) = crate::middleware::entitlement::walk_lisp_closure_for_agents(
        &snapshot,
        &parsed_root,
        parsed_children.iter(),
        &exempt_agents,
    ) {
        return Err(ReplEvalError::EntitlementDenied(
            denial
                .json_body()
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("agent is not enabled for this tenant")
                .to_owned(),
        ));
    }

    // 6. Static connection tenant-ownership check across root + children.
    let mut conn_issues =
        validate_lisp_connections_with_candidates(&parsed_root, tenant_connections, &catalog);
    for cwf in &parsed_children {
        conn_issues.extend(validate_lisp_connections_with_candidates(
            cwf,
            tenant_connections,
            &catalog,
        ));
    }
    if !conn_issues.is_empty() {
        let msg = conn_issues
            .iter()
            .map(|i| i.message.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        return Err(ReplEvalError::InvalidInput(msg));
    }

    // 7. Ensure runner is available and acquire bounded concurrency permit.
    let placement = PLACED
        .get()
        .ok_or_else(|| ReplEvalError::ServiceUnavailable("REPL runner is not ready yet".into()))?;
    let _permit = repl_semaphore()
        .acquire()
        .await
        .map_err(|_| ReplEvalError::ServiceUnavailable("REPL runner is shutting down".into()))?;

    // 8. Compile in the existing sandboxed compiler (DirectStdlibMode::Linked when supported).
    let components_dir = crate::config::direct_wasm_components_dir().ok_or_else(|| {
        ReplEvalError::ServiceUnavailable("no components directory is configured".into())
    })?;
    let output_dir =
        std::env::temp_dir().join(format!("runtara-repl-{}", uuid::Uuid::new_v4().simple()));
    let compile_children: Vec<runtara_workflows::compile_request::RequestLispChild> =
        loaded_children
            .into_iter()
            .map(|c| runtara_workflows::compile_request::RequestLispChild {
                step_id: c.step_id,
                workflow_id: c.workflow_ref.workflow_id,
                version_requested: c.version_requested,
                version_resolved: c.workflow_ref.version,
                lisp_source: c.lisp_source,
            })
            .collect();
    let compile_input = runtara_workflows::compile_request::LispCompilationInput {
        tenant_id: tenant_id.to_owned(),
        workflow_id: "__repl__".to_owned(),
        version: 1,
        lisp_source: wrapped.lisp_source.clone(),
        track_events: req.trace,
        child_workflows: compile_children,
        agent_catalog: Some(catalog),
        agent_slug: None,
        dry_run: None,
    };
    let options = runtara_workflows::DirectWorkflowCompileOptions {
        output_dir: output_dir.clone(),
        components_dir,
        extra_component_dirs: Some(crate::workflow_agents::staging_dir(tenant_id))
            .filter(|staged| staged.is_dir())
            .into_iter()
            .collect(),
        source_checksum: None,
        stdlib: Some(stdlib_mode),
    };

    let compile_start = Instant::now();
    let built = tokio::task::spawn_blocking(move || {
        crate::compile_executor::compile_lisp(compile_input, options)
    })
    .await
    .map_err(|e| ReplEvalError::ExecutionFailed(format!("REPL compile task panicked: {e}")));
    let wasm_bytes = match built {
        Ok(Ok(built)) => tokio::fs::read(&built.binary_path)
            .await
            .map_err(|e| ReplEvalError::ExecutionFailed(format!("read compiled REPL wasm: {e}"))),
        Ok(Err(e)) => Err(ReplEvalError::ExecutionFailed(format!(
            "REPL compilation failed: {e}"
        ))),
        Err(e) => Err(e),
    };
    let _ = tokio::fs::remove_dir_all(&output_dir).await;
    let compile_ms = compile_start.elapsed().as_secs_f64() * 1000.0;
    let wasm_bytes = wasm_bytes?;

    // Store ephemeral bytes for the runner fetch ONLY — never in workflow_definitions or approvals.
    let artifact =
        placement.artifacts.put(&wasm_bytes).await.map_err(|e| {
            ReplEvalError::ExecutionFailed(format!("stage ephemeral artifact: {e}"))
        })?;

    let acts_for_tenant = runtara_dsl::lisp_steps::summary::collect_agent_ids(&parsed_root)
        .into_iter()
        .chain(
            parsed_children
                .iter()
                .flat_map(|c| runtara_dsl::lisp_steps::summary::collect_agent_ids(&c)),
        )
        .any(|id| canonical_agent_id(&id) == CONTROL_AGENT_ID);

    let guest_input = serde_json::to_vec(&json!({
        "data": wrapped.input_data,
        "variables": req.variables,
    }))
    .map_err(|e| ReplEvalError::InvalidInput(format!("serialize REPL input: {e}")))?;

    let initial_state = if req.state.is_empty() {
        None
    } else {
        Some(
            req.state
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        )
    };

    // 9. Execute inside the workflow runner with tight REPL memory & timeout limits.
    let exec_start = Instant::now();
    let tested = placement
        .runner
        .test_elsewhere(TestElsewhere {
            tenant_id: tenant_id.to_owned(),
            artifact,
            input: guest_input,
            acts_for_tenant,
            memory_bytes: repl_memory_bytes(),
            timeout: repl_timeout(req.timeout_secs),
            initial_state,
            track_events: req.trace,
            dry_run: None,
        })
        .await
        .ok_or_else(|| {
            ReplEvalError::ServiceUnavailable(
                "active runner does not support ephemeral eval".into(),
            )
        })?
        .map_err(ReplEvalError::ExecutionFailed)?;
    let exec_ms = exec_start.elapsed().as_secs_f64() * 1000.0;

    match tested {
        TestedElsewhere::Completed {
            output,
            state,
            events,
            ..
        } => {
            let raw_output: Value = serde_json::from_slice(&output).map_err(|e| {
                ReplEvalError::ExecutionFailed(format!("REPL guest output is not valid JSON: {e}"))
            })?;
            let host_state = state.map(|map| map.into_iter().collect::<BTreeMap<_, _>>());
            let outcome = unwrap_repl_output(raw_output, &wrapped, host_state)
                .map_err(|e| ReplEvalError::ExecutionFailed(format!("unwrap REPL output: {e}")))?;
            let binding = outcome
                .binding
                .map(|(name, value)| ReplBindingUpdate { name, value });
            let trace = events
                .into_iter()
                .map(|(kind, bytes)| {
                    let payload = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
                        Value::String(String::from_utf8_lossy(&bytes).into_owned())
                    });
                    ReplTraceEvent { kind, payload }
                })
                .collect();
            Ok(ReplEvalResponse {
                success: true,
                value: Some(outcome.value),
                binding,
                helper_added: None,
                state: outcome.state,
                trace,
                diagnostics: Vec::new(),
                error: None,
                compile_ms,
                exec_ms,
                stdlib_mode: stdlib_label,
            })
        }
        TestedElsewhere::Failed { code, message, .. } => {
            let err_msg = if code.is_empty() {
                message
            } else {
                format!("{code}: {message}")
            };
            Ok(ReplEvalResponse {
                success: false,
                value: None,
                binding: None,
                helper_added: None,
                state: None,
                trace: Vec::new(),
                diagnostics: Vec::new(),
                error: Some(err_msg),
                compile_ms,
                exec_ms,
                stdlib_mode: stdlib_label,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_ephemeral_disallowed_parking_primitives() {
        let ctx = ReplSessionContext::default();
        let wrapped =
            wrap_repl_input("(wf/wait-for-signal {:timeout-ms 1000})", &ctx).expect("wrap");
        let wf = parse_workflow(&wrapped.lisp_source).expect("parse");
        let err = check_ephemeral_primitives(&wf).unwrap_err();
        assert!(
            matches!(err, ReplEvalError::InvalidInput(ref m) if m.contains("wf/wait-for-signal")),
            "expected InvalidInput for wf/wait-for-signal, got {err:?}"
        );
    }

    #[test]
    fn allows_pure_and_state_primitives_in_ephemeral_repl() {
        let ctx = ReplSessionContext::default();
        let wrapped =
            wrap_repl_input("(do (wf/set-state {:n 1}) (wf/get-state))", &ctx).expect("wrap");
        let wf = parse_workflow(&wrapped.lisp_source).expect("parse");
        assert!(check_ephemeral_primitives(&wf).is_ok());
    }

    #[test]
    fn rate_limiter_enforces_per_tenant_ceiling() {
        let tenant = format!("repl-rate-test-{}", uuid::Uuid::new_v4().simple());
        let limit = rate_limit_per_min();
        for _ in 0..limit {
            assert!(check_rate_limit(&tenant).is_ok());
        }
        let err = check_rate_limit(&tenant).unwrap_err();
        assert!(matches!(err, ReplEvalError::RateLimitExceeded(secs) if secs >= 1));
    }

    #[test]
    fn repl_timeout_is_clamped_to_ceiling() {
        assert_eq!(
            repl_timeout(None),
            Duration::from_secs(DEFAULT_REPL_TIMEOUT_SECS)
        );
        assert_eq!(repl_timeout(Some(5)), Duration::from_secs(5));
        assert_eq!(
            repl_timeout(Some(9999)),
            Duration::from_secs(MAX_REPL_TIMEOUT_SECS)
        );
        assert_eq!(
            repl_timeout(Some(0)),
            Duration::from_secs(DEFAULT_REPL_TIMEOUT_SECS)
        );
    }
}

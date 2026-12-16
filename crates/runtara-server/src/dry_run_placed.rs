// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Dry runs, placed on the workflow runner as the ephemeral REPL's guests are.
//!
//! The source goes through the same checks as the REPL's (closure
//! validation, static connections), and runs on the runner as a real run
//! does. A saved version runs the artifact the engine compiled and approved
//! for it, where it has one of this lowering in the artifact store; any other
//! source (one given inline, or a version with no such artifact yet) is
//! compiled exactly as a save compiles it, which makes the same bytes. Its
//! host says it is a dry run, so the runtime asks it for each agent call's
//! answer: the mock table, a virtual clock, and in-memory state. Nothing is
//! stored: no workflow version, approval, run row or checkpoint.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

use runtara_dsl::agent_meta::{AgentCatalog, CONTROL_AGENT_ID, canonical_agent_id};
use runtara_dsl::lisp_steps::parse_workflow;
use runtara_environment::runner::{
    DryRunBlobFixture, DryRunCapability, DryRunSetup, TestElsewhere, TestedElsewhere, UnmockedMode,
};
use serde_json::{Value, json};

use crate::api::dto::dry_run::{DryRunRequest, DryRunResponse, DryRunTraceEntry, Unmocked};
use crate::api::dto::repl::ReplEvalError;
use crate::api::utils::connection_validation::{
    ConnectionRef, validate_lisp_connections_with_candidates,
};

/// The workflow id a dry-run guest is compiled under.
const DRY_RUN_WORKFLOW_ID: &str = "__dry_run__";

/// The artifact of the saved `version` of `workflow_id` that a run of it
/// would run: the image the engine compiled from the definition it approved
/// (its own record, `workflow_approvals`, and not the server database's
/// word), made by this lowering, and still in the artifact store. `None`
/// where there is none yet, and the version is compiled for the dry run.
async fn stored_artifact(
    tenant_id: &str,
    workflow_id: &str,
    version: i32,
    runtime: Option<&crate::runtime_client::RuntimeClient>,
) -> Option<runtara_artifact_store::Digest> {
    use crate::engine::approvals::{Verdict, installed};
    let (approvals, runtime) = (installed()?, runtime?);
    let approved = approvals
        .approval(tenant_id, workflow_id, version)
        .await
        .ok()??
        .image_id?;
    let verdict = approvals
        .verdict(tenant_id, workflow_id, version, Some(&approved))
        .await
        .ok()?;
    if verdict != Verdict::Run {
        return None;
    }
    // Present in the artifact store, or `None`.
    let (image, digest) = runtime
        .image_with_artifact(&approved, tenant_id)
        .await
        .ok()??;
    runs_as_stored(&verdict, image_lowering(&image)).then_some(digest)
}

/// The lowering an image was made by, as it records it.
fn image_lowering(image: &crate::runtime_types::ImageSummary) -> Option<&str> {
    image
        .metadata
        .as_ref()?
        .pointer("/workflow/loweringMode")?
        .as_str()
}

/// Whether an approved version's image, with `verdict` from the engine's
/// records and made by `lowering`, is what a dry run of the version runs:
/// the version runs from it (`Verdict::Run`), and this lowering made it. An
/// image of another lowering is not served to a run either: it is built
/// again.
fn runs_as_stored(verdict: &crate::engine::approvals::Verdict, lowering: Option<&str>) -> bool {
    *verdict == crate::engine::approvals::Verdict::Run
        && lowering == Some(crate::config::workflow_lowering_tag().as_str())
}

/// Dry-run `request.source` for `tenant_id`, or, where the request gives no
/// source, the saved version `request.workflow_id` / `request.version` names.
pub async fn dry_run(
    tenant_id: &str,
    request: DryRunRequest,
    pool: &sqlx::PgPool,
    runtime: Option<&crate::runtime_client::RuntimeClient>,
    catalog: Arc<AgentCatalog>,
    tenant_connections: &[ConnectionRef],
) -> Result<DryRunResponse, ReplEvalError> {
    crate::repl_placed::check_rate_limit(tenant_id)?;
    // Source given inline is that source, whatever else the request names. A
    // saved version is read here, as it is stored: the engine takes no
    // caller's word for what a version holds.
    let (source, stored) = match (request.source.clone(), request.workflow_id.as_deref()) {
        (Some(source), _) => (source, None),
        (None, Some(workflow_id)) => {
            let saved = crate::api::repositories::workflows::WorkflowRepository::new(pool.clone())
                .get_lisp_source(tenant_id, workflow_id, request.version)
                .await
                .map_err(|e| ReplEvalError::ExecutionFailed(format!("read the workflow: {e}")))?
                .ok_or_else(|| {
                    ReplEvalError::InvalidInput(match request.version {
                        Some(v) => format!("version {v} of workflow '{workflow_id}' not found"),
                        None => format!("workflow '{workflow_id}' has no version"),
                    })
                })?;
            let artifact = stored_artifact(tenant_id, workflow_id, saved.version, runtime).await;
            (saved.source, artifact)
        }
        (None, None) => {
            return Err(ReplEvalError::InvalidInput(
                "give workflowId or source to dry-run".into(),
            ));
        }
    };
    let root = parse_workflow(&source)
        .map_err(|d| ReplEvalError::InvalidInput(format!("the source does not parse: {d}")))?;

    // Embedded children: loaded and approval-checked as the REPL's are.
    let loaded_children = if runtara_dsl::lisp_steps::summary::collect_embed_steps(&root).is_empty()
    {
        Vec::new()
    } else {
        crate::compiler::child_workflows::load_lisp_child_workflows(
            pool,
            tenant_id,
            DRY_RUN_WORKFLOW_ID,
            1,
            &root,
        )
        .await
        .map_err(ReplEvalError::InvalidInput)?
    };
    let mut parsed_children = BTreeMap::new();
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
        parsed_children.insert(
            child.workflow_ref.workflow_id.clone(),
            (child.lisp_source.clone(), cwf),
        );
    }

    // What the run must answer, keyed as it reports it.
    let plan = runtara_dsl::lisp_steps::dry_run::dry_run_prepare(
        &source,
        &root,
        Some(&catalog),
        &parsed_children,
    );

    // Which agents run for real: under `unmocked: real`, those whose every
    // capability the workflow calls is unmocked and free of side effects
    // (the host answers their calls `real`). A side-effecting capability left
    // unmocked is refused before anything runs.
    let mut real_agents = BTreeSet::new();
    let mut warnings = Vec::new();
    if request.unmocked == Unmocked::Real {
        let mut agent_ok: BTreeMap<String, bool> = BTreeMap::new();
        for effect in plan.effects.iter().filter(|e| e.kind == "agent") {
            let Some(capability) = &effect.capability else {
                continue;
            };
            let agent = capability.split('/').next().unwrap_or_default().to_string();
            let mocked = request.mocks.contains_key(&effect.key);
            if !mocked && effect.has_side_effects != Some(false) {
                return Err(ReplEvalError::InvalidInput(format!(
                    "unmocked: real is refused: '{}' ({capability}, line {}) has side effects \
                     (or unknown ones) and no mock; mock it",
                    effect.key, effect.line
                )));
            }
            let entry = agent_ok.entry(agent).or_insert(true);
            *entry &= !mocked;
        }
        real_agents = agent_ok
            .into_iter()
            .filter_map(|(agent, all_real)| all_real.then_some(agent))
            .collect();
    }
    let keys: BTreeSet<String> = plan.effects.iter().map(|e| e.key.clone()).collect();
    for unknown in unknown_mock_keys(&request.mocks, &keys) {
        warnings.push(format!(
            "mock '{unknown}' matches no effect of the workflow (see dry_run_prepare for the keys)"
        ));
    }

    // The same checks as the REPL's and as a save's.
    let closure_children: Vec<runtara_workflows::LispClosureChild> = loaded_children
        .iter()
        .map(|c| runtara_workflows::LispClosureChild {
            workflow_id: c.workflow_ref.workflow_id.clone(),
            version: c.workflow_ref.version,
            lisp_source: c.lisp_source.clone(),
        })
        .collect();
    let report = {
        let vreq = runtara_workflows::ClosureValidationRequest {
            root_workflow_id: DRY_RUN_WORKFLOW_ID.to_owned(),
            catalog: (*catalog).clone(),
            lisp: runtara_workflows::LispClosureValidationInput {
                root_source: source.clone(),
                children: closure_children,
            },
        };
        crate::validation_placed::validate(tenant_id, &vreq)
            .await
            .map_err(ReplEvalError::ExecutionFailed)?
    };
    if !report.is_ok() {
        let summary = report
            .errors()
            .map(|(_, e)| e.to_string())
            .collect::<Vec<_>>()
            .join("; ");
        return Err(ReplEvalError::InvalidInput(format!(
            "the source does not validate: {summary}"
        )));
    }
    // Connections are only used by agents run for real; check those.
    if !real_agents.is_empty() {
        let mut issues =
            validate_lisp_connections_with_candidates(&root, tenant_connections, &catalog);
        for (_, cwf) in parsed_children.values() {
            issues.extend(validate_lisp_connections_with_candidates(
                cwf,
                tenant_connections,
                &catalog,
            ));
        }
        let issues: Vec<String> = issues.into_iter().map(|i| i.message).collect();
        if !issues.is_empty() {
            return Err(ReplEvalError::InvalidInput(issues.join("; ")));
        }
    }

    let (runner, artifacts) = crate::repl_placed::placement()
        .ok_or_else(|| ReplEvalError::ServiceUnavailable("the runner is not ready yet".into()))?;
    let _permit = crate::repl_placed::repl_semaphore()
        .acquire()
        .await
        .map_err(|_| ReplEvalError::ServiceUnavailable("the runner is shutting down".into()))?;

    let child_workflows: BTreeMap<String, String> = loaded_children
        .iter()
        .map(|c| (c.step_id.clone(), c.workflow_ref.workflow_id.clone()))
        .collect();
    // The artifact a real run runs: a saved version's own, or one compiled
    // as deploy would compile it.
    let (artifact, compile_ms) = match stored {
        Some(artifact) => (artifact, 0.0),
        None => {
            let components_dir = crate::config::direct_wasm_components_dir().ok_or_else(|| {
                ReplEvalError::ServiceUnavailable("no components directory is configured".into())
            })?;
            let output_dir = std::env::temp_dir()
                .join(format!("runtara-dry-run-{}", uuid::Uuid::new_v4().simple()));
            let compile_input = runtara_workflows::compile_request::LispCompilationInput {
                tenant_id: tenant_id.to_owned(),
                workflow_id: DRY_RUN_WORKFLOW_ID.to_owned(),
                version: 1,
                lisp_source: source.clone(),
                child_workflows: loaded_children
                    .into_iter()
                    .map(|c| runtara_workflows::compile_request::RequestLispChild {
                        step_id: c.step_id,
                        workflow_id: c.workflow_ref.workflow_id,
                        version_requested: c.version_requested,
                        version_resolved: c.workflow_ref.version,
                        lisp_source: c.lisp_source,
                    })
                    .collect(),
                agent_catalog: Some(catalog.clone()),
                agent_slug: None,
            };
            let options = runtara_workflows::DirectWorkflowCompileOptions {
                output_dir: output_dir.clone(),
                components_dir,
                extra_component_dirs: Some(crate::workflow_agents::staging_dir(tenant_id))
                    .filter(|staged| staged.is_dir())
                    .into_iter()
                    .collect(),
                source_checksum: None,
            };
            let compile_start = Instant::now();
            let built = tokio::task::spawn_blocking(move || {
                crate::compile_executor::compile_lisp(compile_input, options)
            })
            .await
            .map_err(|e| {
                ReplEvalError::ExecutionFailed(format!("dry-run compile task panicked: {e}"))
            });
            let wasm_bytes = match built {
                Ok(Ok(built)) => tokio::fs::read(&built.binary_path).await.map_err(|e| {
                    ReplEvalError::ExecutionFailed(format!("read compiled dry run: {e}"))
                }),
                Ok(Err(e)) => Err(ReplEvalError::ExecutionFailed(format!(
                    "dry-run compilation failed: {}",
                    crate::compile_executor::told(&e)
                ))),
                Err(e) => Err(e),
            };
            let _ = tokio::fs::remove_dir_all(&output_dir).await;
            let compile_ms = compile_start.elapsed().as_secs_f64() * 1000.0;
            let wasm_bytes = wasm_bytes?;
            let artifact = artifacts.put(&wasm_bytes).await.map_err(|e| {
                ReplEvalError::ExecutionFailed(format!("stage dry-run artifact: {e}"))
            })?;
            (artifact, compile_ms)
        }
    };

    // The capabilities the run calls, for the host's checks and examples.
    let mut capabilities = BTreeMap::new();
    for effect in plan.effects.iter().filter(|e| e.kind == "agent") {
        if let Some(capability) = &effect.capability {
            capabilities
                .entry(capability.clone())
                .or_insert_with(|| DryRunCapability {
                    input_schema: effect.input_schema.clone(),
                    output_schema: effect.output_schema.clone(),
                    example_output: plan.mocks.get(&effect.key).cloned(),
                    has_side_effects: effect.has_side_effects.unwrap_or(true),
                });
        }
    }
    let clock = request.clock.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or_default()
    });
    let blob_fixtures = request
        .blob_fixtures
        .into_iter()
        .map(|(k, v)| {
            (
                k,
                DryRunBlobFixture {
                    filename: v.filename,
                    content_type: v.content_type,
                    size_bytes: v.size_bytes,
                    sha256: v.sha256,
                    content_text: v.content_text,
                    content_base64: v.content_base64,
                },
            )
        })
        .collect();
    let setup = DryRunSetup {
        mocks: request.mocks.clone(),
        clock_ms: clock,
        unmocked: match request.unmocked {
            Unmocked::Error => UnmockedMode::Error,
            Unmocked::Synthesize => UnmockedMode::Synthesize,
            Unmocked::Real => UnmockedMode::Real,
        },
        capabilities,
        child_workflows,
        blob_fixtures,
    };

    let acts_for_tenant = runtara_dsl::lisp_steps::summary::collect_agent_ids(&root)
        .into_iter()
        .chain(
            parsed_children
                .values()
                .flat_map(|(_, c)| runtara_dsl::lisp_steps::summary::collect_agent_ids(c)),
        )
        .any(|id| canonical_agent_id(&id) == CONTROL_AGENT_ID && real_agents.contains(&id));
    let guest_input = serde_json::to_vec(&json!({
        "data": request.data,
        "variables": request.variables,
    }))
    .map_err(|e| ReplEvalError::InvalidInput(format!("serialize dry-run input: {e}")))?;
    let initial_state = (!request.state.is_empty()).then(|| {
        request
            .state
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    });

    let exec_start = Instant::now();
    let tested = runner
        .test_elsewhere(TestElsewhere {
            tenant_id: tenant_id.to_owned(),
            artifact,
            input: guest_input,
            acts_for_tenant,
            memory_bytes: crate::repl_placed::repl_memory_bytes(),
            timeout: crate::repl_placed::repl_timeout(request.timeout_secs),
            initial_state,
            dry_run: Some(setup),
            permissions: None,
        })
        .await
        .ok_or_else(|| {
            ReplEvalError::ServiceUnavailable("the active runner does not support dry runs".into())
        })?
        .map_err(ReplEvalError::ExecutionFailed)?;
    let exec_ms = exec_start.elapsed().as_secs_f64() * 1000.0;

    let line_of: BTreeMap<&str, usize> = plan
        .effects
        .iter()
        .map(|e| (e.key.as_str(), e.line))
        .collect();
    let to_dto =
        |entries: Vec<runtara_environment::runner::DryRunTraceEntry>| -> Vec<DryRunTraceEntry> {
            entries
                .into_iter()
                .map(|e| DryRunTraceEntry {
                    line: line_of.get(e.key.as_str()).copied(),
                    key: e.key,
                    kind: e.kind,
                    iteration: e.iteration,
                    input: e.input,
                    input_check: e.input_check,
                    output: e.output,
                    output_check: e.output_check,
                    mocked: e.mocked,
                })
                .collect()
        };
    let positions = runtara_dsl::lisp_steps::source_map::step_source_map(&source, &root);
    match tested {
        TestedElsewhere::Completed {
            output,
            dry_run_trace,
            ..
        } => {
            let trace = to_dto(dry_run_trace);
            for entry in &trace {
                if entry.mocked == "synthesized" {
                    warnings.push(format!(
                        "'{}' had no mock: answered with a synthesized example",
                        entry.key
                    ));
                }
            }
            Ok(DryRunResponse {
                status: "completed".into(),
                output: serde_json::from_slice(&output).ok(),
                error: None,
                trace,
                warnings,
                clock,
                compile_ms,
                exec_ms,
            })
        }
        TestedElsewhere::Failed {
            code,
            message,
            dry_run_trace,
        } => {
            let trace = to_dto(dry_run_trace);
            // The failing step is the last one the trace reached.
            let step_id = trace.last().map(|e| e.key.clone());
            let span = step_id.as_deref().and_then(|id| positions.get(id));
            Ok(DryRunResponse {
                status: "failed".into(),
                output: None,
                error: Some(json!({
                    "code": code,
                    "message": message,
                    "stepId": step_id,
                    "line": span.map(|s| s.start_line),
                    "col": span.map(|s| s.start_col),
                })),
                trace,
                warnings,
                clock,
                compile_ms,
                exec_ms,
            })
        }
    }
}

/// Mocks that no effect of the workflow has: most often a misspelt key.
fn unknown_mock_keys(
    mocks: &serde_json::Map<String, Value>,
    keys: &BTreeSet<String>,
) -> Vec<String> {
    mocks
        .keys()
        .filter(|k| !keys.contains(*k))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::approvals::Verdict;

    /// A saved version is dry-run from its own artifact only where a run of
    /// it would run that artifact: approved, compiled from the definition
    /// approved, and by this lowering. Anything else is compiled.
    #[test]
    fn a_stored_artifact_is_used_only_when_a_run_would_use_it() {
        let current = crate::config::workflow_lowering_tag();
        assert!(runs_as_stored(&Verdict::Run, Some(&current)));
        assert!(!runs_as_stored(&Verdict::Compile, Some(&current)));
        assert!(!runs_as_stored(&Verdict::Refuse, Some(&current)));
        assert!(!runs_as_stored(
            &Verdict::Run,
            Some("abi=invoke-v1,lisp-lowering=module-v10")
        ));
        assert!(!runs_as_stored(&Verdict::Run, None));
    }

    #[test]
    fn an_image_says_which_lowering_made_it() {
        let image = |metadata: Value| crate::runtime_types::ImageSummary {
            image_id: "image".into(),
            tenant_id: "tenant".into(),
            name: "workflow:1".into(),
            description: None,
            created_at: chrono::Utc::now(),
            metadata: Some(metadata),
        };
        assert_eq!(
            image_lowering(&image(json!({"workflow": {"loweringMode": "x"}}))),
            Some("x")
        );
        assert_eq!(image_lowering(&image(json!({"workflow": {}}))), None);
    }
}

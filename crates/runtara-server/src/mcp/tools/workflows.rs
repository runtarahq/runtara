use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;
use sqlx::Row;
use std::time::Duration;

use super::super::server::SmoMcpServer;
use super::internal_api::{
    answer_result, api_get, api_patch, api_post, api_put, caller_auth, normalize_json_arg,
    translate_api_error_response, validate_path_param,
};
use crate::api::repositories::workflows::WorkflowRepository;

fn json_result(value: serde_json::Value) -> Result<CallToolResult, rmcp::ErrorData> {
    super::internal_api::answer_result(value)
}

fn err(msg: impl Into<String>) -> rmcp::ErrorData {
    rmcp::ErrorData::internal_error(msg.into(), None)
}

struct McpCompileResult {
    completed: bool,
    value: serde_json::Value,
}

fn mcp_compile_wait_timeout() -> Duration {
    const DEFAULT_SECS: u64 = 240;

    let secs = std::env::var("RUNTARA_MCP_COMPILE_WAIT_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_SECS);

    Duration::from_secs(secs)
}

async fn compile_workflow_for_mcp(
    server: &SmoMcpServer,
    workflow_id: &str,
    version: i32,
    force_recompile: bool,
) -> Result<McpCompileResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", workflow_id)?;

    // Enforce `workflow:execute` even when compilations go directly through the engine queue
    // instead of `POST /api/runtime/workflows/{id}/versions/{version}/compile`.
    if let Some(auth) = caller_auth() {
        if let Err(denial) = crate::middleware::authorization::scope_decision_for(
            auth.api_key_scope,
            Some(crate::authz::Permission::WorkflowExecute),
            &axum::http::Method::POST,
        ) {
            return Err(translate_api_error_response(
                axum::http::StatusCode::FORBIDDEN,
                denial.json_body(),
            ));
        }
        if let Err(denial) = crate::middleware::authorization::require_permission(
            auth.role,
            crate::authz::Permission::WorkflowExecute,
        ) {
            return Err(translate_api_error_response(
                axum::http::StatusCode::FORBIDDEN,
                denial.json_body(),
            ));
        }
    }

    let repository = WorkflowRepository::new(server.pool.clone());

    // A fresh compiled image answers, such as a rebuild that finished after
    // an earlier call timed out. Otherwise a stale row is invalidated and
    // rebuilt below, and a compile already queued is reused.
    if !force_recompile
        && let Some(image_id) = repository
            .get_fresh_registered_image_id(&server.tenant(), workflow_id, version)
            .await
            .map_err(|e| err(format!("Failed to check compilation freshness: {}", e)))?
    {
        return Ok(McpCompileResult {
            completed: true,
            value: serde_json::json!({
                "success": true,
                "status": "compiled",
                "message": "Workflow already compiled",
                "workflowId": workflow_id,
                "version": version,
                "imageId": image_id,
                "registered": true,
                "recompiled": false,
            }),
        });
    }

    if !server.engine.queues_compilations() {
        let result = api_post(
            server,
            &format!(
                "/api/runtime/workflows/{}/versions/{}/compile?forceRecompile=true",
                workflow_id, version
            ),
            None,
        )
        .await?;
        return Ok(McpCompileResult {
            completed: true,
            value: result,
        });
    }

    let pending = server
        .engine
        .is_compilation_pending(&server.tenant(), workflow_id, version)
        .await
        .map_err(|e| err(format!("Failed to check compilation queue status: {}", e)))?;

    if !pending {
        // A non-fresh success row would make the worker skip the request. Delete
        // it once before queueing; retries after a successful compile will pass
        // the freshness check above and will not rebuild.
        server
            .engine
            .invalidate_compilation(&server.tenant(), workflow_id, version)
            .await
            .map_err(|e| err(format!("Failed to invalidate stale compilation: {}", e)))?;
    }

    if let Err(retry_after_ms) =
        crate::tenant_quota::take(&server.tenant(), crate::tenant_quota::Quota::Compile).await
    {
        return Err(crate::tenant_quota::refusal(
            &server.tenant(),
            crate::tenant_quota::Quota::Compile,
            retry_after_ms,
        )
        .to_rmcp_error());
    }
    let queued = server
        .engine
        .enqueue_compilation(
            &server.tenant(),
            workflow_id,
            version,
            force_recompile || !pending,
            None,
        )
        .await
        .map_err(|e| err(format!("Failed to enqueue compilation: {}", e)))?;

    let timeout = mcp_compile_wait_timeout();
    let completed = server
        .engine
        .wait_for_compilation(&server.tenant(), workflow_id, version, timeout)
        .await
        .map_err(|e| err(format!("Failed while waiting for compilation: {}", e)))?;

    if !completed {
        return Ok(McpCompileResult {
            completed: false,
            value: serde_json::json!({
                "success": false,
                "status": "compiling",
                "message": "Compilation is still running in the background. Retry deploy_latest or compile_workflow after it finishes; the retry will reuse the queued compilation instead of forcing a rebuild.",
                "workflowId": workflow_id,
                "version": version,
                "queued": queued,
                "waitTimeoutSeconds": timeout.as_secs(),
            }),
        });
    }

    query_mcp_compilation_result(server, workflow_id, version).await
}

async fn query_mcp_compilation_result(
    server: &SmoMcpServer,
    workflow_id: &str,
    version: i32,
) -> Result<McpCompileResult, rmcp::ErrorData> {
    let record = sqlx::query(
        r#"
        SELECT compilation_status, wasm_size, wasm_checksum, error_message
        FROM workflow_compilations
        WHERE tenant_id = $1 AND workflow_id = $2 AND version = $3
        "#,
    )
    .bind(server.tenant())
    .bind(workflow_id)
    .bind(version)
    .fetch_optional(&server.pool)
    .await
    .map_err(|e| err(format!("Failed to query compilation result: {}", e)))?;

    match record {
        Some(record) => {
            let status = record
                .try_get::<String, _>("compilation_status")
                .map_err(|e| err(format!("Failed to read compilation status: {}", e)))?;

            match status.as_str() {
                "success" => {
                    // A raw successful row is not enough: an older compile can
                    // finish after the definition's tracking mode changed. Use
                    // the same source/mode-aware lookup as execution before
                    // telling MCP that the artifact is deployable.
                    let image_id = WorkflowRepository::new(server.pool.clone())
                        .get_fresh_registered_image_id(&server.tenant(), workflow_id, version)
                        .await
                        .map_err(|e| {
                            err(format!("Failed to check compilation freshness: {}", e))
                        })?;
                    let Some(image_id) = image_id else {
                        return Err(err(format!(
                            "Compilation finished but workflow '{}' version {} has no current registered artifact; retry compilation",
                            workflow_id, version
                        )));
                    };
                    let wasm_size = record
                        .try_get::<Option<i32>, _>("wasm_size")
                        .map_err(|e| err(format!("Failed to read compilation result: {}", e)))?;
                    let wasm_checksum = record
                        .try_get::<Option<String>, _>("wasm_checksum")
                        .map_err(|e| err(format!("Failed to read compilation result: {}", e)))?;

                    Ok(McpCompileResult {
                        completed: true,
                        value: serde_json::json!({
                            "success": true,
                            "status": "compiled",
                            "message": "Workflow compiled successfully",
                            "workflowId": workflow_id,
                            "version": version,
                            "imageId": image_id,
                            "registered": true,
                            "recompiled": true,
                            "binarySize": wasm_size,
                            "binaryChecksum": wasm_checksum,
                        }),
                    })
                }
                "failed" => {
                    let error_message = record
                        .try_get::<Option<String>, _>("error_message")
                        .map_err(|e| err(format!("Failed to read compilation error: {}", e)))?
                        .unwrap_or_else(|| "Unknown compilation error".to_string());
                    Err(err(format!(
                        "Compilation failed for workflow '{}' version {}: {}",
                        workflow_id, version, error_message
                    )))
                }
                _ => Err(err(format!(
                    "Compilation finished but workflow '{}' version {} is not registered (status: {})",
                    workflow_id, version, status
                ))),
            }
        }
        None => Err(err(format!(
            "Compilation completed but no compilation record was found for workflow '{}' version {}",
            workflow_id, version
        ))),
    }
}

// ===== Parameter Structs =====

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetWorkflowAuthoringSchemaParams {}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListWorkflowsParams {
    #[schemars(description = "Page number (0-based)")]
    pub page: Option<i64>,
    #[schemars(description = "Items per page")]
    pub page_size: Option<i64>,
    #[schemars(description = "Filter by Space ID (discover valid IDs via list_spaces)")]
    pub space_id: Option<String>,
    #[schemars(description = "Filter by secondary-dimension cut/tag Space ID (from list_spaces)")]
    pub cut: Option<String>,
    #[schemars(
        description = "Include descendant spaces when space_id is set (default false when space_id is set, true when omitted)"
    )]
    pub deep: Option<bool>,
    #[schemars(description = "Case-insensitive substring search across workflow names")]
    pub search: Option<String>,
    #[schemars(
        description = "Optional view mode: 'summary' returns rich Space summaries (spacePath, health, lastRun, needsAttention)"
    )]
    pub view: Option<String>,
    #[schemars(
        description = "Optional flag filter: 'attention' (automatically selects summary view)"
    )]
    pub flag: Option<String>,
    #[schemars(
        description = "Optional sort: 'lastRun' or 'name' (automatically selects summary view)"
    )]
    pub sort: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetWorkflowParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(description = "Specific version number (omit for the current one)")]
    pub version: Option<i32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateWorkflowParams {
    #[schemars(description = "Workflow name")]
    pub name: String,
    #[schemars(description = "Workflow description")]
    pub description: String,
    #[schemars(
        description = "Capability id override (lowercase kebab, max 64 chars). \
                       Auto-derived from the name when omitted. This is the id a \
                       workflow-as-agent exports as runtara:agent-<slug>."
    )]
    pub slug: Option<String>,
    #[schemars(
        description = "Home Space ID (from list_spaces). Must be the top space or a primary-dimension space; defaults to the workspace's top space when omitted."
    )]
    pub space_id: Option<String>,
    #[schemars(description = "Optional secondary-dimension tag Space IDs (from list_spaces).")]
    pub tags: Option<Vec<String>>,
    #[schemars(
        description = "Optional linear memory limit in MiB for runs of this workflow (default 256)."
    )]
    pub memory_mb: Option<u32>,
    #[schemars(
        description = "The workflow's Lisp source, saved as version 1 through the same validation as write_source. A source that does not validate creates no workflow, and its diagnostics are returned. Omitted, version 1 is empty, and the first write_source needs no base."
    )]
    pub source: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PublishWorkflowAgentParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetWorkflowSlugParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(description = "New slug (lowercase kebab, max 64 chars, per-tenant unique)")]
    pub slug: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompileWorkflowParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(description = "Version number to compile")]
    pub version: i32,
    #[serde(default)]
    #[schemars(
        description = "Force a rebuild even if the version appears compiled (e.g. when a runtime image may be stale)."
    )]
    pub force: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExecuteWorkflowParams {
    /// Optional exact execution reference (1–1024 printable ASCII bytes).
    pub run_label: Option<String>,
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(
        description = "Input data as JSON: {\"data\": {...}, \"variables\": {...}}. Omit for workflows with no inputs — defaults to empty data/variables."
    )]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::workflow_inputs_schema")]
    pub inputs: Option<serde_json::Value>,
    #[schemars(description = "Specific version to execute (default: current)")]
    pub version: Option<i32>,
    #[schemars(
        description = "Optional within-tenant permission set narrowing what this run (and any children it starts) may reach (fields: start, signal, control, connections, publicHttp, reads)"
    )]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub permissions: Option<serde_json::Value>,
    #[schemars(description = "Enable debug step events for this execution (default false)")]
    pub debug: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExecuteWorkflowSyncParams {
    /// Optional exact immutable execution reference (1–1024 printable ASCII bytes).
    pub run_label: Option<String>,
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(description = "Request body forwarded to workflow as inputs")]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::any_json_schema")]
    pub body: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RestoreVersionParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(description = "Version whose source to save as the latest")]
    pub version: i32,
    #[schemars(description = "{version, checksum} of the latest version, from read_source")]
    pub base: super::source::SourceBaseParam,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetCurrentVersionParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(description = "Version number to set as current")]
    pub version: i32,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveWorkflowParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(
        description = "Target home Space ID (from list_spaces). Must be the top space or a primary-dimension space. Omit to keep the current Space unchanged."
    )]
    pub space_id: Option<String>,
    #[schemars(
        description = "Replacement list of secondary-dimension tag Space IDs (from list_spaces). Pass [] to clear all tags, or omit to keep existing tags unchanged."
    )]
    pub tags: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteWorkflowParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CloneWorkflowParams {
    #[schemars(description = "Source workflow ID to clone")]
    pub workflow_id: String,
    #[schemars(description = "Name for the cloned workflow")]
    pub name: String,
    #[schemars(
        description = "Optional target home Space ID (from list_spaces). Defaults to the source workflow's Space when omitted."
    )]
    pub space_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListWorkflowVersionsParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetWorkflowOverviewParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetWorkflowDependenciesParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetWorkflowDependentsParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeployLatestParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(
        description = "Version to compile and deploy (defaults to latest). Use after editing the source."
    )]
    pub version: Option<i32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PreflightCompileParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(description = "Version number (defaults to latest)")]
    pub version: Option<i32>,
}

// ===== Tool Implementations =====

pub async fn get_workflow_authoring_schema(
    _server: &SmoMcpServer,
    _params: GetWorkflowAuthoringSchemaParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    json_result(workflow_authoring_schema())
}

/// The control agent's author reference, the same text as the "As built"
/// section of `docs/control-agent.md`. Every number comes from
/// `runtara-control-contract`, `runtara-agent-suspension` or the instance
/// wait service.
pub(crate) fn control_agent_reference() -> serde_json::Value {
    use crate::api::services::instance_waits as waits;
    use runtara_agent_suspension::{
        AGENT_CONTINUATION_REJECTED, AGENT_INVALID_SUSPENSION, MAX_CONTINUATION_BYTES,
    };
    use runtara_control_contract as c;
    let kib = |bytes: usize| bytes / 1024;
    let mib = |bytes: usize| bytes / (1024 * 1024);
    serde_json::json!({
        "agentId": runtara_dsl::agent_meta::CONTROL_AGENT_ID,
        "availability": "Every tenant. Mutations only run as steps of a workflow run: test_capability answers CONTROL_REQUIRES_INSTANCE for capabilities tagged runtime:requires-run.",
        "capabilities": {
            "start": "Durably admit a child run of another workflow and return {instanceId, workflowId, version, runLabel, replayed} once it is accepted, without waiting for it.",
            "get": "Read this run or one of its child runs: status, suspensionReason, parentInstanceId, output or error.",
            "get-state": "Read the published state of this run or one of its child runs (what its SetState steps wrote) with its workflow version, without waking it: {instance, state, stateUpdatedAtMs}.",
            "query": "Page this run's child runs by createdAtMs or finishedAtMs, including ones still queued in admission. state: [{field, op, value}] (op eq, ne, in, lt, lte, gt, gte, exists) keeps runs whose published state matches every filter; it never returns state.",
            "list-pending-signals": "List open WaitForSignal requests of this run or a child run, of the calling run's children of a workflow, or of all its children.",
            "send-signal": "Answer the one open request of a WaitForSignal step, validated against its response schema.",
            "cancel": "Cancel a direct child: cooperatively, forced after graceMs. A parked or queued child ends at once.",
            "pause": "Pause a direct child. A waiting child pauses at once, a running one at its next checkpoint.",
            "resume": "Resume an explicitly paused direct child (CONTROL_NOT_PAUSED otherwise). It never answers a WaitForSignal request.",
            "get-latest-run": "Read the latest run (and its state) of one run label in any workflow of this tenant, by workflow id or slug: {found, runId, status, version, createdAt, updatedAt, state}. Requires a calling run (runtime:requires-run).",
            "list-workflows": "List the workflows of this tenant a scope rule admits ({allow: {spaces, tags, ids}, deny: {...}}; deny wins, an empty allow lists nothing), each with its name, description, current version and input and output schemas, at most 100: what an AI agent offers a model as tools. Requires a calling run (runtime:requires-run).",
            "query-workflow-runs": "Filter, group and aggregate the runs of any workflow of this tenant by run columns and paths into state (latestPerLabel for current records, or every run for history). Requires a calling run (runtime:requires-run)."
        },
        "authorization": [
            "Reads (get, get-state, query, list-pending-signals) reach this run and its children; get-latest-run and query-workflow-runs read any workflow of the calling run's tenant (read-only) and require a calling run (use POST /api/runtime/runs/query or the query_runs MCP tool outside a run).",
            "cancel, pause and resume reach direct children only: CONTROL_NOT_CHILD otherwise, CONTROL_DENIED for an ancestor.",
            "send-signal answers a child, an ancestor, or any run whose WaitForSignal request opted in with action.key when the step passes the same actionKey; anything else is CONTROL_DENIED.",
            "No mutation may target the calling run (CONTROL_INVALID). Tenant, caller and operation come from the host, never from step inputs."
        ],
        "start": {
            "inputs": "workflowId (an id, not a slug), optional version (default: the current version, fixed at admission), inputs ({data, variables}, validated against the child's input schema), optional runLabel, a required parentClosePolicy (cancel, which the editor preselects, or leave_running), and an optional executionTimeoutMs: the child's own limit on its active time (parked time does not count), applied when lower than its workflow's.",
            "runLabel": format!("At most {} bytes of printable ASCII. It names one child per parent for the parent's whole lifetime: reusing it from another step or iteration is CONTROL_LABEL_CONFLICT, and a retry of a failed child needs a new label. Other parents, and runs without a parent, may reuse it.", c::MAX_RUN_LABEL_BYTES),
            "depth": format!("Lineage is capped at depth {} (a top-level run is depth 1): a run at depth {} cannot start a child (CONTROL_INVALID).", c::MAX_LINEAGE_DEPTH, c::MAX_LINEAGE_DEPTH),
            "fastFailure": "A missing workflow or version is CONTROL_NOT_FOUND and a permanently failed compilation CONTROL_NOT_RUNNABLE. A workflow not compiled yet is admitted and launches once it compiles, until the admission deadline (then the child fails with launch_deadline_not_compiled).",
            "parentLink": "The child records the calling run as parentInstanceId, reported by get, query, the executions API and the invocation history."
        },
        "capacity": {
            "rule": "Children count against the tenant concurrency limit (MAX_CONCURRENT_EXECUTIONS, or the tenant's max_concurrent_executions limit if lower), which counts only starting and running runs: a parked run gives its slot back.",
            "controlShare": format!("Control-started children may hold at most max(1, floor(0.8 x limit)) slots (limit 10 -> {}, limit 5 -> {}), so outside triggers keep headroom.", c::control_share(10), c::control_share(5)),
            "atTheShare": format!("start fails with retryable {} carrying a retry hint of {}-{} s; set maxRetries on the step to try again.", c::CONTROL_CAPACITY_RATE_LIMITED, c::CAPACITY_RETRY_MIN_MS / 1000, c::CAPACITY_RETRY_MAX_MS / 1000),
            "unsatisfiable": format!("With a limit of at most 1 the calling run holds the only slot, so start fails permanently with {} (the server warns at boot).", c::CONTROL_CAPACITY_UNSATISFIABLE)
        },
        "statuses": {
            "values": ["queued", "pending", "running", "suspended", "completed", "failed", "cancelled", "not_started"],
            "queued": "A child still in admission: accepted by start, not launched yet. It can be cancelled but not paused or resumed.",
            "not_started": "A child that never launched: its one fenced outcome is not_started or cancelled. get and query report it; the public executions list does not.",
            "suspensionReason": "For a suspended run: paused (explicitly paused, only a resume relaunches it), waiting_signal, waiting_instances (a WaitForInstances step), sleeping or shutdown. The executions API reports the same as suspensionReason.",
            "terminal": "completed, failed and cancelled (including execution timeout). A child's failure is outcome data, never a retryable control error."
        },
        "waitForInstances": {
            "step": "Waiting on children is the WaitForInstances step, not a control capability: start the children, then wait on their instanceIds.",
            "fields": format!("instanceIds (distinct direct children, at most {}), mode all (default) or any, optional timeoutMs (a business deadline counted from the first registration).", waits::MAX_WAIT_TARGETS),
            "output": "{mode, resolution: satisfied | deadline | empty, finished: [{instanceId, status, output or error}], remaining: [ids], deadlineMs}.",
            "semantics": [
                "all settles when every target is terminal, any when at least one is; repeat any with remaining to process results as they arrive.",
                "An empty instanceIds returns resolution empty at once. Already finished targets count at once.",
                "Too many, missing, non-child or ancestor targets fail the step (INSTANCE_WAIT_<CODE>) and register nothing.",
                "timeoutMs is a business timeout: the wait returns resolution deadline with what finished; it never cancels children.",
                "The run parks without holding a runner or a concurrency slot and survives restarts; the wake is recorded in the same commit as the child that satisfies it.",
                "The wait registers once per step and loop position: a replayed any keeps its choice, and the first deadline stands."
            ],
            "stepRequirements": "The workflow must be durable (E028), and the step may not sit in onError or a WaitForSignal onWait (E131)."
        },
        "limits": {
            "inputBytes": format!("{} MiB per control call", mib(c::MAX_INPUT_BYTES)),
            "getOutputInline": format!("{} MiB output, {} KiB error, else outputOmitted/errorOmitted with the size", mib(c::GET_OUTPUT_INLINE_BYTES), kib(c::GET_ERROR_INLINE_BYTES)),
            "pageSize": format!("{}-{} (default 20) for query and list-pending-signals", c::PAGE_SIZE_MIN, c::PAGE_SIZE_MAX),
            "waitTargets": waits::MAX_WAIT_TARGETS,
            "waitInline": format!("{} KiB output and {} KiB error per child, {} MiB per wait; larger values are omitted and flagged", kib(waits::WAIT_OUTPUT_INLINE_BYTES), kib(waits::WAIT_ERROR_INLINE_BYTES), mib(waits::WAIT_TOTAL_INLINE_BYTES)),
            "runLabelBytes": c::MAX_RUN_LABEL_BYTES,
            "lineageDepth": c::MAX_LINEAGE_DEPTH,
            "cancelGraceMs": format!("0-{} (default {})", c::MAX_CANCEL_GRACE_MS, c::DEFAULT_CANCEL_GRACE_MS),
            "parentCloseGraceMs": c::PARENT_CLOSE_GRACE_MS,
            "continuationBytes": format!("{} KiB of suspension state per step operation and attempt", kib(MAX_CONTINUATION_BYTES)),
            "controlCallMs": format!("{} ms per control call, below the step's own timeout (CONTROL_TIMEOUT)", c::CALL_TIME_LIMIT_MS)
        },
        "replay": {
            "identity": "Each control step call has an operation identity: the step plus its loop position. A retried attempt, a crash recovery and a resumed run replay the same identity.",
            "table": [
                {"capability": "get, get-state, query, list-pending-signals, get-latest-run, query-workflow-runs", "onReplay": "A durable step returns its checkpointed result; a non-durable one reads again."},
                {"capability": "start", "onReplay": "Returns the same child (replayed: true), also after a crash between admission and the checkpoint. Other arguments are CONTROL_REPLAY_CONFLICT."},
                {"capability": "send-signal, cancel, pause, resume", "onReplay": "Returns the receipt of the first call (replayed: true) without acting again. Other arguments are CONTROL_REPLAY_CONFLICT."}
            ],
            "suspension": format!("A suspending step keeps at most {} KiB of state per operation and attempt; a failed step discards it, so a retry starts afresh ({} when a capability refuses its saved state, {} when the host refuses a suspension).", kib(MAX_CONTINUATION_BYTES), AGENT_CONTINUATION_REJECTED, AGENT_INVALID_SUSPENSION)
        },
        "validation": {
            "E028": "A suspending step (WaitForInstances, or an agent capability that suspends) is not durable.",
            "E029": "A suspending step has no timeout, or timeout 0.",
            "E131": "A suspending step sits in an onError region or a WaitForSignal onWait.",
            "E132": "A control step sits in a WaitForSignal onWait.",
            "W073": "A Split's parallelism is ignored: its body holds an operation-scoped step (or another shape that forces sequential execution).",
            "W074": "A control start in a Split or While uses a literal runLabel; the second iteration fails with CONTROL_LABEL_CONFLICT.",
            "W075": "A control or suspending step in a parallel Split or an unconditioned branch group; that region runs serialized.",
            "W076": "A control or suspending step under a retrying Split or EmbedWorkflow; a region retry replays the operation's first outcome.",
            "W077": "A control start whose workflowId is not a literal; the target is only checked when the step runs.",
            "W078": format!("A suspending step's timeout is at most {} ms, so it times out instead of parking.", runtara_dsl::step_context_rules::SUSPEND_DEADLINE_MARGIN_MS),
            "publishing": "A published workflow-agent always runs as a child run of its caller, so it may hold control and suspending steps; a caller waits on it without holding a runner or a slot."
        },
        "lifecycle": [
            format!("parentClosePolicy cancel cancels a still-running child whenever its parent ends (completed, failed, cancelled, or gone), with a {} s grace, even when the parent crashed or was stopped from outside; leave_running leaves it alone. A suspended parent has not ended.", c::PARENT_CLOSE_GRACE_MS / 1000),
            "Pausing a waiting run (parked on a timer, a signal or its children) pauses it at once, in control and in the public API; it loses its wake, and only an explicit resume relaunches it. Signal answers and finished children are kept and seen after the resume.",
            "Pausing a parent does not pause its children, and neither an any result nor a wait deadline cancels the remaining children; cancel them explicitly.",
            "A finished child stays readable through get and WaitForInstances until its parent is terminal (one level deep), then follows normal retention.",
            "Cancellation is not rollback of the child's business side effects."
        ],
        "errorCodes": c::ErrorCode::all_agent_codes()
    })
}

/// The workflow language reference: what `get_workflow_authoring_schema`
/// answers: Runtara's part, then the language's, the namespace docs the
/// REPL's `:doc` shows included.
pub(crate) fn workflow_authoring_schema() -> serde_json::Value {
    serde_json::json!({
        "schema": "workflow-language",
        "dslVersion": runtara_dsl::DSL_VERSION,
        "reference": runtara_dsl::lisp_steps::reference::language_reference(),
        "controlAgent": control_agent_reference(),
    })
}

pub async fn list_workflows(
    server: &SmoMcpServer,
    params: ListWorkflowsParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let mut query = Vec::new();
    if let Some(p) = params.page {
        query.push(format!("page={p}"));
    }
    if let Some(ps) = params.page_size {
        query.push(format!("pageSize={ps}"));
    }
    if let Some(space_id) = &params.space_id {
        query.push(format!("spaceId={}", urlencoding::encode(space_id)));
    }
    if let Some(cut) = &params.cut {
        query.push(format!("cut={}", urlencoding::encode(cut)));
    }
    if let Some(deep) = params.deep {
        query.push(format!("deep={deep}"));
    }
    if let Some(search) = &params.search {
        query.push(format!("search={}", urlencoding::encode(search)));
    }
    let effective_view = params.view.as_deref().or_else(|| {
        if params.flag.is_some() || params.sort.is_some() {
            Some("summary")
        } else {
            None
        }
    });
    if let Some(view) = effective_view {
        query.push(format!("view={}", urlencoding::encode(view)));
    }
    if let Some(flag) = &params.flag {
        query.push(format!("flag={}", urlencoding::encode(flag)));
    }
    if let Some(sort) = &params.sort {
        query.push(format!("sort={}", urlencoding::encode(sort)));
    }
    let qs = if query.is_empty() {
        String::new()
    } else {
        format!("?{}", query.join("&"))
    };
    let result = api_get(server, &format!("/api/runtime/workflows{}", qs)).await?;
    json_result(result)
}

pub async fn get_workflow(
    server: &SmoMcpServer,
    params: GetWorkflowParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let qs = match params.version {
        Some(v) => format!("?versionNumber={}", v),
        None => String::new(),
    };
    let mut result = api_get(
        server,
        &format!("/api/runtime/workflows/{}{}", params.workflow_id, qs),
    )
    .await?;
    // The workflow's logic is its source (read_source): no graph here.
    if let Some(data) = result.get_mut("data").and_then(|d| d.as_object_mut()) {
        data.remove("executionGraph");
        if let Some(definition) = data.get_mut("definition").and_then(|d| d.as_object_mut()) {
            definition.remove("executionGraph");
        }
    }
    let mut source_path = format!("/api/runtime/workflows/{}/source", params.workflow_id);
    if let Some(v) = params.version {
        source_path.push_str(&format!("?version={v}"));
    }
    if let Ok(stored) = api_get(server, &source_path).await
        && let Some(data) = result.get_mut("data").and_then(|d| d.as_object_mut())
    {
        let d = &stored["data"];
        data.insert(
            "source".to_string(),
            serde_json::json!({
                "version": d["version"],
                "checksum": d["checksum"],
                "isLatest": d["isLatest"],
                "isCurrent": d["isCurrent"],
                "compiled": d["compiled"],
                "lines": d["source"].as_str().map(|s| s.lines().count()),
            }),
        );
        // `source` is the latest version's; what runs is the current one,
        // which a save after a deploy leaves behind. Say how that one stands.
        if d["isCurrent"] == serde_json::json!(false)
            && let Some(current) = d["currentVersion"].as_i64()
        {
            let compiled = api_get(
                server,
                &format!(
                    "/api/runtime/workflows/{}/source?version={current}",
                    params.workflow_id
                ),
            )
            .await
            .ok()
            .map(|current| current["data"]["compiled"].clone());
            data.insert(
                "deployed".to_string(),
                serde_json::json!({
                    "version": current,
                    "compiled": compiled,
                    "note": "`source` describes the latest version, which is not the one deployed; deploy_latest deploys it",
                }),
            );
        }
    }
    json_result(result)
}

pub async fn create_workflow(
    server: &SmoMcpServer,
    params: CreateWorkflowParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let mut body = serde_json::json!({
        "name": params.name,
        "description": params.description,
    });
    if let Some(slug) = params.slug
        && let Some(obj) = body.as_object_mut()
    {
        obj.insert("slug".to_string(), serde_json::json!(slug));
    }
    if let Some(space_id) = params.space_id {
        body["spaceId"] = serde_json::json!(space_id);
    }
    if let Some(tags) = params.tags {
        body["tags"] = serde_json::json!(tags);
    }
    if let Some(memory_mb) = params.memory_mb {
        body["memoryMb"] = serde_json::json!(memory_mb);
    }
    // The source goes with the create, through the gate a save's goes
    // through: a source that does not validate creates no workflow.
    let with_source = params.source.is_some();
    if let Some(source) = params.source {
        body["lispSource"] = serde_json::json!(source);
    }
    let (status, result) = super::internal_api::api_request_raw(
        server,
        axum::http::Method::POST,
        "/api/runtime/workflows/create",
        Some(body),
    )
    .await?;
    if status == axum::http::StatusCode::BAD_REQUEST && result.get("validationErrors").is_some() {
        return answer_result(serde_json::json!({
            "success": false,
            "error": "invalid",
            "message": "The source does not validate: no workflow was created. Fix it and call create_workflow again.",
            "diagnostics": result["validationErrors"],
        }));
    }
    if !status.is_success() {
        let mut refusal = result;
        refusal["success"] = serde_json::json!(false);
        return answer_result(refusal);
    }
    if !with_source {
        return json_result(result);
    }
    let workflow_id = result
        .pointer("/data/id")
        .or_else(|| result.pointer("/data/workflowId"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| err("create returned no workflow id"))?
        .to_string();
    // The base the next write_source or edit_source names.
    let stored = api_get(
        server,
        &format!("/api/runtime/workflows/{}/source", workflow_id),
    )
    .await
    .ok();
    json_result(serde_json::json!({
        "success": true,
        "workflowId": workflow_id,
        "workflow": result.get("data"),
        "version": stored.as_ref().and_then(|s| s.pointer("/data/version")).cloned(),
        "checksum": stored.as_ref().and_then(|s| s.pointer("/data/checksum")).cloned(),
    }))
}

pub async fn publish_workflow_agent(
    server: &SmoMcpServer,
    params: PublishWorkflowAgentParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let result = api_post(
        server,
        &format!(
            "/api/runtime/workflows/{}/publish-agent",
            params.workflow_id
        ),
        None,
    )
    .await?;
    json_result(result)
}

pub async fn unpublish_workflow_agent(
    server: &SmoMcpServer,
    params: PublishWorkflowAgentParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let result = api_post(
        server,
        &format!(
            "/api/runtime/workflows/{}/unpublish-agent",
            params.workflow_id
        ),
        None,
    )
    .await?;
    json_result(result)
}

pub async fn set_workflow_slug(
    server: &SmoMcpServer,
    params: SetWorkflowSlugParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let body = serde_json::json!({ "slug": params.slug });
    let result = api_put(
        server,
        &format!("/api/runtime/workflows/{}/slug", params.workflow_id),
        Some(body),
    )
    .await?;
    json_result(result)
}

pub async fn compile_workflow(
    server: &SmoMcpServer,
    params: CompileWorkflowParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let result =
        compile_workflow_for_mcp(server, &params.workflow_id, params.version, params.force).await?;
    json_result(result.value)
}

pub async fn execute_workflow(
    server: &SmoMcpServer,
    params: ExecuteWorkflowParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let qs = match params.version {
        Some(v) => format!("?version={}", v),
        None => String::new(),
    };
    let inputs = match params.inputs {
        Some(inputs) => normalize_json_arg(inputs, "inputs")?,
        None => serde_json::json!({"data": {}, "variables": {}}),
    };
    let mut body = serde_json::json!({
        "inputs": inputs,
        "runLabel": params.run_label,
    });
    if let Some(permissions) = params.permissions {
        body["permissions"] = normalize_json_arg(permissions, "permissions")?;
    }
    if let Some(debug) = params.debug {
        body["debug"] = serde_json::json!(debug);
    }
    let result = api_post(
        server,
        &format!(
            "/api/runtime/workflows/{}/execute{}",
            params.workflow_id, qs
        ),
        Some(body),
    )
    .await?;
    json_result(result)
}

pub async fn execute_workflow_sync(
    server: &SmoMcpServer,
    params: ExecuteWorkflowSyncParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let body = params
        .body
        .map(|body| normalize_json_arg(body, "body"))
        .transpose()?;
    let query = params
        .run_label
        .as_ref()
        .map(|label| {
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("runLabel", label)
                .finish()
        })
        .map(|query| format!("?{query}"))
        .unwrap_or_default();
    let result = api_post(
        server,
        &format!(
            "/api/runtime/events/http-sync/{}{query}",
            params.workflow_id
        ),
        body,
    )
    .await?;
    json_result(result)
}

pub async fn set_current_version(
    server: &SmoMcpServer,
    params: SetCurrentVersionParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let result = api_post(
        server,
        &format!(
            "/api/runtime/workflows/{}/versions/{}/set-current",
            params.workflow_id, params.version
        ),
        None,
    )
    .await?;
    json_result(result)
}

/// Saves `version`'s source (and its layout sidecar) as the latest, through
/// the validation gate and the `base` check: a new version when the latest
/// is the current one, else over the latest draft. Versions are never
/// renumbered or removed.
pub async fn restore_version(
    server: &SmoMcpServer,
    params: RestoreVersionParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let stored = api_get(
        server,
        &format!(
            "/api/runtime/workflows/{}/source?version={}&includeSidecar=true",
            params.workflow_id, params.version
        ),
    )
    .await?;
    let source = stored
        .pointer("/data/source")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let mut body = serde_json::json!({
        "source": source,
        "base": { "version": params.base.version, "checksum": params.base.checksum },
    });
    if let Some(sidecar) = stored
        .pointer("/data/layoutSidecarJson")
        .filter(|v| !v.is_null())
    {
        body["layoutSidecar"] = sidecar.clone();
    }
    let (status, saved) = super::internal_api::api_request_raw(
        server,
        axum::http::Method::PUT,
        &format!("/api/runtime/workflows/{}/source", params.workflow_id),
        Some(body),
    )
    .await?;
    if !status.is_success() {
        let mut refusal = saved;
        refusal["success"] = serde_json::json!(false);
        return answer_result(refusal);
    }
    json_result(serde_json::json!({
        "success": true,
        "restoredFrom": params.version,
        "version": saved.pointer("/data/version"),
        "createdVersion": saved.pointer("/data/createdVersion"),
        "checksum": saved.pointer("/data/checksum"),
        "warnings": saved.pointer("/data/warnings"),
    }))
}

pub async fn move_workflow(
    server: &SmoMcpServer,
    params: MoveWorkflowParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    if params.space_id.is_none() && params.tags.is_none() {
        return answer_result(serde_json::json!({
            "success": false,
            "error": "validation_error",
            "message": "Provide space_id, tags, or both.",
        }));
    }
    let mut body = serde_json::Map::new();
    if let Some(space_id) = params.space_id {
        body.insert("spaceId".into(), serde_json::json!(space_id));
    }
    if let Some(tags) = params.tags {
        body.insert("tags".into(), serde_json::json!(tags));
    }
    let result = api_patch(
        server,
        &format!("/api/runtime/workflows/{}/placement", params.workflow_id),
        Some(serde_json::Value::Object(body)),
    )
    .await?;
    json_result(result)
}

pub async fn delete_workflow(
    server: &SmoMcpServer,
    params: DeleteWorkflowParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let result = api_post(
        server,
        &format!("/api/runtime/workflows/{}/delete", params.workflow_id),
        None,
    )
    .await?;
    json_result(result)
}

pub async fn clone_workflow(
    server: &SmoMcpServer,
    params: CloneWorkflowParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let mut body = serde_json::json!({ "name": params.name });
    if let Some(space_id) = params.space_id {
        body["spaceId"] = serde_json::json!(space_id);
    }
    let result = api_post(
        server,
        &format!("/api/runtime/workflows/{}/clone", params.workflow_id),
        Some(body),
    )
    .await?;
    json_result(result)
}

pub async fn list_workflow_versions(
    server: &SmoMcpServer,
    params: ListWorkflowVersionsParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let result = api_get(
        server,
        &format!("/api/runtime/workflows/{}/versions", params.workflow_id),
    )
    .await?;
    json_result(result)
}

pub async fn get_workflow_overview(
    server: &SmoMcpServer,
    params: GetWorkflowOverviewParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let result = api_get(
        server,
        &format!("/api/runtime/workflows/{}/overview", params.workflow_id),
    )
    .await?;
    json_result(result)
}

pub async fn get_workflow_dependencies(
    server: &SmoMcpServer,
    params: GetWorkflowDependenciesParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let result = api_get(
        server,
        &format!("/api/runtime/workflows/{}/dependencies", params.workflow_id),
    )
    .await?;
    json_result(result)
}

pub async fn get_workflow_dependents(
    server: &SmoMcpServer,
    params: GetWorkflowDependentsParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let result = api_get(
        server,
        &format!("/api/runtime/workflows/{}/dependents", params.workflow_id),
    )
    .await?;
    json_result(result)
}

/// The version a deploy or preflight works on (the requested one, else the
/// latest) and its source, through the source route.
async fn fetch_target_source(
    server: &SmoMcpServer,
    workflow_id: &str,
    requested: Option<i32>,
) -> Result<(i32, String), rmcp::ErrorData> {
    let mut path = format!("/api/runtime/workflows/{}/source", workflow_id);
    if let Some(v) = requested {
        path.push_str(&format!("?version={v}"));
    }
    let stored = api_get(server, &path).await?;
    let version = stored
        .pointer("/data/version")
        .and_then(|v| v.as_i64())
        .ok_or_else(|| err("Could not determine the version"))? as i32;
    let source = stored
        .pointer("/data/source")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    Ok((version, source))
}

/// Run `source` through the validation gate without saving: the diagnostics
/// when it does not validate, else its warnings.
async fn check_source(
    server: &SmoMcpServer,
    workflow_id: &str,
    source: &str,
) -> Result<Result<serde_json::Value, serde_json::Value>, rmcp::ErrorData> {
    let (status, body) = super::internal_api::api_request_raw(
        server,
        axum::http::Method::PUT,
        &format!("/api/runtime/workflows/{}/source", workflow_id),
        Some(serde_json::json!({ "source": source, "checkOnly": true })),
    )
    .await?;
    if status.is_success() {
        return Ok(Ok(body
            .pointer("/data/warnings")
            .cloned()
            .unwrap_or(serde_json::json!([]))));
    }
    if status == axum::http::StatusCode::BAD_REQUEST {
        if let Some(errors) = body.get("validationErrors") {
            return Ok(Err(errors.clone()));
        }
        return Ok(Err(serde_json::json!([{
            "code": body.get("code").cloned().unwrap_or(serde_json::json!("validation_error")),
            "message": body.get("message").cloned().unwrap_or(body.clone()),
        }])));
    }
    Err(translate_api_error_response(status, body))
}

pub async fn deploy_latest(
    server: &SmoMcpServer,
    params: DeployLatestParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let (version, source) =
        fetch_target_source(server, &params.workflow_id, params.version).await?;

    // The source compiled is the one checked, through the same gate as a save.
    let warnings = match check_source(server, &params.workflow_id, &source).await? {
        Ok(warnings) => warnings,
        Err(diagnostics) => {
            return json_result(serde_json::json!({
                "success": false,
                "message": "The source has validation errors — fix them (edit_source) before deploying",
                "workflowId": params.workflow_id,
                "version": version,
                "compiled": false,
                "diagnostics": diagnostics,
            }));
        }
    };

    // Compile through the queue without force-recompiling on retries: a
    // source edit already invalidates the version it changes, and avoiding
    // force prevents a retry from deleting a successful long compile.
    let compile_result =
        compile_workflow_for_mcp(server, &params.workflow_id, version, false).await?;
    if !compile_result.completed {
        return json_result(serde_json::json!({
            "success": false,
            "status": "compiling",
            "message": format!("Workflow version {} is still compiling; current version was not changed yet.", version),
            "workflowId": params.workflow_id,
            "version": version,
            "compilation": compile_result.value,
        }));
    }
    let compile_result = compile_result.value;

    let _ = api_post(
        server,
        &format!(
            "/api/runtime/workflows/{}/versions/{}/set-current",
            params.workflow_id, version
        ),
        None,
    )
    .await?;

    json_result(serde_json::json!({
        "success": true,
        "message": format!("Workflow deployed successfully (version {})", version),
        "workflowId": params.workflow_id,
        "version": version,
        "warnings": warnings,
        "compilation": {
            "binarySize": compile_result.get("binarySize"),
            "binaryChecksum": compile_result.get("binaryChecksum"),
            "imageId": compile_result.get("imageId"),
            "message": compile_result.get("message"),
        },
    }))
}

pub async fn preflight_compile(
    server: &SmoMcpServer,
    params: PreflightCompileParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let (version, source) =
        fetch_target_source(server, &params.workflow_id, params.version).await?;
    let checked = check_source(server, &params.workflow_id, &source).await?;
    let embedded: Vec<serde_json::Value> = runtara_dsl::lisp_steps::parse_workflow(&source)
        .map(|wf| {
            runtara_dsl::lisp_steps::summary::collect_embed_steps(&wf)
                .into_iter()
                .map(|e| {
                    serde_json::json!({
                        "stepId": e.step_id,
                        "childWorkflowId": e.child_workflow_id,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let (ready, diagnostics, warnings) = match checked {
        Ok(warnings) => (true, serde_json::json!([]), warnings),
        Err(diagnostics) => (false, diagnostics, serde_json::json!([])),
    };
    json_result(serde_json::json!({
        "workflowId": params.workflow_id,
        "version": version,
        "ready": ready,
        "diagnostics": diagnostics,
        "warnings": warnings,
        "childWorkflows": embedded,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use schemars::JsonSchema;

    /// The control reference quotes the contract's numbers and codes, not
    /// copies of them: a changed cap or a new error code must show up here.
    #[test]
    fn the_authoring_schema_is_the_language_reference() {
        let schema = workflow_authoring_schema();
        assert_eq!(schema["schema"], "workflow-language");
        let reference = schema["reference"].as_str().unwrap();
        assert_eq!(
            reference,
            runtara_dsl::lisp_steps::reference::language_reference()
        );
        assert!(reference.contains("edit_source"));
        // The runtime binds no variables of its own a workflow could read.
        assert!(schema.get("runtimeVariables").is_none());
    }

    #[test]
    fn control_reference_matches_the_contract() {
        use runtara_control_contract as c;
        let schema = workflow_authoring_schema();
        let reference = &schema["controlAgent"];
        assert_eq!(reference, &control_agent_reference());
        let limits = &reference["limits"];
        assert_eq!(
            limits["waitTargets"],
            crate::api::services::instance_waits::MAX_WAIT_TARGETS
        );
        assert_eq!(limits["runLabelBytes"], c::MAX_RUN_LABEL_BYTES);
        assert_eq!(limits["lineageDepth"], c::MAX_LINEAGE_DEPTH);
        assert_eq!(limits["parentCloseGraceMs"], c::PARENT_CLOSE_GRACE_MS);
        assert_eq!(c::MAX_LINEAGE_DEPTH, 16, "decision D6");
        assert_eq!(c::control_share(10), 8, "decision D5: 0.8 of the limit");
        assert_eq!(c::control_share(1), 1);
        assert!(!c::capacity_satisfiable(1));
        assert_eq!(runtara_agent_suspension::MAX_CONTINUATION_BYTES, 64 * 1024);
        let text = reference.to_string();
        for needle in [
            format!("{}-{} (default {})", c::PAGE_SIZE_MIN, c::PAGE_SIZE_MAX, 20),
            format!(
                "0-{} (default {})",
                c::MAX_CANCEL_GRACE_MS,
                c::DEFAULT_CANCEL_GRACE_MS
            ),
            format!("at depth {}", c::MAX_LINEAGE_DEPTH),
            "max(1, floor(0.8 x limit))".to_string(),
            "64 KiB".to_string(),
            runtara_agent_suspension::AGENT_CONTINUATION_REJECTED.to_string(),
        ] {
            assert!(text.contains(&needle), "{needle} missing from {text}");
        }
        // Every agent-facing code is listed, and the prose names the ones an
        // author has to handle.
        let codes: Vec<_> = reference["errorCodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|code| code.as_str().unwrap())
            .collect();
        assert_eq!(codes, c::ErrorCode::all_agent_codes());
        for code in [
            c::CONTROL_CAPACITY_RATE_LIMITED,
            c::CONTROL_CAPACITY_UNSATISFIABLE,
            c::CONTROL_REQUIRES_INSTANCE,
            "CONTROL_REPLAY_CONFLICT",
            "CONTROL_LABEL_CONFLICT",
            "CONTROL_NOT_CHILD",
            "CONTROL_DENIED",
            "CONTROL_NOT_FOUND",
            "CONTROL_NOT_RUNNABLE",
            "CONTROL_NOT_PAUSED",
        ] {
            assert!(text.contains(code), "{code} missing from the prose");
        }
        // The validation codes match the step-context rules.
        let validation = reference["validation"].as_object().unwrap();
        for rule in runtara_dsl::step_context_rules::STEP_CONTEXT_RULES {
            for code in [rule.suspending.code(), rule.control.code()]
                .into_iter()
                .flatten()
            {
                assert!(validation.contains_key(code), "{code} not explained");
            }
        }
        assert!(validation.contains_key("W073"));
        // Statuses and suspension reasons are the control agent's vocabulary.
        assert_eq!(
            reference["statuses"]["values"],
            serde_json::json!([
                "queued",
                "pending",
                "running",
                "suspended",
                "completed",
                "failed",
                "cancelled",
                "not_started"
            ])
        );
        for reason in [
            "paused",
            "waiting_signal",
            "waiting_instances",
            "sleeping",
            "shutdown",
        ] {
            let label = serde_json::to_value(
                serde_json::from_value::<crate::types::SuspensionReason>(serde_json::json!(reason))
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(label, reason);
            assert!(
                reference["statuses"]["suspensionReason"]
                    .as_str()
                    .unwrap()
                    .contains(reason)
            );
        }
    }

    fn generated_property_schema<T: JsonSchema>(property: &str) -> serde_json::Value {
        let schema = serde_json::to_value(schemars::schema_for!(T)).unwrap();
        schema
            .get("properties")
            .and_then(|properties| properties.get(property))
            .cloned()
            .unwrap_or_else(|| panic!("missing property schema for {property}: {schema:#}"))
    }

    #[test]
    fn test_normalize_json_arg_passes_object_through() {
        let v = serde_json::json!({"name": "foo", "steps": {}});
        let normalized = normalize_json_arg(v.clone(), "execution_graph").unwrap();
        assert_eq!(normalized, v);
    }

    #[test]
    fn test_normalize_json_arg_parses_stringified_object() {
        let original = serde_json::json!({"name": "foo", "n": 42});
        let stringified = serde_json::Value::String(original.to_string());
        let normalized = normalize_json_arg(stringified, "execution_graph").unwrap();
        assert_eq!(normalized, original);
    }

    #[test]
    fn test_normalize_json_arg_rejects_invalid_json_string() {
        let bad = serde_json::Value::String("{not valid json".to_string());
        let err = normalize_json_arg(bad, "execution_graph").unwrap_err();
        let msg = err.message.to_string();
        assert!(
            msg.contains("execution_graph") && msg.contains("not valid JSON"),
            "got: {msg}"
        );
    }

    #[test]
    fn test_normalize_json_arg_passes_array_through() {
        let v = serde_json::json!([1, 2, 3]);
        let normalized = normalize_json_arg(v.clone(), "execution_graph").unwrap();
        assert_eq!(normalized, v);
    }

    #[test]
    fn execute_workflow_inputs_schema_declares_object() {
        let inputs = generated_property_schema::<ExecuteWorkflowParams>("inputs");
        assert_eq!(inputs["type"], "object");
        assert_eq!(inputs["required"], serde_json::json!(["data"]));
        assert_eq!(inputs["properties"]["variables"]["type"], "object");
    }

    #[test]
    fn execute_workflow_sync_body_schema_is_explicit_json() {
        let body = generated_property_schema::<ExecuteWorkflowSyncParams>("body");
        assert!(
            body.get("oneOf")
                .and_then(|one_of| one_of.as_array())
                .is_some(),
            "body schema should enumerate accepted JSON types: {body:#}"
        );
    }

    #[test]
    fn move_workflow_params_schema_accepts_space_id_and_tags() {
        let schema = serde_json::to_value(schemars::schema_for!(MoveWorkflowParams)).unwrap();
        // deny_unknown_fields → additionalProperties: false
        assert_eq!(schema["additionalProperties"], serde_json::json!(false));
        let required = schema["required"].as_array().expect("required array");
        assert_eq!(required, &vec![serde_json::json!("workflow_id")]);
        assert!(schema["properties"].get("space_id").is_some());
        assert!(schema["properties"].get("tags").is_some());
        assert!(schema["properties"].get("path").is_none());
    }

    #[test]
    fn create_workflow_params_schema_accepts_space_tags_and_memory() {
        let schema = serde_json::to_value(schemars::schema_for!(CreateWorkflowParams)).unwrap();
        assert_eq!(schema["additionalProperties"], serde_json::json!(false));
        assert!(schema["properties"].get("space_id").is_some());
        assert!(schema["properties"].get("tags").is_some());
        assert!(schema["properties"].get("memory_mb").is_some());
    }

    #[test]
    fn delete_workflow_params_schema_requires_id() {
        let schema = serde_json::to_value(schemars::schema_for!(DeleteWorkflowParams)).unwrap();
        assert_eq!(schema["additionalProperties"], serde_json::json!(false));
        assert_eq!(
            schema["required"],
            serde_json::json!(["workflow_id"]),
            "delete takes exactly one required field: {schema:#}"
        );
    }
}

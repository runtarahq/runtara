use rmcp::model::{CallToolResult, ContentBlock};
use runtara_dsl::reference_path::{
    array_index, is_array_index_token, is_workflow_reference, reference_segments,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeSet;

use super::super::server::SmoMcpServer;
use super::internal_api::{api_get, api_post, normalize_json_arg, validate_path_param};

const DEBUG_STRING_TRUNCATE_THRESHOLD_BYTES: usize = 4000;
const DEBUG_STRING_PREVIEW_BYTES: usize = 2000;
const RUNTIME_NESTED_REFERENCE_NOTE: &str =
    "Nested condition references are resolved by workflow runtime before agent dispatch.";

fn json_result(value: serde_json::Value) -> Result<CallToolResult, rmcp::ErrorData> {
    Ok(CallToolResult::success(vec![ContentBlock::text(
        serde_json::to_string_pretty(&value).unwrap_or_default(),
    )]))
}

fn push_query_param(query: &mut Vec<String>, key: &str, value: &str) {
    query.push(format!("{}={}", key, urlencoding::encode(value)));
}

// ===== Parameter Structs =====

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListExecutionsParams {
    /// Filter by Space ID (from list_spaces).
    pub space_id: Option<String>,
    /// Filter by secondary-dimension cut/tag Space ID (from list_spaces).
    pub cut: Option<String>,
    /// Only runs handed off from workflows in this Space to another Space.
    pub handoff_from_space_id: Option<String>,
    /// Optional secondary-dimension cut within `handoff_from_space_id`.
    pub handoff_cut: Option<String>,
    /// Optional view mode: 'summary' returns RunSummary items.
    pub view: Option<String>,
    /// Display status bucket filter when view='summary': all, failed, turned_away, suspended, running, completed, cancelled.
    pub show: Option<String>,
    /// Time range preset when view='summary': today, yesterday, 7d, custom.
    pub range: Option<String>,
    /// Filter by created date (inclusive, ISO 8601).
    pub created_from: Option<String>,
    /// Filter by created date upper bound (inclusive, ISO 8601).
    pub created_to: Option<String>,
    /// Filter by completed date (inclusive, ISO 8601).
    pub completed_from: Option<String>,
    /// Filter by completed date upper bound (inclusive, ISO 8601).
    pub completed_to: Option<String>,
    /// Case-insensitive literal substring search across run labels, workflow names/IDs,
    /// execution IDs, and statuses. Applied before pagination and total counting;
    /// punctuation is literal, not a wildcard pattern.
    pub search: Option<String>,
    /// Exact, case-sensitive match on the stored runLabel. Labels are not unique;
    /// all matches contribute to the filtered total before pagination. Use the
    /// normalized, possibly truncated label returned by list_executions/get_execution.
    pub run_label: Option<String>,
    /// Only the children of this execution: the runs its control:start steps
    /// started (each child reports its parent as parentInstanceId).
    pub parent_instance_id: Option<String>,
    #[schemars(description = "Filter by workflow ID")]
    pub workflow_id: Option<String>,
    #[schemars(
        description = "Comma-separated statuses — matches executions holding any one of them: queued,compiling,running,suspended,completed,failed,timeout,cancelled"
    )]
    pub status: Option<String>,
    #[schemars(description = "Page number (0-based)")]
    pub page: Option<i64>,
    #[schemars(description = "Page size")]
    pub size: Option<i64>,
    #[schemars(description = "Sort field (e.g., 'completedAt', 'createdAt')")]
    pub sort_by: Option<String>,
    #[schemars(description = "Sort order: 'asc' or 'desc'")]
    pub sort_order: Option<String>,
    /// Keep only executions whose published state (what their SetState steps
    /// wrote) matches every filter: a JSON array of {field, op, value}, op
    /// eq, ne, in, lt, lte, gt, gte or exists. A run without the field does
    /// not match; date-times compare in UTC. State is never returned here;
    /// get_execution shows one run's state.
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_array_schema")]
    pub state: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetExecutionParams {
    #[schemars(description = "Execution instance UUID")]
    pub instance_id: String,
    #[schemars(
        description = "When true, fetch full untrimmed inputs/outputs (?full=true) without the 4000-byte preview truncation (default false)"
    )]
    pub full: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetStepEventsParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(description = "Execution instance UUID")]
    pub instance_id: String,
    #[schemars(
        description = "Filter by event subtype (e.g., 'step_debug_start', 'step_debug_end', 'workflow_log')"
    )]
    pub subtype: Option<String>,
    #[schemars(description = "Filter by event type")]
    pub event_type: Option<String>,
    #[schemars(description = "Max results (default 100)")]
    pub limit: Option<i64>,
    #[schemars(description = "Pagination offset")]
    pub offset: Option<i64>,
    #[schemars(description = "Only return root-level events")]
    pub root_scopes_only: Option<bool>,
    #[schemars(description = "Filter to a specific scope ID")]
    pub scope_id: Option<String>,
    #[schemars(description = "Filter to events under a parent scope ID")]
    pub parent_scope_id: Option<String>,
    #[schemars(description = "Only events created after this ISO 8601 timestamp")]
    pub created_after: Option<String>,
    #[schemars(description = "Only events created before this ISO 8601 timestamp")]
    pub created_before: Option<String>,
    #[schemars(description = "Substring filter on serialized event payload")]
    pub payload_contains: Option<String>,
    #[schemars(description = "Sort order: 'asc' or 'desc'")]
    pub sort_order: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetStepSummariesParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(description = "Execution instance UUID")]
    pub instance_id: String,
    #[schemars(
        description = "Filter by status (running, suspended, completed, failed). An unfinished step reads suspended while its run is suspended."
    )]
    pub status: Option<String>,
    #[schemars(description = "Filter by step type")]
    pub step_type: Option<String>,
    #[schemars(description = "Max results (default 100)")]
    pub limit: Option<i64>,
    #[schemars(description = "Pagination offset")]
    pub offset: Option<i64>,
    #[schemars(description = "Sort order: 'asc' or 'desc'")]
    pub sort_order: Option<String>,
    #[schemars(description = "Only return root-level steps")]
    pub root_scopes_only: Option<bool>,
    #[schemars(description = "Filter to a specific scope ID")]
    pub scope_id: Option<String>,
    #[schemars(description = "Filter to steps under a parent scope ID")]
    pub parent_scope_id: Option<String>,
    #[schemars(description = "Comma-separated step IDs to include")]
    pub step_ids: Option<String>,
    #[schemars(description = "Expand loop/split iterations inline")]
    pub expand_iterations: Option<bool>,
    #[schemars(
        description = "If false, include full inputs/outputs per step (default: true = compact, omits inputs/outputs)"
    )]
    pub compact: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StopExecutionParams {
    #[schemars(description = "Execution instance UUID")]
    pub instance_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExecuteWorkflowWaitParams {
    /// Optional exact execution reference (1–1024 printable ASCII bytes).
    pub run_label: Option<String>,
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(
        description = "Input data as JSON (format: {\"data\": {...}, \"variables\": {...}})"
    )]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::workflow_inputs_schema")]
    pub inputs: Option<serde_json::Value>,
    #[schemars(description = "Specific version to execute (default: current)")]
    pub version: Option<i32>,
    #[schemars(description = "Max seconds to wait for completion (default: 120, max: 300)")]
    pub timeout_seconds: Option<u32>,
    #[schemars(
        description = "Also return when the run is suspended (waiting for a signal, a person or a child run), not only when it finishes: for a run that may stop for an answer"
    )]
    pub return_when_waiting: Option<bool>,
    #[schemars(
        description = "Optional within-tenant permission set narrowing what this run (and any children it starts) may reach (fields: start, signal, control, connections, publicHttp, reads)"
    )]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub permissions: Option<serde_json::Value>,
}

/// Whether a run in `status` is where the waiter stops: a terminal state, or,
/// when asked, a suspended one.
fn wait_is_over(status: &str, return_when_waiting: bool) -> bool {
    matches!(status, "completed" | "failed" | "timeout" | "cancelled")
        || (return_when_waiting && matches!(status, "suspended" | "paused"))
}

// ===== Tool Implementations =====

pub async fn list_executions(
    server: &SmoMcpServer,
    params: ListExecutionsParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let mut result = match &params.state {
        // State filters need the POST query form: they do not fit in a query
        // string.
        Some(state) => {
            let state = normalize_json_arg(state.clone(), "state")?;
            api_post(
                server,
                "/api/runtime/executions/query",
                Some(json!({
                    "spaceId": params.space_id,
                    "cut": params.cut,
                    "handoffFromSpaceId": params.handoff_from_space_id,
                    "handoffCut": params.handoff_cut,
                    "search": params.search,
                    "runLabel": params.run_label,
                    "parentInstanceId": params.parent_instance_id,
                    "workflowId": params.workflow_id,
                    "status": params.status,
                    "createdFrom": params.created_from,
                    "createdTo": params.created_to,
                    "completedFrom": params.completed_from,
                    "completedTo": params.completed_to,
                    "page": params.page,
                    "size": params.size,
                    "sortBy": params.sort_by,
                    "sortOrder": params.sort_order,
                    "state": state,
                })),
            )
            .await?
        }
        None => {
            let qs = list_executions_query_string(&params);
            api_get(server, &format!("/api/runtime/executions{}", qs)).await?
        }
    };

    // Strip verbose fields from execution listings to keep responses compact.
    // Use get_execution for full details on a specific instance.
    if let Some(content) = result
        .pointer_mut("/data/content")
        .and_then(|v| v.as_array_mut())
    {
        for item in content {
            if let Some(obj) = item.as_object_mut() {
                obj.remove("inputs");
                obj.remove("outputs");
                obj.remove("steps");
            }
        }
    }

    json_result(result)
}

fn list_executions_query_string(params: &ListExecutionsParams) -> String {
    let mut query = Vec::new();
    if let Some(space_id) = &params.space_id {
        push_query_param(&mut query, "spaceId", space_id);
    }
    if let Some(cut) = &params.cut {
        push_query_param(&mut query, "cut", cut);
    }
    if let Some(hf) = &params.handoff_from_space_id {
        push_query_param(&mut query, "handoffFromSpaceId", hf);
    }
    if let Some(hc) = &params.handoff_cut {
        push_query_param(&mut query, "handoffCut", hc);
    }
    let effective_view = params.view.as_deref().or_else(|| {
        if params.show.is_some() || params.range.is_some() {
            Some("summary")
        } else {
            None
        }
    });
    if let Some(view) = effective_view {
        push_query_param(&mut query, "view", view);
    }
    if let Some(show) = &params.show {
        push_query_param(&mut query, "show", show);
    }
    if let Some(range) = &params.range {
        push_query_param(&mut query, "range", range);
    }
    if let Some(cf) = &params.created_from {
        push_query_param(&mut query, "createdFrom", cf);
    }
    if let Some(ct) = &params.created_to {
        push_query_param(&mut query, "createdTo", ct);
    }
    if let Some(cpf) = &params.completed_from {
        push_query_param(&mut query, "completedFrom", cpf);
    }
    if let Some(cpt) = &params.completed_to {
        push_query_param(&mut query, "completedTo", cpt);
    }
    if let Some(search) = &params.search {
        push_query_param(&mut query, "search", search);
    }
    if let Some(label) = &params.run_label {
        push_query_param(&mut query, "runLabel", label);
    }
    if let Some(parent) = &params.parent_instance_id {
        push_query_param(&mut query, "parentInstanceId", parent);
    }
    if let Some(sid) = &params.workflow_id {
        push_query_param(&mut query, "workflowId", sid);
    }
    if let Some(status) = &params.status {
        push_query_param(&mut query, "status", status);
    }
    if let Some(p) = params.page {
        query.push(format!("page={}", p));
    }
    if let Some(s) = params.size {
        query.push(format!("size={}", s));
    }
    if let Some(sb) = &params.sort_by {
        push_query_param(&mut query, "sortBy", sb);
    }
    if let Some(so) = &params.sort_order {
        push_query_param(&mut query, "sortOrder", so);
    }
    if query.is_empty() {
        String::new()
    } else {
        format!("?{}", query.join("&"))
    }
}

pub async fn get_execution(
    server: &SmoMcpServer,
    params: GetExecutionParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("instance_id", &params.instance_id)?;
    let full = params.full.unwrap_or(false);
    let qs = if full { "?full=true" } else { "" };
    let mut result = api_get(
        server,
        &format!(
            "/api/runtime/workflows/instances/{}{}",
            params.instance_id, qs
        ),
    )
    .await?;

    // Strip steps array — use get_step_summaries for step-level detail.
    if let Some(data) = result.pointer_mut("/data").and_then(|v| v.as_object_mut()) {
        data.remove("steps");
        // Truncate large inputs/outputs to keep response manageable unless `full: true`
        if !full {
            for key in &["inputs", "outputs"] {
                if let Some(val) = data.get(key.to_owned()) {
                    let s = serde_json::to_string(val).unwrap_or_default();
                    if s.len() > 4000 {
                        let mut cut = 2000;
                        while cut > 0 && !s.is_char_boundary(cut) {
                            cut -= 1;
                        }
                        data.insert(
                            key.to_string(),
                            serde_json::json!({
                                "_truncated": true,
                                "_originalSize": s.len(),
                                "_preview": &s[..cut]
                            }),
                        );
                    }
                }
            }
        }
    }

    json_result(result)
}

pub async fn get_step_events(
    server: &SmoMcpServer,
    params: GetStepEventsParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let workflow_id = params.workflow_id.clone();
    let instance_id = params.instance_id.clone();
    let result = get_step_events_records(server, params).await?;
    Ok(with_step_sources(server, &workflow_id, &instance_id, result).await)
}

async fn get_step_events_records(
    server: &SmoMcpServer,
    params: GetStepEventsParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    validate_path_param("instance_id", &params.instance_id)?;
    let mut query = Vec::new();
    if let Some(subtype) = &params.subtype {
        push_query_param(&mut query, "subtype", subtype);
    }
    if let Some(event_type) = &params.event_type {
        push_query_param(&mut query, "eventType", event_type);
    }
    if let Some(limit) = params.limit {
        query.push(format!("limit={}", limit));
    }
    if let Some(offset) = params.offset {
        query.push(format!("offset={}", offset));
    }
    if let Some(rso) = params.root_scopes_only {
        query.push(format!("rootScopesOnly={}", rso));
    }
    if let Some(scope_id) = &params.scope_id {
        push_query_param(&mut query, "scopeId", scope_id);
    }
    if let Some(parent_scope_id) = &params.parent_scope_id {
        push_query_param(&mut query, "parentScopeId", parent_scope_id);
    }
    if let Some(created_after) = &params.created_after {
        push_query_param(&mut query, "createdAfter", created_after);
    }
    if let Some(created_before) = &params.created_before {
        push_query_param(&mut query, "createdBefore", created_before);
    }
    if let Some(payload_contains) = &params.payload_contains {
        push_query_param(&mut query, "payloadContains", payload_contains);
    }
    if let Some(so) = &params.sort_order {
        push_query_param(&mut query, "sortOrder", so);
    }
    let qs = if query.is_empty() {
        String::new()
    } else {
        format!("?{}", query.join("&"))
    };
    let result = api_get(
        server,
        &format!(
            "/api/runtime/workflows/{}/instances/{}/step-events{}",
            params.workflow_id, params.instance_id, qs
        ),
    )
    .await?;
    json_result(result)
}

pub async fn get_step_summaries(
    server: &SmoMcpServer,
    params: GetStepSummariesParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let workflow_id = params.workflow_id.clone();
    let instance_id = params.instance_id.clone();
    let result = get_step_summaries_records(server, params).await?;
    Ok(with_step_sources(server, &workflow_id, &instance_id, result).await)
}

async fn get_step_summaries_records(
    server: &SmoMcpServer,
    params: GetStepSummariesParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    validate_path_param("instance_id", &params.instance_id)?;
    let mut query = Vec::new();
    if let Some(status) = &params.status {
        push_query_param(&mut query, "status", status);
    }
    if let Some(step_type) = &params.step_type {
        push_query_param(&mut query, "stepType", step_type);
    }
    if let Some(limit) = params.limit {
        query.push(format!("limit={}", limit));
    }
    if let Some(offset) = params.offset {
        query.push(format!("offset={}", offset));
    }
    if let Some(sort_order) = &params.sort_order {
        push_query_param(&mut query, "sortOrder", sort_order);
    }
    if let Some(rso) = params.root_scopes_only {
        query.push(format!("rootScopesOnly={}", rso));
    }
    if let Some(scope_id) = &params.scope_id {
        push_query_param(&mut query, "scopeId", scope_id);
    }
    if let Some(parent_scope_id) = &params.parent_scope_id {
        push_query_param(&mut query, "parentScopeId", parent_scope_id);
    }
    if let Some(step_ids) = &params.step_ids {
        push_query_param(&mut query, "stepIds", step_ids);
    }
    if let Some(expand) = params.expand_iterations {
        query.push(format!("expandIterations={}", expand));
    }
    let qs = if query.is_empty() {
        String::new()
    } else {
        format!("?{}", query.join("&"))
    };
    let mut result = api_get(
        server,
        &format!(
            "/api/runtime/workflows/{}/instances/{}/steps{}",
            params.workflow_id, params.instance_id, qs
        ),
    )
    .await?;

    // Compact mode (default): strip inputs and outputs from each step.
    // Pass compact=false to include full data.
    if params.compact != Some(false)
        && let Some(steps) = result
            .pointer_mut("/data/steps")
            .and_then(|s| s.as_array_mut())
    {
        for step in steps {
            if let Some(obj) = step.as_object_mut() {
                obj.remove("inputs");
                obj.remove("outputs");
            }
        }
    }

    json_result(result)
}

pub async fn stop_execution(
    server: &SmoMcpServer,
    params: StopExecutionParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("instance_id", &params.instance_id)?;
    let result = api_post(
        server,
        &format!(
            "/api/runtime/workflows/instances/{}/stop",
            params.instance_id
        ),
        None,
    )
    .await?;
    json_result(result)
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PauseExecutionParams {
    #[schemars(description = "Execution instance UUID")]
    pub instance_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResumeExecutionParams {
    #[schemars(description = "Execution instance UUID")]
    pub instance_id: String,
}

pub async fn pause_execution(
    server: &SmoMcpServer,
    params: PauseExecutionParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("instance_id", &params.instance_id)?;
    let result = api_post(
        server,
        &format!(
            "/api/runtime/workflows/instances/{}/pause",
            params.instance_id
        ),
        None,
    )
    .await?;
    json_result(result)
}

pub async fn resume_execution(
    server: &SmoMcpServer,
    params: ResumeExecutionParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("instance_id", &params.instance_id)?;
    let result = api_post(
        server,
        &format!(
            "/api/runtime/workflows/instances/{}/resume",
            params.instance_id
        ),
        None,
    )
    .await?;
    json_result(result)
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplayExecutionParams {
    #[schemars(
        description = "Execution instance UUID to replay from scratch with the same inputs"
    )]
    pub instance_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RetryExecutionParams {
    #[schemars(description = "Failed or cancelled execution instance UUID to retry")]
    pub instance_id: String,
    #[schemars(
        description = "1-based step number (from get_step_summaries) to resume execution from"
    )]
    pub from_step: i32,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListCheckpointsParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(description = "Execution instance UUID")]
    pub instance_id: String,
    #[schemars(description = "Max checkpoints to return")]
    pub limit: Option<i64>,
    #[schemars(description = "Pagination offset")]
    pub offset: Option<i64>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetExecutionSummaryParams {
    #[schemars(description = "Filter by Space ID (from list_spaces)")]
    pub space_id: Option<String>,
    #[schemars(description = "Filter by secondary-dimension cut/tag Space ID")]
    pub cut: Option<String>,
    #[schemars(description = "Time range preset: 'today', 'yesterday', '7d', or 'custom'")]
    pub range: Option<String>,
    #[schemars(description = "Filter by workflow ID")]
    pub workflow_id: Option<String>,
    #[schemars(description = "Case-insensitive search across labels and metadata")]
    pub search: Option<String>,
    #[schemars(description = "Exact case-sensitive runLabel filter")]
    pub run_label: Option<String>,
    #[schemars(description = "Filter to children of this parent execution UUID")]
    pub parent_instance_id: Option<String>,
    #[schemars(description = "Only runs handed off from workflows in this Space")]
    pub handoff_from_space_id: Option<String>,
    #[schemars(description = "Optional secondary-dimension cut within handoff_from_space_id")]
    pub handoff_cut: Option<String>,
    #[schemars(description = "Created date lower bound (ISO 8601)")]
    pub created_from: Option<String>,
    #[schemars(description = "Created date upper bound (ISO 8601)")]
    pub created_to: Option<String>,
    #[schemars(description = "Completed date lower bound (ISO 8601)")]
    pub completed_from: Option<String>,
    #[schemars(description = "Completed date upper bound (ISO 8601)")]
    pub completed_to: Option<String>,
}

pub async fn replay_execution(
    server: &SmoMcpServer,
    params: ReplayExecutionParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("instance_id", &params.instance_id)?;
    let result = api_post(
        server,
        &format!(
            "/api/runtime/workflows/instances/{}/replay",
            params.instance_id
        ),
        None,
    )
    .await?;
    json_result(result)
}

pub async fn retry_execution(
    server: &SmoMcpServer,
    params: RetryExecutionParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("instance_id", &params.instance_id)?;
    let result = api_post(
        server,
        &format!(
            "/api/runtime/workflows/instances/{}/retry",
            params.instance_id
        ),
        Some(json!({ "fromStep": params.from_step })),
    )
    .await?;
    json_result(result)
}

pub async fn list_checkpoints(
    server: &SmoMcpServer,
    params: ListCheckpointsParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    validate_path_param("instance_id", &params.instance_id)?;
    let mut query = Vec::new();
    if let Some(limit) = params.limit {
        query.push(format!("limit={limit}"));
    }
    if let Some(offset) = params.offset {
        query.push(format!("offset={offset}"));
    }
    let qs = if query.is_empty() {
        String::new()
    } else {
        format!("?{}", query.join("&"))
    };
    let result = api_get(
        server,
        &format!(
            "/api/runtime/workflows/{}/instances/{}/checkpoints{}",
            params.workflow_id, params.instance_id, qs
        ),
    )
    .await?;
    json_result(result)
}

pub async fn get_execution_summary(
    server: &SmoMcpServer,
    params: GetExecutionSummaryParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let mut body = serde_json::Map::new();
    if let Some(v) = params.space_id {
        body.insert("spaceId".into(), json!(v));
    }
    if let Some(v) = params.cut {
        body.insert("cut".into(), json!(v));
    }
    if let Some(v) = params.range {
        body.insert("range".into(), json!(v));
    }
    if let Some(v) = params.workflow_id {
        body.insert("workflowId".into(), json!(v));
    }
    if let Some(v) = params.search {
        body.insert("search".into(), json!(v));
    }
    if let Some(v) = params.run_label {
        body.insert("runLabel".into(), json!(v));
    }
    if let Some(v) = params.parent_instance_id {
        body.insert("parentInstanceId".into(), json!(v));
    }
    if let Some(v) = params.handoff_from_space_id {
        body.insert("handoffFromSpaceId".into(), json!(v));
    }
    if let Some(v) = params.handoff_cut {
        body.insert("handoffCut".into(), json!(v));
    }
    if let Some(v) = params.created_from {
        body.insert("createdFrom".into(), json!(v));
    }
    if let Some(v) = params.created_to {
        body.insert("createdTo".into(), json!(v));
    }
    if let Some(v) = params.completed_from {
        body.insert("completedFrom".into(), json!(v));
    }
    if let Some(v) = params.completed_to {
        body.insert("completedTo".into(), json!(v));
    }
    let result = api_post(
        server,
        "/api/runtime/executions/summary",
        Some(serde_json::Value::Object(body)),
    )
    .await?;
    json_result(result)
}

// ===== Debugging Tool Parameter Structs =====

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InspectStepParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(description = "Execution instance UUID")]
    pub instance_id: String,
    #[schemars(description = "Step ID to inspect")]
    pub step_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WhyExecutionFailedParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(description = "Execution instance UUID")]
    pub instance_id: String,
}

pub async fn execute_workflow_wait(
    server: &SmoMcpServer,
    params: ExecuteWorkflowWaitParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let timeout = params.timeout_seconds.unwrap_or(120).min(300);

    // Step 1: Queue execution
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
    let exec_result = api_post(
        server,
        &format!(
            "/api/runtime/workflows/{}/execute{}",
            params.workflow_id, qs
        ),
        Some(body),
    )
    .await?;

    let instance_id = exec_result
        .pointer("/data/instanceId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            rmcp::ErrorData::internal_error(
                "Execute succeeded but no instanceId returned".to_string(),
                None,
            )
        })?
        .to_string();

    // Step 2: Poll until terminal state or timeout
    let start = std::time::Instant::now();
    let poll_interval = std::time::Duration::from_secs(2);
    let timeout_duration = std::time::Duration::from_secs(timeout as u64);

    loop {
        tokio::time::sleep(poll_interval).await;

        let result = api_get(
            server,
            &format!("/api/runtime/workflows/instances/{}", instance_id),
        )
        .await?;

        let status = result
            .pointer("/data/status")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        match status {
            status if wait_is_over(status, params.return_when_waiting.unwrap_or(false)) => {
                return json_result(result);
            }
            _ => {
                if start.elapsed() >= timeout_duration {
                    return json_result(serde_json::json!({
                        "success": false,
                        "message": format!(
                            "Timed out after {}s waiting for execution to complete",
                            timeout
                        ),
                        "instanceId": instance_id,
                        "lastStatus": status,
                        "data": result.get("data"),
                    }));
                }
            }
        }
    }
}

// ===== Debugging Tools =====

/// Cap on step records per targeted summaries fetch. Matches the REST
/// endpoint's own hard maximum; fetches that hit it report a truncation flag
/// instead of silently dropping records.
const STEP_SUMMARY_FETCH_LIMIT: u32 = 500;
/// Cap on in-flight steps listed when diagnosing an abnormally terminated
/// execution.
const IN_FLIGHT_FETCH_LIMIT: u32 = 50;

/// Filters for a targeted step-summaries fetch. The REST endpoint always
/// returns full inputs/outputs per record, so narrowing *which* records are
/// fetched (by step id and/or status) is what keeps debugging loop-heavy
/// instances bounded — an unfiltered fetch drags every step's full payload
/// across the wire only to discard most of it.
struct StepSummariesFetch<'a> {
    /// Restrict to these step ids (empty = no step-id filter). Sent
    /// comma-separated, so ids containing commas cannot be filtered on.
    step_ids: &'a [String],
    /// Restrict to a status ("running", "completed", "failed").
    status: Option<&'a str>,
    /// Restrict to records from this scope (one Split/While iteration).
    scope_id: Option<&'a str>,
    /// Maximum records returned; the response's `totalCount` still reflects
    /// everything matching the filter. `0` fetches counts only.
    limit: u32,
}

/// Helper: fetch step summaries (full inputs/outputs) matching the filter.
/// Records are newest-first, so `limit: 1` yields a step id's most recent
/// record — the same one `find_step_in_summaries` picks from a full listing.
async fn fetch_step_summaries(
    server: &SmoMcpServer,
    workflow_id: &str,
    instance_id: &str,
    fetch: &StepSummariesFetch<'_>,
) -> Result<serde_json::Value, rmcp::ErrorData> {
    api_get(
        server,
        &format!(
            "/api/runtime/workflows/{}/instances/{}/steps?{}",
            workflow_id,
            instance_id,
            step_summaries_query(fetch)
        ),
    )
    .await
}

/// The `/steps` query string for a targeted fetch.
fn step_summaries_query(fetch: &StepSummariesFetch<'_>) -> String {
    let mut query = Vec::new();
    if !fetch.step_ids.is_empty() {
        push_query_param(&mut query, "stepIds", &fetch.step_ids.join(","));
    }
    if let Some(status) = fetch.status {
        push_query_param(&mut query, "status", status);
    }
    if let Some(scope_id) = fetch.scope_id {
        push_query_param(&mut query, "scopeId", scope_id);
    }
    query.push(format!("limit={}", fetch.limit));
    query.join("&")
}

/// Extract the step records from a summaries response.
fn steps_from_summaries(summaries: &serde_json::Value) -> Vec<serde_json::Value> {
    summaries
        .pointer("/data/steps")
        .and_then(|s| s.as_array())
        .cloned()
        .unwrap_or_default()
}

/// Extract the exact number of records matching the fetch's filter (the
/// endpoint counts beyond the page limit).
fn total_count_from_summaries(summaries: &serde_json::Value) -> u64 {
    summaries
        .pointer("/data/totalCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
}

/// Truncation flag for a capped fetch: `Some({returned, totalMatching})`
/// when records beyond the page limit exist, `None` when the page is
/// complete.
fn truncation_flag(returned: usize, total_matching: u64) -> Option<serde_json::Value> {
    (total_matching > returned as u64).then(|| {
        json!({
            "returned": returned,
            "totalMatching": total_matching,
        })
    })
}

/// Wrap targeted-fetch results in the same envelope shape the `/steps`
/// listing returns, so the shared resolvers (`find_step_in_summaries`,
/// `resolve_reference_value`, `resolve_input_mappings`) work unchanged on a
/// reduced step set.
fn synthetic_summaries(steps: Vec<serde_json::Value>) -> serde_json::Value {
    json!({ "data": { "steps": steps } })
}

/// Collect the step ids referenced as `steps.<id>...` anywhere in a step's
/// input mapping, plus whether the synthetic `__error`/`error` step (or its
/// bare `__error.*`/`error.*` alias) is referenced (not a real step — it
/// resolves to the newest failed step's error envelope). Direct references, composite payloads, condition/fn
/// arguments, and immediate values all embed the same
/// `{valueType: "reference", value: "steps..."}` envelope shape, so one
/// uniform walk over the mapping tree covers every place a reference can
/// hide. Over-collecting is harmless (an extra step is fetched); the ids
/// found here decide which steps' payloads are worth fetching at all.
fn referenced_step_ids(mapping: &serde_json::Value) -> (std::collections::BTreeSet<String>, bool) {
    fn walk(
        value: &serde_json::Value,
        ids: &mut std::collections::BTreeSet<String>,
        wants_error: &mut bool,
    ) {
        match value {
            serde_json::Value::Object(map) => {
                if matches!(
                    map.get("valueType"),
                    Some(serde_json::Value::String(kind)) if kind == "reference"
                ) && let Some(path) = map.get("value").and_then(|v| v.as_str())
                {
                    // Tokenized like the runtime reads it, so a bracketed id
                    // (`steps['fetch'].outputs`) is collected too.
                    let segments = reference_segments(path);
                    match segments.as_slice() {
                        [root, id, ..] if root == "steps" => match id.as_str() {
                            "__error" | "error" => *wants_error = true,
                            id => {
                                ids.insert(id.to_string());
                            }
                        },
                        // The bare onError aliases read the same envelope.
                        [root, ..] if is_error_alias(root) => *wants_error = true,
                        _ => {}
                    }
                }
                for child in map.values() {
                    walk(child, ids, wants_error);
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    walk(item, ids, wants_error);
                }
            }
            _ => {}
        }
    }

    let mut ids = std::collections::BTreeSet::new();
    let mut wants_error = false;
    walk(mapping, &mut ids, &mut wants_error);
    (ids, wants_error)
}

/// Helper: resolve path `segments` (see [`reference_segments`]) against a Value.
///
/// Walks them the way the workflow runtime does, so diagnostics agree with
/// runtime resolution: an object segment is always a key lookup (a key named
/// `"0"` included), and an array segment must be an index token, with
/// Python-style negative suffix indexing (`-1` is the last element).
fn resolve_json_path(value: &serde_json::Value, segments: &[String]) -> Option<serde_json::Value> {
    let mut current = value;
    for segment in segments {
        current = match current {
            serde_json::Value::Object(map) => map.get(segment)?,
            serde_json::Value::Array(items) if is_array_index_token(segment) => {
                items.get(array_index(segment, items.len())?)?
            }
            _ => return None,
        };
    }
    Some(current.clone())
}

/// Helper: recursively replace large strings with an explicit truncation envelope.
fn truncate_large_strings(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::String(s) if s.len() > DEBUG_STRING_TRUNCATE_THRESHOLD_BYTES => {
            let mut cut = DEBUG_STRING_PREVIEW_BYTES.min(s.len());
            while cut > 0 && !s.is_char_boundary(cut) {
                cut -= 1;
            }
            json!({
                "_truncated": true,
                "_originalSize": s.len(),
                "_preview": &s[..cut],
            })
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(truncate_large_strings).collect())
        }
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.iter()
                .map(|(key, child)| (key.clone(), truncate_large_strings(child)))
                .collect(),
        ),
        _ => value.clone(),
    }
}

/// Where a referencing step sits in the workflow graph, as far as reference
/// resolution cares. The runtime gives every Split/While iteration and every
/// WaitForSignal `onWait` run a source of its own — a Split binds `data` to
/// its current element, each run starts with an empty `steps` map, and a loop
/// binds its own variables — so a reference only resolves the way the runtime
/// does once the tools know what surrounds the step. `StepScope::default()`
/// places nothing (`trace_reference` has no step): references then resolve
/// against the top-level run.
#[derive(Debug, Clone, Default)]
struct StepScope {
    /// The step's scope id, from its step record (`sc_<loop>_<i>…`; absent at
    /// the top level).
    scope_id: Option<String>,
    /// Where the step sits; `None` when it wasn't found in the definition.
    placement: Option<Placement>,
}

#[derive(Debug, Clone, Default)]
struct Placement {
    /// The Split/While steps whose subgraph holds the step, outermost first.
    loops: Vec<EnclosingLoop>,
    /// Whether the step runs in a WaitForSignal `onWait` graph.
    in_on_wait: bool,
    /// Ids of the steps in the step's own graph — the only ones its `steps.*`
    /// can see, since every nested graph run starts with an empty `steps` map
    /// and the top level never sees the steps inside a loop.
    siblings: BTreeSet<String>,
}

#[derive(Debug, Clone)]
struct EnclosingLoop {
    step_id: String,
    is_split: bool,
    /// Names the loop binds for its body on each iteration: its
    /// `config.variables` mapping, plus the subgraph's declared variables.
    variables: BTreeSet<String>,
}

impl Placement {
    fn in_loop(&self) -> bool {
        !self.loops.is_empty()
    }

    fn in_split(&self) -> bool {
        self.loops.iter().any(|enclosing| enclosing.is_split)
    }

    fn in_nested_graph(&self) -> bool {
        self.in_loop() || self.in_on_wait
    }
}

impl StepScope {
    fn new(scope_id: Option<&str>, placement: Option<Placement>) -> Self {
        Self {
            scope_id: scope_id.map(str::to_string),
            placement,
        }
    }

    /// The scope to fetch referenced step records under. A placed step reads
    /// records only from its own iteration (see [`scoped_step_record`]), so
    /// fetching just those keeps a busy loop's other iterations from crowding
    /// them out of a capped page. `None` at the top level, or when the step
    /// isn't placed and reads the newest record of any scope.
    fn records_scope(&self) -> Option<&str> {
        self.placement.as_ref().and(self.scope_id.as_deref())
    }

    /// Each enclosing loop's iteration index, outermost first. The runtime
    /// builds the scope id as `sc_<loop>_<i>` and appends `_<loop>_<i>` per
    /// nested loop; reading it against the known loop ids keeps the parse
    /// exact even when an id itself ends in `_<digits>`.
    fn iteration_indices(&self) -> Option<Vec<u64>> {
        let placement = self.placement.as_ref()?;
        if !placement.in_loop() {
            return Some(Vec::new());
        }
        let mut rest = self.scope_id.as_deref()?.strip_prefix("sc")?;
        let mut indices = Vec::with_capacity(placement.loops.len());
        for enclosing in &placement.loops {
            rest = rest
                .strip_prefix('_')?
                .strip_prefix(enclosing.step_id.as_str())?
                .strip_prefix('_')?;
            let end = rest.find('_').unwrap_or(rest.len());
            indices.push(rest[..end].parse().ok()?);
            rest = &rest[end..];
        }
        rest.is_empty().then_some(indices)
    }

    /// The iteration index of the enclosing loop at `position` (outermost
    /// first). The innermost one is also the scope id's trailing segment,
    /// which stands in when the full parse fails.
    fn loop_index(&self, position: usize) -> Option<u64> {
        if let Some(indices) = self.iteration_indices() {
            return indices.get(position).copied();
        }
        let innermost = self.placement.as_ref()?.loops.len().checked_sub(1)?;
        (position == innermost)
            .then(|| loop_index_from_scope_id(self.scope_id.as_deref()?))
            .flatten()
    }
}

/// Find `step_id`'s definition in a fetched workflow — at the top level or in
/// a Split/While `subgraph` or WaitForSignal `onWait` graph, at any depth —
/// together with where it sits.
fn locate_step<'a>(
    workflow: &'a serde_json::Value,
    step_id: &str,
) -> Option<(&'a serde_json::Value, Placement)> {
    let steps = workflow
        .pointer("/data/definition/executionGraph/steps")
        .or_else(|| workflow.pointer("/data/executionGraph/steps"))?;
    let mut placement = Placement::default();
    let definition = locate_in_graph(steps, step_id, &mut placement)?;
    Some((definition, placement))
}

/// Depth-first search of a graph's `steps` map and the graphs nested in it,
/// recording on the way down which containers the step sits in.
fn locate_in_graph<'a>(
    steps: &'a serde_json::Value,
    step_id: &str,
    placement: &mut Placement,
) -> Option<&'a serde_json::Value> {
    let steps = steps.as_object()?;
    if let Some(definition) = steps.get(step_id) {
        placement.siblings = steps.keys().cloned().collect();
        return Some(definition);
    }
    for (id, step) in steps {
        if let Some(subgraph) = step.pointer("/subgraph/steps") {
            let is_split = match step.get("stepType").and_then(|t| t.as_str()) {
                Some("Split") => true,
                Some("While") => false,
                _ => continue,
            };
            placement.loops.push(EnclosingLoop {
                step_id: id.clone(),
                is_split,
                variables: ["/config/variables", "/subgraph/variables"]
                    .into_iter()
                    .filter_map(|pointer| step.pointer(pointer)?.as_object())
                    .flat_map(|variables| variables.keys().cloned())
                    .collect(),
            });
            if let Some(definition) = locate_in_graph(subgraph, step_id, placement) {
                return Some(definition);
            }
            placement.loops.pop();
        }
        if let Some(on_wait) = step.pointer("/onWait/steps") {
            let outer = std::mem::replace(&mut placement.in_on_wait, true);
            if let Some(definition) = locate_in_graph(on_wait, step_id, placement) {
                return Some(definition);
            }
            placement.in_on_wait = outer;
        }
    }
    None
}

/// Helper: find a step by ID in the step summaries response.
fn find_step_in_summaries<'a>(
    summaries: &'a serde_json::Value,
    step_id: &str,
) -> Option<&'a serde_json::Value> {
    summaries
        .pointer("/data/steps")
        .and_then(|s| s.as_array())
        .and_then(|steps| {
            steps
                .iter()
                .find(|s| s.get("stepId").and_then(|v| v.as_str()) == Some(step_id))
        })
}

/// The step record a `steps.<id>` reference reads for a step at `scope`. Once
/// the step is placed that is the record from its own iteration — the same
/// scope id, both absent at the top level — since each iteration has its own
/// `steps` map; otherwise the newest record of that id.
fn scoped_step_record<'a>(
    summaries: &'a serde_json::Value,
    step_id: &str,
    scope: &StepScope,
) -> Option<&'a serde_json::Value> {
    if scope.placement.is_none() {
        return find_step_in_summaries(summaries, step_id);
    }
    summaries
        .pointer("/data/steps")?
        .as_array()?
        .iter()
        .find(|s| {
            s.get("stepId").and_then(|v| v.as_str()) == Some(step_id)
                && s.get("scopeId").and_then(|v| v.as_str()) == scope.scope_id.as_deref()
        })
}

/// What a reference resolves to for one step, as far as the tools can tell.
#[derive(Debug, Clone, PartialEq)]
enum Resolution {
    /// The value the step sees.
    Found(serde_json::Value),
    /// Nothing there: at run time the reference resolves to null, or to its
    /// declared default. Carries the reason when it isn't plain absence.
    Missing(Option<&'static str>),
    /// There is a value, but only the running workflow has it: it is never
    /// stored, so the tools can't show it.
    RuntimeOnly(&'static str),
}

impl Resolution {
    fn at(value: &serde_json::Value, path: &[String]) -> Self {
        resolve_json_path(value, path).map_or(Self::Missing(None), Self::Found)
    }

    fn found(self) -> Option<serde_json::Value> {
        match self {
            Self::Found(value) => Some(value),
            _ => None,
        }
    }

    /// The reference's `default`, when the runtime would use it: as its
    /// `resolve_lookup` does, a found `null` or a miss falls back to it. Never
    /// for a runtime-only value, which the runtime does have.
    fn default_from(&self, envelope: &serde_json::Value) -> Option<serde_json::Value> {
        match self {
            Self::Found(serde_json::Value::Null) | Self::Missing(_) => {
                envelope.get("default").cloned()
            }
            Self::Found(_) | Self::RuntimeOnly(_) => None,
        }
    }
}

const DATA_IN_SPLIT: &str = "Inside a Split, data is the current element of the nearest Split, \
     not the workflow input. It is never stored, so its value is known only at run time.";
const ITEM_IN_SPLIT: &str = "item is the current element of the nearest Split. It is never \
     stored, so its value is known only at run time.";
const LOOP_OUTPUTS: &str = "loop.outputs is the previous While iteration's output. It is never \
     stored, so its value is known only at run time.";
const INDEX_UNKNOWN: &str = "The iteration indices could not be read from this step's scope id, \
     so they are known only at run time.";
const STEP_OUTSIDE_GRAPH: &str = "Only steps in the referencing step's own graph are visible: \
     every Split/While iteration and onWait run starts with an empty steps map, and the top \
     level never sees the steps inside a loop. This reference resolves to null (or its \
     default) at run time.";
const LOOP_VARIABLE: &str = "Bound by an enclosing Split/While on each iteration (its variables \
     mapping), so its value is known only at run time.";
const VARIABLES_IN_NESTED_GRAPH: &str = "Inside a Split/While iteration or an onWait graph, \
     variables also holds values the runtime binds for that run, so the whole object is known \
     only at run time. Reference a single variable instead.";

/// Resolve a `steps.<id>.<path>`, `data.<path>`, `variables.<path>`,
/// `workflow.<path>`, `loop.<path>`, `iteration.<path>`, `item.<path>` or
/// bare `__error.<path>`/`error.<path>` reference for the step at `scope`,
/// against step summaries / execution input.
///
/// This is the single source of truth for reference resolution in the MCP debug
/// tools — `inspect_step`, `why_execution_failed`, and `trace_reference` all route
/// step-output resolution through it so the diagnostic can never diverge from how
/// the workflow runtime resolves the same path. That divergence is exactly what
/// silently returned `null` for nested step-output references for two months: a
/// step summary's `outputs` field is the full step *envelope*
/// (`{ "outputs": <actual>, "stepId", "stepType", ... }`) — the runtime
/// `steps.<id>` value — so the path after the step id (the leading `outputs`
/// segment included) is walked against it directly.
fn resolve_reference(
    ref_path: &str,
    summaries: &serde_json::Value,
    execution: &serde_json::Value,
    scope: &StepScope,
) -> Resolution {
    // Tokenized exactly as the runtime reads the path, so a bracketed spelling
    // (`steps['fetch'].outputs`, `data["a.b"]`) resolves like the dotted one.
    let segments = reference_segments(ref_path);
    match segments.split_first() {
        Some((root, rest)) => resolve_root(root, rest, summaries, execution, scope),
        None => Resolution::Missing(None),
    }
}

/// The per-root half of [`resolve_reference`], over already-tokenized
/// segments, so `workflow.inputs.<root>.*` can hand its tail to the same arm.
fn resolve_root(
    root: &str,
    rest: &[String],
    summaries: &serde_json::Value,
    execution: &serde_json::Value,
    scope: &StepScope,
) -> Resolution {
    use Resolution::{Found, Missing, RuntimeOnly};
    let placement = scope.placement.as_ref();
    match root {
        "steps" => {
            let Some((source_step_id, field_path)) = rest.split_first() else {
                return Missing(None);
            };
            if is_error_alias(source_step_id) {
                // `__error`/`error` aren't real steps — the runtime injects the
                // captured onError envelope under this synthetic id when routing
                // to a failure handler (see `error_steps` in
                // runtara-workflow-stdlib). The MCP tools only see historical
                // step summaries, not which specific failure triggered a given
                // onError edge, so surface the first failed step's error as a
                // best-effort match — the same "primary failure" step
                // `why_execution_failed` already reports.
                return find_error_envelope(summaries).map_or(Missing(None), |envelope| {
                    Resolution::at(&envelope, field_path)
                });
            }
            if placement.is_some_and(|p| !p.siblings.contains(source_step_id.as_str())) {
                return Missing(Some(STEP_OUTSIDE_GRAPH));
            }
            // A step summary's `outputs` field is the full step *envelope*
            // (`{ "outputs": <actual>, "stepId", "stepType", ... }`) — exactly the
            // runtime `steps.<id>` value. Resolve the remainder after the step id
            // (the leading `outputs` segment included) against that envelope, the
            // same way the workflow runtime resolves `steps.<id>.<path>`.
            match scoped_step_record(summaries, source_step_id, scope)
                .and_then(|record| record.get("outputs"))
            {
                Some(envelope) => Resolution::at(envelope, field_path),
                None => Missing(None),
            }
        }
        // The bare onError aliases: `build_source` mirrors `steps.__error` to
        // the source root during onError dispatch, so they read the same
        // envelope as the `steps.__error` arm above.
        "__error" | "error" => find_error_envelope(summaries)
            .map_or(Missing(None), |envelope| Resolution::at(&envelope, rest)),
        // A bare `data` / `variables` is the whole object, as at runtime. A
        // Split binds `data` to its current element, and a While or onWait
        // graph inside it keeps that binding.
        "data" if placement.is_some_and(Placement::in_split) => RuntimeOnly(DATA_IN_SPLIT),
        "data" => instance_data(execution).map_or(Missing(None), |data| Resolution::at(data, rest)),
        "variables" => {
            if let Some(reason) = runtime_only_variable(rest.first().map(String::as_str), placement)
            {
                return RuntimeOnly(reason);
            }
            instance_variables(execution)
                .map_or(Missing(None), |variables| Resolution::at(variables, rest))
        }
        // `build_source` sets `workflow` to `{inputs: {data, variables}}` from
        // the same `data` and `variables` the step sees, so its two subtrees
        // resolve exactly like those roots.
        "workflow" => match rest {
            [inputs, part, tail @ ..]
                if inputs == "inputs" && (part == "data" || part == "variables") =>
            {
                resolve_root(part, tail, summaries, execution, scope)
            }
            [] => workflow_inputs(rest, summaries, execution, scope),
            [inputs] if inputs == "inputs" => workflow_inputs(rest, summaries, execution, scope),
            _ => Missing(None),
        },
        // `loop` is the innermost enclosing While's `{index, outputs}`; a Split
        // keeps its parent's, so outside any While there is none. Its index is
        // recoverable from the scope id, its outputs never are.
        "loop" => {
            let Some(position) =
                placement.and_then(|p| p.loops.iter().rposition(|enclosing| !enclosing.is_split))
            else {
                return Missing(None);
            };
            match rest.split_first() {
                Some((field, tail)) if field == "index" => scope
                    .loop_index(position)
                    .map_or(RuntimeOnly(INDEX_UNKNOWN), |index| {
                        Resolution::at(&json!(index), tail)
                    }),
                Some((field, _)) if field == "outputs" => RuntimeOnly(LOOP_OUTPUTS),
                Some(_) => Missing(None),
                None => RuntimeOnly(LOOP_OUTPUTS),
            }
        }
        // `iteration` is `{index, indices, item}` for the innermost Split/While
        // around the step; `item` is the nearest Split's element (null in a
        // While with no Split around it).
        "iteration" => {
            let Some(placement) = placement.filter(|p| p.in_loop()) else {
                return Missing(None);
            };
            let innermost = placement.loops.len() - 1;
            match rest.split_first() {
                Some((field, tail)) if field == "index" => scope
                    .loop_index(innermost)
                    .map_or(RuntimeOnly(INDEX_UNKNOWN), |index| {
                        Resolution::at(&json!(index), tail)
                    }),
                Some((field, tail)) if field == "indices" => scope
                    .iteration_indices()
                    .map_or(RuntimeOnly(INDEX_UNKNOWN), |indices| {
                        Resolution::at(&json!(indices), tail)
                    }),
                Some((field, _)) if field == "item" && placement.in_split() => {
                    RuntimeOnly(ITEM_IN_SPLIT)
                }
                Some((field, tail)) if field == "item" => {
                    Resolution::at(&serde_json::Value::Null, tail)
                }
                Some(_) => Missing(None),
                None if placement.in_split() => RuntimeOnly(ITEM_IN_SPLIT),
                None => scope
                    .iteration_indices()
                    .map_or(RuntimeOnly(INDEX_UNKNOWN), |indices| {
                        Found(json!({
                            "index": indices.last(),
                            "indices": indices,
                            "item": null,
                        }))
                    }),
            }
        }
        "item" if placement.is_some_and(Placement::in_split) => RuntimeOnly(ITEM_IN_SPLIT),
        _ => Missing(None),
    }
}

/// A bare `workflow` / `workflow.inputs`: known only when both of its halves,
/// the step's `data` and `variables`, are.
fn workflow_inputs(
    rest: &[String],
    summaries: &serde_json::Value,
    execution: &serde_json::Value,
    scope: &StepScope,
) -> Resolution {
    let data = resolve_root("data", &[], summaries, execution, scope);
    let variables = resolve_root("variables", &[], summaries, execution, scope);
    match (data, variables) {
        (Resolution::RuntimeOnly(reason), _) | (_, Resolution::RuntimeOnly(reason)) => {
            Resolution::RuntimeOnly(reason)
        }
        (Resolution::Found(data), variables) => {
            let workflow = json!({
                "inputs": {
                    "data": data,
                    "variables": variables.found().unwrap_or_else(|| json!({})),
                }
            });
            Resolution::at(&workflow, rest)
        }
        _ => Resolution::Missing(None),
    }
}

/// Why `variables.<name>` (or a bare `variables` when `name` is `None`) has a
/// value only at run time for a step at `placement`, if it does.
/// `with_runtime_variables` rebuilds the rest: declared defaults and stored
/// input. The runtime binds no variables of its own.
fn runtime_only_variable(
    name: Option<&str>,
    placement: Option<&Placement>,
) -> Option<&'static str> {
    let Some(name) = name else {
        return placement
            .is_some_and(Placement::in_nested_graph)
            .then_some(VARIABLES_IN_NESTED_GRAPH);
    };
    placement
        .is_some_and(|p| p.loops.iter().any(|l| l.variables.contains(name)))
        .then_some(LOOP_VARIABLE)
}

/// The workflow input the runtime binds to `data`: the `data` half of the
/// stored `{data, variables}` envelope, or the whole input for an invocation
/// that wasn't wrapped in one.
fn instance_data(execution: &serde_json::Value) -> Option<&serde_json::Value> {
    execution
        .pointer("/data/inputs/data")
        .or_else(|| execution.pointer("/data/inputs"))
}

/// The pointer to the instance's variables in its execution record: inside
/// the `{data, variables}` input envelope when there is one, else beside it.
fn instance_variables_pointer(execution: &serde_json::Value) -> &'static str {
    if execution.pointer("/data/inputs/variables").is_some()
        || execution.pointer("/data/inputs/data").is_some()
    {
        "/data/inputs/variables"
    } else {
        "/data/variables"
    }
}

/// The instance's variables as stored with its execution record. Run them
/// through [`with_runtime_variables`] first to see the runtime's `variables`.
fn instance_variables(execution: &serde_json::Value) -> Option<&serde_json::Value> {
    execution.pointer(instance_variables_pointer(execution))
}

/// True for the synthetic onError step id / bare root (`__error`, `error`).
fn is_error_alias(segment: &str) -> bool {
    segment == "__error" || segment == "error"
}

/// The workflow's declared variables with their default values, flattened the
/// way the compiler bakes them into the workflow (`{name: {type, value}}`
/// becomes `{name: value}`); every run's `variables` starts from these.
fn declared_variables(workflow: &serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    let Some(declared) = workflow
        .pointer("/data/definition/executionGraph/variables")
        .or_else(|| workflow.pointer("/data/executionGraph/variables"))
        .and_then(|variables| variables.as_object())
    else {
        return serde_json::Map::new();
    };
    declared
        .iter()
        .map(|(name, declaration)| {
            let value = match declaration {
                serde_json::Value::Object(fields)
                    if fields.contains_key("type") && fields.contains_key("value") =>
                {
                    fields["value"].clone()
                }
                other => other.clone(),
            };
            (name.clone(), value)
        })
        .collect()
}

/// The instance record with its variables replaced by the set the runtime
/// resolves a top-level `variables.*` against, as far as the tools can rebuild
/// it: the declared defaults from `workflow` (the definition the instance
/// ran) and the stored input variables over them — minus `_`-prefixed ones
/// but `_cache_key_prefix`, which `build_source` drops. What a loop binds per
/// iteration stays out (see [`runtime_only_variable`]).
fn with_runtime_variables(
    mut execution: serde_json::Value,
    workflow: Option<&serde_json::Value>,
) -> serde_json::Value {
    let pointer = instance_variables_pointer(&execution);
    let mut variables = workflow.map(declared_variables).unwrap_or_default();
    if let Some(serde_json::Value::Object(stored)) =
        execution.pointer_mut(pointer).map(serde_json::Value::take)
    {
        variables.extend(
            stored
                .into_iter()
                .filter(|(name, _)| !name.starts_with('_') || name == "_cache_key_prefix"),
        );
    }

    let (parent, _) = pointer.rsplit_once('/').unwrap_or_default();
    if let Some(parent) = execution
        .pointer_mut(parent)
        .and_then(|parent| parent.as_object_mut())
    {
        parent.insert("variables".into(), serde_json::Value::Object(variables));
    }
    execution
}

/// Recover the innermost iteration index of a loop's pass from its scope id:
/// a frame path whose innermost frame on a pass ends the id
/// (`rows~0.while-1~2` is pass 2 of `while-1`).
fn loop_index_from_scope_id(scope_id: &str) -> Option<u64> {
    let key = runtara_durable_keys::parse(scope_id).ok()?;
    key.frames()
        .iter()
        .rev()
        .find_map(|frame| frame.passes().last())
        .map(|pass| u64::from(*pass))
}

/// Locate the error envelope for a `steps.__error.*` / `steps.error.*`
/// reference: the first step in the summaries with a non-null error, mirroring
/// the "primary failure" convention `why_execution_failed` already uses
/// (`failed_steps.first()`).
fn find_error_envelope(summaries: &serde_json::Value) -> Option<serde_json::Value> {
    summaries
        .pointer("/data/steps")
        .and_then(|s| s.as_array())
        .and_then(|steps| steps.iter().find_map(step_error_envelope))
}

/// Recover the richest structured error envelope available for one step,
/// rather than whatever `step_error` collapsed it to (that helper exists to
/// answer "did this step fail", not to expose `.message`/`.category` fields).
///
/// The persisted shape genuinely varies by step type — confirmed against a
/// live server rather than assumed: an `Error` step's structured fields land
/// *flat* on `outputs` (`{_error, category, code, message, severity}`, no
/// nested `error` key — see the `"Error"` arm of `debug_end_output` in
/// runtara-workflow-stdlib), while an Agent failure's `outputs.error` is a raw
/// string, often wrapping a JSON envelope after a `Step <id> failed: Agent
/// <a>::<c>: ` prefix (`DirectJsonManifest::agent_error`). Recover both.
fn step_error_envelope(step: &serde_json::Value) -> Option<serde_json::Value> {
    if let Some(outputs) = step.get("outputs")
        && outputs.get("_error").and_then(|v| v.as_bool()) == Some(true)
    {
        return match outputs.get("error") {
            Some(serde_json::Value::Object(_)) => outputs.get("error").cloned(),
            Some(serde_json::Value::String(text)) => Some(recover_error_envelope(text)),
            // No nested `error` key (e.g. the Error step type): the structured
            // fields already sit flat on `outputs` alongside `_error`.
            _ => Some(outputs.clone()),
        };
    }

    match step.get("error") {
        Some(serde_json::Value::Object(_)) => step.get("error").cloned(),
        Some(serde_json::Value::String(text)) => Some(recover_error_envelope(text)),
        _ => None,
    }
}

/// Recover a structured error envelope from a raw error string, mirroring the
/// runtime's own recovery in `parse_error_envelope` (runtara-workflow-stdlib):
/// try the whole string as JSON first, then a `{...}` embedded after a
/// wrapping prefix. Falls back to wrapping the raw text as `{"message": ...}`
/// so `.message` still resolves to *something* instead of nothing.
fn recover_error_envelope(text: &str) -> serde_json::Value {
    if let Ok(parsed @ serde_json::Value::Object(_)) = serde_json::from_str(text) {
        return parsed;
    }
    if let Some(brace) = text.find('{')
        && let Ok(parsed @ serde_json::Value::Object(_)) =
            serde_json::from_str(text[brace..].trim())
    {
        return parsed;
    }
    json!({ "message": text })
}

/// What a reference envelope (`{valueType: "reference", value, default?}`)
/// hands the step, its `default` applied (see [`Resolution::default_from`]).
/// `None` when the value isn't known here: missing with no default, or
/// runtime-only.
fn resolve_envelope_reference(
    envelope: &serde_json::Value,
    ref_path: &str,
    summaries: &serde_json::Value,
    execution: &serde_json::Value,
    scope: &StepScope,
) -> Option<serde_json::Value> {
    let resolution = resolve_reference(ref_path, summaries, execution, scope);
    resolution
        .default_from(envelope)
        .or_else(|| resolution.found())
}

fn resolve_nested_reference_envelopes(
    value: &serde_json::Value,
    summaries: &serde_json::Value,
    execution: &serde_json::Value,
    scope: &StepScope,
    unresolved_refs: &mut Vec<String>,
) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let fn_call = map.get("fn").and_then(|v| v.as_str());
            if fn_call.is_some()
                && let Some(arguments) = map.get("arguments").and_then(|v| v.as_array())
            {
                let mut resolved = serde_json::Map::new();
                for (key, child) in map {
                    if key == "arguments" {
                        let resolved_args: Vec<serde_json::Value> = arguments
                            .iter()
                            .map(|arg| {
                                if is_unqualified_reference_envelope(arg) {
                                    arg.clone()
                                } else {
                                    resolve_nested_reference_envelopes(
                                        arg,
                                        summaries,
                                        execution,
                                        scope,
                                        unresolved_refs,
                                    )
                                }
                            })
                            .collect();
                        resolved.insert(key.clone(), serde_json::Value::Array(resolved_args));
                    } else {
                        resolved.insert(
                            key.clone(),
                            resolve_nested_reference_envelopes(
                                child,
                                summaries,
                                execution,
                                scope,
                                unresolved_refs,
                            ),
                        );
                    }
                }
                return serde_json::Value::Object(resolved);
            }

            let condition_op = map.get("op").and_then(|v| v.as_str()).map(str::to_owned);
            if let Some(op) = condition_op.as_deref()
                && let Some(arguments) = map.get("arguments").and_then(|v| v.as_array())
            {
                let mut resolved = serde_json::Map::new();
                for (key, child) in map {
                    if key == "arguments" {
                        let resolved_args: Vec<serde_json::Value> = arguments
                            .iter()
                            .enumerate()
                            .map(|(index, arg)| {
                                if index == 0
                                    && is_field_argument_operator(op)
                                    && is_reference_envelope(arg)
                                {
                                    arg.clone()
                                } else {
                                    resolve_nested_reference_envelopes(
                                        arg,
                                        summaries,
                                        execution,
                                        scope,
                                        unresolved_refs,
                                    )
                                }
                            })
                            .collect();
                        resolved.insert(key.clone(), serde_json::Value::Array(resolved_args));
                    } else {
                        resolved.insert(
                            key.clone(),
                            resolve_nested_reference_envelopes(
                                child,
                                summaries,
                                execution,
                                scope,
                                unresolved_refs,
                            ),
                        );
                    }
                }
                return serde_json::Value::Object(resolved);
            }

            let is_reference_envelope =
                matches!(
                    map.get("valueType"),
                    Some(serde_json::Value::String(s)) if s == "reference"
                ) && matches!(map.get("value"), Some(serde_json::Value::String(_)));

            if is_reference_envelope {
                let ref_path = map
                    .get("value")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                let resolved =
                    resolve_envelope_reference(value, ref_path, summaries, execution, scope);
                if let Some(resolved) = resolved {
                    return json!({
                        "valueType": "immediate",
                        "value": resolve_nested_reference_envelopes(
                            &resolved,
                            summaries,
                            execution,
                            scope,
                            unresolved_refs
                        ),
                    });
                }

                unresolved_refs.push(ref_path.to_string());
                return value.clone();
            }

            serde_json::Value::Object(
                map.iter()
                    .map(|(key, child)| {
                        (
                            key.clone(),
                            resolve_nested_reference_envelopes(
                                child,
                                summaries,
                                execution,
                                scope,
                                unresolved_refs,
                            ),
                        )
                    })
                    .collect(),
            )
        }
        serde_json::Value::Array(items) => serde_json::Value::Array(
            items
                .iter()
                .map(|item| {
                    resolve_nested_reference_envelopes(
                        item,
                        summaries,
                        execution,
                        scope,
                        unresolved_refs,
                    )
                })
                .collect(),
        ),
        _ => value.clone(),
    }
}

/// Mirror the runtime's `apply_composite`: a composite payload is an object or
/// array whose leaves are themselves MappingValue envelopes. Resolve each child
/// to its materialized value so inspect_step can surface the final JSON a
/// composite mapping sends to the agent (SYN-450).
fn resolve_composite_payload(
    payload: &serde_json::Value,
    summaries: &serde_json::Value,
    execution: &serde_json::Value,
    scope: &StepScope,
    unresolved_refs: &mut Vec<String>,
) -> serde_json::Value {
    match payload {
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.iter()
                .map(|(key, child)| {
                    (
                        key.clone(),
                        resolve_mapping_envelope(
                            child,
                            summaries,
                            execution,
                            scope,
                            unresolved_refs,
                        ),
                    )
                })
                .collect(),
        ),
        serde_json::Value::Array(items) => serde_json::Value::Array(
            items
                .iter()
                .map(|item| {
                    resolve_mapping_envelope(item, summaries, execution, scope, unresolved_refs)
                })
                .collect(),
        ),
        // A composite payload should be an object/array, but degrade gracefully:
        // resolve any embedded reference envelopes rather than erroring.
        other => {
            resolve_nested_reference_envelopes(other, summaries, execution, scope, unresolved_refs)
        }
    }
}

/// Resolve a single MappingValue envelope (`{valueType, value, ...}`) to its
/// materialized value, mirroring the runtime's `apply_mapping_value`. Used for
/// composite children. `template` and unknown valueTypes degrade gracefully
/// (inspect_step is a best-effort reconstruction, not the runtime).
fn resolve_mapping_envelope(
    envelope: &serde_json::Value,
    summaries: &serde_json::Value,
    execution: &serde_json::Value,
    scope: &StepScope,
    unresolved_refs: &mut Vec<String>,
) -> serde_json::Value {
    match envelope.get("valueType").and_then(|v| v.as_str()) {
        Some("reference") => {
            let path = envelope
                .get("value")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            match resolve_envelope_reference(envelope, path, summaries, execution, scope) {
                Some(resolved) => resolve_nested_reference_envelopes(
                    &resolved,
                    summaries,
                    execution,
                    scope,
                    unresolved_refs,
                ),
                None => {
                    if !path.is_empty() {
                        unresolved_refs.push(path.to_string());
                    }
                    serde_json::Value::Null
                }
            }
        }
        Some("immediate") => {
            let inner = envelope
                .get("value")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            resolve_nested_reference_envelopes(&inner, summaries, execution, scope, unresolved_refs)
        }
        Some("composite") => {
            let inner = envelope
                .get("value")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            resolve_composite_payload(&inner, summaries, execution, scope, unresolved_refs)
        }
        Some("template") => json!({
            "__runtimeTemplate": envelope.get("value").cloned().unwrap_or(serde_json::Value::Null),
        }),
        // Condition-like (`op`+`arguments`) or unknown shapes: best-effort
        // resolve any embedded references in place.
        _ => resolve_nested_reference_envelopes(
            envelope,
            summaries,
            execution,
            scope,
            unresolved_refs,
        ),
    }
}

fn is_reference_envelope(value: &serde_json::Value) -> bool {
    matches!(
        value.get("valueType"),
        Some(serde_json::Value::String(s)) if s == "reference"
    ) && matches!(value.get("value"), Some(serde_json::Value::String(_)))
}

fn is_unqualified_reference_envelope(value: &serde_json::Value) -> bool {
    let Some(path) = value.get("value").and_then(|v| v.as_str()) else {
        return false;
    };
    is_reference_envelope(value) && !is_workflow_reference(path)
}

fn is_field_argument_operator(op: &str) -> bool {
    matches!(
        op.to_ascii_uppercase().as_str(),
        "EQ" | "NE"
            | "GT"
            | "GTE"
            | "LT"
            | "LTE"
            | "STARTS_WITH"
            | "ENDS_WITH"
            | "CONTAINS"
            | "IN"
            | "NOT_IN"
            | "IS_DEFINED"
            | "IS_EMPTY"
            | "IS_NOT_EMPTY"
            | "SIMILARITY_GTE"
            | "MATCH"
            | "COSINE_DISTANCE_LTE"
            | "L2_DISTANCE_LTE"
    )
}

fn is_condition_like(value: &serde_json::Value) -> bool {
    value
        .get("op")
        .and_then(|op| op.as_str())
        .is_some_and(|op| !op.is_empty())
        && value
            .get("arguments")
            .and_then(|arguments| arguments.as_array())
            .is_some()
}

fn output_error_from_step(step: &serde_json::Value) -> Option<serde_json::Value> {
    let outputs = step.get("outputs")?;
    if outputs.get("_error").and_then(|v| v.as_bool()) != Some(true) {
        return None;
    }

    Some(
        outputs
            .get("error")
            .cloned()
            // Kept identical to runtara-core's own envelope fallback
            // (`persistence::common::row::error_from_output_envelope`). Core's
            // value wins where both run, so a divergence here would surface as
            // one failure reported two different ways.
            .unwrap_or_else(|| json!("Output reported _error=true")),
    )
}

fn effective_step_status(step: &serde_json::Value) -> Option<&str> {
    match step.get("status").and_then(|v| v.as_str()) {
        Some("completed") if output_error_from_step(step).is_some() => Some("failed"),
        status => status,
    }
}

fn step_error(step: &serde_json::Value) -> serde_json::Value {
    step.get("error")
        .cloned()
        .or_else(|| output_error_from_step(step))
        .unwrap_or(serde_json::Value::Null)
}

/// Record the references a nested mapping left unresolved on its
/// `resolve_input_mappings` entry, keeping the ones that have a value only at
/// run time (see [`Resolution::RuntimeOnly`]) apart from the ones that are
/// simply missing.
fn note_unresolved_references(
    entry: &mut serde_json::Value,
    unresolved_refs: Vec<String>,
    summaries: &serde_json::Value,
    execution: &serde_json::Value,
    scope: &StepScope,
) {
    if unresolved_refs.is_empty() {
        return;
    }
    let mut missing = Vec::new();
    let mut runtime_only = Vec::new();
    for reference in unresolved_refs {
        match resolve_reference(&reference, summaries, execution, scope) {
            Resolution::RuntimeOnly(reason) => {
                runtime_only.push(json!({ "reference": reference, "reason": reason }))
            }
            _ => missing.push(reference),
        }
    }
    entry["resolutionNote"] = json!(RUNTIME_NESTED_REFERENCE_NOTE);
    if !missing.is_empty() {
        entry["unresolvedNestedReferences"] = json!(missing);
    }
    if !runtime_only.is_empty() {
        entry["runtimeOnlyReferences"] = json!(runtime_only);
    }
}

/// Helper: resolve inputMapping references against step summaries. `scope`
/// places the step this input mapping belongs to (see [`StepScope`]).
fn resolve_input_mappings(
    input_mapping: &serde_json::Value,
    summaries: &serde_json::Value,
    execution: &serde_json::Value,
    scope: &StepScope,
) -> serde_json::Value {
    let Some(mapping_obj) = input_mapping.as_object() else {
        return json!({});
    };

    let mut resolved = serde_json::Map::new();
    for (input_name, mapping_value) in mapping_obj {
        let value_type = mapping_value
            .get("valueType")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let value = mapping_value
            .get("value")
            .cloned()
            .unwrap_or(serde_json::Value::Null);

        let mut entry = json!({
            "mapping": mapping_value,
        });

        match value_type {
            "reference" => {
                if let Some(ref_path) = value.as_str() {
                    // Tokenized as the runtime reads it, like the shared
                    // resolver, so a bracketed root or step id
                    // (`steps['fetch'].outputs`) takes the same arm.
                    let segments = reference_segments(ref_path);
                    // A source step with no record or no outputs yet gets no
                    // `resolvedValue` at all rather than a null.
                    let mut has_value = true;
                    match segments.first().map(String::as_str).unwrap_or("") {
                        "steps" if segments.len() > 1 => {
                            let source_step_id = segments[1].as_str();
                            if is_error_alias(source_step_id) {
                                // Not a real step — see the matching special-case
                                // in resolve_root for why `__error` never shows
                                // up as a step record.
                                entry["source"] = json!("error_context");
                            } else {
                                entry["sourceStep"] = json!(source_step_id);
                                // The record the resolver reads: once the step
                                // is placed, the one from its own iteration.
                                match scoped_step_record(summaries, source_step_id, scope) {
                                    Some(source) => {
                                        entry["sourceStatus"] = source
                                            .get("status")
                                            .cloned()
                                            .unwrap_or(json!("unknown"));
                                        has_value = source.get("outputs").is_some();
                                    }
                                    None => {
                                        entry["sourceStatus"] = json!("not_found");
                                        has_value = false;
                                    }
                                }
                            }
                        }
                        "__error" | "error" => entry["source"] = json!("error_context"),
                        "data" | "workflow" => entry["source"] = json!("workflow_input"),
                        "variables" => {
                            entry["source"] = json!("variable");
                            if let Some(name) = segments.get(1) {
                                entry["variableName"] = json!(name);
                            }
                        }
                        "loop" => entry["source"] = json!("loop"),
                        "iteration" | "item" => entry["source"] = json!("iteration"),
                        _ => {}
                    }
                    // Every root's value comes from the shared resolver, so
                    // this can never diverge from the runtime (see
                    // resolve_reference), with the mapping's `default`
                    // applied the same way as for nested references.
                    let resolution = resolve_reference(ref_path, summaries, execution, scope);
                    match (resolution.default_from(mapping_value), resolution) {
                        (Some(default), resolution) => {
                            entry["resolvedValue"] = default;
                            entry["defaultApplied"] = json!(true);
                            if let Resolution::Missing(Some(reason)) = resolution {
                                entry["resolutionNote"] = json!(reason);
                            }
                        }
                        (None, Resolution::Found(value)) => {
                            if has_value {
                                entry["resolvedValue"] = value;
                            }
                        }
                        (None, Resolution::Missing(reason)) => {
                            if has_value {
                                entry["resolvedValue"] = json!(null);
                            }
                            if let Some(reason) = reason {
                                entry["resolutionNote"] = json!(reason);
                            }
                        }
                        (None, Resolution::RuntimeOnly(reason)) => {
                            entry["resolvedValue"] = json!(null);
                            entry["runtimeOnly"] = json!(true);
                            entry["resolutionNote"] = json!(reason);
                        }
                    }
                }
            }
            "immediate" => {
                let mut unresolved_refs = Vec::new();
                let resolved_value = resolve_nested_reference_envelopes(
                    &value,
                    summaries,
                    execution,
                    scope,
                    &mut unresolved_refs,
                );
                entry["resolvedValue"] = resolved_value;
                note_unresolved_references(
                    &mut entry,
                    unresolved_refs,
                    summaries,
                    execution,
                    scope,
                );
            }
            "composite" => {
                // Mirror the runtime's `apply_composite`: a composite payload is an
                // object/array whose leaves are themselves MappingValue envelopes.
                // Materialize each so the author sees the final JSON the composite
                // sends to the agent (SYN-450).
                let mut unresolved_refs = Vec::new();
                let resolved_value = resolve_composite_payload(
                    &value,
                    summaries,
                    execution,
                    scope,
                    &mut unresolved_refs,
                );
                entry["resolvedValue"] = resolved_value;
                note_unresolved_references(
                    &mut entry,
                    unresolved_refs,
                    summaries,
                    execution,
                    scope,
                );
            }
            "template" => {
                entry["template"] = value;
                entry["resolutionNote"] = json!(
                    "Template rendering is runtime-only and is not evaluated by inspect_step."
                );
            }
            _ if is_condition_like(mapping_value) => {
                let mut unresolved_refs = Vec::new();
                let resolved_value = resolve_nested_reference_envelopes(
                    mapping_value,
                    summaries,
                    execution,
                    scope,
                    &mut unresolved_refs,
                );
                entry["resolvedValue"] = resolved_value;
                note_unresolved_references(
                    &mut entry,
                    unresolved_refs,
                    summaries,
                    execution,
                    scope,
                );
            }
            _ => {}
        }

        resolved.insert(input_name.clone(), entry);
    }

    serde_json::Value::Object(resolved)
}

pub async fn inspect_step(
    server: &SmoMcpServer,
    params: InspectStepParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let workflow_id = params.workflow_id.clone();
    let instance_id = params.instance_id.clone();
    let result = inspect_step_records(server, params).await?;
    Ok(with_step_sources(server, &workflow_id, &instance_id, result).await)
}

async fn inspect_step_records(
    server: &SmoMcpServer,
    params: InspectStepParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    validate_path_param("instance_id", &params.instance_id)?;

    // Fetch the execution and the definition it ran first: the target's
    // inputMapping decides which other steps are needed for reference
    // resolution, so it must be known before any step payloads are fetched.
    let (execution, workflow) =
        fetch_execution_for_references(server, &params.workflow_id, &params.instance_id).await?;

    // Extract the step's definition — at any depth — and where it sits.
    let located = locate_step(&workflow, &params.step_id);
    let input_mapping = located
        .as_ref()
        .and_then(|(step, _)| step.get("inputMapping"))
        .cloned()
        .unwrap_or(json!({}));

    // The target step is fetched alone with `limit: 1` (newest record — the
    // same one a full listing would resolve to), so a loop-heavy instance can
    // neither push it out of a capped page nor drag unrelated payloads along.
    let target_page = fetch_step_summaries(
        server,
        &params.workflow_id,
        &params.instance_id,
        &StepSummariesFetch {
            step_ids: std::slice::from_ref(&params.step_id),
            status: None,
            scope_id: None,
            limit: 1,
        },
    )
    .await?;
    let target = steps_from_summaries(&target_page)
        .into_iter()
        .next()
        .ok_or_else(|| {
            rmcp::ErrorData::internal_error(
                format!(
                    "Step '{}' not found in execution {}",
                    params.step_id, params.instance_id
                ),
                None,
            )
        })?;

    let scope = StepScope::new(
        target.get("scopeId").and_then(|v| v.as_str()),
        located.map(|(_, placement)| placement),
    );

    // Steps referenced by the mapping are fetched as one batch; anything the
    // mapping doesn't reference never crosses the wire.
    let (mut ref_ids, wants_error) = referenced_step_ids(&input_mapping);
    ref_ids.remove(&params.step_id);
    let mut steps = vec![target.clone()];
    let mut referenced_truncation = None;
    if !ref_ids.is_empty() {
        let ref_ids: Vec<String> = ref_ids.into_iter().collect();
        let refs_page = fetch_step_summaries(
            server,
            &params.workflow_id,
            &params.instance_id,
            &StepSummariesFetch {
                step_ids: &ref_ids,
                status: None,
                scope_id: scope.records_scope(),
                limit: STEP_SUMMARY_FETCH_LIMIT,
            },
        )
        .await?;
        let ref_steps = steps_from_summaries(&refs_page);
        referenced_truncation =
            truncation_flag(ref_steps.len(), total_count_from_summaries(&refs_page));
        steps.extend(ref_steps);
    }
    if wants_error {
        // `steps.__error` resolves to the newest failed step's error envelope.
        let failed_page = fetch_step_summaries(
            server,
            &params.workflow_id,
            &params.instance_id,
            &StepSummariesFetch {
                step_ids: &[],
                status: Some("failed"),
                scope_id: None,
                limit: 1,
            },
        )
        .await?;
        steps.extend(steps_from_summaries(&failed_page));
    }
    let summaries = synthetic_summaries(steps);

    let resolved_inputs = resolve_input_mappings(&input_mapping, &summaries, &execution, &scope);

    let mut response = json!({
        "step": {
            "stepId": target.get("stepId"),
            "stepName": target.get("stepName"),
            "stepType": target.get("stepType"),
            "status": target.get("status"),
            "durationMs": target.get("durationMs"),
            "error": target.get("error"),
        },
        "resolvedInputs": truncate_large_strings(&resolved_inputs),
        "outputs": target
            .get("outputs")
            .map(truncate_large_strings)
            .unwrap_or(serde_json::Value::Null),
    });
    if let Some(truncated) = referenced_truncation {
        response["referencedStepsTruncated"] = truncated;
    }

    json_result(response)
}

/// Fetch an instance record. `full` asks for large inputs unelided: a
/// reference may point into one (the MCP response is re-truncated
/// downstream, so the wire stays bounded).
async fn fetch_instance(
    server: &SmoMcpServer,
    instance_id: &str,
    full: bool,
) -> Result<serde_json::Value, rmcp::ErrorData> {
    let query = if full { "?full=true" } else { "" };
    api_get(
        server,
        &format!("/api/runtime/workflows/instances/{instance_id}{query}"),
    )
    .await
}

/// Fetch the workflow definition `execution` ran — the version recorded on it
/// (`usedVersion`), whose step mappings and declared variable defaults are the
/// ones that applied — or the latest when the record names none.
async fn fetch_definition_for(
    server: &SmoMcpServer,
    workflow_id: &str,
    execution: &serde_json::Value,
) -> Result<serde_json::Value, rmcp::ErrorData> {
    let version = execution
        .pointer("/data/usedVersion")
        .and_then(|v| v.as_i64())
        .filter(|version| *version > 0);
    let path = match version {
        Some(version) => format!("/api/runtime/workflows/{workflow_id}?versionNumber={version}"),
        None => format!("/api/runtime/workflows/{workflow_id}"),
    };
    api_get(server, &path).await
}

/// Fetch what reference resolution needs: the instance record in full, with
/// its variables as a top-level step sees them ([`with_runtime_variables`]),
/// and the definition it ran.
async fn fetch_execution_for_references(
    server: &SmoMcpServer,
    workflow_id: &str,
    instance_id: &str,
) -> Result<(serde_json::Value, serde_json::Value), rmcp::ErrorData> {
    let execution = fetch_instance(server, instance_id, true).await?;
    let workflow = fetch_definition_for(server, workflow_id, &execution).await?;
    let execution = with_runtime_variables(execution, Some(&workflow));
    Ok((execution, workflow))
}

pub async fn why_execution_failed(
    server: &SmoMcpServer,
    params: WhyExecutionFailedParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let workflow_id = params.workflow_id.clone();
    let instance_id = params.instance_id.clone();
    let result = why_execution_failed_records(server, params).await?;
    Ok(with_step_sources(server, &workflow_id, &instance_id, result).await)
}

async fn why_execution_failed_records(
    server: &SmoMcpServer,
    params: WhyExecutionFailedParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    validate_path_param("instance_id", &params.instance_id)?;

    // Fetch execution status — in full, since the failing step's references
    // may point into a large input field the default detail fetch elides.
    let mut execution = fetch_instance(server, &params.instance_id, true).await?;

    let status = execution
        .pointer("/data/status")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();

    // Three targeted fetches replace one full-payload listing: the failed
    // page carries the primary failing step's payload, the running page the
    // in-flight steps, and a count-only fetch the exact record total — each
    // `totalCount` is exact beyond the page limit, so the summary can no
    // longer be silently distorted by a capped listing.
    let failed_page = fetch_step_summaries(
        server,
        &params.workflow_id,
        &params.instance_id,
        &StepSummariesFetch {
            step_ids: &[],
            status: Some("failed"),
            scope_id: None,
            limit: 1,
        },
    )
    .await?;
    let failed_steps = steps_from_summaries(&failed_page);
    let failed_total = total_count_from_summaries(&failed_page);

    let running_page = fetch_step_summaries(
        server,
        &params.workflow_id,
        &params.instance_id,
        &StepSummariesFetch {
            step_ids: &[],
            status: Some("running"),
            scope_id: None,
            limit: IN_FLIGHT_FETCH_LIMIT,
        },
    )
    .await?;
    let running_steps = steps_from_summaries(&running_page);
    let running_total = total_count_from_summaries(&running_page);

    let total_page = fetch_step_summaries(
        server,
        &params.workflow_id,
        &params.instance_id,
        &StepSummariesFetch {
            step_ids: &[],
            status: None,
            scope_id: None,
            limit: 0,
        },
    )
    .await?;
    let total_steps = total_count_from_summaries(&total_page);

    if status != "failed" && failed_total == 0 {
        return json_result(json!({
            "execution": {
                "instanceId": params.instance_id,
                "status": status,
            },
            "message": format!("Execution is not failed (status: {})", status),
        }));
    }

    // Every step record is exactly one of running/completed/failed, so the
    // completed count follows from the other two without a fourth fetch.
    let completed_total = total_steps.saturating_sub(failed_total + running_total);

    // Build failure diagnosis for the primary (newest) failing step
    let mut in_flight_truncation = None;
    let failing_step = if let Some(first_failed) = failed_steps.first() {
        let step_id = first_failed
            .get("stepId")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        // Try to resolve inputs for the failing step, against the definition
        // the instance ran and its variables as a top-level step sees them.
        let workflow = fetch_definition_for(server, &params.workflow_id, &execution)
            .await
            .ok();
        execution = with_runtime_variables(std::mem::take(&mut execution), workflow.as_ref());

        let located = workflow
            .as_ref()
            .and_then(|workflow| locate_step(workflow, step_id));
        let input_mapping = located
            .as_ref()
            .and_then(|(step, _)| step.get("inputMapping"))
            .cloned()
            .unwrap_or(json!({}));

        let scope = StepScope::new(
            first_failed.get("scopeId").and_then(|v| v.as_str()),
            located.map(|(_, placement)| placement),
        );

        // Fetch only the steps the failing step's mapping references; its
        // own record already carries the error, so a `steps.__error`
        // reference resolves against it without another fetch.
        let (mut ref_ids, _wants_error) = referenced_step_ids(&input_mapping);
        ref_ids.remove(step_id);
        let mut steps = vec![first_failed.clone()];
        if !ref_ids.is_empty() {
            let ref_ids: Vec<String> = ref_ids.into_iter().collect();
            let refs_page = fetch_step_summaries(
                server,
                &params.workflow_id,
                &params.instance_id,
                &StepSummariesFetch {
                    step_ids: &ref_ids,
                    status: None,
                    scope_id: scope.records_scope(),
                    limit: STEP_SUMMARY_FETCH_LIMIT,
                },
            )
            .await?;
            steps.extend(steps_from_summaries(&refs_page));
        }
        let summaries = synthetic_summaries(steps);

        let resolved_inputs =
            resolve_input_mappings(&input_mapping, &summaries, &execution, &scope);

        json!({
            "stepId": first_failed.get("stepId"),
            "stepName": first_failed.get("stepName"),
            "stepType": first_failed.get("stepType"),
            "status": effective_step_status(first_failed).unwrap_or("unknown"),
            "error": step_error(first_failed),
            "durationMs": first_failed.get("durationMs"),
            "resolvedInputs": truncate_large_strings(&resolved_inputs),
        })
    } else if status == "failed" && !running_steps.is_empty() {
        // The execution failed but no step recorded an error, yet one or more
        // steps were still in flight (a `step_debug_start` with no matching
        // `step_debug_end`). The run was terminated abruptly — e.g. a guest trap
        // such as the per-instance memory limit being exceeded — before the step
        // could record its outcome. Attribute the instance-level failure reason
        // to the in-flight step(s) so the failure isn't a silent
        // running/null-error record.
        let in_flight: Vec<serde_json::Value> = running_steps
            .iter()
            .map(|s| {
                json!({
                    "stepId": s.get("stepId"),
                    "stepName": s.get("stepName"),
                    "stepType": s.get("stepType"),
                    "scopeId": s.get("scopeId"),
                })
            })
            .collect();
        in_flight_truncation = truncation_flag(in_flight.len(), running_total);
        let first = &running_steps[0];
        json!({
            "stepId": first.get("stepId"),
            "stepName": first.get("stepName"),
            "stepType": first.get("stepType"),
            "scopeId": first.get("scopeId"),
            "status": "interrupted",
            "error": execution.pointer("/data/error"),
            "durationMs": first.get("durationMs"),
            "note": "Step was in flight when the execution terminated abnormally; \
                     no step-level error was recorded. The error shown is the \
                     instance-level failure reason.",
            "inFlightSteps": in_flight,
        })
    } else {
        json!(null)
    };

    let mut response = json!({
        "execution": {
            "instanceId": params.instance_id,
            "status": status,
            "error": execution.pointer("/data/error"),
        },
        "failingStep": failing_step,
        "executionSummary": {
            "totalSteps": total_steps,
            "completed": completed_total,
            "failed": failed_total,
            "running": running_total,
        },
    });
    if let Some(truncated) = in_flight_truncation {
        response["inFlightStepsTruncated"] = truncated;
    }
    json_result(response)
}

#[cfg(test)]
mod tests {

    /// A waiter stops at a terminal state, and at a suspended run only when
    /// asked to (`return_when_waiting`).
    #[test]
    fn a_waiter_stops_at_a_suspension_only_when_asked() {
        for terminal in ["completed", "failed", "timeout", "cancelled"] {
            assert!(super::wait_is_over(terminal, false));
        }
        for waiting in ["suspended", "paused"] {
            assert!(!super::wait_is_over(waiting, false));
            assert!(super::wait_is_over(waiting, true));
        }
        assert!(!super::wait_is_over("running", true));
        assert!(!super::wait_is_over("retrying", true));
    }

    use super::*;
    use schemars::JsonSchema;
    use serde_json::json;

    /// A reference path tokenized as the runtime reads it.
    fn segments(path: &str) -> Vec<String> {
        reference_segments(path)
    }

    /// No step to place: references resolve against the top-level run.
    fn top() -> StepScope {
        StepScope::default()
    }

    /// A step at `scope_id` inside `loops` (`(step id, is Split)`, outermost
    /// first), sharing its graph with `siblings`.
    fn in_loops(scope_id: &str, loops: &[(&str, bool)], siblings: &[&str]) -> StepScope {
        StepScope::new(
            Some(scope_id),
            Some(Placement {
                loops: loops
                    .iter()
                    .map(|(step_id, is_split)| EnclosingLoop {
                        step_id: step_id.to_string(),
                        is_split: *is_split,
                        variables: BTreeSet::new(),
                    })
                    .collect(),
                in_on_wait: false,
                siblings: siblings.iter().map(|id| id.to_string()).collect(),
            }),
        )
    }

    fn generated_property_schema<T: JsonSchema>(property: &str) -> serde_json::Value {
        let schema = serde_json::to_value(schemars::schema_for!(T)).unwrap();
        schema
            .get("properties")
            .and_then(|properties| properties.get(property))
            .cloned()
            .unwrap_or_else(|| panic!("missing property schema for {property}: {schema:#}"))
    }

    /// SYN-448: the diagnostic path resolver must honor Python-style negative
    /// array indices so `inspect_step`/`trace_reference` agree with runtime
    /// reference resolution instead of reporting `-1` as null.
    #[test]
    fn resolve_json_path_supports_negative_indices() {
        let value = json!({ "items": ["a", "b", "c"] });

        assert_eq!(
            resolve_json_path(&value, &segments("items.-1")),
            Some(json!("c"))
        );
        assert_eq!(
            resolve_json_path(&value, &segments("items.-3")),
            Some(json!("a"))
        );
        assert_eq!(
            resolve_json_path(&value, &segments("items.0")),
            Some(json!("a"))
        );
        assert_eq!(resolve_json_path(&value, &segments("items.-4")), None);
        assert_eq!(resolve_json_path(&value, &segments("items.5")), None);
    }

    /// The referenced-id walk decides which steps' payloads are fetched at
    /// all, so it must find `steps.<id>` references in every envelope
    /// position a mapping can hide one: direct references, composite
    /// payloads, condition arguments, fn-call arguments, and envelopes
    /// nested inside immediate values.
    #[test]
    fn referenced_step_ids_finds_references_in_all_mapping_shapes() {
        let mapping = json!({
            "direct": { "valueType": "reference", "value": "steps.fetch.outputs.items" },
            "composite": {
                "valueType": "composite",
                "value": {
                    "nested": { "valueType": "reference", "value": "steps.enrich.outputs" },
                    "list": [
                        { "valueType": "reference", "value": "steps.split_users.outputs.0" }
                    ],
                }
            },
            "condition": {
                "op": "EQ",
                "arguments": [
                    { "valueType": "reference", "value": "steps.check.outputs.flag" },
                    { "valueType": "immediate", "value": true },
                ]
            },
            "fnCall": {
                "fn": "concat",
                "arguments": [
                    { "valueType": "reference", "value": "steps.build.outputs.name" }
                ]
            },
            "immediateWithEnvelope": {
                "valueType": "immediate",
                "value": { "valueType": "reference", "value": "steps.inner.outputs" }
            },
            "notAStep": { "valueType": "reference", "value": "data.orders.0" },
            "errorRef": { "valueType": "reference", "value": "steps.__error.message" },
        });

        let (ids, wants_error) = referenced_step_ids(&mapping);

        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        assert_eq!(
            ids,
            ["build", "check", "enrich", "fetch", "inner", "split_users"]
        );
        assert!(wants_error);

        // `data.*`/`variables.*` roots and plain values contribute nothing.
        let (ids, wants_error) = referenced_step_ids(&json!({
            "a": { "valueType": "reference", "value": "data.x" },
            "b": { "valueType": "immediate", "value": "steps.not_a_reference" },
        }));
        assert!(ids.is_empty());
        assert!(!wants_error);
    }

    /// A capped fetch must say so: flag present (with exact totals) only when
    /// records beyond the page limit exist.
    #[test]
    fn truncation_flag_reports_only_actual_truncation() {
        assert_eq!(truncation_flag(2, 2), None);
        assert_eq!(truncation_flag(0, 0), None);
        assert_eq!(
            truncation_flag(500, 731),
            Some(json!({"returned": 500, "totalMatching": 731}))
        );
    }

    fn summaries() -> serde_json::Value {
        // A step summary's `outputs` is the full step *envelope* produced by the
        // runtime — `{ "outputs": <actual>, "stepId", "stepType", ... }` — not the
        // bare capability output. Reference resolution must walk that envelope the
        // same way the runtime resolves `steps.<id>.outputs.<path>`.
        json!({
            "data": {
                "steps": [
                    {
                        "stepId": "build",
                        "status": "completed",
                        "outputs": {
                            "outputs": {
                                "status": "active",
                                "nested": {"name": "from-step"}
                            },
                            "stepId": "build",
                            "stepName": "Build",
                            "stepType": "Agent"
                        }
                    },
                    {
                        "stepId": "embed",
                        "status": "completed",
                        "outputs": {
                            "outputs": {
                                "embeddings": [[0.1, 0.2, 0.3]]
                            },
                            "stepId": "embed",
                            "stepName": "Embed",
                            "stepType": "Agent"
                        }
                    }
                ]
            }
        })
    }

    fn execution() -> serde_json::Value {
        json!({
            "data": {
                "inputs": {
                    "data": {
                        "customer": {"name": "Ada"},
                        "threshold": 7
                    },
                    "variables": {
                        "limit": 10
                    }
                }
            }
        })
    }

    #[test]
    fn execute_workflow_wait_inputs_schema_declares_object() {
        let inputs = generated_property_schema::<ExecuteWorkflowWaitParams>("inputs");
        assert_eq!(inputs["type"], "object");
        assert_eq!(inputs["required"], serde_json::json!(["data"]));
        assert_eq!(inputs["properties"]["variables"]["type"], "object");
    }

    #[test]
    fn list_executions_query_uses_api_parameter_names() {
        let query = list_executions_query_string(&ListExecutionsParams {
            space_id: Some("sp_gtm".to_string()),
            cut: Some("sp_eu".to_string()),
            parent_instance_id: Some("parent 1".to_string()),
            workflow_id: Some("workflow/needs encoding".to_string()),
            status: Some("running,queued".to_string()),
            page: Some(2),
            size: Some(50),
            sort_by: Some("createdAt".to_string()),
            sort_order: Some("desc".to_string()),
            ..Default::default()
        });

        assert!(query.contains("spaceId=sp_gtm"));
        assert!(query.contains("cut=sp_eu"));
        assert!(query.contains("workflowId=workflow%2Fneeds%20encoding"));
        assert!(query.contains("parentInstanceId=parent%201"));
        assert!(!query.contains("parent_instance_id="));
        assert!(query.contains("status=running%2Cqueued"));
        assert!(query.contains("page=2"));
        assert!(query.contains("size=50"));
        assert!(query.contains("sortBy=createdAt"));
        assert!(query.contains("sortOrder=desc"));
        assert!(!query.contains("workflow_id="));
        assert!(!query.contains("sort_by="));
    }

    #[test]
    fn truncate_large_strings_recurses_with_explicit_envelope() {
        let large = format!(
            "{}{}",
            "a".repeat(DEBUG_STRING_TRUNCATE_THRESHOLD_BYTES),
            "é"
        );
        let value = json!({
            "small": "unchanged",
            "items": [{"body": large}]
        });

        let truncated = truncate_large_strings(&value);

        assert_eq!(truncated["small"], json!("unchanged"));
        assert_eq!(truncated["items"][0]["body"]["_truncated"], json!(true));
        assert_eq!(
            truncated["items"][0]["body"]["_originalSize"],
            json!(DEBUG_STRING_TRUNCATE_THRESHOLD_BYTES + 2)
        );
        assert_eq!(
            truncated["items"][0]["body"]["_preview"]
                .as_str()
                .unwrap()
                .len(),
            DEBUG_STRING_PREVIEW_BYTES
        );
    }

    #[test]
    fn immediate_condition_resolves_nested_references_where_available() {
        let input_mapping = json!({
            "condition": {
                "valueType": "immediate",
                "value": {
                    "type": "operation",
                    "op": "EQ",
                    "arguments": [
                        {"valueType": "reference", "value": "customer_name"},
                        {"valueType": "reference", "value": "steps.build.outputs.nested.name"}
                    ]
                }
            }
        });

        let resolved = resolve_input_mappings(&input_mapping, &summaries(), &execution(), &top());

        assert_eq!(
            resolved["condition"]["resolvedValue"],
            json!({
                "type": "operation",
                "op": "EQ",
                "arguments": [
                    {"valueType": "reference", "value": "customer_name"},
                    {"valueType": "immediate", "value": "from-step"}
                ]
            })
        );
        assert!(resolved["condition"].get("resolutionNote").is_none());
    }

    /// SYN-450: composite mappings now expose a fully materialized `resolvedValue`
    /// (nested immediate/reference/composite envelopes resolved), not just the raw
    /// `mapping` tree.
    #[test]
    fn composite_mapping_resolves_nested_envelopes_to_final_value() {
        let input_mapping = json!({
            "value": {
                "valueType": "composite",
                "value": {
                    "lit": {"valueType": "immediate", "value": "literal"},
                    "from_input": {"valueType": "reference", "value": "data.customer.name"},
                    "from_step": {"valueType": "reference", "value": "steps.build.outputs.status"},
                    "nested": {
                        "valueType": "composite",
                        "value": [
                            {"valueType": "immediate", "value": 1},
                            {"valueType": "reference", "value": "variables.limit"}
                        ]
                    }
                }
            }
        });

        let resolved = resolve_input_mappings(&input_mapping, &summaries(), &execution(), &top());
        let entry = &resolved["value"];

        assert_eq!(
            entry["resolvedValue"],
            json!({
                "lit": "literal",
                "from_input": "Ada",
                "from_step": "active",
                "nested": [1, 10]
            }),
            "composite resolvedValue should materialize nested envelopes: {entry:#}"
        );
        // The raw mapping tree is still surfaced alongside the resolved value.
        assert!(entry.get("mapping").is_some());
        assert!(entry.get("resolutionNote").is_none());
    }

    /// SYN-450: an unresolvable reference inside a composite degrades to null and
    /// is reported under `unresolvedNestedReferences`.
    #[test]
    fn composite_mapping_tracks_unresolved_reference() {
        let input_mapping = json!({
            "value": {
                "valueType": "composite",
                "value": {
                    "ok": {"valueType": "reference", "value": "data.customer.name"},
                    "missing": {"valueType": "reference", "value": "steps.nope.outputs.x"}
                }
            }
        });

        let resolved = resolve_input_mappings(&input_mapping, &summaries(), &execution(), &top());
        let entry = &resolved["value"];

        assert_eq!(entry["resolvedValue"]["ok"], json!("Ada"));
        assert_eq!(entry["resolvedValue"]["missing"], json!(null));
        assert_eq!(
            entry["unresolvedNestedReferences"],
            json!(["steps.nope.outputs.x"])
        );
        assert!(entry.get("resolutionNote").is_some());
    }

    #[test]
    fn condition_resolution_preserves_field_arg_and_resolves_value_arg() {
        let input_mapping = json!({
            "condition": {
                "type": "operation",
                "op": "EQ",
                "arguments": [
                    {"valueType": "reference", "value": "item.status"},
                    {"valueType": "reference", "value": "steps.build.outputs.status"}
                ]
            }
        });

        let resolved = resolve_input_mappings(&input_mapping, &summaries(), &execution(), &top());

        assert_eq!(
            resolved["condition"]["resolvedValue"]["arguments"][0],
            json!({"valueType": "reference", "value": "item.status"})
        );
        assert_eq!(
            resolved["condition"]["resolvedValue"]["arguments"][1],
            json!({"valueType": "immediate", "value": "active"})
        );
        assert!(resolved["condition"].get("resolutionNote").is_none());
        assert!(
            resolved["condition"]
                .get("unresolvedNestedReferences")
                .is_none()
        );
    }

    #[test]
    fn score_expression_resolution_preserves_column_ref_and_resolves_query_vector() {
        let input_mapping = json!({
            "score_expression": {
                "valueType": "immediate",
                "value": {
                    "alias": "distance",
                    "expression": {
                        "fn": "COSINE_DISTANCE",
                        "arguments": [
                            {"valueType": "reference", "value": "embedding"},
                            {"valueType": "reference", "value": "steps.embed.outputs.embeddings.0"}
                        ]
                    }
                }
            }
        });

        let resolved = resolve_input_mappings(&input_mapping, &summaries(), &execution(), &top());

        assert_eq!(
            resolved["score_expression"]["resolvedValue"]["expression"]["arguments"],
            json!([
                {"valueType": "reference", "value": "embedding"},
                {"valueType": "immediate", "value": [0.1, 0.2, 0.3]}
            ])
        );
        assert!(
            resolved["score_expression"]
                .get("unresolvedNestedReferences")
                .is_none()
        );
    }

    #[test]
    fn reference_resolves_array_index_path_through_output_envelope() {
        // Regression for the misreported "EmbedWorkflow nested-path" bug. The
        // diagnostic must resolve `steps.<id>.outputs.<obj>.<idx>.<field>` the same
        // way the runtime does. A step summary's `outputs` is the *envelope*
        // (`{ outputs: <actual>, stepId, ... }`); the resolver previously stripped
        // the literal `outputs` segment and indexed the envelope directly, so any
        // path through a step output came back `null` — e.g. inspect_step /
        // why_execution_failed reported every embed input as null even though the
        // runtime delivered the real value to the child.
        let summaries = json!({
            "data": { "steps": [{
                "stepId": "lookup_file",
                "status": "completed",
                "outputs": {
                    "outputs": { "instances": [{ "customer_id": "53883889550" }] },
                    "stepId": "lookup_file",
                    "stepType": "Agent"
                }
            }]}
        });
        let input_mapping = json!({
            "customer_id": {
                "valueType": "reference",
                "value": "steps.lookup_file.outputs.instances.0.customer_id"
            }
        });

        let resolved = resolve_input_mappings(&input_mapping, &summaries, &execution(), &top());

        assert_eq!(
            resolved["customer_id"]["resolvedValue"],
            json!("53883889550")
        );
        assert_eq!(resolved["customer_id"]["sourceStep"], json!("lookup_file"));
        assert_eq!(resolved["customer_id"]["sourceStatus"], json!("completed"));
    }

    /// `loop` is the innermost enclosing While's context — a Split keeps its
    /// parent's — and `iteration` the innermost loop's, Split or While. Both
    /// indices come from the scope id, read against the known loop ids.
    #[test]
    fn loop_and_iteration_indices_follow_the_enclosing_loops() {
        let resolve = |path: &str, scope: &StepScope| {
            resolve_reference(path, &summaries(), &execution(), scope)
        };
        let found = |value: serde_json::Value| Resolution::Found(value);

        let while_only = in_loops("sc_while_3", &[("while", false)], &[]);
        assert_eq!(resolve("loop.index", &while_only), found(json!(3)));
        assert_eq!(resolve("iteration.index", &while_only), found(json!(3)));
        assert_eq!(resolve("iteration.indices", &while_only), found(json!([3])));
        // In a While with no Split around it, `iteration` is fully known.
        assert_eq!(
            resolve("iteration", &while_only),
            found(json!({ "index": 3, "indices": [3], "item": null }))
        );
        assert_eq!(resolve("iteration.item", &while_only), found(json!(null)));

        // A Split inside a While keeps the While's `loop`.
        let split_in_while = in_loops("sc_w_2_s_5", &[("w", false), ("s", true)], &[]);
        assert_eq!(resolve("loop.index", &split_in_while), found(json!(2)));
        assert_eq!(resolve("iteration.index", &split_in_while), found(json!(5)));
        assert_eq!(
            resolve("iteration.indices", &split_in_while),
            found(json!([2, 5]))
        );

        // A While inside a Split has its own.
        let while_in_split = in_loops("sc_s_1_w_2", &[("s", true), ("w", false)], &[]);
        assert_eq!(resolve("loop.index", &while_in_split), found(json!(2)));
        assert_eq!(
            resolve("iteration.indices", &while_in_split),
            found(json!([1, 2]))
        );

        // No While around a Split step: the runtime has no `loop` at all.
        let split_only = in_loops("sc_split_4", &[("split", true)], &[]);
        assert_eq!(
            resolve("loop.index", &split_only),
            Resolution::Missing(None)
        );
        assert_eq!(resolve("iteration.index", &split_only), found(json!(4)));

        // Loop ids ending in `_<digits>` still parse exactly.
        let tricky = in_loops("sc_while_2_7", &[("while_2", false)], &[]);
        assert_eq!(resolve("loop.index", &tricky), found(json!(7)));
        assert_eq!(resolve("iteration.indices", &tricky), found(json!([7])));

        // Outside any loop neither root exists at run time.
        let top_level = StepScope::new(None, Some(Placement::default()));
        assert_eq!(resolve("loop.index", &top_level), Resolution::Missing(None));
        assert_eq!(
            resolve("iteration.index", &top_level),
            Resolution::Missing(None)
        );
    }

    #[test]
    fn loop_outputs_is_not_reconstructable_from_persisted_state() {
        // Unlike `loop.index`, `loop.outputs` only ever lived in the running
        // iteration and was never persisted — it must be reported as
        // runtime-only rather than fabricated, and so must the bare `loop`
        // object that contains it.
        let in_while = in_loops("sc_while_3", &[("while", false)], &[]);
        for path in ["loop.outputs", "loop.outputs.total", "loop"] {
            assert_eq!(
                resolve_reference(path, &summaries(), &execution(), &in_while),
                Resolution::RuntimeOnly(LOOP_OUTPUTS),
                "{path}"
            );
        }
    }

    #[test]
    fn variables_reference_now_sets_resolved_value() {
        // SYN-467: this arm used to only set `source`/`variableName` metadata and
        // never called the resolver, so inspect_step always reported
        // resolvedValue:null for variable-mapped inputs even though the runtime
        // resolves workflow variables fine.
        let input_mapping = json!({
            "limit": { "valueType": "reference", "value": "variables.limit" }
        });

        let resolved = resolve_input_mappings(&input_mapping, &summaries(), &execution(), &top());

        assert_eq!(resolved["limit"]["resolvedValue"], json!(10));
        assert_eq!(resolved["limit"]["source"], json!("variable"));
        assert_eq!(resolved["limit"]["variableName"], json!("limit"));
    }

    #[test]
    fn template_mapping_reports_runtime_only_rendering() {
        let input_mapping = json!({
            "message": {
                "valueType": "template",
                "value": "Hello {{ data.customer.name }}"
            }
        });

        let resolved = resolve_input_mappings(&input_mapping, &summaries(), &execution(), &top());

        assert_eq!(
            resolved["message"]["resolutionNote"],
            json!("Template rendering is runtime-only and is not evaluated by inspect_step.")
        );
        assert!(resolved["message"].get("resolvedValue").is_none());
    }

    #[test]
    fn completed_step_with_output_error_has_failed_effective_status() {
        let step = json!({
            "status": "completed",
            "outputs": {
                "_error": true,
                "error": {"message": "Capability failed"}
            }
        });

        assert_eq!(effective_step_status(&step), Some("failed"));
        assert_eq!(step_error(&step), json!({"message": "Capability failed"}));
    }

    #[test]
    fn completed_step_without_output_error_keeps_status() {
        let step = json!({
            "status": "completed",
            "outputs": {"ok": true}
        });

        assert_eq!(effective_step_status(&step), Some("completed"));
        assert_eq!(step_error(&step), serde_json::Value::Null);
    }

    /// Segments are walked the way the runtime's `descend` walks them: an
    /// object segment is always a key, and only an index token indexes an
    /// array.
    #[test]
    fn resolve_json_path_reads_segments_like_the_runtime() {
        let value = json!({ "by_slot": { "0": "zero" }, "items": ["a", "b"] });
        assert_eq!(
            resolve_json_path(&value, &segments("by_slot.0")),
            Some(json!("zero"))
        );
        assert_eq!(resolve_json_path(&value, &segments("items[+1]")), None);
        assert_eq!(
            resolve_json_path(&value, &segments("items[1]")),
            Some(json!("b"))
        );
    }

    #[test]
    fn referenced_step_ids_collects_bracketed_ids() {
        let (ids, wants_error) = referenced_step_ids(&json!({
            "a": { "valueType": "reference", "value": "steps['fetch'].outputs" },
            "b": { "valueType": "reference", "value": r#"steps["a.b"].outputs.x"# },
            "c": { "valueType": "reference", "value": r#"steps["__error"].message"# },
        }));
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        assert_eq!(ids, ["a.b", "fetch"]);
        assert!(wants_error);
    }

    /// `fn` call arguments are classified exactly as the runtime classifies
    /// them: by the tokenized root. A bracketed workflow root resolves (the
    /// runtime resolves it before the agent sees it); a column ref, bracketed
    /// or not, stays a reference; and an `item`-rooted ref is a workflow
    /// reference, so it is reported as unresolved rather than shown as a
    /// column name.
    #[test]
    fn score_expression_classifies_bracketed_roots_like_the_runtime() {
        let input_mapping = json!({
            "score_expression": {
                "valueType": "immediate",
                "value": {
                    "alias": "similarity",
                    "expression": {
                        "fn": "SIMILARITY",
                        "arguments": [
                            {"valueType": "reference", "value": "embedding"},
                            {"valueType": "reference", "value": "meta[\"k\"]"},
                            {"valueType": "reference", "value": "steps[\"embed\"].outputs.embeddings[0]"},
                            {"valueType": "reference", "value": "data['threshold']"},
                            {"valueType": "reference", "value": "item.sku"}
                        ]
                    }
                }
            }
        });

        let resolved = resolve_input_mappings(&input_mapping, &summaries(), &execution(), &top());

        assert_eq!(
            resolved["score_expression"]["resolvedValue"]["expression"]["arguments"],
            json!([
                {"valueType": "reference", "value": "embedding"},
                {"valueType": "reference", "value": "meta[\"k\"]"},
                {"valueType": "immediate", "value": [0.1, 0.2, 0.3]},
                {"valueType": "immediate", "value": 7},
                {"valueType": "reference", "value": "item.sku"}
            ])
        );
        // Not placed under a Split, so there is no `item` to resolve (under
        // one it is runtime-only — see the nested runtime-only test).
        assert_eq!(
            resolved["score_expression"]["unresolvedNestedReferences"],
            json!(["item.sku"])
        );
    }

    #[test]
    fn input_mapping_reference_takes_the_bracketed_roots_arm() {
        let input_mapping = json!({
            "status": { "valueType": "reference", "value": r#"steps["build"].outputs.status"# },
            "name": { "valueType": "reference", "value": "data['customer'].name" },
            "limit": { "valueType": "reference", "value": r#"variables["limit"]"# },
        });

        let resolved = resolve_input_mappings(&input_mapping, &summaries(), &execution(), &top());

        assert_eq!(resolved["status"]["sourceStep"], json!("build"));
        assert_eq!(resolved["status"]["resolvedValue"], json!("active"));
        assert_eq!(resolved["name"]["resolvedValue"], json!("Ada"));
        assert_eq!(resolved["limit"]["variableName"], json!("limit"));
        assert_eq!(resolved["limit"]["resolvedValue"], json!(10));
    }

    /// A Split binds `data` to its current element and `item` to the same; a
    /// While or onWait graph inside it keeps that binding. Neither is ever
    /// stored, so for a step under a Split they are runtime-only — and
    /// `workflow.inputs.data`, the same value, with them.
    #[test]
    fn data_and_item_under_a_split_are_runtime_only() {
        let resolve = |path: &str, scope: &StepScope| {
            resolve_reference(path, &summaries(), &execution(), scope)
        };
        let in_split = in_loops("sc_split_4", &[("split", true)], &[]);
        let while_in_split = in_loops("sc_split_1_w_0", &[("split", true), ("w", false)], &[]);
        for scope in [&in_split, &while_in_split] {
            for path in [
                "data.customer.name",
                "data",
                "workflow.inputs.data.threshold",
            ] {
                assert_eq!(
                    resolve(path, scope),
                    Resolution::RuntimeOnly(DATA_IN_SPLIT),
                    "{path}"
                );
            }
            for path in [
                "item",
                "item.sku",
                "item['sku']",
                "iteration.item.sku",
                "iteration",
            ] {
                assert_eq!(
                    resolve(path, scope),
                    Resolution::RuntimeOnly(ITEM_IN_SPLIT),
                    "{path}"
                );
            }
            assert!(matches!(
                resolve("workflow", scope),
                Resolution::RuntimeOnly(_)
            ));
        }

        // A While keeps the workflow input as `data`, and has no `item`.
        let in_while = in_loops("sc_w_0", &[("w", false)], &[]);
        assert_eq!(
            resolve("data.customer.name", &in_while),
            Resolution::Found(json!("Ada"))
        );
        assert_eq!(
            resolve("workflow.inputs.data.threshold", &in_while),
            Resolution::Found(json!(7))
        );
        assert_eq!(resolve("item.sku", &in_while), Resolution::Missing(None));
        // Not placed, or at the top level: no `item` at run time either.
        assert_eq!(resolve("item.sku", &top()), Resolution::Missing(None));
        assert_eq!(resolve("iteration.item", &top()), Resolution::Missing(None));
    }

    /// Every Split/While iteration and onWait run starts with an empty `steps`
    /// map, and the top level never sees the steps inside a loop: a placed
    /// step sees only its own graph's steps, and only their records from its
    /// own iteration.
    #[test]
    fn steps_resolve_only_within_the_same_graph_and_iteration() {
        let summaries = json!({
            "data": {
                "steps": [
                    { "stepId": "fetch", "status": "completed", "scopeId": "sc_split_1",
                      "outputs": { "outputs": { "n": 1 } } },
                    { "stepId": "fetch", "status": "completed", "scopeId": "sc_split_0",
                      "outputs": { "outputs": { "n": 0 } } },
                    { "stepId": "outer", "status": "completed",
                      "outputs": { "outputs": { "ok": true } } },
                ]
            }
        });
        let resolve = |path: &str, scope: &StepScope| {
            resolve_reference(path, &summaries, &execution(), scope)
        };

        // A sibling in the same Split iteration — not the newest record.
        let iteration_0 = in_loops("sc_split_0", &[("split", true)], &["fetch", "use"]);
        assert_eq!(
            resolve("steps.fetch.outputs.n", &iteration_0),
            Resolution::Found(json!(0))
        );
        // A sibling that has no record in this iteration.
        let iteration_2 = in_loops("sc_split_2", &[("split", true)], &["fetch", "use"]);
        assert_eq!(
            resolve("steps.fetch.outputs.n", &iteration_2),
            Resolution::Missing(None)
        );
        // A step outside the loop body is invisible inside it…
        assert_eq!(
            resolve("steps.outer.outputs.ok", &iteration_0),
            Resolution::Missing(Some(STEP_OUTSIDE_GRAPH))
        );
        // …and a top-level step can't see into the loop body.
        let top_level = StepScope::new(
            None,
            Some(Placement {
                siblings: ["outer", "split"].map(String::from).into(),
                ..Placement::default()
            }),
        );
        assert_eq!(
            resolve("steps.outer.outputs.ok", &top_level),
            Resolution::Found(json!(true))
        );
        assert_eq!(
            resolve("steps.fetch.outputs.n", &top_level),
            Resolution::Missing(Some(STEP_OUTSIDE_GRAPH))
        );
        // Unplaced (trace_reference): the newest record, as before.
        assert_eq!(
            resolve("steps.fetch.outputs.n", &top()),
            Resolution::Found(json!(1))
        );

        // inspect_step's mapping view reads the same record and says why.
        let resolved = resolve_input_mappings(
            &json!({
                "mine": { "valueType": "reference", "value": "steps.fetch.outputs.n" },
                "outer": { "valueType": "reference", "value": "steps.outer.outputs.ok" },
            }),
            &summaries,
            &execution(),
            &iteration_0,
        );
        assert_eq!(resolved["mine"]["resolvedValue"], json!(0));
        assert_eq!(resolved["outer"]["sourceStatus"], json!("not_found"));
        assert_eq!(
            resolved["outer"]["resolutionNote"],
            json!(STEP_OUTSIDE_GRAPH)
        );
        assert!(resolved["outer"].get("runtimeOnly").is_none());
    }

    /// Inside a loop, `variables` also holds what the loop binds per
    /// iteration; outside one, the iteration bookkeeping doesn't exist.
    #[test]
    fn variables_bound_by_the_runtime_or_a_loop_are_runtime_only() {
        let resolve = |path: &str, scope: &StepScope| {
            resolve_reference(path, &summaries(), &execution(), scope)
        };
        let mut in_split = in_loops("sc_split_0", &[("split", true)], &[]);
        if let Some(placement) = in_split.placement.as_mut() {
            placement.loops[0].variables.insert("batch".to_string());
            placement.loops[0].variables.insert("limit".to_string());
        }

        // Bound by the loop — even where it shadows a workflow variable.
        assert_eq!(
            resolve("variables.batch", &in_split),
            Resolution::RuntimeOnly(LOOP_VARIABLE)
        );
        assert_eq!(
            resolve("variables.limit", &in_split),
            Resolution::RuntimeOnly(LOOP_VARIABLE)
        );
        assert_eq!(
            resolve("variables", &in_split),
            Resolution::RuntimeOnly(VARIABLES_IN_NESTED_GRAPH)
        );
        assert_eq!(
            resolve("workflow.inputs.variables.batch", &in_split),
            Resolution::RuntimeOnly(LOOP_VARIABLE)
        );
        // The runtime binds no variables of its own: `_item` and the like are
        // no variables at all.
        assert_eq!(
            resolve("variables._item", &in_split),
            Resolution::Missing(None)
        );

        // Everything else still comes from the workflow's variables.
        let in_while = in_loops("sc_w_0", &[("w", false)], &[]);
        assert_eq!(
            resolve("variables.limit", &in_while),
            Resolution::Found(json!(10))
        );
        assert_eq!(
            resolve("variables._loop", &in_while),
            Resolution::Missing(None)
        );
        for scope in [&top(), &in_while] {
            for path in [
                "variables._loop_path",
                "variables['_manifest_graph_path']",
                "workflow.inputs.variables._manifest_graph_path",
                "variables._scope_id",
            ] {
                assert_eq!(resolve(path, scope), Resolution::Missing(None), "{path}");
            }
        }

        let on_wait = StepScope::new(
            None,
            Some(Placement {
                in_on_wait: true,
                ..Placement::default()
            }),
        );
        assert_eq!(
            resolve("variables._signal_id", &on_wait),
            Resolution::Missing(None)
        );
        assert_eq!(
            resolve("variables._signal_id", &top()),
            Resolution::Missing(None)
        );
        assert_eq!(
            resolve("variables", &on_wait),
            Resolution::RuntimeOnly(VARIABLES_IN_NESTED_GRAPH)
        );
        assert_eq!(
            resolve("data.threshold", &on_wait),
            Resolution::Found(json!(7))
        );
    }

    /// `item.*` inside an fn call under a Split is a workflow reference the
    /// tools can't resolve: it is reported as runtime-only, apart from
    /// genuinely missing references, and a `default` doesn't stand in for it.
    #[test]
    fn nested_runtime_only_references_are_listed_apart_from_missing_ones() {
        let mapping = json!({
            "label": {
                "valueType": "immediate",
                "value": {
                    "fn": "concat",
                    "arguments": [
                        { "valueType": "reference", "value": "item.sku", "default": "fallback" },
                        { "valueType": "reference", "value": "steps.ghost.outputs.x" },
                        { "valueType": "reference", "value": "iteration.index" },
                    ]
                }
            }
        });

        let in_split = in_loops("sc_split_7", &[("split", true)], &["ghost", "label"]);
        let resolved = resolve_input_mappings(&mapping, &summaries(), &execution(), &in_split);
        let label = &resolved["label"];
        assert_eq!(
            label["unresolvedNestedReferences"],
            json!(["steps.ghost.outputs.x"])
        );
        let runtime_only = label["runtimeOnlyReferences"].as_array().unwrap();
        assert_eq!(runtime_only.len(), 1);
        assert_eq!(runtime_only[0]["reference"], json!("item.sku"));
        assert_eq!(runtime_only[0]["reason"], json!(ITEM_IN_SPLIT));
        assert_eq!(
            label["resolvedValue"]["arguments"][0]["valueType"],
            json!("reference")
        );
        assert_eq!(
            label["resolvedValue"]["arguments"][2],
            json!({ "valueType": "immediate", "value": 7 })
        );

        // Only runtime-only references: no `unresolvedNestedReferences` key.
        let resolved = resolve_input_mappings(
            &json!({
                "sku": {
                    "valueType": "composite",
                    "value": { "sku": { "valueType": "reference", "value": "item.sku" } }
                }
            }),
            &summaries(),
            &execution(),
            &in_split,
        );
        assert!(resolved["sku"].get("unresolvedNestedReferences").is_none());
        assert_eq!(
            resolved["sku"]["runtimeOnlyReferences"][0]["reference"],
            json!("item.sku")
        );
    }

    /// A found `null` or a miss falls back to the reference's `default`, as
    /// the runtime's `resolve_lookup` does.
    #[test]
    fn nested_reference_defaults_apply_like_the_runtime() {
        let resolved = resolve_input_mappings(
            &json!({
                "pair": {
                    "valueType": "composite",
                    "value": {
                        "missing": { "valueType": "reference", "value": "data.nope", "default": 1 },
                        "found": { "valueType": "reference", "value": "data.threshold", "default": 1 },
                    }
                }
            }),
            &summaries(),
            &execution(),
            &top(),
        );
        assert_eq!(
            resolved["pair"]["resolvedValue"],
            json!({ "missing": 1, "found": 7 })
        );
        assert!(resolved["pair"].get("unresolvedNestedReferences").is_none());
    }

    /// A step inside a loop only exists in its container's nested graph; the
    /// lookup must find it there — and record where it sits.
    #[test]
    fn locate_step_reaches_nested_graphs_and_records_placement() {
        let workflow = json!({
            "data": {
                "definition": {
                    "executionGraph": {
                        "steps": {
                            "top": { "id": "top", "inputMapping": { "a": 1 } },
                            "split": {
                                "id": "split",
                                "stepType": "Split",
                                "config": { "variables": { "batch": {} } },
                                "subgraph": {
                                    "variables": { "declared": {} },
                                    "steps": {
                                        "emit": { "id": "emit", "inputMapping": { "b": 2 } },
                                        "loop": {
                                            "id": "loop",
                                            "stepType": "While",
                                            "subgraph": {
                                                "steps": {
                                                    "deep": { "id": "deep", "inputMapping": { "c": 3 } }
                                                }
                                            }
                                        }
                                    }
                                }
                            },
                            "wait": {
                                "id": "wait",
                                "stepType": "WaitForSignal",
                                "onWait": {
                                    "steps": {
                                        "ping": { "id": "ping", "inputMapping": { "d": 4 } }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });

        let (step, placement) = locate_step(&workflow, "top").unwrap();
        assert_eq!(step["inputMapping"], json!({ "a": 1 }));
        assert!(!placement.in_nested_graph());
        assert_eq!(
            placement.siblings,
            BTreeSet::from(["split", "top", "wait"].map(String::from))
        );

        let (step, placement) = locate_step(&workflow, "emit").unwrap();
        assert_eq!(step["inputMapping"], json!({ "b": 2 }));
        assert_eq!(placement.loops.len(), 1);
        assert!(placement.loops[0].is_split);
        assert_eq!(
            placement.loops[0].variables,
            BTreeSet::from(["batch", "declared"].map(String::from))
        );
        assert_eq!(
            placement.siblings,
            BTreeSet::from(["emit", "loop"].map(String::from))
        );

        let (step, placement) = locate_step(&workflow, "deep").unwrap();
        assert_eq!(step["inputMapping"], json!({ "c": 3 }));
        let loops: Vec<(&str, bool)> = placement
            .loops
            .iter()
            .map(|enclosing| (enclosing.step_id.as_str(), enclosing.is_split))
            .collect();
        assert_eq!(loops, [("split", true), ("loop", false)]);

        let (step, placement) = locate_step(&workflow, "ping").unwrap();
        assert_eq!(step["inputMapping"], json!({ "d": 4 }));
        assert!(placement.in_on_wait && !placement.in_loop());

        assert!(locate_step(&workflow, "missing").is_none());
        // The legacy shape without the `definition` wrapper.
        let legacy = json!({ "data": workflow["data"]["definition"].clone() });
        assert!(locate_step(&legacy, "deep").is_some());
    }

    #[test]
    fn direct_runtime_only_reference_is_marked() {
        let in_while = in_loops("sc_while_3", &[("while", false)], &[]);
        let in_split = in_loops("sc_split_3", &[("split", true)], &[]);
        let resolve = |mapping: serde_json::Value, scope: &StepScope| {
            resolve_input_mappings(&mapping, &summaries(), &execution(), scope)
        };
        let resolved = resolve(
            json!({
                "sku": { "valueType": "reference", "value": "item.sku" },
                "idx": { "valueType": "reference", "value": "iteration.index" },
                "name": { "valueType": "reference", "value": "data.customer.name" },
            }),
            &in_split,
        );
        assert_eq!(resolved["sku"]["source"], json!("iteration"));
        assert_eq!(resolved["sku"]["resolvedValue"], json!(null));
        assert_eq!(resolved["sku"]["runtimeOnly"], json!(true));
        assert_eq!(resolved["sku"]["resolutionNote"], json!(ITEM_IN_SPLIT));
        assert_eq!(resolved["idx"]["resolvedValue"], json!(3));
        assert!(resolved["idx"].get("runtimeOnly").is_none());
        assert_eq!(resolved["name"]["runtimeOnly"], json!(true));
        assert_eq!(resolved["name"]["resolutionNote"], json!(DATA_IN_SPLIT));

        let resolved = resolve(
            json!({
                "prev": { "valueType": "reference", "value": "loop.outputs" },
                "gone": { "valueType": "reference", "value": "variables.missing" },
            }),
            &in_while,
        );
        assert_eq!(resolved["prev"]["runtimeOnly"], json!(true));
        assert_eq!(resolved["gone"]["resolvedValue"], json!(null));
        assert!(resolved["gone"].get("runtimeOnly").is_none());
    }

    /// A placed step reads referenced records only from its own iteration,
    /// so they are fetched from that scope alone: a busy loop's other
    /// iterations can't crowd them out of the capped page.
    #[test]
    fn referenced_records_are_fetched_from_the_steps_own_scope() {
        let in_split = in_loops("sc_split_0", &[("split", true)], &["fetch"]);
        assert_eq!(in_split.records_scope(), Some("sc_split_0"));
        // Top level, and unplaced: no scope filter.
        assert_eq!(
            StepScope::new(None, Some(Placement::default())).records_scope(),
            None
        );
        assert_eq!(
            StepScope::new(Some("sc_split_0"), None).records_scope(),
            None
        );

        let ids = ["fetch".to_string(), "enrich".to_string()];
        let query = step_summaries_query(&StepSummariesFetch {
            step_ids: &ids,
            status: None,
            scope_id: in_split.records_scope(),
            limit: STEP_SUMMARY_FETCH_LIMIT,
        });
        assert_eq!(query, "stepIds=fetch%2Cenrich&scopeId=sc_split_0&limit=500");
        let query = step_summaries_query(&StepSummariesFetch {
            step_ids: &[],
            status: Some("failed"),
            scope_id: None,
            limit: 1,
        });
        assert_eq!(query, "status=failed&limit=1");
    }

    /// A direct reference mapping's `default` applies the way the runtime's
    /// `resolve_lookup` applies it — to a found `null` or a miss — exactly as
    /// for the same reference nested in a composite; never to a runtime-only
    /// value.
    #[test]
    fn direct_reference_default_applies_like_the_runtime() {
        let execution = json!({
            "data": {
                "inputs": {
                    "data": { "null_value": null, "threshold": 7 },
                    "variables": {}
                }
            }
        });
        let reference = |path: &str, default: serde_json::Value| json!({ "valueType": "reference", "value": path, "default": default });
        let mapping = json!({
            "null_field": reference("workflow.inputs.data.null_value", json!("fallback")),
            "missing": reference("data.missing", json!("fb")),
            "present": reference("data.threshold", json!(1)),
        });

        let resolved = resolve_input_mappings(&mapping, &summaries(), &execution, &top());
        assert_eq!(resolved["null_field"]["resolvedValue"], json!("fallback"));
        assert_eq!(resolved["null_field"]["defaultApplied"], json!(true));
        assert_eq!(resolved["missing"]["resolvedValue"], json!("fb"));
        assert_eq!(resolved["missing"]["defaultApplied"], json!(true));
        assert_eq!(resolved["present"]["resolvedValue"], json!(7));
        assert!(resolved["present"].get("defaultApplied").is_none());

        // The same references nested in a composite resolve the same way.
        let composite = resolve_input_mappings(
            &json!({ "all": { "valueType": "composite", "value": mapping } }),
            &summaries(),
            &execution,
            &top(),
        );
        assert_eq!(
            composite["all"]["resolvedValue"],
            json!({ "null_field": "fallback", "missing": "fb", "present": 7 })
        );

        // Runtime-only stays runtime-only; a miss with a reason keeps it.
        let in_split = in_loops("sc_split_0", &[("split", true)], &["use"]);
        let resolved = resolve_input_mappings(
            &json!({
                "sku": reference("item.sku", json!("x")),
                "outer": reference("steps.outer.outputs.ok", json!(false)),
            }),
            &summaries(),
            &execution,
            &in_split,
        );
        assert_eq!(resolved["sku"]["runtimeOnly"], json!(true));
        assert_eq!(resolved["sku"]["resolvedValue"], json!(null));
        assert!(resolved["sku"].get("defaultApplied").is_none());
        assert_eq!(resolved["outer"]["resolvedValue"], json!(false));
        assert_eq!(resolved["outer"]["defaultApplied"], json!(true));
        assert_eq!(
            resolved["outer"]["resolutionNote"],
            json!(STEP_OUTSIDE_GRAPH)
        );
    }
}

/// Where each step of the version a run ran is in that version's source:
/// runtime step id → span (`runtara_dsl::lisp_steps::source_map::step_source_map`). `None`
/// when the run, its version or its source cannot be read or parsed.
async fn step_positions_for_run(
    server: &SmoMcpServer,
    workflow_id: &str,
    instance_id: &str,
) -> Option<StepSources> {
    validate_path_param("workflow_id", workflow_id).ok()?;
    let execution = fetch_instance(server, instance_id, false).await.ok()?;
    let version = execution
        .pointer("/data/usedVersion")
        .and_then(|v| v.as_i64())
        .filter(|v| *v > 0);
    let path = match version {
        Some(v) => format!("/api/runtime/workflows/{workflow_id}/source?version={v}"),
        None => format!("/api/runtime/workflows/{workflow_id}/source"),
    };
    let stored = api_get(server, &path).await.ok()?;
    let source = stored.pointer("/data/source")?.as_str()?;
    let wf = runtara_dsl::lisp_steps::parse_workflow(source).ok()?;
    // A run names its steps as the Runtara Lisp compiler does, and so does the map.
    Some(StepSources {
        spans: runtara_dsl::lisp_steps::source_map::step_source_map(source, &wf),
        notes: runtara_dsl::lisp_steps::source_map::step_notes(source, &wf),
    })
}

/// Each step's position and note in the source of the version a run ran.
struct StepSources {
    spans: std::collections::BTreeMap<String, runtara_lisp::SourceSpanView>,
    notes: std::collections::BTreeMap<String, String>,
}

/// Give every object of `value` that names a `stepId` the step's `source`
/// position, when the map has it.
fn annotate_step_sources(value: &mut serde_json::Value, positions: &StepSources) {
    match value {
        serde_json::Value::Object(map) => {
            let id = map
                .get("stepId")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let span = id.as_deref().and_then(|id| positions.spans.get(id));
            if let Some(note) = id.as_deref().and_then(|id| positions.notes.get(id))
                && !map.contains_key("note")
            {
                map.insert("note".to_string(), json!(note));
            }
            if let Some(span) = span
                && !map.contains_key("source")
            {
                map.insert(
                    "source".to_string(),
                    json!({
                        "line": span.start_line,
                        "col": span.start_col,
                        "endLine": span.end_line,
                        "endCol": span.end_col,
                    }),
                );
            }
            for child in map.values_mut() {
                annotate_step_sources(child, positions);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                annotate_step_sources(item, positions);
            }
        }
        _ => {}
    }
}

/// A step tool's answer with each step's `source` position in the version
/// the run ran. The answer is unchanged when
/// it is not JSON or no position is known.
async fn with_step_sources(
    server: &SmoMcpServer,
    workflow_id: &str,
    instance_id: &str,
    mut result: CallToolResult,
) -> CallToolResult {
    let Some(positions) = step_positions_for_run(server, workflow_id, instance_id).await else {
        return result;
    };
    for block in result.content.iter_mut() {
        let Some(text) = block.as_text() else {
            continue;
        };
        let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&text.text) else {
            continue;
        };
        annotate_step_sources(&mut value, &positions);
        *block = rmcp::model::ContentBlock::text(
            serde_json::to_string_pretty(&value).unwrap_or_default(),
        );
    }
    result
}

#[cfg(test)]
mod step_source_tests {
    use super::*;

    #[test]
    fn steps_are_annotated_with_their_source_position() {
        let src = "(ns demo.where\n  (:require [runtara.core :as wf]))\n\n(defn run [data]\n  (let [pause (wf/delay 10)]\n    {:ok true}))\n";
        let wf = runtara_dsl::lisp_steps::parse_workflow(src).unwrap();
        let positions = StepSources {
            spans: runtara_dsl::lisp_steps::source_map::step_source_map(src, &wf),
            notes: [("pause".to_string(), "why".to_string())].into(),
        };
        assert!(positions.spans.contains_key("pause"));
        let mut value = json!({"data": {"steps": [{"stepId": "pause", "status": "failed"}, {"stepId": "unknown"}]}});
        annotate_step_sources(&mut value, &positions);
        assert_eq!(value["data"]["steps"][0]["source"]["line"], 5, "{value}");
        assert_eq!(value["data"]["steps"][0]["note"], "why", "{value}");
        assert!(value["data"]["steps"][1].get("source").is_none());
    }
}

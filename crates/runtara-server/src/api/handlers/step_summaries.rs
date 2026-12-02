use crate::api::repositories::workflows::WorkflowRepository;
use crate::api::services::spaces::ordered_workflow_steps;
use crate::engine::Engine;
use crate::runtime_types::{InstanceStatus, ListStepSummariesOptions, StepSortOrder, StepStatus};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::Arc;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

/// Query parameters for step summaries endpoint
#[derive(Debug, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
pub struct StepSummariesQuery {
    /// Limit number of results (default: 100, max: 1000)
    pub limit: Option<u32>,
    /// Pagination offset
    pub offset: Option<u32>,
    /// Sort order: "asc" (oldest first) or "desc" (newest first, default)
    pub sort_order: Option<String>,
    /// Filter by status: "running", "suspended", "completed", or "failed".
    /// An unfinished step reads "suspended" while its instance is suspended
    /// and takes the instance's status once the instance is terminal.
    pub status: Option<String>,
    /// Filter by step type (e.g., "Http", "Transform", "Agent")
    pub step_type: Option<String>,
    /// Filter by scope ID (for hierarchical steps in Split/While/EmbedWorkflow)
    pub scope_id: Option<String>,
    /// Filter by parent scope ID
    pub parent_scope_id: Option<String>,
    /// When true, only return steps from root scopes (no parent)
    pub root_scopes_only: Option<bool>,
    /// Comma-separated list of step IDs to restrict the result to
    /// (step IDs containing commas cannot be filtered on)
    pub step_ids: Option<String>,
}

/// Response wrapper for step summaries (used for OpenAPI documentation)
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct StepSummariesResponse {
    pub success: bool,
    pub message: String,
    pub data: StepSummariesResponseData,
}

/// Step summaries response data with pagination info (used for OpenAPI documentation)
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct StepSummariesResponseData {
    pub workflow_id: String,
    pub instance_id: String,
    pub steps: Vec<StepSummaryResponse>,
    pub count: usize,
    pub total_count: u32,
    pub limit: u32,
    pub offset: u32,
}

/// Connection metadata associated with a workflow step.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunStepConnection {
    pub id: String,
    pub title: String,
}

/// One execution attempt of a step (historical retry attempt or current run).
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunStepAttempt {
    pub at: String,
    pub attempt: i32,
    pub outcome: String,
    pub started_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    pub duration_ms: i64,
    pub waited_ms_before: Option<i64>,
    pub manual: bool,
    pub text: String,
    pub error: Option<String>,
}

/// Individual step summary in the response
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct StepSummaryResponse {
    /// Unique step identifier
    pub step_id: String,
    /// 1-based step number in graph execution order
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<i32>,
    /// Human-readable step name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_name: Option<String>,
    /// Step type (e.g., "Http", "Transform", "Agent")
    pub step_type: String,
    /// UI-friendly step kind label
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind_label: Option<String>,
    /// Step execution status: "not_run", "running", "suspended", "completed", "failed"
    /// (or legacy MCP "completed" / "suspended" when filtered)
    pub status: String,
    /// When the step started (null when `not_run`)
    pub started_at: Option<DateTime<Utc>>,
    /// When the step completed (null if still running or `not_run`)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<DateTime<Utc>>,
    /// Execution duration in milliseconds
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    /// Real launch wall-clock (epoch ms) of a parallel branch's async work.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub launched_at_ms: Option<i64>,
    /// Real settle wall-clock (epoch ms) of a parallel branch's async work.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settled_at_ms: Option<i64>,
    /// Step input data
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inputs: Option<Value>,
    /// Step output data (if completed)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outputs: Option<Value>,
    /// Error details (if failed)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
    /// Connection metadata for this step, if any
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection: Option<RunStepConnection>,
    /// Full execution attempt history for this step
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<RunStepAttempt>,
    /// Loop iteration summary stats, if applicable
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iteration_stats: Option<Value>,
    /// Step's scope ID for hierarchy
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
    /// Parent scope ID for nesting
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_scope_id: Option<String>,
}

fn error_from_output_envelope(outputs: Option<&Value>) -> Option<Value> {
    let outputs = outputs?;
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

/// The label an unfinished step takes from its instance: the terminal status
/// once the instance has ended, `suspended` while it is suspended, else
/// `running`.
fn unfinished_step_label(instance_status: Option<InstanceStatus>) -> &'static str {
    match instance_status {
        Some(InstanceStatus::Failed) => "failed",
        Some(InstanceStatus::Cancelled) => "cancelled",
        Some(InstanceStatus::Completed) => "completed",
        Some(InstanceStatus::Suspended) => "suspended",
        _ => "running",
    }
}

/// The store filter a requested status maps to, and whether it can match at
/// all: `running` and `suspended` both select unfinished steps, which match
/// only when their label under the current instance status is the one asked
/// for. `None` for an unknown status (no filter).
fn status_filter(requested: &str, unfinished_label: &str) -> Option<(StepStatus, bool)> {
    match requested.to_lowercase().as_str() {
        label @ ("running" | "suspended") => Some((StepStatus::Running, label == unfinished_label)),
        "completed" => Some((StepStatus::Completed, true)),
        "failed" => Some((StepStatus::Failed, true)),
        _ => None,
    }
}

fn step_status_and_error(
    status: StepStatus,
    unfinished_label: &str,
    outputs: Option<&Value>,
    error: Option<Value>,
) -> (String, Option<Value>) {
    let output_error = error_from_output_envelope(outputs);
    let error = error.or(output_error);
    let status = match status {
        StepStatus::Running => unfinished_label.to_string(),
        StepStatus::Completed if error.is_some() => "failed".to_string(),
        StepStatus::Completed => "completed".to_string(),
        StepStatus::Failed => "failed".to_string(),
    };

    (status, error)
}

fn run_step_status_and_error(
    status: StepStatus,
    instance_status: InstanceStatus,
    outputs: Option<&Value>,
    error: Option<Value>,
) -> (&'static str, Option<Value>) {
    let output_error = error_from_output_envelope(outputs);
    let err = error.or(output_error);
    let outcome = match status {
        StepStatus::Failed => "failed",
        StepStatus::Completed if err.is_some() => "failed",
        StepStatus::Completed => "completed",
        StepStatus::Running => match instance_status {
            InstanceStatus::Suspended => "suspended",
            InstanceStatus::Failed | InstanceStatus::Cancelled => "failed",
            InstanceStatus::Completed => "completed",
            _ => "running",
        },
    };
    (outcome, err)
}

fn format_attempt_error_text(error: &Value) -> String {
    if let Some(s) = error.as_str() {
        return s.to_string();
    }
    if let Some(msg) = error.get("message").and_then(Value::as_str) {
        return msg.to_string();
    }
    error.to_string()
}

fn normalize_archived_outcome(raw: &str) -> &'static str {
    match raw {
        "completed" | "finished" => "completed",
        "timed_out" | "timeout" => "timed_out",
        "suspended" | "waiting" => "suspended",
        "running" => "running",
        _ => "failed",
    }
}

fn attempt_text(outcome: &str, error: Option<&str>) -> String {
    match outcome {
        "completed" => "Completed".to_string(),
        "timed_out" => error
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| "Timed out".to_string()),
        "suspended" => "Waiting".to_string(),
        "running" => "Running".to_string(),
        _ => error
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| "Failed".to_string()),
    }
}

fn build_archived_attempt(a: runtara_core::persistence::StepAttemptRecord) -> RunStepAttempt {
    let outcome = normalize_archived_outcome(&a.status).to_string();
    let text = attempt_text(&outcome, a.error.as_deref());
    RunStepAttempt {
        at: a.started_at.to_rfc3339(),
        attempt: a.attempt,
        outcome,
        started_at: a.started_at,
        completed_at: a.completed_at,
        duration_ms: a.duration_ms.unwrap_or(0),
        waited_ms_before: a.waited_ms_before,
        manual: a.manual,
        text,
        error: a.error,
    }
}

fn select_representative_scoped_summary(
    children: Vec<crate::runtime_types::StepSummary>,
    instance_status: InstanceStatus,
) -> Option<crate::runtime_types::StepSummary> {
    if children.is_empty() {
        return None;
    }
    let mut unfinished: Option<crate::runtime_types::StepSummary> = None;
    let mut first: Option<crate::runtime_types::StepSummary> = None;
    for child in children {
        let (outcome, _) = run_step_status_and_error(
            child.status,
            instance_status,
            child.outputs.as_ref(),
            child.error.clone(),
        );
        if outcome == "failed" {
            return Some(child);
        }
        if unfinished.is_none() && matches!(outcome, "suspended" | "running") {
            unfinished = Some(child);
        } else if first.is_none() {
            first = Some(child);
        }
    }
    unfinished.or(first)
}

fn merge_scoped_archived_attempts(
    records: Vec<runtara_core::persistence::StepAttemptRecord>,
) -> Vec<runtara_core::persistence::StepAttemptRecord> {
    use std::collections::BTreeMap;

    let mut by_attempt: BTreeMap<i32, runtara_core::persistence::StepAttemptRecord> =
        BTreeMap::new();
    for rec in records {
        let rec_failed = matches!(
            normalize_archived_outcome(&rec.status),
            "failed" | "timed_out"
        );
        match by_attempt.entry(rec.attempt) {
            std::collections::btree_map::Entry::Vacant(e) => {
                e.insert(rec);
            }
            std::collections::btree_map::Entry::Occupied(mut e) => {
                let cur_failed = matches!(
                    normalize_archived_outcome(&e.get().status),
                    "failed" | "timed_out"
                );
                if rec_failed && !cur_failed {
                    e.insert(rec);
                }
            }
        }
    }
    by_attempt.into_values().collect()
}

#[allow(clippy::too_many_arguments)]
fn build_run_step_json(
    step_id: &str,
    number: i32,
    step_name: Option<String>,
    step_type: &str,
    kind_label: &str,
    status: &str,
    started_at: Option<DateTime<Utc>>,
    completed_at: Option<DateTime<Utc>>,
    duration_ms: Option<i64>,
    inputs: Option<Value>,
    outputs: Option<Value>,
    error: Option<Value>,
    connection: Option<Value>,
    attempts: Vec<RunStepAttempt>,
    iteration_stats: Option<Value>,
) -> Value {
    let effective_outputs = if status == "failed" {
        Value::Null
    } else {
        outputs.unwrap_or(Value::Null)
    };
    let mut obj = serde_json::Map::new();
    obj.insert("stepId".to_string(), json!(step_id));
    obj.insert("number".to_string(), json!(number));
    obj.insert("stepName".to_string(), json!(step_name));
    obj.insert("stepType".to_string(), json!(step_type));
    obj.insert("kindLabel".to_string(), json!(kind_label));
    obj.insert("status".to_string(), json!(status));
    obj.insert("startedAt".to_string(), json!(started_at));
    obj.insert("completedAt".to_string(), json!(completed_at));
    obj.insert("durationMs".to_string(), json!(duration_ms));
    obj.insert("inputs".to_string(), inputs.unwrap_or(Value::Null));
    obj.insert("outputs".to_string(), effective_outputs);
    obj.insert("error".to_string(), error.unwrap_or(Value::Null));
    obj.insert("connection".to_string(), connection.unwrap_or(Value::Null));
    obj.insert("attempts".to_string(), json!(attempts));
    if let Some(stats) = iteration_stats {
        obj.insert("iterationStats".to_string(), stats);
    }
    Value::Object(obj)
}

async fn fetch_all_step_summaries(
    client: &dyn Engine,
    tenant_id: &str,
    instance_id: &str,
) -> Result<Vec<crate::runtime_types::StepSummary>, crate::runtime_client::RuntimeError> {
    const PAGE_SIZE: u32 = 1000;
    const MAX_PAGES: usize = 1000;
    let mut all = Vec::new();
    let mut offset = 0u32;
    for _ in 0..MAX_PAGES {
        let opts = ListStepSummariesOptions::new()
            .with_limit(PAGE_SIZE)
            .with_offset(offset)
            .with_sort_order(StepSortOrder::Asc);
        let page = client
            .list_step_summaries(tenant_id, instance_id, Some(opts))
            .await?;
        let count = page.steps.len();
        let total = page.total_count as usize;
        all.extend(page.steps);
        if count == 0 || count < PAGE_SIZE as usize || all.len() >= total {
            break;
        }
        offset = offset.saturating_add(PAGE_SIZE);
    }
    Ok(all)
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ScopeAncestry {
    pub parents: HashMap<String, Option<String>>,
    pub steps: HashMap<String, String>,
}

pub(crate) fn build_scope_ancestry_from_events<'a>(
    events: impl IntoIterator<Item = &'a crate::runtime_types::EventSummary>,
) -> ScopeAncestry {
    let mut ancestry = ScopeAncestry::default();
    for ev in events {
        let Some(json) = ev.payload.as_ref() else {
            continue;
        };
        let Some(scope_id) = json
            .get("scope_id")
            .or_else(|| json.get("scopeId"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let parent = json
            .get("parent_scope_id")
            .or_else(|| json.get("parentScopeId"))
            .and_then(Value::as_str)
            .map(str::to_string);
        ancestry
            .parents
            .entry(scope_id.to_string())
            .or_insert(parent);
        if matches!(ev.subtype.as_deref(), Some("scope_enter" | "scope_exit"))
            && let Some(step_id) = json
                .get("step_id")
                .or_else(|| json.get("stepId"))
                .and_then(Value::as_str)
        {
            ancestry
                .steps
                .entry(scope_id.to_string())
                .or_insert_with(|| step_id.to_string());
        }
    }
    ancestry
}

/// Every event of `subtype` an instance recorded, oldest first.
async fn fetch_events_of(
    client: &dyn Engine,
    tenant_id: &str,
    instance_id: &str,
    subtype: &str,
) -> Vec<crate::runtime_types::EventSummary> {
    const PAGE_SIZE: u32 = 1000;
    const MAX_PAGES: usize = 20;
    let mut events = Vec::new();
    let mut offset = 0u32;
    for _ in 0..MAX_PAGES {
        let opts = crate::runtime_types::ListEventsOptions {
            subtype: Some(subtype.to_string()),
            limit: Some(PAGE_SIZE),
            offset: Some(offset),
            sort_order: Some(crate::runtime_types::EventSortOrder::Asc),
            ..Default::default()
        };
        let Ok(page) = client.list_events(tenant_id, instance_id, Some(opts)).await else {
            break;
        };
        let count = page.events.len();
        let total = page.total_count as usize;
        events.extend(page.events);
        if count == 0 || count < PAGE_SIZE as usize || total <= offset as usize + count {
            break;
        }
        offset = offset.saturating_add(PAGE_SIZE);
    }
    events
}

/// Add a completed step for each Log a run recorded (`workflow_log` events), in the scope it
/// ran in, unless the run already has that step there.
pub(crate) fn merge_log_steps(
    summaries: &mut Vec<crate::runtime_types::StepSummary>,
    log_events: &[crate::runtime_types::EventSummary],
) {
    let mut seen: std::collections::HashSet<(String, Option<String>)> = summaries
        .iter()
        .map(|s| (s.step_id.clone(), s.scope_id.clone()))
        .collect();
    for event in log_events {
        let Some(payload) = event.payload.as_ref() else {
            continue;
        };
        let Some(step_id) = payload.get("step_id").and_then(Value::as_str) else {
            continue;
        };
        let text = |key: &str| {
            payload
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let scope_id = text("scope_id");
        if !seen.insert((step_id.to_owned(), scope_id.clone())) {
            continue;
        }
        let at = payload
            .get("timestamp_ms")
            .and_then(Value::as_i64)
            .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)
            .unwrap_or(event.created_at);
        summaries.push(crate::runtime_types::StepSummary {
            step_id: step_id.to_owned(),
            step_name: text("step_name"),
            step_type: "Log".to_owned(),
            status: crate::runtime_types::StepStatus::Completed,
            started_at: at,
            completed_at: Some(at),
            duration_ms: Some(0),
            launched_at_ms: None,
            settled_at_ms: None,
            inputs: None,
            outputs: Some(json!({
                "level": payload.get("level").cloned().unwrap_or(Value::Null),
                "message": payload.get("message").cloned().unwrap_or(Value::Null),
            })),
            error: None,
            scope_id,
            parent_scope_id: text("parent_scope_id"),
        });
    }
}

async fn fetch_scope_ancestry_via_engine(
    client: &dyn Engine,
    tenant_id: &str,
    instance_id: &str,
) -> ScopeAncestry {
    let mut events = Vec::new();
    for subtype in ["scope_enter", "scope_exit"] {
        events.extend(fetch_events_of(client, tenant_id, instance_id, subtype).await);
    }
    build_scope_ancestry_from_events(&events)
}

fn subgraph_step_counts_by_id(
    ordered: &[crate::api::services::spaces::OrderedWorkflowStep],
) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for s in ordered {
        if !s.loop_path.is_empty() {
            *counts.entry(s.step_id.clone()).or_insert(0) += 1;
        }
    }
    counts
}

fn scope_id_matches_step(
    scope_id: &str,
    meta: &crate::api::services::spaces::OrderedWorkflowStep,
    allow_opaque_fallback: bool,
    ancestry: Option<&ScopeAncestry>,
) -> bool {
    if meta.loop_path.is_empty() {
        return false;
    }
    let scope_parent = ancestry.map(|a| &a.parents);
    let scope_step = ancestry.map(|a| &a.steps);
    if runtara_core::persistence::checkpoint_scope::scope_id_matches_loop_path(
        scope_id,
        &meta.loop_path,
        scope_parent,
        scope_step,
    ) {
        return true;
    }
    allow_opaque_fallback
        && !runtara_core::persistence::checkpoint_scope::is_structured_scope_id(scope_id)
}

fn take_matching_scoped_summaries(
    scoped_by_step: &mut HashMap<String, Vec<crate::runtime_types::StepSummary>>,
    meta: &crate::api::services::spaces::OrderedWorkflowStep,
    allow_opaque_fallback: bool,
    ancestry: Option<&ScopeAncestry>,
) -> Vec<crate::runtime_types::StepSummary> {
    if meta.loop_path.is_empty() {
        return Vec::new();
    }
    let Some(entries) = scoped_by_step.get_mut(&meta.step_id) else {
        return Vec::new();
    };
    let mut matched = Vec::new();
    let mut remaining = Vec::new();
    for s in entries.drain(..) {
        let is_match = s
            .scope_id
            .as_deref()
            .is_some_and(|sid| scope_id_matches_step(sid, meta, allow_opaque_fallback, ancestry));
        if is_match {
            matched.push(s);
        } else {
            remaining.push(s);
        }
    }
    *entries = remaining;
    matched
}

fn take_matching_scoped_attempts(
    archived_scoped_by_step: &mut HashMap<
        String,
        Vec<runtara_core::persistence::StepAttemptRecord>,
    >,
    meta: &crate::api::services::spaces::OrderedWorkflowStep,
    allow_opaque_fallback: bool,
    ancestry: Option<&ScopeAncestry>,
) -> Vec<runtara_core::persistence::StepAttemptRecord> {
    if meta.loop_path.is_empty() {
        return Vec::new();
    }
    let Some(entries) = archived_scoped_by_step.get_mut(&meta.step_id) else {
        return Vec::new();
    };
    let mut matched = Vec::new();
    let mut remaining = Vec::new();
    for att in entries.drain(..) {
        let is_match = att
            .scope_id
            .as_deref()
            .is_some_and(|sid| scope_id_matches_step(sid, meta, allow_opaque_fallback, ancestry));
        if is_match {
            matched.push(att);
        } else {
            remaining.push(att);
        }
    }
    *entries = remaining;
    matched
}

/// Handler to get step summaries for a workflow execution
///
/// GET /api/runtime/workflows/{workflow_id}/instances/{instance_id}/steps
///
/// Returns unified step records with paired start/end events. Each step appears
/// once with its complete lifecycle information (inputs, outputs, duration, status).
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/{workflowId}/instances/{instanceId}/steps",
    params(
        ("workflowId" = String, Path, description = "Workflow identifier"),
        ("instanceId" = String, Path, description = "Instance identifier (UUID)"),
        StepSummariesQuery
    ),
    responses(
        (status = 200, description = "Step summaries retrieved successfully", body = StepSummariesResponse),
        (status = 400, description = "Invalid instance ID format or invalid parameter", body = Value),
        (status = 404, description = "Instance not found", body = Value),
        (status = 503, description = "Runtime client not configured", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
pub async fn get_step_summaries(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    Path((workflow_id, instance_id)): Path<(String, String)>,
    Query(query): Query<StepSummariesQuery>,
    State(client): State<Arc<dyn Engine>>,
    State(pool): State<PgPool>,
) -> (StatusCode, Json<Value>) {
    if Uuid::parse_str(&workflow_id).is_err() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "success": false,
                "error": "invalid_id",
                "code": "invalid_id",
                "message": "Invalid workflow ID format",
                "data": Value::Null
            })),
        );
    }
    if Uuid::parse_str(&instance_id).is_err() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "success": false,
                "error": "invalid_id",
                "code": "invalid_id",
                "message": "Invalid instance ID format",
                "data": Value::Null
            })),
        );
    }

    if !client.available() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "success": false,
                "error": "service_unavailable",
                "code": "service_unavailable",
                "message": "Runtime client not configured - step summaries are not available",
                "data": Value::Null
            })),
        );
    }

    let instance_info = match client
        .authorize_execution(&workflow_id, &instance_id, &tenant_id)
        .await
    {
        Ok(info) => info,
        Err(e) => return crate::api::handlers::common::execution_error_response(&e),
    };

    let has_legacy_filters = query.status.is_some()
        || query.step_type.is_some()
        || query.scope_id.is_some()
        || query.parent_scope_id.is_some()
        || query.root_scopes_only.is_some()
        || query.step_ids.is_some();

    let limit = query.limit.map(|l| l.min(1000)).unwrap_or(100);
    let offset = query.offset.unwrap_or(0);

    if has_legacy_filters {
        let mut options = ListStepSummariesOptions::new()
            .with_limit(limit)
            .with_offset(offset);

        if let Some(sort_order_str) = &query.sort_order {
            let sort_order = match sort_order_str.to_lowercase().as_str() {
                "asc" => StepSortOrder::Asc,
                "desc" => StepSortOrder::Desc,
                _ => StepSortOrder::Desc,
            };
            options = options.with_sort_order(sort_order);
        }

        let unfinished_label = unfinished_step_label(Some(instance_info.status));

        let mut filter_matches = true;
        if let Some(status_str) = &query.status
            && let Some((status, matches)) = status_filter(status_str, unfinished_label)
        {
            options = options.with_status(status);
            filter_matches = matches;
        }

        if let Some(step_type) = &query.step_type {
            options = options.with_step_type(step_type);
        }

        if let Some(scope_id) = &query.scope_id {
            options = options.with_scope_id(scope_id);
        }

        if let Some(parent_scope_id) = &query.parent_scope_id {
            options = options.with_parent_scope_id(parent_scope_id);
        }

        if query.root_scopes_only == Some(true) {
            options = options.with_root_scopes_only();
        }

        if let Some(step_ids) = &query.step_ids {
            let ids: Vec<&str> = step_ids
                .split(',')
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .collect();
            if !ids.is_empty() {
                options = options.with_step_ids(ids);
            }
        }

        return match client
            .list_step_summaries(&tenant_id, &instance_id, Some(options))
            .await
        {
            Ok(mut result) => {
                if !filter_matches {
                    result.steps.clear();
                    result.total_count = 0;
                }

                let steps: Vec<StepSummaryResponse> = result
                    .steps
                    .into_iter()
                    .map(|step| {
                        let (status, error) = step_status_and_error(
                            step.status,
                            unfinished_label,
                            step.outputs.as_ref(),
                            step.error,
                        );

                        StepSummaryResponse {
                            step_id: step.step_id,
                            number: None,
                            step_name: step.step_name,
                            step_type: step.step_type,
                            kind_label: None,
                            status,
                            started_at: Some(step.started_at),
                            completed_at: step.completed_at,
                            duration_ms: step.duration_ms,
                            launched_at_ms: step.launched_at_ms,
                            settled_at_ms: step.settled_at_ms,
                            inputs: step.inputs,
                            outputs: step.outputs,
                            error,
                            connection: None,
                            attempts: Vec::new(),
                            iteration_stats: None,
                            scope_id: step.scope_id,
                            parent_scope_id: step.parent_scope_id,
                        }
                    })
                    .collect();

                let count = steps.len();
                let response = json!({
                    "success": true,
                    "message": "Step summaries retrieved successfully",
                    "data": {
                        "workflowId": workflow_id,
                        "instanceId": instance_id,
                        "steps": steps,
                        "count": count,
                        "totalCount": result.total_count,
                        "limit": result.limit,
                        "offset": result.offset
                    }
                });
                (StatusCode::OK, Json(response))
            }
            Err(e) => {
                let error_message = e.to_string();
                if error_message.contains("not found") {
                    return (
                        StatusCode::NOT_FOUND,
                        Json(json!({
                            "success": false,
                            "error": "not_found",
                            "code": "not_found",
                            "message": format!("Instance not found: {}", instance_id),
                            "data": Value::Null
                        })),
                    );
                }
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({
                        "success": false,
                        "error": "internal_error",
                        "code": "internal_error",
                        "message": format!("Failed to retrieve step summaries: {}", error_message),
                        "data": Value::Null
                    })),
                )
            }
        };
    }

    // M4 RunStep projection (graph-ordered, includes `not_run` steps, ascending by default)
    let wf_repo = WorkflowRepository::new(pool);
    let (_, parsed_ver) = crate::workers::runtara_dto::parse_image_id(&instance_info.image_name);
    let version = if parsed_ver > 0 {
        parsed_ver
    } else {
        wf_repo
            .get_latest_version(&tenant_id, &workflow_id)
            .await
            .ok()
            .flatten()
            .unwrap_or(0)
    };
    let (definition, lisp_source) = if version > 0 {
        match wf_repo
            .get_definition_with_lisp(&tenant_id, &workflow_id, version)
            .await
        {
            Ok(Some((def, lisp))) => (Some(def), lisp),
            _ => (None, None),
        }
    } else {
        (None, None)
    };

    let runtime_summaries =
        match fetch_all_step_summaries(client.as_ref(), &tenant_id, &instance_id).await {
            Ok(steps) => steps,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({
                        "success": false,
                        "error": "internal_error",
                        "code": "internal_error",
                        "message": format!("Failed to retrieve step summaries: {e}"),
                        "data": Value::Null
                    })),
                );
            }
        };

    // A Log step leaves no start/end pair, only its `workflow_log` event: it is a
    // step that ran all the same.
    let mut runtime_summaries = runtime_summaries;
    let log_events =
        fetch_events_of(client.as_ref(), &tenant_id, &instance_id, "workflow_log").await;
    merge_log_steps(&mut runtime_summaries, &log_events);

    let archived_attempts = client
        .list_step_attempts(&tenant_id, &instance_id)
        .await
        .unwrap_or_default();
    let has_scoped = runtime_summaries.iter().any(|s| s.scope_id.is_some())
        || archived_attempts.iter().any(|a| a.scope_id.is_some());
    let ancestry = if has_scoped {
        Some(fetch_scope_ancestry_via_engine(client.as_ref(), &tenant_id, &instance_id).await)
    } else {
        None
    };
    let conn_titles: HashMap<String, String> = client
        .tenant_connections(&tenant_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|c| (c.id, c.title))
        .collect();

    // A run whose image the module lowering compiled names its steps as that
    // module does: its image has them. Any other is named by the mirror of
    // the way in use.
    let module_steps = client
        .lisp_module_steps(&tenant_id, &instance_id)
        .await
        .ok()
        .flatten();
    let mut all_steps = match module_steps {
        Some(steps) => assemble_run_steps_over(
            instance_info.status,
            instance_info.retried_at,
            instance_info.retried_from_step,
            crate::api::services::lisp_module_steps::ordered_module_steps(&steps),
            runtime_summaries,
            archived_attempts,
            &conn_titles,
            ancestry.as_ref(),
        ),
        None => assemble_run_steps_from_parts_with_ancestry(
            instance_info.status,
            instance_info.retried_at,
            instance_info.retried_from_step,
            definition.as_ref(),
            lisp_source.as_deref(),
            runtime_summaries,
            archived_attempts,
            &conn_titles,
            ancestry.as_ref(),
        ),
    };

    if query
        .sort_order
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("desc"))
    {
        all_steps.reverse();
    }

    let total_count = all_steps.len() as i64;
    let paged_steps: Vec<Value> = all_steps
        .into_iter()
        .skip(offset as usize)
        .take(limit as usize)
        .collect();
    let count = paged_steps.len();

    (
        StatusCode::OK,
        Json(json!({
            "success": true,
            "message": "Step summaries retrieved successfully",
            "data": {
                "workflowId": workflow_id,
                "instanceId": instance_id,
                "steps": paged_steps,
                "count": count,
                "totalCount": total_count,
                "limit": limit,
                "offset": offset,
            }
        })),
    )
}

/// Assemble graph-ordered `RunStep` JSON objects from pre-fetched runtime parts.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn assemble_run_steps_from_parts(
    instance_status: crate::runtime_types::InstanceStatus,
    retried_at: Option<chrono::DateTime<chrono::Utc>>,
    retried_from_step: Option<i32>,
    definition: Option<&Value>,
    lisp_source: Option<&str>,
    runtime_summaries: Vec<crate::runtime_types::StepSummary>,
    archived_attempts: Vec<runtara_core::persistence::StepAttemptRecord>,
    conn_titles: &HashMap<String, String>,
) -> Vec<Value> {
    assemble_run_steps_from_parts_with_ancestry(
        instance_status,
        retried_at,
        retried_from_step,
        definition,
        lisp_source,
        runtime_summaries,
        archived_attempts,
        conn_titles,
        None,
    )
}

/// Assemble graph-ordered `RunStep` JSON objects using optional `scope_enter`/`scope_exit` ancestry.
#[allow(clippy::too_many_arguments)]
pub(crate) fn assemble_run_steps_from_parts_with_ancestry(
    instance_status: crate::runtime_types::InstanceStatus,
    retried_at: Option<chrono::DateTime<chrono::Utc>>,
    retried_from_step: Option<i32>,
    definition: Option<&Value>,
    lisp_source: Option<&str>,
    runtime_summaries: Vec<crate::runtime_types::StepSummary>,
    archived_attempts: Vec<runtara_core::persistence::StepAttemptRecord>,
    conn_titles: &HashMap<String, String>,
    ancestry: Option<&ScopeAncestry>,
) -> Vec<Value> {
    let ordered = if definition.is_some() || lisp_source.is_some() {
        ordered_workflow_steps(definition, lisp_source)
    } else {
        Vec::new()
    };
    assemble_run_steps_over(
        instance_status,
        retried_at,
        retried_from_step,
        ordered,
        runtime_summaries,
        archived_attempts,
        conn_titles,
        ancestry,
    )
}

/// Assemble `RunStep` JSON objects over `ordered`, the steps of the run's
/// workflow as the run names them: the mirror of the way in use
/// (`ordered_workflow_steps`), or the steps of the module the run's image was
/// compiled to (`lisp_module_steps::ordered_module_steps`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn assemble_run_steps_over(
    instance_status: crate::runtime_types::InstanceStatus,
    retried_at: Option<chrono::DateTime<chrono::Utc>>,
    retried_from_step: Option<i32>,
    ordered: Vec<crate::api::services::spaces::OrderedWorkflowStep>,
    runtime_summaries: Vec<crate::runtime_types::StepSummary>,
    archived_attempts: Vec<runtara_core::persistence::StepAttemptRecord>,
    conn_titles: &HashMap<String, String>,
    ancestry: Option<&ScopeAncestry>,
) -> Vec<Value> {
    let mut archived_by_step: HashMap<String, Vec<runtara_core::persistence::StepAttemptRecord>> =
        HashMap::new();
    let mut archived_scoped_by_step: HashMap<
        String,
        Vec<runtara_core::persistence::StepAttemptRecord>,
    > = HashMap::new();
    for att in archived_attempts {
        if att.scope_id.is_none() {
            archived_by_step
                .entry(att.step_id.clone())
                .or_default()
                .push(att);
        } else {
            archived_scoped_by_step
                .entry(att.step_id.clone())
                .or_default()
                .push(att);
        }
    }
    for vec in archived_by_step.values_mut() {
        vec.sort_by_key(|a| (a.attempt, a.started_at));
    }

    let mut root_summary_by_step: HashMap<String, crate::runtime_types::StepSummary> =
        HashMap::new();
    let mut scoped_by_step: HashMap<String, Vec<crate::runtime_types::StepSummary>> =
        HashMap::new();
    for s in runtime_summaries {
        if s.scope_id.is_none() {
            root_summary_by_step.insert(s.step_id.clone(), s);
        } else {
            scoped_by_step.entry(s.step_id.clone()).or_default().push(s);
        }
    }

    let subgraph_counts = subgraph_step_counts_by_id(&ordered);
    if !ordered.is_empty() {
        ordered
            .into_iter()
            .map(|meta| {
                let conn_val = meta.connection_id.as_ref().map(|cid| {
                    let title = conn_titles.get(cid).cloned().unwrap_or_else(|| cid.clone());
                    json!({ "id": cid, "title": title })
                });
                let allow_opaque = subgraph_counts.get(&meta.step_id).copied().unwrap_or(0) == 1;
                let archived_records = if meta.loop_path.is_empty() {
                    archived_by_step.remove(&meta.step_id).unwrap_or_default()
                } else {
                    merge_scoped_archived_attempts(take_matching_scoped_attempts(
                        &mut archived_scoped_by_step,
                        &meta,
                        allow_opaque,
                        ancestry,
                    ))
                };
                let mut attempts: Vec<RunStepAttempt> = archived_records
                    .into_iter()
                    .map(build_archived_attempt)
                    .collect();

                let scoped_children = take_matching_scoped_summaries(
                    &mut scoped_by_step,
                    &meta,
                    allow_opaque,
                    ancestry,
                );
                let iteration_stats = if scoped_children.is_empty() {
                    None
                } else {
                    let total = scoped_children.len();
                    let mut completed = 0usize;
                    let mut failed = 0usize;
                    for c in &scoped_children {
                        let (outcome, _) = run_step_status_and_error(
                            c.status,
                            instance_status,
                            c.outputs.as_ref(),
                            c.error.clone(),
                        );
                        match outcome {
                            "completed" => completed += 1,
                            "failed" => failed += 1,
                            _ => {}
                        }
                    }
                    Some(json!({
                        "total": total,
                        "completed": completed,
                        "failed": failed,
                    }))
                };

                let rec_opt = if meta.loop_path.is_empty() {
                    root_summary_by_step.remove(&meta.step_id)
                } else {
                    select_representative_scoped_summary(scoped_children, instance_status)
                };

                if let Some(rec) = rec_opt {
                    let (outcome, eff_err) = run_step_status_and_error(
                        rec.status,
                        instance_status,
                        rec.outputs.as_ref(),
                        rec.error,
                    );
                    let next_attempt = attempts.iter().map(|a| a.attempt).max().unwrap_or(0) + 1;
                    let is_manual = retried_at.is_some()
                        && retried_from_step.is_some_and(|fs| meta.number >= fs);
                    let err_str = eff_err.as_ref().map(format_attempt_error_text);
                    let text = attempt_text(outcome, err_str.as_deref());
                    attempts.push(RunStepAttempt {
                        at: rec.started_at.to_rfc3339(),
                        attempt: next_attempt,
                        outcome: outcome.to_string(),
                        started_at: rec.started_at,
                        completed_at: rec.completed_at,
                        duration_ms: rec.duration_ms.unwrap_or(0),
                        waited_ms_before: None,
                        manual: is_manual,
                        text,
                        error: err_str,
                    });
                    build_run_step_json(
                        &meta.step_id,
                        meta.number,
                        Some(meta.step_name),
                        &meta.step_type,
                        &meta.kind_label,
                        outcome,
                        Some(rec.started_at),
                        rec.completed_at,
                        rec.duration_ms,
                        rec.inputs,
                        rec.outputs,
                        eff_err,
                        conn_val,
                        attempts,
                        iteration_stats,
                    )
                } else {
                    build_run_step_json(
                        &meta.step_id,
                        meta.number,
                        Some(meta.step_name),
                        &meta.step_type,
                        &meta.kind_label,
                        "not_run",
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        conn_val,
                        attempts,
                        None,
                    )
                }
            })
            .collect()
    } else {
        let mut collected: Vec<_> = root_summary_by_step.into_values().collect();
        collected.sort_by_key(|s| s.started_at);
        collected
            .into_iter()
            .enumerate()
            .map(|(i, rec)| {
                let num = (i + 1) as i32;
                let (outcome, eff_err) = run_step_status_and_error(
                    rec.status,
                    instance_status,
                    rec.outputs.as_ref(),
                    rec.error,
                );
                let mut attempts: Vec<RunStepAttempt> = archived_by_step
                    .remove(&rec.step_id)
                    .unwrap_or_default()
                    .into_iter()
                    .map(build_archived_attempt)
                    .collect();
                let next_attempt = attempts.iter().map(|a| a.attempt).max().unwrap_or(0) + 1;
                let err_str = eff_err.as_ref().map(format_attempt_error_text);
                let text = attempt_text(outcome, err_str.as_deref());
                attempts.push(RunStepAttempt {
                    at: rec.started_at.to_rfc3339(),
                    attempt: next_attempt,
                    outcome: outcome.to_string(),
                    started_at: rec.started_at,
                    completed_at: rec.completed_at,
                    duration_ms: rec.duration_ms.unwrap_or(0),
                    waited_ms_before: None,
                    manual: false,
                    text,
                    error: err_str,
                });
                build_run_step_json(
                    &rec.step_id,
                    num,
                    rec.step_name,
                    &rec.step_type,
                    &rec.step_type,
                    outcome,
                    Some(rec.started_at),
                    rec.completed_at,
                    rec.duration_ms,
                    rec.inputs,
                    rec.outputs,
                    eff_err,
                    None,
                    attempts,
                    None,
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Log leaves only its `workflow_log` event; a finished run shows it as run, at the
    /// root and in each iteration of the loop it ran in.
    #[test]
    fn a_log_that_ran_is_completed_not_not_run() {
        let src = r#"
(ns wf.probe (:require [runtara.core :as wf]))
(defn run [data]
  (let [_ (wf/log :info "start")
        rows (mapv (fn [item] (do (wf/log :info "row") (wf/set-state {:last item}) item)) (:items data))]
    {:rows rows}))
"#;
        let now = Utc::now();
        let summary = |step_id: &str, step_type: &str, scope: Option<&str>| {
            crate::runtime_types::StepSummary {
                step_id: step_id.into(),
                step_name: None,
                step_type: step_type.into(),
                status: StepStatus::Completed,
                started_at: now,
                completed_at: Some(now),
                duration_ms: Some(1),
                launched_at_ms: None,
                settled_at_ms: None,
                inputs: None,
                outputs: None,
                error: None,
                scope_id: scope.map(str::to_owned),
                parent_scope_id: None,
            }
        };
        let log = |id: i64, scope: Value| crate::runtime_types::EventSummary {
            id,
            instance_id: "i".into(),
            event_type: "custom".into(),
            checkpoint_id: None,
            payload: Some(json!({
                "step_id": "log_1",
                "step_name": "Unnamed",
                "step_type": "Log",
                "level": "info",
                "message": "row",
                "scope_id": scope,
                "timestamp_ms": now.timestamp_millis(),
            })),
            created_at: now,
            subtype: Some("workflow_log".into()),
        };
        let mut summaries = vec![
            summary("rows", "Split", None),
            summary("set_state_2", "SetState", Some("sc_rows_0")),
            summary("set_state_2", "SetState", Some("sc_rows_1")),
        ];
        merge_log_steps(
            &mut summaries,
            &[
                log(1, Value::Null),
                log(2, json!("sc_rows_0")),
                log(3, json!("sc_rows_1")),
                // A duplicate of one already merged changes nothing.
                log(4, json!("sc_rows_1")),
            ],
        );
        assert_eq!(summaries.len(), 6);
        let steps = assemble_run_steps_from_parts(
            InstanceStatus::Completed,
            None,
            None,
            None,
            Some(src),
            summaries,
            vec![],
            &HashMap::new(),
        );
        let got: Vec<(&str, &str)> = steps
            .iter()
            .map(|s| (s["stepId"].as_str().unwrap(), s["status"].as_str().unwrap()))
            .collect();
        assert_eq!(
            got,
            [
                ("log_1", "completed"),
                ("rows", "completed"),
                ("log_1", "completed"),
                ("set_state_2", "completed"),
            ]
        );
        assert_eq!(steps[2]["iterationStats"]["total"], 2);
    }

    #[test]
    fn completed_step_with_output_error_is_reported_failed() {
        let outputs = json!({
            "_error": true,
            "error": {"message": "Capability failed"}
        });

        let (status, error) =
            step_status_and_error(StepStatus::Completed, "running", Some(&outputs), None);

        assert_eq!(status, "failed");
        assert_eq!(error, Some(json!({"message": "Capability failed"})));
    }

    #[test]
    fn completed_step_without_output_error_stays_completed() {
        let outputs = json!({"ok": true});

        let (status, error) =
            step_status_and_error(StepStatus::Completed, "running", Some(&outputs), None);

        assert_eq!(status, "completed");
        assert_eq!(error, None);
    }

    #[test]
    fn an_unfinished_step_reads_as_its_instance() {
        for (instance, label) in [
            (None, "running"),
            (Some(InstanceStatus::Running), "running"),
            (Some(InstanceStatus::Pending), "running"),
            (Some(InstanceStatus::Suspended), "suspended"),
            (Some(InstanceStatus::Completed), "completed"),
            (Some(InstanceStatus::Failed), "failed"),
            (Some(InstanceStatus::Cancelled), "cancelled"),
        ] {
            let unfinished = unfinished_step_label(instance);
            assert_eq!(unfinished, label, "{instance:?}");
            let (status, _) = step_status_and_error(StepStatus::Running, unfinished, None, None);
            assert_eq!(status, label);
            // A finished step keeps its own status whatever the instance is.
            let (status, _) = step_status_and_error(StepStatus::Completed, unfinished, None, None);
            assert_eq!(status, "completed");
        }
    }

    #[test]
    fn running_and_suspended_filters_match_only_the_current_label() {
        let suspended = unfinished_step_label(Some(InstanceStatus::Suspended));
        let running = unfinished_step_label(Some(InstanceStatus::Running));
        assert_eq!(
            status_filter("suspended", suspended),
            Some((StepStatus::Running, true))
        );
        assert_eq!(
            status_filter("SUSPENDED", running),
            Some((StepStatus::Running, false))
        );
        assert_eq!(
            status_filter("running", running),
            Some((StepStatus::Running, true))
        );
        assert_eq!(
            status_filter("running", suspended),
            Some((StepStatus::Running, false))
        );
        assert_eq!(
            status_filter("completed", suspended),
            Some((StepStatus::Completed, true))
        );
        assert_eq!(
            status_filter("failed", running),
            Some((StepStatus::Failed, true))
        );
        assert_eq!(status_filter("bogus", running), None);
    }

    #[test]
    fn run_step_status_and_error_maps_finished_waiting_and_failed() {
        assert_eq!(
            run_step_status_and_error(StepStatus::Completed, InstanceStatus::Completed, None, None)
                .0,
            "completed"
        );
        let err_out = json!({"_error": true, "error": {"message": "boom"}});
        let (st, err) = run_step_status_and_error(
            StepStatus::Completed,
            InstanceStatus::Failed,
            Some(&err_out),
            None,
        );
        assert_eq!(st, "failed");
        assert_eq!(err, Some(json!({"message": "boom"})));
        assert_eq!(
            run_step_status_and_error(StepStatus::Running, InstanceStatus::Suspended, None, None).0,
            "suspended"
        );
        assert_eq!(
            run_step_status_and_error(StepStatus::Running, InstanceStatus::Failed, None, None).0,
            "failed"
        );
        assert_eq!(normalize_archived_outcome("completed"), "completed");
        assert_eq!(normalize_archived_outcome("suspended"), "suspended");
        // Archived outcomes written before the rename read as the new words.
        assert_eq!(normalize_archived_outcome("finished"), "completed");
        assert_eq!(normalize_archived_outcome("waiting"), "suspended");
        assert_eq!(normalize_archived_outcome("timed_out"), "timed_out");
        assert_eq!(normalize_archived_outcome("failed"), "failed");
    }

    #[test]
    fn run_step_attempt_and_failed_step_json_omit_error_outputs_and_null_iteration_stats() {
        let started = Utc::now();
        let archived = runtara_core::persistence::StepAttemptRecord {
            instance_id: "inst-1".to_string(),
            step_id: "step2".to_string(),
            scope_id: None,
            parent_scope_id: None,
            step_name: Some("Call API".to_string()),
            step_type: "Agent".to_string(),
            attempt: 1,
            status: "failed".to_string(),
            started_at: started,
            completed_at: Some(started),
            duration_ms: None,
            waited_ms_before: None,
            manual: false,
            error: Some("502 Bad Gateway".to_string()),
        };
        let attempt = build_archived_attempt(archived);
        assert_eq!(attempt.at, started.to_rfc3339());
        assert_eq!(attempt.text, "502 Bad Gateway");
        assert_eq!(attempt.duration_ms, 0);
        assert_eq!(attempt.outcome, "failed");

        let finished_attempt =
            build_archived_attempt(runtara_core::persistence::StepAttemptRecord {
                instance_id: "inst-1".to_string(),
                step_id: "step1".to_string(),
                scope_id: None,
                parent_scope_id: None,
                step_name: None,
                step_type: "Agent".to_string(),
                attempt: 1,
                status: "completed".to_string(),
                started_at: started,
                completed_at: Some(started),
                duration_ms: Some(15),
                waited_ms_before: Some(200),
                manual: false,
                error: None,
            });
        assert_eq!(finished_attempt.outcome, "completed");
        assert_eq!(finished_attempt.text, "Completed");
        assert_eq!(finished_attempt.duration_ms, 15);
        assert_eq!(finished_attempt.waited_ms_before, Some(200));

        let failed_step = build_run_step_json(
            "step2",
            2,
            Some("Call API".to_string()),
            "Agent",
            "HTTP",
            "failed",
            Some(started),
            Some(started),
            Some(12),
            Some(json!({"url": "https://example.test"})),
            Some(json!({"_error": true, "error": {"message": "502 Bad Gateway"}})),
            Some(json!({"message": "502 Bad Gateway"})),
            None,
            vec![attempt],
            None,
        );
        assert_eq!(failed_step["outputs"], Value::Null);
        assert!(
            failed_step.get("iterationStats").is_none(),
            "iterationStats must be omitted when None: {failed_step}"
        );

        let loop_step = build_run_step_json(
            "inner",
            3,
            Some("Loop Body".to_string()),
            "Agent",
            "HTTP",
            "completed",
            Some(started),
            Some(started),
            Some(10),
            None,
            Some(json!({"ok": true})),
            None,
            None,
            vec![finished_attempt],
            Some(json!({"total": 3, "completed": 3, "failed": 0})),
        );
        assert_eq!(
            loop_step["iterationStats"],
            json!({"total": 3, "completed": 3, "failed": 0})
        );
    }

    #[test]
    fn scoped_children_and_archived_attempts_prefer_failed_iteration() {
        let now = Utc::now();
        let iter0 = crate::runtime_types::StepSummary {
            step_id: "inner".to_string(),
            step_name: Some("Inner".to_string()),
            step_type: "Agent".to_string(),
            scope_id: Some("sc_loop_0".to_string()),
            parent_scope_id: None,
            status: StepStatus::Completed,
            started_at: now,
            completed_at: Some(now),
            duration_ms: Some(10),
            inputs: None,
            outputs: Some(json!({"ok": true})),
            error: None,
            launched_at_ms: None,
            settled_at_ms: None,
        };
        let iter1 = crate::runtime_types::StepSummary {
            step_id: "inner".to_string(),
            step_name: Some("Inner".to_string()),
            step_type: "Agent".to_string(),
            scope_id: Some("sc_loop_1".to_string()),
            parent_scope_id: None,
            status: StepStatus::Failed,
            started_at: now,
            completed_at: Some(now),
            duration_ms: Some(15),
            inputs: None,
            outputs: None,
            error: Some(json!("iter 1 failed")),
            launched_at_ms: None,
            settled_at_ms: None,
        };
        let picked =
            select_representative_scoped_summary(vec![iter0, iter1], InstanceStatus::Failed)
                .expect("representative summary");
        assert_eq!(picked.scope_id.as_deref(), Some("sc_loop_1"));
        assert_eq!(picked.status, StepStatus::Failed);

        let att_ok = runtara_core::persistence::StepAttemptRecord {
            instance_id: "inst-1".to_string(),
            step_id: "inner".to_string(),
            scope_id: Some("sc_loop_0".to_string()),
            parent_scope_id: None,
            step_name: Some("Inner".to_string()),
            step_type: "Agent".to_string(),
            attempt: 1,
            status: "completed".to_string(),
            started_at: now,
            completed_at: Some(now),
            duration_ms: Some(5),
            waited_ms_before: None,
            manual: false,
            error: None,
        };
        let att_fail = runtara_core::persistence::StepAttemptRecord {
            instance_id: "inst-1".to_string(),
            step_id: "inner".to_string(),
            scope_id: Some("sc_loop_1".to_string()),
            parent_scope_id: None,
            step_name: Some("Inner".to_string()),
            step_type: "Agent".to_string(),
            attempt: 1,
            status: "failed".to_string(),
            started_at: now,
            completed_at: Some(now),
            duration_ms: Some(5),
            waited_ms_before: None,
            manual: false,
            error: Some("iter 1 failed".to_string()),
        };
        let merged = merge_scoped_archived_attempts(vec![att_ok, att_fail]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].status, "failed");
        assert_eq!(merged[0].error.as_deref(), Some("iter 1 failed"));
    }

    #[test]
    fn duplicate_step_id_across_root_and_split_subgraph_scopes_separately() {
        let now = Utc::now();
        let def = json!({
            "entryPoint": "dup",
            "steps": {
                "dup": { "stepType": "SetState", "name": "Root Dup" },
                "split_1": {
                    "stepType": "Split",
                    "name": "Loop",
                    "subgraph": {
                        "entryPoint": "dup",
                        "steps": {
                            "dup": { "stepType": "SetState", "name": "Loop Dup" }
                        },
                        "executionPlan": []
                    }
                }
            },
            "executionPlan": [
                { "fromStep": "dup", "toStep": "split_1" }
            ]
        });

        let summaries = vec![
            crate::runtime_types::StepSummary {
                step_id: "dup".to_string(),
                step_name: Some("Root Dup".to_string()),
                step_type: "SetState".to_string(),
                scope_id: None,
                parent_scope_id: None,
                status: StepStatus::Completed,
                started_at: now,
                completed_at: Some(now),
                duration_ms: Some(2),
                inputs: None,
                outputs: Some(json!({"ok": true})),
                error: None,
                launched_at_ms: None,
                settled_at_ms: None,
            },
            crate::runtime_types::StepSummary {
                step_id: "split_1".to_string(),
                step_name: Some("Loop".to_string()),
                step_type: "Split".to_string(),
                scope_id: None,
                parent_scope_id: None,
                status: StepStatus::Failed,
                started_at: now,
                completed_at: Some(now),
                duration_ms: Some(10),
                inputs: None,
                outputs: None,
                error: Some(json!("split failed")),
                launched_at_ms: None,
                settled_at_ms: None,
            },
            crate::runtime_types::StepSummary {
                step_id: "dup".to_string(),
                step_name: Some("Loop Dup".to_string()),
                step_type: "SetState".to_string(),
                scope_id: Some("sc_split_1_0".to_string()),
                parent_scope_id: None,
                status: StepStatus::Completed,
                started_at: now,
                completed_at: Some(now),
                duration_ms: Some(3),
                inputs: None,
                outputs: Some(json!({"iter": 0})),
                error: None,
                launched_at_ms: None,
                settled_at_ms: None,
            },
            crate::runtime_types::StepSummary {
                step_id: "dup".to_string(),
                step_name: Some("Loop Dup".to_string()),
                step_type: "SetState".to_string(),
                scope_id: Some("sc_split_1_1".to_string()),
                parent_scope_id: None,
                status: StepStatus::Failed,
                started_at: now,
                completed_at: Some(now),
                duration_ms: Some(4),
                inputs: None,
                outputs: None,
                error: Some(json!("iter 1 failed")),
                launched_at_ms: None,
                settled_at_ms: None,
            },
        ];

        let steps = assemble_run_steps_from_parts(
            InstanceStatus::Failed,
            None,
            None,
            Some(&def),
            None,
            summaries,
            vec![],
            &HashMap::new(),
        );
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0]["stepId"], "dup");
        assert_eq!(steps[0]["status"], "completed");
        assert!(steps[0].get("iterationStats").is_none());

        assert_eq!(steps[1]["stepId"], "split_1");
        assert_eq!(steps[1]["status"], "failed");

        assert_eq!(steps[2]["stepId"], "dup");
        assert_eq!(steps[2]["status"], "failed");
        assert_eq!(
            steps[2]["iterationStats"],
            json!({"total": 2, "completed": 1, "failed": 1})
        );
    }

    #[tokio::test]
    async fn fetch_all_step_summaries_paginates_past_1000_iterations_and_preserves_tail_failure() {
        use crate::api::repositories::workflows::WorkflowRepository;
        use crate::runtime_client::{RuntimeClient, RuntimeClientConfig};
        use crate::workers::execution_engine::ExecutionEngine;
        use runtara_core::domain::{
            EventType as CoreEventType, InstanceStatus as CoreInstanceStatus,
        };
        use runtara_core::persistence::memory::InMemoryPersistence;
        use runtara_core::persistence::{EventRecord, Persistence};
        use runtara_environment::handlers::EnvironmentHandlerState;
        use runtara_environment::runner::mock::MockRunner;

        let persistence = Arc::new(InMemoryPersistence::new());
        let inst_id = "00000000-0000-0000-0000-000000001005";
        persistence.register_instance(inst_id, "t1").await.unwrap();
        persistence
            .update_instance_status(inst_id, CoreInstanceStatus::Running, None)
            .await
            .unwrap();

        let now = Utc::now();
        for i in 0..1005usize {
            let scope = format!("sc_split_1_{i}");
            let start_payload = serde_json::json!({
                "step_id": "loop_body",
                "step_name": "Loop Body",
                "step_type": "SetState",
                "scope_id": scope,
            });
            persistence
                .insert_event(&EventRecord {
                    id: None,
                    instance_id: inst_id.to_string(),
                    event_type: CoreEventType::Custom,
                    subtype: Some("step_debug_start".to_string()),
                    checkpoint_id: None,
                    payload: Some(serde_json::to_vec(&start_payload).unwrap()),
                    created_at: now + chrono::Duration::milliseconds(i as i64 * 2),
                })
                .await
                .unwrap();

            let end_payload = if i == 1004 {
                serde_json::json!({
                    "step_id": "loop_body",
                    "step_name": "Loop Body",
                    "step_type": "SetState",
                    "scope_id": format!("sc_split_1_{i}"),
                    "outputs": { "_error": true, "error": "boom on iteration 1005" },
                })
            } else {
                serde_json::json!({
                    "step_id": "loop_body",
                    "step_name": "Loop Body",
                    "step_type": "SetState",
                    "scope_id": format!("sc_split_1_{i}"),
                    "outputs": { "ok": i },
                })
            };
            persistence
                .insert_event(&EventRecord {
                    id: None,
                    instance_id: inst_id.to_string(),
                    event_type: CoreEventType::Custom,
                    subtype: Some("step_debug_end".to_string()),
                    checkpoint_id: None,
                    payload: Some(serde_json::to_vec(&end_payload).unwrap()),
                    created_at: now + chrono::Duration::milliseconds(i as i64 * 2 + 1),
                })
                .await
                .unwrap();
        }
        persistence
            .update_instance_status(inst_id, CoreInstanceStatus::Failed, None)
            .await
            .unwrap();

        let lazy_pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(50))
            .connect_lazy("postgresql://localhost:1/unused")
            .unwrap();
        let client = Arc::new(RuntimeClient::new(
            Arc::new(EnvironmentHandlerState::new(
                lazy_pool.clone(),
                Arc::clone(&persistence) as Arc<dyn Persistence>,
                Arc::new(MockRunner::new()),
                std::env::temp_dir(),
            )),
            RuntimeClientConfig::new(Default::default()),
        ));
        let (events, _rx) = tokio::sync::mpsc::channel(1);
        let executions = Arc::new(ExecutionEngine::new(
            lazy_pool.clone(),
            Arc::new(WorkflowRepository::new(lazy_pool.clone())),
            Some(Arc::clone(&client)),
            None,
            crate::product_events::ProductEventSink::new(events),
        ));
        let engine: Arc<dyn Engine> = Arc::new(crate::engine::LocalEngine::new(
            Some(client),
            executions,
            lazy_pool,
        ));

        let summaries = fetch_all_step_summaries(engine.as_ref(), "t1", inst_id)
            .await
            .expect("paginated fetch succeeds");
        assert_eq!(summaries.len(), 1005);

        let def = json!({
            "entryPoint": "split_1",
            "steps": {
                "split_1": {
                    "stepType": "Split",
                    "name": "Split 1",
                    "subgraph": {
                        "entryPoint": "loop_body",
                        "steps": {
                            "loop_body": { "stepType": "SetState", "name": "Loop Body" }
                        },
                        "executionPlan": []
                    }
                }
            },
            "executionPlan": []
        });
        let steps = assemble_run_steps_from_parts(
            InstanceStatus::Failed,
            None,
            None,
            Some(&def),
            None,
            summaries,
            vec![],
            &HashMap::new(),
        );
        let body_step = steps.iter().find(|s| s["stepId"] == "loop_body").unwrap();
        assert_eq!(body_step["status"], "failed");
        assert_eq!(
            body_step["iterationStats"],
            json!({"total": 1005, "completed": 1004, "failed": 1})
        );
    }

    #[test]
    fn assemble_run_steps_surfaces_lisp_split_and_while_scoped_children_and_attempts() {
        let lisp_src = r#"
(ns wf.steps-probe
  (:require [runtara.core :as wf]))

(defn run [data]
  ^{:id "my_split" :name "My Split"} (map-indexed (fn [idx item] (wf/set-state {:k item} {:id "inner_set" :name "Inner Set"})) (:items data)))
"#;
        let now = chrono::Utc::now();
        let summaries = vec![
            crate::runtime_types::StepSummary {
                step_id: "my_split".to_string(),
                step_name: Some("My Split".to_string()),
                step_type: "Split".to_string(),
                scope_id: None,
                parent_scope_id: None,
                status: crate::runtime_types::StepStatus::Failed,
                started_at: now,
                completed_at: Some(now),
                duration_ms: Some(10),
                inputs: None,
                outputs: None,
                error: Some(json!("inner_set failed")),
                launched_at_ms: None,
                settled_at_ms: None,
            },
            crate::runtime_types::StepSummary {
                step_id: "inner_set".to_string(),
                step_name: Some("Inner Set".to_string()),
                step_type: "SetState".to_string(),
                scope_id: Some("sc_my_split_0".to_string()),
                parent_scope_id: None,
                status: crate::runtime_types::StepStatus::Completed,
                started_at: now,
                completed_at: Some(now),
                duration_ms: Some(3),
                inputs: None,
                outputs: Some(json!({"ok": true})),
                error: None,
                launched_at_ms: None,
                settled_at_ms: None,
            },
            crate::runtime_types::StepSummary {
                step_id: "inner_set".to_string(),
                step_name: Some("Inner Set".to_string()),
                step_type: "SetState".to_string(),
                scope_id: Some("sc_my_split_1".to_string()),
                parent_scope_id: None,
                status: crate::runtime_types::StepStatus::Failed,
                started_at: now,
                completed_at: Some(now),
                duration_ms: Some(4),
                inputs: None,
                outputs: None,
                error: Some(json!("boom")),
                launched_at_ms: None,
                settled_at_ms: None,
            },
        ];
        let archived_attempts = vec![runtara_core::persistence::StepAttemptRecord {
            instance_id: "inst-lisp-split".to_string(),
            step_id: "inner_set".to_string(),
            scope_id: Some("sc_my_split_1".to_string()),
            parent_scope_id: None,
            step_name: Some("Inner Set".to_string()),
            step_type: "SetState".to_string(),
            attempt: 1,
            status: "failed".to_string(),
            started_at: now - chrono::Duration::seconds(5),
            completed_at: Some(now - chrono::Duration::seconds(4)),
            duration_ms: Some(1000),
            waited_ms_before: None,
            manual: true,
            error: Some("earlier attempt".to_string()),
        }];

        let steps = assemble_run_steps_from_parts(
            InstanceStatus::Failed,
            Some(now),
            Some(1),
            None,
            Some(lisp_src),
            summaries,
            archived_attempts,
            &HashMap::new(),
        );
        assert_eq!(steps.len(), 2, "expected container + inner step: {steps:?}");
        assert_eq!(steps[0]["stepId"], "my_split");
        assert_eq!(steps[0]["stepType"], "Split");
        assert_eq!(steps[0]["status"], "failed");

        assert_eq!(steps[1]["stepId"], "inner_set");
        assert_eq!(steps[1]["stepType"], "SetState");
        assert_eq!(steps[1]["status"], "failed");
        assert_eq!(
            steps[1]["iterationStats"],
            json!({"total": 2, "completed": 1, "failed": 1})
        );
        assert_eq!(steps[1]["attempts"].as_array().map(Vec::len), Some(2));
    }

    #[test]
    fn assemble_run_steps_disambiguates_sc_a_1_b_0_via_scope_enter_ancestry() {
        let def = json!({
            "entryPoint": "a",
            "steps": {
                "a": {
                    "stepType": "Split",
                    "name": "Split a",
                    "subgraph": {
                        "entryPoint": "b",
                        "steps": {
                            "b": {
                                "stepType": "While",
                                "name": "While b",
                                "subgraph": {
                                    "entryPoint": "child",
                                    "steps": { "child": { "stepType": "SetState", "name": "Nested Child" } },
                                    "executionPlan": []
                                }
                            }
                        },
                        "executionPlan": []
                    }
                },
                "a_1_b": {
                    "stepType": "Split",
                    "name": "Split a_1_b",
                    "subgraph": {
                        "entryPoint": "child",
                        "steps": { "child": { "stepType": "SetState", "name": "Flat Child" } },
                        "executionPlan": []
                    }
                }
            },
            "executionPlan": [{ "fromStep": "a", "toStep": "a_1_b" }]
        });
        let now = Utc::now();
        let events = vec![crate::runtime_types::EventSummary {
            id: 1,
            instance_id: "inst-ambig".to_string(),
            event_type: "custom".to_string(),
            checkpoint_id: None,
            payload: Some(json!({
                "scope_id": "sc_a_1_b_0",
                "parent_scope_id": null,
                "step_id": "a_1_b",
            })),
            created_at: now,
            subtype: Some("scope_enter".to_string()),
        }];
        let ancestry = build_scope_ancestry_from_events(&events);

        let summaries = vec![crate::runtime_types::StepSummary {
            step_id: "child".to_string(),
            step_name: Some("Flat Child".to_string()),
            step_type: "SetState".to_string(),
            scope_id: Some("sc_a_1_b_0".to_string()),
            parent_scope_id: None,
            status: StepStatus::Failed,
            started_at: now,
            completed_at: Some(now),
            duration_ms: Some(4),
            inputs: None,
            outputs: None,
            error: Some(json!("boom")),
            launched_at_ms: None,
            settled_at_ms: None,
        }];

        let steps = assemble_run_steps_from_parts_with_ancestry(
            InstanceStatus::Failed,
            None,
            None,
            Some(&def),
            None,
            summaries,
            vec![],
            &HashMap::new(),
            Some(&ancestry),
        );
        assert_eq!(steps.len(), 5);
        // Step 3 is Split a -> While b -> child: must stay not_run!
        assert_eq!(steps[2]["stepId"], "child");
        assert_eq!(steps[2]["status"], "not_run");
        // Step 5 is Split a_1_b -> child: must receive sc_a_1_b_0 failure!
        assert_eq!(steps[4]["stepId"], "child");
        assert_eq!(steps[4]["status"], "failed");
    }

    /// A run compiled to a module is listed over the steps of its module:
    /// every step the artifact names, in order, with what the run reported
    /// for it under the compiler's ids, and each pass of a loop in its
    /// scope. The run is the one `runtara-workflows`' end-to-end test of the
    /// component route makes.
    #[test]
    fn assemble_run_steps_lists_a_module_s_steps_as_the_run_reports_them() {
        use crate::api::services::lisp_module_steps::{ordered_module_steps, viewed_steps};
        let summary = |step_id: &str, scope_id: Option<&str>, status: StepStatus| {
            crate::runtime_types::StepSummary {
                step_id: step_id.to_string(),
                step_name: None,
                step_type: "Step".to_string(),
                scope_id: scope_id.map(str::to_string),
                parent_scope_id: None,
                status,
                started_at: Utc::now(),
                completed_at: Some(Utc::now()),
                duration_ms: Some(1),
                inputs: None,
                outputs: (status == StepStatus::Failed)
                    .then(|| json!({"_error": true, "error": {"code": "BOOM"}})),
                error: None,
                launched_at_ms: None,
                settled_at_ms: None,
            }
        };
        use StepStatus::{Completed, Failed};
        let reported = vec![
            summary("Call:2", None, Completed),
            summary("rows", None, Completed),
            summary("While:4", Some("sc_rows_0"), Completed),
            summary("note", Some("sc_rows_0_While:4_0"), Completed),
            summary("note", Some("sc_rows_0_While:4_1"), Completed),
            summary("While:4", Some("sc_rows_1"), Completed),
            summary("note", Some("sc_rows_1_While:4_0"), Completed),
            summary("Call:6", None, Completed),
            summary("last", None, Failed),
        ];
        let steps = assemble_run_steps_over(
            InstanceStatus::Failed,
            None,
            None,
            ordered_module_steps(&viewed_steps()),
            reported.clone(),
            Vec::new(),
            &HashMap::new(),
            None,
        );
        let listed: Vec<(i64, &str, &str, &str, &str, Value)> = steps
            .iter()
            .map(|step| {
                (
                    step["number"].as_i64().unwrap(),
                    step["stepId"].as_str().unwrap(),
                    step["stepName"].as_str().unwrap(),
                    step["stepType"].as_str().unwrap(),
                    step["status"].as_str().unwrap(),
                    step.get("iterationStats").cloned().unwrap_or(Value::Null),
                )
            })
            .collect();
        let passes = |total: u32| json!({"total": total, "completed": total, "failed": 0});
        assert_eq!(
            listed,
            [
                (1, "Call:2", "Call:2", "Log", "completed", Value::Null),
                // The branch not taken.
                (2, "Call:3", "Call:3", "Log", "not_run", Value::Null),
                (3, "rows", "Every row", "Split", "completed", Value::Null),
                (4, "While:4", "While:4", "While", "completed", passes(2)),
                (5, "note", "note", "SetState", "completed", passes(3)),
                (6, "Call:6", "Call:6", "Log", "completed", Value::Null),
                (7, "last", "last", "Journal", "failed", Value::Null),
            ]
        );
        assert_eq!(steps[6]["error"]["code"], "BOOM", "{}", steps[6]);

        // The mirror of the way in use knows this workflow's steps by other
        // names, and would show the same run as not run.
        let source = r#"(ns demo.views (:require [runtara.core :as wf]))
(defn run [data]
  (do
    (if (:flag data) (wf/log :info "a") (wf/log :info "b"))
    (let [last (wf/rand-int (:bound data) {:id "last"})] {:last last})))"#;
        let mirrored = assemble_run_steps_from_parts(
            InstanceStatus::Failed,
            None,
            None,
            None,
            Some(source),
            reported,
            Vec::new(),
            &HashMap::new(),
        );
        let seen: Vec<(&str, &str)> = mirrored
            .iter()
            .map(|step| {
                (
                    step["stepId"].as_str().unwrap(),
                    step["status"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                ("cond_2", "not_run"),
                ("log_3", "not_run"),
                ("log_4", "not_run"),
                ("last", "failed"),
            ]
        );
    }

    #[test]
    fn assemble_run_steps_aligns_with_compiled_manifests_across_seven_lisp_patterns() {
        let mk_summary = |step_id: &str, scope_id: Option<&str>, status: StepStatus| {
            crate::runtime_types::StepSummary {
                step_id: step_id.to_string(),
                step_name: None,
                step_type: "SetState".to_string(),
                scope_id: scope_id.map(str::to_string),
                parent_scope_id: None,
                status,
                started_at: Utc::now(),
                completed_at: Some(Utc::now()),
                duration_ms: Some(1),
                inputs: None,
                outputs: None,
                error: (status == StepStatus::Failed).then(|| json!("boom")),
                launched_at_ms: None,
                settled_at_ms: None,
            }
        };
        let assert_manifest_has = |src: &str, id: &str, expected: &[&str]| {
            let parsed = runtara_lisp::parse_workflow(src).expect("valid lisp");
            let tmp = tempfile::tempdir().expect("tempdir");
            let compiled = runtara_workflows::direct_wasm::compile_direct_lisp_workflow(
                runtara_workflows::direct_wasm::DirectLispCompilationInput {
                    workflow_id: id.to_string(),
                    version: 1,
                    source_checksum: Some("test".to_string()),
                    workflow: parsed,
                    child_workflows: vec![],
                    agent_id_map: HashMap::new(),
                    output_dir: tmp.path().to_path_buf(),
                    track_events: true,
                    agent_catalog: None,
                    agent_slug: None,
                },
                runtara_workflows::direct_wasm::WorkflowRole::Root,
                true,
            )
            .expect("compile");
            let text = std::fs::read_to_string(&compiled.manifest_path).expect("manifest");
            for step_id in expected {
                assert!(text.contains(step_id), "{id} manifest missing {step_id}");
            }
        };

        // 1. do_if
        let do_if = r#"
(ns wf.do-if (:require [runtara.core :as wf]))
(defn run [data]
  (do (if (:flag data) (wf/log :info "a") (wf/log :info "b"))
      (wf/set-state {:x 1})))
"#;
        assert_manifest_has(do_if, "do_if", &["cond_2", "log_3", "log_4", "set_state_5"]);
        let steps = assemble_run_steps_from_parts(
            InstanceStatus::Failed,
            None,
            None,
            None,
            Some(do_if),
            vec![
                mk_summary("cond_2", None, StepStatus::Completed),
                mk_summary("log_3", None, StepStatus::Completed),
                mk_summary("set_state_5", None, StepStatus::Failed),
            ],
            vec![],
            &HashMap::new(),
        );
        let got: Vec<(&str, &str)> = steps
            .iter()
            .map(|s| (s["stepId"].as_str().unwrap(), s["status"].as_str().unwrap()))
            .collect();
        assert_eq!(
            got,
            [
                ("cond_2", "completed"),
                ("log_3", "completed"),
                ("log_4", "not_run"),
                ("set_state_5", "failed"),
            ]
        );

        // 2. tail_if_pure_then
        let tail_if_pure = r#"
(ns wf.tail-if-pure (:require [runtara.core :as wf]))
(defn run [data] (if (:flag data) {:ok true} (wf/set-state {:branch "else"})))
"#;
        assert_manifest_has(tail_if_pure, "tail_if_pure", &["cond_1", "set_state_3"]);
        let steps = assemble_run_steps_from_parts(
            InstanceStatus::Failed,
            None,
            None,
            None,
            Some(tail_if_pure),
            vec![
                mk_summary("cond_1", None, StepStatus::Completed),
                mk_summary("set_state_3", None, StepStatus::Failed),
            ],
            vec![],
            &HashMap::new(),
        );
        assert_eq!(steps[0]["stepId"], "cond_1");
        assert_eq!(steps[1]["stepId"], "set_state_3");
        assert_eq!(steps[1]["status"], "failed");

        // 3. tail_if_both
        let tail_if_both = r#"
(ns wf.tail-if-both (:require [runtara.core :as wf]))
(defn run [data] (if (:flag data) (wf/log :info "then") (wf/set-state {:branch "else"})))
"#;
        assert_manifest_has(
            tail_if_both,
            "tail_if_both",
            &["cond_1", "log_2", "set_state_4"],
        );
        let steps = assemble_run_steps_from_parts(
            InstanceStatus::Failed,
            None,
            None,
            None,
            Some(tail_if_both),
            vec![
                mk_summary("cond_1", None, StepStatus::Completed),
                mk_summary("set_state_4", None, StepStatus::Failed),
            ],
            vec![],
            &HashMap::new(),
        );
        assert_eq!(steps[2]["stepId"], "set_state_4");
        assert_eq!(steps[2]["status"], "failed");

        // 4. cond_multi
        let cond_multi = r#"
(ns wf.cond-multi (:require [runtara.core :as wf]))
(defn run [data]
  (cond (= (:x data) 1) (wf/log :info "1")
        (= (:x data) 2) (wf/log :info "2")
        :else (wf/set-state {:branch "else"})))
"#;
        assert_manifest_has(
            cond_multi,
            "cond_multi",
            &["cond_1", "cond_4", "set_state_7"],
        );
        let steps = assemble_run_steps_from_parts(
            InstanceStatus::Failed,
            None,
            None,
            None,
            Some(cond_multi),
            vec![
                mk_summary("cond_1", None, StepStatus::Completed),
                mk_summary("cond_4", None, StepStatus::Completed),
                mk_summary("set_state_7", None, StepStatus::Failed),
            ],
            vec![],
            &HashMap::new(),
        );
        assert_eq!(steps[4]["stepId"], "set_state_7");
        assert_eq!(steps[4]["status"], "failed");

        // 5. case_multi
        let case_multi = r#"
(ns wf.case-multi (:require [runtara.core :as wf]))
(defn run [data]
  (case (:k data)
    "a" (wf/log :info "a")
    "b" (wf/log :info "b")
    (wf/set-state {:branch "else"})))
"#;
        assert_manifest_has(
            case_multi,
            "case_multi",
            &["cond_1", "cond_4", "set_state_7"],
        );
        let steps = assemble_run_steps_from_parts(
            InstanceStatus::Failed,
            None,
            None,
            None,
            Some(case_multi),
            vec![
                mk_summary("cond_1", None, StepStatus::Completed),
                mk_summary("cond_4", None, StepStatus::Completed),
                mk_summary("set_state_7", None, StepStatus::Failed),
            ],
            vec![],
            &HashMap::new(),
        );
        assert_eq!(steps[4]["stepId"], "set_state_7");
        assert_eq!(steps[4]["status"], "failed");

        // 6. try_fail
        let try_fail = r#"
(ns wf.try-fail (:require [runtara.core :as wf]))
(defn run [data]
  (try (fn [] (wf/log :info "try")) (fn [err] (wf/log :error "caught"))))
"#;
        assert_manifest_has(try_fail, "try_fail", &["log_4", "log_2"]);
        let steps = assemble_run_steps_from_parts(
            InstanceStatus::Failed,
            None,
            None,
            None,
            Some(try_fail),
            vec![
                mk_summary("log_4", None, StepStatus::Completed),
                mk_summary("log_2", None, StepStatus::Failed),
            ],
            vec![],
            &HashMap::new(),
        );
        assert_eq!(steps[0]["stepId"], "log_4");
        assert_eq!(steps[0]["status"], "completed");
        assert_eq!(steps[1]["stepId"], "log_2");
        assert_eq!(steps[1]["status"], "failed");

        // 7. split_tail_if
        let split_tail_if = r#"
(ns wf.split-tail-if (:require [runtara.core :as wf]))
(defn run [data]
  ^{:id "sp"} (mapv (fn [item] (if (:ok item) (wf/log :info "ok") (wf/set-state {:bad item}))) (:items data)))
"#;
        assert_manifest_has(
            split_tail_if,
            "split_tail_if",
            &["sp", "cond_1", "set_state_4"],
        );
        let steps = assemble_run_steps_from_parts(
            InstanceStatus::Failed,
            None,
            None,
            None,
            Some(split_tail_if),
            vec![
                mk_summary("sp", None, StepStatus::Failed),
                mk_summary("cond_1", Some("sc_sp_0"), StepStatus::Completed),
                mk_summary("set_state_4", Some("sc_sp_0"), StepStatus::Failed),
            ],
            vec![],
            &HashMap::new(),
        );
        assert_eq!(steps[0]["stepId"], "sp");
        assert_eq!(steps[1]["stepId"], "cond_1");
        assert_eq!(steps[3]["stepId"], "set_state_4");
        assert_eq!(steps[3]["status"], "failed");
    }

    #[test]
    fn assemble_run_steps_includes_do_try_catch_continuation_failure() {
        let do_try = r#"
(ns wf.do-try
  (:require [runtara.core :as wf]))
(defn run [data]
  (do
    (try
      (fn [] (wf/log :info "try"))
      (fn [err] (wf/log :error "catch")))
    (wf/set-state {:after true})))
"#;
        let now = Utc::now();
        let summaries = vec![
            crate::runtime_types::StepSummary {
                step_id: "log_5".to_string(),
                step_name: None,
                step_type: "Log".to_string(),
                scope_id: None,
                parent_scope_id: None,
                status: StepStatus::Completed,
                started_at: now,
                completed_at: Some(now),
                duration_ms: Some(1),
                inputs: None,
                outputs: Some(json!({"logged": true})),
                error: None,
                launched_at_ms: None,
                settled_at_ms: None,
            },
            crate::runtime_types::StepSummary {
                step_id: "set_state_6".to_string(),
                step_name: None,
                step_type: "SetState".to_string(),
                scope_id: None,
                parent_scope_id: None,
                status: StepStatus::Failed,
                started_at: now,
                completed_at: Some(now),
                duration_ms: Some(2),
                inputs: None,
                outputs: None,
                error: Some(json!("catch continuation failed")),
                launched_at_ms: None,
                settled_at_ms: None,
            },
        ];

        let steps = assemble_run_steps_from_parts(
            InstanceStatus::Failed,
            None,
            None,
            None,
            Some(do_try),
            summaries,
            vec![],
            &HashMap::new(),
        );
        let got: Vec<(i64, &str, &str)> = steps
            .iter()
            .map(|s| {
                (
                    s["number"].as_i64().unwrap(),
                    s["stepId"].as_str().unwrap(),
                    s["status"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (1, "log_8", "not_run"),
                (2, "log_5", "completed"),
                (3, "set_state_6", "failed"),
                (4, "set_state_2", "not_run"),
            ]
        );
    }
}

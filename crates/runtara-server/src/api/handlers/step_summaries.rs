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
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

/// Query parameters for step summaries endpoint
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
pub struct StepSummariesQuery {
    /// Limit number of results (default: 100, max: 1000)
    pub limit: Option<u32>,
    /// Pagination offset
    pub offset: Option<u32>,
    /// Sort order: "asc" (oldest first) or "desc" (newest first when legacy filters are set, else "asc")
    pub sort_order: Option<String>,
    /// Filter by status: "running", "suspended", "completed", "failed", or "not_run".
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
    /// When true, emit one enriched RunStep per executed loop/split iteration
    /// instead of collapsing scoped steps into a single representative row
    /// (defaults to false for backwards compatibility).
    #[serde(default)]
    pub expand_scopes: Option<bool>,
}

/// Response wrapper for step summaries (used for OpenAPI documentation)
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct StepSummariesResponse {
    pub success: bool,
    pub message: String,
    pub data: StepSummariesResponseData,
}

/// Step summaries response data with pagination info (used for OpenAPI documentation)
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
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

/// Persisted human decision receipt joined onto a `WaitForSignal` step summary (SYN-987).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunStepDecision {
    pub request_id: String,
    pub step_id: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_by_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>)]
    pub accepted_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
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
    /// Effect identifier for Agent/Fail steps (e.g., "ai-tools/chat-turn")
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<String>,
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
    /// 0-based iteration index for steps executed inside a loop/split scope
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration_index: Option<u32>,
    /// Ordered list of direct child scope IDs executed inside a loop/split step
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_scope_ids: Option<Vec<String>>,
    /// Whether the author explicitly named this step
    #[serde(default)]
    pub named: bool,
    /// The version the step ran on, for a step of an earlier version of the
    /// workflow that the run's current version does not have (the run was
    /// moved onto another version since); `null` for a step of the run's
    /// current version.
    #[serde(default)]
    pub from_version: Option<i32>,
    /// Persisted decision metadata (note, approver, timestamp) for `WaitForSignal` steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<RunStepDecision>,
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

#[cfg(test)]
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

/// What a run step says of its own name: whether the author gave it a name
/// to show (`OrderedWorkflowStep::named`). The console reads it and guesses
/// nothing from an ID's shape.
#[derive(Debug, Clone, Default)]
struct StepIdentity {
    named: bool,
}

impl StepIdentity {
    fn of(step: &crate::api::services::spaces::OrderedWorkflowStep) -> Self {
        Self { named: step.named }
    }
}

fn connection_id_from_inputs(inputs: Option<&Value>) -> Option<&str> {
    let inputs = inputs?;
    inputs
        .get("connectionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            inputs
                .get("connection")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
}

fn resolve_step_connection(
    meta_connection_id: Option<&str>,
    inputs: Option<&Value>,
    conn_titles: &HashMap<String, String>,
) -> Option<Value> {
    let cid = meta_connection_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| connection_id_from_inputs(inputs))?;
    let title = conn_titles
        .get(cid)
        .cloned()
        .unwrap_or_else(|| cid.to_string());
    Some(json!({ "id": cid, "title": title }))
}

#[derive(Debug, Clone, Default)]
struct RunStepScopeMeta {
    launched_at_ms: Option<i64>,
    settled_at_ms: Option<i64>,
    scope_id: Option<String>,
    parent_scope_id: Option<String>,
    iteration_index: Option<u32>,
    child_scope_ids: Option<Vec<String>>,
}

impl RunStepScopeMeta {
    fn from_summary(
        rec: &crate::runtime_types::StepSummary,
        ancestry: Option<&ScopeAncestry>,
        child_scope_ids: Option<Vec<String>>,
    ) -> Self {
        let scope_id = rec.scope_id.clone();
        let parent_scope_id = scope_id
            .as_deref()
            .and_then(|sid| resolve_parent_scope_id(sid, rec.parent_scope_id.as_deref(), ancestry));
        let iteration_index = scope_id
            .as_deref()
            .and_then(|sid| resolve_iteration_index(sid, ancestry));
        Self {
            launched_at_ms: rec.launched_at_ms,
            settled_at_ms: rec.settled_at_ms,
            scope_id,
            parent_scope_id,
            iteration_index,
            child_scope_ids: child_scope_ids.filter(|v| !v.is_empty()),
        }
    }

    fn for_scope(
        scope_id: &str,
        rec: Option<&crate::runtime_types::StepSummary>,
        ancestry: Option<&ScopeAncestry>,
        child_scope_ids: Option<Vec<String>>,
    ) -> Self {
        let parent_scope_id = resolve_parent_scope_id(
            scope_id,
            rec.and_then(|r| r.parent_scope_id.as_deref()),
            ancestry,
        );
        let iteration_index = resolve_iteration_index(scope_id, ancestry);
        Self {
            launched_at_ms: rec.and_then(|r| r.launched_at_ms),
            settled_at_ms: rec.and_then(|r| r.settled_at_ms),
            scope_id: Some(scope_id.to_string()),
            parent_scope_id,
            iteration_index,
            child_scope_ids: child_scope_ids.filter(|v| !v.is_empty()),
        }
    }
}

fn resolve_parent_scope_id(
    scope_id: &str,
    raw_parent: Option<&str>,
    ancestry: Option<&ScopeAncestry>,
) -> Option<String> {
    if let Some(p) = raw_parent.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(p.to_string());
    }
    if let Some(p) = ancestry
        .and_then(|a| a.parents.get(scope_id))
        .and_then(|opt| opt.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(p.to_string());
    }
    runtara_durable_keys::parse(scope_id)
        .ok()
        .and_then(|key| runtara_dsl::lisp_steps::pass_scopes(key.frames()).1)
}

fn resolve_iteration_index(scope_id: &str, ancestry: Option<&ScopeAncestry>) -> Option<u32> {
    runtara_durable_keys::parse(scope_id)
        .ok()
        .and_then(|key| {
            key.frames()
                .iter()
                .rev()
                .find_map(|f| f.passes().last().copied())
        })
        .or_else(|| ancestry.and_then(|a| a.indices.get(scope_id).copied()))
}

#[allow(clippy::too_many_arguments)]
fn build_run_step_json(
    step_id: &str,
    number: i32,
    step_name: Option<String>,
    step_type: &str,
    kind_label: &str,
    effect: Option<&str>,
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
    identity: StepIdentity,
    scope_meta: RunStepScopeMeta,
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
    obj.insert("effect".to_string(), json!(effect));
    obj.insert("status".to_string(), json!(status));
    obj.insert("startedAt".to_string(), json!(started_at));
    obj.insert("completedAt".to_string(), json!(completed_at));
    obj.insert("durationMs".to_string(), json!(duration_ms));
    if let Some(launched_at_ms) = scope_meta.launched_at_ms {
        obj.insert("launchedAtMs".to_string(), json!(launched_at_ms));
    }
    if let Some(settled_at_ms) = scope_meta.settled_at_ms {
        obj.insert("settledAtMs".to_string(), json!(settled_at_ms));
    }
    obj.insert("inputs".to_string(), inputs.unwrap_or(Value::Null));
    obj.insert("outputs".to_string(), effective_outputs);
    obj.insert("error".to_string(), error.unwrap_or(Value::Null));
    obj.insert("connection".to_string(), connection.unwrap_or(Value::Null));
    obj.insert("attempts".to_string(), json!(attempts));
    obj.insert("named".to_string(), json!(identity.named));
    // The version the step ran on, where it is not the run's current one:
    // set for a step of an earlier version the run was moved from.
    obj.insert("fromVersion".to_string(), Value::Null);
    if let Some(stats) = iteration_stats {
        obj.insert("iterationStats".to_string(), stats);
    }
    if let Some(scope_id) = scope_meta.scope_id {
        obj.insert("scopeId".to_string(), json!(scope_id));
    }
    if let Some(parent_scope_id) = scope_meta.parent_scope_id {
        obj.insert("parentScopeId".to_string(), json!(parent_scope_id));
    }
    if let Some(iteration_index) = scope_meta.iteration_index {
        obj.insert("iterationIndex".to_string(), json!(iteration_index));
    }
    if let Some(child_scope_ids) = scope_meta.child_scope_ids
        && !child_scope_ids.is_empty()
    {
        obj.insert("childScopeIds".to_string(), json!(child_scope_ids));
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
    pub indices: HashMap<String, u32>,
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
        if ev.subtype.as_deref() == Some("scope_enter")
            && let Some(idx) = json
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
        {
            ancestry.indices.entry(scope_id.to_string()).or_insert(idx);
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

/// Add or enrich a completed step for each Log a run recorded (`workflow_log` events),
/// in the scope it ran in. When a `Log` step already emitted `step_debug_end` with
/// `outputs: null` (because `wf/log` returns `nil`), fill in `{ level, message, context? }`
/// from its `workflow_log` event instead of leaving "Nothing recorded" (SYN-979).
pub(crate) fn merge_log_steps(
    summaries: &mut Vec<crate::runtime_types::StepSummary>,
    log_events: &[crate::runtime_types::EventSummary],
) {
    let mut index_by_key: HashMap<(String, Option<String>), usize> = summaries
        .iter()
        .enumerate()
        .map(|(idx, s)| ((s.step_id.clone(), s.scope_id.clone()), idx))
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
        let mut log_out = serde_json::Map::new();
        log_out.insert(
            "level".to_string(),
            payload.get("level").cloned().unwrap_or(Value::Null),
        );
        log_out.insert(
            "message".to_string(),
            payload.get("message").cloned().unwrap_or(Value::Null),
        );
        if let Some(ctx) = payload.get("context").filter(|v| !v.is_null()) {
            log_out.insert("context".to_string(), ctx.clone());
        }
        let log_outputs = Value::Object(log_out);

        let key = (step_id.to_owned(), scope_id.clone());
        if let Some(&existing_idx) = index_by_key.get(&key) {
            if let Some(existing) = summaries.get_mut(existing_idx) {
                let needs_outputs = existing.outputs.as_ref().is_none_or(Value::is_null);
                if needs_outputs {
                    existing.outputs = Some(log_outputs);
                }
            }
            continue;
        }
        let at = payload
            .get("timestamp_ms")
            .and_then(Value::as_i64)
            .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)
            .unwrap_or(event.created_at);
        let new_idx = summaries.len();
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
            outputs: Some(log_outputs),
            error: None,
            scope_id,
            parent_scope_id: text("parent_scope_id"),
        });
        index_by_key.insert(key, new_idx);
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
        Err(e) if crate::api::handlers::common::is_not_found(&e) => {
            // Queued, or refused before it launched: the executor has no
            // record of it yet, and it has no steps.
            return match crate::api::handlers::common::run_not_launched(
                client.as_ref(),
                &tenant_id,
                &workflow_id,
                &instance_id,
            )
            .await
            {
                Some(run) => (
                    StatusCode::OK,
                    Json(json!({
                        "success": true,
                        "message": "The run has not started yet",
                        "data": {
                            "workflowId": workflow_id,
                            "instanceId": instance_id,
                            "status": run.status,
                            "steps": [],
                            "count": 0,
                            "totalCount": 0,
                            "limit": query.limit.map(|l| l.min(1000)).unwrap_or(100),
                            "offset": query.offset.unwrap_or(0),
                        }
                    })),
                ),
                None => crate::api::handlers::common::execution_error_response(&e),
            };
        }
        Err(e) => return crate::api::handlers::common::execution_error_response(&e),
    };

    let has_legacy_filters = query.status.is_some()
        || query.step_type.is_some()
        || query.scope_id.is_some()
        || query.parent_scope_id.is_some()
        || query.root_scopes_only.is_some()
        || query.step_ids.is_some();
    let expand_scopes = query.expand_scopes.unwrap_or(false)
        || query.scope_id.is_some()
        || query.parent_scope_id.is_some()
        || query.root_scopes_only == Some(false);

    let limit = query.limit.map(|l| l.min(1000)).unwrap_or(100);
    let offset = query.offset.unwrap_or(0);

    // Unified enriched RunStep projection (ordered from the artifact's lispModule record)
    let mut runtime_summaries =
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

    let ordered = client
        .lisp_module_steps(&tenant_id, &instance_id)
        .await
        .ok()
        .flatten()
        .as_deref()
        .map(crate::api::services::lisp_module_steps::ordered_module_steps)
        .unwrap_or_default();
    let upgrades = client
        .run_upgrade_history(&tenant_id, &instance_id)
        .await
        .unwrap_or_default();
    let mut all_steps = assemble_run_steps_over(
        instance_info.status,
        instance_info.retried_at,
        instance_info.retried_from_step,
        ordered,
        runtime_summaries,
        archived_attempts,
        &conn_titles,
        ancestry.as_ref(),
        &upgrades,
        expand_scopes,
    );

    let has_wait_step = all_steps.iter().any(|s| {
        s.get("stepType")
            .and_then(Value::as_str)
            .is_some_and(|t| t == "WaitForSignal")
    });
    if has_wait_step {
        let decisions = client
            .run_step_decisions(&tenant_id, &instance_id)
            .await
            .unwrap_or_default();
        attach_step_decisions(&mut all_steps, &decisions);
    }

    let filtered_steps =
        filter_and_sort_run_steps(all_steps, &query, instance_info.status, has_legacy_filters);

    let total_count = filtered_steps.len() as i64;
    let paged_steps: Vec<Value> = filtered_steps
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

fn filter_and_sort_run_steps(
    mut steps: Vec<Value>,
    query: &StepSummariesQuery,
    instance_status: InstanceStatus,
    has_legacy_filters: bool,
) -> Vec<Value> {
    let unfinished_label = unfinished_step_label(Some(instance_status));
    let requested_step_ids: Option<HashSet<&str>> = query.step_ids.as_deref().and_then(|raw| {
        let set: HashSet<&str> = raw
            .split(',')
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .collect();
        (!set.is_empty()).then_some(set)
    });

    steps.retain(|step| {
        if let Some(target_scope) = query.scope_id.as_deref()
            && step.get("scopeId").and_then(Value::as_str) != Some(target_scope)
        {
            return false;
        }
        if let Some(target_parent) = query.parent_scope_id.as_deref()
            && step.get("parentScopeId").and_then(Value::as_str) != Some(target_parent)
        {
            return false;
        }
        if query.root_scopes_only == Some(true)
            && step.get("scopeId").and_then(Value::as_str).is_some()
        {
            return false;
        }
        if let Some(ids) = &requested_step_ids {
            let matches = step
                .get("stepId")
                .and_then(Value::as_str)
                .is_some_and(|id| ids.contains(id));
            if !matches {
                return false;
            }
        }
        if let Some(target_type) = query.step_type.as_deref() {
            let matches = step
                .get("stepType")
                .and_then(Value::as_str)
                .is_some_and(|t| t.eq_ignore_ascii_case(target_type));
            if !matches {
                return false;
            }
        }
        if let Some(requested_status) = query.status.as_deref() {
            let step_status = step.get("status").and_then(Value::as_str).unwrap_or("");
            let req_lower = requested_status.trim().to_ascii_lowercase();
            if req_lower == "not_run" {
                if step_status != "not_run" {
                    return false;
                }
            } else {
                if step_status == "not_run" {
                    return false;
                }
                if let Some((_, matches_unfinished)) = status_filter(&req_lower, unfinished_label)
                    && (!matches_unfinished || step_status != req_lower)
                {
                    return false;
                }
            }
        }
        true
    });

    let sort_desc = match query.sort_order.as_deref() {
        Some(s) if s.eq_ignore_ascii_case("asc") => false,
        Some(s) if s.eq_ignore_ascii_case("desc") => true,
        _ => has_legacy_filters,
    };
    if sort_desc {
        steps.reverse();
    }
    steps
}

/// Assemble `RunStep` JSON objects over `ordered`, the steps of the run's
/// workflow as its compiled module artifact describes them
/// (`lisp_module_steps::ordered_module_steps`).
#[allow(clippy::too_many_arguments)]
/// The version a run was on at `at`, from its moves onto other versions
/// (oldest first): `None` where it was on its current one.
fn version_at(
    upgrades: &[runtara_environment::run_upgrade::RunUpgradeRecord],
    at: DateTime<Utc>,
) -> Option<i32> {
    upgrades
        .iter()
        .find(|upgrade| upgrade.at > at)
        .map(|upgrade| runtara_environment::run_upgrade::image_version(&upgrade.from_image_name))
}

/// The steps a moved run ran on an earlier version that its current version
/// does not have, after its own, in the order they ran, each with the
/// version it ran on (`fromVersion`). A run never moved has none: what its
/// version does not name is not shown, as before.
fn earlier_version_steps(
    root_summary_by_step: HashMap<String, crate::runtime_types::StepSummary>,
    mut archived_by_step: HashMap<String, Vec<runtara_core::persistence::StepAttemptRecord>>,
    instance_status: crate::runtime_types::InstanceStatus,
    numbered: i32,
    conn_titles: &HashMap<String, String>,
    upgrades: &[runtara_environment::run_upgrade::RunUpgradeRecord],
) -> Vec<Value> {
    if upgrades.is_empty() {
        return Vec::new();
    }
    let mut left: Vec<_> = root_summary_by_step
        .into_values()
        .filter_map(|rec| version_at(upgrades, rec.started_at).map(|version| (rec, version)))
        .collect();
    left.sort_by_key(|(rec, _)| rec.started_at);
    left.into_iter()
        .enumerate()
        .map(|(i, (rec, version))| {
            let scope_meta = RunStepScopeMeta::from_summary(&rec, None, None);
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
            let conn_val = resolve_step_connection(None, rec.inputs.as_ref(), conn_titles);
            let mut step = build_run_step_json(
                &rec.step_id,
                numbered + 1 + i as i32,
                rec.step_name,
                &rec.step_type,
                &rec.step_type,
                None,
                outcome,
                Some(rec.started_at),
                rec.completed_at,
                rec.duration_ms,
                rec.inputs,
                rec.outputs,
                eff_err,
                conn_val,
                attempts,
                None,
                StepIdentity { named: true },
                scope_meta,
            );
            step["fromVersion"] = json!(version);
            step
        })
        .collect()
}

fn is_loop_step_type(step_type: &str) -> bool {
    matches!(step_type, "While" | "Split")
}

fn scope_ancestor_at_depth(
    scope_id: &str,
    levels_up: usize,
    ancestry: Option<&ScopeAncestry>,
) -> Option<String> {
    let mut cur = scope_id.to_string();
    for _ in 0..levels_up {
        cur = resolve_parent_scope_id(&cur, None, ancestry)?;
    }
    Some(cur)
}

#[allow(clippy::too_many_arguments)]
fn child_scopes_for_loop(
    loop_meta: &crate::api::services::spaces::OrderedWorkflowStep,
    enclosing_scope_filter: Option<Option<&str>>,
    ordered: &[crate::api::services::spaces::OrderedWorkflowStep],
    subgraph_counts: &HashMap<String, usize>,
    scoped_by_step: &HashMap<String, Vec<crate::runtime_types::StepSummary>>,
    archived_scoped_by_step: &HashMap<String, Vec<runtara_core::persistence::StepAttemptRecord>>,
    ancestry: Option<&ScopeAncestry>,
) -> Vec<String> {
    if !is_loop_step_type(&loop_meta.step_type) {
        return Vec::new();
    }
    let mut child_loop_path = loop_meta.loop_path.clone();
    child_loop_path.push((loop_meta.step_type.clone(), loop_meta.step_id.clone()));

    let mut candidates: HashMap<String, (DateTime<Utc>, u32)> = HashMap::new();
    let mut record = |scope_id: &str, started_at: Option<DateTime<Utc>>| {
        let iter_idx = resolve_iteration_index(scope_id, ancestry).unwrap_or(u32::MAX);
        let at = started_at.unwrap_or(DateTime::<Utc>::MAX_UTC);
        candidates
            .entry(scope_id.to_string())
            .and_modify(|(earliest, _)| {
                if at < *earliest {
                    *earliest = at;
                }
            })
            .or_insert((at, iter_idx));
    };

    for child_meta in ordered {
        if child_meta.loop_path == child_loop_path {
            let allow_opaque = subgraph_counts
                .get(&child_meta.step_id)
                .copied()
                .unwrap_or(0)
                == 1;
            if let Some(entries) = scoped_by_step.get(&child_meta.step_id) {
                for rec in entries {
                    if let Some(sid) = rec.scope_id.as_deref()
                        && scope_id_matches_step(sid, child_meta, allow_opaque, ancestry)
                    {
                        let matches_parent = match enclosing_scope_filter {
                            Some(expected) => {
                                resolve_parent_scope_id(
                                    sid,
                                    rec.parent_scope_id.as_deref(),
                                    ancestry,
                                )
                                .as_deref()
                                    == expected
                            }
                            None => true,
                        };
                        if matches_parent {
                            record(sid, Some(rec.started_at));
                        }
                    }
                }
            }
            if let Some(entries) = archived_scoped_by_step.get(&child_meta.step_id) {
                for att in entries {
                    if let Some(sid) = att.scope_id.as_deref()
                        && scope_id_matches_step(sid, child_meta, allow_opaque, ancestry)
                    {
                        let matches_parent = match enclosing_scope_filter {
                            Some(expected) => {
                                resolve_parent_scope_id(
                                    sid,
                                    att.parent_scope_id.as_deref(),
                                    ancestry,
                                )
                                .as_deref()
                                    == expected
                            }
                            None => true,
                        };
                        if matches_parent {
                            record(sid, Some(att.started_at));
                        }
                    }
                }
            }
        } else if child_meta.loop_path.len() > child_loop_path.len()
            && child_meta.loop_path.starts_with(&child_loop_path)
        {
            let allow_opaque = subgraph_counts
                .get(&child_meta.step_id)
                .copied()
                .unwrap_or(0)
                == 1;
            let depth_diff = child_meta.loop_path.len() - child_loop_path.len();
            if let Some(entries) = scoped_by_step.get(&child_meta.step_id) {
                for rec in entries {
                    if let Some(sid) = rec.scope_id.as_deref()
                        && scope_id_matches_step(sid, child_meta, allow_opaque, ancestry)
                        && let Some(anc_sid) = scope_ancestor_at_depth(sid, depth_diff, ancestry)
                    {
                        let matches_parent = match enclosing_scope_filter {
                            Some(expected) => {
                                resolve_parent_scope_id(&anc_sid, None, ancestry).as_deref()
                                    == expected
                            }
                            None => true,
                        };
                        if matches_parent {
                            record(&anc_sid, Some(rec.started_at));
                        }
                    }
                }
            }
        }
    }

    if let Some(anc) = ancestry {
        for (sid, owner_step_id) in &anc.steps {
            if owner_step_id == &loop_meta.step_id
                && runtara_core::persistence::checkpoint_scope::scope_id_matches_loop_path(
                    sid,
                    &child_loop_path,
                    Some(&anc.parents),
                    Some(&anc.steps),
                )
            {
                let matches_parent = match enclosing_scope_filter {
                    Some(expected) => {
                        resolve_parent_scope_id(sid, None, ancestry).as_deref() == expected
                    }
                    None => true,
                };
                if matches_parent {
                    record(sid, None);
                }
            }
        }
    }

    let mut items: Vec<(String, DateTime<Utc>, u32)> = candidates
        .into_iter()
        .map(|(sid, (dt, idx))| (sid, dt, idx))
        .collect();
    items.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.0.cmp(&b.0))
    });
    items.into_iter().map(|(sid, _, _)| sid).collect()
}

#[allow(clippy::too_many_arguments)]
fn emit_expanded_scope_steps(
    target_loop_path: &[(String, String)],
    enclosing_scope: Option<&str>,
    ordered: &[crate::api::services::spaces::OrderedWorkflowStep],
    subgraph_counts: &HashMap<String, usize>,
    instance_status: InstanceStatus,
    retried_at: Option<DateTime<Utc>>,
    retried_from_step: Option<i32>,
    root_summary_by_step: &HashMap<String, crate::runtime_types::StepSummary>,
    scoped_by_step: &HashMap<String, Vec<crate::runtime_types::StepSummary>>,
    archived_by_step: &HashMap<String, Vec<runtara_core::persistence::StepAttemptRecord>>,
    archived_scoped_by_step: &HashMap<String, Vec<runtara_core::persistence::StepAttemptRecord>>,
    conn_titles: &HashMap<String, String>,
    ancestry: Option<&ScopeAncestry>,
    consumed_summaries: &mut HashSet<(String, Option<String>)>,
    out: &mut Vec<Value>,
) {
    for meta in ordered {
        if meta.loop_path != target_loop_path {
            continue;
        }
        let identity = StepIdentity::of(meta);
        let allow_opaque = subgraph_counts.get(&meta.step_id).copied().unwrap_or(0) == 1;
        let is_loop = is_loop_step_type(&meta.step_type);
        let child_scope_ids = if is_loop {
            child_scopes_for_loop(
                meta,
                Some(enclosing_scope),
                ordered,
                subgraph_counts,
                scoped_by_step,
                archived_scoped_by_step,
                ancestry,
            )
        } else {
            Vec::new()
        };

        let rec_opt: Option<crate::runtime_types::StepSummary> = match enclosing_scope {
            None => root_summary_by_step.get(&meta.step_id).cloned(),
            Some(scope_id) => scoped_by_step.get(&meta.step_id).and_then(|entries| {
                entries
                    .iter()
                    .find(|rec| {
                        rec.scope_id.as_deref() == Some(scope_id)
                            && scope_id_matches_step(scope_id, meta, allow_opaque, ancestry)
                    })
                    .cloned()
            }),
        };

        let mut archived_records: Vec<runtara_core::persistence::StepAttemptRecord> =
            match enclosing_scope {
                None => archived_by_step
                    .get(&meta.step_id)
                    .cloned()
                    .unwrap_or_default(),
                Some(scope_id) => archived_scoped_by_step
                    .get(&meta.step_id)
                    .map(|entries| {
                        entries
                            .iter()
                            .filter(|att| {
                                att.scope_id.as_deref() == Some(scope_id)
                                    && scope_id_matches_step(scope_id, meta, allow_opaque, ancestry)
                            })
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default(),
            };
        archived_records.sort_by_key(|a| (a.attempt, a.started_at));
        let mut attempts: Vec<RunStepAttempt> = archived_records
            .into_iter()
            .map(build_archived_attempt)
            .collect();

        if let Some(rec) = rec_opt {
            consumed_summaries.insert((rec.step_id.clone(), rec.scope_id.clone()));
            let (outcome, eff_err) = run_step_status_and_error(
                rec.status,
                instance_status,
                rec.outputs.as_ref(),
                rec.error.clone(),
            );
            let next_attempt = attempts.iter().map(|a| a.attempt).max().unwrap_or(0) + 1;
            let is_manual =
                retried_at.is_some() && retried_from_step.is_some_and(|fs| meta.number >= fs);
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
            let conn_val = resolve_step_connection(
                meta.connection_id.as_deref(),
                rec.inputs.as_ref(),
                conn_titles,
            );
            let scope_meta = match enclosing_scope {
                Some(scope_id) => RunStepScopeMeta::for_scope(
                    scope_id,
                    Some(&rec),
                    ancestry,
                    (!child_scope_ids.is_empty()).then(|| child_scope_ids.clone()),
                ),
                None => RunStepScopeMeta::from_summary(
                    &rec,
                    ancestry,
                    (!child_scope_ids.is_empty()).then(|| child_scope_ids.clone()),
                ),
            };
            out.push(build_run_step_json(
                &meta.step_id,
                meta.number,
                Some(meta.step_name.clone()),
                &meta.step_type,
                &meta.kind_label,
                meta.effect.as_deref(),
                outcome,
                Some(rec.started_at),
                rec.completed_at,
                rec.duration_ms,
                rec.inputs,
                rec.outputs,
                eff_err,
                conn_val,
                attempts,
                None,
                identity,
                scope_meta,
            ));
        } else if enclosing_scope.is_none() || !attempts.is_empty() || !child_scope_ids.is_empty() {
            // Omit unexecuted `not_run` inner branches inside loop iterations to avoid N*bloat;
            // still emit root `not_run` steps and any inner step that has archived attempts or
            // executed child scopes.
            let conn_val =
                resolve_step_connection(meta.connection_id.as_deref(), None, conn_titles);
            let scope_meta = match enclosing_scope {
                Some(scope_id) => RunStepScopeMeta::for_scope(
                    scope_id,
                    None,
                    ancestry,
                    (!child_scope_ids.is_empty()).then(|| child_scope_ids.clone()),
                ),
                None => RunStepScopeMeta {
                    child_scope_ids: (!child_scope_ids.is_empty()).then(|| child_scope_ids.clone()),
                    ..Default::default()
                },
            };
            out.push(build_run_step_json(
                &meta.step_id,
                meta.number,
                Some(meta.step_name.clone()),
                &meta.step_type,
                &meta.kind_label,
                meta.effect.as_deref(),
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
                identity,
                scope_meta,
            ));
        }

        if is_loop && !child_scope_ids.is_empty() {
            let mut next_loop_path = target_loop_path.to_vec();
            next_loop_path.push((meta.step_type.clone(), meta.step_id.clone()));
            for child_scope in child_scope_ids {
                emit_expanded_scope_steps(
                    &next_loop_path,
                    Some(&child_scope),
                    ordered,
                    subgraph_counts,
                    instance_status,
                    retried_at,
                    retried_from_step,
                    root_summary_by_step,
                    scoped_by_step,
                    archived_by_step,
                    archived_scoped_by_step,
                    conn_titles,
                    ancestry,
                    consumed_summaries,
                    out,
                );
            }
        }
    }
}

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
    upgrades: &[runtara_environment::run_upgrade::RunUpgradeRecord],
    expand_scopes: bool,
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
        let mut steps: Vec<Value> = if expand_scopes {
            let mut out = Vec::new();
            let mut consumed_summaries = HashSet::new();
            emit_expanded_scope_steps(
                &[],
                None,
                &ordered,
                &subgraph_counts,
                instance_status,
                retried_at,
                retried_from_step,
                &root_summary_by_step,
                &scoped_by_step,
                &archived_by_step,
                &archived_scoped_by_step,
                conn_titles,
                ancestry,
                &mut consumed_summaries,
                &mut out,
            );
            root_summary_by_step.retain(|k, _| !consumed_summaries.contains(&(k.clone(), None)));
            for recs in scoped_by_step.values_mut() {
                recs.retain(|r| {
                    !consumed_summaries.contains(&(r.step_id.clone(), r.scope_id.clone()))
                });
            }
            out
        } else {
            let ordered_clone = ordered.clone();
            ordered
                .into_iter()
                .map(|meta| {
                    let identity = StepIdentity::of(&meta);
                    let allow_opaque =
                        subgraph_counts.get(&meta.step_id).copied().unwrap_or(0) == 1;
                    let child_scope_ids = if is_loop_step_type(&meta.step_type) {
                        let filter = if meta.loop_path.is_empty() {
                            Some(None)
                        } else {
                            None
                        };
                        child_scopes_for_loop(
                            &meta,
                            filter,
                            &ordered_clone,
                            &subgraph_counts,
                            &scoped_by_step,
                            &archived_scoped_by_step,
                            ancestry,
                        )
                    } else {
                        Vec::new()
                    };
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
                            rec.error.clone(),
                        );
                        let next_attempt =
                            attempts.iter().map(|a| a.attempt).max().unwrap_or(0) + 1;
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
                        let conn_val = resolve_step_connection(
                            meta.connection_id.as_deref(),
                            rec.inputs.as_ref(),
                            conn_titles,
                        );
                        let scope_meta = RunStepScopeMeta::from_summary(
                            &rec,
                            ancestry,
                            (!child_scope_ids.is_empty()).then_some(child_scope_ids),
                        );
                        build_run_step_json(
                            &meta.step_id,
                            meta.number,
                            Some(meta.step_name),
                            &meta.step_type,
                            &meta.kind_label,
                            meta.effect.as_deref(),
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
                            identity,
                            scope_meta,
                        )
                    } else {
                        let conn_val = resolve_step_connection(
                            meta.connection_id.as_deref(),
                            None,
                            conn_titles,
                        );
                        let scope_meta = RunStepScopeMeta {
                            child_scope_ids: (!child_scope_ids.is_empty())
                                .then_some(child_scope_ids),
                            ..Default::default()
                        };
                        build_run_step_json(
                            &meta.step_id,
                            meta.number,
                            Some(meta.step_name),
                            &meta.step_type,
                            &meta.kind_label,
                            meta.effect.as_deref(),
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
                            identity,
                            scope_meta,
                        )
                    }
                })
                .collect()
        };

        let numbered = steps.len() as i32;
        let mut fail_rows: Vec<crate::runtime_types::StepSummary> = Vec::new();
        root_summary_by_step.retain(|_, rec| {
            if rec.step_type == "Fail" {
                let is_uncaught_fail = rec.status == StepStatus::Failed
                    || error_from_output_envelope(rec.outputs.as_ref()).is_some();
                if is_uncaught_fail {
                    fail_rows.push(rec.clone());
                }
                false
            } else {
                true
            }
        });
        for recs in scoped_by_step.values_mut() {
            recs.retain(|rec| {
                if rec.step_type == "Fail" {
                    let is_uncaught_fail = rec.status == StepStatus::Failed
                        || error_from_output_envelope(rec.outputs.as_ref()).is_some();
                    if is_uncaught_fail {
                        fail_rows.push(rec.clone());
                    }
                    false
                } else {
                    true
                }
            });
        }
        fail_rows.sort_by_key(|r| r.started_at);
        for (i, rec) in fail_rows.into_iter().enumerate() {
            let (outcome, eff_err) = run_step_status_and_error(
                rec.status,
                instance_status,
                rec.outputs.as_ref(),
                rec.error.clone(),
            );
            let err_str = eff_err.as_ref().map(format_attempt_error_text);
            let text = attempt_text(outcome, err_str.as_deref());
            let attempts = vec![RunStepAttempt {
                at: rec.started_at.to_rfc3339(),
                attempt: 1,
                outcome: outcome.to_string(),
                started_at: rec.started_at,
                completed_at: rec.completed_at,
                duration_ms: rec.duration_ms.unwrap_or(0),
                waited_ms_before: None,
                manual: false,
                text,
                error: err_str,
            }];
            let step_name = rec
                .step_name
                .clone()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| Some("Stop with an error".to_string()));
            let scope_meta = RunStepScopeMeta::from_summary(&rec, ancestry, None);
            steps.push(build_run_step_json(
                &rec.step_id,
                numbered + 1 + i as i32,
                step_name,
                "Error",
                "Stop with an error",
                Some("fail"),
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
                StepIdentity { named: false },
                scope_meta,
            ));
        }

        let after_fails = steps.len() as i32;
        steps.extend(earlier_version_steps(
            root_summary_by_step,
            archived_by_step,
            instance_status,
            after_fails,
            conn_titles,
            upgrades,
        ));
        steps
    } else {
        let mut collected: Vec<_> = root_summary_by_step
            .into_values()
            .chain(scoped_by_step.into_values().flatten())
            .collect();
        collected.sort_by(|a, b| {
            a.started_at
                .cmp(&b.started_at)
                .then_with(|| a.step_id.cmp(&b.step_id))
                .then_with(|| a.scope_id.cmp(&b.scope_id))
        });
        collected
            .into_iter()
            .enumerate()
            .map(|(i, rec)| {
                let num = (i + 1) as i32;
                let (outcome, eff_err) = run_step_status_and_error(
                    rec.status,
                    instance_status,
                    rec.outputs.as_ref(),
                    rec.error.clone(),
                );
                let mut attempts: Vec<RunStepAttempt> = match rec.scope_id.as_deref() {
                    None => archived_by_step.remove(&rec.step_id).unwrap_or_default(),
                    Some(sid) => archived_scoped_by_step
                        .get_mut(&rec.step_id)
                        .map(|entries| {
                            let mut matched = Vec::new();
                            let mut remaining = Vec::new();
                            for att in entries.drain(..) {
                                if att.scope_id.as_deref() == Some(sid) {
                                    matched.push(att);
                                } else {
                                    remaining.push(att);
                                }
                            }
                            *entries = remaining;
                            matched
                        })
                        .unwrap_or_default(),
                }
                .into_iter()
                .map(build_archived_attempt)
                .collect();
                attempts.sort_by_key(|a| (a.attempt, a.started_at));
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
                let conn_val = resolve_step_connection(None, rec.inputs.as_ref(), conn_titles);
                let scope_meta = RunStepScopeMeta::from_summary(&rec, ancestry, None);
                build_run_step_json(
                    &rec.step_id,
                    num,
                    rec.step_name,
                    &rec.step_type,
                    &rec.step_type,
                    None,
                    outcome,
                    Some(rec.started_at),
                    rec.completed_at,
                    rec.duration_ms,
                    rec.inputs,
                    rec.outputs,
                    eff_err,
                    conn_val,
                    attempts,
                    None,
                    StepIdentity { named: true },
                    scope_meta,
                )
            })
            .collect()
    }
}

/// Attach persisted decision receipts (`note`, `answeredBy`, `acceptedAt`, `value`)
/// onto matching `WaitForSignal` run steps without mutating checkpointed workflow values.
pub(crate) fn attach_step_decisions(steps: &mut [Value], decisions: &[RunStepDecision]) {
    if decisions.is_empty() {
        return;
    }
    let mut by_step: HashMap<&str, &RunStepDecision> = HashMap::new();
    let mut by_step_scope: HashMap<(&str, String), &RunStepDecision> = HashMap::new();
    for decision in decisions {
        let replace = match by_step.get(decision.step_id.as_str()) {
            None => true,
            Some(prev) => prev.status != "answered" && decision.status == "answered",
        };
        if replace {
            by_step.insert(decision.step_id.as_str(), decision);
        }
        if let Ok(key) = runtara_durable_keys::parse(&decision.request_id)
            && let Some(scope_id) = runtara_dsl::lisp_steps::pass_scope(key.frames())
        {
            let scoped_key = (decision.step_id.as_str(), scope_id);
            let replace_scoped = match by_step_scope.get(&scoped_key) {
                None => true,
                Some(prev) => prev.status != "answered" && decision.status == "answered",
            };
            if replace_scoped {
                by_step_scope.insert(scoped_key, decision);
            }
        }
    }
    for step in steps {
        let Some(obj) = step.as_object_mut() else {
            continue;
        };
        let is_wait = obj
            .get("stepType")
            .and_then(Value::as_str)
            .is_some_and(|t| t == "WaitForSignal");
        if !is_wait {
            continue;
        }
        let Some(step_id) = obj.get("stepId").and_then(Value::as_str) else {
            continue;
        };
        let step_scope = obj.get("scopeId").and_then(Value::as_str);
        let matched = step_scope
            .and_then(|sid| by_step_scope.get(&(step_id, sid.to_string())).copied())
            .or_else(|| by_step.get(step_id).copied())
            .or_else(|| (decisions.len() == 1).then_some(&decisions[0]));
        if let Some(decision) = matched {
            obj.insert(
                "decision".to_string(),
                serde_json::to_value(decision).unwrap_or(Value::Null),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attach_step_decisions_surfaces_note_and_actor_without_overwriting_outputs() {
        let mut steps = vec![json!({
            "stepId": "approve-bill",
            "stepType": "WaitForSignal",
            "status": "completed",
            "outputs": {}
        })];
        let now = Utc::now();
        let decisions = vec![RunStepDecision {
            request_id: "req-1".into(),
            step_id: "approve-bill".into(),
            status: "answered".into(),
            answered_by: Some("local".into()),
            answered_by_name: Some("Local User".into()),
            note: Some("Approved by Operations Manager".into()),
            accepted_at: Some(now),
            value: Some(json!({})),
        }];
        attach_step_decisions(&mut steps, &decisions);
        assert_eq!(steps[0]["outputs"], json!({}));
        assert_eq!(
            steps[0]["decision"]["note"],
            json!("Approved by Operations Manager")
        );
        assert_eq!(steps[0]["decision"]["answeredByName"], json!("Local User"));
    }

    /// A Log leaves only its `workflow_log` event; a finished run shows it as run, at the
    /// root and in each iteration of the loop it ran in.
    fn ord_step(
        number: i32,
        step_id: &str,
        step_name: &str,
        step_type: &str,
        loop_path: &[(&str, &str)],
    ) -> crate::api::services::spaces::OrderedWorkflowStep {
        let root_step_id = loop_path
            .first()
            .map(|(_, id)| (*id).to_string())
            .unwrap_or_else(|| step_id.to_string());
        crate::api::services::spaces::OrderedWorkflowStep {
            step_id: step_id.into(),
            number,
            step_name: step_name.into(),
            step_type: step_type.into(),
            kind_label: step_type.into(),
            effect: None,
            connection_id: None,
            root_step_id,
            loop_path: loop_path
                .iter()
                .map(|(ty, id)| ((*ty).to_string(), (*id).to_string()))
                .collect(),
            named: true,
        }
    }

    #[test]
    fn a_log_that_ran_is_completed_not_not_run() {
        let ordered = vec![
            ord_step(1, "log_1", "log_1", "Log", &[]),
            ord_step(2, "rows", "rows", "Split", &[]),
            ord_step(3, "log_1", "log_1", "Log", &[("Split", "rows")]),
            ord_step(
                4,
                "set_state_2",
                "set_state_2",
                "SetState",
                &[("Split", "rows")],
            ),
        ];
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
        let steps = assemble_run_steps_over(
            InstanceStatus::Completed,
            None,
            None,
            ordered,
            summaries,
            vec![],
            &HashMap::new(),
            None,
            &[],
            false,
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
    fn a_step_a_moved_run_ran_on_an_earlier_version_is_listed_with_that_version() {
        let ordered = vec![
            ord_step(1, "fetch", "fetch", "Agent", &[]),
            ord_step(2, "welcome-email", "welcome-email", "Agent", &[]),
        ];
        let at =
            |seconds: i64| DateTime::<Utc>::from_timestamp(1_765_000_000 + seconds, 0).unwrap();
        let summary =
            |step_id: &str, started_at: DateTime<Utc>| crate::runtime_types::StepSummary {
                step_id: step_id.into(),
                step_name: Some(format!("{step_id} (named)")),
                step_type: "Agent".into(),
                status: StepStatus::Completed,
                started_at,
                completed_at: Some(started_at),
                duration_ms: Some(1),
                launched_at_ms: None,
                settled_at_ms: None,
                inputs: None,
                outputs: None,
                error: None,
                scope_id: None,
                parent_scope_id: None,
            };
        let summaries = || vec![summary("fetch", at(0)), summary("send-welcome", at(1))];
        let moved = [runtara_environment::run_upgrade::RunUpgradeRecord {
            from_image_name: "wf:3@abc".into(),
            to_image_name: "wf:4@def".into(),
            asked_by: Some("user-1".into()),
            decisions: Default::default(),
            at: at(10),
        }];
        let steps = assemble_run_steps_over(
            InstanceStatus::Suspended,
            None,
            None,
            ordered.clone(),
            summaries(),
            vec![],
            &HashMap::new(),
            None,
            &moved,
            false,
        );
        let got: Vec<(&str, i64, Value)> = steps
            .iter()
            .map(|s| {
                (
                    s["stepId"].as_str().unwrap(),
                    s["number"].as_i64().unwrap(),
                    s["fromVersion"].clone(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("fetch", 1, Value::Null),
                ("welcome-email", 2, Value::Null),
                ("send-welcome", 3, json!(3)),
            ]
        );
        assert_eq!(steps[2]["stepName"], "send-welcome (named)");
        // A run never moved shows only its version's steps, as before.
        let steps = assemble_run_steps_over(
            InstanceStatus::Suspended,
            None,
            None,
            ordered,
            summaries(),
            vec![],
            &HashMap::new(),
            None,
            &[],
            false,
        );
        assert_eq!(steps.len(), 2);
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
            Some("http/http-request"),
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
            StepIdentity::default(),
            RunStepScopeMeta::default(),
        );
        assert_eq!(failed_step["outputs"], Value::Null);
        assert_eq!(failed_step["effect"], "http/http-request");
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
            None,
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
            StepIdentity { named: true },
            RunStepScopeMeta::default(),
        );
        assert_eq!(loop_step["effect"], Value::Null);
        assert_eq!(loop_step["named"], true);
        assert_eq!(failed_step["named"], false);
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
        let ordered = vec![
            ord_step(1, "dup", "Root Dup", "SetState", &[]),
            ord_step(2, "split_1", "Loop", "Split", &[]),
            ord_step(3, "dup", "Loop Dup", "SetState", &[("Split", "split_1")]),
        ];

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

        let steps = assemble_run_steps_over(
            InstanceStatus::Failed,
            None,
            None,
            ordered,
            summaries,
            vec![],
            &HashMap::new(),
            None,
            &[],
            false,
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

        let ordered = vec![
            ord_step(1, "split_1", "Split 1", "Split", &[]),
            ord_step(
                2,
                "loop_body",
                "Loop Body",
                "SetState",
                &[("Split", "split_1")],
            ),
        ];
        let steps = assemble_run_steps_over(
            InstanceStatus::Failed,
            None,
            None,
            ordered,
            summaries,
            vec![],
            &HashMap::new(),
            None,
            &[],
            false,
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
        let ordered = vec![
            ord_step(1, "my_split", "My Split", "Split", &[]),
            ord_step(
                2,
                "inner_set",
                "Inner Set",
                "SetState",
                &[("Split", "my_split")],
            ),
        ];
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

        let steps = assemble_run_steps_over(
            InstanceStatus::Failed,
            Some(now),
            Some(1),
            ordered,
            summaries,
            archived_attempts,
            &HashMap::new(),
            None,
            &[],
            false,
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
        let ordered = vec![
            ord_step(1, "a", "Split a", "Split", &[]),
            ord_step(2, "b", "While b", "While", &[("Split", "a")]),
            ord_step(
                3,
                "child",
                "Nested Child",
                "SetState",
                &[("Split", "a"), ("While", "b")],
            ),
            ord_step(4, "a_1_b", "Split a_1_b", "Split", &[]),
            ord_step(5, "child", "Flat Child", "SetState", &[("Split", "a_1_b")]),
        ];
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

        let steps = assemble_run_steps_over(
            InstanceStatus::Failed,
            None,
            None,
            ordered,
            summaries,
            vec![],
            &HashMap::new(),
            Some(&ancestry),
            &[],
            false,
        );
        let children: Vec<_> = steps.iter().filter(|s| s["stepId"] == "child").collect();
        assert_eq!(children.len(), 2, "{steps:?}");
        // First child is Split a -> While b -> child: must stay not_run!
        assert_eq!(children[0]["status"], "not_run");
        // Second child is Split a_1_b -> child: must receive sc_a_1_b_0 failure!
        assert_eq!(children[1]["status"], "failed");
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
            summary("call-1", None, Completed),
            summary("rows", None, Completed),
            summary("while-3", Some("rows~0"), Completed),
            summary("note", Some("rows~0.while-3~0"), Completed),
            summary("note", Some("rows~0.while-3~1"), Completed),
            summary("while-3", Some("rows~1"), Completed),
            summary("note", Some("rows~1.while-3~0"), Completed),
            summary("call-4", None, Completed),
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
            &[],
            false,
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
                (1, "call-1", "call-1", "Log", "completed", Value::Null),
                // The branch not taken.
                (2, "call-2", "call-2", "Log", "not_run", Value::Null),
                (3, "rows", "Every row", "Split", "completed", Value::Null),
                (4, "while-3", "while-3", "While", "completed", passes(2)),
                (5, "note", "note", "SetState", "completed", passes(3)),
                (6, "call-4", "call-4", "Log", "completed", Value::Null),
                (7, "last", "last", "Journal", "failed", Value::Null),
            ]
        );
        assert_eq!(steps[6]["error"]["code"], "BOOM", "{}", steps[6]);
    }

    #[test]
    fn explicit_step_name_is_marked_named_on_executed_and_not_run_rows() {
        use crate::api::services::lisp_module_steps::{ordered_module_steps, steps_of_description};

        let module_steps = steps_of_description(&json!({
            "steps": [
                {
                    "stepId": "call-1",
                    "kind": "Agent",
                    "name": "Ask #order-desk",
                    "path": [],
                    "named": false,
                    "effect": "slack/post-message",
                },
                {
                    "stepId": "call-2",
                    "kind": "Agent",
                    "name": "Ask #order-desk",
                    "path": [],
                    "named": false,
                    "effect": "slack/post-message",
                },
                {
                    "stepId": "call-3",
                    "kind": "Agent",
                    "name": "   ",
                    "path": [],
                    "named": false,
                    "effect": "http/http-request",
                },
                {
                    "stepId": "call-4",
                    "kind": "Agent",
                    "name": "   ",
                    "path": [],
                    "named": false,
                    "effect": "http/http-request",
                },
            ],
            "sites": [],
        }))
        .unwrap();

        let now = Utc::now();
        let executed = |step_id: &str| crate::runtime_types::StepSummary {
            step_id: step_id.to_string(),
            step_name: None,
            step_type: "Agent".to_string(),
            scope_id: None,
            parent_scope_id: None,
            status: StepStatus::Completed,
            started_at: now,
            completed_at: Some(now),
            duration_ms: Some(5),
            inputs: None,
            outputs: Some(json!({"ok": true})),
            error: None,
            launched_at_ms: None,
            settled_at_ms: None,
        };

        let steps = assemble_run_steps_over(
            InstanceStatus::Completed,
            None,
            None,
            ordered_module_steps(&module_steps),
            vec![executed("call-1"), executed("call-3")],
            Vec::new(),
            &HashMap::new(),
            None,
            &[],
            false,
        );

        assert_eq!(steps.len(), 4);

        // Executed step with explicit :name and named=false in module description
        assert_eq!(steps[0]["stepId"], "call-1");
        assert_eq!(steps[0]["status"], "completed");
        assert_eq!(steps[0]["named"], true);
        assert_eq!(steps[0]["stepName"], "Ask #order-desk");

        // Not-run step with explicit :name and named=false in module description
        assert_eq!(steps[1]["stepId"], "call-2");
        assert_eq!(steps[1]["status"], "not_run");
        assert_eq!(steps[1]["named"], true);
        assert_eq!(steps[1]["stepName"], "Ask #order-desk");

        // Executed step with whitespace-only :name stays named=false
        assert_eq!(steps[2]["stepId"], "call-3");
        assert_eq!(steps[2]["status"], "completed");
        assert_eq!(steps[2]["named"], false);
        assert_eq!(steps[2]["stepName"], "call-3");

        // Not-run step with whitespace-only :name stays named=false
        assert_eq!(steps[3]["stepId"], "call-4");
        assert_eq!(steps[3]["status"], "not_run");
        assert_eq!(steps[3]["named"], false);
        assert_eq!(steps[3]["stepName"], "call-4");
    }

    #[test]
    fn run_steps_expose_effect_and_resolve_connection_from_meta_or_inputs() {
        use crate::api::services::lisp_module_steps::{ordered_module_steps, steps_of_description};

        let module_steps = steps_of_description(&json!({
            "steps": [
                {
                    "stepId": "ai_step",
                    "kind": "Agent",
                    "name": "Ask LLM",
                    "path": [],
                    "named": true,
                    "effect": "ai-tools/chat-turn",
                },
                {
                    "stepId": "http_step",
                    "kind": "Agent",
                    "name": "Fetch",
                    "path": [],
                    "named": true,
                    "effect": "http/http-request",
                },
                {
                    "stepId": "unreached_step",
                    "kind": "Agent",
                    "name": "Later",
                    "path": [],
                    "named": true,
                    "effect": "slack/post-message",
                },
                {
                    "stepId": "log_step",
                    "kind": "Log",
                    "name": null,
                    "path": [],
                    "named": false,
                    "effect": null,
                },
            ],
            "sites": [],
        }))
        .unwrap();

        let mut ordered = ordered_module_steps(&module_steps);
        // Simulate an explicit connection_id on meta taking precedence over inputs.
        ordered[2].connection_id = Some("conn_meta".to_string());

        let now = Utc::now();
        let make_summary = |step_id: &str, inputs: Option<Value>, started_at: DateTime<Utc>| {
            crate::runtime_types::StepSummary {
                step_id: step_id.to_string(),
                step_name: Some(step_id.to_string()),
                step_type: "Agent".to_string(),
                scope_id: None,
                parent_scope_id: None,
                status: StepStatus::Completed,
                started_at,
                completed_at: Some(started_at),
                duration_ms: Some(12),
                inputs,
                outputs: Some(json!({"ok": true})),
                error: None,
                launched_at_ms: None,
                settled_at_ms: None,
            }
        };

        let conn_titles: HashMap<String, String> = [
            ("conn_ai".to_string(), "OpenAI Prod".to_string()),
            ("conn_http".to_string(), "Partner API".to_string()),
            ("conn_meta".to_string(), "Slack Workspace".to_string()),
            ("conn_prev".to_string(), "Legacy Webhook".to_string()),
        ]
        .into_iter()
        .collect();

        let upgrades = [runtara_environment::run_upgrade::RunUpgradeRecord {
            from_image_name: "wf:1@abc".into(),
            to_image_name: "wf:2@def".into(),
            asked_by: None,
            decisions: Default::default(),
            at: now + chrono::Duration::seconds(10),
        }];

        let steps = assemble_run_steps_over(
            InstanceStatus::Completed,
            None,
            None,
            ordered,
            vec![
                make_summary(
                    "ai_step",
                    Some(json!({"connectionId": "conn_ai", "prompt": "hi"})),
                    now + chrono::Duration::seconds(20),
                ),
                make_summary(
                    "http_step",
                    Some(json!({"connection": "conn_http", "url": "https://example.test"})),
                    now + chrono::Duration::seconds(21),
                ),
                // Earlier-version step not in current module still resolves connection via conn_titles.
                make_summary("old_step", Some(json!({"connectionId": "conn_prev"})), now),
            ],
            Vec::new(),
            &conn_titles,
            None,
            &upgrades,
            false,
        );

        assert_eq!(steps.len(), 5);

        assert_eq!(steps[0]["stepId"], "ai_step");
        assert_eq!(steps[0]["effect"], "ai-tools/chat-turn");
        assert_eq!(
            steps[0]["connection"],
            json!({"id": "conn_ai", "title": "OpenAI Prod"})
        );

        assert_eq!(steps[1]["stepId"], "http_step");
        assert_eq!(steps[1]["effect"], "http/http-request");
        assert_eq!(
            steps[1]["connection"],
            json!({"id": "conn_http", "title": "Partner API"})
        );

        // Not-run step keeps effect and meta.connection_id resolution.
        assert_eq!(steps[2]["stepId"], "unreached_step");
        assert_eq!(steps[2]["status"], "not_run");
        assert_eq!(steps[2]["effect"], "slack/post-message");
        assert_eq!(
            steps[2]["connection"],
            json!({"id": "conn_meta", "title": "Slack Workspace"})
        );

        // Step with null effect emits null.
        assert_eq!(steps[3]["stepId"], "log_step");
        assert_eq!(steps[3]["effect"], Value::Null);
        assert_eq!(steps[3]["connection"], Value::Null);

        // Earlier-version step resolves connection from inputs via conn_titles.
        assert_eq!(steps[4]["stepId"], "old_step");
        assert_eq!(steps[4]["fromVersion"], 1);
        assert_eq!(steps[4]["effect"], Value::Null);
        assert_eq!(
            steps[4]["connection"],
            json!({"id": "conn_prev", "title": "Legacy Webhook"})
        );

        // Meta connection_id takes precedence over inputs, and unknown titles fall back to id.
        let mut meta_priority_step = ord_step(1, "s1", "S1", "Agent", &[]);
        meta_priority_step.connection_id = Some("conn_unknown".to_string());
        meta_priority_step.effect = Some("http/http-request".to_string());
        let priority_steps = assemble_run_steps_over(
            InstanceStatus::Completed,
            None,
            None,
            vec![meta_priority_step],
            vec![make_summary(
                "s1",
                Some(json!({"connectionId": "conn_ai"})),
                now,
            )],
            Vec::new(),
            &conn_titles,
            None,
            &[],
            false,
        );
        assert_eq!(
            priority_steps[0]["connection"],
            json!({"id": "conn_unknown", "title": "conn_unknown"})
        );
        assert_eq!(priority_steps[0]["effect"], "http/http-request");
    }

    #[test]
    fn merge_log_steps_enriches_existing_null_output_log_summary() {
        let now = Utc::now();
        let mut summaries = vec![crate::runtime_types::StepSummary {
            step_id: "log-1".to_string(),
            step_name: Some("Audit log".to_string()),
            step_type: "Log".to_string(),
            scope_id: None,
            parent_scope_id: None,
            status: StepStatus::Completed,
            started_at: now,
            completed_at: Some(now),
            duration_ms: Some(1),
            inputs: None,
            outputs: Some(Value::Null),
            error: None,
            launched_at_ms: None,
            settled_at_ms: None,
        }];
        let events = vec![crate::runtime_types::EventSummary {
            id: 1,
            instance_id: "inst-1".to_string(),
            checkpoint_id: None,
            event_type: "custom".to_string(),
            subtype: Some("workflow_log".to_string()),
            payload: Some(json!({
                "step_id": "log-1",
                "level": "info",
                "message": "Order approved",
                "context": {"orderId": "ORD-42"}
            })),
            created_at: now,
        }];

        merge_log_steps(&mut summaries, &events);

        assert_eq!(summaries.len(), 1);
        assert_eq!(
            summaries[0].outputs,
            Some(json!({
                "level": "info",
                "message": "Order approved",
                "context": {"orderId": "ORD-42"}
            }))
        );
    }

    #[test]
    fn assemble_run_steps_surfaces_uncaught_fail_and_ignores_caught_fail() {
        let now = Utc::now();
        let ordered = vec![
            ord_step(1, "log-1", "Check threshold", "Log", &[]),
            ord_step(2, "log-2", "Record status", "Log", &[]),
        ];
        let completed_log = |id: &str| crate::runtime_types::StepSummary {
            step_id: id.to_string(),
            step_name: None,
            step_type: "Log".to_string(),
            scope_id: None,
            parent_scope_id: None,
            status: StepStatus::Completed,
            started_at: now,
            completed_at: Some(now),
            duration_ms: Some(1),
            inputs: None,
            outputs: Some(json!({"level": "info", "message": "ok"})),
            error: None,
            launched_at_ms: None,
            settled_at_ms: None,
        };
        let uncaught_fail = crate::runtime_types::StepSummary {
            step_id: "fail-1".to_string(),
            step_name: Some("Stop on empty order".to_string()),
            step_type: "Fail".to_string(),
            scope_id: None,
            parent_scope_id: None,
            status: StepStatus::Failed,
            started_at: now,
            completed_at: Some(now),
            duration_ms: Some(0),
            inputs: None,
            outputs: Some(json!({
                "_error": true,
                "error": {"code": "EMPTY_ORDER", "message": "Order has no items"}
            })),
            error: None,
            launched_at_ms: None,
            settled_at_ms: None,
        };
        let caught_fail = crate::runtime_types::StepSummary {
            step_id: "fail-2".to_string(),
            step_name: None,
            step_type: "Fail".to_string(),
            scope_id: None,
            parent_scope_id: None,
            status: StepStatus::Completed,
            started_at: now,
            completed_at: Some(now),
            duration_ms: Some(0),
            inputs: None,
            outputs: Some(json!({
                "_caught": true,
                "error": {"code": "RETRYABLE"}
            })),
            error: None,
            launched_at_ms: None,
            settled_at_ms: None,
        };

        let steps = assemble_run_steps_over(
            InstanceStatus::Failed,
            None,
            None,
            ordered,
            vec![
                completed_log("log-1"),
                completed_log("log-2"),
                caught_fail,
                uncaught_fail,
            ],
            Vec::new(),
            &HashMap::new(),
            None,
            &[],
            false,
        );

        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0]["status"], "completed");
        assert_eq!(steps[1]["status"], "completed");
        assert_eq!(steps[2]["number"], 3);
        assert_eq!(steps[2]["stepId"], "fail-1");
        assert_eq!(steps[2]["stepName"], "Stop on empty order");
        assert_eq!(steps[2]["stepType"], "Error");
        assert_eq!(steps[2]["kindLabel"], "Stop with an error");
        assert_eq!(steps[2]["effect"], "fail");
        assert_eq!(steps[2]["status"], "failed");
        assert_eq!(steps[2]["error"]["code"], "EMPTY_ORDER");
    }

    #[test]
    fn expand_scopes_emits_per_iteration_enriched_steps_for_nested_loops() {
        use crate::api::services::lisp_module_steps::{ordered_module_steps, steps_of_description};

        let module_steps = steps_of_description(&json!({
            "steps": [
                {
                    "stepId": "turns",
                    "kind": "Loop",
                    "name": "Agent loop",
                    "path": [],
                    "named": true,
                    "effect": null,
                },
                {
                    "stepId": "turn",
                    "kind": "Agent",
                    "name": "Chat turn",
                    "path": [0],
                    "parent": 0,
                    "named": true,
                    "effect": "ai-tools/chat-turn",
                },
                {
                    "stepId": "progress",
                    "kind": "Log",
                    "name": "Log turn",
                    "path": [0],
                    "parent": 0,
                    "named": true,
                    "effect": null,
                },
                {
                    "stepId": "unused_branch",
                    "kind": "Agent",
                    "name": "Fallback branch",
                    "path": [0],
                    "parent": 0,
                    "named": true,
                    "effect": "http/http-request",
                },
                {
                    "stepId": "dispatch",
                    "kind": "Each",
                    "name": "Dispatch tools",
                    "path": [0],
                    "parent": 0,
                    "named": true,
                    "effect": null,
                },
                {
                    "stepId": "tool-start",
                    "kind": "Agent",
                    "name": "Run tool",
                    "path": [0, 4],
                    "parent": 4,
                    "named": true,
                    "effect": "mcp/call-tool",
                },
                {
                    "stepId": "done",
                    "kind": "Log",
                    "name": "Finish",
                    "path": [],
                    "named": true,
                    "effect": null,
                },
            ],
            "sites": [],
        }))
        .unwrap();
        let ordered = ordered_module_steps(&module_steps);

        let base = DateTime::<Utc>::from_timestamp(1_765_000_000, 0).unwrap();
        let t = |secs: i64| base + chrono::Duration::seconds(secs);

        let make_step = |step_id: &str,
                         step_type: &str,
                         scope_id: Option<&str>,
                         at_s: i64,
                         inputs: Option<Value>,
                         outputs: Option<Value>| {
            crate::runtime_types::StepSummary {
                step_id: step_id.to_string(),
                step_name: Some(step_id.to_string()),
                step_type: step_type.to_string(),
                scope_id: scope_id.map(str::to_string),
                parent_scope_id: None,
                status: StepStatus::Completed,
                started_at: t(at_s),
                completed_at: Some(t(at_s + 1)),
                duration_ms: Some(1000),
                launched_at_ms: Some(t(at_s).timestamp_millis()),
                settled_at_ms: Some(t(at_s + 1).timestamp_millis()),
                inputs,
                outputs,
                error: None,
            }
        };

        let mut summaries = vec![
            make_step("turns", "While", None, 0, None, Some(json!({"done": true}))),
            make_step(
                "turn",
                "Agent",
                Some("turns~0"),
                1,
                Some(json!({"connectionId": "conn_openai", "turn": 0})),
                Some(json!({"usage": {"prompt_tokens": 100, "completion_tokens": 20}})),
            ),
            make_step(
                "dispatch",
                "Split",
                Some("turns~0"),
                3,
                None,
                Some(json!(["a", "b"])),
            ),
            make_step(
                "tool-start",
                "Agent",
                Some("turns~0.dispatch~0"),
                4,
                Some(json!({"connectionId": "conn_mcp", "tool": "search"})),
                Some(json!({"hits": 2})),
            ),
            make_step(
                "tool-start",
                "Agent",
                Some("turns~0.dispatch~1"),
                5,
                Some(json!({"connectionId": "conn_mcp", "tool": "read"})),
                Some(json!({"ok": true})),
            ),
            make_step(
                "turn",
                "Agent",
                Some("turns~1"),
                10,
                Some(json!({"connectionId": "conn_openai", "turn": 1})),
                Some(json!({"usage": {"prompt_tokens": 150, "completion_tokens": 30}})),
            ),
            make_step("done", "Log", None, 20, None, None),
        ];

        let log_events = vec![
            crate::runtime_types::EventSummary {
                id: 1,
                instance_id: "inst-1".to_string(),
                checkpoint_id: None,
                event_type: "custom".to_string(),
                subtype: Some("workflow_log".to_string()),
                payload: Some(json!({
                    "step_id": "progress",
                    "level": "info",
                    "message": "Turn 0 dispatching 2 tools",
                    "scope_id": "turns~0",
                    "timestamp_ms": t(2).timestamp_millis(),
                })),
                created_at: t(2),
            },
            crate::runtime_types::EventSummary {
                id: 2,
                instance_id: "inst-1".to_string(),
                checkpoint_id: None,
                event_type: "custom".to_string(),
                subtype: Some("workflow_log".to_string()),
                payload: Some(json!({
                    "step_id": "progress",
                    "level": "info",
                    "message": "Turn 1 final answer",
                    "scope_id": "turns~1",
                    "timestamp_ms": t(11).timestamp_millis(),
                })),
                created_at: t(11),
            },
        ];
        merge_log_steps(&mut summaries, &log_events);

        let conn_titles: HashMap<String, String> = [
            ("conn_openai".to_string(), "OpenAI Prod".to_string()),
            ("conn_mcp".to_string(), "Workspace MCP".to_string()),
        ]
        .into_iter()
        .collect();

        // 1. Collapsed mode (expand_scopes = false) preserves unique static rows and adds childScopeIds.
        let collapsed = assemble_run_steps_over(
            InstanceStatus::Completed,
            None,
            None,
            ordered.clone(),
            summaries.clone(),
            vec![],
            &conn_titles,
            None,
            &[],
            false,
        );
        assert_eq!(collapsed.len(), 7);
        assert_eq!(collapsed[0]["stepId"], "turns");
        assert_eq!(collapsed[0]["childScopeIds"], json!(["turns~0", "turns~1"]));
        assert_eq!(collapsed[3]["stepId"], "unused_branch");
        assert_eq!(collapsed[3]["status"], "not_run");

        // 2. Expanded mode (expand_scopes = true) emits every executed iteration in order,
        // omits unexecuted inner branches inside iterations, and resolves nested parentScopeId/childScopeIds.
        let expanded = assemble_run_steps_over(
            InstanceStatus::Completed,
            None,
            None,
            ordered,
            summaries,
            vec![],
            &conn_titles,
            None,
            &[],
            true,
        );
        type ExpandedSummaryRow<'a> = (i64, &'a str, Option<&'a str>, Option<&'a str>, Option<u64>);
        let summary_rows: Vec<ExpandedSummaryRow<'_>> = expanded
            .iter()
            .map(|s| {
                (
                    s["number"].as_i64().unwrap(),
                    s["stepId"].as_str().unwrap(),
                    s.get("scopeId").and_then(Value::as_str),
                    s.get("parentScopeId").and_then(Value::as_str),
                    s.get("iterationIndex").and_then(Value::as_u64),
                )
            })
            .collect();
        assert_eq!(
            summary_rows,
            vec![
                (1, "turns", None, None, None),
                (2, "turn", Some("turns~0"), None, Some(0)),
                (3, "progress", Some("turns~0"), None, Some(0)),
                (5, "dispatch", Some("turns~0"), None, Some(0)),
                (
                    6,
                    "tool-start",
                    Some("turns~0.dispatch~0"),
                    Some("turns~0"),
                    Some(0),
                ),
                (
                    6,
                    "tool-start",
                    Some("turns~0.dispatch~1"),
                    Some("turns~0"),
                    Some(1),
                ),
                (2, "turn", Some("turns~1"), None, Some(1)),
                (3, "progress", Some("turns~1"), None, Some(1)),
                (7, "done", None, None, None),
            ]
        );
        assert_eq!(expanded[0]["childScopeIds"], json!(["turns~0", "turns~1"]));
        assert_eq!(
            expanded[3]["childScopeIds"],
            json!(["turns~0.dispatch~0", "turns~0.dispatch~1"])
        );
        assert_eq!(expanded[1]["effect"], "ai-tools/chat-turn");
        assert_eq!(
            expanded[1]["connection"],
            json!({"id": "conn_openai", "title": "OpenAI Prod"})
        );
        assert_eq!(expanded[1]["named"], true);
        assert_eq!(
            expanded[2]["outputs"]["message"],
            "Turn 0 dispatching 2 tools"
        );
        assert_eq!(expanded[4]["effect"], "mcp/call-tool");
        assert_eq!(
            expanded[4]["connection"],
            json!({"id": "conn_mcp", "title": "Workspace MCP"})
        );
        assert!(expanded[4].get("launchedAtMs").is_some());
        assert!(expanded[4].get("settledAtMs").is_some());
        assert!(
            !expanded.iter().any(|s| s["stepId"] == "unused_branch"),
            "unexecuted inner branches must be omitted inside iterations: {expanded:?}"
        );
    }

    #[test]
    fn filtered_scope_id_parent_scope_id_status_and_sort_order_parity() {
        use crate::api::services::lisp_module_steps::{ordered_module_steps, steps_of_description};

        let module_steps = steps_of_description(&json!({
            "steps": [
                {"stepId": "turns", "kind": "Loop", "name": "Turns", "path": [], "named": true},
                {
                    "stepId": "turn",
                    "kind": "Agent",
                    "name": "Chat turn",
                    "path": [0],
                    "parent": 0,
                    "named": true,
                    "effect": "ai-tools/chat-turn",
                },
                {
                    "stepId": "dispatch",
                    "kind": "Each",
                    "name": "Dispatch",
                    "path": [0],
                    "parent": 0,
                    "named": true,
                },
                {
                    "stepId": "tool",
                    "kind": "Agent",
                    "name": "Tool",
                    "path": [0, 2],
                    "parent": 2,
                    "named": true,
                    "effect": "http/http-request",
                },
                {"stepId": "after", "kind": "Log", "name": "After", "path": [], "named": true},
            ],
            "sites": [],
        }))
        .unwrap();
        let ordered = ordered_module_steps(&module_steps);
        let now = Utc::now();
        let mk = |step_id: &str, step_type: &str, scope: Option<&str>, status: StepStatus| {
            crate::runtime_types::StepSummary {
                step_id: step_id.to_string(),
                step_name: Some(step_id.to_string()),
                step_type: step_type.to_string(),
                scope_id: scope.map(str::to_string),
                parent_scope_id: None,
                status,
                started_at: now,
                completed_at: (status != StepStatus::Running).then_some(now),
                duration_ms: Some(5),
                inputs: Some(json!({"connectionId": "conn_1"})),
                outputs: (status == StepStatus::Completed).then(|| json!({"ok": true})),
                error: (status == StepStatus::Failed).then(|| json!("boom")),
                launched_at_ms: None,
                settled_at_ms: None,
            }
        };
        let summaries = vec![
            mk("turns", "While", None, StepStatus::Running),
            mk("turn", "Agent", Some("turns~0"), StepStatus::Completed),
            mk("dispatch", "Split", Some("turns~0"), StepStatus::Completed),
            mk(
                "tool",
                "Agent",
                Some("turns~0.dispatch~0"),
                StepStatus::Completed,
            ),
            mk(
                "tool",
                "Agent",
                Some("turns~0.dispatch~1"),
                StepStatus::Failed,
            ),
        ];
        let conn_titles = HashMap::from([("conn_1".to_string(), "HTTP Conn".to_string())]);
        let expanded = assemble_run_steps_over(
            InstanceStatus::Suspended,
            None,
            None,
            ordered,
            summaries,
            vec![],
            &conn_titles,
            None,
            &[],
            true,
        );

        // scopeId=turns~0 returns enriched steps in turns~0, sorted desc by default.
        let q_scope = StepSummariesQuery {
            scope_id: Some("turns~0".to_string()),
            ..Default::default()
        };
        let by_scope =
            filter_and_sort_run_steps(expanded.clone(), &q_scope, InstanceStatus::Suspended, true);
        assert_eq!(
            by_scope
                .iter()
                .map(|s| s["stepId"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["dispatch", "turn"]
        );
        assert_eq!(by_scope[1]["effect"], "ai-tools/chat-turn");
        assert_eq!(
            by_scope[1]["connection"],
            json!({"id": "conn_1", "title": "HTTP Conn"})
        );

        // Explicit sortOrder=asc overrides legacy desc default.
        let q_scope_asc = StepSummariesQuery {
            scope_id: Some("turns~0".to_string()),
            sort_order: Some("asc".to_string()),
            ..Default::default()
        };
        let by_scope_asc = filter_and_sort_run_steps(
            expanded.clone(),
            &q_scope_asc,
            InstanceStatus::Suspended,
            true,
        );
        assert_eq!(
            by_scope_asc
                .iter()
                .map(|s| s["stepId"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["turn", "dispatch"]
        );

        // parentScopeId=turns~0 returns nested dispatch children with resolved parentScopeId.
        let q_parent = StepSummariesQuery {
            parent_scope_id: Some("turns~0".to_string()),
            sort_order: Some("asc".to_string()),
            ..Default::default()
        };
        let by_parent =
            filter_and_sort_run_steps(expanded.clone(), &q_parent, InstanceStatus::Suspended, true);
        assert_eq!(by_parent.len(), 2);
        assert_eq!(by_parent[0]["scopeId"], "turns~0.dispatch~0");
        assert_eq!(by_parent[1]["scopeId"], "turns~0.dispatch~1");
        assert_eq!(by_parent[1]["status"], "failed");
        assert_eq!(by_parent[1]["effect"], "http/http-request");

        // status=suspended matches unfinished turns step and excludes not_run `after`.
        let q_suspended = StepSummariesQuery {
            status: Some("suspended".to_string()),
            ..Default::default()
        };
        let by_suspended = filter_and_sort_run_steps(
            expanded.clone(),
            &q_suspended,
            InstanceStatus::Suspended,
            true,
        );
        assert_eq!(by_suspended.len(), 1);
        assert_eq!(by_suspended[0]["stepId"], "turns");
        assert_eq!(by_suspended[0]["status"], "suspended");

        // status=running yields empty when instance is Suspended (unfinished label is "suspended").
        let q_running = StepSummariesQuery {
            status: Some("running".to_string()),
            ..Default::default()
        };
        let by_running = filter_and_sort_run_steps(
            expanded.clone(),
            &q_running,
            InstanceStatus::Suspended,
            true,
        );
        assert!(by_running.is_empty());

        // status=not_run explicitly selects not_run steps (`after`).
        let q_not_run = StepSummariesQuery {
            status: Some("not_run".to_string()),
            ..Default::default()
        };
        let by_not_run =
            filter_and_sort_run_steps(expanded, &q_not_run, InstanceStatus::Suspended, true);
        assert_eq!(by_not_run.len(), 1);
        assert_eq!(by_not_run[0]["stepId"], "after");
    }

    #[test]
    fn scoped_archived_attempts_and_decisions_stay_isolated_per_iteration() {
        use crate::api::services::lisp_module_steps::{ordered_module_steps, steps_of_description};

        let module_steps = steps_of_description(&json!({
            "steps": [
                {"stepId": "turns", "kind": "Loop", "name": "Turns", "path": [], "named": true},
                {
                    "stepId": "approve",
                    "kind": "WaitForSignal",
                    "name": "Approve tool",
                    "path": [0],
                    "parent": 0,
                    "named": true,
                },
            ],
            "sites": [],
        }))
        .unwrap();
        let ordered = ordered_module_steps(&module_steps);
        let now = Utc::now();
        let summaries = vec![
            crate::runtime_types::StepSummary {
                step_id: "turns".to_string(),
                step_name: Some("Turns".to_string()),
                step_type: "While".to_string(),
                scope_id: None,
                parent_scope_id: None,
                status: StepStatus::Running,
                started_at: now,
                completed_at: None,
                duration_ms: None,
                inputs: None,
                outputs: None,
                error: None,
                launched_at_ms: None,
                settled_at_ms: None,
            },
            crate::runtime_types::StepSummary {
                step_id: "approve".to_string(),
                step_name: Some("Approve tool".to_string()),
                step_type: "WaitForSignal".to_string(),
                scope_id: Some("turns~0".to_string()),
                parent_scope_id: None,
                status: StepStatus::Completed,
                started_at: now + chrono::Duration::seconds(1),
                completed_at: Some(now + chrono::Duration::seconds(2)),
                duration_ms: Some(1000),
                inputs: None,
                outputs: Some(json!({"approved": true})),
                error: None,
                launched_at_ms: None,
                settled_at_ms: None,
            },
            crate::runtime_types::StepSummary {
                step_id: "approve".to_string(),
                step_name: Some("Approve tool".to_string()),
                step_type: "WaitForSignal".to_string(),
                scope_id: Some("turns~1".to_string()),
                parent_scope_id: None,
                status: StepStatus::Running,
                started_at: now + chrono::Duration::seconds(3),
                completed_at: None,
                duration_ms: None,
                inputs: None,
                outputs: None,
                error: None,
                launched_at_ms: None,
                settled_at_ms: None,
            },
        ];
        let archived_attempts = vec![runtara_core::persistence::StepAttemptRecord {
            instance_id: "inst-1".to_string(),
            step_id: "approve".to_string(),
            scope_id: Some("turns~1".to_string()),
            parent_scope_id: None,
            step_name: Some("Approve tool".to_string()),
            step_type: "WaitForSignal".to_string(),
            attempt: 1,
            status: "failed".to_string(),
            started_at: now + chrono::Duration::seconds(2),
            completed_at: Some(now + chrono::Duration::seconds(3)),
            duration_ms: Some(500),
            waited_ms_before: None,
            manual: true,
            error: Some("retry turn 1".to_string()),
        }];

        let mut steps = assemble_run_steps_over(
            InstanceStatus::Suspended,
            Some(now + chrono::Duration::seconds(3)),
            Some(2),
            ordered,
            summaries,
            archived_attempts,
            &HashMap::new(),
            None,
            &[],
            true,
        );
        let decisions = vec![
            RunStepDecision {
                request_id: "turns~0.approve_w".to_string(),
                step_id: "approve".to_string(),
                status: "answered".to_string(),
                answered_by: Some("u1".to_string()),
                answered_by_name: Some("Alice".to_string()),
                note: Some("Turn 0 approved".to_string()),
                accepted_at: Some(now + chrono::Duration::seconds(2)),
                value: Some(json!({"ok": true})),
            },
            RunStepDecision {
                request_id: "turns~1.approve_w".to_string(),
                step_id: "approve".to_string(),
                status: "open".to_string(),
                answered_by: None,
                answered_by_name: None,
                note: None,
                accepted_at: None,
                value: None,
            },
        ];
        attach_step_decisions(&mut steps, &decisions);

        assert_eq!(steps.len(), 3);
        // Turn 0 has only its 1 current attempt and its answered decision.
        assert_eq!(steps[1]["scopeId"], "turns~0");
        assert_eq!(steps[1]["attempts"].as_array().map(Vec::len), Some(1));
        assert_eq!(steps[1]["decision"]["status"], "answered");
        assert_eq!(steps[1]["decision"]["note"], "Turn 0 approved");

        // Turn 1 has its archived attempt + current attempt, and its open decision.
        assert_eq!(steps[2]["scopeId"], "turns~1");
        assert_eq!(steps[2]["attempts"].as_array().map(Vec::len), Some(2));
        assert_eq!(steps[2]["attempts"][0]["manual"], true);
        assert_eq!(steps[2]["decision"]["status"], "open");
        assert_eq!(steps[2]["decision"]["requestId"], "turns~1.approve_w");
    }

    #[test]
    fn empty_ordered_emits_all_runtime_summaries_including_scoped_rows_enriched() {
        let now = Utc::now();
        let summaries = vec![
            crate::runtime_types::StepSummary {
                step_id: "turns".to_string(),
                step_name: Some("Turns".to_string()),
                step_type: "While".to_string(),
                scope_id: None,
                parent_scope_id: None,
                status: StepStatus::Completed,
                started_at: now,
                completed_at: Some(now),
                duration_ms: Some(10),
                inputs: None,
                outputs: None,
                error: None,
                launched_at_ms: None,
                settled_at_ms: None,
            },
            crate::runtime_types::StepSummary {
                step_id: "tool".to_string(),
                step_name: Some("Tool".to_string()),
                step_type: "Agent".to_string(),
                scope_id: Some("turns~0.dispatch~1".to_string()),
                parent_scope_id: None,
                status: StepStatus::Completed,
                started_at: now + chrono::Duration::seconds(1),
                completed_at: Some(now + chrono::Duration::seconds(2)),
                duration_ms: Some(1000),
                inputs: Some(json!({"connectionId": "conn_1"})),
                outputs: Some(json!({"ok": true})),
                error: None,
                launched_at_ms: Some(100),
                settled_at_ms: Some(200),
            },
        ];
        let conn_titles = HashMap::from([("conn_1".to_string(), "Conn One".to_string())]);
        let steps = assemble_run_steps_over(
            InstanceStatus::Completed,
            None,
            None,
            vec![],
            summaries,
            vec![],
            &conn_titles,
            None,
            &[],
            true,
        );
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[1]["stepId"], "tool");
        assert_eq!(steps[1]["scopeId"], "turns~0.dispatch~1");
        assert_eq!(steps[1]["parentScopeId"], "turns~0");
        assert_eq!(steps[1]["iterationIndex"], 1);
        assert_eq!(steps[1]["launchedAtMs"], 100);
        assert_eq!(steps[1]["settledAtMs"], 200);
        assert_eq!(
            steps[1]["connection"],
            json!({"id": "conn_1", "title": "Conn One"})
        );
    }
}

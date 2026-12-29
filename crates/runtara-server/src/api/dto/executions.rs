/// Execution-related DTOs for listing all executions
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

/// Query parameters for listing all executions
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListAllExecutionsQuery {
    /// View mode: omit for legacy `WorkflowInstanceDto` page, or `"summary"` for `RunSummary` page.
    pub view: Option<String>,
    /// Optional root/ancestor space scope (`SpaceService`).
    #[serde(rename = "spaceId")]
    pub space_id: Option<String>,
    /// Optional dimension branch cut within the space scope.
    pub cut: Option<String>,
    /// Display status bucket filter when `view=summary`:
    /// `all` (default), `failed`, `turned_away`, `suspended`, `running`, `completed`, `cancelled`.
    pub show: Option<String>,
    /// Time range preset (`today`, `yesterday`, `7d`, `custom`; defaults to `today` when `view=summary`).
    pub range: Option<String>,
    /// Case-insensitive literal substring search across execution labels and metadata.
    pub search: Option<String>,
    /// Exact execution label (duplicates are returned).
    #[serde(rename = "runLabel")]
    pub run_label: Option<String>,
    /// Only the children of this run: the executions its `control:start`
    /// steps started.
    #[serde(default, rename = "parentInstanceId")]
    pub parent_instance_id: Option<String>,
    /// Only the runs this space's workflows handed to another space: runs
    /// started by a run of one of its workflows whose own workflow is in a
    /// different space from that parent's (a sub-space counts). Only runs that
    /// launched; it is the space rollup's `handoffsToday` when given its
    /// `handoffsSince` as `createdFrom`. Combine with `workflowId` for one of
    /// its `handsWorkTo` rows.
    #[serde(default, rename = "handoffFromSpaceId")]
    pub handoff_from_space_id: Option<String>,
    /// A dimension branch cut within `handoffFromSpaceId`, as the rollup's.
    #[serde(default, rename = "handoffCut")]
    pub handoff_cut: Option<String>,
    /// Page number (0-based, default: 0)
    #[serde(default)]
    pub page: Option<i32>,

    /// Page size (default: 20, max: 100)
    #[serde(default)]
    pub size: Option<i32>,

    /// Filter by workflow ID
    #[serde(rename = "workflowId")]
    pub workflow_id: Option<String>,

    /// Filter by status. Comma-separated, lowercase; an execution matches if it
    /// holds any one of them (queued, compiling, running, suspended, completed,
    /// failed, timeout, cancelled).
    pub status: Option<String>,

    /// Filter by created date - from (inclusive, ISO 8601)
    #[serde(rename = "createdFrom")]
    pub created_from: Option<DateTime<Utc>>,

    /// Filter by created date - to (inclusive, ISO 8601)
    #[serde(rename = "createdTo")]
    pub created_to: Option<DateTime<Utc>>,

    /// Filter by completed date - from (inclusive, ISO 8601)
    #[serde(rename = "completedFrom")]
    pub completed_from: Option<DateTime<Utc>>,

    /// Filter by completed date - to (inclusive, ISO 8601)
    #[serde(rename = "completedTo")]
    pub completed_to: Option<DateTime<Utc>>,

    /// Sort by field (default: completedAt). Options: createdAt, completedAt, status, workflowId
    #[serde(rename = "sortBy")]
    pub sort_by: Option<String>,

    /// Sort order (default: desc). Options: asc, desc
    #[serde(rename = "sortOrder")]
    pub sort_order: Option<String>,
}

/// A filter on a run's published state (what its SetState steps wrote).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StateFilterDto {
    /// A top-level state field.
    pub field: String,
    /// `eq`, `ne`, `in`, `lt`, `lte`, `gt`, `gte` or `exists`.
    pub op: String,
    /// A JSON string, number or boolean; an array of them for `in`; `true` or
    /// `false` for `exists` (default `true`). A date-time string compares in
    /// UTC. There is no `now`: pass the time you mean.
    #[serde(default)]
    #[schema(value_type = Object)]
    pub value: serde_json::Value,
}

/// Body of `POST /api/runtime/executions/query`: the listing filters of
/// `GET /api/runtime/executions`, plus filters on published state. Returns
/// executions, optionally projecting selected state fields.
#[derive(Debug, Default, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QueryExecutionsRequest {
    #[serde(default)]
    pub space_id: Option<String>,
    #[serde(default)]
    pub cut: Option<String>,
    pub search: Option<String>,
    pub run_label: Option<String>,
    pub parent_instance_id: Option<String>,
    /// Only the runs this space's workflows handed to another space, as for
    /// the GET listing.
    #[serde(default)]
    pub handoff_from_space_id: Option<String>,
    /// A dimension branch cut within `handoffFromSpaceId`.
    #[serde(default)]
    pub handoff_cut: Option<String>,
    /// Page number (0-based, default 0).
    pub page: Option<i32>,
    /// Page size (default 20, max 100).
    pub size: Option<i32>,
    pub workflow_id: Option<String>,
    /// Comma-separated statuses, as for the GET listing.
    pub status: Option<String>,
    pub created_from: Option<DateTime<Utc>>,
    pub created_to: Option<DateTime<Utc>>,
    pub completed_from: Option<DateTime<Utc>>,
    pub completed_to: Option<DateTime<Utc>>,
    pub sort_by: Option<String>,
    pub sort_order: Option<String>,
    /// All must hold; a run without the field does not match. At most 16.
    #[serde(default)]
    pub state: Vec<StateFilterDto>,
    /// Explicit top-level state projection (maximum 32); omitted returns no state.
    #[serde(default)]
    pub state_fields: Vec<String>,
    /// Optional typed state ordering, with missing values last.
    pub state_sort: Option<StateSortDto>,
}

impl QueryExecutionsRequest {
    /// The listing part, as the GET query.
    pub fn listing(&self) -> ListAllExecutionsQuery {
        ListAllExecutionsQuery {
            space_id: self.space_id.clone(),
            cut: self.cut.clone(),
            search: self.search.clone(),
            run_label: self.run_label.clone(),
            parent_instance_id: self.parent_instance_id.clone(),
            handoff_from_space_id: self.handoff_from_space_id.clone(),
            handoff_cut: self.handoff_cut.clone(),
            page: self.page,
            size: self.size,
            workflow_id: self.workflow_id.clone(),
            status: self.status.clone(),
            created_from: self.created_from,
            created_to: self.created_to,
            completed_from: self.completed_from,
            completed_to: self.completed_to,
            sort_by: self.sort_by.clone(),
            sort_order: self.sort_order.clone(),
            ..Default::default()
        }
    }
}

/// A run's display status: the engine's status (`running`, `suspended`, `completed`,
/// `failed`, `cancelled`), with `paused`, `retrying` and `sample` telling apart runs
/// the engine counts as one of those.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Paused,
    Suspended,
    Failed,
    Completed,
    Cancelled,
    Retrying,
    Sample,
}

impl RunStatus {
    /// All 8 `RunStatus` keys required in `ExecutionSummary.byDisplayStatus`.
    pub const ALL_KEYS: [&'static str; 8] = [
        "running",
        "paused",
        "suspended",
        "failed",
        "completed",
        "cancelled",
        "retrying",
        "sample",
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Suspended => "suspended",
            Self::Failed => "failed",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Retrying => "retrying",
            Self::Sample => "sample",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Failed | Self::Completed | Self::Cancelled | Self::Sample
        )
    }

    pub fn empty_display_counts() -> std::collections::BTreeMap<String, i64> {
        Self::ALL_KEYS
            .into_iter()
            .map(|k| (k.to_string(), 0))
            .collect()
    }
}

/// Compact run summary row returned by `GET /api/runtime/executions?view=summary` and `GET /api/runtime/search`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunSummary {
    pub id: String,
    pub workflow_id: String,
    pub workflow_name: String,
    pub space_id: Option<String>,
    pub space_path: String,
    pub started_by: String,
    /// The person who asked for the run (their subject), when one did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_by_user: Option<String>,
    pub started_at: DateTime<Utc>,
    pub duration_ms: Option<i64>,
    pub status: RunStatus,
    pub status_text: Option<String>,
    pub decision_id: Option<String>,
    pub run_label: Option<String>,
    /// Why a terminal run ended (e.g. `label_refused` when turned away for its run label).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub termination_type: Option<crate::types::TerminationType>,
}

/// Global search response for `GET /api/runtime/search?q=`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SearchResponse {
    pub spaces: Vec<crate::api::dto::spaces::Space>,
    pub workflows: Vec<crate::api::dto::spaces::WorkflowSummary>,
    #[serde(default)]
    pub connections: Vec<crate::api::dto::spaces::ConnectionSummary>,
    pub runs: Vec<RunSummary>,
}

/// Response for listing all executions
#[derive(Debug, Serialize, ToSchema)]
pub struct ListAllExecutionsResponse {
    pub success: bool,
    pub data: super::workflows::PageWorkflowInstanceHistoryDto,
}

/// Filter parameters passed to repository
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ExecutionFilters {
    pub search: Option<String>,
    pub run_label: Option<String>,
    /// Only the children of this run (`control:start`).
    pub parent_instance_id: Option<String>,
    pub workflow_id: Option<String>,
    pub statuses: Option<Vec<String>>,
    pub created_from: Option<DateTime<Utc>>,
    pub created_to: Option<DateTime<Utc>>,
    pub completed_from: Option<DateTime<Utc>>,
    pub completed_to: Option<DateTime<Utc>>,
    pub sort_by: String,
    pub sort_order: String,
    /// Published-state filters, validated and canonical.
    pub state_filters: Vec<runtara_environment::state_filter::StateFilter>,
    pub state_fields: Vec<String>,
    pub state_sort: Option<runtara_environment::operations::StateSort>,
    /// Optional 7-way display status filter (`running`, `paused`, `suspended`, `failed`, `completed`, `cancelled`, `retrying`).
    #[serde(default)]
    pub display_statuses: Option<Vec<String>>,
    /// Optional workflow IDs allowed by `spaceId` / `cut` scoping. `Some(vec![])` matches zero executions.
    #[serde(default)]
    pub workflow_ids: Option<Vec<String>>,
    /// Exclude failed admission requests with `terminal_reason = "label_refused"` (summary view `show=failed`).
    #[serde(default)]
    pub exclude_label_refused: bool,
    /// Return only admission requests refused for their run label (`show=turned_away`).
    #[serde(default)]
    pub only_label_refused: bool,
    /// Optional exact instance ID match (for global search).
    #[serde(default)]
    pub exact_instance_id: Option<String>,
    /// Only the runs a space's workflows handed to another space
    /// (`handoffFromSpaceId`, resolved against the space tree).
    #[serde(default)]
    pub handoff: Option<runtara_environment::handoff::HandoffFilter>,
}

impl Default for ExecutionFilters {
    fn default() -> Self {
        Self {
            search: None,
            run_label: None,
            parent_instance_id: None,
            workflow_id: None,
            statuses: None,
            created_from: None,
            created_to: None,
            completed_from: None,
            completed_to: None,
            sort_by: "completed_at".to_string(),
            sort_order: "DESC".to_string(),
            state_filters: Vec::new(),
            state_fields: Vec::new(),
            state_sort: None,
            display_statuses: None,
            workflow_ids: None,
            exclude_label_refused: false,
            only_label_refused: false,
            exact_instance_id: None,
            handoff: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StateSortDto {
    pub field: String,
    #[serde(default)]
    pub descending: bool,
}

impl From<&StateSortDto> for runtara_environment::operations::StateSort {
    fn from(value: &StateSortDto) -> Self {
        Self {
            field: value.field.clone(),
            descending: value.descending,
        }
    }
}

/// Non-status predicates for status totals. Counts deliberately ignore pagination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum RunRange {
    #[serde(rename = "today")]
    Today,
    #[serde(rename = "yesterday")]
    Yesterday,
    #[serde(rename = "7d")]
    SevenDays,
    #[serde(rename = "custom")]
    Custom,
}

/// Non-status predicates for status totals. Counts deliberately ignore pagination.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExecutionSummaryRequest {
    pub search: Option<String>,
    pub run_label: Option<String>,
    pub parent_instance_id: Option<String>,
    pub workflow_id: Option<String>,
    pub created_from: Option<DateTime<Utc>>,
    pub created_to: Option<DateTime<Utc>>,
    pub completed_from: Option<DateTime<Utc>>,
    pub completed_to: Option<DateTime<Utc>>,
    pub space_id: Option<String>,
    pub cut: Option<String>,
    pub range: Option<RunRange>,
    /// Only the runs this space's workflows handed to another space, as for
    /// the listing: the totals of the runs `handoffFromSpaceId` lists.
    pub handoff_from_space_id: Option<String>,
    /// A dimension branch cut within `handoffFromSpaceId`.
    pub handoff_cut: Option<String>,
}

impl ExecutionSummaryRequest {
    pub fn listing(self) -> QueryExecutionsRequest {
        QueryExecutionsRequest {
            space_id: self.space_id,
            cut: self.cut,
            search: self.search,
            run_label: self.run_label,
            parent_instance_id: self.parent_instance_id,
            workflow_id: self.workflow_id,
            created_from: self.created_from,
            created_to: self.created_to,
            completed_from: self.completed_from,
            completed_to: self.completed_to,
            handoff_from_space_id: self.handoff_from_space_id,
            handoff_cut: self.handoff_cut,
            ..Default::default()
        }
    }
}

#[derive(Debug, Serialize, ToSchema, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionSummary {
    pub total: i64,
    /// Counts by displayed status. Filter aliases (compiling/timeout) are not
    /// counted twice: their rows display as queued/failed in execution lists.
    pub counts: std::collections::BTreeMap<String, i64>,
    /// Exact 8-key UI `RunStatus` breakdown (`running`, `paused`, `suspended`,
    /// `failed`, `completed`, `cancelled`, `retrying`, `sample`).
    #[serde(default = "RunStatus::empty_display_counts")]
    #[schema(required = true)]
    pub by_display_status: std::collections::BTreeMap<String, i64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ExecutionSummaryResponse {
    pub success: bool,
    pub data: ExecutionSummary,
}

#[cfg(test)]
mod summary_tests {
    use super::*;
    #[test]
    fn summary_rejects_status_and_pagination_instead_of_silently_changing_totals() {
        for key in ["status", "page", "size", "sortBy", "unexpected"] {
            assert!(
                serde_json::from_value::<ExecutionSummaryRequest>(serde_json::json!({key: "x"}))
                    .is_err()
            );
        }
        assert!(
            serde_json::from_value::<ExecutionSummaryRequest>(
                serde_json::json!({"search":"order", "workflowId":"workflow"})
            )
            .is_ok()
        );
        let scoped: ExecutionSummaryRequest = serde_json::from_value(serde_json::json!({
            "spaceId": "sp_1",
            "cut": "sp_2",
            "range": "today"
        }))
        .expect("spaceId, cut, and range should be accepted");
        assert_eq!(scoped.space_id.as_deref(), Some("sp_1"));
        assert_eq!(scoped.cut.as_deref(), Some("sp_2"));
        assert_eq!(scoped.range, Some(RunRange::Today));
        let handoffs: ExecutionSummaryRequest = serde_json::from_value(serde_json::json!({
            "handoffFromSpaceId": "sp_1",
            "handoffCut": "sp_2"
        }))
        .expect("handoffFromSpaceId and handoffCut should be accepted");
        let listing = handoffs.listing();
        assert_eq!(listing.handoff_from_space_id.as_deref(), Some("sp_1"));
        assert_eq!(listing.handoff_cut.as_deref(), Some("sp_2"));
        for range in ["yesterday", "7d", "custom"] {
            assert!(
                serde_json::from_value::<ExecutionSummaryRequest>(
                    serde_json::json!({"range": range})
                )
                .is_ok(),
                "range {range} should parse"
            );
        }
        assert!(
            serde_json::from_value::<ExecutionSummaryRequest>(
                serde_json::json!({"range": "invalid"})
            )
            .is_err()
        );
    }
}

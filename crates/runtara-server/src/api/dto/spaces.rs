//! Spaces, Dimensions, Cuts, Rollups, Overviews, and Table Auto-Grouping DTOs (§3.2, §3.9, §4).

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::api::dto::workflows::PublishedWorkflowAgentDto;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Tone {
    Ok,
    Waiting,
    Failed,
    Running,
    Muted,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct StatusLabel {
    pub tone: Tone,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Scope {
    pub space_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cut: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Dimension {
    pub id: String,
    pub key: String,
    pub name: String,
    pub noun: String,
    pub none_label: String,
    pub position: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateDimensionRequest {
    pub key: String,
    pub name: String,
    pub noun: String,
    pub none_label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SpaceRef {
    pub id: String,
    pub name: String,
    pub slug: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Space {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub parent_id: Option<String>,
    pub dimension_id: Option<String>,
    pub path: Vec<SpaceRef>,
    pub icon: Option<String>,
    #[schema(value_type = String)]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SpacesResponse {
    pub spaces: Vec<Space>,
    pub dimensions: Vec<Dimension>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateSpaceRequest {
    pub name: String,
    pub parent_id: String,
    #[serde(default)]
    pub dimension_id: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSpaceRequest {
    /// A new name. The slug follows it.
    #[serde(default)]
    pub name: Option<String>,
    /// A new parent: the top space, or a space of the moved space's own
    /// dimension. The moved space itself and the spaces inside it are refused,
    /// and the top space itself does not move.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// One emoji; `null` or `""` clears it, absent leaves it.
    #[serde(
        default,
        deserialize_with = "crate::api::dto::onboarding::deserialize_some"
    )]
    #[schema(value_type = Option<String>)]
    pub icon: Option<Option<String>>,
}

#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct DeleteSpaceQuery {
    /// Count what would move, and change nothing.
    #[serde(default)]
    pub dry_run: bool,
}

/// What removing a space moved, or would move with `dryRun`: each item placed
/// in it now lives in `movedTo`, and a tag of it became `tagMovedTo`, or was
/// dropped when that is absent.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SpaceRemoval {
    pub space_id: String,
    pub moved_to: String,
    pub tag_moved_to: Option<String>,
    pub dry_run: bool,
    pub workflows: i64,
    pub triggers: i64,
    pub connections: i64,
    pub members: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BatchCreateSpaceItem {
    #[serde(rename = "ref")]
    pub ref_: String,
    pub name: String,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub parent_ref: Option<String>,
    pub dimension_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BatchCreateSpacesRequest {
    pub spaces: Vec<BatchCreateSpaceItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BatchCreateSpacesResponse {
    pub spaces: Vec<Space>,
    pub refs: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Handoff {
    pub to_space_id: String,
    pub to_space_name: String,
    pub workflow_id: String,
    pub workflow_name: String,
    pub count_today: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Rollup {
    pub scope: Scope,
    pub runs_today: i64,
    pub failing: i64,
    pub waiting: i64,
    pub running: i64,
    /// Runs this scope's workflows handed to another space today: runs
    /// started by a run of one of its workflows whose own workflow is in a
    /// different space from that parent's (a sub-space counts). Only runs that
    /// launched; a call of another workflow within a run is no hand-off.
    pub handoffs_today: i64,
    /// The start of the day `handoffsToday` counts, in the workspace's time
    /// zone. Pass it as `createdFrom`, with `handoffFromSpaceId` (and
    /// `handoffCut`), to list the runs counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoffs_since: Option<chrono::DateTime<chrono::Utc>>,
    pub workflows: i64,
    pub connections: i64,
    pub spaces: i64,
    pub series24h: Vec<i64>,
    pub hands_work_to: Vec<Handoff>,
    pub status: StatusLabel,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SpaceRow {
    pub space: Space,
    pub sub_space_names: Vec<String>,
    pub rollup: Rollup,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RollupResponse {
    #[serde(rename = "self")]
    pub self_: Rollup,
    pub children: Vec<SpaceRow>,
}

#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RollupQuery {
    pub cut: Option<String>,
    pub children: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct OverviewQuery {
    pub cut: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct GroupsQuery {
    pub by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct GroupRow {
    pub value: Option<Space>,
    pub label: String,
    pub note: Option<String>,
    pub rollup: Rollup,
    #[schema(no_recursion)]
    pub children: Vec<GroupRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct GroupsResponse {
    pub dimension: Dimension,
    pub rows: Vec<GroupRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AttentionItem {
    Failure {
        #[schema(value_type = String)]
        at: DateTime<Utc>,
        #[serde(rename = "runId")]
        run_id: String,
        #[serde(rename = "workflowId")]
        workflow_id: String,
        #[serde(rename = "workflowName")]
        workflow_name: String,
        #[serde(rename = "spacePath")]
        space_path: String,
        text: String,
    },
    Decision {
        #[schema(value_type = String)]
        at: DateTime<Utc>,
        #[serde(rename = "decisionId")]
        decision_id: String,
        question: String,
        #[serde(rename = "spacePath")]
        space_path: String,
        #[serde(rename = "runId", default)]
        run_id: String,
        #[serde(rename = "workflowId", default)]
        workflow_id: String,
        #[serde(rename = "workflowName", default)]
        workflow_name: String,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum StartType {
    Request,
    Schedule,
    Email,
    App,
    Workflow,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Start {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: StartType,
    pub label: String,
    pub address: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum OwnerRef {
    Person { id: String, name: String },
    Team { id: String, name: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LastRunSummary {
    pub id: String,
    #[schema(value_type = String)]
    pub at: DateTime<Utc>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowSummary {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub published_agent: Option<PublishedWorkflowAgentDto>,
    pub space_id: String,
    pub space_path: String,
    pub tags: Vec<String>,
    pub shares: Vec<String>,
    pub owner: Option<OwnerRef>,
    pub start: Option<Start>,
    pub step_count: i64,
    pub needs_connection: Option<String>,
    pub samples_received: i64,
    pub last_run: Option<LastRunSummary>,
    pub latest_failed_run_id: Option<String>,
    pub status: StatusLabel,
    pub needs_attention: bool,
    pub runs_today: i64,
    #[schema(value_type = String)]
    pub updated: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionSummary {
    pub id: String,
    pub title: String,
    pub app: String,
    pub space_id: String,
    pub space_path: String,
    pub tags: Vec<String>,
    pub shares: Vec<String>,
    pub owner: Option<OwnerRef>,
    pub used_by: i64,
    pub credentials: String,
    pub health: StatusLabel,
    pub needs_attention: bool,
    pub status: String,
    #[schema(value_type = Option<String>)]
    pub valid_until: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SpaceOverview {
    pub scope: Scope,
    pub rollup: Rollup,
    pub children: Vec<SpaceRow>,
    pub attention: Vec<AttentionItem>,
    pub workflows: Vec<WorkflowSummary>,
    pub connections: Vec<ConnectionSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionOverviewData {
    pub connection: ConnectionSummary,
    pub used_by: Vec<WorkflowSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowStepSummary {
    pub number: usize,
    pub name: String,
    pub kind_label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowOverviewData {
    pub workflow: WorkflowSummary,
    pub version: i32,
    pub steps: Vec<WorkflowStepSummary>,
    pub attention: Vec<AttentionItem>,
    pub connections: Vec<ConnectionSummary>,
    pub hands_work_to: Option<WorkflowSummary>,
    pub started_from: Vec<WorkflowSummary>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollup_scope_and_group_row_serialization_contracts() {
        let scope_no_cut = Scope {
            space_id: "sp_top".to_string(),
            cut: None,
        };
        let v = serde_json::to_value(&scope_no_cut).unwrap();
        assert_eq!(v["spaceId"], "sp_top");
        assert!(v.get("cut").is_none(), "cut must be omitted when None");

        let rollup = Rollup {
            scope: scope_no_cut,
            runs_today: 2,
            failing: 1,
            waiting: 0,
            running: 0,
            handoffs_today: 0,
            handoffs_since: None,
            workflows: 3,
            connections: 1,
            spaces: 1,
            series24h: vec![0; 24],
            hands_work_to: vec![],
            status: StatusLabel {
                tone: Tone::Failed,
                text: "1 failing".to_string(),
            },
        };

        let resp = RollupResponse {
            self_: rollup.clone(),
            children: vec![],
        };
        let rv = serde_json::to_value(&resp).unwrap();
        assert!(rv.get("self").is_some());
        assert!(rv.get("self_").is_none());

        let none_row = GroupRow {
            value: None,
            label: "No region".to_string(),
            note: None,
            rollup,
            children: vec![],
        };
        let gv = serde_json::to_value(&none_row).unwrap();
        let obj = gv.as_object().unwrap();
        assert_eq!(obj.get("value"), Some(&serde_json::Value::Null));
        assert_eq!(obj.get("note"), Some(&serde_json::Value::Null));

        let failure = AttentionItem::Failure {
            at: Utc::now(),
            run_id: "run_1".to_string(),
            workflow_id: "wf_1".to_string(),
            workflow_name: "Order Sync".to_string(),
            space_path: "Operations".to_string(),
            text: "Failed at step 2".to_string(),
        };
        let fv = serde_json::to_value(&failure).unwrap();
        assert_eq!(fv["kind"], "failure");
        assert_eq!(fv["runId"], "run_1");
        assert_eq!(fv["workflowId"], "wf_1");
        assert_eq!(fv["spacePath"], "Operations");
    }

    #[test]
    fn workflow_summary_deserializes_legacy_valkey_json_and_serializes_published_agent() {
        let now = Utc::now();
        let legacy_json = serde_json::json!({
            "id": "wf_1",
            "name": "Order Sync",
            "spaceId": "sp_top",
            "spacePath": "",
            "tags": [],
            "shares": [],
            "owner": null,
            "start": null,
            "stepCount": 2,
            "needsConnection": null,
            "samplesReceived": 0,
            "lastRun": null,
            "latestFailedRunId": null,
            "status": { "tone": "ok", "text": "Healthy" },
            "needsAttention": false,
            "runsToday": 0,
            "updated": now,
        });
        let legacy: WorkflowSummary = serde_json::from_value(legacy_json).unwrap();
        assert_eq!(legacy.slug, None);
        assert_eq!(legacy.published_agent, None);

        let mut published = legacy;
        published.slug = Some("order-sync".to_string());
        published.published_agent = Some(PublishedWorkflowAgentDto {
            slug: "order-sync".to_string(),
            version: 2,
        });
        let serialized = serde_json::to_value(&published).unwrap();
        assert_eq!(serialized["slug"], "order-sync");
        assert_eq!(
            serialized["publishedAgent"],
            serde_json::json!({ "slug": "order-sync", "version": 2 })
        );
    }
}

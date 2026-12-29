/// Triggers-related DTOs
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

// ============================================================================
// Enums
// ============================================================================

/// Trigger type for invocation triggers
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema, sqlx::Type)]
#[sqlx(type_name = "varchar", rename_all = "SCREAMING_SNAKE_CASE")]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TriggerType {
    /// Invocation triggered by an HTTP request
    Http,
    /// Invocation triggered periodically with a frequency specified by a CRON expression
    Cron,
    /// Invocation triggered by an incoming email event
    Email,
    /// Invocation triggered by an event in an external system connected via a connection
    Application,
}

// ============================================================================
// Models
// ============================================================================

/// Invocation trigger model
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, sqlx::FromRow)]
pub struct InvocationTrigger {
    /// Unique identifier for the invocation trigger (auto-generated)
    #[schema(example = "550e8400-e29b-41d4-a716-446655440000")]
    pub id: String,

    /// Tenant identifier for multi-tenancy support
    #[schema(example = "tenant-123")]
    pub tenant_id: Option<String>,

    /// Reference to the workflow to be invoked (`None` for pending start triggers).
    #[schema(example = "workflow-456")]
    pub workflow_id: Option<String>,

    /// User ID of the caller who created this trigger (for `Own`-scoped authorization).
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,

    /// Type of trigger
    #[schema(example = "CRON")]
    pub trigger_type: TriggerType,

    /// Whether the trigger is currently active
    #[schema(example = true)]
    pub active: bool,

    /// Trigger-specific configuration in JSON format
    #[schema(value_type = Option<Object>, example = json!({"expression": "0 0 * * *", "timezone": "UTC"}))]
    pub configuration: Option<Value>,

    /// Timestamp when the trigger was created
    #[schema(value_type = String, example = "2025-01-15T10:30:00Z")]
    pub created_at: DateTime<Utc>,

    /// Timestamp of the last trigger execution (system-managed)
    #[schema(value_type = Option<String>, example = "2025-01-15T12:00:00Z")]
    pub last_run: Option<DateTime<Utc>>,

    /// Timestamp when the trigger was last updated
    #[schema(value_type = String, example = "2025-01-15T10:30:00Z")]
    pub updated_at: DateTime<Utc>,

    /// Remote tenant identifier for external system triggers
    #[schema(example = "remote-tenant-789")]
    pub remote_tenant_id: Option<String>,

    /// Whether only a single instance of this trigger should run at a time
    #[schema(example = false)]
    pub single_instance: bool,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_id: Option<String>,

    #[sqlx(json)]
    #[serde(default)]
    pub tags: Vec<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_source: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_status: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<Object>)]
    pub sample_payload: Option<Value>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub received_via: Option<String>,
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion_id: Option<String>,
    /// Where a request start is sent (HTTP triggers only): an absolute URL on
    /// the API's public origin. Derived when the trigger is answered, never
    /// stored.
    #[sqlx(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
}

// ============================================================================
// Request DTOs
// ============================================================================

/// Request payload for creating a new invocation trigger
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateInvocationTriggerRequest {
    /// Reference to the workflow to be invoked
    #[schema(example = "workflow-456")]
    pub workflow_id: String,

    /// Type of trigger
    #[schema(example = "CRON")]
    pub trigger_type: TriggerType,

    /// Whether the trigger should be active upon creation
    #[schema(example = true)]
    #[serde(default = "default_active")]
    pub active: bool,

    /// Trigger-specific configuration in JSON format
    #[schema(value_type = Option<Object>, example = json!({"expression": "0 0 * * *", "timezone": "UTC"}))]
    pub configuration: Option<Value>,

    /// Remote tenant identifier for external system triggers
    #[schema(example = "remote-tenant-789")]
    pub remote_tenant_id: Option<String>,

    /// Whether only a single instance of this trigger should run at a time
    #[schema(example = false)]
    #[serde(default = "default_single_instance")]
    pub single_instance: bool,

    /// What people call the start (shown on the runs it starts)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(example = "Orders from the shop")]
    pub name: Option<String>,

    /// External app name for `APPLICATION` triggers (e.g. `"Shopify"`, `"Stripe"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(example = "Shopify")]
    pub app: Option<String>,

    /// Optional Space ID for this trigger (inherits the target workflow's Space when omitted).
    #[serde(default, alias = "spaceId", skip_serializing_if = "Option::is_none")]
    pub space_id: Option<String>,

    /// Optional secondary-dimension tag Space IDs (inherits the target workflow's tags when omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
}

/// Request payload for updating an invocation trigger
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UpdateInvocationTriggerRequest {
    /// Reference to the workflow to be invoked
    #[serde(default)]
    #[schema(example = "workflow-456")]
    pub workflow_id: Option<String>,

    /// Type of trigger
    #[serde(default)]
    #[schema(example = "CRON")]
    pub trigger_type: Option<TriggerType>,

    /// Whether the trigger is currently active
    #[serde(default)]
    #[schema(example = true)]
    pub active: Option<bool>,

    /// Trigger-specific configuration in JSON format
    #[serde(default)]
    #[schema(value_type = Option<Object>, example = json!({"expression": "0 0 * * *", "timezone": "UTC"}))]
    pub configuration: Option<Value>,

    /// Remote tenant identifier for external system triggers
    #[serde(default)]
    #[schema(example = "remote-tenant-789")]
    pub remote_tenant_id: Option<String>,

    /// Whether only a single instance of this trigger should run at a time
    #[serde(default)]
    #[schema(example = false)]
    pub single_instance: Option<bool>,

    #[serde(default)]
    pub name: Option<String>,

    /// External app name for `APPLICATION` triggers (e.g. `"Shopify"`, `"Stripe"`).
    #[serde(default)]
    #[schema(example = "Shopify")]
    pub app: Option<String>,

    /// Optional Space ID to move this trigger to.
    #[serde(default, alias = "spaceId")]
    pub space_id: Option<String>,

    /// Optional replacement set of secondary-dimension tag Space IDs.
    #[serde(default)]
    pub tags: Option<Vec<String>>,
}

/// R2/R3 request to issue a pending start before a workflow exists (`POST /api/runtime/triggers`).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IssueStartRequest {
    #[serde(default)]
    pub space_id: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    pub source: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub suggestion_id: Option<String>,
}

/// R2/R3 pending start response (`POST/GET /api/runtime/triggers/{id}`, `POST /sample`).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PendingStart {
    pub id: String,
    pub space_id: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub source: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion_id: Option<String>,
    pub status: String,
    #[schema(value_type = Option<Object>)]
    pub payload: Option<Value>,
    pub received_via: Option<String>,
    pub heading: String,
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_action: Option<String>,
    pub waiting_line: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secondary_action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<Object>)]
    pub configuration: Option<Value>,
    #[schema(value_type = String)]
    pub created_at: DateTime<Utc>,
    #[schema(value_type = String)]
    pub updated_at: DateTime<Utc>,
}

/// Request payload for `POST /api/runtime/triggers`: creates either a
/// workflow-bound invocation trigger or a pending start trigger before a
/// workflow exists.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(untagged)]
pub enum CreateInvocationTriggerBody {
    Trigger(CreateInvocationTriggerRequest),
    Start(IssueStartRequest),
}

/// Response payload inside `ApiResponse` for `POST /api/runtime/triggers`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
pub enum CreateInvocationTriggerResult {
    Trigger(InvocationTrigger),
    Start(PendingStart),
}

/// Request body for `POST /api/runtime/triggers/{id}/workflow`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateWorkflowFromTriggerRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub open: bool,
    #[serde(default)]
    pub suggestion_id: Option<String>,
}

/// Response data for `POST /api/runtime/triggers/{id}/workflow`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowFromTriggerResponse {
    pub workflow: crate::api::dto::spaces::WorkflowSummary,
    pub run_id: String,
    pub editor_url: String,
}

// ============================================================================
// Helper Functions
// ============================================================================

fn default_active() -> bool {
    true
}

fn default_single_instance() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_start_serializes_null_payload_and_received_via() {
        let now = Utc::now();
        let start = PendingStart {
            id: "trig-1".to_string(),
            space_id: "sp-1".to_string(),
            tags: vec![],
            source: "request".to_string(),
            name: "Orders".to_string(),
            app: None,
            suggestion_id: None,
            status: "listening".to_string(),
            payload: None,
            received_via: None,
            heading: "Here is its address.".to_string(),
            value: "https://example.com/hook".to_string(),
            value_action: Some("copy".to_string()),
            waiting_line: "Listening".to_string(),
            secondary_action: Some("Send a sample instead".to_string()),
            configuration: None,
            created_at: now,
            updated_at: now,
        };
        let val = serde_json::to_value(start).unwrap();
        let obj = val.as_object().unwrap();
        assert_eq!(obj.get("payload"), Some(&Value::Null));
        assert_eq!(obj.get("receivedVia"), Some(&Value::Null));
        assert!(!obj.contains_key("configuration"));

        let sched = PendingStart {
            id: "trig-2".to_string(),
            space_id: "sp-1".to_string(),
            tags: vec![],
            source: "schedule".to_string(),
            name: "Nightly".to_string(),
            app: None,
            suggestion_id: None,
            status: "listening".to_string(),
            payload: None,
            received_via: None,
            heading: "Runs on a schedule".to_string(),
            value: "Every day at 09:00 UTC".to_string(),
            value_action: Some("edit".to_string()),
            waiting_line: "Send a sample".to_string(),
            secondary_action: Some("Send sample".to_string()),
            configuration: Some(serde_json::json!({
                "expression": "0 9 * * *",
                "timezone": "UTC",
            })),
            created_at: now,
            updated_at: now,
        };
        let sched_val = serde_json::to_value(sched).unwrap();
        assert_eq!(sched_val["configuration"]["expression"], "0 9 * * *");
        assert_eq!(sched_val["configuration"]["timezone"], "UTC");
    }

    #[test]
    fn update_invocation_trigger_request_deserializes_optional_app() {
        let with_app: UpdateInvocationTriggerRequest = serde_json::from_value(serde_json::json!({
            "app": "Shopify",
            "name": "Orders",
        }))
        .unwrap();
        assert_eq!(with_app.app.as_deref(), Some("Shopify"));
        assert_eq!(with_app.name.as_deref(), Some("Orders"));

        let without_app: UpdateInvocationTriggerRequest =
            serde_json::from_value(serde_json::json!({ "active": false })).unwrap();
        assert_eq!(without_app.app, None);
    }
}

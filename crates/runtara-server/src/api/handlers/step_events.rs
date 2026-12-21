use crate::engine::Engine;
use crate::runtime_types::{EventSortOrder, ListEventsOptions};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::api::services::workflow_runtime::{SubmitWorkflowActionRequest, WorkflowRuntimeError};

/// Query parameters for step events endpoint
#[derive(Debug, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
pub struct StepEventsQuery {
    /// Filter by event type (e.g., "custom", "started", "completed")
    pub event_type: Option<String>,
    /// Filter by subtype (e.g., "step_debug_start", "step_debug_end", "workflow_log")
    pub subtype: Option<String>,
    /// Limit number of results (default: 100, max: 1000)
    pub limit: Option<u32>,
    /// Pagination offset
    pub offset: Option<u32>,
    /// Filter events created after this timestamp (ISO 8601 format)
    pub created_after: Option<DateTime<Utc>>,
    /// Filter events created before this timestamp (ISO 8601 format)
    pub created_before: Option<DateTime<Utc>>,
    /// Full-text search in event payload JSON
    pub payload_contains: Option<String>,
    /// Filter events by scope ID (for hierarchical step events in Split/While/EmbedWorkflow)
    pub scope_id: Option<String>,
    /// Filter events by parent scope ID (use "null" for root-level events)
    pub parent_scope_id: Option<String>,
    /// When true, only return events from root scopes (no parent scope)
    pub root_scopes_only: Option<bool>,
    /// Sort order for results: "asc" (oldest first) or "desc" (newest first, default)
    pub sort_order: Option<String>,
}

/// Response wrapper for step events with total count
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct StepEventsResponse {
    pub success: bool,
    pub message: String,
    pub data: StepEventsResponseData,
}

/// Step events response data with pagination info
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct StepEventsResponseData {
    pub workflow_id: String,
    pub instance_id: String,
    pub events: Vec<StepEventResponse>,
    pub count: usize,
    pub total_count: u32,
    pub limit: u32,
    pub offset: u32,
}

/// Individual step event in the response
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct StepEventResponse {
    /// Event ID from the database
    pub id: i64,
    /// Event type (e.g., "custom")
    pub event_type: String,
    /// Event subtype (e.g., "step_debug_start", "step_debug_end")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
    /// Associated checkpoint ID if any
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<String>,
    /// Event payload (parsed JSON)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    /// When the event was created
    pub created_at: DateTime<Utc>,
}

/// Handler to get step events for a workflow execution
///
/// GET /api/runtime/workflows/{workflow_id}/instances/{instance_id}/step-events
///
/// Retrieves debug step events from runtara-environment. Every run reports
/// its steps.
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/{workflowId}/instances/{instanceId}/step-events",
    params(
        ("workflowId" = String, Path, description = "Workflow identifier"),
        ("instanceId" = String, Path, description = "Instance identifier (UUID)"),
        StepEventsQuery
    ),
    responses(
        (status = 200, description = "Step events retrieved successfully", body = StepEventsResponse),
        (status = 400, description = "Invalid instance ID format", body = Value),
        (status = 404, description = "Instance not found", body = Value),
        (status = 503, description = "Runtime client not configured", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
pub async fn get_step_events(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    Path((workflow_id, instance_id)): Path<(String, String)>,
    Query(query): Query<StepEventsQuery>,
    State(engine): State<Arc<dyn Engine>>,
) -> (StatusCode, Json<Value>) {
    // Parse instance UUID
    let _instance_uuid = match Uuid::parse_str(&instance_id) {
        Ok(uuid) => uuid,
        Err(_) => {
            let error_response = json!({
                "success": false,
                "error": "invalid_request",
                "code": "invalid_request",
                "message": "Invalid instance ID format",
                "data": Value::Null
            });
            return (StatusCode::BAD_REQUEST, Json(error_response));
        }
    };

    if !engine.available() {
        let error_response = json!({
            "success": false,
            "error": "service_unavailable",
            "code": "service_unavailable",
            "message": "Runtime client not configured - step events are not available",
            "data": Value::Null
        });
        return (StatusCode::SERVICE_UNAVAILABLE, Json(error_response));
    }

    // Build list events options from query params
    let limit = query.limit.map(|l| l.min(1000)).unwrap_or(100);
    let offset = query.offset.unwrap_or(0);

    let mut options = ListEventsOptions::new()
        .with_limit(limit)
        .with_offset(offset);

    if let Some(event_type) = &query.event_type {
        options = options.with_event_type(event_type);
    }

    if let Some(subtype) = &query.subtype {
        options = options.with_subtype(subtype);
    }

    if let Some(created_after) = query.created_after {
        options = options.with_created_after(created_after);
    }

    if let Some(created_before) = query.created_before {
        options = options.with_created_before(created_before);
    }

    if let Some(payload_contains) = &query.payload_contains {
        options = options.with_payload_contains(payload_contains);
    }

    // Scope-based hierarchy filters
    if let Some(scope_id) = &query.scope_id {
        options = options.with_scope_id(scope_id);
    }

    if let Some(parent_scope_id) = &query.parent_scope_id {
        // "null" string means filter for root-level events (no parent)
        // For that case, use root_scopes_only instead
        if parent_scope_id != "null" {
            options = options.with_parent_scope_id(parent_scope_id);
        } else {
            options = options.with_root_scopes_only();
        }
    }

    if query.root_scopes_only == Some(true) {
        options = options.with_root_scopes_only();
    }

    // Parse sort order: "asc" for oldest first, "desc" (default) for newest first
    if let Some(sort_order_str) = &query.sort_order {
        let sort_order = match sort_order_str.to_lowercase().as_str() {
            "asc" => EventSortOrder::Asc,
            "desc" => EventSortOrder::Desc,
            _ => EventSortOrder::Desc, // Default to desc for invalid values
        };
        options = options.with_sort_order(sort_order);
    }

    // Fetch events from runtara-environment
    match engine
        .list_events(&tenant_id, &instance_id, Some(options))
        .await
    {
        Ok(result) => {
            // Convert EventSummary to StepEventResponse
            let events: Vec<StepEventResponse> = result
                .events
                .into_iter()
                .map(|event| StepEventResponse {
                    id: event.id,
                    event_type: event.event_type,
                    subtype: event.subtype,
                    checkpoint_id: event.checkpoint_id,
                    payload: event.payload,
                    created_at: event.created_at,
                })
                .collect();

            let count = events.len();

            let response = json!({
                "success": true,
                "message": "Step events retrieved successfully",
                "data": {
                    "workflowId": workflow_id,
                    "instanceId": instance_id,
                    "events": events,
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

            // Check for instance not found error
            if error_message.contains("not found") {
                // Queued, or refused before it launched: no events yet.
                if let Some(run) = crate::api::handlers::common::run_not_launched(
                    engine.as_ref(),
                    &tenant_id,
                    &workflow_id,
                    &instance_id,
                )
                .await
                {
                    return (
                        StatusCode::OK,
                        Json(json!({
                            "success": true,
                            "message": "The run has not started yet",
                            "data": {
                                "workflowId": workflow_id,
                                "instanceId": instance_id,
                                "status": run.status,
                                "events": [],
                                "count": 0,
                                "totalCount": 0,
                                "limit": limit,
                                "offset": offset,
                            }
                        })),
                    );
                }
                let error_response = json!({
                    "success": false,
                    "error": "not_found",
                    "code": "not_found",
                    "message": format!("Instance not found: {}", instance_id),
                    "data": Value::Null
                });
                return (StatusCode::NOT_FOUND, Json(error_response));
            }

            let error_response = json!({
                "success": false,
                "error": "internal_error",
                "code": "internal_error",
                "message": format!("Failed to retrieve step events: {}", error_message),
                "data": Value::Null
            });
            (StatusCode::INTERNAL_SERVER_ERROR, Json(error_response))
        }
    }
}

/// Scope ancestor information in the response
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScopeAncestorResponse {
    /// The scope ID
    pub scope_id: String,
    /// Parent scope ID (null for root scopes)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_scope_id: Option<String>,
    /// Step ID that created this scope
    pub step_id: String,
    /// Human-readable step name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_name: Option<String>,
    /// Step type (e.g., "Split", "While", "EmbedWorkflow")
    pub step_type: String,
    /// Iteration index for Split/While steps
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index: Option<u32>,
    /// When this scope was entered
    pub created_at: DateTime<Utc>,
}

/// Response wrapper for scope ancestors (used for OpenAPI documentation)
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScopeAncestorsResponse {
    pub success: bool,
    pub message: String,
    pub data: ScopeAncestorsResponseData,
}

/// Scope ancestors response data (used for OpenAPI documentation)
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScopeAncestorsResponseData {
    pub instance_id: String,
    pub scope_id: String,
    /// Ancestors ordered from immediate parent to root
    pub ancestors: Vec<ScopeAncestorResponse>,
}

/// Handler to get ancestor scopes for a given scope ID
///
/// GET /api/runtime/workflows/{workflow_id}/instances/{instance_id}/scopes/{scope_id}/ancestors
///
/// Returns the chain of parent scopes from the given scope up to the root,
/// useful for reconstructing the call stack in hierarchical step execution
/// (Split/While/EmbedWorkflow).
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/{workflowId}/instances/{instanceId}/scopes/{scopeId}/ancestors",
    params(
        ("workflowId" = String, Path, description = "Workflow identifier"),
        ("instanceId" = String, Path, description = "Instance identifier (UUID)"),
        ("scopeId" = String, Path, description = "Scope identifier to get ancestors for")
    ),
    responses(
        (status = 200, description = "Scope ancestors retrieved successfully", body = ScopeAncestorsResponse),
        (status = 400, description = "Invalid instance ID format", body = Value),
        (status = 404, description = "Instance or scope not found", body = Value),
        (status = 503, description = "Runtime client not configured", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
pub async fn get_scope_ancestors(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    Path((_workflow_id, instance_id, scope_id)): Path<(String, String, String)>,
    State(engine): State<Arc<dyn Engine>>,
) -> (StatusCode, Json<Value>) {
    // Parse instance UUID
    let _instance_uuid = match Uuid::parse_str(&instance_id) {
        Ok(uuid) => uuid,
        Err(_) => {
            let error_response = json!({
                "success": false,
                "error": "invalid_request",
                "code": "invalid_request",
                "message": "Invalid instance ID format",
                "data": Value::Null
            });
            return (StatusCode::BAD_REQUEST, Json(error_response));
        }
    };

    if !engine.available() {
        let error_response = json!({
            "success": false,
            "error": "service_unavailable",
            "code": "service_unavailable",
            "message": "Runtime client not configured - scope ancestors are not available",
            "data": Value::Null
        });
        return (StatusCode::SERVICE_UNAVAILABLE, Json(error_response));
    }

    // Fetch scope ancestors from runtara-environment
    match engine
        .get_scope_ancestors(&tenant_id, &instance_id, &scope_id)
        .await
    {
        Ok(scope_infos) => {
            // Convert SDK ScopeInfo to response format
            let ancestors: Vec<ScopeAncestorResponse> = scope_infos
                .into_iter()
                .map(|info| ScopeAncestorResponse {
                    scope_id: info.scope_id,
                    parent_scope_id: info.parent_scope_id,
                    step_id: info.step_id,
                    step_name: info.step_name,
                    step_type: info.step_type,
                    index: info.index,
                    created_at: info.created_at,
                })
                .collect();

            let response = json!({
                "success": true,
                "message": "Scope ancestors retrieved successfully",
                "data": {
                    "instanceId": instance_id,
                    "scopeId": scope_id,
                    "ancestors": ancestors
                }
            });

            (StatusCode::OK, Json(response))
        }
        Err(e) => {
            let error_message = e.to_string();

            // Check for not found errors
            if error_message.contains("not found") {
                let error_response = json!({
                    "success": false,
                    "error": "not_found",
                    "code": "not_found",
                    "message": format!("Instance or scope not found: {}/{}", instance_id, scope_id),
                    "data": Value::Null
                });
                return (StatusCode::NOT_FOUND, Json(error_response));
            }

            let error_response = json!({
                "success": false,
                "error": "internal_error",
                "code": "internal_error",
                "message": format!("Failed to retrieve scope ancestors: {}", error_message),
                "data": Value::Null
            });
            (StatusCode::INTERNAL_SERVER_ERROR, Json(error_response))
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowActionsQuery {
    pub page: Option<i32>,
    pub size: Option<i32>,
}

/// Get authoritative pending requests, including suspended waits.
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/{workflowId}/instances/{instanceId}/pending-input",
    params(
        ("workflowId" = String, Path, description = "Workflow ID"),
        ("instanceId" = String, Path, description = "Instance/execution ID"),
    ),
    responses(
        (status = 200, description = "Pending input requests", body = crate::api::dto::common::ApiResponse<crate::api::services::pending_inputs::PendingInputPage>),
        (status = 404, description = "Instance not found"),
        (status = 503, description = "Runtime client not configured"),
    ),
    tag = "step-events"
)]
pub async fn get_pending_input(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    Path((workflow_id, instance_id)): Path<(String, String)>,
    State(engine): State<Arc<dyn Engine>>,
) -> (StatusCode, Json<Value>) {
    if !engine.available() {
        return workflow_runtime_error_response(WorkflowRuntimeError::RuntimeUnavailable);
    }
    if let Err(error) = engine
        .authorize_execution(&workflow_id, &instance_id, &tenant_id)
        .await
    {
        // Queued, or refused before it launched: nothing waits for input yet.
        if crate::api::handlers::common::is_not_found(&error)
            && crate::api::handlers::common::run_not_launched(
                engine.as_ref(),
                &tenant_id,
                &workflow_id,
                &instance_id,
            )
            .await
            .is_some()
        {
            return (
                StatusCode::OK,
                Json(
                    json!({"success":true,"message":"Pending inputs retrieved","data":
                    crate::api::services::pending_inputs::PendingInputPage { instance_id: instance_id.clone(), pending_inputs: Vec::new(), count: 0 }}),
                ),
            );
        }
        return workflow_runtime_error_response(
            crate::api::services::workflow_runtime::map_execution_error(error),
        );
    }
    match engine.pending_input_page(&tenant_id, &instance_id).await {
        Ok(page) => (
            StatusCode::OK,
            Json(json!({"success":true,"message":"Pending inputs retrieved","data":page})),
        ),
        Err(error) => workflow_runtime_error_response(error.into()),
    }
}

#[utoipa::path(
    get,
    path = "/api/runtime/workflows/{workflowId}/actions",
    params(
        ("workflowId" = String, Path, description = "Workflow ID"),
        WorkflowActionsQuery,
    ),
    responses(
        (status = 200, description = "Open workflow actions", body = crate::api::dto::common::ApiResponse<crate::api::services::workflow_runtime::WorkflowRuntimeActionPage>),
        (status = 503, description = "Runtime client not configured"),
    ),
    tag = "actions"
)]
pub async fn list_workflow_open_actions(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    Path(workflow_id): Path<String>,
    Query(query): Query<WorkflowActionsQuery>,
) -> (StatusCode, Json<Value>) {
    if !engine.available() {
        return workflow_runtime_error_response(WorkflowRuntimeError::RuntimeUnavailable);
    }

    match engine
        .list_workflow_actions(&tenant_id, &workflow_id, query.page, query.size)
        .await
    {
        Ok(page) => (
            StatusCode::OK,
            Json(json!({
                "success": true,
                "message": "Workflow actions retrieved",
                "data": page,
            })),
        ),
        Err(error) => workflow_runtime_error_response(error),
    }
}

#[utoipa::path(
    get,
    path = "/api/runtime/workflows/{workflowId}/instances/{instanceId}/actions",
    params(
        ("workflowId" = String, Path, description = "Workflow ID"),
        ("instanceId" = String, Path, description = "Instance/execution ID"),
    ),
    responses(
        (status = 200, description = "Open workflow instance actions"),
        (status = 404, description = "Instance not found"),
        (status = 503, description = "Runtime client not configured"),
    ),
    tag = "actions"
)]
pub async fn list_workflow_instance_open_actions(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    Path((workflow_id, instance_id)): Path<(String, String)>,
) -> (StatusCode, Json<Value>) {
    if !engine.available() {
        return workflow_runtime_error_response(WorkflowRuntimeError::RuntimeUnavailable);
    }

    if let Err(error) = engine
        .authorize_execution(&workflow_id, &instance_id, &tenant_id)
        .await
    {
        // Queued, or refused before it launched: no action is open yet.
        if crate::api::handlers::common::is_not_found(&error)
            && crate::api::handlers::common::run_not_launched(
                engine.as_ref(),
                &tenant_id,
                &workflow_id,
                &instance_id,
            )
            .await
            .is_some()
        {
            return (
                StatusCode::OK,
                Json(json!({
                    "success": true,
                    "message": "Workflow instance actions retrieved",
                    "data": {
                        "workflowId": workflow_id,
                        "instanceId": instance_id,
                        "actions": [],
                        "count": 0,
                    },
                })),
            );
        }
        return workflow_runtime_error_response(
            crate::api::services::workflow_runtime::map_execution_error(error),
        );
    }

    match engine
        .list_instance_actions(&tenant_id, &workflow_id, &instance_id)
        .await
    {
        Ok(actions) => {
            let count = actions.len();
            (
                StatusCode::OK,
                Json(json!({
                    "success": true,
                    "message": "Workflow instance actions retrieved",
                    "data": {
                        "workflowId": workflow_id,
                        "instanceId": instance_id,
                        "actions": actions,
                        "count": count,
                    },
                })),
            )
        }
        Err(error) => workflow_runtime_error_response(error),
    }
}

#[utoipa::path(
    post,
    path = "/api/runtime/workflows/{workflowId}/instances/{instanceId}/actions/{actionId}/submit",
    params(
        ("workflowId" = String, Path, description = "Workflow ID"),
        ("instanceId" = String, Path, description = "Instance/execution ID"),
        ("actionId" = String, Path, description = "Action ID"),
    ),
    request_body = SubmitWorkflowActionRequest,
    responses(
        (status = 200, description = "Response accepted or original receipt replayed", body = crate::api::dto::common::ApiResponse<crate::api::services::workflow_runtime::WorkflowActionReceipt>),
        (status = 400, description = "Invalid action payload", body = crate::api::services::workflow_runtime::InputSubmissionErrorResponse),
        (status = 404, description = "Instance not found", body = crate::api::services::workflow_runtime::InputSubmissionErrorResponse),
        (status = 409, description = "Action is no longer open", body = crate::api::services::workflow_runtime::InputSubmissionErrorResponse),
        (status = 503, description = "Runtime client not configured", body = crate::api::services::workflow_runtime::InputSubmissionErrorResponse),
    ),
    tag = "actions"
)]
pub async fn submit_workflow_action(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    Extension(auth): Extension<crate::auth::AuthContext>,
    State(engine): State<Arc<dyn Engine>>,
    Path((workflow_id, instance_id, action_id)): Path<(String, String, String)>,
    body: Result<Json<SubmitWorkflowActionRequest>, axum::extract::rejection::JsonRejection>,
) -> (StatusCode, Json<Value>) {
    if auth.org_id != tenant_id {
        return workflow_runtime_error_response(WorkflowRuntimeError::Managed(
            runtara_core::persistence::inputs::InputError::NotFound,
        ));
    }
    let Ok(Json(body)) = body else {
        return workflow_runtime_error_response(WorkflowRuntimeError::Managed(
            runtara_core::persistence::inputs::InputError::InvalidRequest,
        ));
    };
    if !engine.available() {
        return workflow_runtime_error_response(WorkflowRuntimeError::RuntimeUnavailable);
    }

    if body.request_id != action_id {
        return workflow_runtime_error_response(WorkflowRuntimeError::Managed(
            runtara_core::persistence::inputs::InputError::InvalidRequest,
        ));
    }
    if let Err(err) = crate::api::services::workflow_runtime::validate_note(body.note.as_deref()) {
        return workflow_runtime_error_response(err);
    }

    match engine
        .submit_workflow_action(
            &auth,
            &workflow_id,
            &instance_id,
            &body.request_id,
            &body.operation_id,
            &body.payload,
            body.note.as_deref(),
        )
        .await
    {
        Ok(action) => (
            StatusCode::OK,
            Json(json!({
                "success": true,
                "message": "Workflow action submitted successfully",
                "data": action,
            })),
        ),
        Err(error) => workflow_runtime_error_response(error),
    }
}

/// Managed response contract shared with workflow actions. No raw-signal aliases.
pub type SubmitSignalRequest = SubmitWorkflowActionRequest;

pub(crate) fn workflow_runtime_error_response(
    error: WorkflowRuntimeError,
) -> (StatusCode, Json<Value>) {
    let (status, code, message) = error.public_error();
    (
        status,
        Json(json!({"success":false,"error":code,"code":code,"message":message,"data":null})),
    )
}

/// Accept a response for an authorized managed request, or replay its receipt.
#[utoipa::path(
    post,
    path = "/api/runtime/signals/{instanceId}",
    params(
        ("instanceId" = String, Path, description = "Instance/execution ID"),
    ),
    request_body = SubmitSignalRequest,
    responses(
        (status = 200, description = "Response accepted or receipt replayed", body = crate::api::dto::common::ApiResponse<crate::api::services::workflow_runtime::WorkflowActionReceipt>),
        (status = 400, description = "Invalid request or payload", body = crate::api::services::workflow_runtime::InputSubmissionErrorResponse),
        (status = 404, description = "Request not found", body = crate::api::services::workflow_runtime::InputSubmissionErrorResponse),
        (status = 409, description = "Inactive request or operation conflict", body = crate::api::services::workflow_runtime::InputSubmissionErrorResponse),
        (status = 503, description = "Acceptance unavailable", body = crate::api::services::workflow_runtime::InputSubmissionErrorResponse),
    ),
    tag = "signals"
)]
pub async fn submit_signal(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    Extension(auth): Extension<crate::auth::AuthContext>,
    Path(instance_id): Path<String>,
    State(engine): State<Arc<dyn Engine>>,
    body: Result<Json<SubmitSignalRequest>, axum::extract::rejection::JsonRejection>,
) -> (StatusCode, Json<Value>) {
    if auth.org_id != tenant_id {
        return workflow_runtime_error_response(WorkflowRuntimeError::Managed(
            runtara_core::persistence::inputs::InputError::NotFound,
        ));
    }
    let Ok(Json(body)) = body else {
        return workflow_runtime_error_response(
            runtara_core::persistence::inputs::InputError::InvalidRequest.into(),
        );
    };
    if Uuid::parse_str(&instance_id).is_err() {
        return workflow_runtime_error_response(
            runtara_core::persistence::inputs::InputError::InvalidRequest.into(),
        );
    }
    if !engine.available() {
        return workflow_runtime_error_response(WorkflowRuntimeError::RuntimeUnavailable);
    }
    if let Err(err) = crate::api::services::workflow_runtime::validate_note(body.note.as_deref()) {
        return workflow_runtime_error_response(err);
    }
    match engine
        .submit_authenticated_input(
            &auth,
            &instance_id,
            &body.request_id,
            &body.operation_id,
            &body.payload,
            body.note.as_deref(),
        )
        .await
    {
        Ok(receipt) => (
            StatusCode::OK,
            Json(json!({"success":true,"message":"Response accepted","data":receipt})),
        ),
        Err(error) => workflow_runtime_error_response(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Body, http::Request, routing::get};
    use tower::ServiceExt;

    fn test_app(engine: Arc<dyn Engine>) -> Router {
        Router::new()
            .route(
                "/api/runtime/workflows/{workflowId}/instances/{instanceId}/step-events",
                get(get_step_events),
            )
            .route(
                "/api/runtime/workflows/{workflowId}/instances/{instanceId}/scopes/{scopeId}/ancestors",
                get(get_scope_ancestors),
            )
            .route(
                "/api/runtime/workflows/{workflowId}/instances/{instanceId}/actions",
                get(list_workflow_instance_open_actions),
            )
            .with_state(engine)
            .layer(axum::middleware::from_fn(
                |mut req: axum::extract::Request, next: axum::middleware::Next| async move {
                    req.extensions_mut().insert(crate::auth::AuthContext {
                        org_id: "tenant-1".to_string(),
                        user_id: "user-1".to_string(),
                        auth_method: crate::auth::AuthMethod::Unauthenticated,
                        role: None,
                        api_key_scope: crate::authz::ApiKeyScope::Full,
                        jti: None,
                        email: None,
                        email_verified: None,
                        name: None,
                        issuer: None,
                    });
                    next.run(req).await
                },
            ))
    }

    #[tokio::test]
    async fn error_responses_include_error_code_and_message() {
        let app = test_app(crate::engine::without_runtime());
        for (uri, expected_status, expected_code) in [
            (
                "/api/runtime/workflows/wf-1/instances/not-a-uuid/step-events",
                StatusCode::BAD_REQUEST,
                "invalid_request",
            ),
            (
                "/api/runtime/workflows/wf-1/instances/00000000-0000-0000-0000-000000000001/step-events",
                StatusCode::SERVICE_UNAVAILABLE,
                "service_unavailable",
            ),
            (
                "/api/runtime/workflows/wf-1/instances/not-a-uuid/scopes/sc-1/ancestors",
                StatusCode::BAD_REQUEST,
                "invalid_request",
            ),
            (
                "/api/runtime/workflows/wf-1/instances/00000000-0000-0000-0000-000000000001/scopes/sc-1/ancestors",
                StatusCode::SERVICE_UNAVAILABLE,
                "service_unavailable",
            ),
            (
                "/api/runtime/workflows/wf-1/instances/00000000-0000-0000-0000-000000000001/actions",
                StatusCode::SERVICE_UNAVAILABLE,
                "INPUT_UNAVAILABLE",
            ),
        ] {
            let resp = app
                .clone()
                .oneshot(Request::get(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(resp.status(), expected_status, "uri={uri}");
            let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["success"], false, "uri={uri}: {body}");
            assert_eq!(body["error"], expected_code, "uri={uri}: {body}");
            assert_eq!(body["code"], expected_code, "uri={uri}: {body}");
            assert!(
                body["message"].as_str().is_some_and(|s| !s.is_empty()),
                "uri={uri}: {body}"
            );
        }
    }
}

//! Workspace HTTP handlers (§3.1).

use std::sync::Arc;

use axum::{
    extract::{Extension, State},
    http::StatusCode,
    response::Json,
};
use serde_json::Value;
use sqlx::PgPool;

use crate::api::dto::common::{ApiResponse, ErrorResponse};
use crate::api::dto::workspace::{UpdateWorkspaceRequest, Workspace};
use crate::api::repositories::spaces::SpaceRepository;
use crate::api::services::live_events;
use crate::api::services::spaces::SpaceService;
use crate::auth::AuthContext;
use crate::middleware::tenant_auth::OrgId;
use crate::valkey::live_bus::LiveEventBus;

#[utoipa::path(
    get,
    path = "/api/runtime/workspace",
    responses(
        (status = 200, description = "Workspace details", body = ApiResponse<Workspace>),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workspace-controller",
    security(("bearer_auth" = []))
)]
pub async fn get_workspace(
    OrgId(tenant_id): OrgId,
    Extension(auth): Extension<AuthContext>,
    State(pool): State<PgPool>,
) -> (StatusCode, Json<Value>) {
    let service = SpaceService::new(SpaceRepository::new(pool));
    match service.get_workspace(&tenant_id, &auth).await {
        Ok(ws) => (
            StatusCode::OK,
            Json(serde_json::to_value(ApiResponse::success(ws)).unwrap()),
        ),
        Err(err) => err.into_http_response(),
    }
}

#[utoipa::path(
    patch,
    path = "/api/runtime/workspace",
    request_body = UpdateWorkspaceRequest,
    responses(
        (status = 200, description = "Workspace updated", body = ApiResponse<Workspace>),
        (status = 403, description = "Forbidden", body = ErrorResponse),
        (status = 422, description = "Validation error", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workspace-controller",
    security(("bearer_auth" = []))
)]
pub async fn update_workspace(
    OrgId(tenant_id): OrgId,
    Extension(auth): Extension<AuthContext>,
    State(pool): State<PgPool>,
    State(live_bus): State<Arc<LiveEventBus>>,
    Json(req): Json<UpdateWorkspaceRequest>,
) -> (StatusCode, Json<Value>) {
    let name_changed = req.name.is_some();
    let service = SpaceService::new(SpaceRepository::new(pool.clone()));
    match service.update_workspace(&tenant_id, &auth, req).await {
        Ok(ws) => {
            if name_changed {
                live_events::publish_top_space_changed(&pool, live_bus.as_ref(), &tenant_id).await;
            }
            (
                StatusCode::OK,
                Json(serde_json::to_value(ApiResponse::success(ws)).unwrap()),
            )
        }
        Err(err) => err.into_http_response(),
    }
}

//! Workspace HTTP handlers (§3.1) plus workspace limits, read-only platform OAuth apps,
//! and per-user preferences (SYN-988).

use std::sync::Arc;

use axum::{
    extract::{Extension, State},
    http::StatusCode,
    response::Json,
};
use serde_json::Value;
use sqlx::PgPool;

use crate::api::dto::common::{ApiResponse, ErrorResponse};
use crate::api::dto::workspace::{
    PlatformOAuthAppsResponse, UpdateUserPreferencesRequest, UpdateWorkspaceRequest,
    UserPreferences, Workspace, WorkspaceLimitsDto, WorkspaceLimitsResponse, WorkspaceUsageDto,
};
use crate::api::repositories::spaces::SpaceRepository;
use crate::api::services::live_events;
use crate::api::services::spaces::SpaceService;
use crate::auth::AuthContext;
use crate::engine::Engine;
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

#[utoipa::path(
    get,
    path = "/api/runtime/workspace/limits",
    responses(
        (status = 200, description = "Workspace operational limits and live usage", body = ApiResponse<WorkspaceLimitsResponse>),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workspace-controller",
    security(("bearer_auth" = []))
)]
pub async fn get_workspace_limits(
    OrgId(tenant_id): OrgId,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
) -> (StatusCode, Json<Value>) {
    let limits = WorkspaceLimitsDto::from(crate::limits::for_tenant(&tenant_id).as_ref());
    let workflows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM workflows WHERE tenant_id = $1 AND deleted_at IS NULL",
    )
    .bind(&tenant_id)
    .fetch_one(&pool)
    .await
    .unwrap_or(0);
    let api_keys: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM public.api_keys WHERE org_id = $1 AND is_revoked = false",
    )
    .bind(&tenant_id)
    .fetch_one(&pool)
    .await
    .unwrap_or(0);
    let active_executions = engine.active_execution_count(&tenant_id).await.unwrap_or(0);

    let payload = WorkspaceLimitsResponse {
        limits,
        usage: WorkspaceUsageDto {
            workflows: workflows.max(0) as u64,
            api_keys: api_keys.max(0) as u64,
            active_executions,
        },
        managed_by: "operator".to_string(),
    };
    (
        StatusCode::OK,
        Json(serde_json::to_value(ApiResponse::success(payload)).unwrap()),
    )
}

#[utoipa::path(
    get,
    path = "/api/runtime/workspace/oauth-apps",
    responses(
        (status = 200, description = "Configured platform OAuth apps allowed for this workspace (no secrets)", body = ApiResponse<PlatformOAuthAppsResponse>),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workspace-controller",
    security(("bearer_auth" = []))
)]
pub async fn get_platform_oauth_apps(
    OrgId(tenant_id): OrgId,
    State(engine): State<Arc<dyn Engine>>,
) -> (StatusCode, Json<Value>) {
    match engine.list_platform_oauth_apps(&tenant_id).await {
        Ok(apps) => {
            let payload = PlatformOAuthAppsResponse {
                apps,
                managed_by: "cli".to_string(),
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(ApiResponse::success(payload)).unwrap()),
            )
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::to_value(ErrorResponse::with_code("internal_error", err)).unwrap()),
        ),
    }
}

#[utoipa::path(
    get,
    path = "/api/runtime/me/preferences",
    responses(
        (status = 200, description = "Current user preferences", body = ApiResponse<UserPreferences>),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workspace-controller",
    security(("bearer_auth" = []))
)]
pub async fn get_user_preferences(
    OrgId(tenant_id): OrgId,
    Extension(auth): Extension<AuthContext>,
    State(pool): State<PgPool>,
) -> (StatusCode, Json<Value>) {
    let row: Result<Option<Value>, sqlx::Error> = sqlx::query_scalar(
        "SELECT preferences FROM user_preferences WHERE org_id = $1 AND user_id = $2",
    )
    .bind(&tenant_id)
    .bind(&auth.user_id)
    .fetch_optional(&pool)
    .await;

    match row {
        Ok(Some(raw)) => {
            let prefs: UserPreferences = serde_json::from_value(raw).unwrap_or_default();
            (
                StatusCode::OK,
                Json(serde_json::to_value(ApiResponse::success(prefs)).unwrap()),
            )
        }
        Ok(None) => (
            StatusCode::OK,
            Json(serde_json::to_value(ApiResponse::success(UserPreferences::default())).unwrap()),
        ),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(
                serde_json::to_value(ErrorResponse::with_code(
                    "internal_error",
                    format!("Failed to load preferences: {err}"),
                ))
                .unwrap(),
            ),
        ),
    }
}

#[utoipa::path(
    patch,
    path = "/api/runtime/me/preferences",
    request_body = UpdateUserPreferencesRequest,
    responses(
        (status = 200, description = "Current user preferences updated", body = ApiResponse<UserPreferences>),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 422, description = "Validation error", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workspace-controller",
    security(("bearer_auth" = []))
)]
pub async fn update_user_preferences(
    OrgId(tenant_id): OrgId,
    Extension(auth): Extension<AuthContext>,
    State(pool): State<PgPool>,
    Json(patch): Json<UpdateUserPreferencesRequest>,
) -> (StatusCode, Json<Value>) {
    let existing: Result<Option<Value>, sqlx::Error> = sqlx::query_scalar(
        "SELECT preferences FROM user_preferences WHERE org_id = $1 AND user_id = $2",
    )
    .bind(&tenant_id)
    .bind(&auth.user_id)
    .fetch_optional(&pool)
    .await;

    let current = match existing {
        Ok(Some(raw)) => serde_json::from_value::<UserPreferences>(raw).unwrap_or_default(),
        Ok(None) => UserPreferences::default(),
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(
                    serde_json::to_value(ErrorResponse::with_code(
                        "internal_error",
                        format!("Failed to load preferences: {err}"),
                    ))
                    .unwrap(),
                ),
            );
        }
    };

    let updated = match current.apply_patch(patch) {
        Ok(p) => p,
        Err(msg) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(
                    serde_json::to_value(ErrorResponse::with_code("invalid_request", msg)).unwrap(),
                ),
            );
        }
    };

    let serialized = serde_json::to_value(&updated).unwrap_or_else(|_| serde_json::json!({}));
    let saved = sqlx::query(
        "INSERT INTO user_preferences (org_id, user_id, preferences, updated_at) \
         VALUES ($1, $2, $3, NOW()) \
         ON CONFLICT (org_id, user_id) \
         DO UPDATE SET preferences = EXCLUDED.preferences, updated_at = NOW()",
    )
    .bind(&tenant_id)
    .bind(&auth.user_id)
    .bind(&serialized)
    .execute(&pool)
    .await;

    match saved {
        Ok(_) => (
            StatusCode::OK,
            Json(serde_json::to_value(ApiResponse::success(updated)).unwrap()),
        ),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(
                serde_json::to_value(ErrorResponse::with_code(
                    "internal_error",
                    format!("Failed to save preferences: {err}"),
                ))
                .unwrap(),
            ),
        ),
    }
}

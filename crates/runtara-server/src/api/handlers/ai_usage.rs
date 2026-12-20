//! HTTP handler for space-scoped AI token & cost rollups.

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::Json,
};
use serde_json::Value;
use sqlx::PgPool;

use crate::api::dto::ai_usage::{AiUsageQuery, AiUsageRollupResponse};
use crate::api::dto::common::{ApiResponse, ErrorResponse};
use crate::api::services::ai_usage::AiUsageService;
use crate::engine::Engine;
use crate::middleware::tenant_auth::OrgId;

#[utoipa::path(
    get,
    path = "/api/runtime/spaces/{spaceId}/ai-usage",
    params(
        ("spaceId" = String, Path, description = "Space ID"),
        AiUsageQuery
    ),
    responses(
        (status = 200, description = "Aggregated AI token usage and estimated cost for the space", body = ApiResponse<AiUsageRollupResponse>),
        (status = 400, description = "Invalid query window", body = ErrorResponse),
        (status = 403, description = "Forbidden", body = ErrorResponse),
        (status = 404, description = "Space or cut not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "spaces-controller",
    security(("bearer_auth" = []))
)]
pub async fn get_space_ai_usage(
    OrgId(tenant_id): OrgId,
    Path(space_id): Path<String>,
    Query(query): Query<AiUsageQuery>,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
) -> (StatusCode, Json<Value>) {
    let service = AiUsageService::new(pool);
    match service
        .get_space_ai_usage(&tenant_id, engine.as_ref(), &space_id, query)
        .await
    {
        Ok(rollup) => (
            StatusCode::OK,
            Json(serde_json::to_value(ApiResponse::success(rollup)).unwrap()),
        ),
        Err(err) => err.into_http_response(),
    }
}

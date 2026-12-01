//! Spaces, Dimensions, Cuts, Rollups, Overviews, Groups, and Table Grouping handlers (§3.2, §3.9, §4).

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde_json::Value;
use sqlx::PgPool;

use crate::api::dto::common::{ApiResponse, ErrorResponse};
use crate::api::dto::spaces::*;
use crate::api::repositories::spaces::SpaceRepository;
use crate::api::services::live_events;
use crate::api::services::spaces::SpaceService;
use crate::engine::Engine;
use crate::middleware::tenant_auth::OrgId;
use crate::valkey::live_bus::LiveEventBus;

#[utoipa::path(
    get,
    path = "/api/runtime/spaces",
    responses(
        (status = 200, description = "Workspace spaces and dimensions", body = ApiResponse<SpacesResponse>),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "spaces-controller",
    security(("bearer_auth" = []))
)]
pub async fn list_spaces(
    OrgId(tenant_id): OrgId,
    State(pool): State<PgPool>,
) -> (StatusCode, Json<Value>) {
    let service = SpaceService::new(SpaceRepository::new(pool));
    match service.list_spaces(&tenant_id).await {
        Ok(res) => (
            StatusCode::OK,
            Json(serde_json::to_value(ApiResponse::success(res)).unwrap()),
        ),
        Err(err) => err.into_http_response(),
    }
}

#[utoipa::path(
    post,
    path = "/api/runtime/spaces",
    request_body = CreateSpaceRequest,
    responses(
        (status = 201, description = "Space created", body = ApiResponse<Space>),
        (status = 403, description = "Forbidden", body = ErrorResponse),
        (status = 404, description = "Parent or dimension not found", body = ErrorResponse),
        (status = 409, description = "Name or dimension conflict", body = ErrorResponse),
        (status = 422, description = "Validation error", body = ErrorResponse)
    ),
    tag = "spaces-controller",
    security(("bearer_auth" = []))
)]
pub async fn create_space(
    OrgId(tenant_id): OrgId,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(live_bus): State<Arc<LiveEventBus>>,
    Json(req): Json<CreateSpaceRequest>,
) -> (StatusCode, Json<Value>) {
    let service = SpaceService::new(SpaceRepository::new(pool.clone()));
    match service.create_space(&tenant_id, req).await {
        Ok(space) => {
            live_events::publish_space_created(
                &pool,
                engine.as_ref(),
                live_bus.as_ref(),
                &tenant_id,
                space.clone(),
            )
            .await;
            (
                StatusCode::CREATED,
                Json(serde_json::to_value(ApiResponse::success(space)).unwrap()),
            )
        }
        Err(err) => err.into_http_response(),
    }
}

#[utoipa::path(
    patch,
    path = "/api/runtime/spaces/{spaceId}",
    params(("spaceId" = String, Path, description = "Space ID")),
    request_body = UpdateSpaceRequest,
    responses(
        (status = 200, description = "Space updated", body = ApiResponse<Space>),
        (status = 403, description = "Forbidden", body = ErrorResponse),
        (status = 404, description = "Space or new parent not found", body = ErrorResponse),
        (status = 409, description = "Name taken, the top space, or a move out of the space's dimension or into itself", body = ErrorResponse),
        (status = 422, description = "Invalid name or icon", body = ErrorResponse)
    ),
    tag = "spaces-controller",
    security(("bearer_auth" = []))
)]
pub async fn update_space(
    OrgId(tenant_id): OrgId,
    Path(space_id): Path<String>,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(live_bus): State<Arc<LiveEventBus>>,
    Json(req): Json<UpdateSpaceRequest>,
) -> (StatusCode, Json<Value>) {
    let service = SpaceService::new(SpaceRepository::new(pool.clone()));
    match service.update_space(&tenant_id, &space_id, req).await {
        Ok(updated) => {
            let space = updated.space;
            let mut extra_before = Vec::new();
            match updated.moved_from {
                Some((prev_parent_id, prev_ancestors)) => {
                    extra_before.push((prev_parent_id.clone(), Vec::new()));
                    live_events::publish_space_moved(
                        &pool,
                        live_bus.as_ref(),
                        &tenant_id,
                        space.clone(),
                        prev_parent_id,
                        prev_ancestors,
                    )
                    .await
                }
                None => {
                    live_events::publish_space_changed(
                        &pool,
                        live_bus.as_ref(),
                        &tenant_id,
                        space.clone(),
                    )
                    .await
                }
            }
            if updated.paths_changed {
                // Every path shown for what is below the space changed with
                // it: the spaces inside it, and what is placed in them.
                live_events::publish_spaces_below_changed(
                    &pool,
                    live_bus.as_ref(),
                    &tenant_id,
                    &space.id,
                )
                .await;
                match service
                    .items_below(&tenant_id, engine.as_ref(), &space.id)
                    .await
                {
                    Ok(items) => {
                        live_events::publish_placements_changed(
                            &pool,
                            engine.as_ref(),
                            live_bus.as_ref(),
                            &tenant_id,
                            &updated.before,
                            &items,
                            &extra_before,
                            &[(space.id.clone(), Vec::new())],
                        )
                        .await
                    }
                    Err(err) => {
                        tracing::warn!(tenant = %tenant_id, ?err, "space contents for live events");
                        live_bus
                            .publish(
                                &tenant_id,
                                crate::valkey::live_bus::LiveBusEventPayload::Resync,
                            )
                            .await;
                    }
                }
            }
            (
                StatusCode::OK,
                Json(serde_json::to_value(ApiResponse::success(space)).unwrap()),
            )
        }
        Err(err) => err.into_http_response(),
    }
}

#[utoipa::path(
    delete,
    path = "/api/runtime/spaces/{spaceId}",
    params(
        ("spaceId" = String, Path, description = "Space ID"),
        DeleteSpaceQuery
    ),
    responses(
        (status = 200, description = "Space removed, or with dryRun what would move", body = ApiResponse<SpaceRemoval>),
        (status = 403, description = "Forbidden", body = ErrorResponse),
        (status = 404, description = "Space not found", body = ErrorResponse),
        (status = 409, description = "The top space, or a space with spaces inside it", body = ErrorResponse)
    ),
    tag = "spaces-controller",
    security(("bearer_auth" = []))
)]
pub async fn delete_space(
    OrgId(tenant_id): OrgId,
    Path(space_id): Path<String>,
    Query(query): Query<DeleteSpaceQuery>,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(live_bus): State<Arc<LiveEventBus>>,
) -> (StatusCode, Json<Value>) {
    let service = SpaceService::new(SpaceRepository::new(pool.clone()));
    match service
        .delete_space(&tenant_id, engine.as_ref(), &space_id, query.dry_run)
        .await
    {
        Ok(removed) => {
            if !removed.removal.dry_run {
                let removal = &removed.removal;
                live_events::publish_placements_changed(
                    &pool,
                    engine.as_ref(),
                    live_bus.as_ref(),
                    &tenant_id,
                    &removed.before,
                    &removed.items,
                    &[(removal.space_id.clone(), Vec::new())],
                    &[(removal.moved_to.clone(), Vec::new())],
                )
                .await;
                live_events::publish_space_deleted(
                    live_bus.as_ref(),
                    &tenant_id,
                    &removed.removal.space_id,
                    &removed.removal.moved_to,
                    removed.parent_ancestors,
                )
                .await;
            }
            (
                StatusCode::OK,
                Json(serde_json::to_value(ApiResponse::success(removed.removal)).unwrap()),
            )
        }
        Err(err) => err.into_http_response(),
    }
}

#[utoipa::path(
    post,
    path = "/api/runtime/dimensions",
    request_body = CreateDimensionRequest,
    responses(
        (status = 201, description = "Dimension created", body = ApiResponse<Dimension>),
        (status = 403, description = "Forbidden", body = ErrorResponse),
        (status = 409, description = "Conflict", body = ErrorResponse),
        (status = 422, description = "Validation error", body = ErrorResponse)
    ),
    tag = "spaces-controller",
    security(("bearer_auth" = []))
)]
pub async fn create_dimension(
    OrgId(tenant_id): OrgId,
    State(pool): State<PgPool>,
    Json(req): Json<CreateDimensionRequest>,
) -> (StatusCode, Json<Value>) {
    let service = SpaceService::new(SpaceRepository::new(pool));
    match service.create_dimension(&tenant_id, req).await {
        Ok(dim) => (
            StatusCode::CREATED,
            Json(serde_json::to_value(ApiResponse::success(dim)).unwrap()),
        ),
        Err(err) => err.into_http_response(),
    }
}

#[utoipa::path(
    post,
    path = "/api/runtime/spaces:batch",
    request_body = BatchCreateSpacesRequest,
    responses(
        (status = 201, description = "Spaces batch created", body = ApiResponse<BatchCreateSpacesResponse>),
        (status = 403, description = "Forbidden", body = ErrorResponse),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 409, description = "Conflict", body = ErrorResponse),
        (status = 422, description = "Validation error", body = ErrorResponse)
    ),
    tag = "spaces-controller",
    security(("bearer_auth" = []))
)]
pub async fn batch_create_spaces(
    OrgId(tenant_id): OrgId,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(live_bus): State<Arc<LiveEventBus>>,
    Json(req): Json<BatchCreateSpacesRequest>,
) -> (StatusCode, Json<Value>) {
    let service = SpaceService::new(SpaceRepository::new(pool.clone()));
    match service.batch_create_spaces(&tenant_id, req).await {
        Ok(res) => {
            for space in &res.spaces {
                live_events::publish_space_created(
                    &pool,
                    engine.as_ref(),
                    live_bus.as_ref(),
                    &tenant_id,
                    space.clone(),
                )
                .await;
            }
            (
                StatusCode::CREATED,
                Json(serde_json::to_value(ApiResponse::success(res)).unwrap()),
            )
        }
        Err(err) => err.into_http_response(),
    }
}

#[utoipa::path(
    get,
    path = "/api/runtime/spaces/{spaceId}/overview",
    params(
        ("spaceId" = String, Path, description = "Space ID"),
        OverviewQuery
    ),
    responses(
        (status = 200, description = "Space overview", body = ApiResponse<SpaceOverview>),
        (status = 404, description = "Space or cut not found", body = ErrorResponse)
    ),
    tag = "spaces-controller",
    security(("bearer_auth" = []))
)]
pub async fn get_space_overview(
    OrgId(tenant_id): OrgId,
    Path(space_id): Path<String>,
    Query(query): Query<OverviewQuery>,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
) -> (StatusCode, Json<Value>) {
    let service = SpaceService::new(SpaceRepository::new(pool));
    match service
        .compute_space_overview(&tenant_id, engine.as_ref(), &space_id, query.cut.as_deref())
        .await
    {
        Ok(overview) => (
            StatusCode::OK,
            Json(serde_json::to_value(ApiResponse::success(overview)).unwrap()),
        ),
        Err(err) => err.into_http_response(),
    }
}

#[utoipa::path(
    get,
    path = "/api/runtime/spaces/{spaceId}/rollup",
    params(
        ("spaceId" = String, Path, description = "Space ID"),
        RollupQuery
    ),
    responses(
        (status = 200, description = "Space rollup", body = ApiResponse<RollupResponse>),
        (status = 404, description = "Space or cut not found", body = ErrorResponse)
    ),
    tag = "spaces-controller",
    security(("bearer_auth" = []))
)]
pub async fn get_space_rollup(
    OrgId(tenant_id): OrgId,
    Path(space_id): Path<String>,
    Query(query): Query<RollupQuery>,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
) -> (StatusCode, Json<Value>) {
    let service = SpaceService::new(SpaceRepository::new(pool));
    match service
        .compute_rollup(
            &tenant_id,
            engine.as_ref(),
            &space_id,
            query.cut.as_deref(),
            query.children.unwrap_or(false),
        )
        .await
    {
        Ok(rollup) => (
            StatusCode::OK,
            Json(serde_json::to_value(ApiResponse::success(rollup)).unwrap()),
        ),
        Err(err) => err.into_http_response(),
    }
}

#[utoipa::path(
    get,
    path = "/api/runtime/spaces/{spaceId}/groups",
    params(
        ("spaceId" = String, Path, description = "Space ID"),
        GroupsQuery
    ),
    responses(
        (status = 200, description = "Space groups by dimension", body = ApiResponse<GroupsResponse>),
        (status = 400, description = "Missing 'by' query parameter", body = ErrorResponse),
        (status = 404, description = "Space or dimension not found", body = ErrorResponse),
        (status = 422, description = "Same dimension", body = ErrorResponse)
    ),
    tag = "spaces-controller",
    security(("bearer_auth" = []))
)]
pub async fn get_space_groups(
    OrgId(tenant_id): OrgId,
    Path(space_id): Path<String>,
    Query(query): Query<GroupsQuery>,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
) -> (StatusCode, Json<Value>) {
    let service = SpaceService::new(SpaceRepository::new(pool));
    match service
        .compute_groups(&tenant_id, engine.as_ref(), &space_id, query.by.as_deref())
        .await
    {
        Ok(groups) => (
            StatusCode::OK,
            Json(serde_json::to_value(ApiResponse::success(groups)).unwrap()),
        ),
        Err(err) => err.into_http_response(),
    }
}

#[utoipa::path(
    get,
    path = "/api/runtime/spaces/{spaceId}/grouping-suggestion",
    params(("spaceId" = String, Path, description = "Space ID")),
    responses(
        (status = 200, description = "Table grouping suggestion (or null)", body = ApiResponse<Option<GroupingSuggestion>>),
        (status = 403, description = "Forbidden / entitlement required", body = ErrorResponse),
        (status = 404, description = "Space not found", body = ErrorResponse)
    ),
    tag = "spaces-controller",
    security(("bearer_auth" = []))
)]
pub async fn get_grouping_suggestion(
    OrgId(tenant_id): OrgId,
    Path(space_id): Path<String>,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
) -> (StatusCode, Json<Value>) {
    let service = SpaceService::new(SpaceRepository::new(pool));
    match service
        .grouping_suggestion(&tenant_id, engine.as_ref(), &space_id)
        .await
    {
        Ok(suggestion) => (
            StatusCode::OK,
            Json(serde_json::to_value(ApiResponse::success(suggestion)).unwrap()),
        ),
        Err(err) => err.into_http_response(),
    }
}

#[utoipa::path(
    post,
    path = "/api/runtime/spaces/{spaceId}/grouping:apply",
    params(("spaceId" = String, Path, description = "Space ID")),
    request_body = ApplyGroupingRequest,
    responses(
        (status = 200, description = "Grouping applied", body = ApiResponse<ApplyGroupingResponse>),
        (status = 403, description = "Forbidden / entitlement required", body = ErrorResponse),
        (status = 404, description = "Space not found", body = ErrorResponse),
        (status = 409, description = "Duplicate space name", body = ErrorResponse),
        (status = 422, description = "Validation error", body = ErrorResponse)
    ),
    tag = "spaces-controller",
    security(("bearer_auth" = []))
)]
pub async fn apply_grouping(
    OrgId(tenant_id): OrgId,
    Path(space_id): Path<String>,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(live_bus): State<Arc<LiveEventBus>>,
    Json(req): Json<ApplyGroupingRequest>,
) -> (StatusCode, Json<Value>) {
    let service = SpaceService::new(SpaceRepository::new(pool.clone()));
    match service
        .apply_grouping(&tenant_id, engine.as_ref(), &space_id, req)
        .await
    {
        Ok(res) => {
            for space in &res.spaces {
                live_events::publish_space_created(
                    &pool,
                    engine.as_ref(),
                    live_bus.as_ref(),
                    &tenant_id,
                    space.clone(),
                )
                .await;
            }
            (
                StatusCode::OK,
                Json(serde_json::to_value(ApiResponse::success(res)).unwrap()),
            )
        }
        Err(err) => err.into_http_response(),
    }
}

#[utoipa::path(
    post,
    path = "/api/runtime/spaces/{spaceId}/grouping:dismiss",
    params(("spaceId" = String, Path, description = "Space ID")),
    responses(
        (status = 204, description = "Grouping suggestion dismissed"),
        (status = 403, description = "Forbidden", body = ErrorResponse),
        (status = 404, description = "Space not found", body = ErrorResponse)
    ),
    tag = "spaces-controller",
    security(("bearer_auth" = []))
)]
pub async fn dismiss_grouping(
    OrgId(tenant_id): OrgId,
    Path(space_id): Path<String>,
    State(pool): State<PgPool>,
) -> Response {
    let service = SpaceService::new(SpaceRepository::new(pool));
    match service.dismiss_grouping(&tenant_id, &space_id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => err.into_http_response().into_response(),
    }
}

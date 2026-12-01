//! Object Model HTTP Handlers
//!
//! Thin HTTP layer that extracts request data and delegates to SchemaService and InstanceService

use axum::{
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;

use crate::api::dto::object_model::*;
use crate::api::repositories::object_model::ObjectStoreManager;
use crate::api::services::object_model::{InstanceService, SchemaService, ServiceError};
use crate::auth::AuthContext;
use crate::middleware::tenant_auth::Source;
use crate::product_events::{EventType, ProductEvent, ProductEventSink};

// ============================================================================
// Bulk size entitlement gate
// ============================================================================

/// Pre-flight check on a bulk request size against the tenant's
/// `objectModelBulkRequestLimit` entitlement. Returns the documented
/// `ENTITLEMENT_LIMIT_EXCEEDED` 403 (same wire contract as `create_workflow`
/// / `create_object_schema` overflows) when the cap would be exceeded.
///
/// SYN-433 Finding 2: the `runtara-object-store` crate has its own
/// `bulk_request_limit` check, but it returns a generic `Validation` error
/// that bubbles out as MCP `-32602 InvalidParams` with no `code` / `limit` /
/// `maximum` structured fields. Pre-checking here at the handler edge gives
/// callers the stable entitlement error shape; the store-side check remains
/// as defense-in-depth for any non-handler caller (internal SQL paths, etc).
///
/// Only fires when the entitlement explicitly caps the limit. When
/// `object_model_bulk_request_limit` is `None` (no tenant cap), the handler
/// passes the request through and the infra cap inside the store crate is
/// the only thing that can fire — and its current `-32602` shape is an
/// acceptable fallback in that case because the overflow is infra, not
/// entitlement.
fn check_bulk_size_entitlement(
    requested: usize,
    events: &ProductEventSink,
    ctx: &AuthContext,
    source: crate::product_events::EventSource,
) -> Result<(), (StatusCode, Json<Value>)> {
    let snapshot = crate::config::entitlements_for(&ctx.org_id);
    match crate::middleware::entitlement::bulk_size_decision(&snapshot, requested) {
        Ok(()) => Ok(()),
        Err(denial) => {
            denial.audit_log(snapshot.tenant_id.as_str());
            crate::product_events::emit_quota_exceeded(
                events,
                ProductEvent::from_auth(EventType::QuotaExceeded, ctx).source(source),
                &denial,
            );
            Err((StatusCode::FORBIDDEN, Json(denial.json_body())))
        }
    }
}

/// Count the rows a `BulkCreateRequest` will attempt to insert.
/// Handles both the object form (`instances`) and the columnar form
/// (`rows`). Returns 0 for a malformed request where neither is present —
/// downstream validation rejects those with a separate error, so we don't
/// need to special-case here.
fn bulk_create_row_count(req: &BulkCreateRequest) -> usize {
    if let Some(instances) = &req.instances {
        return instances.len();
    }
    if let Some(rows) = &req.rows {
        return rows.len();
    }
    0
}

// ============================================================================
// Combined State for Object Model Handlers
// ============================================================================

/// Combined state for object model handlers
///
/// Bundles ObjectStoreManager with the connection pool needed for
/// resolving connection IDs to database URLs.
#[derive(Clone)]
pub struct ObjectModelState {
    /// Manager for ObjectStore instances (caches by tenant/URL)
    pub manager: Arc<ObjectStoreManager>,
    /// Database pool for connection resolution
    pub pool: PgPool,
    /// Connections facade for resolving connection IDs
    pub connections: Arc<runtara_connections::ConnectionsFacade>,
    /// Sink for product-analytics events (e.g. `quota.exceeded` on entitlement denial).
    pub events: ProductEventSink,
    /// Optional Engine handle for summary/overview queries (`LocalEngine` in Engine role).
    pub engine: Option<Arc<dyn crate::engine::Engine>>,
}

// ============================================================================
// Schema Handlers
// ============================================================================

/// Create a new schema
///
/// Creates a new object schema with typed columns and indexes. Each schema generates a dedicated
/// PostgreSQL table in the object model database with automatic tenant isolation.
///
/// **Supported Column Types:**
/// - `string` - Unlimited text (TEXT)
/// - `integer` - 64-bit integer (BIGINT)
/// - `decimal` - Fixed-point decimal with precision/scale (NUMERIC)
/// - `boolean` - True/false (BOOLEAN)
/// - `timestamp` - UTC timestamp (TIMESTAMP WITH TIME ZONE)
/// - `json` - Binary JSON (JSONB)
/// - `enum` - String with allowed values (TEXT with CHECK constraint)
///
/// **Auto-managed Columns:**
/// Every table automatically includes: id, created_at, updated_at, deleted
#[utoipa::path(
    post,
    path = "/api/runtime/object-model/schemas",
    params(
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    request_body(
        content = CreateSchemaRequest,
        description = "Schema definition with columns and optional indexes",
        example = json!({
            "name": "products",
            "description": "Product catalog",
            "tableName": "products",
            "columns": [
                {
                    "name": "sku",
                    "type": "string",
                    "nullable": false,
                    "unique": true
                },
                {
                    "name": "price",
                    "type": "decimal",
                    "precision": 10,
                    "scale": 2,
                    "nullable": false,
                    "default": "0.00"
                },
                {
                    "name": "status",
                    "type": "enum",
                    "values": ["active", "inactive"],
                    "nullable": false,
                    "default": "'active'"
                }
            ],
            "indexes": [
                {
                    "name": "idx_sku",
                    "columns": ["sku"],
                    "unique": true
                }
            ]
        })
    ),
    responses(
        (status = 201, description = "Schema created successfully", body = CreateSchemaResponse,
            example = json!({
                "success": true,
                "schemaId": "550e8400-e29b-41d4-a716-446655440000",
                "message": "Schema created successfully"
            })
        ),
        (status = 400, description = "Invalid request - validation error", body = Value,
            example = json!({
                "success": false,
                "error": "Enum type must have at least one value"
            })
        ),
        (status = 409, description = "Schema with this name already exists", body = Value,
            example = json!({
                "success": false,
                "error": "Schema with name 'products' already exists"
            })
        ),
        (status = 500, description = "Internal server error", body = Value),
    ),
    tag = "object-model",
    security(
        ("tenant_auth" = [])
    )
)]
pub async fn create_schema(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Extension(ctx): Extension<AuthContext>,
    Source(source): Source,
    Query(params): Query<ConnectionQueryParams>,
    Json(request): Json<CreateSchemaRequest>,
) -> Result<(StatusCode, Json<CreateSchemaResponse>), (StatusCode, Json<Value>)> {
    let space_service = crate::api::services::spaces::SpaceService::new(
        crate::api::repositories::spaces::SpaceRepository::new(state.pool.clone()),
    );
    let (resolved_space, resolved_tags) = space_service
        .validate_space_and_tags(
            &tenant_id,
            request.space_id.as_deref(),
            request.tags.as_deref(),
            true,
        )
        .await
        .map_err(|e| e.into_http_response())?;

    let service = SchemaService::new(state.manager.clone(), state.connections.clone());

    // Count-before-create against `maxObjectSchemas`. The check lives in the
    // handler (not the service) so the new ENTITLEMENT_LIMIT_EXCEEDED outcome
    // doesn't need a new ServiceError variant and the 19 unrelated match
    // sites on object-model ServiceError don't move.
    let snapshot = crate::config::entitlements_for(&tenant_id);
    if let Some(cap) = snapshot.limits.max_object_schemas {
        match service
            .list_schemas(&tenant_id, 0, 0, params.connection_id.as_deref())
            .await
        {
            Ok((_, total)) => {
                if let Err(denial) = crate::middleware::entitlement::limit_decision(
                    total as u64,
                    Some(cap),
                    "maxObjectSchemas",
                ) {
                    crate::product_events::emit_quota_exceeded(
                        &state.events,
                        ProductEvent::from_auth(EventType::QuotaExceeded, &ctx).source(source),
                        &denial,
                    );
                    return Err((StatusCode::FORBIDDEN, Json(denial.json_body())));
                }
            }
            Err(e) => {
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({
                        "success": false,
                        "error": "internal_error",
                        "code": "internal_error",
                        "message": format!("Failed to enforce object-schema limit: {}", e)
                    })),
                ));
            }
        }
    }

    match service
        .create_schema(request, &tenant_id, params.connection_id.as_deref())
        .await
    {
        Ok(schema_id) => {
            if let Err(err) = space_service
                .upsert_table_placement(
                    &tenant_id,
                    &schema_id,
                    resolved_space.as_deref(),
                    &resolved_tags,
                )
                .await
            {
                tracing::warn!(tenant = %tenant_id, schema_id = %schema_id, ?err, "failed to record table space placement");
            }
            emit_table_changed(&state, &tenant_id, &schema_id, None, &[]).await;
            Ok((
                StatusCode::CREATED,
                Json(CreateSchemaResponse {
                    success: true,
                    schema_id,
                    message: "Schema created successfully".to_string(),
                }),
            ))
        }
        Err(err) => Err(service_error_response(err)),
    }
}

/// List all schemas with pagination
#[utoipa::path(
    get,
    path = "/api/runtime/object-model/schemas",
    params(
        ("offset" = Option<i64>, Query, description = "Pagination offset (default: 0)"),
        ("limit" = Option<i64>, Query, description = "Pagination limit (default: 100)"),
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    responses(
        (status = 200, description = "Schemas retrieved successfully", body = ListSchemasResponse),
        (status = 500, description = "Internal server error", body = Value),
    ),
    tag = "object-model"
)]
pub async fn list_schemas(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Query(params): Query<ObjectModelQueryParams>,
) -> Result<Response, (StatusCode, Json<Value>)> {
    if params.view.as_deref() == Some("summary") {
        let space_service = crate::api::services::spaces::SpaceService::new(
            crate::api::repositories::spaces::SpaceRepository::new(state.pool.clone()),
        );
        let engine = state.engine.as_deref().ok_or_else(|| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "success": false,
                    "error": "engine_unavailable",
                    "code": "engine_unavailable",
                    "message": "Engine is not configured"
                })),
            )
        })?;
        let page = space_service
            .list_table_summaries(
                &tenant_id,
                engine,
                params.space_id.as_deref(),
                params.cut.as_deref(),
                params.deep,
                params.q.as_deref(),
                params.flag.as_deref(),
                params.sort.as_deref(),
                params.page,
                params.size,
            )
            .await
            .map_err(|e| e.into_http_response())?;
        return Ok((
            StatusCode::OK,
            Json(crate::api::dto::common::ApiResponse::success(page)),
        )
            .into_response());
    }

    let service = SchemaService::new(state.manager.clone(), state.connections.clone());

    match service
        .list_schemas(
            &tenant_id,
            params.offset,
            params.limit,
            params.connection_id.as_deref(),
        )
        .await
    {
        Ok((schemas, total_count)) => Ok((
            StatusCode::OK,
            Json(ListSchemasResponse {
                success: true,
                schemas,
                total_count,
                offset: params.offset,
                limit: params.limit,
            }),
        )
            .into_response()),
        Err(err) => Err(service_error_response(err)),
    }
}

/// Get a single instance by ID
///
/// Retrieves a specific instance by its ID. Requires the schema ID to locate the correct table.
#[utoipa::path(
    get,
    path = "/api/runtime/object-model/instances/{schema_id}/{instance_id}",
    params(
        ("schema_id" = String, Path, description = "Schema ID"),
        ("instance_id" = String, Path, description = "Instance ID"),
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    responses(
        (status = 200, description = "Instance retrieved successfully", body = GetInstanceResponse,
            example = json!({
                "success": true,
                "instance": {
                    "id": "660e8400-e29b-41d4-a716-446655440001",
                    "tenantId": "my-tenant",
                    "schemaId": "550e8400-e29b-41d4-a716-446655440000",
                    "schemaName": "products",
                    "properties": {
                        "sku": "PROD-001",
                        "title": "Widget",
                        "price": 29.99,
                        "stock": 100,
                        "status": "active"
                    },
                    "createdAt": "2025-01-15T10:00:00Z",
                    "updatedAt": "2025-01-15T10:00:00Z"
                }
            })
        ),
        (status = 404, description = "Instance or schema not found", body = Value,
            example = json!({
                "success": false,
                "error": "Instance not found"
            })
        ),
        (status = 500, description = "Internal server error", body = Value),
    ),
    tag = "object-model",
    security(
        ("tenant_auth" = [])
    )
)]
pub async fn get_instance_by_id(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Path((schema_id, instance_id)): Path<(String, String)>,
    Query(params): Query<ConnectionQueryParams>,
) -> Result<(StatusCode, Json<GetInstanceResponse>), (StatusCode, Json<Value>)> {
    let service = InstanceService::new(state.manager.clone(), state.connections.clone());

    match service
        .get_instance_by_id(
            &instance_id,
            &schema_id,
            &tenant_id,
            params.connection_id.as_deref(),
        )
        .await
    {
        Ok(Some(instance)) => Ok((
            StatusCode::OK,
            Json(GetInstanceResponse {
                success: true,
                instance,
            }),
        )),
        Ok(None) => Err((
            StatusCode::NOT_FOUND,
            Json(json!({
                "success": false,
                "error": "not_found",
                "code": "not_found",
                "message": "Instance not found"
            })),
        )),
        Err(err) => Err(service_error_response(err)),
    }
}

/// Update an instance
///
/// Updates an existing instance with type-validated properties. Only provided fields are updated.
#[utoipa::path(
    put,
    path = "/api/runtime/object-model/instances/{schema_id}/{instance_id}",
    params(
        ("schema_id" = String, Path, description = "Schema ID"),
        ("instance_id" = String, Path, description = "Instance ID"),
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    request_body(
        content = UpdateInstanceRequest,
        description = "Updated properties (partial update supported)",
        example = json!({
            "properties": {
                "price": 39.99,
                "stock": 95
            }
        })
    ),
    responses(
        (status = 200, description = "Instance updated successfully", body = UpdateInstanceResponse,
            example = json!({
                "success": true,
                "message": "Instance updated successfully"
            })
        ),
        (status = 400, description = "Invalid request or validation failed", body = Value,
            example = json!({
                "success": false,
                "error": "Invalid value for column 'price': Type mismatch"
            })
        ),
        (status = 404, description = "Instance or schema not found", body = Value,
            example = json!({
                "success": false,
                "error": "Instance not found"
            })
        ),
        (status = 500, description = "Internal server error", body = Value),
    ),
    tag = "object-model",
    security(
        ("tenant_auth" = [])
    )
)]
pub async fn update_instance(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Path((schema_id, instance_id)): Path<(String, String)>,
    Query(params): Query<ConnectionQueryParams>,
    Json(request): Json<UpdateInstanceRequest>,
) -> Result<(StatusCode, Json<UpdateInstanceResponse>), (StatusCode, Json<Value>)> {
    let service = InstanceService::new(state.manager.clone(), state.connections.clone());

    match service
        .update_instance(
            &instance_id,
            &schema_id,
            &tenant_id,
            request.properties,
            params.connection_id.as_deref(),
        )
        .await
    {
        Ok(_) => {
            emit_table_changed(&state, &tenant_id, &schema_id, None, &[]).await;
            Ok((
                StatusCode::OK,
                Json(UpdateInstanceResponse {
                    success: true,
                    message: "Instance updated successfully".to_string(),
                }),
            ))
        }
        Err(err) => Err(service_error_response(err)),
    }
}

/// Delete an instance
///
/// Soft deletes an instance (sets deleted flag to true). The instance can be recovered.
#[utoipa::path(
    delete,
    path = "/api/runtime/object-model/instances/{schema_id}/{instance_id}",
    params(
        ("schema_id" = String, Path, description = "Schema ID"),
        ("instance_id" = String, Path, description = "Instance ID"),
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    responses(
        (status = 200, description = "Instance deleted successfully", body = Value,
            example = json!({
                "success": true,
                "message": "Instance deleted successfully"
            })
        ),
        (status = 404, description = "Instance or schema not found", body = Value,
            example = json!({
                "success": false,
                "error": "Instance not found"
            })
        ),
        (status = 500, description = "Internal server error", body = Value),
    ),
    tag = "object-model",
    security(
        ("tenant_auth" = [])
    )
)]
pub async fn delete_instance(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Path((schema_id, instance_id)): Path<(String, String)>,
    Query(params): Query<ConnectionQueryParams>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)> {
    let service = InstanceService::new(state.manager.clone(), state.connections.clone());

    match service
        .delete_instance(
            &instance_id,
            &schema_id,
            &tenant_id,
            params.connection_id.as_deref(),
        )
        .await
    {
        Ok(_) => {
            emit_table_changed(&state, &tenant_id, &schema_id, None, &[]).await;
            Ok((
                StatusCode::OK,
                Json(json!({
                    "success": true,
                    "message": "Instance deleted successfully"
                })),
            ))
        }
        Err(err) => Err(service_error_response(err)),
    }
}

/// Bulk delete instances
///
/// Soft deletes multiple instances in a single operation.
#[utoipa::path(
    delete,
    path = "/api/runtime/object-model/instances/{schema_id}/bulk",
    params(
        ("schema_id" = String, Path, description = "Schema ID"),
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    request_body(
        content = BulkDeleteRequest,
        description = "List of instance IDs to delete",
        example = json!({
            "instanceIds": [
                "660e8400-e29b-41d4-a716-446655440001",
                "660e8400-e29b-41d4-a716-446655440002",
                "660e8400-e29b-41d4-a716-446655440003"
            ]
        })
    ),
    responses(
        (status = 200, description = "Instances deleted successfully", body = BulkDeleteResponse,
            example = json!({
                "success": true,
                "deletedCount": 3,
                "message": "3 instances deleted successfully"
            })
        ),
        (status = 404, description = "Schema not found", body = Value,
            example = json!({
                "success": false,
                "error": "Schema not found"
            })
        ),
        (status = 500, description = "Internal server error", body = Value),
    ),
    tag = "object-model",
    security(
        ("tenant_auth" = [])
    )
)]
pub async fn bulk_delete_instances(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Extension(ctx): Extension<AuthContext>,
    Source(source): Source,
    Path(schema_id): Path<String>,
    Query(params): Query<ConnectionQueryParams>,
    Json(request): Json<BulkDeleteRequest>,
) -> Result<(StatusCode, Json<BulkDeleteResponse>), (StatusCode, Json<Value>)> {
    check_bulk_size_entitlement(request.instance_ids.len(), &state.events, &ctx, source)?;

    let service = InstanceService::new(state.manager.clone(), state.connections.clone());

    match service
        .bulk_delete_instances(
            request.instance_ids,
            &schema_id,
            &tenant_id,
            params.connection_id.as_deref(),
        )
        .await
    {
        Ok(deleted_count) => {
            if deleted_count > 0 {
                emit_table_changed(&state, &tenant_id, &schema_id, None, &[]).await;
            }
            Ok((
                StatusCode::OK,
                Json(BulkDeleteResponse {
                    success: true,
                    deleted_count,
                    message: format!("{} instances deleted successfully", deleted_count),
                }),
            ))
        }
        Err(err) => Err(service_error_response(err)),
    }
}

/// Bulk create instances
///
/// Creates multiple instances in a single transaction. If any validation fails,
/// no rows are inserted.
#[utoipa::path(
    post,
    path = "/api/runtime/object-model/instances/{schema_id}/bulk",
    params(
        ("schema_id" = String, Path, description = "Schema ID"),
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    request_body(
        content = BulkCreateRequest,
        description = "Array of JSON objects to insert",
        example = json!({
            "instances": [
                {"sku": "A", "quantity": 1},
                {"sku": "B", "quantity": 2}
            ]
        })
    ),
    responses(
        (status = 201, description = "Instances created", body = BulkCreateResponse),
        (status = 400, description = "Validation error", body = Value),
        (status = 404, description = "Schema not found", body = Value),
        (status = 500, description = "Internal server error", body = Value),
    ),
    tag = "object-model",
    security(
        ("tenant_auth" = [])
    )
)]
pub async fn bulk_create_instances(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Extension(ctx): Extension<AuthContext>,
    Source(source): Source,
    Path(schema_id): Path<String>,
    Query(params): Query<ConnectionQueryParams>,
    Json(request): Json<BulkCreateRequest>,
) -> Result<(StatusCode, Json<BulkCreateResponse>), (StatusCode, Json<Value>)> {
    check_bulk_size_entitlement(bulk_create_row_count(&request), &state.events, &ctx, source)?;

    let service = InstanceService::new(state.manager.clone(), state.connections.clone());

    match service
        .bulk_create_instances(
            &schema_id,
            request,
            &tenant_id,
            params.connection_id.as_deref(),
        )
        .await
    {
        Ok(result) => {
            if result.created_count > 0 {
                emit_table_changed(&state, &tenant_id, &schema_id, None, &[]).await;
            }
            Ok((
                StatusCode::CREATED,
                Json(BulkCreateResponse {
                    success: true,
                    created_count: result.created_count,
                    skipped_count: result.skipped_count,
                    errors: result
                        .errors
                        .into_iter()
                        .map(|e| BulkRowError {
                            index: e.index,
                            reason: e.reason,
                        })
                        .collect(),
                    message: format!(
                        "{} created, {} skipped",
                        result.created_count, result.skipped_count
                    ),
                }),
            ))
        }
        Err(err) => Err(service_error_response(err)),
    }
}

/// Bulk update instances
///
/// Updates multiple instances in a single transaction. Supports two modes:
/// `byCondition` applies the same properties to every row matching the condition;
/// `byIds` applies per-row properties to each listed id.
#[utoipa::path(
    patch,
    path = "/api/runtime/object-model/instances/{schema_id}/bulk",
    params(
        ("schema_id" = String, Path, description = "Schema ID"),
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    request_body(
        content = BulkUpdateRequest,
        description = "Bulk update payload (mode=byCondition or byIds)",
        example = json!({
            "mode": "byCondition",
            "properties": {"status": "archived"},
            "condition": {"op": "IN", "arguments": ["id", ["id1", "id2"]]}
        })
    ),
    responses(
        (status = 200, description = "Instances updated", body = BulkUpdateResponse),
        (status = 400, description = "Validation error", body = Value),
        (status = 404, description = "Schema not found", body = Value),
        (status = 500, description = "Internal server error", body = Value),
    ),
    tag = "object-model",
    security(
        ("tenant_auth" = [])
    )
)]
pub async fn bulk_update_instances(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Extension(ctx): Extension<AuthContext>,
    Source(source): Source,
    Path(schema_id): Path<String>,
    Query(params): Query<ConnectionQueryParams>,
    Json(request): Json<BulkUpdateRequest>,
) -> Result<(StatusCode, Json<BulkUpdateResponse>), (StatusCode, Json<Value>)> {
    // ByIds carries a discrete `updates` list whose size is the entitlement
    // unit. ByCondition is a single UPDATE statement matched against
    // arbitrary rows — there is no client-supplied count to gate, and the
    // store-side `bulk_request_limit` doesn't apply to that path either.
    if let BulkUpdateRequest::ByIds { updates } = &request {
        check_bulk_size_entitlement(updates.len(), &state.events, &ctx, source)?;
    }

    let service = InstanceService::new(state.manager.clone(), state.connections.clone());

    let result = match request {
        BulkUpdateRequest::ByCondition {
            properties,
            condition,
        } => {
            service
                .bulk_update_instances_by_condition(
                    &schema_id,
                    properties,
                    condition,
                    &tenant_id,
                    params.connection_id.as_deref(),
                )
                .await
        }
        BulkUpdateRequest::ByIds { updates } => {
            service
                .bulk_update_instances_by_ids(
                    &schema_id,
                    updates,
                    &tenant_id,
                    params.connection_id.as_deref(),
                )
                .await
        }
    };

    match result {
        Ok(updated_count) => {
            if updated_count > 0 {
                emit_table_changed(&state, &tenant_id, &schema_id, None, &[]).await;
            }
            Ok((
                StatusCode::OK,
                Json(BulkUpdateResponse {
                    success: true,
                    updated_count,
                    message: format!("{} instances updated successfully", updated_count),
                }),
            ))
        }
        Err(err) => Err(service_error_response(err)),
    }
}

/// Get a schema by ID
#[utoipa::path(
    get,
    path = "/api/runtime/object-model/schemas/{id}",
    params(
        ("id" = String, Path, description = "Schema ID"),
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    responses(
        (status = 200, description = "Schema retrieved successfully", body = GetSchemaResponse),
        (status = 404, description = "Schema not found", body = Value),
        (status = 500, description = "Internal server error", body = Value),
    ),
    tag = "object-model"
)]
pub async fn get_schema_by_id(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Path(id): Path<String>,
    Query(params): Query<ConnectionQueryParams>,
) -> Result<(StatusCode, Json<GetSchemaResponse>), (StatusCode, Json<Value>)> {
    let service = SchemaService::new(state.manager.clone(), state.connections.clone());

    match service
        .get_schema_by_id(&id, &tenant_id, params.connection_id.as_deref())
        .await
    {
        Ok(schema) => {
            let (summary, written_by, read_by) = if let Some(engine) = state.engine.as_deref() {
                let space_service = crate::api::services::spaces::SpaceService::new(
                    crate::api::repositories::spaces::SpaceRepository::new(state.pool.clone()),
                );
                let usage = space_service
                    .table_detail_usage(&tenant_id, engine, &schema.id)
                    .await
                    .map_err(|e| e.into_http_response())?;
                match usage {
                    Some(ov) => (Some(ov.table), ov.written_by, ov.read_by),
                    None => (None, Vec::new(), Vec::new()),
                }
            } else {
                (None, Vec::new(), Vec::new())
            };
            Ok((
                StatusCode::OK,
                Json(GetSchemaResponse {
                    success: true,
                    schema,
                    summary,
                    written_by,
                    read_by,
                }),
            ))
        }
        Err(err) => Err(service_error_response(err)),
    }
}

/// Get table overview (`GET /api/runtime/object-model/schemas/{id}/overview`, R4 compat).
#[utoipa::path(
    get,
    path = "/api/runtime/object-model/schemas/{id}/overview",
    params(
        ("id" = String, Path, description = "Schema ID or name")
    ),
    responses(
        (status = 200, description = "Table overview retrieved successfully", body = crate::api::dto::common::ApiResponse<crate::api::dto::spaces::TableOverviewData>),
        (status = 404, description = "Schema not found", body = Value),
        (status = 500, description = "Internal server error", body = Value),
    ),
    tag = "object-model"
)]
pub async fn get_schema_overview(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Path(id): Path<String>,
) -> Result<
    Json<crate::api::dto::common::ApiResponse<crate::api::dto::spaces::TableOverviewData>>,
    (StatusCode, Json<Value>),
> {
    let space_service = crate::api::services::spaces::SpaceService::new(
        crate::api::repositories::spaces::SpaceRepository::new(state.pool.clone()),
    );
    let engine = state.engine.as_deref().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "success": false,
                "error": "engine_unavailable",
                "code": "engine_unavailable",
                "message": "Engine is not configured"
            })),
        )
    })?;
    match space_service
        .table_detail_usage(&tenant_id, engine, &id)
        .await
        .map_err(|e| e.into_http_response())?
    {
        Some(ov) => Ok(Json(crate::api::dto::common::ApiResponse::success(ov))),
        None => Err((
            StatusCode::NOT_FOUND,
            Json(json!({
                "success": false,
                "error": "not_found",
                "code": "not_found",
                "message": "Schema not found"
            })),
        )),
    }
}

/// Get a schema by name
#[utoipa::path(
    get,
    path = "/api/runtime/object-model/schemas/name/{name}",
    params(
        ("name" = String, Path, description = "Schema name"),
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    responses(
        (status = 200, description = "Schema retrieved successfully", body = GetSchemaResponse),
        (status = 404, description = "Schema not found", body = Value),
        (status = 500, description = "Internal server error", body = Value),
    ),
    tag = "object-model"
)]
pub async fn get_schema_by_name(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Path(name): Path<String>,
    Query(params): Query<ConnectionQueryParams>,
) -> Result<(StatusCode, Json<GetSchemaResponse>), (StatusCode, Json<Value>)> {
    let service = SchemaService::new(state.manager.clone(), state.connections.clone());

    match service
        .get_schema_by_name(&name, &tenant_id, params.connection_id.as_deref())
        .await
    {
        Ok(schema) => Ok((
            StatusCode::OK,
            Json(GetSchemaResponse {
                success: true,
                schema,
                summary: None,
                written_by: Vec::new(),
                read_by: Vec::new(),
            }),
        )),
        Err(err) => Err(service_error_response(err)),
    }
}

/// Update a schema
#[utoipa::path(
    put,
    path = "/api/runtime/object-model/schemas/{id}",
    request_body = UpdateSchemaRequest,
    params(
        ("id" = String, Path, description = "Schema ID"),
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    responses(
        (status = 200, description = "Schema updated successfully", body = UpdateSchemaResponse),
        (status = 400, description = "Invalid request", body = Value),
        (status = 404, description = "Schema not found", body = Value),
        (status = 409, description = "Schema name conflict", body = Value),
        (status = 500, description = "Internal server error", body = Value),
    ),
    tag = "object-model"
)]
pub async fn update_schema(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Path(id): Path<String>,
    Query(params): Query<ConnectionQueryParams>,
    Json(request): Json<UpdateSchemaRequest>,
) -> Result<(StatusCode, Json<UpdateSchemaResponse>), (StatusCode, Json<Value>)> {
    let service = SchemaService::new(state.manager.clone(), state.connections.clone());

    match service
        .update_schema(&id, &tenant_id, request, params.connection_id.as_deref())
        .await
    {
        Ok(_) => {
            emit_table_changed(&state, &tenant_id, &id, None, &[]).await;
            Ok((
                StatusCode::OK,
                Json(UpdateSchemaResponse {
                    success: true,
                    message: "Schema updated successfully".to_string(),
                }),
            ))
        }
        Err(err) => Err(service_error_response(err)),
    }
}

/// Delete a schema
#[utoipa::path(
    delete,
    path = "/api/runtime/object-model/schemas/{id}",
    params(
        ("id" = String, Path, description = "Schema ID"),
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    responses(
        (status = 200, description = "Schema deleted successfully", body = Value),
        (status = 404, description = "Schema not found", body = Value),
        (status = 500, description = "Internal server error", body = Value),
    ),
    tag = "object-model"
)]
pub async fn delete_schema(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Path(id): Path<String>,
    Query(params): Query<ConnectionQueryParams>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)> {
    let service = SchemaService::new(state.manager.clone(), state.connections.clone());
    let prev_placement = load_table_placement(&state.pool, &tenant_id, &id).await;

    match service
        .delete_schema(&id, &tenant_id, params.connection_id.as_deref())
        .await
    {
        Ok(_) => {
            let space_service = crate::api::services::spaces::SpaceService::new(
                crate::api::repositories::spaces::SpaceRepository::new(state.pool.clone()),
            );
            let _ = space_service.delete_table_placement(&tenant_id, &id).await;
            let (prev_space_id, prev_tags) = prev_placement.unwrap_or((None, Vec::new()));
            emit_table_deleted(&state, &tenant_id, prev_space_id.as_deref(), &prev_tags).await;
            Ok((
                StatusCode::OK,
                Json(json!({
                    "success": true,
                    "message": "Schema deleted successfully"
                })),
            ))
        }
        Err(err) => Err(service_error_response(err)),
    }
}

// ============================================================================
// Instance Handlers
// ============================================================================

/// Create a new instance
///
/// Creates a new instance of an object with type-validated properties. All values are validated
/// against the schema definition including type checking, nullable constraints, and enum values.
///
/// **Type Requirements:**
/// - `string` - Provide string value
/// - `integer` - Provide integer value (JavaScript number without decimals)
/// - `decimal` - Provide number value (JavaScript number with decimals)
/// - `boolean` - Provide boolean value (true/false)
/// - `timestamp` - Provide ISO 8601 string (e.g., "2025-01-15T10:00:00Z")
/// - `json` - Provide any JSON value (object, array, string, number, boolean, null)
/// - `enum` - Provide string matching one of the allowed values
#[utoipa::path(
    post,
    path = "/api/runtime/object-model/instances",
    params(
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    request_body(
        content = CreateInstanceRequest,
        description = "Instance data with schemaId and type-validated properties",
        example = json!({
            "schemaId": "550e8400-e29b-41d4-a716-446655440000",
            "properties": {
                "sku": "PROD-001",
                "title": "Widget",
                "price": 29.99,
                "stock": 100,
                "status": "active",
                "metadata": {"color": "blue", "weight": 1.5},
                "published_at": "2025-01-15T10:00:00Z"
            }
        })
    ),
    responses(
        (status = 201, description = "Instance created successfully", body = CreateInstanceResponse,
            example = json!({
                "success": true,
                "instanceId": "660e8400-e29b-41d4-a716-446655440001",
                "message": "Instance created successfully"
            })
        ),
        (status = 400, description = "Invalid request or validation failed", body = Value,
            example = json!({
                "success": false,
                "error": "Invalid value for column 'price': Type mismatch: expected Decimal, got String"
            })
        ),
        (status = 404, description = "Schema not found", body = Value,
            example = json!({
                "success": false,
                "error": "Schema not found"
            })
        ),
        (status = 500, description = "Internal server error", body = Value),
    ),
    tag = "object-model",
    security(
        ("tenant_auth" = [])
    )
)]
pub async fn create_instance(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Query(params): Query<ConnectionQueryParams>,
    Json(request): Json<CreateInstanceRequest>,
) -> Result<(StatusCode, Json<CreateInstanceResponse>), (StatusCode, Json<Value>)> {
    let service = InstanceService::new(state.manager.clone(), state.connections.clone());

    let schema_ref = request
        .schema_id
        .clone()
        .or_else(|| request.schema_name.clone());

    tracing::debug!(
        schema_id = ?request.schema_id,
        schema_name = ?request.schema_name,
        "Create instance request"
    );

    match service
        .create_instance(request, &tenant_id, params.connection_id.as_deref())
        .await
    {
        Ok(instance_id) => {
            if let Some(table_ref) = schema_ref.as_deref() {
                emit_table_changed(&state, &tenant_id, table_ref, None, &[]).await;
            }
            Ok((
                StatusCode::CREATED,
                Json(CreateInstanceResponse {
                    success: true,
                    instance_id,
                    message: "Instance created successfully".to_string(),
                }),
            ))
        }
        Err(err) => {
            tracing::warn!("Create instance error: {}", err);
            Err(service_error_response(err))
        }
    }
}

/// Get instances by schema ID
#[utoipa::path(
    get,
    path = "/api/runtime/object-model/instances/schema/{schema_id}",
    params(
        ("schema_id" = String, Path, description = "Schema ID"),
        ("offset" = Option<i64>, Query, description = "Pagination offset (default: 0)"),
        ("limit" = Option<i64>, Query, description = "Pagination limit (default: 100)"),
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    responses(
        (status = 200, description = "Instances retrieved successfully", body = ListInstancesResponse),
        (status = 404, description = "Schema not found", body = Value),
        (status = 500, description = "Internal server error", body = Value),
    ),
    tag = "object-model"
)]
pub async fn get_instances_by_schema(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Path(schema_id): Path<String>,
    Query(params): Query<ObjectModelQueryParams>,
) -> Result<(StatusCode, Json<ListInstancesResponse>), (StatusCode, Json<Value>)> {
    let service = InstanceService::new(state.manager.clone(), state.connections.clone());

    match service
        .get_instances_by_schema(
            &schema_id,
            &tenant_id,
            params.offset,
            params.limit,
            params.connection_id.as_deref(),
        )
        .await
    {
        Ok((instances, total_count)) => Ok((
            StatusCode::OK,
            Json(ListInstancesResponse {
                success: true,
                instances,
                total_count,
                offset: params.offset,
                limit: params.limit,
            }),
        )),
        Err(err) => Err(service_error_response(err)),
    }
}

/// Get instances by schema name
#[utoipa::path(
    get,
    path = "/api/runtime/object-model/instances/schema/name/{schema_name}",
    params(
        ("schema_name" = String, Path, description = "Schema name"),
        ("offset" = Option<i64>, Query, description = "Pagination offset (default: 0)"),
        ("limit" = Option<i64>, Query, description = "Pagination limit (default: 100)"),
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    responses(
        (status = 200, description = "Instances retrieved successfully", body = ListInstancesResponse),
        (status = 404, description = "Schema not found", body = Value),
        (status = 500, description = "Internal server error", body = Value),
    ),
    tag = "object-model"
)]
pub async fn get_instances_by_schema_name(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Path(schema_name): Path<String>,
    Query(params): Query<ObjectModelQueryParams>,
) -> Result<(StatusCode, Json<ListInstancesResponse>), (StatusCode, Json<Value>)> {
    let service = InstanceService::new(state.manager.clone(), state.connections.clone());

    match service
        .get_instances_by_schema_name(
            &schema_name,
            &tenant_id,
            params.offset,
            params.limit,
            params.connection_id.as_deref(),
        )
        .await
    {
        Ok((instances, total_count)) => Ok((
            StatusCode::OK,
            Json(ListInstancesResponse {
                success: true,
                instances,
                total_count,
                offset: params.offset,
                limit: params.limit,
            }),
        )),
        Err(err) => Err(service_error_response(err)),
    }
}

/// Filter instances with condition-based queries for a specific schema
#[utoipa::path(
    post,
    path = "/api/runtime/object-model/instances/schema/{name}/filter",
    request_body = FilterRequest,
    params(
        ("name" = String, Path, description = "Schema name"),
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    responses(
        (status = 200, description = "Instances filtered successfully", body = FilterInstancesResponse),
        (status = 400, description = "Invalid filter condition", body = Value),
        (status = 404, description = "Schema not found", body = Value),
        (status = 500, description = "Internal server error", body = Value),
    ),
    tag = "object-model"
)]
pub async fn filter_instances(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Path(schema_name): Path<String>,
    Query(params): Query<ConnectionQueryParams>,
    Json(request): Json<FilterRequest>,
) -> Result<(StatusCode, Json<FilterInstancesResponse>), (StatusCode, Json<Value>)> {
    tracing::info!(
        "Filter instances handler called for schema '{}' with request: {:?}",
        schema_name,
        request
    );

    tracing::info!("Tenant ID: {}", tenant_id);

    let offset = request.offset;
    let limit = request.limit;

    let service = InstanceService::new(state.manager.clone(), state.connections.clone());

    tracing::info!("Calling service.filter_instances_by_schema");
    match service
        .filter_instances_by_schema(
            &tenant_id,
            &schema_name,
            request,
            params.connection_id.as_deref(),
        )
        .await
    {
        Ok((instances, total_count)) => Ok((
            StatusCode::OK,
            Json(FilterInstancesResponse {
                success: true,
                instances,
                total_count,
                offset,
                limit,
            }),
        )),
        Err(err) => Err(service_error_response(err)),
    }
}

/// Aggregate instances with GROUP BY for a specific schema.
#[utoipa::path(
    post,
    path = "/api/runtime/object-model/instances/schema/{name}/aggregate",
    request_body = AggregateRequest,
    params(
        ("name" = String, Path, description = "Schema name"),
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    responses(
        (status = 200, description = "Aggregate computed successfully", body = AggregateResponse),
        (status = 400, description = "Invalid aggregate request", body = Value),
        (status = 404, description = "Schema not found", body = Value),
        (status = 500, description = "Internal server error", body = Value),
    ),
    tag = "object-model"
)]
pub async fn aggregate_instances(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Path(schema_name): Path<String>,
    Query(params): Query<ConnectionQueryParams>,
    Json(request): Json<AggregateRequest>,
) -> Result<(StatusCode, Json<AggregateResponse>), (StatusCode, Json<Value>)> {
    tracing::info!(
        "Aggregate instances handler called for schema '{}'",
        schema_name
    );

    let service = InstanceService::new(state.manager.clone(), state.connections.clone());

    match service
        .aggregate_instances_by_schema(
            &tenant_id,
            &schema_name,
            request,
            params.connection_id.as_deref(),
        )
        .await
    {
        Ok(result) => Ok((
            StatusCode::OK,
            Json(AggregateResponse {
                success: true,
                columns: result.columns,
                rows: result.rows,
                group_count: result.group_count,
                error: None,
            }),
        )),
        Err(err) => Err(service_error_response(err)),
    }
}

/// Execute a typed positional SQL query.
///
/// SQL uses native Postgres / SQLx placeholders (`$1`, `$2`, ...). Parameters
/// are bound in array order and result rows are validated against
/// `resultSchema`.
#[utoipa::path(
    post,
    path = "/api/runtime/object-model/sql/query",
    request_body = SqlQueryRequest,
    params(
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    responses(
        (status = 200, description = "SQL query executed successfully", body = SqlQueryResponse),
        (status = 400, description = "Invalid SQL query, parameter, or result schema", body = Value),
        (status = 500, description = "Database error", body = Value),
    ),
    tag = "object-model"
)]
pub async fn query_sql(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Query(params): Query<ConnectionQueryParams>,
    Json(request): Json<SqlQueryRequest>,
) -> Result<(StatusCode, Json<SqlQueryResponse>), (StatusCode, Json<Value>)> {
    let service = InstanceService::new(state.manager.clone(), state.connections.clone());

    match service
        .query_sql(&tenant_id, request, params.connection_id.as_deref())
        .await
    {
        Ok(rows) => {
            let row_count = rows.len();
            Ok((
                StatusCode::OK,
                Json(SqlQueryResponse {
                    success: true,
                    rows,
                    row_count,
                }),
            ))
        }
        Err(error) => Err(raw_sql_error_response(error)),
    }
}

/// Execute a typed positional SQL query that must return exactly one row.
#[utoipa::path(
    post,
    path = "/api/runtime/object-model/sql/query-one",
    request_body = SqlQueryRequest,
    params(
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    responses(
        (status = 200, description = "SQL query returned exactly one row", body = SqlQueryOneResponse),
        (status = 400, description = "Invalid SQL query, result schema, or cardinality", body = Value),
        (status = 500, description = "Database error", body = Value),
    ),
    tag = "object-model"
)]
pub async fn query_sql_one(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Query(params): Query<ConnectionQueryParams>,
    Json(request): Json<SqlQueryRequest>,
) -> Result<(StatusCode, Json<SqlQueryOneResponse>), (StatusCode, Json<Value>)> {
    let service = InstanceService::new(state.manager.clone(), state.connections.clone());

    match service
        .query_sql_one(&tenant_id, request, params.connection_id.as_deref())
        .await
    {
        Ok(row) => Ok((
            StatusCode::OK,
            Json(SqlQueryOneResponse { success: true, row }),
        )),
        Err(error) => Err(raw_sql_error_response(error)),
    }
}

/// Execute a positional SQL query and return raw rows without result-schema validation.
#[utoipa::path(
    post,
    path = "/api/runtime/object-model/sql/query-raw",
    request_body = SqlRawQueryRequest,
    params(
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    responses(
        (status = 200, description = "Raw SQL query executed successfully", body = SqlQueryResponse),
        (status = 400, description = "Invalid SQL query or parameter", body = Value),
        (status = 500, description = "Database error", body = Value),
    ),
    tag = "object-model"
)]
pub async fn query_sql_raw(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Query(params): Query<ConnectionQueryParams>,
    Json(request): Json<SqlRawQueryRequest>,
) -> Result<(StatusCode, Json<SqlQueryResponse>), (StatusCode, Json<Value>)> {
    let service = InstanceService::new(state.manager.clone(), state.connections.clone());

    match service
        .query_sql_raw(&tenant_id, request, params.connection_id.as_deref())
        .await
    {
        Ok(rows) => {
            let row_count = rows.len();
            Ok((
                StatusCode::OK,
                Json(SqlQueryResponse {
                    success: true,
                    rows,
                    row_count,
                }),
            ))
        }
        Err(error) => Err(raw_sql_error_response(error)),
    }
}

/// Execute a positional SQL command and return rows affected.
#[utoipa::path(
    post,
    path = "/api/runtime/object-model/sql/execute",
    request_body = SqlExecuteRequest,
    params(
        ("connectionId" = Option<String>, Query, description = "Optional connection ID for database selection")
    ),
    responses(
        (status = 200, description = "SQL command executed successfully", body = SqlExecuteResponse),
        (status = 400, description = "Invalid SQL command or parameter", body = Value),
        (status = 500, description = "Database error", body = Value),
    ),
    tag = "object-model"
)]
pub async fn execute_sql(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(state): State<Arc<ObjectModelState>>,
    Query(params): Query<ConnectionQueryParams>,
    Json(request): Json<SqlExecuteRequest>,
) -> Result<(StatusCode, Json<SqlExecuteResponse>), (StatusCode, Json<Value>)> {
    let service = InstanceService::new(state.manager.clone(), state.connections.clone());
    let sql_text = request.sql.clone();

    match service
        .execute_sql(&tenant_id, request, params.connection_id.as_deref())
        .await
    {
        Ok(rows_affected) => {
            if !is_read_only_sql(&sql_text) {
                emit_tables_affected_by_sql(&state, &tenant_id, &sql_text, rows_affected).await;
            }
            Ok((
                StatusCode::OK,
                Json(SqlExecuteResponse {
                    success: true,
                    rows_affected,
                }),
            ))
        }
        Err(error) => Err(raw_sql_error_response(error)),
    }
}

pub(crate) async fn emit_table_changed(
    state: &ObjectModelState,
    tenant_id: &str,
    table_ref: &str,
    prev_space_id: Option<&str>,
    prev_tags: &[String],
) {
    if let Some(engine) = &state.engine
        && let Some(bus) = engine.live_bus()
    {
        crate::api::services::live_events::publish_table_changed(
            &state.pool,
            engine.as_ref(),
            bus.as_ref(),
            tenant_id,
            table_ref,
            prev_space_id,
            prev_tags,
        )
        .await;
    }
}

async fn emit_table_deleted(
    state: &ObjectModelState,
    tenant_id: &str,
    prev_space_id: Option<&str>,
    prev_tags: &[String],
) {
    if let Some(engine) = &state.engine
        && let Some(bus) = engine.live_bus()
    {
        crate::api::services::live_events::publish_table_deleted(
            &state.pool,
            engine.as_ref(),
            bus.as_ref(),
            tenant_id,
            prev_space_id,
            prev_tags,
        )
        .await;
    }
}

async fn load_table_placement(
    pool: &PgPool,
    tenant_id: &str,
    schema_id: &str,
) -> Option<(Option<String>, Vec<String>)> {
    let row: Option<(Option<String>, Value)> = sqlx::query_as(
        "SELECT space_id, COALESCE(tags, '[]'::jsonb) \
         FROM object_schema_placements \
         WHERE tenant_id = $1 AND schema_id = $2",
    )
    .bind(tenant_id)
    .bind(schema_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    row.map(|(space_id, tags_val)| {
        let tags = serde_json::from_value(tags_val).unwrap_or_default();
        (space_id, tags)
    })
}

fn is_read_only_sql(sql: &str) -> bool {
    let first = sql.split_whitespace().next().unwrap_or("");
    matches!(
        first.to_ascii_uppercase().as_str(),
        "SELECT" | "WITH" | "EXPLAIN" | "SHOW" | "VALUES"
    )
}

async fn emit_tables_affected_by_sql(
    state: &ObjectModelState,
    tenant_id: &str,
    sql_text: &str,
    rows_affected: u64,
) {
    let Some(engine) = &state.engine else {
        return;
    };
    if engine.live_bus().is_none() {
        return;
    }
    let schema_service = crate::api::services::object_model::SchemaService::new(
        state.manager.clone(),
        state.connections.clone(),
    );
    let Ok((tables, _total)) = schema_service.list_schemas(tenant_id, 0, 500, None).await else {
        return;
    };
    let lower_sql = sql_text.to_ascii_lowercase();
    let matched: Vec<String> = tables
        .iter()
        .filter(|t| {
            (!t.table_name.is_empty() && lower_sql.contains(&t.table_name.to_ascii_lowercase()))
                || (!t.name.is_empty() && lower_sql.contains(&t.name.to_ascii_lowercase()))
        })
        .map(|t| t.id.clone())
        .collect();
    if !matched.is_empty() {
        for id in matched {
            emit_table_changed(state, tenant_id, &id, None, &[]).await;
        }
    } else if rows_affected > 0 {
        for t in tables {
            emit_table_changed(state, tenant_id, &t.id, None, &[]).await;
        }
    }
}

fn service_error_response(error: ServiceError) -> (StatusCode, Json<Value>) {
    match error {
        ServiceError::NotFound(msg) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "success": false,
                "error": "not_found",
                "code": "not_found",
                "message": msg
            })),
        ),
        ServiceError::ValidationError(msg) => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "success": false,
                "error": "validation_error",
                "code": "validation_error",
                "message": msg
            })),
        ),
        ServiceError::Conflict(msg) => (
            StatusCode::CONFLICT,
            Json(json!({
                "success": false,
                "error": "conflict",
                "code": "conflict",
                "message": msg
            })),
        ),
        ServiceError::DatabaseError(msg) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "success": false,
                "error": "internal_error",
                "code": "internal_error",
                "message": msg
            })),
        ),
    }
}

/// Status-coded error mapping for the raw-SQL routes (shared with the
/// internal workflow-facing SQL handlers, which deliberately deviate from
/// the internal 200-envelope pattern so agent-side `check_status` sees
/// real status codes).
pub(crate) fn raw_sql_error_response(error: ServiceError) -> (StatusCode, Json<Value>) {
    match error {
        ServiceError::ValidationError(msg) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"success": false, "error": msg, "code": msg, "message": msg})),
        ),
        ServiceError::NotFound(msg) => (
            StatusCode::NOT_FOUND,
            Json(json!({"success": false, "error": msg, "code": msg, "message": msg})),
        ),
        ServiceError::Conflict(msg) => (
            StatusCode::CONFLICT,
            Json(json!({"success": false, "error": msg, "code": msg, "message": msg})),
        ),
        ServiceError::DatabaseError(msg) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"success": false, "error": msg, "code": msg, "message": msg})),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use axum::routing::get;
    use tower::ServiceExt;

    fn test_state() -> Arc<ObjectModelState> {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(50))
            .connect_lazy("postgresql://localhost:1/unused")
            .unwrap();
        let connections = Arc::new(runtara_connections::ConnectionsFacade::new(
            runtara_connections::ConnectionsState::from_config(
                runtara_connections::ConnectionsConfig {
                    sealed: runtara_connections::sealed::SealedCredentials::for_tests(),
                    agent_access: Arc::new(runtara_connections::EveryAgent),
                    db_pool: pool.clone(),
                    redis_manager: None,
                    public_base_url: "http://localhost".to_string(),
                    oauth_complete_url: None,
                    http_client: reqwest::Client::new(),
                    cipher: Arc::new(runtara_connections::crypto::noop::NoOpCipher),
                    compatibility: Arc::new(runtara_connections::IntegrationCompatibility::new(
                        Default::default(),
                    )),
                    agent_catalog: Arc::new(runtara_dsl::agent_meta::AgentCatalog::from_agents(
                        Vec::new(),
                    )),
                    connection_events: None,
                    oauth: Default::default(),
                    host_hooks: None,
                },
            ),
        ));
        Arc::new(ObjectModelState {
            manager: Arc::new(ObjectStoreManager::new()),
            pool,
            connections,
            events: ProductEventSink::new(tokio::sync::mpsc::channel(4).0),
            engine: None,
        })
    }

    fn assert_uniform_error(status: StatusCode, body: &Value, expected_status: StatusCode) {
        assert_eq!(status, expected_status, "unexpected status for {body}");
        assert_eq!(body["success"], json!(false), "body={body}");
        let error = body["error"].as_str().expect("error must be string");
        let code = body["code"].as_str().expect("code must be string");
        let message = body["message"].as_str().expect("message must be string");
        assert!(!error.is_empty());
        assert_eq!(error, code);
        assert!(!message.is_empty());
    }

    #[test]
    fn service_and_raw_sql_error_envelopes_include_error_code_and_message() {
        for (err, expected_status, expected_code) in [
            (
                ServiceError::NotFound("Schema not found".into()),
                StatusCode::NOT_FOUND,
                "not_found",
            ),
            (
                ServiceError::ValidationError("Bad field".into()),
                StatusCode::BAD_REQUEST,
                "validation_error",
            ),
            (
                ServiceError::Conflict("Duplicate name".into()),
                StatusCode::CONFLICT,
                "conflict",
            ),
            (
                ServiceError::DatabaseError("DB down".into()),
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
            ),
        ] {
            let (status, Json(body)) = service_error_response(err);
            assert_uniform_error(status, &body, expected_status);
            assert_eq!(body["code"], expected_code);
        }

        let (raw_status, Json(raw_body)) =
            raw_sql_error_response(ServiceError::ValidationError("read-only 25006".into()));
        assert_uniform_error(raw_status, &raw_body, StatusCode::BAD_REQUEST);
        assert!(raw_body["error"].as_str().unwrap().contains("read-only"));
    }

    #[tokio::test]
    async fn object_model_http_handlers_return_uniform_error_envelopes() {
        let state = test_state();
        let app = axum::Router::new()
            .route(
                "/api/runtime/object-model/schemas",
                get(list_schemas).post(create_schema),
            )
            .route(
                "/api/runtime/object-model/schemas/{id}",
                get(get_schema_by_id)
                    .put(update_schema)
                    .delete(delete_schema),
            )
            .route(
                "/api/runtime/object-model/instances/{schema_id}/{instance_id}",
                get(get_instance_by_id)
                    .put(update_instance)
                    .delete(delete_instance),
            )
            .layer(axum::middleware::from_fn(
                |mut req: axum::extract::Request, next: axum::middleware::Next| async move {
                    req.extensions_mut().insert(AuthContext::new(
                        "t1".to_string(),
                        "u1".to_string(),
                        crate::auth::AuthMethod::ApiKey,
                    ));
                    req.extensions_mut()
                        .insert(crate::product_events::EventSource::Api);
                    next.run(req).await
                },
            ))
            .with_state(state);

        // 1. list_schemas DB failure -> 500 with error + code + message
        let resp = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("GET")
                    .uri("/api/runtime/object-model/schemas")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let body: Value =
            serde_json::from_slice(&to_bytes(resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
        assert_uniform_error(status, &body, StatusCode::INTERNAL_SERVER_ERROR);

        // 2. list_schemas?view=summary without engine -> 503 with error + code + message
        let resp_summary = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("GET")
                    .uri("/api/runtime/object-model/schemas?view=summary")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status_summary = resp_summary.status();
        let body_summary: Value =
            serde_json::from_slice(&to_bytes(resp_summary.into_body(), 64 * 1024).await.unwrap())
                .unwrap();
        assert_uniform_error(
            status_summary,
            &body_summary,
            StatusCode::SERVICE_UNAVAILABLE,
        );

        // 3. get_instance_by_id error -> 500 with error + code + message
        let resp_inst = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("GET")
                    .uri("/api/runtime/object-model/instances/s1/i1")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status_inst = resp_inst.status();
        let body_inst: Value =
            serde_json::from_slice(&to_bytes(resp_inst.into_body(), 64 * 1024).await.unwrap())
                .unwrap();
        assert_uniform_error(status_inst, &body_inst, StatusCode::INTERNAL_SERVER_ERROR);

        // 4. get_schema_by_id error -> 500 with error + code + message
        let resp_schema = app
            .oneshot(
                axum::http::Request::builder()
                    .method("GET")
                    .uri("/api/runtime/object-model/schemas/s1")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status_schema = resp_schema.status();
        let body_schema: Value =
            serde_json::from_slice(&to_bytes(resp_schema.into_body(), 64 * 1024).await.unwrap())
                .unwrap();
        assert_uniform_error(
            status_schema,
            &body_schema,
            StatusCode::INTERNAL_SERVER_ERROR,
        );
    }
}

//! Connection API Handlers
//!
//! Thin HTTP handlers that delegate to ConnectionService
//! SECURITY: All handlers exclude connection_parameters from responses

use axum::{
    extract::{Path, Query, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;

use crate::config::ConnectionsState;
use crate::crypto::CredentialCipher;
use crate::error::ConnectionsError;
use crate::facade::ConnectionsFacade;
use crate::integration_compatibility::IntegrationCompatibility;
use crate::repository::connections::ConnectionRepository;
use crate::resolution::{ConnectionDescriptor, ConnectionResourcePage, ConnectionResourceRequest};
use crate::service::connections::{ConnectionService, ServiceError};
use crate::service::rate_limits::RateLimitService;
use crate::types::*;

/// Create a new connection
#[cfg_attr(feature = "utoipa", utoipa::path(
    post,
    path = "/api/runtime/connections",
    request_body = CreateConnectionRequest,
    responses(
        (status = 201, description = "Connection created successfully", body = CreateConnectionResponse),
        (status = 400, description = "Invalid request", body = ErrorResponse),
        (status = 409, description = "Connection with this title already exists, or `OFFER_STALE`: the offer its secrets were sealed under no longer stands", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "connections-controller"
))]
#[allow(clippy::too_many_arguments)] // axum extractors
pub async fn create_connection_handler(
    crate::tenant::TenantId(tenant_id): crate::tenant::TenantId,
    State(pool): State<PgPool>,
    State(cipher): State<Arc<dyn CredentialCipher>>,
    State(compatibility): State<Arc<IntegrationCompatibility>>,
    State(events): State<crate::events::ConnectionEvents>,
    State(oauth): State<crate::config::OAuthOptions>,
    State(agent_access): State<Arc<dyn crate::config::AgentAccess>>,
    State(sealed): State<Arc<crate::sealed::SealedCredentials>>,
    State(host_hooks): State<Arc<dyn crate::config::ConnectionHostHooks>>,
    payload: Result<Json<CreateConnectionRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<CreateConnectionResponse>), (StatusCode, Json<Value>)> {
    let Json(payload) = payload.map_err(json_rejection_error)?;
    // A connection type an agent declared exists only for the tenants that
    // may use one of its agents; for any other it is an unknown type.
    if let Some(integration_id) = payload.integration_id.as_deref()
        && runtara_agents::derived::find(integration_id).is_some()
        && !crate::config::connection_type_offered(
            agent_access.as_ref(),
            &tenant_id,
            integration_id,
        )
    {
        return Err(service_error_response(
            ServiceError::UnknownType(format!("Connection type '{integration_id}' not found")),
            "Failed to create connection",
        ));
    }
    // Create service with repository
    let repository = Arc::new(ConnectionRepository::new(pool, cipher.clone()));
    let service = ConnectionService::new(repository, compatibility, sealed)
        .with_oauth(&oauth)
        .with_host_hooks(host_hooks);

    // Capture the integration id before `payload` is consumed by the service.
    let integration = payload.integration_id.clone();
    match service.create_connection(payload, &tenant_id).await {
        Ok(connection_id) => {
            crate::events::emit(
                &events,
                Some(&tenant_id),
                crate::events::ConnectionLifecycleEvent::Created {
                    connection_id: connection_id.clone(),
                    integration,
                },
            );
            Ok((
                StatusCode::CREATED,
                Json(CreateConnectionResponse {
                    success: true,
                    message: "Connection created successfully".to_string(),
                    connection_id,
                }),
            ))
        }
        Err(err) => Err(service_error_response(err, "Failed to create connection")),
    }
}

fn json_rejection_error(err: JsonRejection) -> (StatusCode, Json<Value>) {
    match err {
        JsonRejection::JsonDataError(data_err) => {
            let msg = data_err.body_text();
            let code = if msg.contains("missing field `title`") {
                "invalid_title"
            } else {
                "invalid_request"
            };
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({
                    "success": false,
                    "error": code,
                    "code": code,
                    "message": msg
                })),
            )
        }
        JsonRejection::JsonSyntaxError(syntax_err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "success": false,
                "error": "invalid_json",
                "code": "invalid_json",
                "message": syntax_err.body_text()
            })),
        ),
        other => (
            other.status(),
            Json(json!({
                "success": false,
                "error": "invalid_request",
                "code": "invalid_request",
                "message": other.body_text()
            })),
        ),
    }
}

fn host_invalid_code(msg: &str) -> &'static str {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("tag") {
        "invalid_tags"
    } else if lower.contains("space") {
        "invalid_space"
    } else {
        "validation_error"
    }
}

fn validation_error_code(msg: &str) -> &'static str {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("tag") {
        "invalid_tags"
    } else if lower.contains("space") {
        "invalid_space"
    } else if lower.contains("data.")
        || lower.contains("parameter")
        || lower.contains("field")
        || lower.contains("url")
        || lower.contains("sslmode")
        || lower.contains("pem")
    {
        "invalid_parameter"
    } else {
        "validation_error"
    }
}

fn conflict_error_code(msg: &str) -> &'static str {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("title") {
        "duplicate_title"
    } else if lower.contains("changed since") || lower.contains("version") {
        "version_conflict"
    } else if lower.contains("already exists") {
        "already_exists"
    } else {
        "conflict"
    }
}

fn host_hook_error_response(err: crate::config::ConnectionHostError) -> (StatusCode, Json<Value>) {
    match err {
        crate::config::ConnectionHostError::NotFound(msg) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "success": false,
                "error": "not_found",
                "code": "not_found",
                "message": msg
            })),
        ),
        crate::config::ConnectionHostError::Invalid(msg) => {
            let code = host_invalid_code(&msg);
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({
                    "success": false,
                    "error": code,
                    "code": code,
                    "message": msg
                })),
            )
        }
        crate::config::ConnectionHostError::Internal(msg) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "success": false,
                "error": "INTERNAL_ERROR",
                "code": "INTERNAL_ERROR",
                "message": msg
            })),
        ),
    }
}

fn service_error_response(error: ServiceError, _fallback_msg: &str) -> (StatusCode, Json<Value>) {
    match error {
        ServiceError::ValidationError(msg) => {
            let code = validation_error_code(&msg);
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({
                    "success": false,
                    "error": code,
                    "code": code,
                    "message": msg
                })),
            )
        }
        ServiceError::InvalidTitle(msg) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "success": false,
                "error": "invalid_title",
                "code": "invalid_title",
                "message": msg
            })),
        ),
        ServiceError::UnknownType(msg) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "success": false,
                "error": "unknown_type",
                "code": "unknown_type",
                "message": msg
            })),
        ),
        ServiceError::MissingField(msg) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "success": false,
                "error": "missing_field",
                "code": "missing_field",
                "message": msg
            })),
        ),
        ServiceError::SecretNotSealed(msg) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "success": false,
                "error": "secret_not_sealed",
                "code": "secret_not_sealed",
                "message": msg
            })),
        ),
        ServiceError::DuplicateTitle(msg) => (
            StatusCode::CONFLICT,
            Json(json!({
                "success": false,
                "error": "duplicate_title",
                "code": "duplicate_title",
                "message": msg
            })),
        ),
        ServiceError::NotFound(msg) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "success": false,
                "error": "not_found",
                "code": "not_found",
                "message": msg
            })),
        ),
        ServiceError::Conflict(msg) => {
            let code = conflict_error_code(&msg);
            (
                StatusCode::CONFLICT,
                Json(json!({
                    "success": false,
                    "error": code,
                    "code": code,
                    "message": msg
                })),
            )
        }
        ServiceError::StaleOffer(msg) => stale_offer(msg),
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

/// The answer to a save whose secrets were sealed under an offer that no
/// longer stands: a conflict the caller settles by asking for a new offer
/// and sealing again, told from any other by its `error`.
fn stale_offer(message: String) -> (StatusCode, Json<Value>) {
    (
        StatusCode::CONFLICT,
        Json(json!({
            "success": false,
            "error": "OFFER_STALE",
            "code": "OFFER_STALE",
            "message": message
        })),
    )
}

fn offer_error(error: ServiceError) -> (StatusCode, Json<Value>) {
    if matches!(error, ServiceError::DatabaseError(_)) {
        tracing::error!(error = ?error, "could not make an offer");
    }
    service_error_response(error, "Failed to make an offer")
}

/// What to seal a new connection's secrets under
///
/// Takes the request that will create the connection, with `{"$entered":
/// true}` in place of each secret and no `sealedSecrets`. Answers with seal's
/// offer and the id the connection will have. The secrets are sealed under
/// the offer as one JSON object of field name to value, and the same request
/// is then saved with that envelope as `sealedSecrets` and the id as
/// `connectionId`.
#[cfg_attr(feature = "utoipa", utoipa::path(
    post,
    path = "/api/runtime/connections/offer",
    request_body = CreateConnectionRequest,
    responses(
        (status = 200, description = "The offer to seal the secrets under", body = ConnectionOfferResponse),
        (status = 400, description = "Invalid request, or a secret sent readable", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "connections-controller"
))]
#[allow(clippy::too_many_arguments)] // axum extractors
pub async fn offer_for_create_handler(
    crate::tenant::TenantId(tenant_id): crate::tenant::TenantId,
    State(pool): State<PgPool>,
    State(cipher): State<Arc<dyn CredentialCipher>>,
    State(compatibility): State<Arc<IntegrationCompatibility>>,
    State(oauth): State<crate::config::OAuthOptions>,
    State(agent_access): State<Arc<dyn crate::config::AgentAccess>>,
    State(sealed): State<Arc<crate::sealed::SealedCredentials>>,
    State(host_hooks): State<Arc<dyn crate::config::ConnectionHostHooks>>,
    payload: Result<Json<CreateConnectionRequest>, JsonRejection>,
) -> Result<Json<ConnectionOfferResponse>, (StatusCode, Json<Value>)> {
    let Json(payload) = payload.map_err(json_rejection_error)?;
    // As create: a type an agent declared exists only for its tenants.
    if let Some(integration_id) = payload.integration_id.as_deref()
        && runtara_agents::derived::find(integration_id).is_some()
        && !crate::config::connection_type_offered(
            agent_access.as_ref(),
            &tenant_id,
            integration_id,
        )
    {
        return Err(service_error_response(
            ServiceError::UnknownType(format!("Connection type '{integration_id}' not found")),
            "Failed to make an offer",
        ));
    }
    if payload.sealed_secrets.is_some() {
        return Err(offer_error(ServiceError::ValidationError(
            "an offer is asked for before the secrets are sealed: leave sealedSecrets out"
                .to_string(),
        )));
    }
    let repository = Arc::new(ConnectionRepository::new(pool, cipher.clone()));
    let service = ConnectionService::new(repository, compatibility, sealed)
        .with_oauth(&oauth)
        .with_host_hooks(host_hooks);
    service
        .offer_for_create(payload, &tenant_id)
        .await
        .map(Json)
        .map_err(offer_error)
}

/// What to seal the secrets an update enters under
///
/// Takes the request that will update the connection, with `{"$entered":
/// true}` in place of each secret and no `sealedSecrets`. The secrets are
/// sealed under the offer as one JSON object of field name to value, and the
/// same request is then saved with that envelope as `sealedSecrets`.
#[cfg_attr(feature = "utoipa", utoipa::path(
    post,
    path = "/api/runtime/connections/{id}/offer",
    request_body = UpdateConnectionRequest,
    params(
        ("id" = String, Path, description = "Connection ID")
    ),
    responses(
        (status = 200, description = "The offer to seal the secrets under", body = ConnectionOfferResponse),
        (status = 400, description = "Invalid request, or a secret sent readable", body = ErrorResponse),
        (status = 404, description = "Connection not found", body = ErrorResponse),
        (status = 409, description = "Connection changed since it was opened", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "connections-controller"
))]
#[allow(clippy::too_many_arguments)] // axum extractors
pub async fn offer_for_update_handler(
    crate::tenant::TenantId(tenant_id): crate::tenant::TenantId,
    State(pool): State<PgPool>,
    State(cipher): State<Arc<dyn CredentialCipher>>,
    State(compatibility): State<Arc<IntegrationCompatibility>>,
    State(oauth): State<crate::config::OAuthOptions>,
    State(sealed): State<Arc<crate::sealed::SealedCredentials>>,
    State(host_hooks): State<Arc<dyn crate::config::ConnectionHostHooks>>,
    Path(id): Path<String>,
    payload: Result<Json<UpdateConnectionRequest>, JsonRejection>,
) -> Result<Json<ConnectionOfferResponse>, (StatusCode, Json<Value>)> {
    let Json(payload) = payload.map_err(json_rejection_error)?;
    if payload.sealed_secrets.is_some() {
        return Err(offer_error(ServiceError::ValidationError(
            "an offer is asked for before the secrets are sealed: leave sealedSecrets out"
                .to_string(),
        )));
    }
    let repository = Arc::new(ConnectionRepository::new(pool, cipher.clone()));
    let service = ConnectionService::new(repository, compatibility, sealed)
        .with_oauth(&oauth)
        .with_host_hooks(host_hooks);
    service
        .offer_for_update(&id, &tenant_id, payload)
        .await
        .map(Json)
        .map_err(offer_error)
}

/// List all connections for a tenant
/// SECURITY: Does NOT return connection_parameters field
#[cfg_attr(feature = "utoipa", utoipa::path(
    get,
    path = "/api/runtime/connections",
    params(
        ("integrationId" = Option<String>, Query, description = "Filter by integration ID (connection type identifier)"),
        ("status" = Option<String>, Query, description = "Filter by status (UNKNOWN, ACTIVE, REQUIRES_RECONNECTION, INVALID_CREDENTIALS, PENDING_CONFIRMATION)"),
        ("includeRateLimitStats" = Option<bool>, Query, description = "Include rate limit statistics for each connection"),
        ("interval" = Option<String>, Query, description = "Time interval for rate limit stats: 1h, 24h, 7d, 30d (default: 24h)")
    ),
    responses(
        (status = 200, description = "List of connections (without sensitive connection_parameters)", body = ListConnectionsResponse),
        (status = 400, description = "Invalid interval parameter", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "connections-controller"
))]
#[allow(clippy::too_many_arguments)] // axum extractors
pub async fn list_connections_handler(
    crate::tenant::TenantId(tenant_id): crate::tenant::TenantId,
    State(pool): State<PgPool>,
    State(sealed): State<Arc<crate::sealed::SealedCredentials>>,
    State(cipher): State<Arc<dyn CredentialCipher>>,
    State(compatibility): State<Arc<IntegrationCompatibility>>,
    State(host_hooks): State<Arc<dyn crate::config::ConnectionHostHooks>>,
    Query(params): Query<ListConnectionsQuery>,
) -> Result<Response, (StatusCode, Json<Value>)> {
    if params.view.as_deref() == Some("summary") {
        let query = crate::config::ConnectionSummaryQuery {
            space_id: params.space_id,
            cut: params.cut,
            deep: params.deep,
            q: params.q,
            flag: params.flag,
            sort: params.sort,
            page: params.page,
            size: params.size,
        };
        if let Some(payload) = host_hooks
            .list_connection_summaries(&tenant_id, query.clone())
            .await
            .map_err(host_hook_error_response)?
        {
            return Ok((StatusCode::OK, Json(payload)).into_response());
        }
        let size = query.size.unwrap_or(50).clamp(1, 200);
        let page = query.page.unwrap_or(0);
        return Ok((
            StatusCode::OK,
            Json(json!({
                "success": true,
                "data": {
                    "content": [],
                    "number": page,
                    "size": size,
                    "totalElements": 0,
                    "totalPages": 0,
                    "first": page == 0,
                    "last": true,
                    "numberOfElements": 0
                }
            })),
        )
            .into_response());
    }

    // Create service with repository
    let repository = Arc::new(ConnectionRepository::new(pool.clone(), cipher.clone()));
    let service = ConnectionService::new(repository.clone(), compatibility, sealed);

    match service
        .list_connections(&tenant_id, params.integration_id, params.status)
        .await
    {
        Ok(mut connections) => {
            // Optionally fetch rate limit stats
            if params.include_rate_limit_stats && !connections.is_empty() {
                let interval = if params.interval.is_empty() {
                    "24h"
                } else {
                    &params.interval
                };

                // Validate interval
                if let Err(crate::service::rate_limits::ServiceError::DatabaseError(msg)) =
                    RateLimitService::parse_interval(interval)
                {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        Json(json!({
                            "success": false,
                            "error": "INVALID_INTERVAL",
                            "code": "INVALID_INTERVAL",
                            "message": msg
                        })),
                    ));
                }

                let connection_ids: Vec<String> =
                    connections.iter().map(|c| c.id.clone()).collect();
                let rate_limit_service = RateLimitService::with_db_pool(repository, pool);

                match rate_limit_service
                    .get_period_stats_for_connections(&tenant_id, &connection_ids, interval)
                    .await
                {
                    Ok(stats_map) => {
                        for conn in &mut connections {
                            conn.rate_limit_stats = stats_map.get(&conn.id).cloned();
                        }
                    }
                    Err(e) => {
                        // Log error but don't fail the request - stats are optional
                        tracing::warn!("Failed to fetch rate limit stats: {:?}", e);
                    }
                }
            }

            let count = connections.len();
            Ok(Json(ListConnectionsResponse {
                success: true,
                connections,
                count,
            })
            .into_response())
        }
        Err(err) => Err(service_error_response(err, "Failed to fetch connections")),
    }
}

/// Get a single connection by ID
/// SECURITY: Does NOT return connection_parameters field
#[cfg_attr(feature = "utoipa", utoipa::path(
    get,
    path = "/api/runtime/connections/{id}",
    params(
        ("id" = String, Path, description = "Connection ID"),
        GetConnectionQuery
    ),
    responses(
        (status = 200, description = "Connection details (without sensitive connection_parameters)", body = ConnectionResponse),
        (status = 404, description = "Connection not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "connections-controller"
))]
#[allow(clippy::too_many_arguments)] // axum extractors
pub async fn get_connection_handler(
    crate::tenant::TenantId(tenant_id): crate::tenant::TenantId,
    State(pool): State<PgPool>,
    State(sealed): State<Arc<crate::sealed::SealedCredentials>>,
    State(cipher): State<Arc<dyn CredentialCipher>>,
    State(compatibility): State<Arc<IntegrationCompatibility>>,
    State(host_hooks): State<Arc<dyn crate::config::ConnectionHostHooks>>,
    Path(id): Path<String>,
    Query(_query): Query<GetConnectionQuery>,
) -> Result<Json<ConnectionResponse>, (StatusCode, Json<Value>)> {
    // Create service with repository
    let repository = Arc::new(ConnectionRepository::new(pool, cipher.clone()));
    let service = ConnectionService::new(repository, compatibility, sealed);

    match service.get_connection(&id, &tenant_id).await {
        Ok(mut connection) => {
            let used_by = host_hooks
                .connection_used_by(&tenant_id, &id)
                .await
                .map_err(host_hook_error_response)?;
            connection.used_by = Some(used_by);
            Ok(Json(ConnectionResponse {
                success: true,
                connection,
            }))
        }
        Err(err) => Err(service_error_response(err, "Failed to fetch connection")),
    }
}

/// Get connection overview (R4 compat: connection summary + usedBy workflows)
#[cfg_attr(feature = "utoipa", utoipa::path(
    get,
    path = "/api/runtime/connections/{id}/overview",
    params(
        ("id" = String, Path, description = "Connection ID")
    ),
    responses(
        (status = 200, description = "Connection overview retrieved successfully", body = Value),
        (status = 404, description = "Connection not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "connections-controller"
))]
pub async fn get_connection_overview_handler(
    crate::tenant::TenantId(tenant_id): crate::tenant::TenantId,
    State(host_hooks): State<Arc<dyn crate::config::ConnectionHostHooks>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    match host_hooks
        .connection_overview(&tenant_id, &id)
        .await
        .map_err(host_hook_error_response)?
    {
        Some(payload) => Ok(Json(payload)),
        None => Err((
            StatusCode::NOT_FOUND,
            Json(json!({
                "success": false,
                "error": "not_found",
                "code": "not_found",
                "message": "Connection not found"
            })),
        )),
    }
}

/// Resolve a connection to its non-secret runtime/editor descriptor.
#[cfg_attr(feature = "utoipa", utoipa::path(
    get,
    path = "/api/runtime/connections/{id}/metadata",
    params(("id" = String, Path, description = "Connection ID")),
    responses(
        (status = 200, description = "Safe connection metadata", body = ConnectionDescriptor),
        (status = 404, description = "Connection not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "connections-controller"
))]
pub async fn get_connection_metadata_handler(
    crate::tenant::TenantId(tenant_id): crate::tenant::TenantId,
    State(state): State<ConnectionsState>,
    Path(connection_id): Path<String>,
) -> Result<Json<ConnectionDescriptor>, (StatusCode, Json<Value>)> {
    describe_connection(&state, &tenant_id, &connection_id).await
}

/// Enumerate a resource exposed by a tenant-owned connection.
#[cfg_attr(feature = "utoipa", utoipa::path(
    post,
    path = "/api/runtime/connections/{id}/resources",
    request_body = ConnectionResourceRequest,
    params(("id" = String, Path, description = "Connection ID")),
    responses(
        (status = 200, description = "Normalized connection resources", body = ConnectionResourcePage),
        (status = 400, description = "Unsupported resource", body = ErrorResponse),
        (status = 404, description = "Connection not found", body = ErrorResponse),
        (status = 502, description = "Provider discovery failed", body = ErrorResponse)
    ),
    tag = "connections-controller"
))]
pub async fn resolve_connection_resource_handler(
    crate::tenant::TenantId(tenant_id): crate::tenant::TenantId,
    State(state): State<ConnectionsState>,
    Path(connection_id): Path<String>,
    Json(request): Json<ConnectionResourceRequest>,
) -> Result<Json<ConnectionResourcePage>, (StatusCode, Json<Value>)> {
    resolve_connection_resource(&state, &tenant_id, &connection_id, &request).await
}

/// Update a connection
#[cfg_attr(feature = "utoipa", utoipa::path(
    put,
    path = "/api/runtime/connections/{id}",
    request_body = UpdateConnectionRequest,
    params(
        ("id" = String, Path, description = "Connection ID")
    ),
    responses(
        (status = 200, description = "Connection updated successfully", body = ConnectionResponse),
        (status = 404, description = "Connection not found", body = ErrorResponse),
        (status = 409, description = "Connection changed or title already exists, or `OFFER_STALE`: the offer its secrets were sealed under no longer stands", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "connections-controller"
))]
#[allow(clippy::too_many_arguments)] // axum extractors
pub async fn update_connection_handler(
    crate::tenant::TenantId(tenant_id): crate::tenant::TenantId,
    State(pool): State<PgPool>,
    State(cipher): State<Arc<dyn CredentialCipher>>,
    State(compatibility): State<Arc<IntegrationCompatibility>>,
    State(oauth): State<crate::config::OAuthOptions>,
    State(sealed): State<Arc<crate::sealed::SealedCredentials>>,
    State(host_hooks): State<Arc<dyn crate::config::ConnectionHostHooks>>,
    Path(id): Path<String>,
    payload: Result<Json<UpdateConnectionRequest>, JsonRejection>,
) -> Result<Json<ConnectionResponse>, (StatusCode, Json<Value>)> {
    let Json(payload) = payload.map_err(json_rejection_error)?;
    // Create service with repository
    let repository = Arc::new(ConnectionRepository::new(pool, cipher.clone()));
    let service = ConnectionService::new(repository, compatibility, sealed)
        .with_oauth(&oauth)
        .with_host_hooks(host_hooks);

    match service.update_connection(&id, &tenant_id, payload).await {
        Ok(connection) => Ok(Json(ConnectionResponse {
            success: true,
            connection,
        })),
        Err(err) => Err(service_error_response(err, "Failed to update connection")),
    }
}

/// Delete a connection
#[cfg_attr(feature = "utoipa", utoipa::path(
    delete,
    path = "/api/runtime/connections/{id}",
    params(
        ("id" = String, Path, description = "Connection ID")
    ),
    responses(
        (status = 200, description = "Connection deleted successfully", body = DeleteConnectionResponse),
        (status = 404, description = "Connection not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "connections-controller"
))]
#[allow(clippy::too_many_arguments)] // axum extractors
pub async fn delete_connection_handler(
    crate::tenant::TenantId(tenant_id): crate::tenant::TenantId,
    State(pool): State<PgPool>,
    State(sealed): State<Arc<crate::sealed::SealedCredentials>>,
    State(cipher): State<Arc<dyn CredentialCipher>>,
    State(compatibility): State<Arc<IntegrationCompatibility>>,
    State(events): State<crate::events::ConnectionEvents>,
    State(oauth): State<crate::config::OAuthOptions>,
    State(host_hooks): State<Arc<dyn crate::config::ConnectionHostHooks>>,
    Path(id): Path<String>,
) -> Result<Json<DeleteConnectionResponse>, (StatusCode, Json<Value>)> {
    // Create service with repository
    let repository = Arc::new(ConnectionRepository::new(pool, cipher.clone()));
    let service = ConnectionService::new(repository, compatibility, sealed)
        .with_oauth(&oauth)
        .with_host_hooks(host_hooks);

    match service.delete_connection(&id, &tenant_id).await {
        Ok(()) => {
            crate::events::emit(
                &events,
                Some(&tenant_id),
                crate::events::ConnectionLifecycleEvent::Deleted {
                    connection_id: id.clone(),
                },
            );
            Ok(Json(DeleteConnectionResponse {
                success: true,
                message: "Connection deleted successfully".to_string(),
            }))
        }
        Err(err) => Err(service_error_response(err, "Failed to delete connection")),
    }
}

/// Get connections by operator name
///
/// Automatically searches for connections that match the operator using:
/// - Direct match: connection_type = operatorName (case-insensitive)
/// - Integration match: integration_id IN operator.integrationIds
///
/// For example, "Shopify" operator finds connections with:
/// - connection_type = "shopify" (direct Shopify connections)
/// - integration_id = "shopify_access_token" (HTTP connections for Shopify)
///
/// The operator's supported integration_ids are automatically looked up from the operator registry.
///
/// SECURITY: Does NOT return connection_parameters field
#[cfg_attr(feature = "utoipa", utoipa::path(
    get,
    path = "/api/runtime/connections/operator/{operatorName}",
    params(
        ("operatorName" = String, Path, description = "Operator name (e.g., 'HTTP', 'Shopify', 'MCP')"),
        ("status" = Option<String>, Query, description = "Filter by status (UNKNOWN, ACTIVE, REQUIRES_RECONNECTION, INVALID_CREDENTIALS, PENDING_CONFIRMATION)")
    ),
    responses(
        (status = 200, description = "List of connections for the operator (without sensitive connection_parameters)", body = ListConnectionsResponse),
        (status = 404, description = "No such agent in the runtime catalog", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "connections-controller"
))]
#[allow(clippy::too_many_arguments)] // axum extractors
pub async fn get_connections_by_operator_handler(
    crate::tenant::TenantId(tenant_id): crate::tenant::TenantId,
    State(pool): State<PgPool>,
    State(sealed): State<Arc<crate::sealed::SealedCredentials>>,
    State(cipher): State<Arc<dyn CredentialCipher>>,
    State(compatibility): State<Arc<IntegrationCompatibility>>,
    State(catalog): State<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
    Path(operator_name): Path<String>,
    Query(params): Query<ListConnectionsQuery>,
) -> Result<Json<ListConnectionsResponse>, (StatusCode, Json<Value>)> {
    // An unknown agent is a caller error, not an agent with zero connections —
    // say so, rather than returning an empty list that reads as "you have none".
    if !catalog.has_agent(&operator_name) {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({
                "success": false,
                "error": "Agent not found",
                "code": "Agent not found",
                "message": format!("No agent '{}' in the runtime catalog", operator_name)
            })),
        ));
    }

    // Translate the agent id (operator name) to its integration ids using the
    // runtime catalog — already host-augmented at boot, so agents whose list is
    // dynamic (the generic http client) resolve here like any other. The
    // service stays agent-agnostic.
    let integration_ids = catalog.integration_ids_for(&operator_name);

    let repository = Arc::new(ConnectionRepository::new(pool, cipher.clone()));
    let service = ConnectionService::new(repository, compatibility, sealed);

    match service
        .list_connections_by_integration_ids(&tenant_id, &integration_ids, params.status)
        .await
    {
        Ok(connections) => {
            let count = connections.len();
            Ok(Json(ListConnectionsResponse {
                success: true,
                connections,
                count,
            }))
        }
        Err(ServiceError::DatabaseError(msg)) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "success": false,
                "error": "Failed to fetch connections",
                "code": "Failed to fetch connections",
                "message": msg
            })),
        )),
        Err(_) => unreachable!("List by operator should only return DatabaseError"),
    }
}

// ============================================================================
// Connection Types Handlers (Schema Discovery)
// ============================================================================

use crate::util::rate_limit_defaults::get_default_rate_limit_config;
use runtara_agents::registry::{find_connection_type, get_all_connection_types};

/// Convert ConnectionTypeMeta to ConnectionTypeDto
fn meta_to_dto(meta: &runtara_dsl::agent_meta::ConnectionTypeMeta) -> ConnectionTypeDto {
    ConnectionTypeDto {
        integration_id: meta.integration_id.to_string(),
        display_name: meta.display_name.to_string(),
        description: meta.description.map(|s| s.to_string()),
        category: meta.category.map(|s| s.to_string()),
        field_behaviors: meta
            .fields
            .iter()
            .map(|field| (field.name.to_string(), field.behavior))
            .collect(),
        sealed_fields: crate::sealed::policy::sealed_fields(meta),
        trimmed_fields: crate::sealed::policy::trimmed_fields(meta),
        form_definition: runtara_dsl::form::connection_form_definition(meta),
        default_rate_limit_config: get_default_rate_limit_config(meta.integration_id),
        oauth_config: meta.oauth_config.map(|c| OAuthConfigDto {
            auth_url: c.auth_url.to_string(),
            token_url: c.token_url.to_string(),
            default_scopes: c.default_scopes.to_string(),
        }),
        managed_apps: Vec::new(),
        icon_url: runtara_agents::derived::find(meta.integration_id)
            .and_then(|derived| derived.declaration.icon_url.clone()),
    }
}

/// `dto` with the platform apps `tenant` may use for its type.
fn with_managed_apps(
    mut dto: ConnectionTypeDto,
    apps: &[crate::oauth_apps::OAuthAppSummary],
) -> ConnectionTypeDto {
    dto.managed_apps = apps
        .iter()
        .filter(|app| app.integration_id == dto.integration_id)
        .cloned()
        .collect();
    dto
}

/// The platform apps `tenant` may use, when platform apps can be used here.
fn managed_apps(
    oauth: &crate::config::OAuthOptions,
    tenant_id: &str,
) -> Vec<crate::oauth_apps::OAuthAppSummary> {
    match &oauth.apps {
        Some(apps) if oauth.tenantless_callback => apps.available(tenant_id),
        _ => Vec::new(),
    }
}

/// List all available connection types
///
/// Returns all registered connection types with their parameter schemas.
/// This endpoint is used by the frontend to dynamically generate connection forms.
#[cfg_attr(feature = "utoipa", utoipa::path(
    get,
    path = "/api/runtime/connections/types",
    responses(
        (status = 200, description = "List of all connection types with their schemas", body = ListConnectionTypesResponse)
    ),
    tag = "connections-controller"
))]
pub async fn list_connection_types_handler(
    crate::tenant::TenantId(tenant_id): crate::tenant::TenantId,
    State(oauth): State<crate::config::OAuthOptions>,
    State(agent_access): State<Arc<dyn crate::config::AgentAccess>>,
) -> Json<ListConnectionTypesResponse> {
    let apps = managed_apps(&oauth, &tenant_id);
    let connection_types: Vec<ConnectionTypeDto> = get_all_connection_types()
        .filter(|meta| {
            crate::config::connection_type_offered(
                agent_access.as_ref(),
                &tenant_id,
                meta.integration_id,
            )
        })
        .map(|meta| with_managed_apps(meta_to_dto(meta), &apps))
        .collect();
    let count = connection_types.len();

    Json(ListConnectionTypesResponse {
        success: true,
        connection_types,
        count,
    })
}

/// List all connection categories
///
/// Returns the canonical list of connection categories with display names and descriptions.
/// Used by the frontend to populate category filters and grouping UI.
#[cfg_attr(feature = "utoipa", utoipa::path(
    get,
    path = "/api/runtime/connections/categories",
    responses(
        (status = 200, description = "List of all connection categories", body = ListConnectionCategoriesResponse)
    ),
    tag = "connections-controller"
))]
pub async fn list_connection_categories_handler() -> Json<ListConnectionCategoriesResponse> {
    let categories: Vec<ConnectionCategoryDto> = ConnectionCategory::ALL
        .iter()
        .map(|&cat| ConnectionCategoryDto::from(cat))
        .collect();
    let count = categories.len();

    Json(ListConnectionCategoriesResponse {
        success: true,
        categories,
        count,
    })
}

/// List all connection auth types
///
/// Returns the canonical list of authentication / credential types.
/// Used by the frontend to populate auth type selectors when creating connections.
#[cfg_attr(feature = "utoipa", utoipa::path(
    get,
    path = "/api/runtime/connections/auth-types",
    responses(
        (status = 200, description = "List of all connection auth types", body = ListConnectionAuthTypesResponse)
    ),
    tag = "connections-controller"
))]
pub async fn list_connection_auth_types_handler() -> Json<ListConnectionAuthTypesResponse> {
    let auth_types: Vec<ConnectionAuthTypeDto> = ConnectionAuthType::ALL
        .iter()
        .map(|&auth| ConnectionAuthTypeDto::from(auth))
        .collect();
    let count = auth_types.len();

    Json(ListConnectionAuthTypesResponse {
        success: true,
        auth_types,
        count,
    })
}

/// Get a specific connection type by integration_id
///
/// Returns the connection type schema for the given integration_id.
/// This endpoint is used by the frontend to get the form schema for a specific connection type.
#[cfg_attr(feature = "utoipa", utoipa::path(
    get,
    path = "/api/runtime/connections/types/{integration_id}",
    params(
        ("integration_id" = String, Path, description = "Connection type integration ID (e.g., 'shopify_access_token', 'http_bearer')")
    ),
    responses(
        (status = 200, description = "Connection type with its schema", body = ConnectionTypeResponse),
        (status = 404, description = "Connection type not found", body = ErrorResponse)
    ),
    tag = "connections-controller"
))]
pub async fn get_connection_type_handler(
    crate::tenant::TenantId(tenant_id): crate::tenant::TenantId,
    State(oauth): State<crate::config::OAuthOptions>,
    State(agent_access): State<Arc<dyn crate::config::AgentAccess>>,
    Path(integration_id): Path<String>,
) -> Result<Json<ConnectionTypeResponse>, (StatusCode, Json<Value>)> {
    let offered =
        crate::config::connection_type_offered(agent_access.as_ref(), &tenant_id, &integration_id);
    match find_connection_type(&integration_id).filter(|_| offered) {
        Some(meta) => Ok(Json(ConnectionTypeResponse {
            success: true,
            connection_type: with_managed_apps(
                meta_to_dto(meta),
                &managed_apps(&oauth, &tenant_id),
            ),
        })),
        None => Err((
            StatusCode::NOT_FOUND,
            Json(json!({
                "success": false,
                "error": "CONNECTION_TYPE_NOT_FOUND",
                "code": "CONNECTION_TYPE_NOT_FOUND",
                "message": format!("Connection type '{}' not found", integration_id)
            })),
        )),
    }
}

async fn resolve_connection_resource(
    state: &ConnectionsState,
    tenant_id: &str,
    connection_id: &str,
    request: &ConnectionResourceRequest,
) -> Result<Json<ConnectionResourcePage>, (StatusCode, Json<Value>)> {
    ConnectionsFacade::new(state.clone())
        .resolve_connection_resource(connection_id, tenant_id, request)
        .await
        .map(Json)
        .map_err(connection_resource_error)
}

fn connection_resource_error(error: ConnectionsError) -> (StatusCode, Json<Value>) {
    let status = error.status_code();
    let code = match &error {
        ConnectionsError::Validation(_) => "INVALID_RESOURCE_REQUEST",
        ConnectionsError::NotFound(_) => "CONNECTION_NOT_FOUND",
        ConnectionsError::AuthResolution(_) => "RESOURCE_DISCOVERY_FAILED",
        _ => "INTERNAL_ERROR",
    };
    let message = if status == StatusCode::INTERNAL_SERVER_ERROR {
        "Failed to resolve connection resource".to_string()
    } else {
        error.to_string()
    };
    (
        status,
        Json(json!({
            "success": false,
            "error": code,
            "code": code,
            "message": message
        })),
    )
}

async fn describe_connection(
    state: &ConnectionsState,
    tenant_id: &str,
    connection_id: &str,
) -> Result<Json<ConnectionDescriptor>, (StatusCode, Json<Value>)> {
    ConnectionsFacade::new(state.clone())
        .describe_connection(connection_id, tenant_id)
        .await
        .map_err(connection_resource_error)?
        .map(Json)
        .ok_or_else(|| {
            connection_resource_error(ConnectionsError::NotFound("Connection not found".into()))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        ConnectionHostError, ConnectionHostHooks, ConnectionSummaryQuery, ConnectionsConfig,
        EveryAgent, HostHookFuture, OAuthOptions,
    };
    use crate::crypto::noop::NoOpCipher;
    use crate::integration_compatibility::IntegrationCompatibility;
    use crate::router::connections_router;
    use crate::sealed::mode::SealMode;
    use crate::sealed::{Allowances, SealedCredentials};
    use axum::body::Body;
    use axum::http::{Request, header};
    use std::path::PathBuf;
    use tower::ServiceExt;

    struct RejectTagsHooks;
    impl ConnectionHostHooks for RejectTagsHooks {
        fn resolve_space_and_tags<'a>(
            &'a self,
            _tenant_id: &'a str,
            _space_id: Option<&'a str>,
            _tags: Option<&'a [String]>,
            _default_to_top: bool,
        ) -> HostHookFuture<'a, (Option<String>, Vec<String>)> {
            Box::pin(async {
                Err(ConnectionHostError::Invalid(
                    "dimension 0 tags are not allowed".to_string(),
                ))
            })
        }

        fn connection_used_by<'a>(
            &'a self,
            _tenant_id: &'a str,
            _connection_id: &'a str,
        ) -> HostHookFuture<'a, Vec<Value>> {
            Box::pin(async { Ok(vec![]) })
        }

        fn list_connection_summaries<'a>(
            &'a self,
            _tenant_id: &'a str,
            _query: ConnectionSummaryQuery,
        ) -> HostHookFuture<'a, Option<Value>> {
            Box::pin(async { Ok(None) })
        }

        fn connection_overview<'a>(
            &'a self,
            _tenant_id: &'a str,
            _connection_id: &'a str,
        ) -> HostHookFuture<'a, Option<Value>> {
            Box::pin(async { Ok(None) })
        }
    }

    fn test_router(host_hooks: Option<Arc<dyn ConnectionHostHooks>>) -> axum::Router {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://user:pass@127.0.0.1:5432/nonexistent")
            .unwrap();
        let seal_client = SealMode::Unix {
            sockets: vec![PathBuf::from("/tmp/seal-unused-test.sock")],
        }
        .client()
        .unwrap()
        .unwrap();
        let sealed = Arc::new(SealedCredentials::remote(
            seal_client,
            Allowances::default(),
        ));
        let config = ConnectionsConfig {
            db_pool: pool,
            redis_manager: None,
            public_base_url: "https://api.example.com".to_string(),
            oauth_complete_url: None,
            http_client: reqwest::Client::new(),
            cipher: Arc::new(NoOpCipher),
            compatibility: Arc::new(IntegrationCompatibility::new(
                std::collections::HashMap::new(),
            )),
            agent_catalog: Arc::new(runtara_dsl::agent_meta::AgentCatalog::default()),
            connection_events: None,
            oauth: OAuthOptions::default(),
            agent_access: Arc::new(EveryAgent),
            sealed,
            host_hooks,
        };
        connections_router(config).layer(axum::middleware::from_fn(
            |mut req: axum::extract::Request, next: axum::middleware::Next| async move {
                req.extensions_mut()
                    .insert(crate::tenant::TenantId("acme".to_string()));
                next.run(req).await
            },
        ))
    }

    async fn send_raw(
        app: &axum::Router,
        method: &str,
        uri: &str,
        body: &str,
    ) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            panic!(
                "expected JSON error body, got {}: {e}",
                String::from_utf8_lossy(&bytes)
            )
        });
        (status, json)
    }

    #[tokio::test]
    async fn update_and_offer_for_update_return_json_on_json_rejection() {
        let app = test_router(None);

        for (method, uri) in [
            ("POST", "/connections/c1/offer"),
            ("PUT", "/connections/c1"),
        ] {
            let (status, body) = send_raw(&app, method, uri, "{bad").await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{method} {uri}: {body}");
            assert_eq!(body["success"], false);
            assert_eq!(body["error"], "invalid_json");
            assert_eq!(body["code"], "invalid_json");
            assert!(body["message"].as_str().is_some_and(|s| !s.is_empty()));

            let (status, body) = send_raw(
                &app,
                method,
                uri,
                r#"{"version": "2026-01-01T00:00:00Z", "connectionParameterPatch": "not-an-object"}"#,
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{method} {uri}: {body}"
            );
            assert_eq!(body["success"], false);
            assert_eq!(body["error"], "invalid_request");
            assert_eq!(body["code"], "invalid_request");
            assert!(body["message"].as_str().is_some_and(|s| !s.is_empty()));
        }
    }

    #[tokio::test]
    async fn host_invalid_and_validation_errors_return_422_with_snake_case_codes() {
        let app_reject_tags = test_router(Some(Arc::new(RejectTagsHooks)));
        let (status, body) = send_raw(
            &app_reject_tags,
            "POST",
            "/connections/offer",
            r#"{"title":"Orders","integrationId":"stripe_api_key","tags":["bad"]}"#,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["success"], false);
        assert_eq!(body["error"], "invalid_tags");
        assert_eq!(body["code"], "invalid_tags");
        assert_eq!(body["message"], "dimension 0 tags are not allowed");

        let app = test_router(None);
        let (status, body) = send_raw(
            &app,
            "POST",
            "/connections/offer",
            r#"{"title":"Basic","integrationId":"http_basic","connectionParameters":{"base_url":"not-a-url","username":"u","password":{"$entered":true}}}"#,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["success"], false);
        assert_eq!(body["error"], "invalid_parameter");
        assert_eq!(body["code"], "invalid_parameter");
        assert!(body["message"].as_str().is_some_and(|s| s.contains("url")));
    }

    #[test]
    fn service_error_conflict_and_host_invalid_use_machine_codes() {
        let (status, Json(body)) = host_hook_error_response(ConnectionHostError::Invalid(
            "invalid space specified".to_string(),
        ));
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["error"], "invalid_space");
        assert_eq!(body["code"], "invalid_space");
        assert_eq!(body["message"], "invalid space specified");

        let (status, Json(body)) = service_error_response(
            ServiceError::Conflict(
                "Connection changed since it was opened; review the latest version before saving"
                    .to_string(),
            ),
            "Failed",
        );
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"], "version_conflict");
        assert_eq!(body["code"], "version_conflict");
    }

    #[tokio::test]
    async fn delete_connection_handler_mounts_with_host_hooks_state() {
        let app = test_router(Some(Arc::new(RejectTagsHooks)));
        let (status, body) = send_raw(&app, "DELETE", "/connections/conn-1", "").await;
        // Lazy pool has no DB so service returns 500, proving State<Arc<dyn ConnectionHostHooks>>
        // extracted cleanly rather than panicking/failing Axum state extraction.
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert_eq!(body["success"], false);
    }
}

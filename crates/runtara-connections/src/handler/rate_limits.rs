//! Rate Limit Analytics Handlers
//!
//! HTTP handlers for rate limit status endpoints

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::Json,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;

use crate::config::ConnectionsState;
use crate::crypto::CredentialCipher;
use crate::repository::connections::ConnectionRepository;
use crate::service::rate_limits::{RateLimitService, ServiceError};
use crate::types::*;

fn rate_limit_error(
    status: StatusCode,
    code: &str,
    message: impl Into<String>,
) -> (StatusCode, Json<Value>) {
    (
        status,
        Json(json!({
            "success": false,
            "error": code,
            "code": code,
            "message": message.into()
        })),
    )
}

/// List rate limit status for all tenant connections
///
/// Returns real-time rate limit state from Redis combined with
/// configuration from PostgreSQL for all connections.
/// Optionally includes aggregated period stats based on the interval parameter.
#[cfg_attr(feature = "utoipa", utoipa::path(
    get,
    path = "/api/runtime/rate-limits",
    params(
        ("interval" = Option<String>, Query, description = "Time interval for aggregated stats: 1h, 24h, 7d, 30d (default: 24h)")
    ),
    responses(
        (status = 200, description = "Rate limit status for all connections", body = ListRateLimitsResponse),
        (status = 400, description = "Invalid interval parameter", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "rate-limits-controller"
))]
pub async fn list_rate_limits_handler(
    crate::tenant::TenantId(tenant_id): crate::tenant::TenantId,
    State(state): State<ConnectionsState>,
    Query(query): Query<ListRateLimitsQuery>,
) -> Result<Json<ListRateLimitsResponse>, (StatusCode, Json<Value>)> {
    // Create service with Redis for live state and db pool for period stats queries
    let repository = Arc::new(ConnectionRepository::new(
        state.db_pool.clone(),
        state.cipher.clone(),
    ));
    let service = RateLimitService::with_redis_manager_and_db_pool(
        repository,
        state.redis_manager.clone(),
        state.db_pool,
    );

    // Use interval from query, defaulting to 24h
    let interval = if query.interval.is_empty() {
        "24h"
    } else {
        &query.interval
    };

    match service
        .list_all_rate_limits(&tenant_id, Some(interval))
        .await
    {
        Ok(rate_limits) => {
            let count = rate_limits.len();
            Ok(Json(ListRateLimitsResponse {
                success: true,
                data: rate_limits,
                count,
            }))
        }
        Err(ServiceError::DatabaseError(msg)) => {
            // Check if this is an invalid interval error
            if msg.contains("Invalid interval") {
                Err(rate_limit_error(
                    StatusCode::BAD_REQUEST,
                    "INVALID_INTERVAL",
                    msg,
                ))
            } else {
                Err(rate_limit_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "DATABASE_ERROR",
                    msg,
                ))
            }
        }
        Err(ServiceError::RedisError(msg)) => Err(rate_limit_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "REDIS_ERROR",
            msg,
        )),
        Err(ServiceError::NotFound(_)) => {
            // Should not happen for list operation
            Ok(Json(ListRateLimitsResponse {
                success: true,
                data: vec![],
                count: 0,
            }))
        }
    }
}

/// Get rate limit status for a single connection
///
/// Returns real-time rate limit state from Redis combined with
/// configuration from PostgreSQL for the specified connection.
#[cfg_attr(feature = "utoipa", utoipa::path(
    get,
    path = "/api/runtime/connections/{id}/rate-limit-status",
    params(
        ("id" = String, Path, description = "Connection ID")
    ),
    responses(
        (status = 200, description = "Rate limit status for the connection", body = GetRateLimitStatusResponse),
        (status = 404, description = "Connection not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "rate-limits-controller"
))]
pub async fn get_connection_rate_limit_status_handler(
    crate::tenant::TenantId(tenant_id): crate::tenant::TenantId,
    State(state): State<ConnectionsState>,
    Path(id): Path<String>,
) -> Result<Json<GetRateLimitStatusResponse>, (StatusCode, Json<Value>)> {
    // Create service with Redis for live state
    let repository = Arc::new(ConnectionRepository::new(
        state.db_pool.clone(),
        state.cipher.clone(),
    ));
    let service = RateLimitService::with_redis_manager_and_db_pool(
        repository,
        state.redis_manager.clone(),
        state.db_pool,
    );

    match service
        .get_connection_rate_limit_status(&id, &tenant_id)
        .await
    {
        Ok(status) => Ok(Json(GetRateLimitStatusResponse {
            success: true,
            data: status,
        })),
        Err(ServiceError::NotFound(msg)) => {
            Err(rate_limit_error(StatusCode::NOT_FOUND, "NOT_FOUND", msg))
        }
        Err(ServiceError::DatabaseError(msg)) => Err(rate_limit_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "DATABASE_ERROR",
            msg,
        )),
        Err(ServiceError::RedisError(msg)) => Err(rate_limit_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "REDIS_ERROR",
            msg,
        )),
    }
}

/// Get time-bucketed rate limit timeline for a connection
///
/// Returns aggregated event counts in time buckets (per-minute, hourly, or daily).
/// Supports filtering by tag to see which agent/step generated the requests.
/// Data is retained for 30 days.
#[cfg_attr(feature = "utoipa", utoipa::path(
    get,
    path = "/api/runtime/connections/{id}/rate-limit-timeline",
    params(
        ("id" = String, Path, description = "Connection ID"),
        ("startTime" = Option<String>, Query, description = "Start time (ISO 8601), defaults to 1 hour ago"),
        ("endTime" = Option<String>, Query, description = "End time (ISO 8601), defaults to now"),
        ("granularity" = Option<String>, Query, description = "Time granularity: minute, hourly, daily (default: minute)"),
        ("tag" = Option<String>, Query, description = "Filter by tag (e.g. agent name like 'shopify_graphql')")
    ),
    responses(
        (status = 200, description = "Time-bucketed rate limit timeline", body = RateLimitTimelineResponse),
        (status = 400, description = "Invalid granularity parameter", body = ErrorResponse),
        (status = 404, description = "Connection not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "rate-limits-controller"
))]
pub async fn get_connection_rate_limit_timeline_handler(
    crate::tenant::TenantId(tenant_id): crate::tenant::TenantId,
    State(pool): State<PgPool>,
    State(cipher): State<Arc<dyn CredentialCipher>>,
    Path(id): Path<String>,
    Query(query): Query<RateLimitTimelineQuery>,
) -> Result<Json<RateLimitTimelineResponse>, (StatusCode, Json<Value>)> {
    let repository = Arc::new(ConnectionRepository::new(pool.clone(), cipher.clone()));
    let service = RateLimitService::with_db_pool(repository, pool);

    match service
        .get_rate_limit_timeline(&id, &tenant_id, &query)
        .await
    {
        Ok(response) => Ok(Json(response)),
        Err(ServiceError::DatabaseError(msg)) => {
            if msg.contains("Invalid granularity") {
                Err(rate_limit_error(
                    StatusCode::BAD_REQUEST,
                    "INVALID_GRANULARITY",
                    msg,
                ))
            } else {
                Err(rate_limit_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "DATABASE_ERROR",
                    msg,
                ))
            }
        }
        Err(ServiceError::NotFound(msg)) => {
            Err(rate_limit_error(StatusCode::NOT_FOUND, "NOT_FOUND", msg))
        }
        Err(ServiceError::RedisError(msg)) => Err(rate_limit_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "REDIS_ERROR",
            msg,
        )),
    }
}

/// Get rate limit history (timeline) for a connection
///
/// Returns historical rate limit events including requests,
/// rate limited events, and retries for the specified connection.
/// Data is retained for 30 days.
#[cfg_attr(feature = "utoipa", utoipa::path(
    get,
    path = "/api/runtime/connections/{id}/rate-limit-history",
    params(
        ("id" = String, Path, description = "Connection ID"),
        ("limit" = Option<i64>, Query, description = "Maximum events to return (default: 100, max: 1000)"),
        ("offset" = Option<i64>, Query, description = "Number of events to skip for pagination"),
        ("event_type" = Option<String>, Query, description = "Filter by event type: request, rate_limited, retry"),
        ("from" = Option<String>, Query, description = "Filter events after this ISO 8601 timestamp"),
        ("to" = Option<String>, Query, description = "Filter events before this ISO 8601 timestamp")
    ),
    responses(
        (status = 200, description = "Rate limit history for the connection", body = RateLimitHistoryResponse),
        (status = 404, description = "Connection not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "rate-limits-controller"
))]
pub async fn get_connection_rate_limit_history_handler(
    crate::tenant::TenantId(tenant_id): crate::tenant::TenantId,
    State(pool): State<PgPool>,
    State(cipher): State<Arc<dyn CredentialCipher>>,
    Path(id): Path<String>,
    Query(query): Query<RateLimitHistoryQuery>,
) -> Result<Json<RateLimitHistoryResponse>, (StatusCode, Json<Value>)> {
    // Create service with db pool for timeline queries
    let repository = Arc::new(ConnectionRepository::new(pool.clone(), cipher.clone()));
    let service = RateLimitService::with_db_pool(repository, pool);

    match service
        .get_rate_limit_history(&id, &tenant_id, &query)
        .await
    {
        Ok(response) => Ok(Json(response)),
        Err(ServiceError::NotFound(msg)) => {
            Err(rate_limit_error(StatusCode::NOT_FOUND, "NOT_FOUND", msg))
        }
        Err(ServiceError::DatabaseError(msg)) => Err(rate_limit_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "DATABASE_ERROR",
            msg,
        )),
        Err(ServiceError::RedisError(msg)) => Err(rate_limit_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "REDIS_ERROR",
            msg,
        )),
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use serde_json::Value;
    use sqlx::postgres::PgPoolOptions;
    use std::sync::Arc;
    use tower::ServiceExt;

    use crate::config::{ConnectionsConfig, EveryAgent, NoOpConnectionHostHooks, OAuthOptions};
    use crate::connections_router;
    use crate::crypto::noop::NoOpCipher;
    use crate::integration_compatibility::IntegrationCompatibility;

    fn test_router() -> axum::Router {
        let pool = PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(20))
            .connect_lazy("postgres://postgres:postgres@127.0.0.1:1/nonexistent")
            .unwrap();
        let sealed = crate::sealed::SealedCredentials::for_tests();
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
            host_hooks: Some(Arc::new(NoOpConnectionHostHooks)),
        };
        connections_router(config).layer(axum::middleware::from_fn(
            |mut req: axum::extract::Request, next: axum::middleware::Next| async move {
                req.extensions_mut()
                    .insert(crate::tenant::TenantId("acme".to_string()));
                next.run(req).await
            },
        ))
    }

    #[tokio::test]
    async fn rate_limit_error_responses_include_success_false_error_code_and_message() {
        let app = test_router();

        // 400 validation errors that fail before touching DB:
        for (uri, expected_code) in [
            ("/rate-limits?interval=bogus", "INVALID_INTERVAL"),
            (
                "/connections/c1/rate-limit-timeline?granularity=bogus",
                "INVALID_GRANULARITY",
            ),
        ] {
            let resp = app
                .clone()
                .oneshot(Request::get(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{uri}");
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["success"], false, "{uri}: {body}");
            assert_eq!(body["error"], expected_code, "{uri}: {body}");
            assert_eq!(body["code"], expected_code, "{uri}: {body}");
            assert!(
                body["message"].as_str().is_some_and(|s| !s.is_empty()),
                "{uri}: {body}"
            );
        }

        // 500 database errors across all 4 routes:
        for uri in [
            "/rate-limits",
            "/connections/c1/rate-limit-status",
            "/connections/c1/rate-limit-timeline",
            "/connections/c1/rate-limit-history",
        ] {
            let resp = app
                .clone()
                .oneshot(Request::get(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR, "{uri}");
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["success"], false, "{uri}: {body}");
            assert_eq!(body["error"], "DATABASE_ERROR", "{uri}: {body}");
            assert_eq!(body["code"], "DATABASE_ERROR", "{uri}: {body}");
            assert!(
                body["message"].as_str().is_some_and(|s| !s.is_empty()),
                "{uri}: {body}"
            );
        }
    }
}

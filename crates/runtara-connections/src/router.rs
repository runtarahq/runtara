use crate::config::{ConnectionsConfig, ConnectionsState};
use crate::handler;
use axum::{
    Router,
    routing::{delete, get, post, put},
};

/// CRUD + type discovery + rate limit analytics router.
/// The host app adds auth middleware and mounts at a chosen prefix.
pub fn connections_router(config: ConnectionsConfig) -> Router {
    let state = ConnectionsState::from_config(config);
    Router::new()
        .route(
            "/connections",
            post(handler::connections::create_connection_handler),
        )
        .route(
            "/connections",
            get(handler::connections::list_connections_handler),
        )
        .route(
            "/connections/offer",
            post(handler::connections::offer_for_create_handler),
        )
        .route(
            "/connections/{id}/offer",
            post(handler::connections::offer_for_update_handler),
        )
        .route(
            "/connections/{id}",
            get(handler::connections::get_connection_handler),
        )
        .route(
            "/connections/{id}/overview",
            get(handler::connections::get_connection_overview_handler),
        )
        .route(
            "/connections/{id}/metadata",
            get(handler::connections::get_connection_metadata_handler),
        )
        .route(
            "/connections/{id}/resources",
            post(handler::connections::resolve_connection_resource_handler),
        )
        .route(
            "/connections/{id}",
            put(handler::connections::update_connection_handler),
        )
        .route(
            "/connections/{id}",
            delete(handler::connections::delete_connection_handler),
        )
        .route(
            "/connections/operator/{operatorName}",
            get(handler::connections::get_connections_by_operator_handler),
        )
        .route(
            "/connections/categories",
            get(handler::connections::list_connection_categories_handler),
        )
        .route(
            "/connections/auth-types",
            get(handler::connections::list_connection_auth_types_handler),
        )
        .route(
            "/connections/types",
            get(handler::connections::list_connection_types_handler),
        )
        .route(
            "/connections/types/{integration_id}",
            get(handler::connections::get_connection_type_handler),
        )
        .route(
            "/connections/{id}/oauth/authorize",
            get(handler::oauth::authorize_handler),
        )
        .route(
            "/connections/{id}/oauth/link",
            post(handler::oauth::link_handler),
        )
        .route(
            "/connections/{id}/oauth/pending",
            get(handler::oauth::pending_handler),
        )
        .route(
            "/connections/{id}/oauth/confirm",
            post(handler::oauth::confirm_handler),
        )
        .route(
            "/connections/{id}/oauth/reject",
            post(handler::oauth::reject_handler),
        )
        .route(
            "/rate-limits",
            get(handler::rate_limits::list_rate_limits_handler),
        )
        .route(
            "/connections/{id}/rate-limit-status",
            get(handler::rate_limits::get_connection_rate_limit_status_handler),
        )
        .route(
            "/connections/{id}/rate-limit-history",
            get(handler::rate_limits::get_connection_rate_limit_history_handler),
        )
        .route(
            "/connections/{id}/rate-limit-timeline",
            get(handler::rate_limits::get_connection_rate_limit_timeline_handler),
        )
        .with_state(state)
}

/// OAuth callback router (public, no auth).
///
/// `/callback` serves connections whose redirect URI names no tenant, when
/// [`crate::config::OAuthOptions::tenantless_callback`] is on;
/// `/{tenant_id}/callback` serves the others, and the tenant-less callback
/// sends there a flow whose tenant is served by another process.
pub fn oauth_callback_router(config: ConnectionsConfig) -> Router {
    let state = ConnectionsState::from_config(config);
    let router = if state.oauth.tenantless_callback {
        Router::new().route(
            "/callback",
            get(handler::oauth::tenantless_callback_handler),
        )
    } else {
        Router::new()
    };
    router
        .route(
            "/{tenant_id}/callback",
            get(handler::oauth::callback_handler),
        )
        .with_state(state)
}

//! Agents Handlers
//!
//! HTTP endpoints for querying agent metadata. What agents there are and
//! what each can do is the engine's to say, which loaded them. The calling
//! tenant's published workflow-agents are served next to them.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};

use crate::api::dto::operators::{AgentInfo, CapabilityInfo, ListAgentsResponse};
use crate::engine::Engine;
use crate::middleware::tenant_auth::OrgId;

/// Get all available agents (without capabilities details)
#[utoipa::path(
    get,
    path = "/api/runtime/agents",
    tag = "agents-controller",
    responses(
        (status = 200, description = "List of available agents", body = ListAgentsResponse),
    )
)]
pub async fn list_agents_handler(
    OrgId(tenant_id): OrgId,
    State(engine): State<std::sync::Arc<dyn Engine>>,
) -> Result<Json<ListAgentsResponse>, Response> {
    let listing = engine.list_agents(&tenant_id).await.map_err(away)?;
    let mut agents = listing.built_in;
    agents.extend(listing.published);
    agents.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(Json(ListAgentsResponse { agents }))
}

/// The engine did not answer: the agents are not known now.
fn away(reason: String) -> Response {
    tracing::warn!(%reason, "The engine did not say what agents there are");
    StatusCode::SERVICE_UNAVAILABLE.into_response()
}

/// The built-in agent `name`, else the tenant's published workflow-agent of
/// that id: a built-in id always wins.
async fn find_agent(
    engine: &dyn Engine,
    tenant_id: &str,
    name: &str,
) -> Result<Option<AgentInfo>, Response> {
    if let Some(agent) = engine.agent(tenant_id, name, false).await.map_err(away)? {
        return Ok(Some(agent));
    }
    engine.agent(tenant_id, name, true).await.map_err(away)
}

/// Get a specific agent by name
#[utoipa::path(
    get,
    path = "/api/runtime/agents/{name}",
    tag = "agents-controller",
    params(
        ("name" = String, Path, description = "Agent name (e.g., 'utils', 'transform', 'csv')")
    ),
    responses(
        (status = 200, description = "Agent information", body = serde_json::Value),
        (status = 404, description = "Agent not found"),
    )
)]
pub async fn get_agent_handler(
    OrgId(tenant_id): OrgId,
    State(engine): State<std::sync::Arc<dyn Engine>>,
    Path(name): Path<String>,
) -> Result<Json<AgentInfo>, Response> {
    match find_agent(engine.as_ref(), &tenant_id, &name).await? {
        Some(agent) => Ok(Json(agent)),
        None => Err(StatusCode::NOT_FOUND.into_response()),
    }
}

/// Get a specific capability within an agent
#[utoipa::path(
    get,
    path = "/api/runtime/agents/{name}/capabilities/{capability_id}",
    tag = "agents-controller",
    params(
        ("name" = String, Path, description = "Agent name (e.g., 'utils', 'transform', 'csv')"),
        ("capability_id" = String, Path, description = "Capability ID (e.g., 'http-request', 'extract')")
    ),
    responses(
        (status = 200, description = "Capability information", body = serde_json::Value),
        (status = 404, description = "Agent or capability not found"),
    )
)]
pub async fn get_capability_handler(
    OrgId(tenant_id): OrgId,
    State(engine): State<std::sync::Arc<dyn Engine>>,
    Path((name, capability_id)): Path<(String, String)>,
) -> Result<Json<CapabilityInfo>, Response> {
    let agent = find_agent(engine.as_ref(), &tenant_id, &name).await?;
    // The capability with the given id, ignoring ASCII case.
    agent
        .and_then(|agent| {
            agent
                .capabilities
                .into_iter()
                .find(|capability| capability.id.eq_ignore_ascii_case(&capability_id))
        })
        .map(Json)
        .ok_or_else(|| StatusCode::NOT_FOUND.into_response())
}

/// The agent lookup routes over an engine with no built-in agents, for tests
/// that reach them through an MCP server's internal router.
#[cfg(test)]
pub(crate) fn agent_lookup_routes() -> axum::Router {
    use axum::routing::get;
    let engine = crate::engine::without_runtime();
    axum::Router::new()
        .route("/api/runtime/agents", get(list_agents_handler))
        .route("/api/runtime/agents/{name}", get(get_agent_handler))
        .route(
            "/api/runtime/agents/{name}/capabilities/{capability_id}",
            get(get_capability_handler),
        )
        .with_state(engine)
}

/// Get connection schema for an agent (STUB)
#[utoipa::path(
    get,
    path = "/api/runtime/agents/{name}/connection-schema",
    tag = "agents-controller",
    params(
        ("name" = String, Path, description = "Agent name")
    ),
    responses(
        (status = 501, description = "Not implemented"),
    )
)]
pub async fn get_agent_connection_schema_handler(Path(name): Path<String>) -> Response {
    let response = serde_json::json!({
        "success": false,
        "error": "not_implemented",
        "code": "not_implemented",
        "message": "This endpoint is not yet implemented",
        "endpoint": format!("/api/runtime/agents/{}/connection-schema", name),
        "status": 501
    });
    (StatusCode::NOT_IMPLEMENTED, Json(response)).into_response()
}

pub use crate::api::services::operators::ComponentsStatus as ComponentsStatusResponse;

/// Get a snapshot of the embedded component dispatcher's loaded agents and
/// total declared-capability count. Used by ops and the components A/B
/// switching logic.
#[utoipa::path(
    get,
    path = "/api/runtime/_internal/components/status",
    tag = "agents-controller",
    responses(
        (status = 200, description = "Component dispatcher status", body = ComponentsStatusResponse),
    )
)]
pub async fn components_status_handler(
    OrgId(tenant_id): OrgId,
    State(engine): State<std::sync::Arc<dyn Engine>>,
) -> Result<Json<ComponentsStatusResponse>, Response> {
    engine
        .components_status(&tenant_id)
        .await
        .map(Json)
        .map_err(away)
}

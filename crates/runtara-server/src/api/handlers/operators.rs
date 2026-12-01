//! Agents Handlers
//!
//! HTTP endpoints for querying agent metadata. What agents there are and
//! what each can do is the engine's to say, which loaded them; which of them
//! a tenant's plan includes is decided here. The calling tenant's published
//! workflow-agents are served next to them.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};

use crate::api::dto::operators::{AgentInfo, AgentSummary, CapabilityInfo, ListAgentsResponse};
use crate::engine::Engine;
use crate::entitlement_error::EntitlementDenial;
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
    // Filter against the tenant's materialised allowlist so discovery matches
    // invocation: an agent the per-handler gates would deny must not appear
    // in the listing the SPA and MCP `list_agents` tool render from.
    let allowlist = crate::config::entitlements_for(&tenant_id).materialised_agents();
    let listing = engine.list_agents(&tenant_id).await.map_err(away)?;
    let mut agents = filter_agents_by_allowlist(listing.built_in, &allowlist);
    // The tenant's published workflow-agents are its own workflows, not
    // licensed integrations: they are exempt from the allowlist, as on save.
    agents.extend(listing.published);
    agents.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(Json(ListAgentsResponse { agents }))
}

/// The engine did not answer: the agents are not known now.
fn away(reason: String) -> Response {
    tracing::warn!(%reason, "The engine did not say what agents there are");
    StatusCode::SERVICE_UNAVAILABLE.into_response()
}

/// Drop agents that aren't in the tenant's materialised allowlist. Pure
/// function so the filtering rule is unit-testable without booting the
/// global config snapshot.
fn filter_agents_by_allowlist(
    agents: Vec<AgentSummary>,
    allowlist: &std::collections::BTreeSet<String>,
) -> Vec<AgentSummary> {
    agents
        .into_iter()
        .filter(|a| allowlist.contains(&a.id))
        .collect()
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
    // Per-agent allowlist check. Surfaces AGENT_NOT_ENABLED with the same
    // stable code the workflow compile gate emits.
    if let Err(err) = crate::config::entitlements_for(&tenant_id).require_agent(&name) {
        // A denied id may be one of this tenant's published workflow-agents,
        // which are exempt, as on save. None of them shares an id with a
        // built-in, so a built-in stays denied. Checking the allowlist first
        // keeps the staging-directory read off the common path.
        return match engine.agent(&tenant_id, &name, true).await.map_err(away)? {
            Some(agent) => Ok(Json(agent)),
            None => Err(EntitlementDenial::from(err).into_response()),
        };
    }
    match engine.agent(&tenant_id, &name, false).await.map_err(away)? {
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
    // Per-agent allowlist check, with the tenant's published workflow-agents
    // exempt as in `get_agent_handler`.
    let agent = match crate::config::entitlements_for(&tenant_id).require_agent(&name) {
        Ok(()) => engine.agent(&tenant_id, &name, false).await.map_err(away)?,
        Err(err) => match engine.agent(&tenant_id, &name, true).await.map_err(away)? {
            Some(agent) => Some(agent),
            None => return Err(EntitlementDenial::from(err).into_response()),
        },
    };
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
pub async fn get_agent_connection_schema_handler(
    OrgId(tenant_id): OrgId,
    Path(name): Path<String>,
) -> Response {
    // Per-agent allowlist check.
    if let Err(err) = crate::config::entitlements_for(&tenant_id).require_agent(&name) {
        return EntitlementDenial::from(err).into_response();
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn summary(id: &str) -> AgentSummary {
        AgentSummary {
            id: id.to_string(),
            name: id.to_string(),
            description: String::new(),
            supports_connections: false,
            integration_ids: Vec::new(),
            component_backed: false,
        }
    }

    #[test]
    fn filter_drops_agents_outside_allowlist() {
        // Regression guard: discovery must mirror invocation. An agent the
        // per-handler gates would deny must not appear in `list_agents`.
        let allowlist: BTreeSet<String> = ["http", "csv"].into_iter().map(String::from).collect();
        let input = vec![summary("http"), summary("openai"), summary("csv")];
        let kept: Vec<String> = filter_agents_by_allowlist(input, &allowlist)
            .into_iter()
            .map(|a| a.id)
            .collect();
        assert_eq!(kept, vec!["http".to_string(), "csv".to_string()]);
    }

    #[test]
    fn filter_with_empty_allowlist_returns_empty() {
        // Explicit empty allowlist (`agents: []` in the entitlement JSON) is
        // the documented "deny everything" case. List must collapse to empty.
        let allowlist: BTreeSet<String> = BTreeSet::new();
        let input = vec![summary("http"), summary("csv")];
        assert!(filter_agents_by_allowlist(input, &allowlist).is_empty());
    }

    #[test]
    fn filter_with_full_allowlist_is_identity() {
        // The materialised allowlist contains every registered module under
        // the implicit-all default. The filter must be a no-op then —
        // otherwise the default-tier deployment would silently lose agents.
        let allowlist: BTreeSet<String> = ["http", "csv", "openai"]
            .into_iter()
            .map(String::from)
            .collect();
        let input = vec![summary("http"), summary("csv"), summary("openai")];
        let kept: Vec<String> = filter_agents_by_allowlist(input, &allowlist)
            .into_iter()
            .map(|a| a.id)
            .collect();
        assert_eq!(kept.len(), 3);
    }
}

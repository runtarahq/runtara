//! Agents DTOs

use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

// Re-export agent metadata types from runtara-dsl
pub use runtara_dsl::agent_meta::{AgentInfo, CapabilityInfo};

/// Simplified agent info without capabilities (for list endpoint).
///
/// Includes `integrationIds` and `supportsConnections` so callers (and MCP
/// agents) can identify which agents need a connection without an extra
/// `get_agent` round-trip per agent.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct AgentSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(rename = "supportsConnections")]
    pub supports_connections: bool,
    /// Connection types this agent can use (e.g. "http_bearer",
    /// "openai_api_key"). Pass any of these to `list_connections` as the
    /// `integration_id` filter to find usable connections.
    #[serde(rename = "integrationIds")]
    pub integration_ids: Vec<String>,
    /// True for every agent: each is a WebAssembly component, run on a
    /// runner. Kept so the surface stays stable.
    #[serde(rename = "componentBacked")]
    pub component_backed: bool,
}

/// Response for listing all agents
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ListAgentsResponse {
    pub agents: Vec<AgentSummary>,
}

/// Status of the embedded component dispatcher. Returned by
/// `GET /api/runtime/_internal/components/status`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ComponentsStatusResponse {
    /// Whether a component dispatcher is configured at all
    /// (`RUNTARA_AGENT_COMPONENTS_DIR` set + at least one .wasm loaded).
    pub enabled: bool,
    /// Sorted list of agent ids the component dispatcher knows about.
    #[serde(rename = "loadedAgents")]
    pub loaded_agents: Vec<String>,
    /// Total capability count exposed by loaded components.
    #[serde(rename = "capabilityCount")]
    pub capability_count: usize,
}

// ---- The agent catalog as summaries, paged and searched -------------------

/// An agent as the catalog's listing and search answer it: what it is, what
/// connections it takes, how many capabilities it has. No capability's schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CatalogAgentSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    pub supports_connections: bool,
    /// Connection types this agent can use (see [`AgentSummary`]).
    pub integration_ids: Vec<String>,
    pub has_side_effects: bool,
    pub capability_count: usize,
    /// A workflow the tenant published as an agent, rather than one the
    /// server loaded.
    pub published: bool,
}

/// A capability as the catalog's listing and search answer it, without its
/// input and output schemas (`GET /api/runtime/agents/{name}/capabilities/{capability_id}`
/// and `POST /api/runtime/capabilities/schemas` answer those).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CapabilitySummary {
    /// The id an Agent step's `capabilityId` takes (e.g. `http-request`).
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// For AI agents and tools: what it does and how to call it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// One plain sentence for a person choosing it. Show `description` where
    /// it is absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub has_side_effects: bool,
    /// The connection types this capability takes, each with its own display
    /// name: those its `connection:<id>` tags name, else its agent's
    /// `integrationIds`. Empty for a capability of an agent that takes none.
    /// Only types this deployment offers are listed.
    #[serde(default)]
    pub connection_types: Vec<ConnectionTypeRef>,
}

/// A connection type a capability takes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionTypeRef {
    /// The connection type's id (a connection's `integrationId`).
    pub integration_id: String,
    /// The connection type's own display name (e.g. `Anthropic`).
    pub display_name: String,
}

/// Query of `GET /api/runtime/agents`. Without any of them the answer is the
/// full list ([`ListAgentsResponse`]); with any, a page ([`AgentsPage`]).
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AgentsQuery {
    /// Text to match against the agents' and their capabilities' ids,
    /// names and descriptions (case- and diacritics-insensitive, at most 200
    /// characters).
    pub q: Option<String>,
    /// Page size: default 50, at most 200.
    pub limit: Option<usize>,
    /// The `nextCursor` of the previous page.
    pub cursor: Option<String>,
}

/// Query of `GET /api/runtime/agents/{name}/capabilities`.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CapabilitiesQuery {
    /// Text to match (as for agents). Ordered best match first, then by id.
    pub q: Option<String>,
    /// Page size: default 50, at most 200.
    pub limit: Option<usize>,
    /// The `nextCursor` of the previous page, or a search group's.
    pub cursor: Option<String>,
}

/// Query of `GET /api/runtime/capabilities/search`.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CapabilitySearchQuery {
    /// Text to match (as for agents).
    pub q: Option<String>,
    /// Groups (agents) per page: default 50, at most 200.
    pub limit: Option<usize>,
    /// The `nextCursor` of the previous page.
    pub cursor: Option<String>,
    /// Capabilities per group: default 5, at most 50.
    pub per_agent: Option<usize>,
}

/// A page of agent summaries.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentsPage {
    pub agents: Vec<CatalogAgentSummary>,
    /// Pass as `cursor` for the next page; `null` on the last.
    pub next_cursor: Option<String>,
}

/// What `GET /api/runtime/agents` answers: the full list without `q`,
/// `limit` and `cursor`, a page with any of them.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
pub enum ListAgentsAnswer {
    Page(AgentsPage),
    Full(ListAgentsResponse),
}

/// A page of one agent's capability summaries.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentCapabilitiesPage {
    pub agent: CatalogAgentSummary,
    pub capabilities: Vec<CapabilitySummary>,
    /// Pass as `cursor` for the next page; `null` on the last.
    pub next_cursor: Option<String>,
}

/// One agent's matches in a capability search.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CapabilitySearchGroup {
    pub agent: CatalogAgentSummary,
    /// Its best matching capabilities, at most `per_agent`.
    pub capabilities: Vec<CapabilitySummary>,
    /// More of this agent's matches: pass as `cursor`, with the same `q`, to
    /// `GET /api/runtime/agents/{name}/capabilities`. `null` when there are
    /// no more.
    pub next_cursor: Option<String>,
}

/// A page of a capability search, grouped by agent, best match first.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CapabilitySearchResponse {
    pub groups: Vec<CapabilitySearchGroup>,
    /// Pass as `cursor` for the next page of groups; `null` on the last.
    pub next_cursor: Option<String>,
}

/// One capability of one agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityRef {
    pub agent_id: String,
    pub capability_id: String,
}

/// Body of `POST /api/runtime/capabilities/schemas`: at most 100.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CapabilitySchemasRequest {
    pub capabilities: Vec<CapabilityRef>,
}

/// The capabilities asked for, each with its full schema, under its agent:
/// each agent as `GET /api/runtime/agents/{name}` answers it, with only the
/// capabilities asked for, which is what the in-browser validator's
/// `addAgentCapabilities` takes. Those not found are listed apart.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CapabilitySchemasResponse {
    pub agents: Vec<AgentInfo>,
    pub not_found: Vec<CapabilityRef>,
}

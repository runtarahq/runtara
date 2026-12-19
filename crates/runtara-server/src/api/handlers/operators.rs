//! Agents Handlers
//!
//! HTTP endpoints for querying agent metadata. What agents there are and
//! what each can do is the engine's to say, which loaded them. The calling
//! tenant's published workflow-agents are served next to them.

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Json, Response},
};
use serde::Serialize;

use crate::api::dto::operators::{
    AgentCapabilitiesPage, AgentInfo, AgentsPage, AgentsQuery, CapabilitiesQuery, CapabilityInfo,
    CapabilityRef, CapabilitySchemasRequest, CapabilitySchemasResponse, CapabilitySearchQuery,
    CapabilitySearchResponse, ListAgentsAnswer, ListAgentsResponse,
};
use crate::api::services::agent_catalog::{self, CatalogError, CatalogSnapshot};
use crate::engine::Engine;
use crate::middleware::tenant_auth::OrgId;

/// How long a client may reuse a catalog answer before asking again (with
/// its `ETag`). Private: the answer is the tenant's.
const CATALOG_CACHE_CONTROL: &str = "private, max-age=60";

/// Get all available agents (without capabilities details).
///
/// Without `q`, `limit` and `cursor` the answer is the full list
/// ([`ListAgentsResponse`]), as it always was. With any of them it is a page
/// of the catalog's summaries ([`AgentsPage`]): the agents matching `q` (by
/// their own or their capabilities' ids, names and descriptions), best
/// match first, then by id; `nextCursor` continues it. A page carries an
/// `ETag` and answers `304` to a matching `If-None-Match`.
#[utoipa::path(
    get,
    path = "/api/runtime/agents",
    tag = "agents-controller",
    params(AgentsQuery),
    responses(
        (status = 200, description = "The full list of agents, or a page of them when q, limit or cursor is given", body = ListAgentsAnswer),
        (status = 304, description = "The page has not changed since the ETag given"),
        (status = 400, description = "q is too long or the cursor is not one this catalog gave"),
    )
)]
pub async fn list_agents_handler(
    OrgId(tenant_id): OrgId,
    State(engine): State<std::sync::Arc<dyn Engine>>,
    Query(query): Query<AgentsQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    if query.q.is_none() && query.limit.is_none() && query.cursor.is_none() {
        let listing = engine.list_agents(&tenant_id).await.map_err(away)?;
        let mut agents = listing.built_in;
        agents.extend(listing.published);
        agents.sort_by(|a, b| a.id.cmp(&b.id));
        return Ok(Json(ListAgentsResponse { agents }).into_response());
    }
    let catalog = catalog_of(engine.as_ref(), &tenant_id).await?;
    cached(&headers, &catalog.version(), || -> Result<AgentsPage, _> {
        agent_catalog::list_agents(
            &catalog,
            query.q.as_deref(),
            query.limit,
            query.cursor.as_deref(),
        )
    })
}

/// A page of one agent's capabilities, as summaries (no schemas).
///
/// With `q`, the capabilities matching it, best first, then by id; without,
/// by id. A capability search group's `nextCursor` continues here with the
/// same `q`.
#[utoipa::path(
    get,
    path = "/api/runtime/agents/{name}/capabilities",
    tag = "agents-controller",
    params(
        ("name" = String, Path, description = "Agent id (e.g., 'utils', 'http', 'xero')"),
        CapabilitiesQuery,
    ),
    responses(
        (status = 200, description = "A page of the agent's capabilities", body = AgentCapabilitiesPage),
        (status = 304, description = "The page has not changed since the ETag given"),
        (status = 400, description = "q is too long or the cursor is not one this catalog gave"),
        (status = 404, description = "Agent not found"),
    )
)]
pub async fn list_agent_capabilities_handler(
    OrgId(tenant_id): OrgId,
    State(engine): State<std::sync::Arc<dyn Engine>>,
    Path(name): Path<String>,
    Query(query): Query<CapabilitiesQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let catalog = catalog_of(engine.as_ref(), &tenant_id).await?;
    let agent = catalog
        .agent(&name)
        .ok_or_else(|| StatusCode::NOT_FOUND.into_response())?;
    cached(&headers, &agent.version(), || {
        agent_catalog::agent_capabilities(
            agent,
            query.q.as_deref(),
            query.limit,
            query.cursor.as_deref(),
        )
    })
}

/// Search capabilities across every agent, grouped by agent.
///
/// Each group is an agent's summary, its best `per_agent` matching
/// capabilities, and a cursor for more of them
/// (`GET /api/runtime/agents/{name}/capabilities?q=&cursor=`). Groups are
/// ordered by their best match, then by agent id; `nextCursor` pages them.
/// Ranking: an exact id or name, then a prefix, then a word prefix, then a
/// substring of a name, then of a description; case- and
/// diacritics-insensitive. An agent that matches by itself answers its
/// capabilities as matches.
#[utoipa::path(
    get,
    path = "/api/runtime/capabilities/search",
    tag = "agents-controller",
    params(CapabilitySearchQuery),
    responses(
        (status = 200, description = "A page of the search's groups", body = CapabilitySearchResponse),
        (status = 304, description = "The page has not changed since the ETag given"),
        (status = 400, description = "q is too long or the cursor is not one this catalog gave"),
    )
)]
pub async fn search_capabilities_handler(
    OrgId(tenant_id): OrgId,
    State(engine): State<std::sync::Arc<dyn Engine>>,
    Query(query): Query<CapabilitySearchQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let catalog = catalog_of(engine.as_ref(), &tenant_id).await?;
    cached(&headers, &catalog.version(), || {
        agent_catalog::search(
            &catalog,
            query.q.as_deref(),
            query.limit,
            query.cursor.as_deref(),
            query.per_agent,
        )
    })
}

/// The full schemas of up to 100 capabilities at once.
///
/// Answers each found capability under its agent (the agent as
/// `GET /api/runtime/agents/{name}` answers it, with only the capabilities
/// asked for), and lists apart those not found. Agents and capabilities are
/// matched as the single lookups match them.
#[utoipa::path(
    post,
    path = "/api/runtime/capabilities/schemas",
    tag = "agents-controller",
    request_body = CapabilitySchemasRequest,
    responses(
        (status = 200, description = "The capabilities found, by agent, and those not found", body = CapabilitySchemasResponse),
        (status = 400, description = "More than 100 capabilities asked for"),
    )
)]
pub async fn capability_schemas_handler(
    OrgId(tenant_id): OrgId,
    State(engine): State<std::sync::Arc<dyn Engine>>,
    Json(request): Json<CapabilitySchemasRequest>,
) -> Result<Json<CapabilitySchemasResponse>, Response> {
    if request.capabilities.len() > agent_catalog::MAX_SCHEMA_PAIRS {
        return Err(bad_request(CatalogError::TooManyPairs));
    }
    // Each agent is looked up once, in the order first asked for.
    let mut agents: Vec<(String, Option<AgentInfo>, Vec<CapabilityInfo>)> = Vec::new();
    let mut not_found = Vec::new();
    for wanted in request.capabilities {
        let key = runtara_dsl::agent_meta::canonical_agent_id(&wanted.agent_id);
        let index = match agents.iter().position(|(k, _, _)| *k == key) {
            Some(index) => index,
            None => {
                let agent = find_agent(engine.as_ref(), &tenant_id, &wanted.agent_id).await?;
                agents.push((key, agent, Vec::new()));
                agents.len() - 1
            }
        };
        let (_, agent, found) = &mut agents[index];
        let capability = agent.as_ref().and_then(|agent| {
            agent
                .capabilities
                .iter()
                .find(|c| c.id.eq_ignore_ascii_case(&wanted.capability_id))
        });
        match capability {
            Some(capability) if found.iter().all(|c| c.id != capability.id) => {
                found.push(capability.clone());
            }
            Some(_) => {}
            None if not_found.contains(&wanted) => {}
            None => not_found.push(CapabilityRef {
                agent_id: wanted.agent_id,
                capability_id: wanted.capability_id,
            }),
        }
    }
    let agents = agents
        .into_iter()
        .filter_map(|(_, agent, found)| {
            let mut agent = agent?;
            (!found.is_empty()).then(|| {
                agent.capabilities = found;
                agent
            })
        })
        .collect();
    Ok(Json(CapabilitySchemasResponse { agents, not_found }))
}

/// The tenant's agent catalog, as the engine says it is.
async fn catalog_of(engine: &dyn Engine, tenant_id: &str) -> Result<CatalogSnapshot, Response> {
    engine.agent_catalog(tenant_id).await.map_err(away)
}

fn bad_request(error: CatalogError) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({
            "success": false,
            "error": error.to_string(),
        })),
    )
        .into_response()
}

/// The answer `answer` makes, with the `ETag` of `version` and the catalog's
/// `Cache-Control`; `304` without a body when the request's
/// `If-None-Match` has that `ETag` already.
fn cached<T: Serialize>(
    headers: &HeaderMap,
    version: &str,
    answer: impl FnOnce() -> Result<T, CatalogError>,
) -> Result<Response, Response> {
    // Weak: the edge may compress the body, and the answer means the same.
    let etag = format!("W/\"{version}\"");
    let mut response = if if_none_match(headers, &etag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        Json(answer().map_err(bad_request)?).into_response()
    };
    let out = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&etag) {
        out.insert(header::ETAG, value);
    }
    out.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(CATALOG_CACHE_CONTROL),
    );
    Ok(response)
}

/// Whether `If-None-Match` names `etag`, compared weakly, or is `*`.
fn if_none_match(headers: &HeaderMap, etag: &str) -> bool {
    let opaque = |tag: &str| tag.trim().trim_start_matches("W/").to_owned();
    let ours = opaque(etag);
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|tag| tag.trim() == "*" || opaque(tag) == ours)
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
        (status = 304, description = "The capability has not changed since the ETag given"),
        (status = 404, description = "Agent or capability not found"),
    )
)]
pub async fn get_capability_handler(
    OrgId(tenant_id): OrgId,
    State(engine): State<std::sync::Arc<dyn Engine>>,
    Path((name, capability_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    // The agent's version, when the catalog has it, answers a repeat ask
    // without fetching the agent.
    let catalog = catalog_of(engine.as_ref(), &tenant_id).await?;
    let catalog_agent = catalog.agent(&name);
    let version = catalog_agent.map(|agent| agent.version());
    if let Some(version) = &version
        && if_none_match(&headers, &format!("W/\"{version}\""))
    {
        return cached(&headers, version, || Ok(()));
    }
    let agent = find_agent(engine.as_ref(), &tenant_id, &name).await?;
    // The capability with the given id, ignoring ASCII case.
    let capability = agent
        .and_then(|agent| {
            agent
                .capabilities
                .into_iter()
                .find(|capability| capability.id.eq_ignore_ascii_case(&capability_id))
        })
        .ok_or_else(|| StatusCode::NOT_FOUND.into_response())?;
    // The connection types it takes, by name, as the catalog's summary of it
    // says (the engine resolves them against the connection types it offers).
    let connection_types = catalog_agent
        .and_then(|agent| {
            agent
                .capabilities
                .iter()
                .find(|summary| summary.id == capability.id)
        })
        .map(|summary| summary.connection_types.clone())
        .unwrap_or_default();
    let capability = CapabilityWithConnectionTypes {
        capability,
        connection_types,
    };
    match version {
        Some(version) => cached(&headers, &version, || Ok(capability)),
        None => Ok(Json(capability).into_response()),
    }
}

/// A capability as `GET /api/runtime/agents/{name}/capabilities/{capability_id}`
/// answers it: its metadata, and the connection types it takes by name.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct CapabilityWithConnectionTypes {
    #[serde(flatten)]
    capability: runtara_dsl::agent_meta::CapabilityInfo,
    connection_types: Vec<crate::api::dto::operators::ConnectionTypeRef>,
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
            "/api/runtime/agents/{name}/capabilities",
            get(list_agent_capabilities_handler),
        )
        .route(
            "/api/runtime/agents/{name}/capabilities/{capability_id}",
            get(get_capability_handler),
        )
        .route(
            "/api/runtime/capabilities/search",
            get(search_capabilities_handler),
        )
        .route(
            "/api/runtime/capabilities/schemas",
            axum::routing::post(capability_schemas_handler),
        )
        .with_state(engine)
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
    use axum::body::Body;
    use axum::http::{Method, Request};
    use http_body_util::BodyExt;
    use runtara_dsl::agent_meta::workflow_agent_info;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;
    use crate::auth::{AuthContext, AuthMethod};

    // No other test uses this tenant: what it publishes is its own.
    const TENANT: &str = "catalog-handlers-tenant";

    struct Answer {
        status: StatusCode,
        headers: HeaderMap,
        body: Value,
    }

    async fn call(path: &str, body: Option<Value>, if_none_match: Option<&str>) -> Answer {
        let method = if body.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json");
        if let Some(tag) = if_none_match {
            request = request.header(header::IF_NONE_MATCH, tag);
        }
        let mut request = request
            .body(match body {
                Some(body) => Body::from(body.to_string()),
                None => Body::empty(),
            })
            .unwrap();
        request.extensions_mut().insert(AuthContext::new(
            TENANT.into(),
            "tester".into(),
            AuthMethod::Jwt,
        ));
        let response = agent_lookup_routes().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Answer {
            status,
            headers,
            body,
        }
    }

    fn ids(list: &Value) -> Vec<&str> {
        list.as_array()
            .unwrap()
            .iter()
            .map(|a| a["id"].as_str().unwrap())
            .collect()
    }

    #[tokio::test]
    async fn the_catalog_routes_page_search_cache_and_batch_a_tenants_agents() {
        crate::config::init_for_test();
        let data_dir = tempfile::tempdir().unwrap();
        crate::workflow_agents::with_test_data_dir(data_dir.path().to_path_buf(), async {
            let wasm = data_dir.path().join("agent.wasm");
            std::fs::write(&wasm, b"").unwrap();
            for (slug, name) in [
                ("alpha-agent", "Alpha"),
                ("beta-agent", "Beta invoices"),
                ("gamma-agent", "Gamma"),
            ] {
                let info =
                    workflow_agent_info(slug, name, "", &Default::default(), &Default::default());
                crate::workflow_agents::stage(TENANT, slug, &wasm, &info)
                    .await
                    .unwrap();
            }

            // Without q, limit and cursor: the full list, as it always was.
            let full = call("/api/runtime/agents", None, None).await;
            assert_eq!(full.status, StatusCode::OK);
            assert_eq!(
                ids(&full.body["agents"]),
                ["alpha-agent", "beta-agent", "gamma-agent"]
            );
            assert!(full.body["agents"][0].get("componentBacked").is_some());
            assert!(full.body.get("nextCursor").is_none());
            assert!(full.headers.get(header::ETAG).is_none());

            // Paged, with a cursor, an ETag and the catalog's Cache-Control.
            let first = call("/api/runtime/agents?limit=2", None, None).await;
            assert_eq!(first.status, StatusCode::OK);
            assert_eq!(ids(&first.body["agents"]), ["alpha-agent", "beta-agent"]);
            assert_eq!(first.body["agents"][0]["capabilityCount"], 1);
            assert_eq!(first.body["agents"][0]["published"], true);
            assert_eq!(first.headers[header::CACHE_CONTROL], CATALOG_CACHE_CONTROL);
            let etag = first.headers[header::ETAG].to_str().unwrap().to_owned();
            assert!(etag.starts_with("W/\""), "{etag}");
            let cursor = first.body["nextCursor"].as_str().unwrap();
            let second = call(
                &format!("/api/runtime/agents?limit=2&cursor={cursor}"),
                None,
                None,
            )
            .await;
            assert_eq!(ids(&second.body["agents"]), ["gamma-agent"]);
            assert_eq!(second.body["nextCursor"], Value::Null);

            // A repeat ask with the ETag: 304, no body.
            let again = call("/api/runtime/agents?limit=2", None, Some(&etag)).await;
            assert_eq!(again.status, StatusCode::NOT_MODIFIED);
            assert_eq!(again.body, Value::Null);
            assert_eq!(again.headers[header::ETAG], etag.as_str());
            let other = call("/api/runtime/agents?limit=2", None, Some("W/\"other\"")).await;
            assert_eq!(other.status, StatusCode::OK);

            // Filtered; and refused when too long or with a cursor not given.
            let found = call("/api/runtime/agents?q=INVOICE", None, None).await;
            assert_eq!(ids(&found.body["agents"]), ["beta-agent"]);
            let long = "x".repeat(201);
            let refused = call(&format!("/api/runtime/agents?q={long}"), None, None).await;
            assert_eq!(refused.status, StatusCode::BAD_REQUEST);
            let refused = call("/api/runtime/agents?cursor=nonsense!", None, None).await;
            assert_eq!(refused.status, StatusCode::BAD_REQUEST);

            // One agent's capabilities, as summaries.
            let caps = call("/api/runtime/agents/alpha_agent/capabilities", None, None).await;
            assert_eq!(caps.status, StatusCode::OK);
            assert_eq!(caps.body["agent"]["id"], "alpha-agent");
            assert_eq!(ids(&caps.body["capabilities"]), ["run"]);
            assert!(caps.body["capabilities"][0].get("inputs").is_none());
            let missing = call("/api/runtime/agents/ghost/capabilities", None, None).await;
            assert_eq!(missing.status, StatusCode::NOT_FOUND);

            // The schema of one, cached by the agent's version.
            let agent_etag = caps.headers[header::ETAG].to_str().unwrap().to_owned();
            let schema = call(
                "/api/runtime/agents/alpha-agent/capabilities/run",
                None,
                None,
            )
            .await;
            assert_eq!(schema.status, StatusCode::OK);
            assert_eq!(schema.body["id"], "run");
            assert_eq!(schema.headers[header::ETAG], agent_etag.as_str());
            let schema = call(
                "/api/runtime/agents/alpha-agent/capabilities/run",
                None,
                Some(&agent_etag),
            )
            .await;
            assert_eq!(schema.status, StatusCode::NOT_MODIFIED);

            // Search, grouped by agent.
            let search = call("/api/runtime/capabilities/search?q=gam", None, None).await;
            assert_eq!(search.status, StatusCode::OK);
            let groups = search.body["groups"].as_array().unwrap();
            assert_eq!(groups.len(), 1, "{:#}", search.body);
            assert_eq!(groups[0]["agent"]["id"], "gamma-agent");
            assert_eq!(ids(&groups[0]["capabilities"]), ["run"]);
            assert!(search.headers.get(header::ETAG).is_some());

            // Schemas in a batch, those not found apart.
            let batch = call(
                "/api/runtime/capabilities/schemas",
                Some(json!({"capabilities": [
                    {"agentId": "alpha-agent", "capabilityId": "run"},
                    {"agentId": "alpha-agent", "capabilityId": "RUN"},
                    {"agentId": "alpha-agent", "capabilityId": "nope"},
                    {"agentId": "ghost", "capabilityId": "run"},
                    {"agentId": "beta-agent", "capabilityId": "run"},
                ]})),
                None,
            )
            .await;
            assert_eq!(batch.status, StatusCode::OK, "{:#}", batch.body);
            assert_eq!(ids(&batch.body["agents"]), ["alpha-agent", "beta-agent"]);
            assert_eq!(ids(&batch.body["agents"][0]["capabilities"]), ["run"]);
            assert!(batch.body["agents"][0]["capabilities"][0]["inputs"].is_array());
            assert_eq!(
                batch.body["notFound"],
                json!([
                    {"agentId": "alpha-agent", "capabilityId": "nope"},
                    {"agentId": "ghost", "capabilityId": "run"},
                ])
            );
            let too_many: Vec<Value> = (0..=agent_catalog::MAX_SCHEMA_PAIRS)
                .map(|_| json!({"agentId": "alpha-agent", "capabilityId": "run"}))
                .collect();
            let refused = call(
                "/api/runtime/capabilities/schemas",
                Some(json!({ "capabilities": too_many })),
                None,
            )
            .await;
            assert_eq!(refused.status, StatusCode::BAD_REQUEST);
        })
        .await;
    }

    #[test]
    fn if_none_match_compares_weakly_and_takes_lists_and_star() {
        let with = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::IF_NONE_MATCH, HeaderValue::from_str(value).unwrap());
            headers
        };
        assert!(if_none_match(&with("W/\"abc\""), "W/\"abc\""));
        assert!(if_none_match(&with("\"abc\""), "W/\"abc\""));
        assert!(if_none_match(&with("\"x\", W/\"abc\""), "W/\"abc\""));
        assert!(if_none_match(&with("*"), "W/\"abc\""));
        assert!(!if_none_match(&with("W/\"abd\""), "W/\"abc\""));
        assert!(!if_none_match(&HeaderMap::new(), "W/\"abc\""));
    }
}

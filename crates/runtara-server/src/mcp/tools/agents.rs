use rmcp::model::{CallToolResult, ContentBlock};
use schemars::JsonSchema;
use serde::Deserialize;

use super::super::server::SmoMcpServer;
use super::internal_api::{api_get, api_post, normalize_json_arg, validate_path_param};

fn json_result(value: serde_json::Value) -> Result<CallToolResult, rmcp::ErrorData> {
    Ok(CallToolResult::success(vec![ContentBlock::text(
        serde_json::to_string_pretty(&value).unwrap_or_default(),
    )]))
}

// ===== Parameter Structs =====

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListAgentsParams {
    #[schemars(
        description = "Text to match against agents' and their capabilities' ids, names and descriptions (case- and accent-insensitive). Omit to list every agent."
    )]
    pub q: Option<String>,
    #[schemars(description = "Agents per page: default 50, at most 200.")]
    pub limit: Option<usize>,
    #[schemars(description = "The nextCursor of the previous page.")]
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchCapabilitiesParams {
    #[schemars(
        description = "What to look for, e.g. 'create invoice', 'http', 'csv' (case- and accent-insensitive)."
    )]
    pub q: String,
    #[schemars(description = "Agents (groups) per page: default 50, at most 200.")]
    pub limit: Option<usize>,
    #[schemars(description = "The nextCursor of the previous page.")]
    pub cursor: Option<String>,
    #[schemars(description = "Capabilities per agent: default 5, at most 50.")]
    pub per_agent: Option<usize>,
    #[schemars(
        description = "To see more of one agent's matches: its agent id, with that group's nextCursor as cursor. Answers that agent's matching capabilities only."
    )]
    pub agent_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetAgentParams {
    #[schemars(
        description = "Agent ID — same value used in agentId field of Agent steps (e.g., 'utils', 'transform', 'shopify', 'http', 'openai')"
    )]
    pub agent_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetCapabilityParams {
    #[schemars(description = "Agent ID (e.g., 'http', 'shopify', 'utils')")]
    pub agent_id: String,
    #[schemars(
        description = "Capability ID — the hyphenated id (e.g., 'http-request', 'country-name-to-iso-code', 'graphql'), NOT the underscored name"
    )]
    pub capability_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TestCapabilityParams {
    #[schemars(description = "Agent ID (e.g., 'http', 'shopify', 'utils')")]
    pub agent_id: String,
    #[schemars(
        description = "Capability ID — the hyphenated id (e.g., 'http-request', 'country-name-to-iso-code'), NOT the underscored name"
    )]
    pub capability_id: String,
    #[schemars(description = "Test input data as JSON")]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::json_object_schema")]
    pub inputs: serde_json::Value,
    #[schemars(
        description = "Connection ID (required for agents that need credentials, e.g. shopify, openai). Use list_connections to find available connections."
    )]
    pub connection_id: Option<String>,
    #[schemars(
        description = "Optional within-tenant permission set narrowing what this agent test launch may reach (fields: start, signal, control, connections, publicHttp, reads)"
    )]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub permissions: Option<serde_json::Value>,
}

// ===== Tool Implementations =====

/// `path` with the query parameters that have a value.
fn with_query(path: &str, params: &[(&str, Option<String>)]) -> String {
    let query: Vec<String> = params
        .iter()
        .filter_map(|(key, value)| {
            value
                .as_ref()
                .map(|value| format!("{key}={}", urlencoding::encode(value)))
        })
        .collect();
    if query.is_empty() {
        path.to_owned()
    } else {
        format!("{path}?{}", query.join("&"))
    }
}

/// A page of agent summaries (always paged, so an AI client's context holds
/// one page, not every agent).
pub async fn list_agents(
    server: &SmoMcpServer,
    params: ListAgentsParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let limit = params
        .limit
        .unwrap_or(crate::api::services::agent_catalog::DEFAULT_LIMIT);
    let path = with_query(
        "/api/runtime/agents",
        &[
            ("q", params.q),
            ("limit", Some(limit.to_string())),
            ("cursor", params.cursor),
        ],
    );
    json_result(api_get(server, &path).await?)
}

/// Capabilities matching a query across every agent, grouped by agent; or,
/// given an agent, more of that agent's matches.
pub async fn search_capabilities(
    server: &SmoMcpServer,
    params: SearchCapabilitiesParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let path = match &params.agent_id {
        Some(agent_id) => {
            validate_path_param("agent_id", agent_id)?;
            with_query(
                &format!("/api/runtime/agents/{agent_id}/capabilities"),
                &[
                    ("q", Some(params.q)),
                    ("limit", params.limit.map(|l| l.to_string())),
                    ("cursor", params.cursor),
                ],
            )
        }
        None => with_query(
            "/api/runtime/capabilities/search",
            &[
                ("q", Some(params.q)),
                ("limit", params.limit.map(|l| l.to_string())),
                ("cursor", params.cursor),
                ("per_agent", params.per_agent.map(|n| n.to_string())),
            ],
        ),
    };
    json_result(api_get(server, &path).await?)
}

pub async fn get_agent(
    server: &SmoMcpServer,
    params: GetAgentParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("agent_id", &params.agent_id)?;
    let mut result = api_get(server, &format!("/api/runtime/agents/{}", params.agent_id)).await?;

    // Slim down capabilities and reduce id/name confusion.
    // The `id` field (hyphenated, e.g., "http-request") is what capabilityId expects.
    // Remove `name` (underscored, e.g., "http_request") to avoid confusion.
    // Use get_capability for full input/output schemas.
    let capabilities_ptr = if result.pointer("/capabilities").is_some() {
        "/capabilities"
    } else {
        "/data/capabilities"
    };
    if let Some(capabilities) = result
        .pointer_mut(capabilities_ptr)
        .and_then(|v| v.as_array_mut())
    {
        for cap in capabilities {
            if let Some(obj) = cap.as_object_mut() {
                obj.remove("inputs");
                obj.remove("output");
                obj.remove("knownErrors");
                obj.remove("inputType");
                obj.remove("name"); // Remove underscored name — id is the canonical identifier
            }
        }
    }

    json_result(result)
}

pub async fn get_capability(
    server: &SmoMcpServer,
    params: GetCapabilityParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("agent_id", &params.agent_id)?;
    validate_path_param("capability_id", &params.capability_id)?;
    let result = api_get(
        server,
        &format!(
            "/api/runtime/agents/{}/capabilities/{}",
            params.agent_id, params.capability_id
        ),
    )
    .await?;
    json_result(result)
}

pub async fn test_capability(
    server: &SmoMcpServer,
    params: TestCapabilityParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("agent_id", &params.agent_id)?;
    validate_path_param("capability_id", &params.capability_id)?;
    let inputs = normalize_json_arg(params.inputs, "inputs")?;
    // A capability tagged `runtime:requires-run` needs a calling run (and a
    // step operation), which a test invocation never has; answer without
    // spending a test run on it.
    let capability = api_get(
        server,
        &format!(
            "/api/runtime/agents/{}/capabilities/{}",
            params.agent_id, params.capability_id
        ),
    )
    .await?;
    if requires_run(&capability) {
        return json_result(requires_run_result(&params.capability_id));
    }
    let mut body = serde_json::json!({
        "input": inputs,
    });
    if let Some(conn_id) = &params.connection_id {
        body["connectionId"] = serde_json::json!(conn_id);
    }
    if let Some(permissions) = params.permissions {
        body["permissions"] = normalize_json_arg(permissions, "permissions")?;
    }
    let result = api_post(
        server,
        &format!(
            "/api/runtime/agents/{}/capabilities/{}/test",
            params.agent_id, params.capability_id
        ),
        Some(body),
    )
    .await?;
    json_result(result)
}

/// Whether a capability's metadata carries
/// [`runtara_control_contract::REQUIRES_RUN_TAG`].
fn requires_run(capability: &serde_json::Value) -> bool {
    capability["tags"].as_array().is_some_and(|tags| {
        tags.iter()
            .any(|tag| tag.as_str() == Some(runtara_control_contract::REQUIRES_RUN_TAG))
    })
}

/// The test response for a run-only capability, in the shape of the test
/// endpoint (`error` is `CODE: message`).
fn requires_run_result(capability_id: &str) -> serde_json::Value {
    serde_json::json!({
        "success": false,
        "error": format!(
            "{}: {capability_id} only runs as a step of a workflow run; call it from a workflow's Lisp source (edit_source) and execute the workflow",
            runtara_control_contract::CONTROL_REQUIRES_INSTANCE
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_published_workflow_agent_is_known_to_agent_lookup_for_its_tenant_only() {
        use runtara_dsl::agent_meta::workflow_agent_info;

        // No other test uses these tenants, so code that resolves a tenant's
        // agents while `DATA_DIR` points here never sees the one staged below.
        const PUBLISHER: &str = "lookup-publisher";
        const OTHER: &str = "lookup-other-tenant";

        crate::config::init_for_test();
        let data_dir = tempfile::tempdir().unwrap();
        crate::workflow_agents::with_test_data_dir(data_dir.path().to_path_buf(), async {
            let wasm = data_dir.path().join("published-child.wasm");
            std::fs::write(&wasm, b"").unwrap();
            crate::workflow_agents::stage(
                PUBLISHER,
                "published-child",
                &wasm,
                &workflow_agent_info(
                    "published-child",
                    "Published child",
                    "",
                    &Default::default(),
                    &Default::default(),
                ),
            )
            .await
            .unwrap();

            let pool = sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://localhost/runtara_mcp_agent_lookup_test")
                .unwrap();
            let server = |tenant: &str| {
                SmoMcpServer::new(
                    pool.clone(),
                    crate::engine::without_runtime(),
                    Some(tenant.to_owned()),
                    crate::api::handlers::operators::agent_lookup_routes(),
                )
            };
            let json = |result: CallToolResult| -> serde_json::Value {
                serde_json::from_str(&result.content[0].as_text().expect("text content").text)
                    .expect("tool result is JSON")
            };
            let agent_ids = |listing: serde_json::Value| -> Vec<String> {
                listing["agents"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|a| a["id"].as_str().unwrap().to_string())
                    .collect()
            };
            let get = |tenant: &str| {
                let server = server(tenant);
                async move {
                    let agent_id = "published-child".into();
                    get_agent(&server, GetAgentParams { agent_id }).await
                }
            };

            let list = |tenant: &str| {
                let server = server(tenant);
                async move { list_agents(&server, ListAgentsParams::default()).await }
            };
            let listing = json(list(PUBLISHER).await.unwrap());
            assert_eq!(agent_ids(listing.clone()), ["published-child"]);
            assert_eq!(listing["agents"][0]["published"], true, "{listing:#}");
            assert_eq!(listing["agents"][0]["capabilityCount"], 1, "{listing:#}");
            assert_eq!(listing["nextCursor"], serde_json::Value::Null);
            let found = json(
                search_capabilities(
                    &server(PUBLISHER),
                    SearchCapabilitiesParams {
                        q: "published".into(),
                        limit: None,
                        cursor: None,
                        per_agent: None,
                        agent_id: None,
                    },
                )
                .await
                .unwrap(),
            );
            assert_eq!(found["groups"][0]["agent"]["id"], "published-child");
            assert_eq!(found["groups"][0]["capabilities"][0]["id"], "run");
            assert!(
                found["groups"][0]["capabilities"][0]
                    .get("inputs")
                    .is_none(),
                "a search answers no schema: {found:#}"
            );
            let more = json(
                search_capabilities(
                    &server(PUBLISHER),
                    SearchCapabilitiesParams {
                        q: "run".into(),
                        limit: None,
                        cursor: None,
                        per_agent: None,
                        agent_id: Some("published-child".into()),
                    },
                )
                .await
                .unwrap(),
            );
            assert_eq!(more["capabilities"][0]["id"], "run", "{more:#}");
            let agent = json(get(PUBLISHER).await.expect("the publisher sees it"));
            assert_eq!(
                (&agent["id"], &agent["capabilities"][0]["id"]),
                (
                    &serde_json::json!("published-child"),
                    &serde_json::json!("run")
                ),
                "{agent:#}"
            );
            let capability = json(
                get_capability(
                    &server(PUBLISHER),
                    GetCapabilityParams {
                        agent_id: "published-child".into(),
                        capability_id: "run".into(),
                    },
                )
                .await
                .expect("the publisher gets its capability"),
            );
            assert_eq!(capability["id"], "run", "{capability:#}");

            let listing = json(list(OTHER).await.unwrap());
            assert!(agent_ids(listing).is_empty());
            let not_found = |err: rmcp::ErrorData| err.message.contains("404");
            assert!(
                get(OTHER).await.map(json).map_err(not_found).unwrap_err(),
                "another tenant does not find it"
            );
            assert!(
                api_get(&server(OTHER), "/api/runtime/agents/published-child")
                    .await
                    .map_err(not_found)
                    .unwrap_err(),
                "and neither does the REST lookup"
            );
        })
        .await;
    }

    #[test]
    fn run_only_capabilities_answer_requires_instance_without_running() {
        let run_only = serde_json::json!({"id": "cancel", "tags": ["runtime:requires-run"]});
        assert!(requires_run(&run_only));
        assert!(!requires_run(&serde_json::json!({"id": "get"})));
        assert!(!requires_run(
            &serde_json::json!({"id": "x", "tags": ["memory:read"]})
        ));
        let result = requires_run_result("cancel");
        assert_eq!(result["success"], false);
        assert!(
            result["error"]
                .as_str()
                .unwrap()
                .starts_with("CONTROL_REQUIRES_INSTANCE: cancel ")
        );
    }

    fn generated_property_schema<T: JsonSchema>(property: &str) -> serde_json::Value {
        let schema = serde_json::to_value(schemars::schema_for!(T)).unwrap();
        schema
            .get("properties")
            .and_then(|p| p.get(property))
            .cloned()
            .unwrap_or_else(|| panic!("missing property schema for {property}: {schema:#}"))
    }

    /// Regression for SYN-447: a bare `serde_json::Value` param without a
    /// `schema_with` emits a description-only schema (no `type`), which makes
    /// MCP clients forward the value as a JSON-encoded string.
    #[test]
    fn test_capability_inputs_schema_declares_object() {
        let inputs = generated_property_schema::<TestCapabilityParams>("inputs");
        assert_eq!(inputs["type"], "object", "{inputs:#}");
    }
}

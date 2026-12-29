use rmcp::model::{CallToolResult, ContentBlock};
use schemars::JsonSchema;
use serde::Deserialize;

use super::super::server::SmoMcpServer;
use super::internal_api::{
    api_delete, api_get, api_post, api_put, normalize_json_arg, validate_path_param,
};

fn json_result(value: serde_json::Value) -> Result<CallToolResult, rmcp::ErrorData> {
    Ok(CallToolResult::success(vec![ContentBlock::text(
        serde_json::to_string_pretty(&value).unwrap_or_default(),
    )]))
}

// ===== Parameter Structs =====

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListConnectionsParams {
    #[schemars(
        description = "Filter by integration type (the connection's `integrationId`, e.g., 'http_bearer', 'openai_api_key', 'mcp'). Discover valid values from each agent's `integrationIds` field returned by list_agents — do not pass an agent id like 'http' here."
    )]
    pub integration_id: Option<String>,
    #[schemars(description = "Filter by Space ID (from list_spaces)")]
    pub space_id: Option<String>,
    #[schemars(description = "Filter by secondary-dimension cut/tag Space ID (from list_spaces)")]
    pub cut: Option<String>,
    #[schemars(description = "Include descendant spaces when space_id is set")]
    pub deep: Option<bool>,
    #[schemars(description = "Filter by connection status (e.g., 'active', 'pending', 'error')")]
    pub status: Option<String>,
    #[schemars(description = "Search connections by title (automatically selects summary view)")]
    pub q: Option<String>,
    #[schemars(description = "Optional view mode: 'summary' returns paged Space summaries")]
    pub view: Option<String>,
    #[schemars(
        description = "Optional flag filter: 'attention' (automatically selects summary view)"
    )]
    pub flag: Option<String>,
    #[schemars(
        description = "Optional sort: 'health' or 'name' (automatically selects summary view)"
    )]
    pub sort: Option<String>,
    #[schemars(description = "Page number (0-based, used with summary view)")]
    pub page: Option<i64>,
    #[schemars(description = "Page size (1..=200, used with summary view)")]
    pub size: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListIntegrationsParams {
    #[schemars(
        description = "When true, omit per-field schema and return only {integrationId, displayName, description, category} for each integration. Default false."
    )]
    pub summary: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetIntegrationParams {
    #[schemars(
        description = "The integration id (e.g. 'http_bearer', 'openai_api_key'). Discover valid values from list_integrations or each agent's `integrationIds` returned by list_agents."
    )]
    pub integration_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DescribeConnectionParams {
    #[schemars(description = "Connection UUID returned by list_connections")]
    pub connection_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetConnectionParams {
    #[schemars(description = "Connection UUID returned by list_connections")]
    pub connection_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetConnectionOverviewParams {
    #[schemars(description = "Connection UUID returned by list_connections")]
    pub connection_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateConnectionParams {
    #[schemars(description = "Connection UUID returned by list_connections")]
    pub connection_id: String,
    #[schemars(
        description = "Optimistic concurrency token from get_connection (`connection.editProjection.version`). Required on every update."
    )]
    pub version: String,
    #[schemars(description = "Optional new human-readable title")]
    pub title: Option<String>,
    #[schemars(
        description = "Optional target home Space ID (from list_spaces). Must be the top space or a primary-dimension space."
    )]
    pub space_id: Option<String>,
    #[schemars(
        description = "Optional replacement list of secondary-dimension tag Space IDs (from list_spaces). Pass [] to clear tags."
    )]
    pub tags: Option<Vec<String>>,
    #[schemars(description = "Optional list of agent IDs this connection is the default for")]
    pub default_for: Option<Vec<String>>,
    #[schemars(
        description = "Optional expiry timestamp in RFC 3339 format (pass empty string to clear)"
    )]
    pub valid_until: Option<String>,
    #[schemars(
        description = "Optional rate limit config JSON object ({requestsPerSecond, burstSize, retryOnLimit, maxRetries, maxWaitMs})"
    )]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub rate_limit_config: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteConnectionParams {
    #[schemars(description = "Connection UUID to delete")]
    pub connection_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TestConnectionParams {
    #[schemars(description = "Connection UUID to test connectivity against")]
    pub connection_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StartConnectionAuthorizationParams {
    #[schemars(description = "Connection UUID returned by list_connections")]
    pub connection_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolveConnectionResourceParams {
    #[schemars(description = "Connection UUID returned by list_connections")]
    pub connection_id: String,
    #[schemars(
        description = "Connection-local resource name returned by describe_connection, such as 'models', 'bedrock.models', or 'sqs.queues'"
    )]
    pub resource_name: String,
    #[schemars(
        description = "Optional free-text search. The connection extractor translates it to provider-native matching or prefix behavior."
    )]
    pub search: Option<String>,
    #[schemars(description = "Opaque pagination cursor returned as nextCursor")]
    pub cursor: Option<String>,
    #[schemars(
        description = "Maximum number of normalized resource items to return (server maximum: 1000)"
    )]
    pub limit: Option<u32>,
}

// ===== Tool Implementations =====

pub async fn list_connections(
    server: &SmoMcpServer,
    params: ListConnectionsParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let mut query = Vec::new();
    if let Some(id) = &params.integration_id {
        query.push(format!("integrationId={}", urlencoding::encode(id)));
    }
    if let Some(space_id) = &params.space_id {
        query.push(format!("spaceId={}", urlencoding::encode(space_id)));
    }
    if let Some(cut) = &params.cut {
        query.push(format!("cut={}", urlencoding::encode(cut)));
    }
    if let Some(deep) = params.deep {
        query.push(format!("deep={deep}"));
    }
    if let Some(status) = &params.status {
        query.push(format!("status={}", urlencoding::encode(status)));
    }
    if let Some(q) = &params.q {
        query.push(format!("q={}", urlencoding::encode(q)));
    }
    let effective_view = params.view.as_deref().or_else(|| {
        if params.q.is_some()
            || params.flag.is_some()
            || params.sort.is_some()
            || params.page.is_some()
            || params.size.is_some()
        {
            Some("summary")
        } else {
            None
        }
    });
    if let Some(view) = effective_view {
        query.push(format!("view={}", urlencoding::encode(view)));
    }
    if let Some(flag) = &params.flag {
        query.push(format!("flag={}", urlencoding::encode(flag)));
    }
    if let Some(sort) = &params.sort {
        query.push(format!("sort={}", urlencoding::encode(sort)));
    }
    if let Some(page) = params.page {
        query.push(format!("page={page}"));
    }
    if let Some(size) = params.size {
        query.push(format!("size={size}"));
    }
    let qs = if query.is_empty() {
        String::new()
    } else {
        format!("?{}", query.join("&"))
    };
    let result = api_get(server, &format!("/api/runtime/connections{}", qs)).await?;
    json_result(result)
}

pub async fn list_integrations(
    server: &SmoMcpServer,
    params: ListIntegrationsParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let mut result = api_get(server, "/api/runtime/connections/types").await?;

    // In summary mode, drop the heavy per-field schemas. Useful when the LLM
    // is just discovering available integration_ids, not building a connection
    // form.
    if params.summary.unwrap_or(false)
        && let Some(types) = result
            .pointer_mut("/connectionTypes")
            .and_then(|v| v.as_array_mut())
    {
        for t in types {
            if let Some(obj) = t.as_object_mut() {
                obj.remove("fields");
                obj.remove("defaultRateLimitConfig");
                obj.remove("oauthConfig");
            }
        }
    }

    json_result(result)
}

pub async fn get_integration(
    server: &SmoMcpServer,
    params: GetIntegrationParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("integration_id", &params.integration_id)?;
    let result = api_get(
        server,
        &format!("/api/runtime/connections/types/{}", params.integration_id),
    )
    .await?;
    json_result(result)
}

pub async fn describe_connection(
    server: &SmoMcpServer,
    params: DescribeConnectionParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("connection_id", &params.connection_id)?;
    let result = api_get(
        server,
        &format!("/api/runtime/connections/{}/metadata", params.connection_id),
    )
    .await?;
    json_result(result)
}

pub async fn get_connection(
    server: &SmoMcpServer,
    params: GetConnectionParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("connection_id", &params.connection_id)?;
    let result = api_get(
        server,
        &format!("/api/runtime/connections/{}", params.connection_id),
    )
    .await?;
    json_result(result)
}

pub async fn get_connection_overview(
    server: &SmoMcpServer,
    params: GetConnectionOverviewParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("connection_id", &params.connection_id)?;
    let result = api_get(
        server,
        &format!("/api/runtime/connections/{}/overview", params.connection_id),
    )
    .await?;
    json_result(result)
}

pub async fn update_connection(
    server: &SmoMcpServer,
    params: UpdateConnectionParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("connection_id", &params.connection_id)?;
    let mut body = serde_json::Map::new();
    body.insert("version".into(), serde_json::json!(params.version));
    if let Some(title) = params.title {
        body.insert("title".into(), serde_json::json!(title));
    }
    if let Some(space_id) = params.space_id {
        body.insert("spaceId".into(), serde_json::json!(space_id));
    }
    if let Some(tags) = params.tags {
        body.insert("tags".into(), serde_json::json!(tags));
    }
    if let Some(default_for) = params.default_for {
        body.insert("defaultFor".into(), serde_json::json!(default_for));
    }
    if let Some(valid_until) = params.valid_until {
        body.insert("validUntil".into(), serde_json::json!(valid_until));
    }
    if let Some(rl) = params.rate_limit_config {
        body.insert(
            "rateLimitConfig".into(),
            normalize_json_arg(rl, "rate_limit_config")?,
        );
    }
    let result = api_put(
        server,
        &format!("/api/runtime/connections/{}", params.connection_id),
        Some(serde_json::Value::Object(body)),
    )
    .await?;
    json_result(result)
}

pub async fn delete_connection(
    server: &SmoMcpServer,
    params: DeleteConnectionParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("connection_id", &params.connection_id)?;
    let result = api_delete(
        server,
        &format!("/api/runtime/connections/{}", params.connection_id),
    )
    .await?;
    json_result(result)
}

pub async fn test_connection(
    server: &SmoMcpServer,
    params: TestConnectionParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("connection_id", &params.connection_id)?;
    let result = api_post(
        server,
        &format!("/api/runtime/connections/{}/test", params.connection_id),
        None,
    )
    .await?;
    json_result(result)
}

pub async fn start_connection_authorization(
    server: &SmoMcpServer,
    params: StartConnectionAuthorizationParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("connection_id", &params.connection_id)?;
    let result = api_post(
        server,
        &format!(
            "/api/runtime/connections/{}/oauth/link",
            params.connection_id
        ),
        None,
    )
    .await?;
    json_result(result)
}

fn resource_request(params: &ResolveConnectionResourceParams) -> serde_json::Value {
    let mut request = serde_json::Map::new();
    request.insert(
        "resourceName".into(),
        serde_json::Value::String(params.resource_name.clone()),
    );
    if let Some(search) = &params.search {
        request.insert("search".into(), serde_json::Value::String(search.clone()));
    }
    if let Some(cursor) = &params.cursor {
        request.insert("cursor".into(), serde_json::Value::String(cursor.clone()));
    }
    if let Some(limit) = params.limit {
        request.insert("limit".into(), serde_json::json!(limit));
    }
    serde_json::Value::Object(request)
}

pub async fn resolve_connection_resource(
    server: &SmoMcpServer,
    params: ResolveConnectionResourceParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("connection_id", &params.connection_id)?;
    let result = api_post(
        server,
        &format!(
            "/api/runtime/connections/{}/resources",
            params.connection_id
        ),
        Some(resource_request(&params)),
    )
    .await?;
    json_result(result)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::Json;
    use axum::extract::{Path, State};
    use axum::routing::{get, post};
    use sqlx::postgres::PgPoolOptions;

    use super::*;

    #[test]
    fn resource_resolution_schema_is_generic_and_closed() {
        let schema =
            serde_json::to_value(schemars::schema_for!(ResolveConnectionResourceParams)).unwrap();
        let properties = schema["properties"].as_object().unwrap();
        assert_eq!(
            properties.keys().map(String::as_str).collect::<Vec<_>>(),
            vec![
                "connection_id",
                "cursor",
                "limit",
                "resource_name",
                "search"
            ]
        );
        assert_eq!(schema["additionalProperties"], false);
        assert!(properties.get("arguments").is_none());
        assert!(properties.get("provider").is_none());
    }

    #[test]
    fn resource_resolution_body_uses_only_public_contract_fields() {
        let body = resource_request(&ResolveConnectionResourceParams {
            connection_id: "conn-1".into(),
            resource_name: "sqs.queues".into(),
            search: Some("orders".into()),
            cursor: Some("next-1".into()),
            limit: Some(25),
        });

        assert_eq!(
            body,
            serde_json::json!({
                "resourceName": "sqs.queues",
                "search": "orders",
                "cursor": "next-1",
                "limit": 25
            })
        );
    }

    #[derive(Clone, Default)]
    struct CapturedResourceRequest(Arc<Mutex<Option<serde_json::Value>>>);

    async fn describe_fixture(Path(connection_id): Path<String>) -> Json<serde_json::Value> {
        Json(serde_json::json!({
            "connectionId": connection_id,
            "integrationId": "openai_api_key",
            "status": "ACTIVE",
            "resources": [{
                "name": "models",
                "description": "Available OpenAI models"
            }]
        }))
    }

    async fn resolve_fixture(
        State(captured): State<CapturedResourceRequest>,
        Path(_connection_id): Path<String>,
        Json(body): Json<serde_json::Value>,
    ) -> Json<serde_json::Value> {
        *captured.0.lock().unwrap() = Some(body);
        Json(serde_json::json!({
            "items": [{"value": "gpt-4o", "label": "gpt-4o"}],
            "nextCursor": null,
            "fetchedAt": "2026-07-21T00:00:00Z",
            "stale": false
        }))
    }

    #[tokio::test]
    async fn mcp_tools_describe_then_resolve_through_runtime_routes() {
        let captured = CapturedResourceRequest::default();
        let internal_router = axum::Router::new()
            .route(
                "/api/runtime/connections/{connection_id}/metadata",
                get(describe_fixture),
            )
            .route(
                "/api/runtime/connections/{connection_id}/resources",
                post(resolve_fixture),
            )
            .with_state(captured.clone());
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://localhost/runtara_mcp_connection_test")
            .unwrap();
        let server = SmoMcpServer::new(
            pool,
            crate::engine::without_runtime(),
            Some("tenant-1".to_owned()),
            internal_router,
        );

        describe_connection(
            &server,
            DescribeConnectionParams {
                connection_id: "conn-1".into(),
            },
        )
        .await
        .expect("describe_connection result");
        resolve_connection_resource(
            &server,
            ResolveConnectionResourceParams {
                connection_id: "conn-1".into(),
                resource_name: "models".into(),
                search: Some("gpt-4".into()),
                cursor: None,
                limit: Some(10),
            },
        )
        .await
        .expect("resolve_connection_resource result");

        assert_eq!(
            *captured.0.lock().unwrap(),
            Some(serde_json::json!({
                "resourceName": "models",
                "search": "gpt-4",
                "limit": 10
            }))
        );
    }
}

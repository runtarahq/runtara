use rmcp::model::{CallToolResult, ContentBlock};
use schemars::JsonSchema;
use serde::Deserialize;

use super::super::server::SmoMcpServer;
use super::internal_api::{
    api_delete, api_get, api_patch, api_post, encode_path_param, validate_path_param,
};

fn json_result(value: serde_json::Value) -> Result<CallToolResult, rmcp::ErrorData> {
    Ok(CallToolResult::success(vec![ContentBlock::text(
        serde_json::to_string_pretty(&value).unwrap_or_default(),
    )]))
}

// ===== Parameter Structs =====

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListSpacesParams {}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetWorkspaceParams {}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetSpaceOverviewParams {
    #[schemars(description = "Space ID (e.g. 'sp_...') returned by list_spaces or get_workspace")]
    pub space_id: String,
    #[schemars(description = "Optional secondary-dimension Space ID to cross-cut the overview")]
    pub cut: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateSpaceParams {
    #[schemars(description = "Space display name (1-60 chars)")]
    pub name: String,
    #[schemars(
        description = "Parent Space ID (use the workspace's topSpaceId from list_spaces/get_workspace for a top-level space, or an existing Space ID to nest under it)"
    )]
    pub parent_id: String,
    #[schemars(
        description = "Optional dimension ID from list_spaces (defaults to the primary hierarchy dimension; required when creating a top-level space in a secondary tag/cut dimension)"
    )]
    pub dimension_id: Option<String>,
    #[schemars(description = "Optional single emoji icon for the space")]
    pub icon: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateSpaceParams {
    #[schemars(description = "Space ID to update")]
    pub space_id: String,
    #[schemars(description = "New display name (slug updates with it)")]
    pub name: Option<String>,
    #[schemars(
        description = "New parent Space ID (the top space or another space in the same dimension)"
    )]
    pub parent_id: Option<String>,
    #[schemars(description = "Single emoji icon; pass empty string \"\" to clear")]
    pub icon: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteSpaceParams {
    #[schemars(
        description = "Space ID to delete (must have no child spaces and not be the top space)"
    )]
    pub space_id: String,
    #[schemars(
        description = "When true, preview how many workflows, triggers, connections, and members would move to the parent space without deleting anything"
    )]
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateDimensionParams {
    #[schemars(description = "Dimension machine key (e.g. 'region', 'client', 'environment')")]
    pub key: String,
    #[schemars(description = "Dimension display name (e.g. 'Region')")]
    pub name: String,
    #[schemars(description = "Singular noun for items in this dimension (e.g. 'region')")]
    pub noun: String,
    #[schemars(
        description = "Label shown when an item has no tag in this dimension (e.g. 'No region')"
    )]
    pub none_label: String,
}

// ===== Tool Implementations =====

pub async fn list_spaces(
    server: &SmoMcpServer,
    _params: ListSpacesParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let result = api_get(server, "/api/runtime/spaces").await?;
    json_result(result)
}

pub async fn get_workspace(
    server: &SmoMcpServer,
    _params: GetWorkspaceParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let result = api_get(server, "/api/runtime/workspace").await?;
    json_result(result)
}

pub async fn get_space_overview(
    server: &SmoMcpServer,
    params: GetSpaceOverviewParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("space_id", &params.space_id)?;
    let mut path = format!(
        "/api/runtime/spaces/{}/overview",
        encode_path_param(&params.space_id)
    );
    if let Some(cut) = &params.cut {
        path.push_str(&format!("?cut={}", urlencoding::encode(cut)));
    }
    let result = api_get(server, &path).await?;
    json_result(result)
}

pub async fn create_space(
    server: &SmoMcpServer,
    params: CreateSpaceParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let mut body = serde_json::json!({
        "name": params.name,
        "parentId": params.parent_id,
    });
    if let Some(dim) = params.dimension_id {
        body["dimensionId"] = serde_json::json!(dim);
    }
    if let Some(icon) = params.icon {
        body["icon"] = serde_json::json!(icon);
    }
    let result = api_post(server, "/api/runtime/spaces", Some(body)).await?;
    json_result(result)
}

pub async fn update_space(
    server: &SmoMcpServer,
    params: UpdateSpaceParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("space_id", &params.space_id)?;
    let mut body = serde_json::Map::new();
    if let Some(name) = params.name {
        body.insert("name".into(), serde_json::json!(name));
    }
    if let Some(parent_id) = params.parent_id {
        body.insert("parentId".into(), serde_json::json!(parent_id));
    }
    if let Some(icon) = params.icon {
        body.insert("icon".into(), serde_json::json!(icon));
    }
    let result = api_patch(
        server,
        &format!(
            "/api/runtime/spaces/{}",
            encode_path_param(&params.space_id)
        ),
        Some(serde_json::Value::Object(body)),
    )
    .await?;
    json_result(result)
}

pub async fn delete_space(
    server: &SmoMcpServer,
    params: DeleteSpaceParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("space_id", &params.space_id)?;
    let path = if params.dry_run {
        format!(
            "/api/runtime/spaces/{}?dryRun=true",
            encode_path_param(&params.space_id)
        )
    } else {
        format!(
            "/api/runtime/spaces/{}",
            encode_path_param(&params.space_id)
        )
    };
    let result = api_delete(server, &path).await?;
    json_result(result)
}

pub async fn create_dimension(
    server: &SmoMcpServer,
    params: CreateDimensionParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let body = serde_json::json!({
        "key": params.key,
        "name": params.name,
        "noun": params.noun,
        "noneLabel": params.none_label,
    });
    let result = api_post(server, "/api/runtime/dimensions", Some(body)).await?;
    json_result(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_spaces_schema_takes_no_inputs() {
        let schema = serde_json::to_value(schemars::schema_for!(ListSpacesParams)).unwrap();
        assert_eq!(schema["additionalProperties"], false);
        assert!(
            schema
                .get("properties")
                .and_then(|p| p.as_object())
                .is_none_or(|m| m.is_empty())
        );
    }

    #[test]
    fn create_space_schema_requires_name_and_parent_id() {
        let schema = serde_json::to_value(schemars::schema_for!(CreateSpaceParams)).unwrap();
        let req = schema["required"].as_array().unwrap();
        assert!(req.contains(&serde_json::json!("name")));
        assert!(req.contains(&serde_json::json!("parent_id")));
        assert_eq!(schema["additionalProperties"], false);
    }
}

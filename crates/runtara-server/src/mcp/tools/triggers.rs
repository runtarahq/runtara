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
pub struct ListTriggersParams {}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetTriggerParams {
    #[schemars(description = "Trigger UUID")]
    pub trigger_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateTriggerParams {
    #[schemars(
        description = "Workflow ID to invoke when the trigger fires. Omit (and provide `source` instead) to issue a pending start trigger before a workflow exists."
    )]
    pub workflow_id: Option<String>,
    #[schemars(
        description = "Trigger type (uppercase): CRON, HTTP, EMAIL or APPLICATION. Required when `workflow_id` is set."
    )]
    pub trigger_type: Option<String>,
    #[schemars(
        description = "Pending start source when `workflow_id` is omitted (e.g., 'request', 'email', 'schedule', 'app')."
    )]
    pub source: Option<String>,
    #[schemars(description = "Whether the trigger is active on creation (default: true)")]
    pub active: Option<bool>,
    #[schemars(description = "Trigger-specific JSON configuration. CRON: \
                       {expression: \"0 0 * * *\", timezone?: \"UTC\", inputs?: {...}, debug?: false, permissions?: {...}}. \
                       Field `inputs` carries the workflow input payload for CRON triggers.")]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub configuration: Option<serde_json::Value>,
    #[schemars(description = "Only allow one concurrent run (default: false)")]
    pub single_instance: Option<bool>,
    #[schemars(description = "Remote tenant identifier for external system triggers")]
    pub remote_tenant_id: Option<String>,
    #[schemars(description = "Human-readable name for the start (shown on runs it triggers)")]
    pub name: Option<String>,
    #[schemars(
        description = "External app name for APPLICATION triggers (e.g., 'Shopify', 'Stripe')"
    )]
    pub app: Option<String>,
    #[schemars(
        description = "Optional Space ID (from list_spaces). For workflow-bound triggers, defaults to the target workflow's Space when omitted."
    )]
    pub space_id: Option<String>,
    #[schemars(
        description = "Optional secondary-dimension tag Space IDs (from list_spaces). For workflow-bound triggers, defaults to the target workflow's tags when omitted."
    )]
    pub tags: Option<Vec<String>>,
    #[schemars(
        description = "Optional starter template suggestion ID (for pending start triggers)"
    )]
    pub suggestion_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateTriggerParams {
    #[schemars(description = "Trigger UUID")]
    pub trigger_id: String,
    #[schemars(description = "Optional new workflow ID to invoke when the trigger fires")]
    pub workflow_id: Option<String>,
    #[schemars(
        description = "Optional new trigger type (uppercase): CRON, HTTP, EMAIL or APPLICATION"
    )]
    pub trigger_type: Option<String>,
    #[schemars(description = "Optional active state")]
    pub active: Option<bool>,
    #[schemars(
        description = "Optional trigger configuration (replaces existing). See create_trigger for shape."
    )]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub configuration: Option<serde_json::Value>,
    #[schemars(description = "Optional single-instance concurrency flag")]
    pub single_instance: Option<bool>,
    #[schemars(description = "Optional remote tenant identifier for external system triggers")]
    pub remote_tenant_id: Option<String>,
    #[schemars(description = "Optional human-readable name for the start")]
    pub name: Option<String>,
    #[schemars(description = "Optional external app name for APPLICATION triggers")]
    pub app: Option<String>,
    #[schemars(description = "Optional target Space ID (from list_spaces)")]
    pub space_id: Option<String>,
    #[schemars(description = "Optional replacement list of secondary-dimension tag Space IDs")]
    pub tags: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteTriggerParams {
    #[schemars(description = "Trigger UUID")]
    pub trigger_id: String,
}

// ===== Tool Implementations =====

pub async fn list_triggers(
    server: &SmoMcpServer,
    _params: ListTriggersParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let result = api_get(server, "/api/runtime/triggers").await?;
    json_result(result)
}

pub async fn get_trigger(
    server: &SmoMcpServer,
    params: GetTriggerParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("trigger_id", &params.trigger_id)?;
    let result = api_get(
        server,
        &format!("/api/runtime/triggers/{}", params.trigger_id),
    )
    .await?;
    json_result(result)
}

pub async fn create_trigger(
    server: &SmoMcpServer,
    params: CreateTriggerParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let mut body = serde_json::Map::new();
    if let Some(workflow_id) = params.workflow_id {
        let Some(trigger_type) = params.trigger_type else {
            return Err(rmcp::ErrorData::invalid_params(
                "trigger_type is required when workflow_id is provided",
                None,
            ));
        };
        body.insert("workflow_id".into(), serde_json::json!(workflow_id));
        body.insert("trigger_type".into(), serde_json::json!(trigger_type));
        if let Some(active) = params.active {
            body.insert("active".into(), serde_json::json!(active));
        }
        if let Some(config) = params.configuration {
            // Some MCP clients send `configuration` as a JSON-encoded string rather than
            // a nested object; recover it so the backend sees the object it expects (else
            // a CRON config's `expression` looks missing and the create 400s).
            body.insert(
                "configuration".into(),
                normalize_json_arg(config, "configuration")?,
            );
        }
        if let Some(si) = params.single_instance {
            body.insert("single_instance".into(), serde_json::json!(si));
        }
        if let Some(rt) = params.remote_tenant_id {
            body.insert("remote_tenant_id".into(), serde_json::json!(rt));
        }
        if let Some(name) = params.name {
            body.insert("name".into(), serde_json::json!(name));
        }
        if let Some(app) = params.app {
            body.insert("app".into(), serde_json::json!(app));
        }
        if let Some(space_id) = params.space_id {
            body.insert("space_id".into(), serde_json::json!(space_id));
        }
        if let Some(tags) = params.tags {
            body.insert("tags".into(), serde_json::json!(tags));
        }
    } else {
        let Some(source) = params.source else {
            return Err(rmcp::ErrorData::invalid_params(
                "Provide either (workflow_id + trigger_type) or (source) for a pending start trigger",
                None,
            ));
        };
        body.insert("source".into(), serde_json::json!(source));
        if let Some(space_id) = params.space_id {
            body.insert("spaceId".into(), serde_json::json!(space_id));
        }
        if let Some(tags) = params.tags {
            body.insert("tags".into(), serde_json::json!(tags));
        }
        if let Some(name) = params.name {
            body.insert("name".into(), serde_json::json!(name));
        }
        if let Some(app) = params.app {
            body.insert("app".into(), serde_json::json!(app));
        }
        if let Some(suggestion_id) = params.suggestion_id {
            body.insert("suggestionId".into(), serde_json::json!(suggestion_id));
        }
    }
    let result = api_post(
        server,
        "/api/runtime/triggers",
        Some(serde_json::Value::Object(body)),
    )
    .await?;
    json_result(result)
}

pub async fn update_trigger(
    server: &SmoMcpServer,
    params: UpdateTriggerParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("trigger_id", &params.trigger_id)?;
    let mut body = serde_json::Map::new();
    if let Some(wf) = params.workflow_id {
        body.insert("workflow_id".into(), serde_json::json!(wf));
    }
    if let Some(tt) = params.trigger_type {
        body.insert("trigger_type".into(), serde_json::json!(tt));
    }
    if let Some(active) = params.active {
        body.insert("active".into(), serde_json::json!(active));
    }
    if let Some(config) = params.configuration {
        body.insert(
            "configuration".into(),
            normalize_json_arg(config, "configuration")?,
        );
    }
    if let Some(si) = params.single_instance {
        body.insert("single_instance".into(), serde_json::json!(si));
    }
    if let Some(rt) = params.remote_tenant_id {
        body.insert("remote_tenant_id".into(), serde_json::json!(rt));
    }
    if let Some(name) = params.name {
        body.insert("name".into(), serde_json::json!(name));
    }
    if let Some(app) = params.app {
        body.insert("app".into(), serde_json::json!(app));
    }
    if let Some(space_id) = params.space_id {
        body.insert("space_id".into(), serde_json::json!(space_id));
    }
    if let Some(tags) = params.tags {
        body.insert("tags".into(), serde_json::json!(tags));
    }
    let result = api_put(
        server,
        &format!("/api/runtime/triggers/{}", params.trigger_id),
        Some(serde_json::Value::Object(body)),
    )
    .await?;
    json_result(result)
}

pub async fn delete_trigger(
    server: &SmoMcpServer,
    params: DeleteTriggerParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("trigger_id", &params.trigger_id)?;
    let result = api_delete(
        server,
        &format!("/api/runtime/triggers/{}", params.trigger_id),
    )
    .await?;
    json_result(result)
}

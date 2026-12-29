use rmcp::model::{CallToolResult, ContentBlock};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::super::server::SmoMcpServer;
use super::internal_api::{
    api_get, api_post, encode_path_param, normalize_json_arg, validate_path_param,
};

fn json_result(value: Value) -> Result<CallToolResult, rmcp::ErrorData> {
    Ok(CallToolResult::success(vec![ContentBlock::text(
        serde_json::to_string_pretty(&value).unwrap_or_default(),
    )]))
}

// ===== Parameter Structs =====

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckRunUpgradeParams {
    #[schemars(description = "Execution instance UUID of a parked (suspended/paused) run")]
    pub instance_id: String,
    #[schemars(
        description = "Target workflow version number to upgrade onto (defaults to the workflow's current version)"
    )]
    pub version: Option<i32>,
    #[schemars(
        description = "Optional per-step decision map keyed by record key: {\"<key>\": {\"action\": \"run\"|\"skip\"} | {\"action\": \"map\", \"from\": \"<oldKey>\"}}"
    )]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub decisions: Option<Value>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplyRunUpgradeParams {
    #[schemars(description = "Execution instance UUID of a parked (suspended/paused) run")]
    pub instance_id: String,
    #[schemars(
        description = "Fingerprint returned by check_run_upgrade (guards against concurrent state changes)"
    )]
    pub fingerprint: String,
    #[schemars(
        description = "Target workflow version number (same version checked in check_run_upgrade; defaults to current)"
    )]
    pub version: Option<i32>,
    #[schemars(description = "Optional per-step decision map matching check_run_upgrade")]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub decisions: Option<Value>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListUpgradableRunsParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(description = "Target version number (defaults to current)")]
    pub version: Option<i32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StartRunUpgradesParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(description = "Target version number (defaults to current)")]
    pub version: Option<i32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListRunUpgradesParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetRunUpgradeParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(description = "Bulk upgrade job ID (from start_run_upgrades or list_run_upgrades)")]
    pub job_id: String,
    #[schemars(description = "Page number (0-based) for per-run upgrade entries")]
    pub page: Option<i64>,
    #[schemars(description = "Page size for per-run upgrade entries")]
    pub size: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CancelRunUpgradeParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(description = "Bulk upgrade job ID to cancel")]
    pub job_id: String,
}

// ===== Tool Implementations =====

pub async fn check_run_upgrade(
    server: &SmoMcpServer,
    params: CheckRunUpgradeParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("instance_id", &params.instance_id)?;
    let mut body = Map::new();
    if let Some(version) = params.version {
        body.insert("version".into(), json!(version));
    }
    if let Some(decisions) = params.decisions {
        body.insert(
            "decisions".into(),
            normalize_json_arg(decisions, "decisions")?,
        );
    }
    let result = api_post(
        server,
        &format!(
            "/api/runtime/workflows/instances/{}/upgrade/check",
            encode_path_param(&params.instance_id)
        ),
        Some(Value::Object(body)),
    )
    .await?;
    json_result(result)
}

pub async fn apply_run_upgrade(
    server: &SmoMcpServer,
    params: ApplyRunUpgradeParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("instance_id", &params.instance_id)?;
    let mut body = Map::new();
    body.insert("fingerprint".into(), json!(params.fingerprint));
    if let Some(version) = params.version {
        body.insert("version".into(), json!(version));
    }
    if let Some(decisions) = params.decisions {
        body.insert(
            "decisions".into(),
            normalize_json_arg(decisions, "decisions")?,
        );
    }
    let result = api_post(
        server,
        &format!(
            "/api/runtime/workflows/instances/{}/upgrade",
            encode_path_param(&params.instance_id)
        ),
        Some(Value::Object(body)),
    )
    .await?;
    json_result(result)
}

pub async fn list_upgradable_runs(
    server: &SmoMcpServer,
    params: ListUpgradableRunsParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let mut path = format!(
        "/api/runtime/workflows/{}/upgradable-runs",
        encode_path_param(&params.workflow_id)
    );
    if let Some(version) = params.version {
        path.push_str(&format!("?version={version}"));
    }
    let result = api_get(server, &path).await?;
    json_result(result)
}

pub async fn start_run_upgrades(
    server: &SmoMcpServer,
    params: StartRunUpgradesParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let mut body = Map::new();
    if let Some(version) = params.version {
        body.insert("version".into(), json!(version));
    }
    let result = api_post(
        server,
        &format!(
            "/api/runtime/workflows/{}/upgrade-runs",
            encode_path_param(&params.workflow_id)
        ),
        Some(Value::Object(body)),
    )
    .await?;
    json_result(result)
}

pub async fn list_run_upgrades(
    server: &SmoMcpServer,
    params: ListRunUpgradesParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let result = api_get(
        server,
        &format!(
            "/api/runtime/workflows/{}/upgrade-runs",
            encode_path_param(&params.workflow_id)
        ),
    )
    .await?;
    json_result(result)
}

pub async fn get_run_upgrade(
    server: &SmoMcpServer,
    params: GetRunUpgradeParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    validate_path_param("job_id", &params.job_id)?;
    let mut query = Vec::new();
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
    let result = api_get(
        server,
        &format!(
            "/api/runtime/workflows/{}/upgrade-runs/{}{}",
            encode_path_param(&params.workflow_id),
            encode_path_param(&params.job_id),
            qs
        ),
    )
    .await?;
    json_result(result)
}

pub async fn cancel_run_upgrade(
    server: &SmoMcpServer,
    params: CancelRunUpgradeParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    validate_path_param("job_id", &params.job_id)?;
    let result = api_post(
        server,
        &format!(
            "/api/runtime/workflows/{}/upgrade-runs/{}/cancel",
            encode_path_param(&params.workflow_id),
            encode_path_param(&params.job_id)
        ),
        None,
    )
    .await?;
    json_result(result)
}

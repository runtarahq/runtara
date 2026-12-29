use rmcp::model::{CallToolResult, ContentBlock};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::super::server::SmoMcpServer;
use super::internal_api::{
    api_get, api_post, encode_path_param, normalize_json_arg, validate_identifier_param,
    validate_path_param,
};

fn json_result(value: Value) -> Result<CallToolResult, rmcp::ErrorData> {
    Ok(CallToolResult::success(vec![ContentBlock::text(
        serde_json::to_string_pretty(&value).unwrap_or_default(),
    )]))
}

// ===== Parameter Structs =====

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListOperationQueuesParams {
    #[schemars(
        description = "Decision inbox scope: 'me', 'team', or 'all'. When omitted, returns the workspace's open operation queues."
    )]
    pub for_whom: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueryOperationRequestsParams {
    #[schemars(description = "Inbox scope: 'me', 'team', or 'all'")]
    pub for_whom: Option<String>,
    #[schemars(description = "Decision status filter: 'open' or 'answered'")]
    pub status: Option<String>,
    #[schemars(description = "Filter to a specific decision question key (from list_operation_queues)")]
    pub question: Option<String>,
    #[schemars(description = "Optional key-value fact filters object")]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub filters: Option<Value>,
    #[schemars(description = "Optional sort mode (e.g., 'oldest', 'newest', 'deadline')")]
    pub sort: Option<String>,
    #[schemars(description = "Optional workflow ID filter (legacy queue mode)")]
    pub workflow_id: Option<String>,
    #[schemars(description = "Optional action key filter (legacy queue mode)")]
    pub action_key: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetOperationRequestParams {
    #[schemars(description = "Decision / operation request ID (from query_operation_requests)")]
    pub request_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubmitOperationRequestsBatchParams {
    #[schemars(
        description = "JSON array of answers: [{\"decisionId\": \"<id>\", \"value\": <answer>}]. Each decisionId is a request/decision ID from query_operation_requests."
    )]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::json_array_schema")]
    pub answers: Value,
    #[schemars(description = "Optional shared note recorded alongside the submitted answers")]
    pub note: Option<String>,
    #[schemars(description = "Optional caller-generated idempotency operation ID")]
    pub operation_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListWorkflowActionsParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(
        description = "Optional execution instance UUID. When omitted, lists open actions across all runs of the workflow."
    )]
    pub instance_id: Option<String>,
}

// ===== Tool Implementations =====

pub async fn list_operation_queues(
    server: &SmoMcpServer,
    params: ListOperationQueuesParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let path = match &params.for_whom {
        Some(scope) => format!(
            "/api/runtime/operations/queues?for={}",
            urlencoding::encode(scope)
        ),
        None => "/api/runtime/operations/queues".to_string(),
    };
    let result = api_get(server, &path).await?;
    json_result(result)
}

pub async fn query_operation_requests(
    server: &SmoMcpServer,
    params: QueryOperationRequestsParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let mut body = Map::new();
    if let Some(for_whom) = params.for_whom {
        body.insert("for".into(), json!(for_whom));
    }
    if let Some(status) = params.status {
        body.insert("status".into(), json!(status));
    }
    if let Some(question) = params.question {
        body.insert("question".into(), json!(question));
    }
    if let Some(filters) = params.filters {
        body.insert(
            "filters".into(),
            normalize_json_arg(filters, "filters")?,
        );
    }
    if let Some(sort) = params.sort {
        body.insert("sort".into(), json!(sort));
    }
    if let Some(workflow_id) = params.workflow_id {
        body.insert("workflowId".into(), json!(workflow_id));
    }
    if let Some(action_key) = params.action_key {
        body.insert("actionKey".into(), json!(action_key));
    }
    let result = api_post(
        server,
        "/api/runtime/operations/requests/query",
        Some(Value::Object(body)),
    )
    .await?;
    json_result(result)
}

pub async fn get_operation_request(
    server: &SmoMcpServer,
    params: GetOperationRequestParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_identifier_param("request_id", &params.request_id)?;
    let result = api_get(
        server,
        &format!(
            "/api/runtime/operations/requests/{}",
            encode_path_param(&params.request_id)
        ),
    )
    .await?;
    json_result(result)
}

pub async fn submit_operation_requests_batch(
    server: &SmoMcpServer,
    params: SubmitOperationRequestsBatchParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let answers = normalize_json_arg(params.answers, "answers")?;
    let mut body = Map::new();
    body.insert("answers".into(), answers);
    if let Some(note) = params.note {
        body.insert("note".into(), json!(note));
    }
    if let Some(operation_id) = params.operation_id {
        body.insert("operationId".into(), json!(operation_id));
    }
    let result = api_post(
        server,
        "/api/runtime/operations/requests/submit-batch",
        Some(Value::Object(body)),
    )
    .await?;
    json_result(result)
}

pub async fn list_workflow_actions(
    server: &SmoMcpServer,
    params: ListWorkflowActionsParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", &params.workflow_id)?;
    let path = match &params.instance_id {
        Some(instance_id) => {
            validate_path_param("instance_id", instance_id)?;
            format!(
                "/api/runtime/workflows/{}/instances/{}/actions",
                encode_path_param(&params.workflow_id),
                encode_path_param(instance_id)
            )
        }
        None => format!(
            "/api/runtime/workflows/{}/actions",
            encode_path_param(&params.workflow_id)
        ),
    };
    let result = api_get(server, &path).await?;
    json_result(result)
}

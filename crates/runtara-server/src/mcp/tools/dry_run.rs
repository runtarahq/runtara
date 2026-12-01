// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Dry runs, through the dry-run routes.

use axum::http::Method;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::super::server::SmoMcpServer;
use super::internal_api::{answer_result, api_request_raw, validate_path_param};

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DryRunPrepareParams {
    #[schemars(description = "A stored workflow (or give `source`)")]
    pub workflow_id: Option<String>,
    #[schemars(description = "Its version (default: the latest)")]
    pub version: Option<i32>,
    #[schemars(description = "Workflow source given inline, instead of workflow_id")]
    pub source: Option<String>,
}

pub async fn dry_run_prepare(
    server: &SmoMcpServer,
    params: DryRunPrepareParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    if let Some(id) = &params.workflow_id {
        validate_path_param("workflow_id", id)?;
    }
    let (status, body) = api_request_raw(
        server,
        Method::POST,
        "/api/runtime/workflows/dry-run/prepare",
        Some(json!({
            "workflowId": params.workflow_id,
            "version": params.version,
            "source": params.source,
        })),
    )
    .await?;
    if !status.is_success() {
        let mut refusal = body;
        refusal["success"] = json!(false);
        return answer_result(refusal);
    }
    answer_result(body.get("data").cloned().unwrap_or(Value::Null))
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DryRunParams {
    #[schemars(description = "A stored workflow (or give `source`)")]
    pub workflow_id: Option<String>,
    #[schemars(description = "Its version (default: the latest)")]
    pub version: Option<i32>,
    #[schemars(description = "Workflow source given inline, instead of workflow_id")]
    pub source: Option<String>,
    #[schemars(description = "The run's `data`")]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub data: Option<Value>,
    #[schemars(
        description = "Effect key → mock, from dry_run_prepare's `mocks`: a JSON value returned as is; {\"fn\": \"(fn [input] ...)\"} called with the effect's input (per-item answers in loops); or {\"error\": {\"code\": ..., \"message\": ..., \"retryable\": ...}} to exercise wf/try and error routes. A signal or action takes its mock as the response, or {\"error\": {\"code\": \"WAIT_TIMEOUT\"}} to time it out (as its :timeout-ms would: wf/try and :on-timeout see it). A wf/wait-for-instances takes what the wait observed: an array of the waited-on runs' outputs in order, or {\"finished\": [{\"status\": \"completed\"|\"failed\", \"output\": ..., \"error\": ...}]}."
    )]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub mocks: Option<Value>,
    #[schemars(description = "What wf/now returns, epoch ms (default: now, reported back)")]
    pub clock: Option<u64>,
    #[schemars(description = "Seed for wf/rand, wf/rand-int, wf/random-uuid (default 0)")]
    pub seed: Option<u64>,
    #[schemars(
        description = "Effects no mock answers: 'error' (default, fails there), 'synthesize' (example output, with a warning), or 'real' (runs capabilities without side effects for real; refused for any with side effects)"
    )]
    pub unmocked: Option<String>,
    #[schemars(description = "The run's :variables")]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub variables: Option<Value>,
    #[schemars(description = "The run's initial :state")]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub state: Option<Value>,
    #[schemars(description = "Timeout in seconds")]
    pub timeout_secs: Option<u64>,
}

pub async fn dry_run(
    server: &SmoMcpServer,
    params: DryRunParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    use super::internal_api::normalize_json_arg;
    if let Some(id) = &params.workflow_id {
        validate_path_param("workflow_id", id)?;
    }
    let mut body = json!({
        "workflowId": params.workflow_id,
        "version": params.version,
        "source": params.source,
        "clock": params.clock,
        "seed": params.seed,
        "unmocked": params.unmocked.unwrap_or_else(|| "error".to_string()),
        "timeoutSecs": params.timeout_secs,
    });
    for (field, value) in [
        ("data", params.data),
        ("mocks", params.mocks),
        ("variables", params.variables),
        ("state", params.state),
    ] {
        if let Some(value) = value {
            body[field] = normalize_json_arg(value, field)?;
        }
    }
    let (status, answer) = api_request_raw(
        server,
        Method::POST,
        "/api/runtime/workflows/dry-run",
        Some(body),
    )
    .await?;
    if !status.is_success() {
        let mut refusal = answer;
        refusal["success"] = json!(false);
        return answer_result(refusal);
    }
    let data = answer.get("data").cloned().unwrap_or(Value::Null);
    let failed = data["status"] == "failed";
    let mut out = data;
    if failed {
        out["success"] = json!(false);
    }
    answer_result(out)
}

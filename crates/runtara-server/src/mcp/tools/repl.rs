// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! MCP tool for ephemeral WASM Lisp REPL evaluation (`eval_repl`).
//!
//! Calls `POST /api/runtime/repl/eval` through the internal API bridge so it
//! goes through the exact same caller auth, `Permission::WorkflowExecute` gate,
//! `Engine::eval_lisp_repl` wire operation, compile sandbox, and `runtara-run` /
//! `EmbeddedWasmRunner` WASM isolation as HTTP callers.

use rmcp::model::{CallToolResult, ContentBlock};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::super::server::SmoMcpServer;
use super::internal_api::{
    api_get, api_post, encode_path_param, normalize_json_arg, validate_path_param,
};

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EvalReplRequireParam {
    #[schemars(
        description = "Agent or workflow namespace (e.g., 'common.utils', 'workflow.child')"
    )]
    pub namespace: String,
    #[schemars(description = "Optional local alias (e.g., 'utils')")]
    pub alias: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EvalReplParams {
    #[schemars(
        description = "Runtara Lisp expression, `(def name expr)`, `(defn- helper [...] ...)`, or inline `(ns ...)` workflow to evaluate inside the isolated WASM sandbox. With workflow_id: an expression evaluated with that workflow's requires and helpers. Omit it (and give workflow_id) to run the stored workflow itself."
    )]
    pub source: Option<String>,
    #[schemars(
        description = "A stored workflow: without `source`, run its source (with `data`, `variables`, `state`); with `source`, evaluate `source` in its namespace (its requires and `defn-` helpers)."
    )]
    pub workflow_id: Option<String>,
    #[schemars(description = "Version of workflow_id to load (default: the latest)")]
    pub version: Option<i32>,
    #[schemars(
        description = "Optional list of `{namespace, alias}` requires (e.g., `[{namespace: 'common.utils', alias: 'utils'}]`). `runtara.core :as wf` and `runtara.string :as str` are pre-bound."
    )]
    pub requires: Option<Vec<EvalReplRequireParam>>,
    #[schemars(description = "Optional list of pure `(defn- ...)` helper source definitions")]
    pub helpers: Option<Vec<String>>,
    #[schemars(description = "Optional JSON object bound to `data`")]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub data: Option<Value>,
    #[schemars(description = "Optional JSON object of workflow `:variables`")]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub variables: Option<Value>,
    #[schemars(
        description = "Optional JSON object of session locals from prior `(def ...)` calls"
    )]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub locals: Option<Value>,
    #[schemars(
        description = "Optional JSON object of session `:state` for `wf/get-state`/`wf/set-state`"
    )]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub state: Option<Value>,
    #[schemars(
        description = "Capture step-level `debug_start`/`debug_end` trace events (default: false)"
    )]
    pub trace: Option<bool>,
    #[schemars(description = "Optional timeout in seconds (clamped to server REPL ceiling)")]
    pub timeout_secs: Option<u64>,
}

pub async fn eval_repl(
    server: &SmoMcpServer,
    params: EvalReplParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let mut body = serde_json::Map::new();
    let mut requires = params.requires.unwrap_or_default();
    let mut helpers = params.helpers.unwrap_or_default();
    let source = match (params.source, params.workflow_id) {
        (None, None) => {
            return Err(rmcp::ErrorData::invalid_params(
                "give source, workflow_id, or both",
                None,
            ));
        }
        (Some(source), None) => source,
        (stored_source, Some(workflow_id)) => {
            validate_path_param("workflow_id", &workflow_id)?;
            let mut path = format!(
                "/api/runtime/workflows/{}/source",
                encode_path_param(&workflow_id)
            );
            if let Some(v) = params.version {
                path.push_str(&format!("?version={v}"));
            }
            let stored = api_get(server, &path).await?;
            let workflow_source = stored
                .pointer("/data/source")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            match stored_source {
                None => workflow_source,
                Some(expr) => {
                    let wf =
                        runtara_dsl::lisp_steps::parse_workflow(&workflow_source).map_err(|d| {
                            rmcp::ErrorData::invalid_params(
                                format!("the stored workflow does not parse: {d}"),
                                None,
                            )
                        })?;
                    for spec in &wf.requires {
                        if !requires.iter().any(|r| r.namespace == spec.namespace) {
                            requires.push(EvalReplRequireParam {
                                namespace: spec.namespace.clone(),
                                alias: spec.alias.clone(),
                            });
                        }
                    }
                    for helper in &wf.helpers {
                        helpers.push(runtara_lisp_analysis::format_workflow_helper(&wf, helper));
                    }
                    expr
                }
            }
        }
    };
    body.insert("source".to_string(), json!(source));
    if !requires.is_empty() {
        body.insert("requires".to_string(), json!(requires));
    }
    if !helpers.is_empty() {
        body.insert("helpers".to_string(), json!(helpers));
    }
    if let Some(data) = params.data {
        body.insert("data".to_string(), normalize_json_arg(data, "data")?);
    }
    if let Some(variables) = params.variables {
        body.insert(
            "variables".to_string(),
            normalize_json_arg(variables, "variables")?,
        );
    }
    if let Some(locals) = params.locals {
        body.insert("locals".to_string(), normalize_json_arg(locals, "locals")?);
    }
    if let Some(state) = params.state {
        body.insert("state".to_string(), normalize_json_arg(state, "state")?);
    }
    if let Some(trace) = params.trace {
        body.insert("trace".to_string(), json!(trace));
    }
    if let Some(timeout_secs) = params.timeout_secs {
        body.insert("timeoutSecs".to_string(), json!(timeout_secs));
    }

    let result = api_post(server, "/api/runtime/repl/eval", Some(Value::Object(body))).await?;
    Ok(CallToolResult::success(vec![ContentBlock::text(
        serde_json::to_string_pretty(&result).unwrap_or_default(),
    )]))
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EvaluateExpressionParams {
    #[schemars(
        description = "A pure Runtara Lisp expression (no effect: no agent call, no wf/ call)."
    )]
    pub source: String,
    #[schemars(description = "Optional JSON object bound to `data`")]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub data: Option<Value>,
    #[schemars(description = "Optional JSON object bound to `variables`")]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub variables: Option<Value>,
    #[schemars(description = "Optional JSON object bound to `run`")]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub run: Option<Value>,
    #[schemars(
        description = "Optional JSON object of names the expression reads as locals (e.g. the values of earlier `let` bindings)"
    )]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub bindings: Option<Value>,
    #[schemars(
        description = "A form's values: the expression is a schema field's `:visible-when` / `:required-when`, and a bare name is one of the form's fields. `data`, `variables`, `run` and `bindings` are then not read."
    )]
    #[schemars(schema_with = "crate::mcp::tools::internal_api::optional_json_object_schema")]
    pub form: Option<Value>,
}

/// One pure expression, compiled and run on the engine
/// (`POST /api/runtime/expressions/evaluate`).
pub async fn evaluate_expression(
    server: &SmoMcpServer,
    params: EvaluateExpressionParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let mut body = serde_json::Map::new();
    body.insert("source".to_string(), json!(params.source));
    for (name, value) in [
        ("data", params.data),
        ("variables", params.variables),
        ("run", params.run),
        ("bindings", params.bindings),
        ("form", params.form),
    ] {
        if let Some(value) = value {
            body.insert(name.to_string(), normalize_json_arg(value, name)?);
        }
    }
    let result = api_post(
        server,
        "/api/runtime/expressions/evaluate",
        Some(Value::Object(body)),
    )
    .await?;
    Ok(CallToolResult::success(vec![ContentBlock::text(
        serde_json::to_string_pretty(&result).unwrap_or_default(),
    )]))
}

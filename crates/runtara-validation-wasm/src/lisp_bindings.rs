// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! UI-agnostic browser WASM bindings for Runtara Lisp workflows.
//!
//! Exposes parsing, static validation, canonical formatting, pure expression
//! evaluation, `FlowGraphView` + `LayoutSidecar` projection, sidecar pruning,
//! typed AST edits (`apply_ui_edit`), and metadata extraction so any frontend
//! (code editor, structured flow canvas, or hybrid) can consume the exact Rust
//! implementation without writing a JS Lisp parser or formatter.
//!
//! The language is the Runtara Lisp language's own (`runtara_lisp`,
//! `runtara_lisp_analysis`); what Runtara makes of a workflow written in it
//! (its steps, its settings, the canvas, the visual edits) is
//! `runtara_dsl::lisp_steps`, and a workflow is checked as the server checks
//! it (`runtara_workflows::lisp_check`).

use std::collections::BTreeMap;

use runtara_dsl::agent_meta::AgentCatalog;
use runtara_dsl::lisp_steps::flow_projection::{
    FlowGraphView, FlowProjectionOptions, attach_diagnostic_node_ids, find_node_at_offset,
    project_flow_graph_with_options, prune_sidecar,
};
use runtara_dsl::lisp_steps::parse_workflow;
use runtara_dsl::lisp_steps::repl_wrap::build_repl_step_context;
use runtara_dsl::lisp_steps::settings::read_settings;
use runtara_dsl::lisp_steps::summary::get_terminal_errors;
use runtara_dsl::lisp_steps::ui_edits::{UiEdit, apply_ui_edit};
use runtara_dsl::lisp_steps::{CORE_NAMESPACE, WORKFLOW_NAMESPACE_PREFIX};
use runtara_lisp::ast::{LayoutSidecar, LispWorkflow, RequireKind};
use runtara_lisp::{
    Diagnostic, DiagnosticSeverity, EvalContext, LineIndex, SourceSpanView, eval_pure_expr,
    parse_expr,
};
use runtara_lisp_analysis::format_workflow;
use runtara_workflows::lisp_check::check_lisp_workflow_against;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wasm_bindgen::prelude::*;

use crate::{cached_catalog, to_json_string};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DiagnosticView {
    code: String,
    severity: DiagnosticSeverity,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<String>,
    span: SourceSpanView,
    #[serde(skip_serializing_if = "Option::is_none")]
    node_id: Option<String>,
}

impl DiagnosticView {
    fn from_diag(li: &LineIndex<'_>, d: &Diagnostic) -> Self {
        Self {
            code: d.code.clone(),
            severity: d.severity,
            message: d.message.clone(),
            hint: d.hint.clone(),
            span: li.span_view(d.span),
            node_id: d.node_id.clone(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LispValidationResponse {
    success: bool,
    valid: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    workflow_name: Option<String>,
    diagnostics: Vec<DiagnosticView>,
    errors: Vec<String>,
    warnings: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    terminal_errors: Vec<runtara_dsl::TerminalErrorInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    flow_graph: Option<FlowGraphView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LispApplyUiEditResponse {
    success: bool,
    source: String,
    diagnostics: Vec<DiagnosticView>,
    flow_graph: FlowGraphView,
    #[serde(skip_serializing_if = "Option::is_none")]
    sidecar_json: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FindNodeAtOffsetResponse {
    success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    node_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    span: Option<SourceSpanView>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvalContextInput {
    #[serde(default)]
    form: Option<Value>,
    #[serde(default)]
    data: Value,
    #[serde(default)]
    variables: Value,
    #[serde(default)]
    run: Value,
    #[serde(default, alias = "locals")]
    bindings: BTreeMap<String, Value>,
}

/// Everything wrong with `wf` and everything worth a warning: the language's
/// rules, Runtara's settings and Runtara's steps, as the server checks them.
fn validate_workflow(wf: &LispWorkflow, catalog: Option<&AgentCatalog>) -> Vec<Diagnostic> {
    check_lisp_workflow_against(wf, catalog)
}

/// Parse, validate against the cached agent catalog, extract terminal errors,
/// and project a `FlowGraphView` (merged with an optional `LayoutSidecar` JSON
/// and optional `FlowProjectionOptions` JSON).
#[wasm_bindgen(js_name = validateLispWorkflowJson)]
pub fn validate_lisp_workflow_json(
    source: &str,
    sidecar_json: Option<String>,
    options_json: Option<String>,
) -> String {
    let sidecar = match parse_optional_sidecar(sidecar_json.as_deref()) {
        Ok(s) => s,
        Err(err) => {
            return to_json_string(&json!({
                "success": false,
                "valid": false,
                "diagnostics": [],
                "errors": [err],
                "warnings": [],
                "error": err
            }));
        }
    };
    let options = match parse_optional_options(options_json.as_deref()) {
        Ok(o) => o,
        Err(err) => {
            return to_json_string(&json!({
                "success": false,
                "valid": false,
                "diagnostics": [],
                "errors": [err],
                "warnings": [],
                "error": err
            }));
        }
    };

    let li = LineIndex::new(source);
    let wf = match parse_workflow(source) {
        Ok(wf) => wf,
        Err(diag) => {
            let err_str = diag.to_string();
            let dv = DiagnosticView::from_diag(&li, &diag);
            return to_json_string(&LispValidationResponse {
                success: true,
                valid: false,
                workflow_name: None,
                diagnostics: vec![dv],
                errors: vec![err_str],
                warnings: Vec::new(),
                terminal_errors: Vec::new(),
                flow_graph: None,
            });
        }
    };

    let catalog = cached_catalog();
    let mut diagnostics = validate_workflow(&wf, Some(&catalog));
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    for d in &diagnostics {
        match d.severity {
            DiagnosticSeverity::Error => errors.push(d.to_string()),
            DiagnosticSeverity::Warning => warnings.push(d.to_string()),
        }
    }
    let valid = errors.is_empty();
    let terminal_errors = get_terminal_errors(&wf);
    let flow_graph = project_flow_graph_with_options(&wf, Some(source), sidecar.as_ref(), &options);
    attach_diagnostic_node_ids(&mut diagnostics, &flow_graph.nodes);
    let diag_views: Vec<DiagnosticView> = diagnostics
        .iter()
        .map(|d| DiagnosticView::from_diag(&li, d))
        .collect();

    to_json_string(&LispValidationResponse {
        success: true,
        valid,
        workflow_name: Some(wf.name),
        diagnostics: diag_views,
        errors,
        warnings,
        terminal_errors,
        flow_graph: Some(flow_graph),
    })
}

/// Parse and canonically pretty-print a Runtara Lisp workflow.
#[wasm_bindgen(js_name = formatLispWorkflowJson)]
pub fn format_lisp_workflow_json(source: &str) -> String {
    let li = LineIndex::new(source);
    match parse_workflow(source) {
        Ok(wf) => to_json_string(&json!({
            "success": true,
            "formatted": format_workflow(&wf),
            "diagnostics": []
        })),
        Err(diag) => {
            let dv = DiagnosticView::from_diag(&li, &diag);
            to_json_string(&json!({
                "success": false,
                "diagnostics": [dv],
                "error": diag.to_string()
            }))
        }
    }
}

/// Project a Runtara Lisp workflow, optional `LayoutSidecar` JSON, and optional
/// `FlowProjectionOptions` JSON into a UI-agnostic `FlowGraphView` JSON object.
#[wasm_bindgen(js_name = projectLispFlowGraphJson)]
pub fn project_lisp_flow_graph_json(
    source: &str,
    sidecar_json: Option<String>,
    options_json: Option<String>,
) -> String {
    let sidecar = match parse_optional_sidecar(sidecar_json.as_deref()) {
        Ok(s) => s,
        Err(err) => return to_json_string(&json!({ "success": false, "error": err })),
    };
    let options = match parse_optional_options(options_json.as_deref()) {
        Ok(o) => o,
        Err(err) => return to_json_string(&json!({ "success": false, "error": err })),
    };
    let li = LineIndex::new(source);
    match parse_workflow(source) {
        Ok(wf) => to_json_string(&json!({
            "success": true,
            "flowGraph": project_flow_graph_with_options(
                &wf,
                Some(source),
                sidecar.as_ref(),
                &options
            ),
            "diagnostics": []
        })),
        Err(diag) => {
            let dv = DiagnosticView::from_diag(&li, &diag);
            to_json_string(&json!({
                "success": false,
                "diagnostic": dv,
                "diagnostics": [dv],
                "error": diag.to_string()
            }))
        }
    }
}

/// Prune orphaned step layout entries from a `LayoutSidecar` JSON against `source`.
#[wasm_bindgen(js_name = pruneLispLayoutSidecarJson)]
pub fn prune_lisp_layout_sidecar_json(source: &str, sidecar_json: &str) -> String {
    let sidecar = match serde_json::from_str::<LayoutSidecar>(sidecar_json) {
        Ok(s) => s,
        Err(e) => {
            return to_json_string(&json!({
                "success": false,
                "error": format!("Failed to parse LayoutSidecar JSON: {e}")
            }));
        }
    };
    let li = LineIndex::new(source);
    match parse_workflow(source) {
        Ok(wf) => to_json_string(&json!({
            "success": true,
            "layout": prune_sidecar(&wf, &sidecar)
        })),
        Err(diag) => {
            let dv = DiagnosticView::from_diag(&li, &diag);
            to_json_string(&json!({
                "success": false,
                "diagnostic": dv,
                "error": diag.to_string()
            }))
        }
    }
}

/// Apply a typed [`UiEdit`] JSON payload to a Runtara Lisp workflow and atomically
/// return `{ success, source, diagnostics, flowGraph, sidecarJson? }`.
#[wasm_bindgen(js_name = applyLispUiEditJson)]
pub fn apply_lisp_ui_edit_json(
    source: &str,
    edit_json: &str,
    sidecar_json: Option<String>,
    options_json: Option<String>,
) -> String {
    let edit = match serde_json::from_str::<UiEdit>(edit_json) {
        Ok(e) => e,
        Err(e) => {
            return to_json_string(&json!({
                "success": false,
                "error": format!("Failed to parse UiEdit JSON: {e}")
            }));
        }
    };
    let sidecar = match parse_optional_sidecar(sidecar_json.as_deref()) {
        Ok(s) => s,
        Err(err) => return to_json_string(&json!({ "success": false, "error": err })),
    };
    let options = match parse_optional_options(options_json.as_deref()) {
        Ok(o) => o,
        Err(err) => return to_json_string(&json!({ "success": false, "error": err })),
    };

    let li_before = LineIndex::new(source);
    let updated = match apply_ui_edit(source, edit) {
        Ok(u) => u,
        Err(diag) => {
            let dv = DiagnosticView::from_diag(&li_before, &diag);
            return to_json_string(&json!({
                "success": false,
                "diagnostic": dv,
                "diagnostics": [dv],
                "error": diag.to_string()
            }));
        }
    };

    let li_after = LineIndex::new(&updated);
    let wf = match parse_workflow(&updated) {
        Ok(wf) => wf,
        Err(diag) => {
            let dv = DiagnosticView::from_diag(&li_after, &diag);
            return to_json_string(&json!({
                "success": false,
                "diagnostic": dv,
                "diagnostics": [dv],
                "error": diag.to_string()
            }));
        }
    };

    let pruned_sidecar = sidecar.as_ref().map(|sc| prune_sidecar(&wf, sc));
    let pruned_sidecar_json = pruned_sidecar
        .as_ref()
        .and_then(|sc| serde_json::to_string(sc).ok());
    let catalog = cached_catalog();
    let mut diagnostics = validate_workflow(&wf, Some(&catalog));
    let flow_graph =
        project_flow_graph_with_options(&wf, Some(&updated), pruned_sidecar.as_ref(), &options);
    attach_diagnostic_node_ids(&mut diagnostics, &flow_graph.nodes);
    let diag_views: Vec<DiagnosticView> = diagnostics
        .iter()
        .map(|d| DiagnosticView::from_diag(&li_after, d))
        .collect();

    to_json_string(&LispApplyUiEditResponse {
        success: true,
        source: updated,
        diagnostics: diag_views,
        flow_graph,
        sidecar_json: pruned_sidecar_json,
    })
}

/// Find the deepest enclosing `FlowNode` at `byte_offset` in `source`.
#[wasm_bindgen(js_name = findLispNodeAtOffsetJson)]
pub fn find_lisp_node_at_offset_json(
    source: &str,
    byte_offset: usize,
    options_json: Option<String>,
) -> String {
    let options = match parse_optional_options(options_json.as_deref()) {
        Ok(o) => o,
        Err(err) => return to_json_string(&json!({ "success": false, "error": err })),
    };
    let li = LineIndex::new(source);
    let wf = match parse_workflow(source) {
        Ok(wf) => wf,
        Err(diag) => {
            let dv = DiagnosticView::from_diag(&li, &diag);
            return to_json_string(&json!({
                "success": false,
                "diagnostic": dv,
                "error": diag.to_string()
            }));
        }
    };
    let view = project_flow_graph_with_options(&wf, Some(source), None, &options);
    let found = find_node_at_offset(&view.nodes, byte_offset);
    to_json_string(&FindNodeAtOffsetResponse {
        success: true,
        node_id: found.map(|n| n.id.clone()),
        span: found.map(|n| n.span),
    })
}

/// Build the lexical-scope REPL context (`requires`, `helpers`, `expression`,
/// `inScopeBindings`, `stateSchema`, `variables`) for `"Test step in REPL ▶"`.
#[wasm_bindgen(js_name = buildReplStepContextJson)]
pub fn build_repl_step_context_json(source: &str, node_id: &str) -> String {
    let li = LineIndex::new(source);
    let wf = match parse_workflow(source) {
        Ok(wf) => wf,
        Err(diag) => {
            let dv = DiagnosticView::from_diag(&li, &diag);
            return to_json_string(&json!({
                "success": false,
                "diagnostic": dv,
                "error": diag.to_string()
            }));
        }
    };
    match build_repl_step_context(&wf, node_id) {
        Ok(ctx) => to_json_string(&json!({
            "success": true,
            "requires": ctx.requires,
            "helpers": ctx.helpers,
            "expression": ctx.expression,
            "inScopeBindings": ctx.in_scope_bindings,
            "stateSchema": ctx.state_schema,
            "variables": ctx.variables,
        })),
        Err(err) => to_json_string(&json!({
            "success": false,
            "error": err
        })),
    }
}

/// Evaluate a pure Runtara Lisp expression against JSON context data.
///
/// Pass `{"form": {...}}` for form-mode sibling resolution (`:visible-when` /
/// `:required-when`), or `{"data": ..., "variables": ..., "run": ..., "bindings": ...}`
/// for workflow expression evaluation.
#[wasm_bindgen(js_name = evaluateLispExpressionJson)]
pub fn evaluate_lisp_expression_json(expr_source: &str, context_json: &str) -> String {
    let input = match serde_json::from_str::<EvalContextInput>(context_json) {
        Ok(c) => c,
        Err(e) => {
            return to_json_string(&json!({
                "success": false,
                "error": format!("Failed to parse evaluation context JSON: {e}")
            }));
        }
    };
    let li = LineIndex::new(expr_source);
    let expr = match parse_expr(expr_source) {
        Ok(e) => e,
        Err(diag) => {
            let dv = DiagnosticView::from_diag(&li, &diag);
            return to_json_string(&json!({
                "success": false,
                "diagnostic": dv,
                "error": diag.to_string()
            }));
        }
    };
    let ctx = if let Some(form_data) = input.form {
        EvalContext::form(form_data)
    } else {
        let mut ctx = EvalContext::workflow(input.data, input.variables, input.run);
        ctx.locals = input.bindings;
        ctx
    };
    match eval_pure_expr(&expr.node, &ctx) {
        Ok(value) => to_json_string(&json!({ "success": true, "value": value })),
        Err(err) => to_json_string(&json!({ "success": false, "error": err.to_string() })),
    }
}

/// Extract structured workflow metadata (name, description, schemas, variables,
/// requires, child workflow references, terminal errors) directly from Lisp source.
#[wasm_bindgen(js_name = extractLispWorkflowMetadataJson)]
pub fn extract_lisp_workflow_metadata_json(source: &str) -> String {
    let li = LineIndex::new(source);
    let wf = match parse_workflow(source) {
        Ok(wf) => wf,
        Err(diag) => {
            let dv = DiagnosticView::from_diag(&li, &diag);
            return to_json_string(&json!({
                "success": false,
                "diagnostic": dv,
                "error": diag.to_string()
            }));
        }
    };
    let terminal_errors = get_terminal_errors(&wf);
    // A namespace of effects is the engine's own, another workflow, or an
    // agent.
    let effects = || {
        wf.requires
            .iter()
            .filter(|r| matches!(r.kind, RequireKind::Effects))
            .map(|r| r.namespace.as_str())
            .filter(|namespace| *namespace != CORE_NAMESPACE)
    };
    let required_agents: Vec<&str> = effects()
        .filter(|namespace| !namespace.starts_with(WORKFLOW_NAMESPACE_PREFIX))
        .collect();
    let child_workflows: Vec<&str> = effects()
        .filter_map(|namespace| namespace.strip_prefix(WORKFLOW_NAMESPACE_PREFIX))
        .collect();
    // Runtara's settings are the header keys the language leaves unread; a
    // header that does not read has none here, and validation says why.
    let settings = read_settings(&wf).unwrap_or_default();
    to_json_string(&json!({
        "success": true,
        "metadata": {
            "namespace": wf.namespace,
            "name": wf.name,
            "description": wf.description,
            "inputKeys": wf.inputs.keys().collect::<Vec<_>>(),
            "outputKeys": wf.outputs.keys().collect::<Vec<_>>(),
            "stateKeys": settings.state.keys().collect::<Vec<_>>(),
            "variableKeys": wf.variables.keys().collect::<Vec<_>>(),
            "requiredAgents": required_agents,
            "childWorkflows": child_workflows,
            "terminalErrors": terminal_errors,
            "durable": settings.durable,
            "keepLatestPerLabel": settings.keep_latest_per_label,
            "carryStateForward": settings.carry_state_forward,
        }
    }))
}

fn parse_optional_sidecar(sidecar_json: Option<&str>) -> Result<Option<LayoutSidecar>, String> {
    match sidecar_json {
        None => Ok(None),
        Some(s) if s.trim().is_empty() || s.trim() == "null" => Ok(None),
        Some(s) => serde_json::from_str::<LayoutSidecar>(s)
            .map(Some)
            .map_err(|e| format!("Failed to parse LayoutSidecar JSON: {e}")),
    }
}

fn parse_optional_options(options_json: Option<&str>) -> Result<FlowProjectionOptions, String> {
    match options_json {
        None => Ok(FlowProjectionOptions::default()),
        Some(s) if s.trim().is_empty() || s.trim() == "null" => {
            Ok(FlowProjectionOptions::default())
        }
        Some(s) => serde_json::from_str::<FlowProjectionOptions>(s)
            .map_err(|e| format!("Failed to parse FlowProjectionOptions JSON: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::init_agent_catalog;

    const LISP_TEST_CATALOG: &str = r#"[
        {
            "id": "http",
            "name": "HTTP",
            "description": "HTTP requests",
            "hasSideEffects": true,
            "supportsConnections": true,
            "integrationIds": ["http_bearer"],
            "capabilities": [
                {
                    "id": "http-request",
                    "name": "HTTP Request",
                    "inputType": "HttpRequestInput",
                    "inputs": [
                        {"name": "url", "type": "string", "required": true}
                    ],
                    "output": {"type": "HttpResponse"},
                    "hasSideEffects": true,
                    "isIdempotent": false,
                    "rateLimited": false
                }
            ]
        }
    ]"#;

    const SAMPLE_LISP: &str = r#"(ns demo.fetch-customer
  (:require [runtara.core :as wf]
            [http :as http]))

(def config
  {:name "Fetch Customer"
   :inputs {:url {:type :string :required true}}})

(defn run [data]
  (let [resp (http/http-request {:url (:url data)})]
    {:status (:status resp) :body (:body resp)}))"#;

    #[test]
    fn wasm_lisp_validate_format_project_edit_eval_and_lower_round_trip() {
        let _guard = crate::tests::CATALOG_TEST_LOCK.lock().unwrap();
        let init: Value = serde_json::from_str(&init_agent_catalog(LISP_TEST_CATALOG)).unwrap();
        assert_eq!(init["success"], true);

        let sidecar_json = json!({
            "schemaVersion": 1,
            "viewport": {"x": 10.0, "y": 20.0, "zoom": 1.0},
            "nodes": {
                "resp": {"position": {"x": 320.0, "y": 140.0}, "collapsed": false},
                "stale_step": {"position": {"x": 0.0, "y": 0.0}}
            }
        })
        .to_string();

        // 1. Validate + project with sidecar
        let val: Value = serde_json::from_str(&validate_lisp_workflow_json(
            SAMPLE_LISP,
            Some(sidecar_json.clone()),
            None,
        ))
        .unwrap();
        assert_eq!(val["success"], true);
        assert_eq!(val["valid"], true, "{val}");
        assert_eq!(val["workflowName"], "Fetch Customer");
        assert_eq!(
            val["flowGraph"]["orphanedLayoutKeys"],
            json!(["stale_step"])
        );

        // 2. Prune sidecar
        let pruned: Value =
            serde_json::from_str(&prune_lisp_layout_sidecar_json(SAMPLE_LISP, &sidecar_json))
                .unwrap();
        assert_eq!(pruned["success"], true);
        assert!(pruned["layout"]["nodes"]["resp"].is_object());
        assert!(pruned["layout"]["nodes"].get("stale_step").is_none());

        // 3. Format idempotently
        let fmt1: Value = serde_json::from_str(&format_lisp_workflow_json(SAMPLE_LISP)).unwrap();
        assert_eq!(fmt1["success"], true);
        let fmt2: Value = serde_json::from_str(&format_lisp_workflow_json(
            fmt1["formatted"].as_str().unwrap(),
        ))
        .unwrap();
        assert_eq!(fmt1["formatted"], fmt2["formatted"]);

        // 4. Typed UI edit via JSON (atomic response with diagnostics, flowGraph, pruned sidecarJson)
        let edit_json = json!({
            "op": "setTimeoutMs",
            "stepId": "resp",
            "timeoutMs": 5000
        })
        .to_string();
        let edited: Value = serde_json::from_str(&apply_lisp_ui_edit_json(
            SAMPLE_LISP,
            &edit_json,
            Some(sidecar_json.clone()),
            None,
        ))
        .unwrap();
        assert_eq!(edited["success"], true, "{edited}");
        let edited_src = edited["source"].as_str().unwrap();
        assert!(edited_src.contains(":timeout-ms 5000"));
        assert!(edited["diagnostics"].is_array());
        assert!(edited["flowGraph"]["nodes"].is_array());
        let pruned_sidecar: Value =
            serde_json::from_str(edited["sidecarJson"].as_str().unwrap()).unwrap();
        assert!(pruned_sidecar["nodes"]["resp"].is_object());
        assert!(pruned_sidecar["nodes"].get("stale_step").is_none());

        // 5. Pure expression evaluation (form mode & workflow mode)
        let eval_form: Value = serde_json::from_str(&evaluate_lisp_expression_json(
            r#"(= (:role form) "admin")"#,
            r#"{"form": {"role": "admin"}}"#,
        ))
        .unwrap();
        assert_eq!(eval_form, json!({"success": true, "value": true}));

        let eval_wf: Value = serde_json::from_str(&evaluate_lisp_expression_json(
            r#"(-> (:items data) second :id)"#,
            r#"{"data": {"items": [{"id": "a"}, {"id": "b"}]}}"#,
        ))
        .unwrap();
        assert_eq!(eval_wf, json!({"success": true, "value": "b"}));

        let eval_kw_filter: Value = serde_json::from_str(&evaluate_lisp_expression_json(
            r#"(->> (:items data) (filter :active) first :id)"#,
            r#"{"data": {"items": [{"id": "a", "active": false}, {"id": "b", "active": true}]}}"#,
        ))
        .unwrap();
        assert_eq!(eval_kw_filter, json!({"success": true, "value": "b"}));

        let eval_pure_ops: Value = serde_json::from_str(&evaluate_lisp_expression_json(
            r#"(-> (:order data) (dissoc :tmp) (update :qty inc) (assoc :total (* (:price (:order data)) (inc (:qty (:order data))))))"#,
            r#"{"data": {"order": {"price": 15, "qty": 2, "tmp": 1}}}"#,
        ))
        .unwrap();
        assert_eq!(
            eval_pure_ops,
            json!({"success": true, "value": {"price": 15, "qty": 3, "total": 45}})
        );

        let eval_pure_core: Value = serde_json::from_str(&evaluate_lisp_expression_json(
            r#"(let [[hi & rest] (reverse (sort-by :v (:rows data)))
                     total (reduce + 0 (mapv :v (:rows data)))]
                 {:top (:v hi) :restCount (count rest) :total total})"#,
            r#"{"data": {"rows": [{"v": 10}, {"v": 30}, {"v": 20}]}}"#,
        ))
        .unwrap();
        assert_eq!(
            eval_pure_core,
            json!({"success": true, "value": {"top": 30, "restCount": 2, "total": 60}})
        );

        // 6. Native Lisp metadata extraction
        let meta: Value =
            serde_json::from_str(&extract_lisp_workflow_metadata_json(SAMPLE_LISP)).unwrap();
        assert_eq!(meta["success"], true, "{meta}");
        assert_eq!(meta["metadata"]["name"], "Fetch Customer");
        assert_eq!(meta["metadata"]["requiredAgents"], json!(["http"]));
        assert_eq!(meta["metadata"]["inputKeys"], json!(["url"]));

        // 7. A forbidden form returns structured L010 DiagnosticView with SourceSpanView & hint
        let bad: Value = serde_json::from_str(&validate_lisp_workflow_json(
            r#"(ns demo.bad) (defn run [data] (atom (:x data)))"#,
            None,
            None,
        ))
        .unwrap();
        assert_eq!(bad["success"], true);
        assert_eq!(bad["valid"], false);
        assert_eq!(bad["diagnostics"][0]["code"], "L010");
        assert!(bad["diagnostics"][0]["span"]["startLine"].as_u64().unwrap() >= 1);
        assert!(bad["diagnostics"][0]["span"]["endCol"].as_u64().unwrap() >= 1);
        // The hint is the language's: it knows no effect by name.
        assert!(
            bad["diagnostics"][0]["hint"]
                .as_str()
                .unwrap()
                .contains("no mutable state"),
            "{bad}"
        );
    }

    #[test]
    fn wasm_lisp_diagnostics_options_offset_and_repl_context() {
        let _guard = crate::tests::CATALOG_TEST_LOCK.lock().unwrap();
        let _ = init_agent_catalog(LISP_TEST_CATALOG);

        // 1. A step Runtara cannot read is a diagnostic linked to its nodeId, with a
        //    SourceSpanView
        let bad_state_src = r#"(ns demo.bad-state
  (:require [runtara.core :as wf]))

(def config
  {:name "Bad State"
   :durable true
   :state {:stage {:type :string}}})

(defn run [data]
  (let [_ (wf/set-state {:stage "x"} {:id "bad-state" :retries 3})]
    {:ok true}))"#;
        let val_bad: Value =
            serde_json::from_str(&validate_lisp_workflow_json(bad_state_src, None, None)).unwrap();
        assert_eq!(val_bad["success"], true);
        assert_eq!(val_bad["valid"], false);
        let diags = val_bad["diagnostics"].as_array().unwrap();
        assert!(!diags.is_empty());
        assert_eq!(diags[0]["code"], "L021", "{val_bad}");
        assert!(
            diags[0]["message"].as_str().unwrap().contains(":retries"),
            "{val_bad}"
        );
        assert_eq!(diags[0]["nodeId"], "bad-state");
        assert!(diags[0]["span"]["startLine"].as_u64().unwrap() > 1);
        assert!(
            diags[0]["span"]["endLine"].as_u64().unwrap()
                >= diags[0]["span"]["startLine"].as_u64().unwrap()
        );

        // 2. Projection options (`includePureBindings: false`) + findLispNodeAtOffsetJson
        let smoke_src = r#"(ns e2e.studio-smoke
  (:require [runtara.core :as wf]
            [runtara.string :as str]))

(def config
  {:name "E2E Studio Smoke"
   :durable true
   :inputs {:orderId {:type :string :required true}
            :amount {:type :number :required true}}
   :state {:stage {:type :string}}
   :variables {:taxRate {:type :number :value 0.1}}})

(defn- format-tag [order-id]
  (str/upper-case (str/trim order-id)))

(defn run [data {:keys [variables]}]
  (let [tag (format-tag (:orderId data))
        tax (* (:amount data) (:taxRate variables))
        total (+ (:amount data) tax)
        _ (wf/log :info (str "Order " tag " total=" total) {:id "log-total"})
        _ (wf/set-state {:stage "processed"} {:id "mark-processed"})
        st (wf/get-state)]
    ^{:id "loop-items"} (map-indexed (fn [idx item] (wf/log :info (str item idx) {:id "loop-log"})) (:items data))))"#;

        let proj_expanded: Value = serde_json::from_str(&project_lisp_flow_graph_json(
            smoke_src,
            None,
            Some(r#"{"includePureBindings":true,"includeHelpers":true}"#.to_string()),
        ))
        .unwrap();
        assert_eq!(proj_expanded["success"], true);
        let exp_nodes = proj_expanded["flowGraph"]["nodes"].as_array().unwrap();
        assert!(
            exp_nodes
                .iter()
                .any(|n| n["id"] == "tag" && n["kind"] == "Binding")
        );
        assert!(
            exp_nodes
                .iter()
                .any(|n| n["id"] == "total" && n["kind"] == "Binding")
        );

        let proj_collapsed: Value = serde_json::from_str(&project_lisp_flow_graph_json(
            smoke_src,
            None,
            Some(r#"{"includePureBindings":false,"includeHelpers":false}"#.to_string()),
        ))
        .unwrap();
        assert_eq!(proj_collapsed["success"], true);
        let col_nodes = proj_collapsed["flowGraph"]["nodes"].as_array().unwrap();
        assert!(!col_nodes.iter().any(|n| n["kind"] == "Binding"));
        assert!(
            proj_collapsed["flowGraph"]
                .get("helpers")
                .and_then(|v| v.as_array())
                .is_none_or(|a| a.is_empty())
        );
        let col_edges = proj_collapsed["flowGraph"]["edges"].as_array().unwrap();
        assert!(col_edges.iter().any(|e| {
            e.get("collapsedBindings")
                .and_then(|v| v.as_array())
                .is_some_and(|a| !a.is_empty())
        }));

        // findLispNodeAtOffsetJson inside pure binding vs loop-log vs header
        let tag_offset = smoke_src.find("(format-tag").unwrap();
        let found_tag: Value = serde_json::from_str(&find_lisp_node_at_offset_json(
            smoke_src,
            tag_offset,
            Some(r#"{"includePureBindings":true}"#.to_string()),
        ))
        .unwrap();
        assert_eq!(found_tag["success"], true);
        assert_eq!(found_tag["nodeId"], "tag");
        assert!(found_tag["span"]["start"].as_u64().is_some());

        let hidden_tag: Value = serde_json::from_str(&find_lisp_node_at_offset_json(
            smoke_src,
            tag_offset,
            Some(r#"{"includePureBindings":false}"#.to_string()),
        ))
        .unwrap();
        assert_eq!(hidden_tag["success"], true);
        assert!(hidden_tag.get("nodeId").is_none());

        let loop_log_offset = smoke_src.find(r#"{:id "loop-log"}"#).unwrap();
        let found_loop_log: Value = serde_json::from_str(&find_lisp_node_at_offset_json(
            smoke_src,
            loop_log_offset,
            None,
        ))
        .unwrap();
        assert_eq!(found_loop_log["nodeId"], "loop-log");

        let header_offset = smoke_src.find(":name").unwrap();
        let found_header: Value = serde_json::from_str(&find_lisp_node_at_offset_json(
            smoke_src,
            header_offset,
            None,
        ))
        .unwrap();
        assert_eq!(found_header["success"], true);
        assert!(found_header.get("nodeId").is_none());

        // 3. buildReplStepContextJson at `log-total` and at `loop-log` (container ScopeVars)
        let repl_log: Value =
            serde_json::from_str(&build_repl_step_context_json(smoke_src, "log-total")).unwrap();
        assert_eq!(repl_log["success"], true, "{repl_log}");
        assert_eq!(repl_log["requires"].as_array().unwrap().len(), 2);
        assert!(
            repl_log["helpers"][0]
                .as_str()
                .unwrap()
                .contains("(defn- format-tag")
        );
        assert_eq!(repl_log["stateSchema"]["stage"], "string");
        assert_eq!(repl_log["variables"]["taxRate"], 0.1);
        let in_scope_names: Vec<&str> = repl_log["inScopeBindings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["name"].as_str().unwrap())
            .collect();
        assert!(in_scope_names.contains(&"data"));
        assert!(in_scope_names.contains(&"variables"));
        assert!(in_scope_names.contains(&"tag"));
        assert!(in_scope_names.contains(&"total"));
        assert!(!in_scope_names.contains(&"st"));

        let repl_loop: Value =
            serde_json::from_str(&build_repl_step_context_json(smoke_src, "loop-log")).unwrap();
        assert_eq!(repl_loop["success"], true, "{repl_loop}");
        let loop_bindings = repl_loop["inScopeBindings"].as_array().unwrap();
        assert!(loop_bindings.iter().any(|b| b["name"] == "item"
            && b["kind"] == "scopeVar"
            && b["producerNodeId"] == "loop-items"));
        assert!(loop_bindings.iter().any(|b| b["name"] == "idx"
            && b["kind"] == "scopeVar"
            && b["producerNodeId"] == "loop-items"));

        // 4. applyLispUiEditJson DeleteNode prunes deleted node from sidecarJson
        let sidecar = json!({
            "schemaVersion": 1,
            "nodes": {
                "tag": {"position": {"x": 0.0, "y": 0.0}},
                "log-total": {"position": {"x": 0.0, "y": 100.0}}
            }
        })
        .to_string();
        let delete_edit = json!({
            "op": "deleteNode",
            "nodeId": "tag"
        })
        .to_string();
        let after_del: Value = serde_json::from_str(&apply_lisp_ui_edit_json(
            smoke_src,
            &delete_edit,
            Some(sidecar),
            None,
        ))
        .unwrap();
        assert_eq!(after_del["success"], true, "{after_del}");
        let pruned_sc: Value =
            serde_json::from_str(after_del["sidecarJson"].as_str().unwrap()).unwrap();
        assert!(pruned_sc["nodes"].get("tag").is_none());
        assert!(pruned_sc["nodes"]["log-total"].is_object());
    }

    #[test]
    fn wasm_upsert_helper_ai_agent_rename_and_sidecar_without_position() {
        let _guard = crate::tests::CATALOG_TEST_LOCK.lock().unwrap();
        let _ = init_agent_catalog(LISP_TEST_CATALOG);

        let src = r#"(ns p.hlp
  (:require [runtara.core :as wf]))

(defn- mk-prompt [x]
  (str "Hello " x))

(defn run [data]
  (let [ai (wf/ai-agent
             {:system "sys"
              :user (mk-prompt (:name data))}
             {:id "ai-1"})]
    ai))"#;

        let sidecar_no_pos = r#"{"schemaVersion":1,"nodes":{"ai-1":{"collapsed":true}}}"#;

        let proj: Value = serde_json::from_str(&project_lisp_flow_graph_json(
            src,
            Some(sidecar_no_pos.to_string()),
            None,
        ))
        .unwrap();
        assert_eq!(proj["success"], true, "{proj}");
        assert!(
            proj["flowGraph"]["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n["id"] == "ai-1" && n["collapsed"] == true)
        );

        let edit_json = json!({
            "op": "upsertHelper",
            "name": "build-prompt",
            "previousName": "mk-prompt",
            "params": ["x"],
            "bodySource": "(str \"Hello \" x)"
        })
        .to_string();
        let edited: Value = serde_json::from_str(&apply_lisp_ui_edit_json(
            src,
            &edit_json,
            Some(sidecar_no_pos.to_string()),
            None,
        ))
        .unwrap();
        assert_eq!(edited["success"], true, "{edited}");
        let new_src = edited["source"].as_str().unwrap();
        assert!(new_src.contains("(defn- build-prompt [x]"), "{new_src}");
        assert!(new_src.contains("(build-prompt (:name data))"), "{new_src}");
        assert!(!new_src.contains("mk-prompt"), "{new_src}");
        assert_eq!(edited["diagnostics"].as_array().unwrap().len(), 0);
        let pruned_sc: Value =
            serde_json::from_str(edited["sidecarJson"].as_str().unwrap()).unwrap();
        assert_eq!(pruned_sc["nodes"]["ai-1"]["collapsed"], true);
    }

    #[test]
    fn wasm_ui_edits_splice_and_comments_project_as_notes() {
        let src = r#";; Loads things.
(ns demo.notes
  (:require [runtara.core :as wf]))

(defn run [data]
  (let [a   1
        ;; Waits a moment.
        b (wf/delay 5 {:id "b"})]
    {:a a}))"#;

        let projected: Value =
            serde_json::from_str(&project_lisp_flow_graph_json(src, None, None)).unwrap();
        assert_eq!(projected["success"], true);
        assert_eq!(projected["flowGraph"]["note"], "Loads things.");
        let node = |view: &Value, id: &str| {
            view["flowGraph"]["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|n| n["id"] == id)
                .cloned()
                .unwrap()
        };
        assert_eq!(node(&projected, "b")["note"], "Waits a moment.");
        assert!(projected["flowGraph"].get("notes").is_none());

        let edited: Value = serde_json::from_str(&apply_lisp_ui_edit_json(
            src,
            r#"{"op":"updateStepConfig","nodeId":"b","durationMs":"6"}"#,
            None,
            None,
        ))
        .unwrap();
        assert_eq!(edited["success"], true);
        // Only the edited step is written again, as the formatter writes a
        // call: its options under its arguments. The layout and the comments
        // around it stay as they were.
        assert_eq!(
            edited["source"].as_str().unwrap(),
            src.replace(
                "(wf/delay 5 {:id \"b\"})",
                "(wf/delay 6\n            {:id \"b\"})"
            )
        );

        let noted: Value = serde_json::from_str(&apply_lisp_ui_edit_json(
            src,
            r#"{"op":"setNote","nodeId":"b","text":"Waits longer."}"#,
            None,
            None,
        ))
        .unwrap();
        assert_eq!(noted["success"], true);
        assert_eq!(
            noted["source"].as_str().unwrap(),
            src.replace(";; Waits a moment.", ";; Waits longer.")
        );
        assert_eq!(node(&noted, "b")["note"], "Waits longer.");
    }
}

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
use runtara_lisp::span::FixKind;
use runtara_lisp::{Diagnostic, DiagnosticSeverity, LineIndex, SourceSpanView};
use runtara_lisp_analysis::{format_workflow, parse_workflow_recover};
use runtara_workflows::lisp_check::{
    check_lisp_expr_against, check_lisp_workflow_against, check_lisp_workflow_with_horizon,
    diff_lisp_workflows, inspect_lisp_horizon_plan, scope_at_lisp_node,
};
use serde::Serialize;
use serde_json::json;
use wasm_bindgen::prelude::*;

use crate::{cached_catalog, to_json_string};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RelatedView {
    span: SourceSpanView,
    #[serde(skip_serializing_if = "Option::is_none")]
    node_id: Option<String>,
    role: String,
}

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
    #[serde(skip_serializing_if = "Vec::is_empty")]
    related: Vec<RelatedView>,
    #[serde(skip_serializing_if = "serde_json::Map::is_empty")]
    params: serde_json::Map<String, serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fix: Option<FixKind>,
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
            related: d
                .related
                .iter()
                .map(|r| RelatedView {
                    span: li.span_view(r.span),
                    node_id: r.node_id.clone(),
                    role: r.role.clone(),
                })
                .collect(),
            params: d.params.clone(),
            fix: d.fix,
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
    let catalog = cached_catalog();
    validate_lisp_workflow_json_with_catalog(source, sidecar_json, options_json, &catalog)
}

pub(crate) fn validate_lisp_workflow_json_with_catalog(
    source: &str,
    sidecar_json: Option<String>,
    options_json: Option<String>,
    catalog: &AgentCatalog,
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
        Err(first_diag) => {
            let recovered = parse_workflow_recover(source);
            let diags = if recovered.diagnostics.is_empty() {
                vec![first_diag]
            } else {
                recovered.diagnostics
            };
            let errors = diags.iter().map(ToString::to_string).collect();
            let diag_views = diags
                .iter()
                .map(|d| DiagnosticView::from_diag(&li, d))
                .collect();
            return to_json_string(&LispValidationResponse {
                success: true,
                valid: false,
                workflow_name: None,
                diagnostics: diag_views,
                errors,
                warnings: Vec::new(),
                terminal_errors: Vec::new(),
                flow_graph: None,
            });
        }
    };

    let mut diagnostics = validate_workflow(&wf, Some(catalog));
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

/// Query the typed lexical scope at `at_node_id` (returning in-scope bindings with inferred
/// `EffectType` schemas, origins, workflow `:variables`, and loop/purity context) against the
/// cached agent catalog.
#[wasm_bindgen(js_name = scopeAtLispNodeJson)]
pub fn scope_at_lisp_node_json(source: &str, at_node_id: Option<String>) -> String {
    let catalog = cached_catalog();
    scope_at_lisp_node_json_with_catalog(source, at_node_id.as_deref(), &catalog)
}

pub(crate) fn scope_at_lisp_node_json_with_catalog(
    source: &str,
    at_node_id: Option<&str>,
    catalog: &AgentCatalog,
) -> String {
    let wf = match parse_workflow(source) {
        Ok(wf) => wf,
        Err(diag) => {
            return to_json_string(&json!({
                "success": false,
                "error": diag.to_string()
            }));
        }
    };
    let scope = scope_at_lisp_node(&wf, at_node_id, Some(catalog));
    to_json_string(&json!({
        "success": true,
        "scope": scope
    }))
}

/// Run validation with opt-in Event-Horizon & snapshot advisory lints (`W084`, `W099`,
/// `W101`–`W107`) enabled against the cached agent catalog.
#[wasm_bindgen(js_name = analyzeLispHorizonJson)]
pub fn analyze_lisp_horizon_json(source: &str) -> String {
    let catalog = cached_catalog();
    analyze_lisp_horizon_json_with_catalog(source, &catalog)
}

pub(crate) fn analyze_lisp_horizon_json_with_catalog(
    source: &str,
    catalog: &AgentCatalog,
) -> String {
    let li = LineIndex::new(source);
    let wf = match parse_workflow(source) {
        Ok(wf) => wf,
        Err(first_diag) => {
            let recovered = parse_workflow_recover(source);
            let diags = if recovered.diagnostics.is_empty() {
                vec![first_diag]
            } else {
                recovered.diagnostics
            };
            let diag_views: Vec<DiagnosticView> = diags
                .iter()
                .map(|d| DiagnosticView::from_diag(&li, d))
                .collect();
            return to_json_string(&json!({
                "success": true,
                "valid": false,
                "diagnostics": diag_views
            }));
        }
    };
    let mut diagnostics = check_lisp_workflow_with_horizon(&wf, Some(catalog));
    let flow_graph =
        project_flow_graph_with_options(&wf, Some(source), None, &FlowProjectionOptions::default());
    attach_diagnostic_node_ids(&mut diagnostics, &flow_graph.nodes);
    let valid = !diagnostics
        .iter()
        .any(|d| d.severity == DiagnosticSeverity::Error);
    let diag_views: Vec<DiagnosticView> = diagnostics
        .iter()
        .map(|d| DiagnosticView::from_diag(&li, d))
        .collect();
    to_json_string(&json!({
        "success": true,
        "valid": valid,
        "diagnostics": diag_views
    }))
}

fn parse_optional_children(
    raw: Option<&str>,
) -> Result<std::collections::HashMap<String, String>, String> {
    match raw {
        Some(s) if !s.trim().is_empty() => {
            serde_json::from_str(s).map_err(|e| format!("Invalid childrenJson: {e}"))
        }
        _ => Ok(std::collections::HashMap::new()),
    }
}

/// Lower `source` through Runtara's forms and return the full post-`sm` [`HorizonPlan`]
/// (branches, suspension points, waves, elided `Each` buffers, auto-narrowed bindings,
/// [`SnapshotBudget`], and node-linked `W101`–`W109` diagnostics) directly in the browser.
#[wasm_bindgen(js_name = inspectLispHorizonPlanJson)]
pub fn inspect_lisp_horizon_plan_json(source: &str, children_json: Option<String>) -> String {
    let catalog = cached_catalog();
    inspect_lisp_horizon_plan_json_with_catalog(source, children_json.as_deref(), &catalog)
}

pub(crate) fn inspect_lisp_horizon_plan_json_with_catalog(
    source: &str,
    children_json: Option<&str>,
    catalog: &AgentCatalog,
) -> String {
    let children = match parse_optional_children(children_json) {
        Ok(c) => c,
        Err(err) => return to_json_string(&json!({ "success": false, "error": err })),
    };
    let li = LineIndex::new(source);
    let plan = match inspect_lisp_horizon_plan(source, catalog, &children) {
        Ok(p) => p,
        Err(err) => {
            return to_json_string(&json!({
                "success": false,
                "error": err.to_string()
            }));
        }
    };
    let mut diags = plan.diagnostics.clone();
    if let Ok(wf) = parse_workflow(source) {
        let flow_graph = project_flow_graph_with_options(
            &wf,
            Some(source),
            None,
            &FlowProjectionOptions::default(),
        );
        attach_diagnostic_node_ids(&mut diags, &flow_graph.nodes);
    }
    let diag_views: Vec<DiagnosticView> = diags
        .iter()
        .map(|d| DiagnosticView::from_diag(&li, d))
        .collect();
    to_json_string(&json!({
        "success": true,
        "plan": {
            "aheadEnabled": plan.ahead_enabled,
            "maxPathDepth": plan.max_path_depth,
            "branches": plan.branches,
            "waves": plan.waves,
            "eachBuffers": plan.each_buffers,
            "narrowedBindings": plan.narrowed_bindings,
            "budget": plan.budget,
            "diagnostics": diag_views
        }
    }))
}

/// Statically diff two workflow sources (`v1_source -> v2_source`) and classify upgrade
/// compatibility (`fastRestore`, `safeReplay`, `needsAttention`, `incompatible`) directly in
/// the browser.
#[wasm_bindgen(js_name = diffLispWorkflowsJson)]
pub fn diff_lisp_workflows_json(
    v1_source: &str,
    v2_source: &str,
    children_json: Option<String>,
) -> String {
    let catalog = cached_catalog();
    diff_lisp_workflows_json_with_catalog(v1_source, v2_source, children_json.as_deref(), &catalog)
}

pub(crate) fn diff_lisp_workflows_json_with_catalog(
    v1_source: &str,
    v2_source: &str,
    children_json: Option<&str>,
    catalog: &AgentCatalog,
) -> String {
    let children = match parse_optional_children(children_json) {
        Ok(c) => c,
        Err(err) => return to_json_string(&json!({ "success": false, "error": err })),
    };
    match diff_lisp_workflows(v1_source, v2_source, catalog, &children) {
        Ok(report) => to_json_string(&json!({
            "success": true,
            "report": report
        })),
        Err(err) => to_json_string(&json!({
            "success": false,
            "error": err.to_string()
        })),
    }
}

/// Validate a standalone Runtara Lisp expression in the scope of `workflow_source`
/// at an optional canvas construct id `at_node_id` plus optional `extra_locals_json`
/// (`["var1", "var2"]`). Returns `{ success, valid, diagnostics, errors, warnings }`.
#[wasm_bindgen(js_name = validateLispExprJson)]
pub fn validate_lisp_expr_json(
    workflow_source: &str,
    expr_source: &str,
    at_node_id: Option<String>,
    extra_locals_json: Option<String>,
) -> String {
    let catalog = cached_catalog();
    validate_lisp_expr_json_with_catalog(
        workflow_source,
        expr_source,
        at_node_id.as_deref(),
        extra_locals_json.as_deref(),
        &catalog,
    )
}

pub(crate) fn validate_lisp_expr_json_with_catalog(
    workflow_source: &str,
    expr_source: &str,
    at_node_id: Option<&str>,
    extra_locals_json: Option<&str>,
    catalog: &AgentCatalog,
) -> String {
    let extra_locals: Vec<String> = match extra_locals_json {
        Some(raw) if !raw.trim().is_empty() => match serde_json::from_str(raw) {
            Ok(list) => list,
            Err(err) => {
                return to_json_string(&json!({
                    "success": false,
                    "valid": false,
                    "diagnostics": [],
                    "errors": [format!("Invalid extraLocals JSON: {err}")],
                    "warnings": [],
                    "error": format!("Invalid extraLocals JSON: {err}")
                }));
            }
        },
        _ => Vec::new(),
    };
    let extra_refs: Vec<&str> = extra_locals.iter().map(String::as_str).collect();

    let wf = match parse_workflow(workflow_source) {
        Ok(wf) => wf,
        Err(diag) => {
            let li = LineIndex::new(workflow_source);
            let dv = DiagnosticView::from_diag(&li, &diag);
            return to_json_string(&json!({
                "success": false,
                "valid": false,
                "diagnostics": [dv],
                "errors": [diag.to_string()],
                "warnings": [],
                "error": diag.to_string()
            }));
        }
    };

    let diagnostics =
        check_lisp_expr_against(expr_source, &wf, at_node_id, &extra_refs, Some(catalog));
    let li = LineIndex::new(expr_source);
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    for d in &diagnostics {
        match d.severity {
            DiagnosticSeverity::Error => errors.push(d.to_string()),
            DiagnosticSeverity::Warning => warnings.push(d.to_string()),
        }
    }
    let valid = errors.is_empty();
    let diag_views: Vec<DiagnosticView> = diagnostics
        .iter()
        .map(|d| DiagnosticView::from_diag(&li, d))
        .collect();

    to_json_string(&json!({
        "success": true,
        "valid": valid,
        "diagnostics": diag_views,
        "errors": errors,
        "warnings": warnings,
    }))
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
    let catalog = cached_catalog();
    apply_lisp_ui_edit_json_with_catalog(source, edit_json, sidecar_json, options_json, &catalog)
}

pub(crate) fn apply_lisp_ui_edit_json_with_catalog(
    source: &str,
    edit_json: &str,
    sidecar_json: Option<String>,
    options_json: Option<String>,
    catalog: &AgentCatalog,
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
    let mut diagnostics = validate_workflow(&wf, Some(catalog));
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
            "onUpgrade": settings.on_upgrade.map(|mode| mode.as_str()),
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
    use serde_json::Value;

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
        let catalog = AgentCatalog::from_json(LISP_TEST_CATALOG).unwrap();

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
        let val: Value = serde_json::from_str(&validate_lisp_workflow_json_with_catalog(
            SAMPLE_LISP,
            Some(sidecar_json.clone()),
            None,
            &catalog,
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
        let edited: Value = serde_json::from_str(&apply_lisp_ui_edit_json_with_catalog(
            SAMPLE_LISP,
            &edit_json,
            Some(sidecar_json.clone()),
            None,
            &catalog,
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

        // 5. Native Lisp metadata extraction
        let meta: Value =
            serde_json::from_str(&extract_lisp_workflow_metadata_json(SAMPLE_LISP)).unwrap();
        assert_eq!(meta["success"], true, "{meta}");
        assert_eq!(meta["metadata"]["name"], "Fetch Customer");
        assert_eq!(meta["metadata"]["requiredAgents"], json!(["http"]));
        assert_eq!(meta["metadata"]["inputKeys"], json!(["url"]));
        assert_eq!(meta["metadata"]["onUpgrade"], Value::Null);

        let with_on_upgrade = r#"(ns demo.upgrade
  (:require [runtara.core :as wf]))
(def config {:name "Upgradable" :on-upgrade :skip})
(defn run [data] {:ok true})"#;
        let meta_upgrade: Value =
            serde_json::from_str(&extract_lisp_workflow_metadata_json(with_on_upgrade)).unwrap();
        assert_eq!(meta_upgrade["success"], true, "{meta_upgrade}");
        assert_eq!(meta_upgrade["metadata"]["onUpgrade"], "skip");

        // 6. A forbidden form returns structured L010 DiagnosticView with SourceSpanView & hint
        let bad: Value = serde_json::from_str(&validate_lisp_workflow_json_with_catalog(
            r#"(ns demo.bad) (defn run [data] (atom (:x data)))"#,
            None,
            None,
            &catalog,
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
        let catalog = AgentCatalog::from_json(LISP_TEST_CATALOG).unwrap();

        // 1. A step Runtara cannot read is a diagnostic linked to its nodeId, with a
        //    SourceSpanView
        let bad_state_src = r#"(ns demo.bad-state
  (:require [runtara.core :as wf]))

(def config
  {:name "Bad State"
   :durable true
   :state {:stage {:type :string}}})

(defn run [data]
  (let [_ ^{:id "bad-state" :retries 3} (wf/set-state {:stage "x"})]
    {:ok true}))"#;
        let val_bad: Value = serde_json::from_str(&validate_lisp_workflow_json_with_catalog(
            bad_state_src,
            None,
            None,
            &catalog,
        ))
        .unwrap();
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
        _ ^{:id "log-total"} (wf/log :info (str "Order " tag " total=" total))
        _ ^{:id "mark-processed"} (wf/set-state {:stage "processed"})
        st (wf/get-state)]
    ^{:id "loop-items"} (map-indexed (fn [idx item] ^{:id "loop-log"} (wf/log :info (str item idx))) (:items data))))"#;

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
        let after_del: Value = serde_json::from_str(&apply_lisp_ui_edit_json_with_catalog(
            smoke_src,
            &delete_edit,
            Some(sidecar),
            None,
            &catalog,
        ))
        .unwrap();
        assert_eq!(after_del["success"], true, "{after_del}");
        let pruned_sc: Value =
            serde_json::from_str(after_del["sidecarJson"].as_str().unwrap()).unwrap();
        assert!(pruned_sc["nodes"].get("tag").is_none());
        assert!(pruned_sc["nodes"]["log-total"].is_object());
    }

    #[test]
    fn wasm_upsert_helper_rename_in_a_wait_and_sidecar_without_position() {
        let catalog = AgentCatalog::from_json(LISP_TEST_CATALOG).unwrap();

        let src = r#"(ns p.hlp
  (:require [runtara.core :as wf]))

(defn- mk-prompt [x]
  (str "Hello " x))

(defn run [data]
  (let [ask ^{:id "ask-1"} (wf/wait-for-signal
              {:message (mk-prompt (:name data))
               :timeout-ms 60000})]
    ask))"#;

        let sidecar_no_pos = r#"{"schemaVersion":1,"nodes":{"ask-1":{"collapsed":true}}}"#;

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
                .any(|n| n["id"] == "ask-1" && n["collapsed"] == true)
        );

        let edit_json = json!({
            "op": "upsertHelper",
            "name": "build-prompt",
            "previousName": "mk-prompt",
            "params": ["x"],
            "bodySource": "(str \"Hello \" x)"
        })
        .to_string();
        let edited: Value = serde_json::from_str(&apply_lisp_ui_edit_json_with_catalog(
            src,
            &edit_json,
            Some(sidecar_no_pos.to_string()),
            None,
            &catalog,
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
        assert_eq!(pruned_sc["nodes"]["ask-1"]["collapsed"], true);
    }

    #[test]
    fn wasm_ui_edits_splice_and_comments_project_as_notes() {
        let src = r#";; Loads things.
(ns demo.notes
  (:require [runtara.core :as wf]))

(defn run [data]
  (let [a   1
        ;; Waits a moment.
        b ^{:id "b"} (wf/delay 5)]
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
            src.replace("^{:id \"b\"} (wf/delay 5)", "^{:id \"b\"} (wf/delay 6)")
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

    #[test]
    fn diagnostic_view_exposes_related_node_ids_params_and_fix_and_validates_expr_in_scope() {
        let catalog = AgentCatalog::new();
        // 1. Duplicate step IDs surface E152 with `params.id`, `fix: "rename-step"`,
        //    and `related[0]` resolved to the first step's canvas `nodeId`.
        let dup_src = r#"(ns demo.dup (:require [runtara.core :as wf]))
(def config {:name "Dup"})
(defn run [data]
  (let [a ^{:id "step-a"} (wf/log :info "one")
        b ^{:id "step-a"} (wf/log :info "two")]
    {:ok true}))"#;
        let res: Value = serde_json::from_str(&validate_lisp_workflow_json_with_catalog(
            dup_src, None, None, &catalog,
        ))
        .unwrap();
        assert_eq!(res["valid"], false);
        let e152 = res["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["code"] == "E152")
            .expect("expected E152 diagnostic");
        assert_eq!(e152["params"]["id"], "step-a");
        assert_eq!(e152["fix"], "rename-step");
        let related = e152["related"].as_array().expect("expected related span");
        assert!(!related.is_empty());
        assert_eq!(related[0]["role"], "first-definition");
        assert!(related[0]["nodeId"].as_str().is_some());

        // 2. validateLispExprJson validates expressions in the scope of a node + extraLocals.
        let wf_src = r#"(ns demo.expr (:require [runtara.core :as wf]))
(def config {:name "Expr"})
(defn run [data]
  (let [first-step ^{:id "s1"} (wf/log :info "hi")
        flag (> (:amount data) 10)]
    (if flag
      {:ok true}
      {:ok false})))"#;
        let ok_expr: Value = serde_json::from_str(&validate_lisp_expr_json_with_catalog(
            wf_src,
            "(and flag (> (:amount data) 50))",
            Some("if-1"),
            None,
            &catalog,
        ))
        .unwrap();
        assert_eq!(ok_expr["success"], true);
        assert_eq!(ok_expr["valid"], true, "{ok_expr}");

        let bad_expr: Value = serde_json::from_str(&validate_lisp_expr_json_with_catalog(
            wf_src,
            "(= unknown-var 1)",
            Some("if-1"),
            None,
            &catalog,
        ))
        .unwrap();
        assert_eq!(bad_expr["success"], true);
        assert_eq!(bad_expr["valid"], false);
        let d = &bad_expr["diagnostics"][0];
        assert_eq!(d["code"], "L031", "{d}");
        assert_eq!(d["params"]["name"], "unknown-var", "{d}");

        // Passing `unknown-var` in extraLocals makes the same expression valid.
        let with_extra: Value = serde_json::from_str(&validate_lisp_expr_json_with_catalog(
            wf_src,
            "(= unknown-var 1)",
            Some("if-1"),
            Some(r#"["unknown-var"]"#),
            &catalog,
        ))
        .unwrap();
        assert_eq!(with_extra["valid"], true, "{with_extra}");
    }

    #[test]
    fn multi_error_parse_recovery_scope_at_and_horizon_lints_work_in_wasm_bindings() {
        let catalog = AgentCatalog::new();

        // 1. Multi-error parse recovery returns multiple parse diagnostics in one pass.
        let broken = "(ns demo)\n)\n(defn run [data]\n  (let [m {:a}]\n    (+ 1 2";
        let res: Value = serde_json::from_str(&validate_lisp_workflow_json_with_catalog(
            broken, None, None, &catalog,
        ))
        .unwrap();
        assert_eq!(res["valid"], false);
        assert!(
            res["diagnostics"].as_array().unwrap().len() >= 3,
            "expected multiple recovered parse errors: {res}"
        );

        // 2. scopeAtLispNodeJson returns typed bindings at a node.
        let ok_src = r#"(ns demo (:require [runtara.core :as wf]))
(def config {:name "Demo" :inputs {:orderId {:type :string :required true}}})
(defn run [data]
  (let [x 42]
    (if (> x 0) x 0)))"#;
        let scoped: Value = serde_json::from_str(&scope_at_lisp_node_json_with_catalog(
            ok_src,
            Some("if-1"),
            &catalog,
        ))
        .unwrap();
        assert_eq!(scoped["success"], true);
        assert_eq!(scoped["scope"]["found"], true);
        assert!(
            scoped["scope"]["bindings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["name"] == "x" && b["type"]["type"] == "integer"),
            "{scoped}"
        );

        // 3. analyzeLispHorizonJson surfaces opt-in horizon lints (W101).
        let growing = r#"(ns demo (:require [runtara.core :as wf]))
(def config {:name "Demo"})
(defn run [data]
  (loop [i 0 acc []]
    (if (< i 3)
      (let [_ ^{:id "d"} (wf/delay 1000)]
        (recur (inc i) (conj acc i)))
      acc)))"#;
        let horizon: Value =
            serde_json::from_str(&analyze_lisp_horizon_json_with_catalog(growing, &catalog))
                .unwrap();
        assert_eq!(horizon["success"], true);
        assert!(
            horizon["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["code"] == "W101"),
            "{horizon}"
        );

        // 4. inspectLispHorizonPlanJson returns full HorizonPlan + SnapshotBudget.
        let nested = r#"(ns demo (:require [runtara.core :as wf]))
(def config {:name "Demo"})
(defn run [data]
  ^{:id "outer"}
  (mapv (fn [x]
          ^{:id "inner"}
          (mapv (fn [y] (wf/log :info "item")) (:ys data)))
        (:xs data)))"#;
        let plan_res: Value = serde_json::from_str(&inspect_lisp_horizon_plan_json_with_catalog(
            nested, None, &catalog,
        ))
        .unwrap();
        assert_eq!(plan_res["success"], true, "{plan_res}");
        assert_eq!(
            plan_res["plan"]["budget"]["maxLiveBuffers"], 2,
            "{plan_res}"
        );
        assert!(
            plan_res["plan"]["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["code"] == "W108"),
            "{plan_res}"
        );

        // 5. diffLispWorkflowsJson classifies safe vs incompatible upgrades.
        let v1 = r#"(ns demo (:require [runtara.core :as wf]))
(def config {:name "Demo"})
(defn run [data]
  (let [_ ^{:id "step-a"} (wf/log :info "one")]
    {:ok true}))"#;
        let v2_safe = r#"(ns demo (:require [runtara.core :as wf]))
(def config {:name "Demo"})
(defn run [data]
  (let [_ ^{:id "step-a"} (wf/log :info "one")]
    {:ok true :extra 1}))"#;
        let diff_res: Value = serde_json::from_str(&diff_lisp_workflows_json_with_catalog(
            v1, v2_safe, None, &catalog,
        ))
        .unwrap();
        assert_eq!(diff_res["success"], true, "{diff_res}");
        assert!(
            diff_res["report"]["compatibility"] == "safe-replay"
                || diff_res["report"]["compatibility"] == "fast-restore",
            "{diff_res}"
        );
    }

    #[test]
    fn wasm_update_workflow_config_max_lifetime_round_trip_and_validation() {
        let catalog = AgentCatalog::from_json(LISP_TEST_CATALOG).unwrap();

        let set_edit = json!({
            "op": "updateWorkflowConfig",
            "maxLifetime": "14d"
        })
        .to_string();
        let set_res: Value = serde_json::from_str(&apply_lisp_ui_edit_json_with_catalog(
            SAMPLE_LISP,
            &set_edit,
            None,
            None,
            &catalog,
        ))
        .unwrap();
        assert_eq!(set_res["success"], true, "{set_res}");
        let set_src = set_res["source"].as_str().unwrap();
        assert!(set_src.contains(":max-lifetime \"14d\""), "{set_src}");
        assert_eq!(set_res["flowGraph"]["config"]["maxLifetime"], "14d");

        let clear_edit = json!({
            "op": "updateWorkflowConfig",
            "maxLifetime": null
        })
        .to_string();
        let clear_res: Value = serde_json::from_str(&apply_lisp_ui_edit_json_with_catalog(
            set_src,
            &clear_edit,
            None,
            None,
            &catalog,
        ))
        .unwrap();
        assert_eq!(clear_res["success"], true, "{clear_res}");
        let clear_src = clear_res["source"].as_str().unwrap();
        assert!(!clear_src.contains(":max-lifetime"), "{clear_src}");
        assert!(
            clear_res["flowGraph"]["config"]
                .get("maxLifetime")
                .is_none()
                || clear_res["flowGraph"]["config"]["maxLifetime"].is_null(),
            "{clear_res}"
        );

        let bad_edit = json!({
            "op": "updateWorkflowConfig",
            "maxLifetime": "soon"
        })
        .to_string();
        let bad_res: Value = serde_json::from_str(&apply_lisp_ui_edit_json_with_catalog(
            SAMPLE_LISP,
            &bad_edit,
            None,
            None,
            &catalog,
        ))
        .unwrap();
        assert_eq!(bad_res["success"], false, "{bad_res}");
        assert_eq!(bad_res["diagnostic"]["code"], "L023", "{bad_res}");
    }
}

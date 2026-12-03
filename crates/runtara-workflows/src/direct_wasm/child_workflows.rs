// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The child workflows of a workflow: what an artifact's metadata records of
//! each, and the closure a workflow needs, found from its source.
//!
//! A child workflow is compiled into its parent's module, so the children a
//! compile is given must be those the source runs.

use std::collections::{BTreeSet, HashMap};

use runtara_dsl::lisp_steps::WORKFLOW_NAMESPACE_PREFIX;
use runtara_dsl::lisp_steps::kernel::{Await, Control, Effect, KExpr, expand};
use runtara_dsl::lisp_steps::model::{LispAiTool, LispChildVersion};
use runtara_lisp::ast::LispWorkflow;
use serde_json::{Map, Value};

/// One preloaded child workflow captured in direct artifact metadata.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DirectChildWorkflowDependencyMetadata {
    /// `EmbedWorkflow` step id that references this child.
    pub step_id: String,
    /// Referenced child workflow id.
    pub workflow_id: String,
    /// Version requested by the parent DSL, such as `latest` or `2`.
    pub version_requested: String,
    /// Version resolved by the caller before compilation.
    pub version_resolved: i32,
    /// SHA-256 checksum of the child's source.
    pub source_checksum: String,
}

/// One preloaded child Lisp workflow supplied for static `EmbedWorkflow` inlining.
#[derive(Debug, Clone)]
pub struct DirectLispChildWorkflowInput {
    /// Referenced child workflow id (matching `workflow.<id>` require).
    pub workflow_id: String,
    /// Optional specific call-site step id this entry is pinned to.
    pub step_id: Option<String>,
    /// Requested version string (`"latest"` or positive integer string).
    pub version_requested: String,
    /// Resolved version number.
    pub version_resolved: i32,
    /// Parsed child workflow AST.
    pub workflow: LispWorkflow,
}

/// Extract default variable values (`{name: value}`) directly from a [`LispWorkflow`].
pub fn default_lisp_variables(wf: &LispWorkflow) -> Value {
    let mut map = Map::new();
    for (k, v) in &wf.variables {
        map.insert(k.clone(), v.value.clone());
    }
    Value::Object(map)
}

/// Recursively resolve child Lisp workflows required by `root_wf` from `provided_by_id`.
pub fn resolve_lisp_child_workflows(
    root_wf: &LispWorkflow,
    provided_by_id: &HashMap<String, LispWorkflow>,
) -> Result<Vec<DirectLispChildWorkflowInput>, String> {
    let mut out = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut stack: Vec<String> = Vec::new();
    collect_required_children(root_wf, provided_by_id, &mut seen, &mut stack, &mut out)?;
    Ok(out)
}

fn collect_required_children(
    wf: &LispWorkflow,
    provided_by_id: &HashMap<String, LispWorkflow>,
    seen: &mut BTreeSet<String>,
    stack: &mut Vec<String>,
    out: &mut Vec<DirectLispChildWorkflowInput>,
) -> Result<(), String> {
    let mut refs: Vec<(String, LispChildVersion)> = Vec::new();
    for req in &wf.requires {
        // A required workflow is a child whether or not it is called.
        if let Some(child) = req.namespace.strip_prefix(WORKFLOW_NAMESPACE_PREFIX) {
            refs.push((child.to_string(), LispChildVersion::Latest));
        }
    }
    collect_embed_refs_in_expr(&expand(&wf.body).node, &mut refs);
    for (child_id, version) in refs {
        if stack.contains(&child_id) {
            return Err(format!(
                "circular child workflow dependency involving `{child_id}`"
            ));
        }
        if !seen.insert(child_id.clone()) {
            continue;
        }
        let child_wf = provided_by_id
            .get(&child_id)
            .ok_or_else(|| format!("missing child Lisp workflow `{child_id}`"))?;
        let (version_requested, version_resolved) = match version {
            LispChildVersion::Latest => ("latest".to_string(), 1),
            LispChildVersion::Specific(v) => (v.get().to_string(), v.get() as i32),
        };
        stack.push(child_id.clone());
        collect_required_children(child_wf, provided_by_id, seen, stack, out)?;
        stack.pop();
        out.push(DirectLispChildWorkflowInput {
            workflow_id: child_id,
            step_id: None,
            version_requested,
            version_resolved,
            workflow: child_wf.clone(),
        });
    }
    Ok(())
}

fn collect_embed_refs_in_expr(expr: &KExpr, out: &mut Vec<(String, LispChildVersion)>) {
    match expr {
        KExpr::Effect(Effect::EmbedWorkflow(e)) => {
            out.push((e.child_workflow_id.clone(), e.child_version));
            for v in e.input.values() {
                collect_embed_refs_in_expr(&v.node, out);
            }
        }
        KExpr::Effect(Effect::AiAgent(a)) => {
            for tool in a.tools.values() {
                if let LispAiTool::EmbedWorkflow {
                    child_workflow_id,
                    child_version,
                    ..
                } = tool
                {
                    out.push((child_workflow_id.clone(), *child_version));
                }
            }
        }
        KExpr::Let { bindings, body } => {
            for b in bindings {
                collect_embed_refs_in_expr(&b.value.node, out);
            }
            collect_embed_refs_in_expr(&body.node, out);
        }
        KExpr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_embed_refs_in_expr(&cond.node, out);
            collect_embed_refs_in_expr(&then_branch.node, out);
            if let Some(el) = else_branch {
                collect_embed_refs_in_expr(&el.node, out);
            }
        }
        KExpr::Control(Control::Parallel(branches)) => {
            for b in branches {
                collect_embed_refs_in_expr(&b.value.node, out);
            }
        }
        KExpr::Control(Control::Try { body, handler, .. }) => {
            collect_embed_refs_in_expr(&body.node, out);
            collect_embed_refs_in_expr(&handler.node, out);
        }
        KExpr::Control(Control::Split(s)) => collect_embed_refs_in_expr(&s.body.node, out),
        KExpr::Control(Control::While(w)) => collect_embed_refs_in_expr(&w.body.node, out),
        KExpr::Await(Await::WaitForSignal(w)) => {
            if let Some(ow) = &w.on_wait {
                collect_embed_refs_in_expr(&ow.body.node, out);
            }
        }
        _ => {}
    }
}

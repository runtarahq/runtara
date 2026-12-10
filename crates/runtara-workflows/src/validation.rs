// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runtara Lisp workflow closure validation.
//!
//! Validates a root Runtara Lisp workflow and every embedded child workflow in
//! its static closure (syntax, static Lisp diagnostics against the agent
//! catalog, missing child references, and cross-workflow dependency cycles).

use std::collections::{HashMap, HashSet};

// ============================================================================
// Validation Result Types
// ============================================================================

/// Result of workflow validation containing errors and warnings.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ValidationResult {
    /// Hard errors that prevent compilation.
    pub errors: Vec<ValidationError>,
    /// Soft warnings that don't prevent compilation but indicate potential issues.
    pub warnings: Vec<ValidationWarning>,
}

impl ValidationResult {
    /// Returns true if there are no errors (warnings are allowed).
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }

    /// Returns true if there are any errors.
    pub fn has_errors(&self) -> bool {
        !self.errors.is_empty()
    }

    /// Returns true if there are any warnings.
    pub fn has_warnings(&self) -> bool {
        !self.warnings.is_empty()
    }

    /// Merge another validation result into this one.
    pub fn merge(&mut self, other: ValidationResult) {
        self.errors.extend(other.errors);
        self.warnings.extend(other.warnings);
    }
}

// ============================================================================
// Validation Errors & Warnings
// ============================================================================

/// A diagnostic of the Lisp checker, with its position in the source it was
/// found in (the root's, or an embedded child's).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LispIssue {
    /// The checker's code (`L…`).
    pub code: String,
    /// What is wrong.
    pub message: String,
    /// How to fix it, when the checker knows.
    pub hint: Option<String>,
    /// 1-based line where the construct starts.
    pub line: usize,
    /// 1-based column (in characters) where the construct starts.
    pub col: usize,
    /// 1-based line where the construct ends.
    pub end_line: usize,
    /// 1-based column where the construct ends (exclusive).
    pub end_col: usize,
    /// The runtime step id of the step the construct is in, when it is in one.
    pub step_id: Option<String>,
}

impl LispIssue {
    /// Convert a Lisp [`Diagnostic`](runtara_lisp::Diagnostic) against the
    /// source it was found in. `nodes` (the workflow's projected flow nodes)
    /// give the step the diagnostic is in; pass none for a parse error.
    pub fn from_diagnostic(
        source: &str,
        diag: &runtara_lisp::Diagnostic,
        nodes: &[runtara_dsl::lisp_steps::flow_projection::FlowNode],
    ) -> Self {
        let view = runtara_lisp::LineIndex::new(source).span_view(diag.span);
        let step_id = runtara_dsl::lisp_steps::flow_projection::find_node_at_span(
            nodes,
            diag.span.start,
            diag.span.end,
        )
        .and_then(|n| n.runtime_step_id.clone());
        Self {
            code: diag.code.clone(),
            message: diag.message.clone(),
            hint: diag.hint.clone(),
            line: view.start_line,
            col: view.start_col,
            end_line: view.end_line,
            end_col: view.end_col,
            step_id,
        }
    }
}

impl std::fmt::Display for LispIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "[{}] {}:{}: {}",
            self.code, self.line, self.col, self.message
        )?;
        if let Some(hint) = &self.hint {
            write!(f, " (hint: {hint})")?;
        }
        Ok(())
    }
}

/// Errors that can occur during workflow validation.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[allow(missing_docs)]
pub enum ValidationError {
    /// A diagnostic of the Lisp checker, with its source position.
    Lisp(LispIssue),
    /// A closure or sandbox validation error outside the Lisp checker itself
    /// (missing embedded child workflow, dependency cycle, or sandbox refusal).
    UnsupportedGraphShape {
        step_id: Option<String>,
        feature: String,
        reason: String,
    },
}

impl ValidationError {
    /// Stable machine-readable code — the `[EXXX]` / `[LXXX]` prefix of the
    /// [`Display`](std::fmt::Display) message.
    pub fn code(&self) -> &str {
        match self {
            Self::Lisp(issue) => &issue.code,
            Self::UnsupportedGraphShape { .. } => "E138",
        }
    }
}

impl std::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ValidationError::Lisp(issue) => issue.fmt(f),
            ValidationError::UnsupportedGraphShape {
                step_id,
                feature,
                reason,
            } => match step_id {
                Some(step_id) => write!(
                    f,
                    "[E138] Step '{}' uses a graph shape the compiler cannot build ({}): {}",
                    step_id, feature, reason
                ),
                None => write!(
                    f,
                    "[E138] The workflow uses a graph shape the compiler cannot build ({}): {}",
                    feature, reason
                ),
            },
        }
    }
}

impl std::error::Error for ValidationError {}

/// Warnings that can occur during workflow validation.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[allow(missing_docs)]
pub enum ValidationWarning {
    /// A warning diagnostic of the Lisp checker, with its source position.
    Lisp(LispIssue),
}

impl ValidationWarning {
    /// Stable machine-readable code — the `[WXXX]` / `[LXXX]` prefix of the
    /// [`Display`](std::fmt::Display) message.
    pub fn code(&self) -> &str {
        match self {
            Self::Lisp(issue) => &issue.code,
        }
    }
}

impl std::fmt::Display for ValidationWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ValidationWarning::Lisp(issue) => issue.fmt(f),
        }
    }
}

// ============================================================================
// Lisp Closure Validation
// ============================================================================

/// One resolved Lisp child workflow in a validation closure.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LispClosureChild {
    /// The child's workflow id.
    pub workflow_id: String,
    /// The resolved version of the child workflow.
    pub version: i32,
    /// The child workflow's Lisp source.
    pub lisp_source: String,
}

/// Lisp workflow closure payload carried by [`ClosureValidationRequest`].
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LispClosureValidationInput {
    /// The root workflow's Lisp source.
    pub root_source: String,
    /// Every (grand)child Lisp workflow the closure embeds.
    #[serde(default)]
    pub children: Vec<LispClosureChild>,
}

/// A Lisp workflow closure to validate elsewhere (a sandboxed validator), as
/// [`validate_lisp_workflow_closure`] takes it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ClosureValidationRequest {
    /// The root workflow's id.
    pub root_workflow_id: String,
    /// The agent catalog the closure is validated against.
    pub catalog: runtara_dsl::agent_meta::AgentCatalog,
    /// The root and child Runtara Lisp sources to validate.
    pub lisp: LispClosureValidationInput,
}

/// Validate a [`ClosureValidationRequest`].
pub fn validate_closure_request(request: &ClosureValidationRequest) -> ClosureValidationReport {
    validate_lisp_workflow_closure(
        &request.root_workflow_id,
        &request.lisp.root_source,
        &request.catalog,
        &request.lisp.children,
    )
}

/// Validate a Lisp workflow and its static embedded child closure (syntax,
/// static Lisp diagnostics against `catalog`, missing child references, and
/// cross-workflow dependency cycles).
pub fn validate_lisp_workflow_closure(
    root_workflow_id: &str,
    root_source: &str,
    catalog: &runtara_dsl::agent_meta::AgentCatalog,
    children: &[LispClosureChild],
) -> ClosureValidationReport {
    use runtara_dsl::lisp_steps::parse_workflow;
    use runtara_lisp::DiagnosticSeverity;

    let validate_lisp =
        |wf: &runtara_lisp::ast::LispWorkflow| crate::lisp_check::check_lisp_workflow(wf, catalog);

    let mut report = ClosureValidationReport::default();

    let push_lisp_diags = |target: &mut ValidationResult,
                           source: &str,
                           wf: Option<&runtara_lisp::ast::LispWorkflow>,
                           diags: Vec<runtara_lisp::Diagnostic>| {
        let nodes = match wf {
            Some(wf) if !diags.is_empty() => {
                runtara_dsl::lisp_steps::flow_projection::project_flow_graph_with_options(
                    wf,
                    Some(source),
                    None,
                    &runtara_dsl::lisp_steps::flow_projection::FlowProjectionOptions::default(),
                )
                .nodes
            }
            _ => Vec::new(),
        };
        for d in diags {
            let issue = LispIssue::from_diagnostic(source, &d, &nodes);
            match d.severity {
                DiagnosticSeverity::Error => target.errors.push(ValidationError::Lisp(issue)),
                DiagnosticSeverity::Warning => target.warnings.push(ValidationWarning::Lisp(issue)),
            }
        }
    };

    let root_wf = match parse_workflow(root_source) {
        Ok(wf) => wf,
        Err(diag) => {
            push_lisp_diags(&mut report.root, root_source, None, vec![diag]);
            return report;
        }
    };
    push_lisp_diags(
        &mut report.root,
        root_source,
        Some(&root_wf),
        validate_lisp(&root_wf),
    );

    // Index and parse each unique `(workflow_id, version)` child.
    let mut parsed_children: HashMap<String, (i32, runtara_lisp::ast::LispWorkflow)> =
        HashMap::new();
    let mut seen_versions: HashSet<(String, i32)> = HashSet::new();
    for child in children {
        if !seen_versions.insert((child.workflow_id.clone(), child.version)) {
            continue;
        }
        let mut child_res = ValidationResult::default();
        match parse_workflow(&child.lisp_source) {
            Ok(cwf) => {
                push_lisp_diags(
                    &mut child_res,
                    &child.lisp_source,
                    Some(&cwf),
                    validate_lisp(&cwf),
                );
                parsed_children.insert(child.workflow_id.clone(), (child.version, cwf));
            }
            Err(diag) => {
                push_lisp_diags(&mut child_res, &child.lisp_source, None, vec![diag]);
            }
        }
        report.children.push(ChildValidationReport {
            workflow_id: child.workflow_id.clone(),
            version: child.version,
            result: child_res,
        });
    }

    // Check missing child references and cross-workflow dependency cycles.
    let mut dep_graph = crate::dependency_analysis::DependencyGraph::new();
    let root_ref = crate::dependency_analysis::WorkflowReference {
        workflow_id: root_workflow_id.to_string(),
        version: 0,
    };
    for embed in runtara_dsl::lisp_steps::summary::collect_embed_steps(&root_wf) {
        if let Some((ver, _)) = parsed_children.get(&embed.child_workflow_id) {
            dep_graph.add_edge(
                root_ref.clone(),
                crate::dependency_analysis::WorkflowReference {
                    workflow_id: embed.child_workflow_id.clone(),
                    version: *ver,
                },
            );
        } else {
            report
                .root
                .errors
                .push(ValidationError::UnsupportedGraphShape {
                    step_id: Some(embed.step_id),
                    feature: "E124".to_string(),
                    reason: format!(
                        "embedded child workflow '{}' was not found",
                        embed.child_workflow_id
                    ),
                });
        }
    }
    for (cid, (ver, cwf)) in &parsed_children {
        let cref = crate::dependency_analysis::WorkflowReference {
            workflow_id: cid.clone(),
            version: *ver,
        };
        for embed in runtara_dsl::lisp_steps::summary::collect_embed_steps(cwf) {
            if let Some((gc_ver, _)) = parsed_children.get(&embed.child_workflow_id) {
                dep_graph.add_edge(
                    cref.clone(),
                    crate::dependency_analysis::WorkflowReference {
                        workflow_id: embed.child_workflow_id.clone(),
                        version: *gc_ver,
                    },
                );
            } else if let Some(entry) = report
                .children
                .iter_mut()
                .find(|c| c.workflow_id == *cid && c.version == *ver)
            {
                entry
                    .result
                    .errors
                    .push(ValidationError::UnsupportedGraphShape {
                        step_id: Some(embed.step_id),
                        feature: "E124".to_string(),
                        reason: format!(
                            "embedded child workflow '{}' was not found",
                            embed.child_workflow_id
                        ),
                    });
            }
        }
    }
    if let Err(cycle) = dep_graph.detect_cycles(&root_ref) {
        report
            .root
            .errors
            .push(ValidationError::UnsupportedGraphShape {
                step_id: None,
                feature: "E090".to_string(),
                reason: crate::dependency_analysis::DependencyGraph::format_cycle_error(&cycle),
            });
    }

    report
}

/// Validation results for one child workflow in a closure.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ChildValidationReport {
    /// The child's workflow id.
    pub workflow_id: String,
    /// The validated version.
    pub version: i32,
    /// The child's own validation result.
    pub result: ValidationResult,
}

/// Attributed validation results for a workflow and its full static
/// child-workflow closure: the root workflow plus every (grand)child.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ClosureValidationReport {
    /// Results for the root workflow (including missing-child references and
    /// cross-workflow cycles).
    pub root: ValidationResult,
    /// Results per unique `(workflow_id, version)` child in the closure.
    pub children: Vec<ChildValidationReport>,
}

impl ClosureValidationReport {
    /// True when no workflow in the closure has errors (warnings are allowed).
    pub fn is_ok(&self) -> bool {
        self.root.is_ok() && self.children.iter().all(|c| c.result.is_ok())
    }

    /// Total error count across the closure.
    pub fn error_count(&self) -> usize {
        self.root.errors.len()
            + self
                .children
                .iter()
                .map(|c| c.result.errors.len())
                .sum::<usize>()
    }

    /// Every error in the closure with its origin; `None` means the root
    /// workflow, `Some((workflow_id, version))` a child.
    pub fn errors(&self) -> impl Iterator<Item = (Option<(&str, i32)>, &ValidationError)> {
        self.root
            .errors
            .iter()
            .map(|e| (None, e))
            .chain(self.children.iter().flat_map(|c| {
                c.result
                    .errors
                    .iter()
                    .map(move |e| (Some((c.workflow_id.as_str(), c.version)), e))
            }))
    }

    /// Every warning in the closure with its origin; `None` means the root
    /// workflow, `Some((workflow_id, version))` a child.
    pub fn warnings(&self) -> impl Iterator<Item = (Option<(&str, i32)>, &ValidationWarning)> {
        self.root
            .warnings
            .iter()
            .map(|w| (None, w))
            .chain(self.children.iter().flat_map(|c| {
                c.result
                    .warnings
                    .iter()
                    .map(move |w| (Some((c.workflow_id.as_str(), c.version)), w))
            }))
    }
}

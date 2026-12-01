// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Checks a workflow written in Runtara Lisp before it is compiled.
//!
//! Three things are checked, by whoever knows them:
//!
//! - **the language's rules**, by the language's own analysis
//!   (`runtara_lisp_analysis`), against the effects Runtara declares: every
//!   capability of every agent in the catalog, and the engine's own;
//! - **Runtara's settings** in the workflow's header
//!   (`runtara_dsl::lisp_steps::settings`);
//! - **Runtara's steps**: that each call is one Runtara can make a step of,
//!   with options it knows (`runtara_dsl::lisp_steps::read`).

use runtara_dsl::agent_meta::AgentCatalog;
use runtara_dsl::lisp_steps::kernel::{expand, invalid_steps};
use runtara_dsl::lisp_steps::settings::read_settings;
use runtara_dsl::lisp_steps::{CORE_NAMESPACE, WORKFLOW_NAMESPACE_PREFIX};
use runtara_lisp::ast::{EffectCallExpr, LispWorkflow};
use runtara_lisp::{Diagnostic, DiagnosticSeverity};
use runtara_lisp_analysis::validate::{ValidationOptions, validate_workflow_with};

use crate::lisp_declarations::{declare_child_workflow, effect_declarations};

/// A call the language's analysis does not check against a declaration:
/// Runtara reads it itself. A child workflow has no declaration; the engine's
/// own steps and an agent call take options (and, for a wait, functions) that
/// are Runtara's to read.
fn read_by_runtara(call: &EffectCallExpr) -> bool {
    call.namespace == CORE_NAMESPACE || call.namespace.starts_with(WORKFLOW_NAMESPACE_PREFIX)
}

/// Everything wrong with `workflow`, and everything worth a warning.
pub fn check_lisp_workflow(workflow: &LispWorkflow, catalog: &AgentCatalog) -> Vec<Diagnostic> {
    check_lisp_workflow_against(workflow, Some(catalog))
}

/// [`check_lisp_workflow`], where the agents may not be known: with no
/// catalog, a call of an agent is not checked against one.
pub fn check_lisp_workflow_against(
    workflow: &LispWorkflow,
    catalog: Option<&AgentCatalog>,
) -> Vec<Diagnostic> {
    let declarations = catalog.map(|catalog| {
        let mut declarations = effect_declarations(catalog, false);
        for require in &workflow.requires {
            if require.namespace.starts_with(WORKFLOW_NAMESPACE_PREFIX) {
                declare_child_workflow(&mut declarations, &require.namespace);
            }
        }
        declarations
    });
    let mut found = validate_workflow_with(
        workflow,
        &ValidationOptions {
            effects: declarations.as_ref(),
            runtime_variables: runtara_dsl::RUNTIME_VARIABLE_NAMES,
            forms: Some(&read_by_runtara),
        },
    );
    if let Err(refusal) = read_settings(workflow) {
        found.push(refusal);
    }
    let mut invalid = Vec::new();
    invalid_steps(&expand(&workflow.body), &mut invalid);
    found.extend(
        invalid
            .into_iter()
            .map(|(why, at)| Diagnostic::error("L021", why, at)),
    );
    found
}

/// The errors among [`check_lisp_workflow`]'s findings, as text.
pub fn lisp_workflow_errors(workflow: &LispWorkflow, catalog: &AgentCatalog) -> Vec<String> {
    check_lisp_workflow(workflow, catalog)
        .iter()
        .filter(|found| found.severity == DiagnosticSeverity::Error)
        .map(ToString::to_string)
        .collect()
}

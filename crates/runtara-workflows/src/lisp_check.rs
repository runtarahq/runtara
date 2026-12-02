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
use runtara_dsl::lisp_steps::kernel::{Await, Effect, KExpr, expand, invalid_steps};
use runtara_dsl::lisp_steps::settings::read_settings;
use runtara_dsl::lisp_steps::summary::each_spanned_node;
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
    found.extend(steps_against_settings(workflow));
    let mut invalid = Vec::new();
    invalid_steps(&expand(&workflow.body), &mut invalid);
    found.extend(
        invalid
            .into_iter()
            .map(|(why, at)| Diagnostic::error("L021", why, at)),
    );
    found
}

/// What a step needs of the workflow's settings: state that the `:state`
/// schema declares, and a durable workflow under a delay. A header whose
/// settings cannot be read is reported by its own refusal, and nothing is
/// checked against it.
fn steps_against_settings(workflow: &LispWorkflow) -> Vec<Diagnostic> {
    let Ok(settings) = read_settings(workflow) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let body = expand(&workflow.body);
    each_spanned_node(&body, None, &mut |node, _| match &node.node {
        KExpr::Effect(Effect::SetState(set)) => {
            if settings.state.is_empty() {
                found.push(Diagnostic::error(
                    "E134",
                    "`set-state` used in a workflow without a `:state` schema",
                    node.span,
                ));
                return;
            }
            for (field, value) in &set.values {
                if !settings.state.contains_key(field) {
                    found.push(Diagnostic::error(
                        "E135",
                        format!("state field `{field}` is not declared in `:state`"),
                        value.span,
                    ));
                }
            }
        }
        KExpr::Effect(Effect::GetState(_)) if settings.state.is_empty() => {
            found.push(Diagnostic::error(
                "E134",
                "`get-state` used in a workflow without a `:state` schema",
                node.span,
            ));
        }
        KExpr::Await(Await::Delay(_)) if settings.durable == Some(false) => {
            found.push(Diagnostic::error(
                "E145",
                "`delay` requires a durable workflow",
                node.span,
            ));
        }
        _ => {}
    });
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

#[cfg(test)]
mod settings_tests {
    use super::*;

    fn codes(config: &str, body: &str) -> Vec<String> {
        let source = format!(
            "(ns demo (:require [runtara.core :as wf]))\n(def config {config})\n(defn run [data]\n  {body})"
        );
        let workflow = runtara_dsl::lisp_steps::parse_workflow(&source).unwrap();
        check_lisp_workflow_against(&workflow, None)
            .into_iter()
            .filter(|found| found.severity == DiagnosticSeverity::Error)
            .map(|found| found.code)
            .collect()
    }

    #[test]
    fn state_is_written_and_read_only_as_the_header_declares_it() {
        let declared = r#"{:name "x" :state {:stage {:type :string}}}"#;
        assert!(codes(declared, r#"(wf/set-state {:stage "a"})"#).is_empty());
        assert_eq!(codes(declared, r#"(wf/set-state {:other "a"})"#), ["E135"]);
        assert_eq!(
            codes(r#"{:name "x"}"#, r#"(wf/set-state {:stage "a"})"#),
            ["E134"]
        );
        assert_eq!(codes(r#"{:name "x"}"#, "(wf/get-state)"), ["E134"]);
    }

    #[test]
    fn a_delay_needs_a_durable_workflow() {
        assert!(codes(r#"{:name "x"}"#, "(wf/delay 1000)").is_empty());
        assert_eq!(
            codes(r#"{:name "x" :durable false}"#, "(wf/delay 1000)"),
            ["E145"]
        );
    }
}

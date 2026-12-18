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
//!   with options it knows (`runtara_dsl::lisp_steps::read`), and that it may
//!   stand where it does (`crate::lisp_step_rules`).

use runtara_dsl::agent_meta::AgentCatalog;
use runtara_dsl::lisp_steps::kernel::{Await, Effect, KExpr, expand_with_helpers, invalid_steps};
use runtara_dsl::lisp_steps::settings::read_settings;
use runtara_dsl::lisp_steps::summary::each_spanned_node;
use runtara_dsl::lisp_steps::{CORE_NAMESPACE, WORKFLOW_NAMESPACE_PREFIX};
use runtara_lisp::ast::{EffectCallExpr, LispWorkflow};
use runtara_lisp::{Diagnostic, DiagnosticSeverity};
use runtara_lisp_analysis::validate::{ValidationOptions, validate_expr, validate_workflow_with};

use crate::lisp_declarations::{declare_child_workflow, effect_declarations};
use crate::lisp_step_rules::steps_where_they_stand;

/// A call the language's analysis does not check against a declaration:
/// Runtara reads it itself. A child workflow has no declaration; the engine's
/// own steps and an agent call take options (and, for a wait, functions) that
/// are Runtara's to read.
fn read_by_runtara(call: &EffectCallExpr) -> Option<runtara_lisp_analysis::FormKind> {
    (call.namespace == CORE_NAMESPACE || call.namespace.starts_with(WORKFLOW_NAMESPACE_PREFIX))
        .then_some(runtara_lisp_analysis::FormKind::Replaces)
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
            runtime_variables: &[],
            forms: Some(&read_by_runtara),
        },
    );
    if let Err(refusal) = read_settings(workflow) {
        found.push(refusal);
    }
    // A clash of step IDs the language reports is reported once: Runtara's
    // own check of IDs across execution positions does not repeat it.
    let clashes: Vec<_> = found
        .iter()
        .filter(|diagnostic| diagnostic.code == "E152")
        .map(|diagnostic| diagnostic.span)
        .collect();
    found.extend(
        steps_against_settings(workflow, catalog)
            .into_iter()
            .filter(|diagnostic| diagnostic.code != "E152" || !clashes.contains(&diagnostic.span)),
    );
    let mut invalid = Vec::new();
    invalid_steps(
        &expand_with_helpers(&workflow.body, &workflow.helpers),
        &mut invalid,
    );
    found.extend(invalid);
    if catalog.is_some_and(AgentCatalog::is_partial) {
        found.retain(|diagnostic| !not_loaded_yet(diagnostic));
    }
    found
}

/// Validate a standalone Runtara Lisp expression in the scope of `workflow` at
/// construct `at` (e.g. a canvas node id) plus any `extra_locals`, using the
/// same effect declarations and form rules as [`check_lisp_workflow_against`].
pub fn check_lisp_expr_against(
    expr_source: &str,
    workflow: &LispWorkflow,
    at: Option<&str>,
    extra_locals: &[&str],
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
    let mut found = validate_expr(
        expr_source,
        workflow,
        at,
        extra_locals,
        &ValidationOptions {
            effects: declarations.as_ref(),
            runtime_variables: &[],
            forms: Some(&read_by_runtara),
        },
    );
    if catalog.is_some_and(AgentCatalog::is_partial) {
        found.retain(|diagnostic| !not_loaded_yet(diagnostic));
    }
    found
}

/// Against a partial catalog: whether `diagnostic` says an agent's namespace
/// or capability is not declared (E020, E021), which there means it is not
/// loaded yet rather than missing. One naming a namespace of the engine's
/// own, which is always declared whole, still stands.
fn not_loaded_yet(diagnostic: &Diagnostic) -> bool {
    if diagnostic.code != "E020" && diagnostic.code != "E021" {
        return false;
    }
    let Some(namespace) = diagnostic.message.split('`').nth(1) else {
        return false;
    };
    let engine_only = effect_declarations(&AgentCatalog::new(), false);
    !engine_only.has_namespace(namespace) && !namespace.starts_with(WORKFLOW_NAMESPACE_PREFIX)
}

/// What a step needs of the workflow's settings: state that the `:state`
/// schema declares, a durable workflow under a delay, and what it may do
/// where it stands. A header whose settings cannot be read is reported by its
/// own refusal, and nothing is checked against it.
fn steps_against_settings(
    workflow: &LispWorkflow,
    catalog: Option<&AgentCatalog>,
) -> Vec<Diagnostic> {
    let Ok(settings) = read_settings(workflow) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    // State starts empty and steps write it: what a form would read of a field
    // does nothing here.
    for (name, field) in &settings.state {
        let mut set = Vec::new();
        if field.required {
            set.push(":required");
        }
        if field.default.is_some() {
            set.push(":default");
        }
        if field.visible_when.is_some() {
            set.push(":visible-when");
        }
        if field.required_when.is_some() {
            set.push(":required-when");
        }
        if !set.is_empty() {
            found.push(
                Diagnostic::warning(
                    "W081",
                    format!(
                        "state field '{name}' sets {}, which has no effect: state starts empty and is written by steps",
                        set.join(", ")
                    ),
                    workflow.span,
                )
                .with_hint("remove the setting"),
            );
        }
    }
    let body = expand_with_helpers(&workflow.body, &workflow.helpers);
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
    found.extend(steps_where_they_stand(workflow, &settings, catalog));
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
    fn a_state_field_s_form_settings_draw_a_warning() {
        let warnings = |config: &str| -> Vec<String> {
            let source = format!(
                "(ns demo (:require [runtara.core :as wf]))\n(def config {config})\n(defn run [data]\n  1)"
            );
            let workflow = runtara_dsl::lisp_steps::parse_workflow(&source).unwrap();
            check_lisp_workflow_against(&workflow, None)
                .into_iter()
                .filter(|found| found.severity == DiagnosticSeverity::Warning)
                .map(|found| found.to_string())
                .collect()
        };
        assert!(warnings(r#"{:name "x" :state {:stage {:type :string}}}"#).is_empty());
        let found =
            warnings(r#"{:name "x" :state {:stage {:type :string :required true :default "a"}}}"#);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("[W081]")
                && found[0].contains("'stage'")
                && found[0].contains(":required, :default"),
            "{found:?}"
        );
    }

    /// There is no AI agent step: an AI agent is a workflow of its own
    /// (`docs/ai-agent-workflow.md`), and `wf/ai-agent` is a member of
    /// `runtara.core` like any other there is none of.
    #[test]
    fn the_ai_agent_is_no_step_of_the_engine_s() {
        let source = "(ns demo (:require [runtara.core :as wf]))\n(def config {:name \"x\"})\n\
                      (defn run [data]\n  (wf/ai-agent {:system \"s\" :user (:q data)}))";
        let workflow = runtara_dsl::lisp_steps::parse_workflow(source).unwrap();
        let errors: Vec<_> = check_lisp_workflow(&workflow, &AgentCatalog::new())
            .into_iter()
            .filter(|found| found.severity == DiagnosticSeverity::Error)
            .collect();
        assert!(
            errors.iter().any(|found| found.code == "L015"
                && found
                    .message
                    .contains("`wf/ai-agent` is not something a workflow can do")),
            "{errors:?}"
        );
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

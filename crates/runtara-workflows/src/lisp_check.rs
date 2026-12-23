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
use runtara_lisp_analysis::{ScopeInfo, scope_at};

use crate::lisp_declarations::{declare_child_workflow, effect_declarations};
use crate::lisp_step_rules::steps_where_they_stand;

/// Step metadata options Runtara consumes on agent calls (so writing them inside the input map
/// instead of prefix `^{...}` metadata is caught as `E027`).
const AGENT_STEP_OPTIONS: &[&str] = &[
    "max-retries",
    "retry-delay-ms",
    "connection",
    "timeout-ms",
    "durable",
];

/// How Runtara handles each call namespace during static analysis:
/// - `runtara.core` and `workflow.*` are read and validated by Runtara's own step rules;
/// - every other namespace is an agent call wrapped by Runtara's retry/connection options
///   (`FormKind::Wraps`), so its input/output schemas and misplaced metadata options are
///   checked strictly against the catalog declaration.
fn read_by_runtara(call: &EffectCallExpr) -> Option<runtara_lisp_analysis::FormKind> {
    if call.namespace == CORE_NAMESPACE || call.namespace.starts_with(WORKFLOW_NAMESPACE_PREFIX) {
        Some(runtara_lisp_analysis::FormKind::Replaces)
    } else {
        Some(runtara_lisp_analysis::FormKind::Wraps {
            consumed_options: AGENT_STEP_OPTIONS,
        })
    }
}

/// Everything wrong with `workflow`, and everything worth a warning.
pub fn check_lisp_workflow(workflow: &LispWorkflow, catalog: &AgentCatalog) -> Vec<Diagnostic> {
    check_lisp_workflow_against(workflow, Some(catalog))
}

/// [`check_lisp_workflow`], also enabling opt-in Event-Horizon & snapshot advisory lints
/// (`W084`, `W099`, `W101`–`W107`).
pub fn check_lisp_workflow_with_horizon(
    workflow: &LispWorkflow,
    catalog: Option<&AgentCatalog>,
) -> Vec<Diagnostic> {
    check_lisp_workflow_impl(workflow, catalog, true)
}

/// [`check_lisp_workflow`], where the agents may not be known: with no
/// catalog, a call of an agent is not checked against one.
pub fn check_lisp_workflow_against(
    workflow: &LispWorkflow,
    catalog: Option<&AgentCatalog>,
) -> Vec<Diagnostic> {
    check_lisp_workflow_impl(workflow, catalog, false)
}

fn check_lisp_workflow_impl(
    workflow: &LispWorkflow,
    catalog: Option<&AgentCatalog>,
    horizon_lints: bool,
) -> Vec<Diagnostic> {
    let declarations = catalog.map(|catalog| {
        let mut declarations = effect_declarations(catalog, true);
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
            horizon_lints,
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
            horizon_lints: false,
        },
    );
    if catalog.is_some_and(AgentCatalog::is_partial) {
        found.retain(|diagnostic| !not_loaded_yet(diagnostic));
    }
    found
}

/// Query the typed lexical scope (in-scope bindings with inferred [`runtara_lisp::EffectType`]
/// schemas, origins, workflow `:variables`, and loop/purity context) at `at` (a node id such as
/// a step id or `if-1`).
pub fn scope_at_lisp_node(
    workflow: &LispWorkflow,
    at: Option<&str>,
    catalog: Option<&AgentCatalog>,
) -> ScopeInfo {
    let declarations = catalog.map(|catalog| {
        let mut declarations = effect_declarations(catalog, false);
        for require in &workflow.requires {
            if require.namespace.starts_with(WORKFLOW_NAMESPACE_PREFIX) {
                declare_child_workflow(&mut declarations, &require.namespace);
            }
        }
        declarations
    });
    scope_at(
        workflow,
        at,
        &ValidationOptions {
            effects: declarations.as_ref(),
            runtime_variables: &[],
            forms: Some(&read_by_runtara),
            horizon_lints: false,
        },
    )
}

/// Lower a workflow through Runtara's forms and inspect its exact post-`sm` Event-Horizon &
/// snapshot plan (waves, suspension points, elided `Each` buffers, auto-narrowed slots, and
/// exact horizon diagnostics) without linking a Wasm runtime module.
#[cfg(feature = "analysis-ir")]
pub fn inspect_lisp_horizon_plan(
    source: &str,
    catalog: &AgentCatalog,
    children: &std::collections::HashMap<String, String>,
) -> Result<runtara_compiler::horizon::HorizonPlan, runtara_compiler::workflow::CompileError> {
    let mut declarations = effect_declarations(catalog, true);
    if let Ok(wf) = runtara_lisp::parse_workflow(source) {
        for require in &wf.requires {
            if require.namespace.starts_with(WORKFLOW_NAMESPACE_PREFIX) {
                declare_child_workflow(&mut declarations, &require.namespace);
            }
        }
    }
    let forms = crate::lisp_forms::RuntaraForms {
        catalog,
        effects: &declarations,
        children,
    };
    runtara_compiler::horizon::inspect_horizon_plan(source, &declarations, &forms)
}

/// Statically diff two workflow sources (`v1_source -> v2_source`) through Runtara's forms to
/// classify upgrade compatibility (`FastRestore`, `SafeReplay`, `NeedsAttention`, `Incompatible`)
/// against durability key templates, provenance, `OrderTables`, and `Description::build`.
#[cfg(feature = "analysis-ir")]
pub fn diff_lisp_workflows(
    v1_source: &str,
    v2_source: &str,
    catalog: &AgentCatalog,
    children: &std::collections::HashMap<String, String>,
) -> Result<runtara_compiler::upgrade::UpgradeReport, runtara_compiler::workflow::CompileError> {
    let mut declarations = effect_declarations(catalog, true);
    for src in [v1_source, v2_source] {
        if let Ok(wf) = runtara_lisp::parse_workflow(src) {
            for require in &wf.requires {
                if require.namespace.starts_with(WORKFLOW_NAMESPACE_PREFIX) {
                    declare_child_workflow(&mut declarations, &require.namespace);
                }
            }
        }
    }
    let forms = crate::lisp_forms::RuntaraForms {
        catalog,
        effects: &declarations,
        children,
    };
    runtara_compiler::upgrade::diff_workflows(v1_source, v2_source, &declarations, &forms)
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

    #[test]
    fn strict_agent_schemas_scope_at_horizon_plan_and_upgrade_diff_work_end_to_end() {
        use runtara_dsl::agent_meta::{
            AgentInfo, CapabilityField, CapabilityInfo, FieldTypeInfo, OutputField,
        };

        let catalog = AgentCatalog::from_agents(vec![AgentInfo {
            id: "http".to_string(),
            name: "HTTP".to_string(),
            description: String::new(),
            has_side_effects: true,
            supports_connections: false,
            integration_ids: Vec::new(),
            capabilities: vec![CapabilityInfo {
                id: "request".to_string(),
                name: "Request".to_string(),
                display_name: None,
                description: None,
                summary: None,
                input_type: "object".to_string(),
                inputs: vec![
                    CapabilityField {
                        name: "url".to_string(),
                        display_name: None,
                        description: None,
                        summary: None,
                        type_name: "string".to_string(),
                        format: None,
                        items: None,
                        required: true,
                        default_value: None,
                        example: None,
                        enum_values: None,
                        schema: None,
                    },
                    CapabilityField {
                        name: "method".to_string(),
                        display_name: None,
                        description: None,
                        summary: None,
                        type_name: "string".to_string(),
                        format: None,
                        items: None,
                        required: false,
                        default_value: None,
                        example: None,
                        enum_values: Some(vec!["GET".to_string(), "POST".to_string()]),
                        schema: None,
                    },
                ],
                output: FieldTypeInfo {
                    type_name: "object".to_string(),
                    format: None,
                    display_name: None,
                    description: None,
                    fields: Some(Box::new(vec![
                        OutputField {
                            name: "status_code".to_string(),
                            display_name: None,
                            description: None,
                            type_name: "integer".to_string(),
                            format: None,
                            example: None,
                            nullable: false,
                            items: None,
                            fields: None,
                            type_ref: None,
                        },
                        OutputField {
                            name: "headers".to_string(),
                            display_name: None,
                            description: None,
                            type_name: "object".to_string(),
                            format: None,
                            example: None,
                            nullable: false,
                            items: None,
                            fields: None,
                            type_ref: None,
                        },
                        OutputField {
                            name: "body".to_string(),
                            display_name: None,
                            description: None,
                            type_name: "any".to_string(),
                            format: None,
                            example: None,
                            nullable: false,
                            items: None,
                            fields: None,
                            type_ref: None,
                        },
                    ])),
                    items: None,
                    nullable: false,
                    type_ref: None,
                    definitions: None,
                },
                has_side_effects: true,
                is_idempotent: false,
                rate_limited: false,
                suspends: false,
                known_errors: Vec::new(),
                tags: Vec::new(),
                workflow_run: None,
            }],
        }]);

        // 1. Typo on output field (`:status` -> `status_code`), misplaced `:max-retries`,
        //    and enum typo (`"GOT"` -> `"GET"`) are all caught as strict Errors!
        let bad = r#"(ns demo (:require [http :as http]))
(def config {:name "Demo"})
(defn run [data]
  (let [resp (http/request {:url "https://example.com" :method "GOT" :max-retries 2})]
    {:code (:status resp) :hdr (:x-req (:headers resp)) :b (:anything (:body resp))}))"#;
        let wf_bad = runtara_dsl::lisp_steps::parse_workflow(bad).unwrap();
        let diags = check_lisp_workflow(&wf_bad, &catalog);
        let err_codes: Vec<&str> = diags
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .map(|d| d.code.as_str())
            .collect();
        assert!(err_codes.contains(&"E027"), "{diags:#?}");
        assert!(err_codes.contains(&"E028"), "{diags:#?}");
        assert!(err_codes.contains(&"E031"), "{diags:#?}");

        // 2. Clean workflow validates with zero errors and exposes typed `scope_at`.
        let v1 = r#"(ns demo (:require [http :as http]))
(def config {:name "Demo"})
(defn run [data]
  (let [resp (http/request {:url "https://example.com" :method "GET"})
        _    ^{:id "second"} (http/request {:url "https://example.com/2" :method "POST"})]
    (if (= (:status_code resp) 200)
      {:ok true :body (:body resp)}
      {:ok false})))"#;
        let wf1 = runtara_dsl::lisp_steps::parse_workflow(v1).unwrap();
        assert!(check_lisp_workflow(&wf1, &catalog).is_empty());

        let scope = scope_at_lisp_node(&wf1, Some("if-1"), Some(&catalog));
        assert!(scope.found);
        let resp_b = scope.bindings.iter().find(|b| b.name == "resp").unwrap();
        assert!(
            resp_b
                .value_type
                .fields
                .as_ref()
                .is_some_and(|fs| fs.contains_key("status_code"))
        );

        // 3. HorizonPlan & static upgrade compatibility diff.
        #[cfg(feature = "compiler")]
        {
            let children = std::collections::HashMap::new();
            let plan = inspect_lisp_horizon_plan(v1, &catalog, &children).unwrap();
            assert!(!plan.branches.is_empty());

            let v2 = v1.replace(":ok true", ":ok true :v 2");
            let report = diff_lisp_workflows(v1, &v2, &catalog, &children).unwrap();
            assert_eq!(
                report.compatibility,
                runtara_compiler::upgrade::UpgradeCompatibility::SafeReplay
            );
        }
    }
}

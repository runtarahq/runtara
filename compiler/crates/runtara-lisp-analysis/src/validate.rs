// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Validation of a workflow: what can be said of it before it runs, with the declared effects
//! where the embedder gives them.
//!
//! What is checked is the language's: names that are bound, pure positions, step ids, the
//! header's typed keys, and each call of an effect against its declaration. What an effect
//! means, and any setting of the embedder's own, is the embedder's to check.

use std::collections::{BTreeMap, HashSet};

use serde_json::Value;

use runtara_lisp::effect::{EffectDeclarations, FormKind};
use runtara_lisp::node_ids::{NodeIdMap, RESERVED_STEP_IDS};

use runtara_lisp::ast::*;
use runtara_lisp::eval::{EvalContext, lower_pure_expr};
use runtara_lisp::pure_expr::{PureExprIr, PureExprOp};
use runtara_lisp::pure_value::{RValue, decode_literal, encode};
use runtara_lisp::span::{Diagnostic, FixKind, NodeId, Span, Spanned};

use crate::suggest::{format_did_you_mean, suggest};

/// Classifier telling validation how an embedder's form handles a call, if at all.
pub type FormClassifier = dyn Fn(&EffectCallExpr) -> Option<FormKind>;

/// What the embedder tells validation about where the workflow will run.
#[derive(Clone, Copy, Default)]
pub struct ValidationOptions<'a> {
    /// The declared effects. With none, calls are not checked against a declaration.
    pub effects: Option<&'a EffectDeclarations>,
    /// Variable names the embedder binds itself. A workflow may read them without declaring
    /// them, and may not declare one.
    pub runtime_variables: &'a [&'a str],
    /// How a call is handled by an embedder form, if at all:
    /// - `Some(FormKind::Replaces)`: the form replaces the call completely (not checked against
    ///   effect declarations, may take functions).
    /// - `Some(FormKind::Wraps { consumed_options })`: the form wraps a declared effect call,
    ///   consuming `consumed_options` (which may hold functions); the underlying effect call,
    ///   arity, and required inputs are still checked against `effects`.
    /// - `None`: a plain effect call.
    pub forms: Option<&'a FormClassifier>,
    /// Also run Event-Horizon and snapshot advisory lints (`W084`, `W099`, `W101`–`W107`).
    /// Defaults to `false` so existing callers checking for correctness diagnostics are unaffected.
    pub horizon_lints: bool,
}

/// Validate a parsed `LispWorkflow`, optionally checking its calls against the declared
/// `effects`. [`validate_workflow_with`] takes the rest of what an embedder can say.
pub fn validate_workflow(
    wf: &LispWorkflow,
    effects: Option<&EffectDeclarations>,
) -> Vec<Diagnostic> {
    validate_workflow_with(
        wf,
        &ValidationOptions {
            effects,
            ..ValidationOptions::default()
        },
    )
}

/// Validate a parsed `LispWorkflow`.
///
/// The diagnostics carry no construct id (`node_id`): which construct a canvas shows at a
/// span is the canvas's to say.
pub fn validate_workflow_with(wf: &LispWorkflow, options: &ValidationOptions) -> Vec<Diagnostic> {
    let mut v = Validator {
        wf,
        effects: options.effects,
        options,
        diagnostics: Vec::new(),
        probe: None,
    };
    v.validate();
    v.diagnostics
        .extend(crate::boundary_lints::boundary_lints(wf));
    v.diagnostics
        .extend(crate::types::check_workflow_types(wf, options));
    if options.horizon_lints {
        v.diagnostics
            .extend(crate::horizon_lints::horizon_lints(wf, options));
    }
    v.diagnostics
}

/// Validate one expression, `src`, as it would be at a place in `wf` before it is spliced in:
/// the checks a workflow's expressions are given (effects against their declarations, names
/// in scope, constants folded), with the expression's own spans.
///
/// - `at` is the id of the construct the expression is for, as a canvas has it (an `if-1`,
///   a step, a `let` binding). What is in scope there is what is in scope for the
///   expression: the run's parameters, and every name bound around that place by the rules
///   the workflow is checked by. With `None`, or an id the workflow does not have, only the
///   run's parameters are.
/// - `extra_locals` are names bound beside those: for a place the workflow does not have
///   yet, or a REPL's names.
///
/// What only a whole workflow says (step ids that clash, undeclared variables read) is not
/// checked here: validate the workflow once the expression is in it.
pub fn validate_expr(
    src: &str,
    wf: &LispWorkflow,
    at: Option<&str>,
    extra_locals: &[&str],
    options: &ValidationOptions,
) -> Vec<Diagnostic> {
    let expr = match runtara_lisp::parse::parse_expr_with_requires_and_helpers(
        src,
        &wf.requires,
        &wf.helpers,
        None,
    ) {
        Ok(expr) => expr,
        Err(diagnostic) => return vec![diagnostic],
    };
    // Where `at` is: the construct the canvas names so, or the value of the binding it does.
    let target = at.and_then(|at| {
        let ids = NodeIdMap::build(wf);
        ids.expr_node_ids
            .iter()
            .chain(&ids.let_binding_ids)
            .find(|(_, id)| id.as_str() == at)
            .map(|(node, _)| *node)
    });
    let mut v = Validator {
        wf,
        effects: options.effects,
        options,
        diagnostics: Vec::new(),
        probe: target.map(|target| Probe {
            target,
            found: None,
        }),
    };
    let base = v.run_env();
    let (mut env, in_loop, must_be_pure) = match target {
        Some(_) => {
            v.validate();
            v.probe
                .take()
                .and_then(|p| p.found)
                .unwrap_or((base, false, false))
        }
        None => (base, false, false),
    };
    env.extend(extra_locals.iter().map(|name| name.to_string()));
    let mut v = Validator {
        wf,
        effects: options.effects,
        options,
        diagnostics: Vec::new(),
        probe: None,
    };
    v.check_expr(&expr, &env, &ScopeContext { in_loop }, must_be_pure);
    v.diagnostics
}

/// What [`validate_expr`] looks for as the workflow is checked: the construct it is for, and
/// what is in scope there once it is met.
struct Probe {
    target: NodeId,
    /// The names in scope, whether it runs more than once, and whether it must be pure.
    found: Option<(HashSet<String>, bool, bool)>,
}

/// Whether `expr` contains a call in `namespace` handled by an embedder form.
fn has_form_call(expr: &Expr, namespace: &str, is_form: &dyn Fn(&EffectCallExpr) -> bool) -> bool {
    match expr {
        Expr::Nil
        | Expr::Bool(_)
        | Expr::Int(_)
        | Expr::BigInt(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Keyword(_)
        | Expr::Var(_) => false,
        Expr::Call(call) => {
            (call.namespace == namespace && is_form(call))
                || call
                    .args
                    .iter()
                    .any(|a| has_form_call(&a.node, namespace, is_form))
                || call
                    .options
                    .iter()
                    .any(|(_, v)| has_form_call(&v.node, namespace, is_form))
        }
        Expr::Vector(xs)
        | Expr::Set(xs)
        | Expr::Do(xs)
        | Expr::PureCall { args: xs, .. }
        | Expr::HelperCall { args: xs, .. }
        | Expr::Recur(xs) => xs
            .iter()
            .any(|x| has_form_call(&x.node, namespace, is_form)),
        Expr::Map(entries) => entries
            .iter()
            .any(|(_, v)| has_form_call(&v.node, namespace, is_form)),
        Expr::KeywordLookup {
            target, default, ..
        } => {
            has_form_call(&target.node, namespace, is_form)
                || default
                    .as_ref()
                    .is_some_and(|d| has_form_call(&d.node, namespace, is_form))
        }
        Expr::Coll {
            body,
            collection,
            init,
            ..
        } => {
            init.as_ref()
                .is_some_and(|i| has_form_call(&i.node, namespace, is_form))
                || has_form_call(&collection.node, namespace, is_form)
                || has_form_call(&body.node, namespace, is_form)
        }
        Expr::Let { bindings, body } => {
            bindings.iter().any(|b| {
                has_form_call(&b.value.node, namespace, is_form)
                    || b.pattern
                        .default_exprs()
                        .iter()
                        .any(|d| has_form_call(&d.node, namespace, is_form))
            }) || has_form_call(&body.node, namespace, is_form)
        }
        Expr::Parallel { branches } => branches.iter().any(|b| {
            b.timeout_ms
                .as_ref()
                .is_some_and(|t| has_form_call(&t.node, namespace, is_form))
                || has_form_call(&b.value.node, namespace, is_form)
        }),
        Expr::If {
            cond,
            then_branch,
            else_branch,
        }
        | Expr::IfNot {
            cond,
            then_branch,
            else_branch,
        } => {
            has_form_call(&cond.node, namespace, is_form)
                || has_form_call(&then_branch.node, namespace, is_form)
                || else_branch
                    .as_ref()
                    .is_some_and(|e| has_form_call(&e.node, namespace, is_form))
        }
        Expr::When { cond, body } | Expr::WhenNot { cond, body } => {
            has_form_call(&cond.node, namespace, is_form)
                || has_form_call(&body.node, namespace, is_form)
        }
        Expr::IfLet {
            binding,
            then_branch,
            else_branch,
        } => {
            has_form_call(&binding.value.node, namespace, is_form)
                || has_form_call(&then_branch.node, namespace, is_form)
                || else_branch
                    .as_ref()
                    .is_some_and(|e| has_form_call(&e.node, namespace, is_form))
        }
        Expr::WhenLet { binding, body } => {
            has_form_call(&binding.value.node, namespace, is_form)
                || has_form_call(&body.node, namespace, is_form)
        }
        Expr::And(items) | Expr::Or(items) => items
            .iter()
            .any(|i| has_form_call(&i.node, namespace, is_form)),
        Expr::Case {
            scrutinee,
            arms,
            else_branch,
        } => {
            has_form_call(&scrutinee.node, namespace, is_form)
                || arms
                    .iter()
                    .any(|(_, b)| has_form_call(&b.node, namespace, is_form))
                || else_branch
                    .as_ref()
                    .is_some_and(|e| has_form_call(&e.node, namespace, is_form))
        }
        Expr::Cond { arms, else_branch } => {
            arms.iter().any(|(c, b)| {
                has_form_call(&c.node, namespace, is_form)
                    || has_form_call(&b.node, namespace, is_form)
            }) || else_branch
                .as_ref()
                .is_some_and(|e| has_form_call(&e.node, namespace, is_form))
        }
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            has_form_call(&body.node, namespace, is_form)
                || catch_arms.iter().any(|(c, b)| {
                    has_form_call(&c.node, namespace, is_form)
                        || has_form_call(&b.node, namespace, is_form)
                })
                || else_branch
                    .as_ref()
                    .is_some_and(|e| has_form_call(&e.node, namespace, is_form))
        }
        Expr::Fn { body, .. } => has_form_call(&body.node, namespace, is_form),
        Expr::Split(s) => {
            has_form_call(&s.collection.node, namespace, is_form)
                || s.timeout_ms
                    .as_ref()
                    .is_some_and(|t| has_form_call(&t.node, namespace, is_form))
                || has_form_call(&s.body.node, namespace, is_form)
        }
        Expr::Loop(l) => {
            l.bindings.iter().any(|b| {
                has_form_call(&b.value.node, namespace, is_form)
                    || b.pattern
                        .default_exprs()
                        .iter()
                        .any(|d| has_form_call(&d.node, namespace, is_form))
            }) || l
                .timeout_ms
                .as_ref()
                .is_some_and(|t| has_form_call(&t.node, namespace, is_form))
                || has_form_call(&l.body.node, namespace, is_form)
        }
    }
}

#[derive(Debug, Clone)]
struct ScopeContext {
    /// Whether the expression runs more than once: inside a loop or a split.
    in_loop: bool,
}

struct Validator<'a> {
    wf: &'a LispWorkflow,
    effects: Option<&'a EffectDeclarations>,
    options: &'a ValidationOptions<'a>,
    diagnostics: Vec<Diagnostic>,
    probe: Option<Probe>,
}

impl<'a> Validator<'a> {
    /// The names the run's parameters bind around the whole body.
    fn run_env(&self) -> HashSet<String> {
        let mut env: HashSet<String> = HashSet::new();
        if let Some(ctx_param) = &self.wf.run_params.ctx {
            match ctx_param {
                CtxParam::Ident(name) => {
                    env.insert(name.clone());
                }
                CtxParam::Destructured(keys) => env.extend(keys.iter().cloned()),
            }
        }
        match &self.wf.run_params.data {
            DataParam::Wildcard => {}
            DataParam::Ident(name) => {
                env.insert(name.clone());
            }
            DataParam::Destructured { keys, as_name, .. } => {
                env.extend(as_name.iter().cloned());
                env.extend(keys.iter().cloned());
            }
        }
        env
    }

    fn validate(&mut self) {
        self.validate_requires();
        self.validate_variables();
        self.validate_helpers();
        self.validate_schema_conditions(&self.wf.inputs);
        self.validate_schema_conditions(&self.wf.outputs);

        let scope = ScopeContext { in_loop: false };
        let mut env: HashSet<String> = HashSet::new();
        if let Some(ctx_param) = &self.wf.run_params.ctx {
            match ctx_param {
                CtxParam::Ident(name) => {
                    env.insert(name.clone());
                }
                CtxParam::Destructured(keys) => {
                    for k in keys {
                        env.insert(k.clone());
                    }
                }
            }
        }
        match &self.wf.run_params.data {
            DataParam::Wildcard => {}
            DataParam::Ident(name) => {
                env.insert(name.clone());
            }
            DataParam::Destructured {
                keys,
                defaults,
                as_name,
            } => {
                for def in defaults.values() {
                    self.check_expr(def, &env, &scope, true);
                }
                if let Some(a) = as_name {
                    env.insert(a.clone());
                }
                for k in keys {
                    env.insert(k.clone());
                }
            }
        }
        self.check_expr(&self.wf.body, &env, &scope, false);
        let ids = NodeIdMap::build(self.wf);
        self.check_step_clashes(&ids);
        self.check_variable_reads(&ids);
    }

    /// Report step ID clashes (duplicate step IDs across the workflow, unnamed derived step
    /// collisions, or reserved `"start"`/`"finish"` IDs) using `NodeIdMap`, matching `lower`.
    fn check_step_clashes(&mut self, ids: &NodeIdMap) {
        for (_, wanted, span) in ids.step_clashes() {
            if RESERVED_STEP_IDS.contains(&wanted.as_str()) {
                self.diagnostics.push(
                    Diagnostic::error(
                        "E152",
                        format!("The step id `{wanted}` is reserved for the workflow's {wanted}"),
                        *span,
                    )
                    .with_hint("give this step another name, or an `:id`")
                    .with_param("id", wanted.as_str())
                    .with_fix(FixKind::RenameStep),
                );
            } else {
                let mut diagnostic = Diagnostic::error(
                    "E152",
                    format!("Another step already has the id `{wanted}`"),
                    *span,
                )
                .with_hint("give each step a name of its own, or an `:id`")
                .with_param("id", wanted.as_str())
                .with_fix(FixKind::RenameStep);
                // The step that has the id. Which construct a canvas shows there is the
                // canvas's to say, as for the diagnostic's own span.
                if let Some(first) = ids.span(wanted) {
                    diagnostic = diagnostic.with_related(first, None, "first-definition");
                }
                self.diagnostics.push(diagnostic);
            }
        }
    }

    /// Every `(:name variables)` the workflow reads names a declared variable
    /// or a runtime one (`_instance_id`, `_item`, …): an undeclared one is
    /// always nil, which is a typo or a missing declaration.
    fn check_variable_reads(&mut self, ids: &NodeIdMap) {
        let (binding, prefix): (&str, &[&str]) = match &self.wf.run_params.ctx {
            Some(CtxParam::Destructured(keys)) if keys.iter().any(|k| k == "variables") => {
                ("variables", &[])
            }
            Some(CtxParam::Ident(name)) => (name.as_str(), &["variables"]),
            _ => return,
        };
        let analysis = crate::dataflow::analyze_dataflow_with_ids(self.wf, ids);
        let mut reported = HashSet::new();
        for (node_id, reads) in &analysis.reads_by_node {
            for read in reads {
                if read.kind != crate::dataflow::DataFlowKind::WorkflowInput
                    || read.binding != binding
                    || read.path.len() <= prefix.len()
                    || !read.path.iter().zip(prefix).all(|(a, b)| a == b)
                {
                    continue;
                }
                let name = &read.path[prefix.len()];
                if self.wf.variables.contains_key(name)
                    || self.options.runtime_variables.contains(&name.as_str())
                    || !reported.insert(name.clone())
                {
                    continue;
                }
                let span = ids.span(node_id).unwrap_or(self.wf.body.span);
                let declared: Vec<&str> = self.wf.variables.keys().map(String::as_str).collect();
                let suggestions = suggest(
                    name,
                    declared
                        .iter()
                        .copied()
                        .chain(self.options.runtime_variables.iter().copied()),
                );
                let base_hint = if declared.is_empty() {
                    format!(
                        "declare it: `(def config {{:variables {{:{name} {{:type :string :value ...}}}}}})`"
                    )
                } else {
                    format!("declared variables: {}", declared.join(", "))
                };
                let hint = match format_did_you_mean(&suggestions) {
                    Some(dym) => format!("{dym}; {base_hint}"),
                    None => base_hint,
                };
                let mut diag = Diagnostic::error(
                    "L043",
                    format!("The variable `{name}` is not declared"),
                    span,
                )
                .with_hint(hint)
                .with_param("variable", name.as_str())
                .with_fix(if suggestions.is_empty() {
                    FixKind::DeclareVariable
                } else {
                    FixKind::RenameReference
                });
                if !suggestions.is_empty() {
                    diag = diag.with_param("didYouMean", suggestions);
                }
                self.diagnostics.push(diag);
            }
        }
    }

    fn validate_helpers(&mut self) {
        for helper in &self.wf.helpers {
            let mut helper_env: HashSet<String> = HashSet::new();
            for p in &helper.params {
                for def in p.default_exprs() {
                    self.check_pure_paths(def, &mut helper_env, None);
                }
                for name in p.bound_names() {
                    helper_env.insert(name.to_string());
                }
            }
            self.check_pure_paths(&helper.body, &mut helper_env, None);
        }
    }

    fn validate_requires(&mut self) {
        let Some(effects) = self.effects else {
            return;
        };
        for req in &self.wf.requires {
            if matches!(req.kind, RequireKind::Effects)
                && !effects.has_namespace(&req.namespace)
                && !self.options.forms.is_some_and(|form_kind| {
                    has_form_call(&self.wf.body.node, &req.namespace, &|call| {
                        matches!(form_kind(call), Some(FormKind::Replaces))
                    })
                })
            {
                let suggestions =
                    suggest(&req.namespace, effects.iter().map(|d| d.name.namespace()));
                let hint = match format_did_you_mean(&suggestions) {
                    Some(dym) => dym,
                    None => "check its spelling, or that what provides it is installed".into(),
                };
                let mut diag = Diagnostic::error(
                    "E020",
                    format!("Nothing is installed that provides `{}`", req.namespace),
                    req.span,
                )
                .with_hint(hint)
                .with_param("namespace", req.namespace.as_str());
                if !suggestions.is_empty() {
                    diag = diag
                        .with_param("didYouMean", suggestions)
                        .with_fix(FixKind::RenameReference);
                }
                self.diagnostics.push(diag);
            }
        }
    }

    fn validate_variables(&mut self) {
        let config_span = self.wf.config_span.unwrap_or(self.wf.span);
        for (name, var) in &self.wf.variables {
            if self.options.runtime_variables.contains(&name.as_str()) {
                self.diagnostics.push(
                    Diagnostic::error(
                        "E137",
                        format!(
                            "The variable `{name}` has a name the runtime sets, and would hide its value"
                        ),
                        config_span,
                    )
                    .with_hint("rename the variable")
                    .with_param("variable", name.as_str()),
                );
            }
            let matches = match var.var_type {
                DataType::String | DataType::Connection => var.value.is_string(),
                DataType::Integer => var.value.is_i64() || var.value.is_u64(),
                DataType::Number => var.value.is_number(),
                DataType::Boolean => var.value.is_boolean(),
                DataType::Array => var.value.is_array(),
                DataType::Object | DataType::File => var.value.is_object(),
            };
            if !matches {
                self.diagnostics.push(
                    Diagnostic::error(
                        "E150",
                        format!(
                            "The value of the variable `{name}` is not of its declared type, {}",
                            var.var_type.as_str()
                        ),
                        config_span,
                    )
                    .with_param("variable", name.as_str())
                    .with_param("type", var.var_type.as_str()),
                );
            }
        }
    }

    fn validate_schema_conditions(&mut self, schema: &BTreeMap<String, LispSchemaField>) {
        let sibling_names: HashSet<String> = schema.keys().cloned().collect();
        for (field_name, field) in schema {
            for (kind, cond) in [
                (":visible-when", field.visible_when.as_ref()),
                (":required-when", field.required_when.as_ref()),
            ] {
                if let Some(sc) = cond {
                    self.check_schema_condition_expr(sc, &sibling_names, field_name, kind);
                }
            }
            if let Some(props) = &field.properties {
                self.validate_schema_conditions(props);
            }
            if let Some(items) = &field.items {
                self.validate_schema_item(field_name, items);
            }
        }
    }

    fn validate_schema_item(&mut self, parent_name: &str, items: &LispSchemaField) {
        let empty = HashSet::new();
        for (kind, cond) in [
            (":visible-when", items.visible_when.as_ref()),
            (":required-when", items.required_when.as_ref()),
        ] {
            if let Some(sc) = cond {
                self.check_schema_condition_expr(sc, &empty, parent_name, kind);
            }
        }
        if let Some(props) = &items.properties {
            self.validate_schema_conditions(props);
        }
        if let Some(nested) = &items.items {
            self.validate_schema_item(parent_name, nested);
        }
    }

    fn check_schema_condition_expr(
        &mut self,
        cond: &SchemaCondition,
        siblings: &HashSet<String>,
        field_name: &str,
        kind: &str,
    ) {
        if cond.body.node.is_effectful() {
            self.diagnostics.push(
                Diagnostic::error(
                    "L030",
                    format!("The {kind} of the input field `{field_name}` calls an effect, and may only compute"),
                    cond.body.span,
                )
                .with_param("field", field_name)
                .with_param("what", kind),
            );
            return;
        }
        let mut scope_env = HashSet::new();
        for def in cond.param.default_exprs() {
            self.check_pure_paths(def, &mut scope_env, None);
        }
        if let LetPattern::Keys { keys, .. } = &cond.param {
            for k in keys {
                if !siblings.contains(&k.node) {
                    let suggestions = suggest(&k.node, siblings.iter().map(String::as_str));
                    let hint = match format_did_you_mean(&suggestions) {
                        Some(dym) => dym,
                        None => "reference a sibling field declared in the same schema map".into(),
                    };
                    let mut diag = Diagnostic::error(
                        "L031",
                        format!("There is no input field `{}` beside this one", k.node),
                        k.span,
                    )
                    .with_hint(hint)
                    .with_param("field", k.node.as_str())
                    .with_param("on", "form");
                    if !suggestions.is_empty() {
                        diag = diag
                            .with_param("didYouMean", suggestions)
                            .with_fix(FixKind::RenameReference);
                    }
                    self.diagnostics.push(diag);
                }
            }
        }
        for name in cond.param.bound_names() {
            scope_env.insert(name.to_string());
        }
        let form_name = match &cond.param {
            LetPattern::Ident(s) => Some(s.node.as_str()),
            LetPattern::Keys { as_name, .. } => as_name.as_ref().map(|a| a.node.as_str()),
            _ => None,
        };
        self.check_pure_paths(&cond.body, &mut scope_env, form_name.map(|n| (n, siblings)));
        if cond.to_field_condition().is_none() {
            let display_param = form_name.unwrap_or("form");
            self.diagnostics.push(
                Diagnostic::warning(
                    "L042",
                    format!(
                        "The {kind} of the input field `{field_name}` is not checked when the value is submitted: \
                         only a comparison of one sibling field with a literal is"
                    ),
                    cond.body.span,
                )
                .with_hint(format!(
                    "write it as `(fn [{p}] (= (:sibling {p}) value))`, `(not= ...)`, or `(fn [{p}] (:sibling {p}))`",
                    p = display_param
                ))
                .with_param("field", field_name)
                .with_param("what", kind),
            );
        }
    }

    fn check_pure_paths(
        &mut self,
        expr: &Spanned<Expr>,
        env: &mut HashSet<String>,
        form_param: Option<(&str, &HashSet<String>)>,
    ) {
        match &expr.node {
            Expr::Var(name) => {
                if !env.contains(name) {
                    let suggestions = suggest(name, env.iter().map(String::as_str));
                    let base_hint = if let Some((param, _)) = form_param {
                        let display = if param.starts_with("__arg") {
                            "form"
                        } else {
                            param
                        };
                        format!(
                            "reference the predicate parameter `{display}` via `(:field {display})`"
                        )
                    } else {
                        "bind variables as parameters of this `defn-` helper or in an enclosing `let`/`fn`"
                            .into()
                    };
                    let hint = match format_did_you_mean(&suggestions) {
                        Some(dym) => format!("{dym}; {base_hint}"),
                        None => base_hint,
                    };
                    let mut diag = Diagnostic::error(
                        "L031",
                        format!("Nothing named `{name}` is in scope here"),
                        expr.span,
                    )
                    .with_hint(hint)
                    .with_param("name", name.as_str());
                    if !suggestions.is_empty() {
                        diag = diag
                            .with_param("didYouMean", suggestions)
                            .with_fix(FixKind::RenameReference);
                    }
                    self.diagnostics.push(diag);
                }
            }
            Expr::KeywordLookup {
                key,
                target,
                default,
            } => {
                if let Some((param, siblings)) = form_param
                    && let Expr::Var(name) = &target.node
                    && name == param
                    && !siblings.contains(key)
                {
                    let suggestions = suggest(key, siblings.iter().map(String::as_str));
                    let hint = match format_did_you_mean(&suggestions) {
                        Some(dym) => dym,
                        None => "reference a sibling field declared in the same schema map".into(),
                    };
                    let mut diag = Diagnostic::error(
                        "L031",
                        format!("There is no input field `{key}` beside this one"),
                        expr.span,
                    )
                    .with_hint(hint)
                    .with_param("field", key.as_str())
                    .with_param("on", param);
                    if !suggestions.is_empty() {
                        diag = diag
                            .with_param("didYouMean", suggestions)
                            .with_fix(FixKind::RenameReference);
                    }
                    self.diagnostics.push(diag);
                }
                self.check_pure_paths(target, env, form_param);
                if let Some(def) = default {
                    self.check_pure_paths(def, env, form_param);
                }
            }
            Expr::Vector(items) | Expr::Set(items) | Expr::Do(items) | Expr::Recur(items) => {
                for i in items {
                    self.check_pure_paths(i, env, form_param);
                }
            }
            Expr::Map(entries) => {
                for (_, v) in entries {
                    self.check_pure_paths(v, env, form_param);
                }
            }
            Expr::PureCall { op, args } => {
                if let Some((param, siblings)) = form_param {
                    let check_sibling = |key: &str, span: Span, diags: &mut Vec<Diagnostic>| {
                        if !siblings.contains(key) {
                            let display = if param.starts_with("__arg") {
                                "form"
                            } else {
                                param
                            };
                            diags.push(
                                Diagnostic::error(
                                    "L031",
                                    format!("There is no input field `{key}` beside this one"),
                                    span,
                                )
                                .with_hint(
                                    "reference a sibling field declared in the same schema map",
                                )
                                .with_param("field", key)
                                .with_param("on", display),
                            );
                        }
                    };
                    match (op, args.as_slice()) {
                        (PureOp::Get, [target, key, ..]) if matches!(&target.node, Expr::Var(name) if name == param) => {
                            if let Expr::Keyword(k) | Expr::Str(k) = &key.node {
                                check_sibling(k, key.span, &mut self.diagnostics);
                            }
                        }
                        (PureOp::GetIn, [target, path, ..]) if matches!(&target.node, Expr::Var(name) if name == param) => {
                            if let Expr::Vector(items) = &path.node
                                && let Some(first) = items.first()
                                && let Expr::Keyword(k) | Expr::Str(k) = &first.node
                            {
                                check_sibling(k, first.span, &mut self.diagnostics);
                            }
                        }
                        _ => {}
                    }
                }
                for a in args {
                    self.check_pure_paths(a, env, form_param);
                }
            }
            Expr::HelperCall { args, .. } => {
                for a in args {
                    self.check_pure_paths(a, env, form_param);
                }
            }
            Expr::Coll {
                params,
                body,
                collection,
                init,
                ..
            } => {
                if let Some(i) = init {
                    self.check_pure_paths(i, env, form_param);
                }
                self.check_pure_paths(collection, env, form_param);
                let mut child = env.clone();
                let mut inner_form_param = form_param;
                for p in params {
                    for def in p.default_exprs() {
                        self.check_pure_paths(def, &mut child, inner_form_param);
                    }
                    for name in p.bound_names() {
                        if inner_form_param.is_some_and(|(param, _)| param == name) {
                            inner_form_param = None;
                        }
                        child.insert(name.to_string());
                    }
                }
                self.check_pure_paths(body, &mut child, inner_form_param);
            }
            Expr::Let { bindings, body } => {
                let mut child = env.clone();
                let mut inner_form_param = form_param;
                for b in bindings {
                    self.check_pure_paths(&b.value, &mut child, inner_form_param);
                    for def in b.pattern.default_exprs() {
                        self.check_pure_paths(def, &mut child, inner_form_param);
                    }
                    for name in b.pattern.bound_names() {
                        if inner_form_param.is_some_and(|(param, _)| param == name) {
                            inner_form_param = None;
                        }
                        child.insert(name.to_string());
                    }
                }
                self.check_pure_paths(body, &mut child, inner_form_param);
            }
            Expr::Loop(l) => {
                let mut child = env.clone();
                let mut inner_form_param = form_param;
                for b in &l.bindings {
                    self.check_pure_paths(&b.value, &mut child, inner_form_param);
                    for def in b.pattern.default_exprs() {
                        self.check_pure_paths(def, &mut child, inner_form_param);
                    }
                    for name in b.pattern.bound_names() {
                        if inner_form_param.is_some_and(|(param, _)| param == name) {
                            inner_form_param = None;
                        }
                        child.insert(name.to_string());
                    }
                }
                self.check_pure_paths(&l.body, &mut child, inner_form_param);
            }
            Expr::If {
                cond,
                then_branch,
                else_branch,
            }
            | Expr::IfNot {
                cond,
                then_branch,
                else_branch,
            } => {
                self.check_pure_paths(cond, env, form_param);
                self.check_pure_paths(then_branch, env, form_param);
                if let Some(el) = else_branch {
                    self.check_pure_paths(el, env, form_param);
                }
            }
            Expr::When { cond, body } | Expr::WhenNot { cond, body } => {
                self.check_pure_paths(cond, env, form_param);
                self.check_pure_paths(body, env, form_param);
            }
            Expr::IfLet {
                binding,
                then_branch,
                else_branch,
            } => {
                self.check_pure_paths(&binding.value, env, form_param);
                for def in binding.pattern.default_exprs() {
                    self.check_pure_paths(def, env, form_param);
                }
                let mut child = env.clone();
                let mut inner_form_param = form_param;
                for name in binding.pattern.bound_names() {
                    if inner_form_param.is_some_and(|(param, _)| param == name) {
                        inner_form_param = None;
                    }
                    child.insert(name.to_string());
                }
                self.check_pure_paths(then_branch, &mut child, inner_form_param);
                if let Some(el) = else_branch {
                    self.check_pure_paths(el, env, form_param);
                }
            }
            Expr::WhenLet { binding, body } => {
                self.check_pure_paths(&binding.value, env, form_param);
                for def in binding.pattern.default_exprs() {
                    self.check_pure_paths(def, env, form_param);
                }
                let mut child = env.clone();
                let mut inner_form_param = form_param;
                for name in binding.pattern.bound_names() {
                    if inner_form_param.is_some_and(|(param, _)| param == name) {
                        inner_form_param = None;
                    }
                    child.insert(name.to_string());
                }
                self.check_pure_paths(body, &mut child, inner_form_param);
            }
            Expr::And(items) | Expr::Or(items) => {
                for item in items {
                    self.check_pure_paths(item, env, form_param);
                }
            }
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                self.check_pure_paths(scrutinee, env, form_param);
                for (_, a) in arms {
                    self.check_pure_paths(a, env, form_param);
                }
                if let Some(el) = else_branch {
                    self.check_pure_paths(el, env, form_param);
                }
            }
            Expr::Cond { arms, else_branch } => {
                for (c, a) in arms {
                    self.check_pure_paths(c, env, form_param);
                    self.check_pure_paths(a, env, form_param);
                }
                if let Some(el) = else_branch {
                    self.check_pure_paths(el, env, form_param);
                }
            }
            Expr::Try {
                body,
                error_pattern,
                catch_arms,
                else_branch,
            } => {
                self.check_pure_paths(body, env, form_param);
                let mut catch_env = env.clone();
                let mut inner_form_param = form_param;
                for def in error_pattern.default_exprs() {
                    self.check_pure_paths(def, &mut catch_env, inner_form_param);
                }
                for name in error_pattern.bound_names() {
                    if inner_form_param.is_some_and(|(param, _)| param == name) {
                        inner_form_param = None;
                    }
                    catch_env.insert(name.to_string());
                }
                for (c, h) in catch_arms {
                    self.check_pure_paths(c, &mut catch_env, inner_form_param);
                    self.check_pure_paths(h, &mut catch_env, inner_form_param);
                }
                if let Some(el) = else_branch {
                    self.check_pure_paths(el, &mut catch_env, inner_form_param);
                }
            }
            _ => {}
        }
    }

    fn check_expr(
        &mut self,
        expr: &Spanned<Expr>,
        env: &HashSet<String>,
        scope: &ScopeContext,
        must_be_pure: bool,
    ) {
        if let Some(probe) = &mut self.probe
            && probe.found.is_none()
            && probe.target == expr.id
        {
            probe.found = Some((env.clone(), scope.in_loop, must_be_pure));
        }
        if must_be_pure && expr.node.is_effectful() {
            self.diagnostics.push(
                Diagnostic::error(
                    "L030",
                    "An effect is called where only a value may be computed (a `defn-` helper, an input field's condition, an `:or` default, or the function of a collection form)",
                    expr.span,
                )
                .with_hint(
                    "bind the effectful call first, `(let [x (ns/call ...)] ...)`, and use `x` here",
                ),
            );
            return;
        }

        // An `:id` is a step ID as it is written in a durability key. A name a step is bound
        // to is made into one, and needs no check.
        if expr.node.is_effect_step()
            && let Some(id) = expr.node.explicit_id()
            && let Err(error) = runtara_durable_keys::validate_step_id(id)
        {
            self.diagnostics.push(
                Diagnostic::error(
                    "E153",
                    format!("`{id}` cannot be a step's id: {error}"),
                    expr.span,
                )
                .with_hint(format!(
                    "use lowercase letters, digits and `-`, at most {} characters: `:id \"{}\"`",
                    runtara_durable_keys::MAX_STEP_ID_LEN,
                    runtara_lisp::node_ids::nearest_step_id(id)
                ))
                .with_param("id", id)
                .with_param("reason", error.to_string())
                .with_fix(FixKind::RenameStep),
            );
        }

        match &expr.node {
            Expr::Nil
            | Expr::Bool(_)
            | Expr::Int(_)
            | Expr::BigInt(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Keyword(_) => {}
            Expr::Var(name) => {
                if !env.contains(name) {
                    let suggestions = suggest(
                        name,
                        env.iter()
                            .map(String::as_str)
                            .chain(self.wf.helpers.iter().map(|h| h.name.node.as_str())),
                    );
                    let base_hint = "bind `data`/`variables`/`run` in `(defn run [data {:keys [variables run]}])` or in an enclosing `let`/`fn`";
                    let hint = match format_did_you_mean(&suggestions) {
                        Some(dym) => format!("{dym}; {base_hint}"),
                        None => base_hint.to_string(),
                    };
                    let mut diag = Diagnostic::error(
                        "L031",
                        format!("Nothing named `{name}` is in scope here"),
                        expr.span,
                    )
                    .with_hint(hint)
                    .with_param("name", name.as_str());
                    if !suggestions.is_empty() {
                        diag = diag
                            .with_param("didYouMean", suggestions)
                            .with_fix(FixKind::RenameReference);
                    }
                    self.diagnostics.push(diag);
                }
            }
            Expr::Vector(items) | Expr::Set(items) => {
                for item in items {
                    self.check_expr(item, env, scope, must_be_pure);
                }
            }
            Expr::Map(entries) => {
                for (_, val) in entries {
                    self.check_expr(val, env, scope, must_be_pure);
                }
            }
            Expr::KeywordLookup {
                target, default, ..
            } => {
                self.check_expr(target, env, scope, must_be_pure);
                if let Some(def) = default {
                    self.check_expr(def, env, scope, must_be_pure);
                }
            }
            Expr::PureCall { args, .. } => {
                for a in args {
                    self.check_expr(a, env, scope, must_be_pure);
                }
            }
            Expr::HelperCall { args, .. } => {
                for a in args {
                    self.check_expr(a, env, scope, must_be_pure);
                }
            }
            Expr::Coll {
                params,
                body,
                collection,
                init,
                ..
            } => {
                if let Some(i) = init {
                    self.check_expr(i, env, scope, must_be_pure);
                }
                self.check_expr(collection, env, scope, must_be_pure);
                let mut child_env = env.clone();
                for p in params {
                    for def in p.default_exprs() {
                        self.check_expr(def, &child_env, scope, true);
                    }
                    for name in p.bound_names() {
                        child_env.insert(name.to_string());
                    }
                }
                self.check_expr(body, &child_env, scope, true);
            }
            Expr::Let { bindings, body } => {
                let mut child_env = env.clone();
                for b in bindings {
                    self.check_expr(&b.value, &child_env, scope, must_be_pure);
                    for def in b.pattern.default_exprs() {
                        self.check_expr(def, &child_env, scope, true);
                    }
                    for name in b.pattern.bound_names() {
                        child_env.insert(name.to_string());
                    }
                }
                self.check_expr(body, &child_env, scope, must_be_pure);
            }
            Expr::Do(exprs) => {
                for e in exprs {
                    self.check_expr(e, env, scope, must_be_pure);
                }
            }
            Expr::Parallel { branches } => {
                let par_scope = scope.clone();
                let mut seen_names = HashSet::new();
                for b in branches {
                    if !seen_names.insert(b.name.node.clone()) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                "L033",
                                format!(
                                    "Two branches of this parallel block are named `{}`",
                                    b.name.node
                                ),
                                b.name.span,
                            )
                            .with_param("branch", b.name.node.as_str()),
                        );
                    }
                    if let Some(id) = &b.id
                        && let Err(reason) = runtara_durable_keys::validate_step_id(id)
                    {
                        // The same diagnostic as any other step's `:id`.
                        self.diagnostics.push(
                            Diagnostic::error(
                                "E153",
                                format!("`{id}` cannot be a step's id: {reason}"),
                                b.form_span,
                            )
                            .with_hint(format!(
                                "use lowercase letters, digits and `-`, at most {} characters: `:id \"{}\"`",
                                runtara_durable_keys::MAX_STEP_ID_LEN,
                                runtara_lisp::node_ids::nearest_step_id(id)
                            ))
                            .with_param("id", id.as_str())
                            .with_param("reason", reason.to_string())
                            .with_fix(FixKind::RenameStep),
                        );
                    }
                    if let Some(t) = &b.timeout_ms {
                        self.check_positive_duration_expr(t, ":timeout-ms", env, &par_scope, false);
                    }
                    // Parallel branches cannot reference sibling parallel branches.
                    self.check_expr(&b.value, env, &par_scope, false);
                }
            }
            Expr::If {
                cond,
                then_branch,
                else_branch,
            }
            | Expr::IfNot {
                cond,
                then_branch,
                else_branch,
            } => {
                self.check_expr(cond, env, scope, must_be_pure);
                self.check_expr(then_branch, env, scope, must_be_pure);
                if let Some(el) = else_branch {
                    self.check_expr(el, env, scope, must_be_pure);
                }
            }
            Expr::When { cond, body } | Expr::WhenNot { cond, body } => {
                self.check_expr(cond, env, scope, must_be_pure);
                self.check_expr(body, env, scope, must_be_pure);
            }
            Expr::IfLet {
                binding,
                then_branch,
                else_branch,
            } => {
                self.check_expr(&binding.value, env, scope, must_be_pure);
                for def in binding.pattern.default_exprs() {
                    self.check_expr(def, env, scope, true);
                }
                let mut then_env = env.clone();
                for name in binding.pattern.bound_names() {
                    then_env.insert(name.to_string());
                }
                self.check_expr(then_branch, &then_env, scope, must_be_pure);
                if let Some(el) = else_branch {
                    self.check_expr(el, env, scope, must_be_pure);
                }
            }
            Expr::WhenLet { binding, body } => {
                self.check_expr(&binding.value, env, scope, must_be_pure);
                for def in binding.pattern.default_exprs() {
                    self.check_expr(def, env, scope, true);
                }
                let mut body_env = env.clone();
                for name in binding.pattern.bound_names() {
                    body_env.insert(name.to_string());
                }
                self.check_expr(body, &body_env, scope, must_be_pure);
            }
            Expr::And(items) | Expr::Or(items) => {
                for item in items {
                    self.check_expr(item, env, scope, must_be_pure);
                }
            }
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                self.check_expr(scrutinee, env, scope, must_be_pure);
                for (_, arm) in arms {
                    self.check_expr(arm, env, scope, must_be_pure);
                }
                if let Some(el) = else_branch {
                    self.check_expr(el, env, scope, must_be_pure);
                }
            }
            Expr::Cond { arms, else_branch } => {
                for (test, arm) in arms {
                    self.check_expr(test, env, scope, must_be_pure);
                    self.check_expr(arm, env, scope, must_be_pure);
                }
                if let Some(el) = else_branch {
                    self.check_expr(el, env, scope, must_be_pure);
                }
            }
            Expr::Try {
                body,
                error_pattern,
                catch_arms,
                else_branch,
            } => {
                self.check_expr(body, env, scope, must_be_pure);
                let catch_scope = scope.clone();
                let mut catch_env = env.clone();
                for def in error_pattern.default_exprs() {
                    self.check_expr(def, &catch_env, &catch_scope, true);
                }
                for name in error_pattern.bound_names() {
                    catch_env.insert(name.to_string());
                }
                for (cond, handler) in catch_arms {
                    self.check_expr(cond, &catch_env, &catch_scope, must_be_pure);
                    self.check_expr(handler, &catch_env, &catch_scope, must_be_pure);
                }
                if let Some(el) = else_branch {
                    self.check_expr(el, &catch_env, &catch_scope, must_be_pure);
                }
            }
            Expr::Call(call) => self.check_call(call, expr.span, env, scope),
            Expr::Fn { params, body } => {
                let mut inner = env.clone();
                for p in params {
                    for def in p.default_exprs() {
                        self.check_expr(def, &inner, scope, true);
                    }
                    for name in p.bound_names() {
                        inner.insert(name.to_string());
                    }
                }
                let mut body_scope = scope.clone();
                body_scope.in_loop = true;
                self.check_expr(body, &inner, &body_scope, false);
            }
            Expr::Split(s) => {
                self.check_expr(&s.collection, env, scope, must_be_pure);
                if let Some(t) = &s.timeout_ms {
                    self.check_positive_duration_expr(t, ":timeout-ms", env, scope, must_be_pure);
                }
                let mut body_scope = scope.clone();
                body_scope.in_loop = true;
                let mut body_env = env.clone();
                if let Some(idx) = &s.index_pattern {
                    for def in idx.default_exprs() {
                        self.check_expr(def, &body_env, scope, true);
                    }
                    for name in idx.bound_names() {
                        body_env.insert(name.to_string());
                    }
                }
                for def in s.item_pattern.default_exprs() {
                    self.check_expr(def, &body_env, scope, true);
                }
                for name in s.item_pattern.bound_names() {
                    body_env.insert(name.to_string());
                }
                self.check_expr(&s.body, &body_env, &body_scope, false);
            }
            Expr::Loop(l) => {
                let mut loop_env = env.clone();
                for b in &l.bindings {
                    self.check_expr(&b.value, &loop_env, scope, must_be_pure);
                    for def in b.pattern.default_exprs() {
                        self.check_expr(def, &loop_env, scope, true);
                    }
                    for name in b.pattern.bound_names() {
                        loop_env.insert(name.to_string());
                    }
                }
                if let Some(t) = &l.timeout_ms {
                    self.check_positive_duration_expr(t, ":timeout-ms", env, scope, must_be_pure);
                }
                let mut body_scope = scope.clone();
                body_scope.in_loop = true;
                self.check_expr(&l.body, &loop_env, &body_scope, must_be_pure);
            }
            // A `recur` argument may be a step: it runs, then the next iteration starts.
            Expr::Recur(args) => {
                for a in args {
                    self.check_expr(a, env, scope, must_be_pure);
                }
            }
        }
    }

    /// A call of an effect, against its declaration where the embedder gave declarations.
    fn check_call(
        &mut self,
        call: &EffectCallExpr,
        span: Span,
        env: &HashSet<String>,
        scope: &ScopeContext,
    ) {
        for arg in &call.args {
            self.check_expr(arg, env, scope, false);
        }
        for (_, value) in &call.options {
            self.check_expr(value, env, scope, false);
        }
        let consumed_options: &[&str] = match self.options.forms.and_then(|f| f(call)) {
            Some(FormKind::Replaces) => return,
            Some(FormKind::Wraps { consumed_options }) => consumed_options,
            None => &[],
        };
        let values = call.args.iter().chain(
            call.options
                .iter()
                .filter(|(key, _)| !consumed_options.contains(&key.as_str()))
                .map(|(_, value)| value),
        );
        for value in values {
            if matches!(value.node, Expr::Fn { .. }) {
                self.diagnostics.push(
                    Diagnostic::error(
                        "E024",
                        format!(
                            "`{}/{}` is given a function, and an effect takes values",
                            call.invoke_alias, call.member
                        ),
                        value.span,
                    )
                    .with_param("effect", format!("{}/{}", call.namespace, call.member)),
                );
            }
        }
        let Some(effects) = self.effects else {
            return;
        };
        if !effects.has_namespace(&call.namespace) {
            let suggestions = suggest(&call.namespace, effects.iter().map(|d| d.name.namespace()));
            let mut diag = Diagnostic::error(
                "E020",
                format!("Nothing is installed that provides `{}`", call.namespace),
                span,
            )
            .with_param("namespace", call.namespace.as_str());
            if let Some(hint) = format_did_you_mean(&suggestions) {
                diag = diag
                    .with_hint(hint)
                    .with_param("didYouMean", suggestions)
                    .with_fix(FixKind::RenameReference);
            }
            self.diagnostics.push(diag);
            return;
        }
        let Some(effect) = effects.get(&call.namespace, &call.member) else {
            let suggestions = suggest(
                &call.member,
                effects
                    .in_namespace(&call.namespace)
                    .map(|d| d.name.member()),
            );
            let mut diag = Diagnostic::error(
                "E021",
                format!(
                    "`{}` has no operation named `{}`",
                    call.namespace, call.member
                ),
                span,
            )
            .with_param("namespace", call.namespace.as_str())
            .with_param("member", call.member.as_str());
            if let Some(hint) = format_did_you_mean(&suggestions) {
                diag = diag
                    .with_hint(hint)
                    .with_param("didYouMean", suggestions)
                    .with_fix(FixKind::RenameReference);
            }
            self.diagnostics.push(diag);
            return;
        };

        // The inputs the call gives, by name, where that can be read from how it is written:
        // the declaration's positional names, or the keys of a map literal.
        let limit = effect.positional.len().max(1);
        if call.args.len() > limit {
            let takes = if effect.positional.is_empty() {
                "one map of inputs".to_string()
            } else {
                format!(
                    "{} ({})",
                    effect.positional.len(),
                    effect.positional.join(", ")
                )
            };
            self.diagnostics.push(
                Diagnostic::error(
                    "E023",
                    format!(
                        "`{}/{}` takes {takes}, and is given {} arguments",
                        call.invoke_alias,
                        call.member,
                        call.args.len()
                    ),
                    span,
                )
                .with_param("effect", format!("{}/{}", call.namespace, call.member))
                .with_param("takes", limit)
                .with_param("given", call.args.len()),
            );
            return;
        }
        let given: Option<Vec<(&str, &Spanned<Expr>)>> = if effect.positional.is_empty() {
            match call.args.first().map(|arg| &arg.node) {
                None => Some(Vec::new()),
                Some(Expr::Map(entries)) => Some(
                    entries
                        .iter()
                        .map(|(key, value)| {
                            let name = match &key.node {
                                MapKey::Keyword(name) | MapKey::Str(name) => name.as_str(),
                            };
                            (name, value)
                        })
                        .collect(),
                ),
                Some(
                    Expr::Nil
                    | Expr::Bool(_)
                    | Expr::Int(_)
                    | Expr::BigInt(_)
                    | Expr::Float(_)
                    | Expr::Str(_)
                    | Expr::Keyword(_)
                    | Expr::Vector(_)
                    | Expr::Set(_),
                ) => {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E023",
                            format!(
                                "`{}/{}` takes one map of inputs, and is given a value that is not a map",
                                call.invoke_alias, call.member
                            ),
                            call.args[0].span,
                        )
                        .with_param("effect", format!("{}/{}", call.namespace, call.member))
                        .with_param("takes", 1)
                        .with_param("given", 1),
                    );
                    return;
                }
                // Inputs computed when the call runs: nothing to check here.
                Some(_) => None,
            }
        } else {
            Some(
                effect
                    .positional
                    .iter()
                    .map(String::as_str)
                    .zip(&call.args)
                    .collect(),
            )
        };
        let Some(given) = given else {
            return;
        };
        let input = |name: &str| given.iter().find(|(key, _)| *key == name).map(|(_, v)| *v);
        for field in effect.signature.required_inputs() {
            if input(&field.name).is_none() {
                self.diagnostics.push(
                    Diagnostic::error(
                        "E022",
                        format!(
                            "`{}/{}` requires the input `{}`, and is not given it",
                            call.invoke_alias, call.member, field.name
                        ),
                        span,
                    )
                    .with_param("effect", format!("{}/{}", call.namespace, call.member))
                    .with_param("input", field.name.as_str())
                    .with_fix(FixKind::AddInput),
                );
            }
        }

        // A call that starts another run.
        if let Some(starts) = &effect.starts_run {
            if scope.in_loop
                && let Some(label) = input(&starts.label_input)
                && is_constant(&label.node)
            {
                self.diagnostics.push(Diagnostic::warning(
                    "W074",
                    "a run started in a loop with a constant label: each iteration's run has the same label",
                    label.span,
                ));
            }
            if let Some(target) = input(&starts.target_input)
                && !is_constant(&target.node)
            {
                self.diagnostics.push(Diagnostic::warning(
                    "W077",
                    "what this call starts is not a literal, so it can only be checked when the call runs",
                    target.span,
                ));
            }
        }
    }

    /// Check a duration/timeout expression and, if constant, verify it is a positive integer.
    /// Returns `Some(ms)` when statically known to be a positive `u64`.
    fn check_positive_duration_expr(
        &mut self,
        expr: &Spanned<Expr>,
        label: &str,
        env: &HashSet<String>,
        scope: &ScopeContext,
        must_be_pure: bool,
    ) -> Option<u64> {
        self.check_expr(expr, env, scope, must_be_pure);
        let val = fold_constant(&expr.node)?;
        match (val.as_i64(), val.as_u64()) {
            (Some(n), _) if n > 0 => Some(n as u64),
            (None, Some(n)) if n > 0 => Some(n),
            (Some(n), _) => {
                self.diagnostics.push(
                    Diagnostic::error(
                        "E147",
                        format!("{label} must be a whole number above 0, and is {n}"),
                        expr.span,
                    )
                    .with_param("what", label)
                    .with_param("value", n),
                );
                None
            }
            _ => {
                self.diagnostics.push(
                    Diagnostic::error(
                        "E147",
                        format!("{label} must be a whole number above 0, and is `{val}`"),
                        expr.span,
                    )
                    .with_param("what", label)
                    .with_param("value", val.clone()),
                );
                None
            }
        }
    }
}

/// Whether an expression reads nothing that is known only when the program runs: no input,
/// no local and no effect.
fn is_constant(expr: &Expr) -> bool {
    !contains_any_path(expr) && !expr.is_effectful()
}

/// The value of a constant that can be folded: a literal, or an operator on folded values
/// that gives a number, a text, a boolean or nil. Nothing is evaluated beyond that: a
/// collection, a binding, a function and a loop are not folded, and such a constant is known
/// only when the program runs.
///
/// An expression that reads an input or a local, or makes an effect, has none. The operators
/// are the runtime's own functions, so a folded value is what the compiled program gives.
/// An embedder's checks of a value written in a call's options or inputs use this.
pub fn fold_constant(expr: &Expr) -> Option<Value> {
    if !is_constant(expr) {
        return None;
    }
    let ir = lower_pure_expr(expr, &EvalContext::default()).ok()?;
    encode(&fold(&ir)?).ok()
}

fn fold(ir: &PureExprIr) -> Option<RValue> {
    let folded = match ir {
        PureExprIr::Lit { value } => decode_literal(value).ok()?,
        PureExprIr::Kw { name } => RValue::Str(name.clone().into()),
        PureExprIr::Big { digits } => RValue::BigInt(digits.parse().ok()?),
        // The one operator that makes a collection of any size from numbers: it is not run
        // to find that its result is not a scalar.
        PureExprIr::Call {
            op: PureExprOp::Range,
            ..
        } => return None,
        PureExprIr::Call { op, args } => {
            let args = args.iter().map(fold).collect::<Option<Vec<_>>>()?;
            op.rt_op().apply(args).ok()?
        }
        _ => return None,
    };
    let scalar = matches!(
        folded,
        RValue::Nil
            | RValue::Bool(_)
            | RValue::Long(_)
            | RValue::BigInt(_)
            | RValue::Double(_)
            | RValue::Str(_)
    );
    scalar.then_some(folded)
}

fn contains_any_path(expr: &Expr) -> bool {
    match expr {
        Expr::Var(_) => true,
        Expr::Nil
        | Expr::Bool(_)
        | Expr::Int(_)
        | Expr::BigInt(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Keyword(_) => false,
        Expr::Vector(items) | Expr::Set(items) => items.iter().any(|i| contains_any_path(&i.node)),
        Expr::Map(entries) => entries.iter().any(|(_, v)| contains_any_path(&v.node)),
        Expr::KeywordLookup {
            target, default, ..
        } => {
            contains_any_path(&target.node)
                || default.as_ref().is_some_and(|d| contains_any_path(&d.node))
        }
        Expr::PureCall { args, .. } => args.iter().any(|a| contains_any_path(&a.node)),
        _ => true,
    }
}

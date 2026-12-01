// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Static analyzer, `step_context_rules` enforcer, and terminal-error collector for Runtara Lisp.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::Value;

use crate::agent_meta::{AgentCatalog, canonical_agent_id};
use crate::step_context_rules::{
    CONTROL_START_CAPABILITY_ID, CONTROL_START_RUN_LABEL_FIELD, CONTROL_START_WORKFLOW_ID_FIELD,
    OperationScopedKind, SUSPEND_DEADLINE_MARGIN_MS, StepContext, step_context_rule,
};
use crate::{ErrorCategory, ErrorSeverity, TerminalErrorInfo};

use super::ast::*;
use super::eval::{EvalContext, eval_pure_expr};
use super::span::{Diagnostic, Span, Spanned};

/// Validate a parsed `LispWorkflow`, optionally checking agent capabilities against `catalog`.
pub fn validate_workflow(wf: &LispWorkflow, catalog: Option<&AgentCatalog>) -> Vec<Diagnostic> {
    let mut v = Validator {
        wf,
        catalog,
        diagnostics: Vec::new(),
    };
    v.validate();
    v.diagnostics
        .extend(super::boundary_lints::boundary_lints(wf));
    if !v.diagnostics.is_empty() {
        let view = super::flow_projection::project_flow_graph(wf, None);
        super::flow_projection::attach_diagnostic_node_ids(&mut v.diagnostics, &view.nodes);
    }
    v.diagnostics
}

/// Collect all terminal `Error` steps reachable in `wf` (including `split`, `while`,
/// `catch` handlers, and `wait-for-signal` `:on-wait` clauses).
pub fn get_terminal_errors(wf: &LispWorkflow) -> Vec<TerminalErrorInfo> {
    let mut out = Vec::new();
    collect_terminal_errors(&wf.body, None, false, false, &mut out);
    out
}

fn collect_terminal_errors(
    expr: &Spanned<Expr>,
    binding_name: Option<&str>,
    from_subgraph: bool,
    caught_by_catch_all: bool,
    out: &mut Vec<TerminalErrorInfo>,
) {
    match &expr.node {
        Expr::Error(e) => {
            if !caught_by_catch_all {
                let step_id =
                    e.id.as_deref()
                        .or(binding_name)
                        .unwrap_or("error")
                        .to_string();
                let message = match &e.message.node {
                    Expr::Str(s) => s.clone(),
                    other => super::format::format_expr(other),
                };
                out.push(TerminalErrorInfo {
                    step_id,
                    step_name: e.name.clone(),
                    code: e.code.clone(),
                    message,
                    category: match e.category {
                        ErrorCategory::Transient => "transient".to_string(),
                        ErrorCategory::Permanent => "permanent".to_string(),
                    },
                    severity: match e.severity.unwrap_or_default() {
                        ErrorSeverity::Info => "info".to_string(),
                        ErrorSeverity::Warning => "warning".to_string(),
                        ErrorSeverity::Error => "error".to_string(),
                        ErrorSeverity::Critical => "critical".to_string(),
                    },
                    from_subgraph,
                });
            }
        }
        Expr::Let { bindings, body } => {
            for b in bindings {
                collect_terminal_errors(
                    &b.value,
                    b.pattern.single_name(),
                    from_subgraph,
                    caught_by_catch_all,
                    out,
                );
            }
            collect_terminal_errors(body, binding_name, from_subgraph, caught_by_catch_all, out);
        }
        Expr::Do(exprs) => {
            for e in exprs {
                collect_terminal_errors(e, None, from_subgraph, caught_by_catch_all, out);
            }
        }
        Expr::Parallel { branches } => {
            for b in branches {
                collect_terminal_errors(
                    &b.value,
                    Some(&b.name.node),
                    from_subgraph,
                    caught_by_catch_all,
                    out,
                );
            }
        }
        Expr::If {
            then_branch,
            else_branch,
            ..
        } => {
            collect_terminal_errors(
                then_branch,
                binding_name,
                from_subgraph,
                caught_by_catch_all,
                out,
            );
            if let Some(el) = else_branch {
                collect_terminal_errors(el, binding_name, from_subgraph, caught_by_catch_all, out);
            }
        }
        Expr::Case {
            arms, else_branch, ..
        } => {
            for (_, arm) in arms {
                collect_terminal_errors(arm, binding_name, from_subgraph, caught_by_catch_all, out);
            }
            if let Some(el) = else_branch {
                collect_terminal_errors(el, binding_name, from_subgraph, caught_by_catch_all, out);
            }
        }
        Expr::Cond { arms, else_branch } => {
            for (_, arm) in arms {
                collect_terminal_errors(arm, binding_name, from_subgraph, caught_by_catch_all, out);
            }
            if let Some(el) = else_branch {
                collect_terminal_errors(el, binding_name, from_subgraph, caught_by_catch_all, out);
            }
        }
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            let body_caught = caught_by_catch_all || else_branch.is_some();
            collect_terminal_errors(body, None, from_subgraph, body_caught, out);
            for (_, handler) in catch_arms {
                collect_terminal_errors(
                    handler,
                    binding_name,
                    from_subgraph,
                    caught_by_catch_all,
                    out,
                );
            }
            if let Some(el) = else_branch {
                collect_terminal_errors(el, binding_name, from_subgraph, caught_by_catch_all, out);
            }
        }
        Expr::Split(s) => {
            collect_terminal_errors(&s.body, None, true, caught_by_catch_all, out);
        }
        Expr::Loop(l) => {
            collect_terminal_errors(&l.body, None, true, caught_by_catch_all, out);
        }
        Expr::WaitForSignal(w) => {
            if let Some(ow) = &w.on_wait {
                collect_terminal_errors(&ow.body, None, true, caught_by_catch_all, out);
            }
        }
        _ => {}
    }
}

#[derive(Debug, Clone)]
struct ScopeContext {
    durable: bool,
    in_loop: bool,
    in_parallel_split: bool,
    in_parallel_block: bool,
    in_enclosing_retry: bool,
    in_catch_depth: usize,
    in_on_wait: bool,
}

struct Validator<'a> {
    wf: &'a LispWorkflow,
    catalog: Option<&'a AgentCatalog>,
    diagnostics: Vec<Diagnostic>,
}

impl<'a> Validator<'a> {
    fn validate(&mut self) {
        self.validate_requires();
        self.validate_variables();
        self.validate_helpers();
        self.validate_schema_conditions(&self.wf.inputs);
        self.validate_schema_conditions(&self.wf.outputs);
        self.validate_schema_conditions(&self.wf.state);
        self.validate_state_settings();

        let scope = ScopeContext {
            durable: self.wf.durable.unwrap_or(true),
            in_loop: false,
            in_parallel_split: false,
            in_parallel_block: false,
            in_enclosing_retry: false,
            in_catch_depth: 0,
            in_on_wait: false,
        };
        let mut env: HashSet<String> = HashSet::new();
        match &self.wf.run_params.data {
            DataParam::Wildcard => {}
            DataParam::Ident(name) => {
                env.insert(name.clone());
            }
            DataParam::Destructured { keys, defaults } => {
                for def in defaults.values() {
                    self.check_expr(def, None, &env, &scope, &mut HashMap::new(), true);
                }
                for k in keys {
                    env.insert(k.clone());
                }
            }
        }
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
        let mut checkpoint_ids: HashMap<String, Span> = HashMap::new();
        self.check_expr(
            &self.wf.body,
            None,
            &env,
            &scope,
            &mut checkpoint_ids,
            false,
        );
        self.check_variable_reads();
    }

    /// Every `(:name variables)` the workflow reads names a declared variable
    /// or a runtime one (`_instance_id`, `_item`, …): an undeclared one is
    /// always nil, which is a typo or a missing declaration.
    fn check_variable_reads(&mut self) {
        let (binding, prefix): (&str, &[&str]) = match &self.wf.run_params.ctx {
            Some(CtxParam::Destructured(keys)) if keys.iter().any(|k| k == "variables") => {
                ("variables", &[])
            }
            Some(CtxParam::Ident(name)) => (name.as_str(), &["variables"]),
            _ => return,
        };
        let analysis = super::dataflow::analyze_dataflow(self.wf);
        let view = super::flow_projection::project_flow_graph(self.wf, None);
        let mut reported = HashSet::new();
        for (node_id, reads) in &analysis.reads_by_node {
            for read in reads {
                if read.kind != super::dataflow::DataFlowKind::WorkflowInput
                    || read.binding != binding
                    || read.path.len() <= prefix.len()
                    || !read.path.iter().zip(prefix).all(|(a, b)| a == b)
                {
                    continue;
                }
                let name = &read.path[prefix.len()];
                if self.wf.variables.contains_key(name)
                    || crate::is_runtime_variable_name(name)
                    || !reported.insert(name.clone())
                {
                    continue;
                }
                let span = view
                    .nodes
                    .iter()
                    .find(|n| &n.id == node_id)
                    .map(|n| {
                        Span::new(
                            n.span.start,
                            n.span.end,
                            n.span.start_line,
                            n.span.start_col,
                        )
                    })
                    .unwrap_or_default();
                let declared: Vec<&str> = self.wf.variables.keys().map(String::as_str).collect();
                self.diagnostics.push(
                    Diagnostic::error(
                        "L043",
                        format!("variable `{name}` is not declared in `:variables`"),
                        span,
                    )
                    .with_hint(if declared.is_empty() {
                        format!("declare it: `(def config {{:variables {{:{name} {{:type :string :value ...}}}}}})`")
                    } else {
                        format!("declared variables: {}", declared.join(", "))
                    }),
                );
            }
        }
    }

    fn validate_helpers(&mut self) {
        for helper in &self.wf.helpers {
            let mut helper_env: HashSet<String> = helper
                .params
                .iter()
                .filter(|p| p.node != "_")
                .map(|p| p.node.clone())
                .collect();
            self.check_pure_paths(&helper.body, &mut helper_env, None);
        }
    }

    fn validate_requires(&mut self) {
        let Some(catalog) = self.catalog else {
            return;
        };
        for req in &self.wf.requires {
            if matches!(req.kind, RequireKind::Agent) && catalog.agent(&req.namespace).is_none() {
                self.diagnostics.push(
                    Diagnostic::error(
                        "E020",
                        format!("required agent `{}` is not in the agent catalog", req.namespace),
                        req.span,
                    )
                    .with_hint("check that the matching `<namespace>.wasm` + `<namespace>.meta.json` exists in `--agents-dir`"),
                );
            }
        }
    }

    fn validate_variables(&mut self) {
        for (name, var) in &self.wf.variables {
            if crate::is_runtime_variable_name(name) {
                self.diagnostics.push(
                    Diagnostic::error(
                        "E137",
                        format!(
                            "variable `{name}` is a runtime-owned binding and would shadow the value the runtime sets"
                        ),
                        self.wf.span,
                    )
                    .with_hint("rename the variable"),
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
                self.diagnostics.push(Diagnostic::error(
                    "E150",
                    format!(
                        "variable `{name}` value does not match declared type :{}",
                        var.var_type.as_str()
                    ),
                    self.wf.span,
                ));
            }
        }
    }

    /// A `:state` field's form settings do nothing: state starts empty and
    /// steps write it (W081, as the save of a JSON graph warned).
    fn validate_state_settings(&mut self) {
        for (name, field) in &self.wf.state {
            let mut settings = Vec::new();
            if field.required {
                settings.push(":required");
            }
            if field.default.is_some() {
                settings.push(":default");
            }
            if field.visible_when.is_some() {
                settings.push(":visible-when");
            }
            if field.required_when.is_some() {
                settings.push(":required-when");
            }
            if !settings.is_empty() {
                self.diagnostics.push(
                    Diagnostic::warning(
                        "W081",
                        format!(
                            "state field '{name}' sets {}, which has no effect: state starts empty and is written by steps",
                            settings.join(", ")
                        ),
                        self.wf.span,
                    )
                    .with_hint("remove the setting"),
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
            if let Some(items) = &field.items
                && let Some(props) = &items.properties
            {
                self.validate_schema_conditions(props);
            }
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
            self.diagnostics.push(Diagnostic::error(
                "L030",
                format!("schema field `{field_name}` {kind} expression must be pure"),
                cond.body.span,
            ));
            return;
        }
        let mut scope_env = HashSet::new();
        scope_env.insert(cond.param.node.clone());
        self.check_pure_paths(
            &cond.body,
            &mut scope_env,
            Some((&cond.param.node, siblings)),
        );
        if cond.to_field_condition().is_none() {
            self.diagnostics.push(
                Diagnostic::warning(
                    "L042",
                    format!(
                        "schema field `{field_name}` {kind} is not checked when the value is submitted: \
                         only a comparison of one sibling field with a literal is"
                    ),
                    cond.body.span,
                )
                .with_hint(format!(
                    "write it as `(fn [{p}] (= (:sibling {p}) value))`, `(not= ...)`, or `(fn [{p}] (:sibling {p}))`",
                    p = cond.param.node
                )),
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
            Expr::Path(p) => {
                if !env.contains(&p.root) {
                    let hint = if let Some((param, _)) = form_param {
                        format!(
                            "reference the predicate parameter `{param}` via `(:field {param})`"
                        )
                    } else {
                        "bind variables in `(defn run [{:keys [data]}])` or `(let [...])`".into()
                    };
                    self.diagnostics.push(
                        Diagnostic::error(
                            "L031",
                            format!("unbound symbol `{}`", p.to_dotted()),
                            expr.span,
                        )
                        .with_hint(hint),
                    );
                }
            }
            Expr::KeywordLookup {
                key,
                target,
                default,
            } => {
                if let Some((param, siblings)) = form_param
                    && let Expr::Path(p) = &target.node
                    && p.root == param
                    && !siblings.contains(key)
                {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "L031",
                            format!("unknown schema sibling field `:{key}` on `{param}`"),
                            expr.span,
                        )
                        .with_hint("reference a sibling field declared in the same schema map"),
                    );
                }
                self.check_pure_paths(target, env, form_param);
                if let Some(def) = default {
                    self.check_pure_paths(def, env, form_param);
                }
            }
            Expr::Vector(items) | Expr::Set(items) => {
                for i in items {
                    self.check_pure_paths(i, env, form_param);
                }
            }
            Expr::Map(entries) => {
                for (_, v) in entries {
                    self.check_pure_paths(v, env, form_param);
                }
            }
            Expr::PureCall { args, .. } | Expr::HelperCall { args, .. } => {
                for a in args {
                    self.check_pure_paths(a, env, form_param);
                }
            }
            Expr::Coll {
                op,
                params,
                body,
                collection,
                init,
            } => {
                if let Some(i) = init {
                    self.check_pure_paths(i, env, form_param);
                }
                self.check_pure_paths(collection, env, form_param);
                let mut child = env.clone();
                child.extend(coll_params_in_scope(op, params));
                self.check_pure_paths(body, &mut child, form_param);
            }
            Expr::Let { bindings, body } => {
                let mut child = env.clone();
                for b in bindings {
                    self.check_pure_paths(&b.value, &mut child, form_param);
                    for def in b.pattern.default_exprs() {
                        self.check_pure_paths(def, &mut child, form_param);
                    }
                    for name in b.pattern.bound_names() {
                        child.insert(name.to_string());
                    }
                }
                self.check_pure_paths(body, &mut child, form_param);
            }
            Expr::If {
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
            _ => {}
        }
    }

    fn check_expr(
        &mut self,
        expr: &Spanned<Expr>,
        binding_name: Option<&str>,
        env: &HashSet<String>,
        scope: &ScopeContext,
        checkpoint_ids: &mut HashMap<String, Span>,
        must_be_pure: bool,
    ) {
        if must_be_pure && expr.node.is_effectful() {
            self.diagnostics.push(
                Diagnostic::error(
                    "L030",
                    "effectful expression is not allowed in a pure position (a callback of `filter`/`sort-by`/`reduce`, a condition, a helper, or a value computed from other values)",
                    expr.span,
                )
                .with_hint(
                    "bind the effectful call first, `(let [x (wf/...)] ...)`, and use `x` here",
                ),
            );
            return;
        }

        // Register durable step ID if this is an effectful step form.
        if expr.node.is_effect_step() {
            let resolved_id = expr.node.explicit_id().or(binding_name).map(str::to_string);
            if expr.node.keeps_checkpoint() {
                match resolved_id {
                    None => {
                        self.diagnostics.push(
                            Diagnostic::error(
                                "L032",
                                "checkpointed step requires a `let`/`parallel` binding name or explicit `:id \"...\"`",
                                expr.span,
                            )
                            .with_hint(
                                "bind the step in `(let [my-step (...)] ...)` or add `:id \"my-step\"`",
                            ),
                        );
                    }
                    Some(id) => {
                        if let Some(prev_span) = checkpoint_ids.insert(id.clone(), expr.span) {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    "E152",
                                    format!(
                                        "duplicate durable step id `{id}` at this execution position (first defined at {}:{})",
                                        prev_span.line, prev_span.col
                                    ),
                                    expr.span,
                                )
                                .with_hint("give each checkpointed step (including steps inside `:on-wait`) a unique binding name or `:id`"),
                            );
                        }
                    }
                }
            }
        }

        match &expr.node {
            Expr::Nil
            | Expr::Bool(_)
            | Expr::Int(_)
            | Expr::BigInt(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Keyword(_) => {}
            Expr::Path(p) => {
                if !env.contains(&p.root) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "L031",
                            format!("unbound symbol `{}`", p.to_dotted()),
                            expr.span,
                        )
                        .with_hint(
                            "bind `data`/`variables`/`run` in `(defn run [{:keys [data variables run]}])` or in an enclosing `let`/`fn`",
                        ),
                    );
                }
            }
            Expr::Vector(items) | Expr::Set(items) => {
                for item in items {
                    self.check_expr(item, None, env, scope, checkpoint_ids, must_be_pure);
                }
            }
            Expr::Map(entries) => {
                for (_, val) in entries {
                    self.check_expr(val, None, env, scope, checkpoint_ids, must_be_pure);
                }
            }
            Expr::KeywordLookup {
                target, default, ..
            } => {
                self.check_expr(target, None, env, scope, checkpoint_ids, true);
                if let Some(def) = default {
                    self.check_expr(def, None, env, scope, checkpoint_ids, true);
                }
            }
            Expr::PureCall { args, .. } | Expr::HelperCall { args, .. } => {
                for a in args {
                    self.check_expr(a, None, env, scope, checkpoint_ids, true);
                }
            }
            Expr::Coll {
                op,
                params,
                body,
                collection,
                init,
            } => {
                if let Some(i) = init {
                    self.check_expr(i, None, env, scope, checkpoint_ids, true);
                }
                self.check_expr(collection, None, env, scope, checkpoint_ids, true);
                let mut child_env = env.clone();
                child_env.extend(coll_params_in_scope(op, params));
                self.check_expr(body, None, &child_env, scope, checkpoint_ids, true);
            }
            Expr::Let { bindings, body } => {
                let mut child_env = env.clone();
                for b in bindings {
                    let b_name = b.pattern.single_name();
                    self.check_expr(
                        &b.value,
                        b_name,
                        &child_env,
                        scope,
                        checkpoint_ids,
                        must_be_pure,
                    );
                    for def in b.pattern.default_exprs() {
                        self.check_expr(def, None, &child_env, scope, checkpoint_ids, true);
                    }
                    for name in b.pattern.bound_names() {
                        child_env.insert(name.to_string());
                    }
                }
                self.check_expr(
                    body,
                    binding_name,
                    &child_env,
                    scope,
                    checkpoint_ids,
                    must_be_pure,
                );
            }
            Expr::Do(exprs) => {
                for (i, e) in exprs.iter().enumerate() {
                    let is_last = i + 1 == exprs.len();
                    self.check_expr(
                        e,
                        if is_last { binding_name } else { None },
                        env,
                        scope,
                        checkpoint_ids,
                        must_be_pure,
                    );
                }
            }
            Expr::Parallel { branches } => {
                let mut par_scope = scope.clone();
                par_scope.in_parallel_block = true;
                let mut seen_names = HashSet::new();
                for b in branches {
                    if !seen_names.insert(b.name.node.clone()) {
                        self.diagnostics.push(Diagnostic::error(
                            "L033",
                            format!("duplicate branch `:{}` in a parallel block", b.name.node),
                            b.name.span,
                        ));
                    }
                    // Parallel branches cannot reference sibling parallel branches.
                    self.check_expr(
                        &b.value,
                        Some(&b.name.node),
                        env,
                        &par_scope,
                        checkpoint_ids,
                        false,
                    );
                }
            }
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.check_expr(cond, None, env, scope, checkpoint_ids, true);
                self.check_expr(
                    then_branch,
                    binding_name,
                    env,
                    scope,
                    checkpoint_ids,
                    must_be_pure,
                );
                if let Some(el) = else_branch {
                    self.check_expr(el, binding_name, env, scope, checkpoint_ids, must_be_pure);
                }
            }
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                self.check_expr(scrutinee, None, env, scope, checkpoint_ids, true);
                for (_, arm) in arms {
                    self.check_expr(arm, binding_name, env, scope, checkpoint_ids, must_be_pure);
                }
                if let Some(el) = else_branch {
                    self.check_expr(el, binding_name, env, scope, checkpoint_ids, must_be_pure);
                }
            }
            Expr::Cond { arms, else_branch } => {
                for (test, arm) in arms {
                    self.check_expr(test, None, env, scope, checkpoint_ids, true);
                    self.check_expr(arm, binding_name, env, scope, checkpoint_ids, must_be_pure);
                }
                if let Some(el) = else_branch {
                    self.check_expr(el, binding_name, env, scope, checkpoint_ids, must_be_pure);
                }
            }
            Expr::Try {
                body,
                error_var,
                catch_arms,
                else_branch,
            } => {
                self.check_expr(body, None, env, scope, checkpoint_ids, false);
                let mut catch_scope = scope.clone();
                catch_scope.in_catch_depth += 1;
                if catch_scope.in_catch_depth > 4 {
                    self.diagnostics.push(Diagnostic::error(
                        "E149",
                        "nested `catch` handlers may not exceed depth 4",
                        expr.span,
                    ));
                }
                let mut catch_env = env.clone();
                catch_env.insert(error_var.node.clone());
                for (cond, handler) in catch_arms {
                    self.check_expr(cond, None, &catch_env, &catch_scope, checkpoint_ids, true);
                    self.check_expr(
                        handler,
                        binding_name,
                        &catch_env,
                        &catch_scope,
                        checkpoint_ids,
                        false,
                    );
                }
                if let Some(el) = else_branch {
                    self.check_expr(
                        el,
                        binding_name,
                        &catch_env,
                        &catch_scope,
                        checkpoint_ids,
                        false,
                    );
                }
            }
            Expr::Agent(a) => self.check_agent(a, expr.span, env, scope, checkpoint_ids),
            Expr::AiAgent(a) => self.check_ai_agent(a, expr.span, env, scope, checkpoint_ids),
            Expr::EmbedWorkflow(e) => {
                for val in e.input.values() {
                    self.check_expr(val, None, env, scope, checkpoint_ids, true);
                }
                if let Some(t) = &e.timeout_ms {
                    self.check_positive_duration_expr(t, ":timeout-ms", env, scope, checkpoint_ids);
                }
            }
            Expr::Split(s) => {
                self.check_expr(&s.collection, None, env, scope, checkpoint_ids, true);
                if let Some(t) = &s.timeout_ms {
                    self.check_positive_duration_expr(t, ":timeout-ms", env, scope, checkpoint_ids);
                }
                self.validate_schema_conditions(&s.input_schema);
                self.validate_schema_conditions(&s.output_schema);
                let mut body_scope = scope.clone();
                body_scope.in_loop = true;
                if matches!(s.parallelism, Some(Parallelism::Unlimited))
                    || matches!(s.parallelism, Some(Parallelism::Bounded(n)) if n.get() > 1)
                {
                    body_scope.in_parallel_split = true;
                }
                if s.max_retries.unwrap_or(0) > 0 {
                    body_scope.in_enclosing_retry = true;
                }
                if let Some(d) = s.durable {
                    body_scope.durable = d;
                }
                let mut body_env = env.clone();
                body_env.insert(s.item_var.node.clone());
                if let Some(idx) = &s.index_var {
                    body_env.insert(idx.node.clone());
                }
                // Split body gets its own per-iteration checkpoint namespace.
                let mut nested_ids = HashMap::new();
                self.check_expr(
                    &s.body,
                    None,
                    &body_env,
                    &body_scope,
                    &mut nested_ids,
                    false,
                );
            }
            Expr::Loop(l) => {
                let mut loop_env = env.clone();
                for b in &l.bindings {
                    self.check_expr(&b.value, None, &loop_env, scope, checkpoint_ids, true);
                    for name in b.pattern.bound_names() {
                        loop_env.insert(name.to_string());
                    }
                }
                if let Some(t) = &l.timeout_ms {
                    self.check_positive_duration_expr(t, ":timeout-ms", env, scope, checkpoint_ids);
                }
                let mut body_scope = scope.clone();
                body_scope.in_loop = true;
                if let Some(d) = l.durable {
                    body_scope.durable = d;
                }
                let mut nested_ids = HashMap::new();
                self.check_expr(
                    &l.body,
                    None,
                    &loop_env,
                    &body_scope,
                    &mut nested_ids,
                    false,
                );
            }
            // A `recur` argument may be a step: it runs, then the next iteration starts.
            Expr::Recur(args) => {
                for a in args {
                    self.check_expr(a, None, env, scope, checkpoint_ids, false);
                }
            }
            Expr::Delay(d) => {
                self.check_positive_duration_expr(
                    &d.duration_ms,
                    "delay duration",
                    env,
                    scope,
                    checkpoint_ids,
                );
                if !scope.durable {
                    self.diagnostics.push(Diagnostic::error(
                        "E145",
                        "`delay` requires a durable workflow/scope",
                        expr.span,
                    ));
                }
            }
            Expr::WaitForSignal(w) => {
                if let Some(t) = &w.timeout_ms {
                    self.check_positive_duration_expr(t, ":timeout-ms", env, scope, checkpoint_ids);
                }
                self.validate_schema_conditions(&w.response_schema);
                if let Some(act) = &w.action {
                    for val in act.correlation.values().chain(act.context.values()) {
                        self.check_expr(val, None, env, scope, checkpoint_ids, true);
                    }
                }
                // What a timed-out wait gives: a value, computed without steps.
                if let Some(t) = &w.on_timeout {
                    self.check_expr(t, None, env, scope, checkpoint_ids, true);
                }
                if let Some(ow) = &w.on_wait {
                    let mut ow_scope = scope.clone();
                    ow_scope.in_on_wait = true;
                    let mut ow_env = env.clone();
                    ow_env.insert(ow.signal_var.node.clone());
                    // on-wait runs at this WaitForSignal's position — shares checkpoint_ids (E152)!
                    self.check_expr(&ow.body, None, &ow_env, &ow_scope, checkpoint_ids, false);
                }
            }
            Expr::WaitForInstances(w) => {
                self.check_expr(&w.instance_ids, None, env, scope, checkpoint_ids, true);
                if let Some(dl) = &w.deadline_ms {
                    self.check_positive_duration_expr(
                        dl,
                        ":deadline-ms",
                        env,
                        scope,
                        checkpoint_ids,
                    );
                }
                self.check_operation_scoped_contexts(
                    OperationScopedKind::WaitForInstances,
                    scope,
                    None,
                    expr.span,
                );
            }
            Expr::SetState(s) => {
                if self.wf.state.is_empty() {
                    self.diagnostics.push(Diagnostic::error(
                        "E134",
                        "`set-state` used in a workflow without a `:state` schema",
                        expr.span,
                    ));
                } else {
                    for (field, val) in &s.values {
                        self.check_expr(val, None, env, scope, checkpoint_ids, true);
                        match self.wf.state.get(field) {
                            None => {
                                self.diagnostics.push(Diagnostic::error(
                                    "E135",
                                    format!("state field `{field}` is not declared in `:state`"),
                                    val.span,
                                ));
                            }
                            Some(declared) => {
                                if let Some(lit) = try_const_eval(&val.node)
                                    && let Err(issue) = crate::state::check_value_parts(
                                        field,
                                        declared.field_type.as_str(),
                                        declared.enum_values.as_deref(),
                                        declared.format.as_deref(),
                                        &lit,
                                    )
                                {
                                    self.diagnostics.push(Diagnostic::error(
                                        issue.code,
                                        issue.message,
                                        val.span,
                                    ));
                                }
                            }
                        }
                    }
                }
                if !scope.durable {
                    self.diagnostics.push(Diagnostic::warning(
                        "W082",
                        "`set-state` in a non-durable workflow keeps local state only",
                        expr.span,
                    ));
                }
            }
            Expr::GetState(_) => {
                if self.wf.state.is_empty() {
                    self.diagnostics.push(Diagnostic::error(
                        "E134",
                        "`get-state` used in a workflow without a `:state` schema",
                        expr.span,
                    ));
                }
                if !scope.durable {
                    self.diagnostics.push(Diagnostic::warning(
                        "W082",
                        "`get-state` in a non-durable workflow reads local state only",
                        expr.span,
                    ));
                }
            }
            Expr::Journal(j) => {
                if let Some(bound) = &j.bound {
                    self.check_expr(bound, None, env, scope, checkpoint_ids, true);
                }
            }
            Expr::Log(l) => {
                self.check_expr(&l.message, None, env, scope, checkpoint_ids, true);
                for val in l.context.values() {
                    self.check_expr(val, None, env, scope, checkpoint_ids, true);
                }
            }
            Expr::Error(e) => {
                self.check_expr(&e.message, None, env, scope, checkpoint_ids, true);
                for val in e.context.values() {
                    self.check_expr(val, None, env, scope, checkpoint_ids, true);
                }
            }
        }
    }

    fn check_agent(
        &mut self,
        a: &AgentExpr,
        span: Span,
        env: &HashSet<String>,
        scope: &ScopeContext,
        checkpoint_ids: &mut HashMap<String, Span>,
    ) {
        if let Some(conn) = &a.connection {
            self.check_expr(conn, None, env, scope, checkpoint_ids, true);
        }
        for val in a.input.values() {
            self.check_expr(val, None, env, scope, checkpoint_ids, true);
        }
        let literal_timeout = a.timeout_ms.as_deref().and_then(|t| {
            self.check_positive_duration_expr(t, ":timeout-ms", env, scope, checkpoint_ids)
        });

        let Some(catalog) = self.catalog else {
            return;
        };
        let Some(agent_info) = catalog.agent(&a.agent_id) else {
            self.diagnostics.push(Diagnostic::error(
                "E020",
                format!("unknown agent `{}`", a.agent_id),
                span,
            ));
            return;
        };
        let Some(cap) = catalog.capability(&a.agent_id, &a.capability_id) else {
            self.diagnostics.push(Diagnostic::error(
                "E021",
                format!(
                    "agent `{}` has no capability `{}`",
                    agent_info.id, a.capability_id
                ),
                span,
            ));
            return;
        };

        for field in &cap.inputs {
            if field.required
                && field.name != "_connection"
                && !(field.name == "timeout_ms" && a.timeout_ms.is_some())
                && !a.input.contains_key(&field.name)
            {
                self.diagnostics.push(Diagnostic::error(
                    "E022",
                    format!(
                        "missing required input `{}` for `{}/{}`",
                        field.name, a.agent_id, a.capability_id
                    ),
                    span,
                ));
            }
        }

        if let Some(kind) = OperationScopedKind::classify(catalog, &a.agent_id, &a.capability_id) {
            let mut effective_scope = scope.clone();
            if let Some(d) = a.durable {
                effective_scope.durable = d;
            }
            let timeout_opt = if a.timeout_ms.is_none() {
                None
            } else {
                // Dynamic timeout counts as present; literal timeout checked against margin.
                Some(literal_timeout.unwrap_or(u64::MAX))
            };
            self.check_operation_scoped_contexts(kind, &effective_scope, timeout_opt, span);

            // Control `start` specific checks (W074, W077).
            if canonical_agent_id(&a.agent_id) == crate::agent_meta::CONTROL_AGENT_ID
                && a.capability_id == CONTROL_START_CAPABILITY_ID
            {
                if scope.in_loop
                    && let Some(rl) = a.input.get(CONTROL_START_RUN_LABEL_FIELD)
                    && try_const_eval(&rl.node).is_some()
                {
                    self.emit_context_rule(StepContext::ConstantRunLabelInLoop, kind, rl.span);
                }
                if let Some(wf_id) = a.input.get(CONTROL_START_WORKFLOW_ID_FIELD)
                    && try_const_eval(&wf_id.node).is_none()
                {
                    self.emit_context_rule(StepContext::DynamicStartTarget, kind, wf_id.span);
                }
            }
        }
    }

    fn check_ai_agent(
        &mut self,
        a: &AiAgentExpr,
        span: Span,
        env: &HashSet<String>,
        scope: &ScopeContext,
        checkpoint_ids: &mut HashMap<String, Span>,
    ) {
        if let Some(conn) = &a.connection {
            self.check_expr(conn, None, env, scope, checkpoint_ids, true);
        }
        self.check_expr(&a.system, None, env, scope, checkpoint_ids, true);
        self.check_expr(&a.user, None, env, scope, checkpoint_ids, true);
        for opt in [
            a.model.as_deref(),
            a.temperature.as_deref(),
            a.max_tokens.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            self.check_expr(opt, None, env, scope, checkpoint_ids, true);
        }
        if let Some(t) = &a.timeout_ms {
            self.check_positive_duration_expr(t, ":timeout-ms", env, scope, checkpoint_ids);
        }
        self.validate_schema_conditions(&a.output_schema);
        if let Some(mem) = &a.memory {
            if let Some(conn) = &mem.connection {
                self.check_expr(conn, None, env, scope, checkpoint_ids, true);
            }
            self.check_expr(&mem.conversation_id, None, env, scope, checkpoint_ids, true);
            if let Some(catalog) = self.catalog
                && let Some(agent_info) = catalog.agent(&mem.agent_id)
            {
                for cap in &agent_info.capabilities {
                    if let Some(kind) =
                        OperationScopedKind::classify(catalog, &mem.agent_id, &cap.id)
                    {
                        self.emit_context_rule(StepContext::AiAgentMemory, kind, span);
                        break;
                    }
                }
            }
        }
        for server in a.mcp.values() {
            self.check_expr(&server.connection, None, env, scope, checkpoint_ids, true);
        }
        for tool in a.tools.values() {
            match tool {
                LispAiTool::Agent {
                    agent_id,
                    capability_id,
                    connection,
                    fixed_inputs,
                    timeout_ms,
                    ..
                } => {
                    if let Some(conn) = connection {
                        self.check_expr(conn, None, env, scope, checkpoint_ids, true);
                    }
                    for val in fixed_inputs.values() {
                        self.check_expr(val, None, env, scope, checkpoint_ids, true);
                    }
                    if let Some(t) = timeout_ms {
                        self.check_positive_duration_expr(
                            t,
                            ":timeout-ms",
                            env,
                            scope,
                            checkpoint_ids,
                        );
                    }
                    if let Some(catalog) = self.catalog {
                        if let Some(kind) =
                            OperationScopedKind::classify(catalog, agent_id, capability_id)
                        {
                            self.emit_context_rule(StepContext::AiAgentTool, kind, span);
                        } else if catalog.agent(agent_id).is_none() {
                            self.diagnostics.push(Diagnostic::error(
                                "E020",
                                format!("unknown agent `{agent_id}` in AI tool"),
                                span,
                            ));
                        } else if catalog.capability(agent_id, capability_id).is_none() {
                            self.diagnostics.push(Diagnostic::error(
                                "E021",
                                format!("unknown capability `{capability_id}` on agent `{agent_id}` in AI tool"),
                                span,
                            ));
                        }
                    }
                }
                LispAiTool::EmbedWorkflow {
                    fixed_inputs,
                    timeout_ms,
                    ..
                } => {
                    for val in fixed_inputs.values() {
                        self.check_expr(val, None, env, scope, checkpoint_ids, true);
                    }
                    if let Some(t) = timeout_ms {
                        self.check_positive_duration_expr(
                            t,
                            ":timeout-ms",
                            env,
                            scope,
                            checkpoint_ids,
                        );
                    }
                }
                LispAiTool::WaitForSignal {
                    timeout_ms,
                    response_schema,
                    action,
                    ..
                } => {
                    if let Some(t) = timeout_ms {
                        self.check_positive_duration_expr(
                            t,
                            ":timeout-ms",
                            env,
                            scope,
                            checkpoint_ids,
                        );
                    }
                    self.validate_schema_conditions(response_schema);
                    if let Some(act) = action {
                        for val in act.correlation.values().chain(act.context.values()) {
                            self.check_expr(val, None, env, scope, checkpoint_ids, true);
                        }
                    }
                }
            }
        }
    }

    fn check_operation_scoped_contexts(
        &mut self,
        kind: OperationScopedKind,
        scope: &ScopeContext,
        timeout_ms: Option<u64>,
        span: Span,
    ) {
        if !scope.durable {
            self.emit_context_rule(StepContext::NonDurable, kind, span);
        }
        match timeout_ms {
            None | Some(0) => self.emit_context_rule(StepContext::MissingTimeout, kind, span),
            Some(ms) if ms <= SUSPEND_DEADLINE_MARGIN_MS => {
                self.emit_context_rule(StepContext::TimeoutBelowDeadlineMargin, kind, span);
            }
            Some(_) => {}
        }
        if scope.in_catch_depth > 0 {
            self.emit_context_rule(StepContext::OnErrorRegion, kind, span);
        }
        if scope.in_on_wait {
            self.emit_context_rule(StepContext::OnWait, kind, span);
        }
        if scope.in_parallel_split {
            self.emit_context_rule(StepContext::ParallelSplit, kind, span);
        }
        if scope.in_parallel_block {
            self.emit_context_rule(StepContext::ParallelBranchGroup, kind, span);
        }
        if scope.in_enclosing_retry {
            self.emit_context_rule(StepContext::EnclosingRetry, kind, span);
        }
    }

    fn emit_context_rule(&mut self, context: StepContext, kind: OperationScopedKind, span: Span) {
        use crate::step_context_rules::ContextVerdict;
        let rule = step_context_rule(context);
        match rule.verdict(kind) {
            ContextVerdict::Allowed | ContextVerdict::NotApplicable => {}
            ContextVerdict::Rejected { code } => {
                self.diagnostics
                    .push(Diagnostic::error(code, rule.description, span));
            }
            ContextVerdict::Warned { code } | ContextVerdict::Serialized { code } => {
                self.diagnostics
                    .push(Diagnostic::warning(code, rule.description, span));
            }
        }
    }

    /// Check that a duration/timeout expression is pure and, if constant, is a positive integer.
    /// Returns `Some(ms)` when statically known to be a positive `u64`.
    fn check_positive_duration_expr(
        &mut self,
        expr: &Spanned<Expr>,
        label: &str,
        env: &HashSet<String>,
        scope: &ScopeContext,
        checkpoint_ids: &mut HashMap<String, Span>,
    ) -> Option<u64> {
        self.check_expr(expr, None, env, scope, checkpoint_ids, true);
        let val = try_const_eval(&expr.node)?;
        match val.as_i64() {
            Some(n) if n > 0 => Some(n as u64),
            Some(n) => {
                self.diagnostics.push(Diagnostic::error(
                    "E147",
                    format!("{label} must be a positive integer (> 0), got {n}"),
                    expr.span,
                ));
                None
            }
            None => {
                self.diagnostics.push(Diagnostic::error(
                    "E147",
                    format!("{label} must be a positive integer, got `{val}`"),
                    expr.span,
                ));
                None
            }
        }
    }
}

/// Evaluate an expression if it contains no runtime paths (`data`, `variables`, locals, etc.).
fn try_const_eval(expr: &Expr) -> Option<Value> {
    if contains_any_path(expr) || expr.is_effectful() {
        return None;
    }
    eval_pure_expr(expr, &EvalContext::default()).ok()
}

fn contains_any_path(expr: &Expr) -> bool {
    match expr {
        Expr::Path(_) => true,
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
        Expr::HelperCall { args, inlined, .. } => {
            args.iter().any(|a| contains_any_path(&a.node)) || contains_any_path(&inlined.node)
        }
        _ => true,
    }
}

/// The names a higher-order op's function binds for its body: its parameters, less `_`
/// (which `filter` and `group-by` bind as well).
fn coll_params_in_scope<'a>(
    op: &'a CollOp,
    params: &'a [Spanned<String>],
) -> impl Iterator<Item = String> + 'a {
    params
        .iter()
        .filter(move |p| p.node != "_" || matches!(op, CollOp::Filter | CollOp::GroupBy))
        .map(|p| p.node.clone())
}

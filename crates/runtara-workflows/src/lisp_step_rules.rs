// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Where a step of a workflow written in Runtara Lisp stands, and what
//! Runtara asks of it there.
//!
//! The language's analysis knows a call and its declaration. What a step may
//! not do where it stands is Runtara's: a step that suspends in a workflow
//! that is not durable, in a `try` handler or in a wait's `:on-wait`; a
//! control step among an AI agent's tools; state kept by a workflow whose
//! state is local. The rules for a step that suspends and for a control step
//! are the table in [`runtara_dsl::step_context_rules`]; a rule's code and
//! its text come from there.
//!
//! With them are the checks of what a step is given that need Runtara's
//! reading of the step: a duration that is written is above zero (E147), a
//! state value that is written fits its field, an AI agent's tool names an
//! agent that exists (E020, E021), no step stands among a step's values
//! (L030), `try` handlers nest four deep at most (E149), and a step in a
//! wait's `:on-wait` shares no id with one around the wait (E152).
//!
//! The steps are read from the tree as it is written, so nothing an
//! expansion makes (the `try` a wait's `:on-timeout` becomes) is taken for
//! what the author wrote.

use std::collections::HashMap;

use runtara_dsl::agent_meta::{AgentCatalog, CONTROL_AGENT_ID, canonical_agent_id};
use runtara_dsl::lisp_steps::model::{AgentExpr, AiAgentExpr, Await, Effect, LispAiTool, StepNode};
use runtara_dsl::lisp_steps::read::{on_wait_of, read_step};
use runtara_dsl::lisp_steps::settings::WorkflowSettings;
use runtara_dsl::step_context_rules::{
    CONTROL_START_CAPABILITY_ID, CONTROL_START_RUN_LABEL_FIELD, CONTROL_START_WORKFLOW_ID_FIELD,
    ContextVerdict, OperationScopedKind, SUSPEND_DEADLINE_MARGIN_MS, StepContext,
    step_context_rule,
};
use runtara_lisp::ast::{Expr, LispWorkflow, Parallelism};
use runtara_lisp::{Diagnostic, EvalContext, Span, Spanned, eval_pure_expr};
use serde_json::Value;

/// How deep `try` handlers may nest.
const MAX_HANDLER_DEPTH: usize = 4;

/// Where an expression stands.
#[derive(Debug, Clone)]
struct Scope {
    durable: bool,
    in_loop: bool,
    in_parallel_mapping: bool,
    in_futures: bool,
    handler_depth: usize,
    in_on_wait: bool,
    /// Which function's steps these are: the workflow's own, or one
    /// `:on-wait`'s. The language's analysis reports an id used twice within
    /// one; an id shared between two is reported here.
    ids_of: usize,
}

/// The ids of the steps at one position, each with where it was first used
/// and by which function's step.
type Ids = HashMap<String, (Span, usize)>;

struct Rules<'a> {
    settings: &'a WorkflowSettings,
    catalog: Option<&'a AgentCatalog>,
    found: Vec<Diagnostic>,
    on_waits: usize,
}

/// What `workflow`'s steps may not do where they stand, and what is worth a
/// warning there. With no catalog, nothing is known of a capability, so the
/// rules for a call of an agent are not applied.
pub(crate) fn steps_where_they_stand(
    workflow: &LispWorkflow,
    settings: &WorkflowSettings,
    catalog: Option<&AgentCatalog>,
) -> Vec<Diagnostic> {
    let mut rules = Rules {
        settings,
        catalog,
        found: Vec::new(),
        on_waits: 0,
    };
    let scope = Scope {
        durable: settings.durable.unwrap_or(true),
        in_loop: false,
        in_parallel_mapping: false,
        in_futures: false,
        handler_depth: 0,
        in_on_wait: false,
        ids_of: 0,
    };
    rules.walk(&workflow.body, None, &scope, &mut Ids::new());
    rules.found
}

impl Rules<'_> {
    fn walk(&mut self, expr: &Spanned<Expr>, bound_as: Option<&str>, scope: &Scope, ids: &mut Ids) {
        self.step_id(expr, bound_as, scope, ids);
        match &expr.node {
            Expr::Nil
            | Expr::Bool(_)
            | Expr::Int(_)
            | Expr::BigInt(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Keyword(_)
            | Expr::Path(_) => {}
            Expr::Vector(items) | Expr::Set(items) | Expr::Recur(items) => {
                for item in items {
                    self.walk(item, None, scope, ids);
                }
            }
            Expr::Map(entries) => {
                for (_, value) in entries {
                    self.walk(value, None, scope, ids);
                }
            }
            Expr::KeywordLookup {
                target, default, ..
            } => {
                self.walk(target, None, scope, ids);
                if let Some(default) = default {
                    self.walk(default, None, scope, ids);
                }
            }
            Expr::PureCall { args, .. } | Expr::HelperCall { args, .. } => {
                for arg in args {
                    self.walk(arg, None, scope, ids);
                }
            }
            Expr::Coll {
                body,
                collection,
                init,
                ..
            } => {
                if let Some(init) = init {
                    self.walk(init, None, scope, ids);
                }
                self.walk(collection, None, scope, ids);
                self.walk(body, None, scope, ids);
            }
            Expr::Let { bindings, body } => {
                for binding in bindings {
                    self.walk(&binding.value, binding.pattern.single_name(), scope, ids);
                }
                self.walk(body, bound_as, scope, ids);
            }
            Expr::Do(exprs) => {
                for (i, each) in exprs.iter().enumerate() {
                    let last = i + 1 == exprs.len();
                    self.walk(each, if last { bound_as } else { None }, scope, ids);
                }
            }
            Expr::Parallel { branches } => {
                let mut futures = scope.clone();
                futures.in_futures = true;
                for branch in branches {
                    self.walk(&branch.value, Some(&branch.name.node), &futures, ids);
                }
            }
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.walk(cond, None, scope, ids);
                self.walk(then_branch, bound_as, scope, ids);
                if let Some(else_branch) = else_branch {
                    self.walk(else_branch, bound_as, scope, ids);
                }
            }
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                self.walk(scrutinee, None, scope, ids);
                for (_, arm) in arms {
                    self.walk(arm, bound_as, scope, ids);
                }
                if let Some(else_branch) = else_branch {
                    self.walk(else_branch, bound_as, scope, ids);
                }
            }
            Expr::Cond { arms, else_branch } => {
                for (test, arm) in arms {
                    self.walk(test, None, scope, ids);
                    self.walk(arm, bound_as, scope, ids);
                }
                if let Some(else_branch) = else_branch {
                    self.walk(else_branch, bound_as, scope, ids);
                }
            }
            Expr::Try {
                body,
                catch_arms,
                else_branch,
                ..
            } => {
                self.walk(body, None, scope, ids);
                let mut handler = scope.clone();
                handler.handler_depth += 1;
                if handler.handler_depth > MAX_HANDLER_DEPTH {
                    self.found.push(Diagnostic::error(
                        "E149",
                        format!("nested `try` handlers may not exceed depth {MAX_HANDLER_DEPTH}"),
                        expr.span,
                    ));
                }
                for (test, arm) in catch_arms {
                    self.walk(test, None, &handler, ids);
                    self.walk(arm, bound_as, &handler, ids);
                }
                if let Some(else_branch) = else_branch {
                    self.walk(else_branch, bound_as, &handler, ids);
                }
            }
            Expr::Split(split) => {
                self.walk(&split.collection, None, scope, ids);
                let mut body = scope.clone();
                body.in_loop = true;
                if match split.parallelism {
                    Some(Parallelism::Unlimited) => true,
                    Some(Parallelism::Bounded(n)) => n.get() > 1,
                    None => false,
                } {
                    body.in_parallel_mapping = true;
                }
                // Each item's steps have ids of their own.
                self.walk(&split.body, None, &body, &mut Ids::new());
            }
            Expr::Loop(looped) => {
                for binding in &looped.bindings {
                    self.walk(&binding.value, None, scope, ids);
                }
                let mut body = scope.clone();
                body.in_loop = true;
                self.walk(&looped.body, None, &body, &mut Ids::new());
            }
            Expr::Fn { body, .. } => self.walk(body, None, scope, ids),
            Expr::Call(call) => {
                if let Ok(step) = read_step(call, expr.span) {
                    self.step(&step, expr.span, scope);
                }
                let on_wait = on_wait_of(call).map(|(_, body)| std::ptr::from_ref(body));
                let values = call
                    .args
                    .iter()
                    .chain(call.options.iter().map(|(_, value)| value));
                for value in values {
                    self.call_value(value, on_wait, scope, ids);
                }
            }
        }
    }

    /// An argument or an option of a call. A wait's `:on-wait` runs at the
    /// wait's own position: its steps keep the ids of the steps around it,
    /// and stand in an `:on-wait`.
    fn call_value(
        &mut self,
        value: &Spanned<Expr>,
        on_wait: Option<*const Spanned<Expr>>,
        scope: &Scope,
        ids: &mut Ids,
    ) {
        match &value.node {
            Expr::Fn { body, .. } if on_wait == Some(std::ptr::from_ref(&**body)) => {
                self.on_waits += 1;
                let mut inside = scope.clone();
                inside.in_on_wait = true;
                inside.ids_of = self.on_waits;
                self.walk(body, None, &inside, ids);
            }
            Expr::Map(entries) => {
                for (_, entry) in entries {
                    self.call_value(entry, on_wait, scope, ids);
                }
            }
            _ => self.walk(value, None, scope, ids),
        }
    }

    /// E152: a step that keeps a checkpoint in a wait's `:on-wait` and one
    /// around the wait may not share an id, nor may steps of two `:on-wait`s
    /// at one position. Two steps of one function sharing an id is the
    /// language's to report.
    fn step_id(
        &mut self,
        expr: &Spanned<Expr>,
        bound_as: Option<&str>,
        scope: &Scope,
        ids: &mut Ids,
    ) {
        let keeps_checkpoint = match &expr.node {
            Expr::Split(_) | Expr::Loop(_) => true,
            Expr::Call(call) => match read_step(call, expr.span) {
                Ok(StepNode::Effect(Effect::Log(log))) => log.breakpoint == Some(true),
                Ok(StepNode::Effect(Effect::Fail(fail))) => fail.breakpoint == Some(true),
                Ok(_) => true,
                Err(_) => false,
            },
            _ => false,
        };
        if !keeps_checkpoint {
            return;
        }
        let Some(id) = expr.node.explicit_id().or(bound_as) else {
            return;
        };
        let Some((first, ids_of)) = ids.insert(id.to_string(), (expr.span, scope.ids_of)) else {
            return;
        };
        if ids_of != scope.ids_of {
            self.found.push(
                Diagnostic::error(
                    "E152",
                    format!(
                        "duplicate durable step id `{id}` at this execution position (first defined at {}:{})",
                        first.line, first.col
                    ),
                    expr.span,
                )
                .with_hint("give each checkpointed step (including steps inside `:on-wait`) a unique binding name or `:id`"),
            );
        }
    }

    fn step(&mut self, step: &StepNode<Expr>, at: Span, scope: &Scope) {
        // L030: what a step is given is a value. A step among it is refused
        // here as it is in any other value: the lowering to a graph computes
        // a step's inputs without running steps. The lowering to a module
        // runs such a step as a step of its own, so nothing is refused there.
        let to_a_graph =
            crate::lisp_module::LispLowering::current() != crate::lisp_module::LispLowering::Module;
        for value in values_of(step) {
            if to_a_graph && value.node.is_effectful() {
                self.found.push(
                    Diagnostic::error(
                        "L030",
                        "effectful expression is not allowed in a pure position (a callback of `filter`/`sort-by`/`reduce`, a condition, a helper, or a value computed from other values)",
                        value.span,
                    )
                    .with_hint(
                        "bind the effectful call first, `(let [x (wf/...)] ...)`, and use `x` here",
                    ),
                );
            }
        }
        match step {
            StepNode::Effect(Effect::Agent(agent)) => self.agent(agent, at, scope),
            StepNode::Effect(Effect::AiAgent(agent)) => self.ai_agent(agent, at),
            StepNode::Effect(Effect::EmbedWorkflow(child)) => {
                if let Some(timeout) = &child.timeout_ms {
                    self.positive_duration(timeout, ":timeout-ms");
                }
            }
            StepNode::Await(Await::Delay(delay)) => {
                self.positive_duration(&delay.duration_ms, "delay duration");
            }
            StepNode::Await(Await::WaitForSignal(wait)) => {
                if let Some(timeout) = &wait.timeout_ms {
                    self.positive_duration(timeout, ":timeout-ms");
                }
            }
            StepNode::Await(Await::WaitForInstances(wait)) => {
                if let Some(deadline) = &wait.deadline_ms {
                    self.positive_duration(deadline, ":deadline-ms");
                }
                self.contexts(OperationScopedKind::WaitForInstances, scope, None, at);
            }
            StepNode::Effect(Effect::SetState(set)) => {
                for (field, value) in &set.values {
                    // A field the schema does not declare is E135, reported with
                    // the workflow's settings.
                    if let Some(declared) = self.settings.state.get(field)
                        && let Some(literal) = constant(&value.node)
                        && let Err(issue) = runtara_dsl::state::check_value_parts(
                            field,
                            declared.field_type.as_str(),
                            declared.enum_values.as_deref(),
                            declared.format.as_deref(),
                            &literal,
                        )
                    {
                        self.found
                            .push(Diagnostic::error(issue.code, issue.message, value.span));
                    }
                }
                if !scope.durable {
                    self.found.push(Diagnostic::warning(
                        "W082",
                        "`set-state` in a non-durable workflow keeps local state only",
                        at,
                    ));
                }
            }
            StepNode::Effect(Effect::GetState(_)) => {
                if !scope.durable {
                    self.found.push(Diagnostic::warning(
                        "W082",
                        "`get-state` in a non-durable workflow reads local state only",
                        at,
                    ));
                }
            }
            StepNode::Effect(Effect::Journal(_) | Effect::Log(_) | Effect::Fail(_)) => {}
        }
    }

    fn agent(&mut self, agent: &AgentExpr<Expr>, at: Span, scope: &Scope) {
        let literal_timeout = agent
            .timeout_ms
            .as_deref()
            .and_then(|timeout| self.positive_duration(timeout, ":timeout-ms"));
        let Some(catalog) = self.catalog else {
            return;
        };
        let Some(kind) =
            OperationScopedKind::classify(catalog, &agent.agent_id, &agent.capability_id)
        else {
            return;
        };
        let mut scope = scope.clone();
        if let Some(durable) = agent.durable {
            scope.durable = durable;
        }
        // A timeout that is computed counts as set; one that is written is
        // held against the margin.
        let timeout = agent
            .timeout_ms
            .as_ref()
            .map(|_| literal_timeout.unwrap_or(u64::MAX));
        self.contexts(kind, &scope, timeout, at);

        if canonical_agent_id(&agent.agent_id) == CONTROL_AGENT_ID
            && agent.capability_id == CONTROL_START_CAPABILITY_ID
        {
            if scope.in_loop
                && let Some(label) = agent.input.get(CONTROL_START_RUN_LABEL_FIELD)
                && constant(&label.node).is_some()
            {
                self.rule(StepContext::ConstantRunLabelInLoop, kind, label.span);
            }
            if let Some(target) = agent.input.get(CONTROL_START_WORKFLOW_ID_FIELD)
                && constant(&target.node).is_none()
            {
                self.rule(StepContext::DynamicStartTarget, kind, target.span);
            }
        }
    }

    fn ai_agent(&mut self, agent: &AiAgentExpr<Expr>, at: Span) {
        if let Some(timeout) = &agent.timeout_ms {
            self.positive_duration(timeout, ":timeout-ms");
        }
        if let Some(memory) = &agent.memory
            && let Some(catalog) = self.catalog
            && let Some(provider) = catalog.agent(&memory.agent_id)
            && let Some(kind) = provider.capabilities.iter().find_map(|capability| {
                OperationScopedKind::classify(catalog, &memory.agent_id, &capability.id)
            })
        {
            self.rule(StepContext::AiAgentMemory, kind, at);
        }
        for tool in agent.tools.values() {
            let (LispAiTool::Agent { timeout_ms, .. }
            | LispAiTool::EmbedWorkflow { timeout_ms, .. }
            | LispAiTool::WaitForSignal { timeout_ms, .. }) = tool;
            if let Some(timeout) = timeout_ms {
                self.positive_duration(timeout, ":timeout-ms");
            }
            let LispAiTool::Agent {
                agent_id,
                capability_id,
                ..
            } = tool
            else {
                continue;
            };
            let Some(catalog) = self.catalog else {
                continue;
            };
            if let Some(kind) = OperationScopedKind::classify(catalog, agent_id, capability_id) {
                self.rule(StepContext::AiAgentTool, kind, at);
            } else if catalog.agent(agent_id).is_none() {
                self.found.push(Diagnostic::error(
                    "E020",
                    format!("unknown agent `{agent_id}` in AI tool"),
                    at,
                ));
            } else if catalog.capability(agent_id, capability_id).is_none() {
                self.found.push(Diagnostic::error(
                    "E021",
                    format!(
                        "unknown capability `{capability_id}` on agent `{agent_id}` in AI tool"
                    ),
                    at,
                ));
            }
        }
    }

    /// The rules for a step of `kind` standing in `scope`, with the timeout
    /// it is given when that is known.
    fn contexts(
        &mut self,
        kind: OperationScopedKind,
        scope: &Scope,
        timeout_ms: Option<u64>,
        at: Span,
    ) {
        if !scope.durable {
            self.rule(StepContext::NonDurable, kind, at);
        }
        match timeout_ms {
            None | Some(0) => self.rule(StepContext::MissingTimeout, kind, at),
            Some(ms) if ms <= SUSPEND_DEADLINE_MARGIN_MS => {
                self.rule(StepContext::TimeoutBelowDeadlineMargin, kind, at);
            }
            Some(_) => {}
        }
        if scope.handler_depth > 0 {
            self.rule(StepContext::OnErrorRegion, kind, at);
        }
        if scope.in_on_wait {
            self.rule(StepContext::OnWait, kind, at);
        }
        if scope.in_parallel_mapping {
            self.rule(StepContext::ParallelSplit, kind, at);
        }
        if scope.in_futures {
            self.rule(StepContext::ParallelBranchGroup, kind, at);
        }
    }

    /// What the table decides for `kind` in `context`, as a diagnostic.
    fn rule(&mut self, context: StepContext, kind: OperationScopedKind, at: Span) {
        let rule = step_context_rule(context);
        match rule.verdict(kind) {
            ContextVerdict::Allowed | ContextVerdict::NotApplicable => {}
            ContextVerdict::Rejected { code } => {
                self.found
                    .push(Diagnostic::error(code, rule.description, at));
            }
            ContextVerdict::Warned { code } | ContextVerdict::Serialized { code } => {
                self.found
                    .push(Diagnostic::warning(code, rule.description, at));
            }
        }
    }

    /// E147: a duration that is written is a whole number above zero. Gives
    /// it when it is.
    fn positive_duration(&mut self, expr: &Spanned<Expr>, label: &str) -> Option<u64> {
        let value = constant(&expr.node)?;
        match value.as_i64() {
            Some(n) if n > 0 => Some(n as u64),
            Some(n) => {
                self.found.push(Diagnostic::error(
                    "E147",
                    format!("{label} must be a positive integer (> 0), got {n}"),
                    expr.span,
                ));
                None
            }
            None => {
                self.found.push(Diagnostic::error(
                    "E147",
                    format!("{label} must be a positive integer, got `{value}`"),
                    expr.span,
                ));
                None
            }
        }
    }
}

/// Every value `step` is given: its inputs and its options that are
/// expressions. A wait's `:on-wait` is not one: it is steps.
fn values_of(step: &StepNode<Expr>) -> Vec<&Spanned<Expr>> {
    fn opt<'a>(out: &mut Vec<&'a Spanned<Expr>>, value: &'a Option<Box<Spanned<Expr>>>) {
        out.extend(value.as_deref());
    }
    let mut out = Vec::new();
    match step {
        StepNode::Effect(Effect::Agent(agent)) => {
            opt(&mut out, &agent.connection);
            out.extend(agent.input.values());
            opt(&mut out, &agent.timeout_ms);
        }
        StepNode::Effect(Effect::AiAgent(agent)) => {
            opt(&mut out, &agent.connection);
            out.push(&agent.system);
            out.push(&agent.user);
            opt(&mut out, &agent.model);
            opt(&mut out, &agent.temperature);
            opt(&mut out, &agent.max_tokens);
            opt(&mut out, &agent.timeout_ms);
            if let Some(memory) = &agent.memory {
                opt(&mut out, &memory.connection);
                out.push(&memory.conversation_id);
            }
            out.extend(agent.mcp.values().map(|server| &*server.connection));
            for tool in agent.tools.values() {
                match tool {
                    LispAiTool::Agent {
                        connection,
                        fixed_inputs,
                        timeout_ms,
                        ..
                    } => {
                        opt(&mut out, connection);
                        out.extend(fixed_inputs.values());
                        opt(&mut out, timeout_ms);
                    }
                    LispAiTool::EmbedWorkflow {
                        fixed_inputs,
                        timeout_ms,
                        ..
                    } => {
                        out.extend(fixed_inputs.values());
                        opt(&mut out, timeout_ms);
                    }
                    LispAiTool::WaitForSignal {
                        timeout_ms, action, ..
                    } => {
                        opt(&mut out, timeout_ms);
                        if let Some(action) = action {
                            out.extend(action.correlation.values());
                            out.extend(action.context.values());
                        }
                    }
                }
            }
        }
        StepNode::Effect(Effect::EmbedWorkflow(child)) => {
            out.extend(child.input.values());
            opt(&mut out, &child.timeout_ms);
        }
        StepNode::Effect(Effect::SetState(set)) => out.extend(set.values.values()),
        StepNode::Effect(Effect::GetState(_)) => {}
        StepNode::Effect(Effect::Journal(journal)) => opt(&mut out, &journal.bound),
        StepNode::Effect(Effect::Log(log)) => {
            out.push(&log.message);
            out.extend(log.context.values());
        }
        StepNode::Effect(Effect::Fail(fail)) => {
            out.push(&fail.message);
            out.extend(fail.context.values());
        }
        StepNode::Await(Await::Delay(delay)) => out.push(&delay.duration_ms),
        StepNode::Await(Await::WaitForSignal(wait)) => {
            opt(&mut out, &wait.timeout_ms);
            if let Some(action) = &wait.action {
                out.extend(action.correlation.values());
                out.extend(action.context.values());
            }
            opt(&mut out, &wait.on_timeout);
        }
        StepNode::Await(Await::WaitForInstances(wait)) => {
            out.push(&wait.instance_ids);
            opt(&mut out, &wait.deadline_ms);
        }
    }
    out
}

/// The value of an expression that reads nothing of a run.
fn constant(expr: &Expr) -> Option<Value> {
    if reads_a_name(expr) || expr.is_effectful() {
        return None;
    }
    eval_pure_expr(expr, &EvalContext::default()).ok()
}

fn reads_a_name(expr: &Expr) -> bool {
    match expr {
        Expr::Path(_) => true,
        Expr::Nil
        | Expr::Bool(_)
        | Expr::Int(_)
        | Expr::BigInt(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Keyword(_) => false,
        Expr::Vector(items) | Expr::Set(items) => items.iter().any(|item| reads_a_name(&item.node)),
        Expr::Map(entries) => entries.iter().any(|(_, value)| reads_a_name(&value.node)),
        Expr::KeywordLookup {
            target, default, ..
        } => {
            reads_a_name(&target.node)
                || default
                    .as_ref()
                    .is_some_and(|default| reads_a_name(&default.node))
        }
        Expr::PureCall { args, .. } => args.iter().any(|arg| reads_a_name(&arg.node)),
        Expr::HelperCall { args, inlined, .. } => {
            args.iter().any(|arg| reads_a_name(&arg.node)) || reads_a_name(&inlined.node)
        }
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use runtara_dsl::agent_meta::{
        AgentCatalog, AgentInfo, CapabilityField, CapabilityInfo, FieldTypeInfo,
    };
    use runtara_lisp::Diagnostic;

    use crate::lisp_check::check_lisp_workflow_against;

    /// An agent that suspends (`waiter`), the control agent, one that does
    /// neither (`http`), and a memory provider.
    fn catalog() -> AgentCatalog {
        let field = |name: &str, required: bool| CapabilityField {
            name: name.into(),
            display_name: None,
            description: None,
            type_name: "string".into(),
            format: None,
            items: None,
            required,
            default_value: None,
            example: None,
            enum_values: None,
            schema: None,
        };
        let capability = |id: &str, inputs: Vec<CapabilityField>, suspends: bool| CapabilityInfo {
            id: id.into(),
            name: id.into(),
            display_name: None,
            description: None,
            input_type: "Input".into(),
            inputs,
            output: FieldTypeInfo {
                type_name: "object".into(),
                format: None,
                display_name: None,
                description: None,
                fields: None,
                items: None,
                nullable: false,
            },
            has_side_effects: true,
            is_idempotent: false,
            rate_limited: false,
            trusted: false,
            suspends,
            known_errors: vec![],
            tags: vec![],
            workflow_run: None,
        };
        let agent = |id: &str, capabilities: Vec<CapabilityInfo>| AgentInfo {
            id: id.into(),
            name: id.into(),
            description: "test".into(),
            has_side_effects: true,
            supports_connections: false,
            integration_ids: vec![],
            capabilities,
        };
        AgentCatalog::from_agents(vec![
            agent(
                "http",
                vec![capability("http-request", vec![field("url", true)], false)],
            ),
            agent("waiter", vec![capability("park-until", vec![], true)]),
            agent(
                "control",
                vec![capability(
                    "start",
                    vec![field("workflowId", true), field("runLabel", false)],
                    false,
                )],
            ),
            agent("memory", vec![capability("load-memory", vec![], false)]),
        ])
    }

    const REQUIRES: &str = "(ns demo (:require [runtara.core :as wf] [http :as http] [waiter :as waiter] [control :as control] [workflow.child :as child]))";

    fn check(config: &str, body: &str, catalog: Option<&AgentCatalog>) -> Vec<Diagnostic> {
        let source = format!("{REQUIRES}\n(def config {config})\n(defn run [data]\n  {body})");
        let workflow = runtara_dsl::lisp_steps::parse_workflow(&source)
            .unwrap_or_else(|refusal| panic!("{refusal}\n{source}"));
        check_lisp_workflow_against(&workflow, catalog)
    }

    /// The codes found in a workflow with `config` as its header, in order.
    fn codes_in(config: &str, body: &str) -> Vec<String> {
        check(config, body, Some(&catalog()))
            .into_iter()
            .map(|found| found.code)
            .collect()
    }

    /// The codes found in a durable workflow.
    fn codes(body: &str) -> Vec<String> {
        codes_in(r#"{:name "x"}"#, body)
    }

    const PARK: &str = "(waiter/park-until {} {:timeout-ms 5000})";

    #[test]
    fn a_step_that_suspends_needs_a_durable_workflow() {
        let non_durable = r#"{:name "x" :durable false}"#;
        assert!(codes(PARK).is_empty());
        assert_eq!(codes_in(non_durable, PARK), ["E028"]);
        let wait = "(wf/wait-for-instances [(:id data)] {:mode :all})";
        assert!(codes(wait).is_empty());
        assert_eq!(codes_in(non_durable, wait), ["E028"]);
        // A wait for instances is a step of the engine's: no catalog is needed
        // to know it.
        let found = check(non_durable, wait, None);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].to_string().starts_with("[E028]") && found[0].message.contains("not durable"),
            "{found:?}"
        );
        // A step may say for itself that it is not durable.
        assert_eq!(
            codes("(waiter/park-until {} {:timeout-ms 5000 :durable false})"),
            ["E028"]
        );
        // A control step does not suspend.
        assert!(codes_in(non_durable, r#"(control/start {:workflowId "w"})"#).is_empty());
    }

    #[test]
    fn a_step_that_suspends_needs_a_timeout_above_the_margin() {
        assert_eq!(codes("(waiter/park-until {})"), ["E029"]);
        assert_eq!(codes("(waiter/park-until {} {:timeout-ms 500})"), ["W078"]);
        assert_eq!(codes("(waiter/park-until {} {:timeout-ms 1000})"), ["W078"]);
        assert!(codes("(waiter/park-until {} {:timeout-ms 1001})").is_empty());
        // One that is computed counts as set.
        assert!(codes("(waiter/park-until {} {:timeout-ms (:t data)})").is_empty());
        // Neither rule is a control step's, nor a wait for instances'.
        assert!(codes(r#"(control/start {:workflowId "w"})"#).is_empty());
    }

    #[test]
    fn a_step_that_suspends_may_not_stand_in_a_try_handler() {
        assert!(codes(&format!("(try (fn [] {PARK}) (fn [e] 1))")).is_empty());
        assert_eq!(codes(&format!("(try (fn [] 1) (fn [e] {PARK}))")), ["E131"]);
        assert_eq!(
            codes("(try (fn [] 1) (fn [e] (wf/wait-for-instances [(:id data)] {:mode :all})))"),
            ["E131"]
        );
        assert!(codes(r#"(try (fn [] 1) (fn [e] (control/start {:workflowId "w"})))"#).is_empty());
    }

    #[test]
    fn no_operation_scoped_step_may_stand_in_on_wait() {
        let wait = |inner: &str| {
            format!(
                "(wf/wait-for-signal {{:timeout-ms 60000}} {{:on-wait (fn [request] {inner})}})"
            )
        };
        assert!(codes(&wait(r#"(http/http-request {:url "x"})"#)).is_empty());
        assert_eq!(codes(&wait(PARK)), ["E131"]);
        assert_eq!(
            codes(&wait(r#"(control/start {:workflowId "w"})"#)),
            ["E132"]
        );
        assert_eq!(
            codes(&wait("(wf/wait-for-instances [(:id data)] {:mode :all})")),
            ["E131"]
        );
    }

    #[test]
    fn an_ai_agent_takes_no_operation_scoped_tool_or_memory() {
        let agent = |rest: &str| format!(r#"(wf/ai-agent {{:system "s" :user "u" {rest}}})"#);
        let tool = |agent_id: &str, capability: &str| {
            agent(&format!(
                r#":tools {{:t {{:tool-type :agent :agent-id "{agent_id}" :capability-id "{capability}"}}}}"#
            ))
        };
        assert!(codes(&tool("http", "http-request")).is_empty());
        assert_eq!(codes(&tool("waiter", "park-until")), ["E131"]);
        assert_eq!(codes(&tool("control", "start")), ["E132"]);
        let memory = |agent_id: &str| {
            agent(&format!(
                r#":memory {{:agent-id "{agent_id}" :conversation-id "c"}}"#
            ))
        };
        assert!(codes(&memory("memory")).is_empty());
        assert_eq!(codes(&memory("waiter")), ["E131"]);
        assert_eq!(codes(&memory("control")), ["E132"]);
    }

    #[test]
    fn an_ai_agent_s_tool_names_an_agent_and_a_capability_that_exist() {
        let tool = |agent_id: &str, capability: &str| {
            format!(
                r#"(wf/ai-agent {{:system "s" :user "u" :tools {{:t {{:tool-type :agent :agent-id "{agent_id}" :capability-id "{capability}"}}}}}})"#
            )
        };
        let found = check(r#"{:name "x"}"#, &tool("ghost", "x"), Some(&catalog()));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].code, "E020");
        assert!(
            found[0]
                .message
                .contains("unknown agent `ghost` in AI tool")
        );
        let found = check(r#"{:name "x"}"#, &tool("http", "nope"), Some(&catalog()));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].code, "E021");
        assert!(found[0].message.contains("`nope`") && found[0].message.contains("`http`"));
        // With no catalog, no agent is known to be missing.
        assert!(check(r#"{:name "x"}"#, &tool("ghost", "x"), None).is_empty());
    }

    #[test]
    fn an_operation_scoped_step_among_overlapping_ones_runs_serialized() {
        let mapped = |options: &str| format!("{options} (mapv (fn [item] {PARK}) (:items data))");
        assert!(codes(&mapped("")).is_empty());
        assert!(codes(&mapped("^{:parallelism 1}")).is_empty());
        assert_eq!(codes(&mapped("^{:parallelism 4}")), ["W075"]);
        assert_eq!(
            codes(&format!("(pmap (fn [item] {PARK}) (:items data))")),
            ["W075"]
        );
        assert_eq!(
            codes(&format!(
                r#"(let [a (future {PARK}) b (future (http/http-request {{:url "x"}}))] [@a @b])"#
            )),
            ["W075"]
        );
        assert_eq!(
            codes(
                r#"(let [a (future (wf/wait-for-instances [(:id data)] {:mode :all})) b (future (http/http-request {:url "x"}))] [@a @b])"#
            ),
            ["W075"]
        );
    }

    #[test]
    fn a_start_in_a_loop_wants_a_label_of_its_own_and_a_literal_target() {
        let started =
            |input: &str| format!("(mapv (fn [item] (control/start {input})) (:items data))");
        assert!(codes(&started(r#"{:workflowId "w" :runLabel (:id item)}"#)).is_empty());
        assert_eq!(
            codes(&started(r#"{:workflowId "w" :runLabel "fixed"}"#)),
            ["W074"]
        );
        assert_eq!(
            codes(&started(
                r#"{:workflowId (:target data) :runLabel "fixed"}"#
            )),
            ["W074", "W077"]
        );
        // Outside a loop, one label is one run.
        assert!(codes(r#"(control/start {:workflowId "w" :runLabel "fixed"})"#).is_empty());
        assert_eq!(
            codes(r#"(control/start {:workflowId (:target data)})"#),
            ["W077"]
        );
    }

    #[test]
    fn state_in_a_workflow_that_is_not_durable_is_local() {
        let state = r#"{:name "x" :state {:stage {:type :string}}}"#;
        let local = r#"{:name "x" :durable false :state {:stage {:type :string}}}"#;
        assert!(codes_in(state, r#"(wf/set-state {:stage "a"})"#).is_empty());
        assert!(codes_in(state, "(wf/get-state)").is_empty());
        let found = check(local, r#"(wf/set-state {:stage "a"})"#, None);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(
            found[0].to_string().split(": ").nth(1),
            Some("`set-state` in a non-durable workflow keeps local state only")
        );
        assert!(found[0].to_string().starts_with("[W082]"));
        let found = check(local, "(wf/get-state)", None);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].to_string().starts_with("[W082]")
                && found[0].message
                    == "`get-state` in a non-durable workflow reads local state only",
            "{found:?}"
        );
    }

    #[test]
    fn a_state_value_that_is_written_is_held_against_its_field() {
        let state = r#"{:name "x" :state {:stage {:type :string :enum ["open" "closed"]} :count {:type :integer} :day {:type :string :format "date"}}}"#;
        assert!(
            codes_in(
                state,
                r#"(wf/set-state {:stage "open" :count 2 :day "2026-01-31"})"#
            )
            .is_empty()
        );
        assert_eq!(
            codes_in(state, r#"(wf/set-state {:stage "invalid"})"#),
            ["STATE_ENUM_MISMATCH"]
        );
        assert_eq!(
            codes_in(state, r#"(wf/set-state {:count "two"})"#),
            ["STATE_TYPE_MISMATCH"]
        );
        assert_eq!(
            codes_in(state, r#"(wf/set-state {:day "tomorrow"})"#),
            ["STATE_FORMAT_MISMATCH"]
        );
        // Nil clears a field; a value that is computed is checked when it is written.
        assert!(codes_in(state, "(wf/set-state {:stage nil :count (:n data)})").is_empty());
        // An undeclared field is E135 alone.
        assert_eq!(
            codes_in(state, r#"(wf/set-state {:stage "invalid" :unknown 1})"#),
            ["E135", "STATE_ENUM_MISMATCH"]
        );
    }

    #[test]
    fn try_handlers_nest_four_deep_at_most() {
        let nested = |depth: usize| {
            let mut body = "6".to_string();
            for level in (1..=depth).rev() {
                body = format!("(try (fn [] {level}) (fn [e{level}] {body}))");
            }
            body
        };
        assert!(codes(&nested(4)).is_empty());
        let found = check(r#"{:name "x"}"#, &nested(5), None);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].code, "E149");
        assert!(found[0].message.contains("may not exceed depth 4"));
        // A `try` in a body is no deeper than the one around it.
        let mut bodies = "1".to_string();
        for _ in 0..6 {
            bodies = format!("(try (fn [] {bodies}) (fn [e] 0))");
        }
        assert!(codes(&bodies).is_empty());
        // What a wait gives when it times out is not a handler the author nested.
        let wait =
            r#"(wf/wait-for-signal {:timeout-ms 60000} {:on-timeout (fn [] {:answer "nobody"})})"#;
        let mut handlers = wait.to_string();
        for level in 1..=4 {
            handlers = format!("(try (fn [] {level}) (fn [e{level}] {handlers}))");
        }
        assert!(codes(&handlers).is_empty());
    }

    #[test]
    fn a_duration_that_is_written_is_a_whole_number_above_zero() {
        assert!(codes("(wf/delay 1000)").is_empty());
        assert!(codes("(wf/delay (:ms data))").is_empty());
        let found = check(r#"{:name "x"}"#, "(wf/delay 0)", None);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].code, "E147");
        assert_eq!(
            found[0].message,
            "delay duration must be a positive integer (> 0), got 0"
        );
        assert_eq!(codes(r#"(wf/delay "5s")"#), ["E147"]);
        assert_eq!(
            codes(r#"(http/http-request {:url "x"} {:timeout-ms 0})"#),
            ["E147"]
        );
        assert_eq!(
            codes("(wf/wait-for-instances [(:id data)] {:mode :all :deadline-ms 0})"),
            ["E147"]
        );
        assert_eq!(codes("(wf/wait-for-signal {:timeout-ms -1})"), ["E147"]);
        assert_eq!(codes("(child/run {} {:timeout-ms 0})"), ["E147"]);
        assert_eq!(
            codes(r#"(wf/ai-agent {:system "s" :user "u" :timeout-ms 0})"#),
            ["E147"]
        );
        assert_eq!(
            codes(
                r#"(wf/ai-agent {:system "s" :user "u" :tools {:t {:tool-type :agent :agent-id "http" :capability-id "http-request" :timeout-ms 0}}})"#
            ),
            ["E147"]
        );
    }

    #[test]
    fn what_a_step_is_given_is_computed_without_steps() {
        // The lowering to a module runs such a step; the rule is the graph's.
        if crate::lisp_module::LispLowering::current() == crate::lisp_module::LispLowering::Module {
            return;
        }
        let fetch = r#"(http/http-request {:url "x"})"#;
        let state = r#"{:name "x" :state {:stage {:type :string}}}"#;
        for (config, body) in [
            (
                r#"{:name "x"}"#,
                format!(r#"(http/http-request {{:url {fetch}}})"#),
            ),
            (
                r#"{:name "x"}"#,
                format!(r#"(http/http-request {{:url "x"}} {{:timeout-ms {fetch}}})"#),
            ),
            (r#"{:name "x"}"#, format!("(child/run {{:order {fetch}}})")),
            (r#"{:name "x"}"#, format!("(wf/log :info {fetch})")),
            (r#"{:name "x"}"#, format!("(wf/delay {fetch})")),
            (
                r#"{:name "x"}"#,
                format!("(wf/wait-for-instances {fetch} {{:mode :all}})"),
            ),
            (
                r#"{:name "x"}"#,
                format!(r#"(wf/ai-agent {{:system "s" :user {fetch}}})"#),
            ),
            (state, format!("(wf/set-state {{:stage {fetch}}})")),
        ] {
            assert_eq!(codes_in(config, &body), ["L030"], "{body}");
        }
        // Bound first, it is a value.
        assert!(
            codes(&format!(
                "(let [page {fetch}] (http/http-request {{:url (:next page)}}))"
            ))
            .is_empty()
        );
        // What a wait runs while it waits is steps.
        assert!(
            codes(&format!(
                "(wf/wait-for-signal {{:timeout-ms 60000}} {{:on-wait (fn [request] {fetch})}})"
            ))
            .is_empty()
        );
    }

    #[test]
    fn a_step_in_on_wait_shares_no_id_with_a_step_around_the_wait() {
        let around = |inner: &str| {
            format!(
                r#"(let [w (wf/wait-for-signal {{:timeout-ms 1000}} {{:on-wait (fn [s] (let [{inner} (http/http-request {{:url "a"}})] {inner}))}})
        x (http/http-request {{:url "b"}})]
    x)"#
            )
        };
        assert!(codes(&around("x-notify")).is_empty());
        let found = check(r#"{:name "x"}"#, &around("x"), Some(&catalog()));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].code, "E152");
        assert!(found[0].message.contains("duplicate durable step id `x`"));
        // An `:id` counts as a bound name does, whichever comes first.
        assert_eq!(
            codes(
                r#"(let [notify (http/http-request {:url "a"})
        w (wf/wait-for-signal {:timeout-ms 1000} {:on-wait (fn [s] (http/http-request {:url "b"} {:id "notify"}))})]
    w)"#
            ),
            ["E152"]
        );
        // Each item of a mapping form has ids of its own.
        assert!(
            codes(
                r#"(let [notify (http/http-request {:url "a"})
        w (wf/wait-for-signal {:timeout-ms 1000} {:on-wait (fn [s] (mapv (fn [i] (http/http-request {:url "b"} {:id "notify"})) [1 2]))})]
    w)"#
            )
            .is_empty()
        );
    }
}

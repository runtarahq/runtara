// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Where a step of a workflow written in Runtara Lisp stands, and what
//! Runtara asks of it there.
//!
//! The language's analysis knows a call and its declaration. What a step may
//! not do where it stands is Runtara's: a step that suspends in a workflow
//! that is not durable, in a `try` handler or in a wait's `:on-wait`; a
//! control step in a wait's `:on-wait`; state kept by a workflow whose
//! state is local. The rules for a step that suspends and for a control step
//! are the table in [`runtara_dsl::step_context_rules`]; a rule's code and
//! its text come from there.
//!
//! With them are the checks of what a step is given that need Runtara's
//! reading of the step: a duration that is written is above zero (E147), a
//! state value that is written fits its field, and a step in a wait's
//! `:on-wait` shares no id with one around the wait (E152).
//!
//! And one warning about what a run parked for long needs of its steps:
//! an unnamed step before a long wait (W085), whose synthetic id can change
//! when a step is added or removed above it, so a parked run moved to a new
//! version of its workflow would not find the step's record.
//!
//! A rule is here because a run does what it says, or cannot do what it
//! refuses. What a run does without one has none: a step among a step's
//! values is run as a step of its own, and `try` handlers nest as deep as
//! they are written.
//!
//! The steps are read from the tree as it is written, so nothing an
//! expansion makes (the `try` a wait's `:on-timeout` becomes) is taken for
//! what the author wrote.

use std::collections::{BTreeMap, HashMap, HashSet};

use runtara_dsl::agent_meta::{AgentCatalog, CONTROL_AGENT_ID, canonical_agent_id};
use runtara_dsl::lisp_steps::model::{AgentExpr, Await, Effect, StepNode};
use runtara_dsl::lisp_steps::read::{on_wait_of, read_step};
use runtara_dsl::lisp_steps::settings::WorkflowSettings;
use runtara_dsl::step_context_rules::{
    CONTROL_START_CAPABILITY_ID, CONTROL_START_RUN_LABEL_FIELD, CONTROL_START_WORKFLOW_ID_FIELD,
    ContextVerdict, OperationScopedKind, SUSPEND_DEADLINE_MARGIN_MS, StepContext,
    step_context_rule,
};
use runtara_lisp::ast::{Expr, LispWorkflow, Parallelism};
use runtara_lisp::node_ids::{IdFrom, StepId};
use runtara_lisp::{Diagnostic, Span, Spanned};
use serde_json::Value;

/// Where an expression stands.
#[derive(Debug, Clone)]
struct Scope {
    durable: bool,
    in_loop: bool,
    in_parallel_mapping: bool,
    in_futures: bool,
    handler_depth: usize,
    in_on_wait: bool,
    in_on_timeout: bool,
    /// Which function's steps these are: the workflow's own, or one
    /// `:on-wait`'s. The language's analysis reports an id used twice within
    /// one; an id shared between two is reported here.
    ids_of: usize,
    /// The loops (`loop`, `each`) this stands in, outermost first, by their
    /// number in [`Rules::loops`].
    loops: Vec<usize>,
    /// The `parallel` blocks this stands in, outermost first, by their number
    /// in [`Rules::parallels`].
    parallels: Vec<usize>,
}

/// A wait of at least this long, written, parks a run for long enough to
/// see its workflow change (W085). A shorter one, and a retry's backoff,
/// does not.
const LONG_WAIT_MS: i64 = 60 * 60 * 1000;

/// A step that keeps a record, as W085 sees it.
#[derive(Debug)]
struct Mark {
    at: Span,
    /// [`Scope::ids_of`]: the function whose steps it is among.
    function: usize,
    loops: Vec<usize>,
    parallels: Vec<usize>,
    in_on_wait: bool,
    in_on_timeout: bool,
    /// Neither `:id` nor a `let` name, as the compiler's own `node_ids` sees it.
    unnamed: bool,
    /// The run may park here for long.
    long_wait: bool,
}

/// The ids of the steps at one position, each with where it was first used
/// and by which function's step.
type Ids = HashMap<String, (Span, usize)>;

struct Rules<'a> {
    settings: &'a WorkflowSettings,
    catalog: Option<&'a AgentCatalog>,
    /// The compiler's own step ids by `(span.start, span.end)` so W085 never
    /// diverges from how the compiler decides whether a step is named.
    compiler_steps: BTreeMap<(usize, usize), StepId>,
    found: Vec<Diagnostic>,
    on_waits: usize,
    /// How many loops have been entered.
    loops: usize,
    /// How many `parallel` blocks have been entered.
    parallels: usize,
    /// The steps that keep a record, in the order they are written.
    marks: Vec<Mark>,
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
        compiler_steps: runtara_lisp::node_ids::step_ids(workflow),
        found: Vec::new(),
        on_waits: 0,
        loops: 0,
        parallels: 0,
        marks: Vec::new(),
    };
    let scope = Scope {
        durable: settings.durable.unwrap_or(true),
        in_loop: false,
        in_parallel_mapping: false,
        in_futures: false,
        handler_depth: 0,
        in_on_wait: false,
        in_on_timeout: false,
        ids_of: 0,
        loops: Vec::new(),
        parallels: Vec::new(),
    };
    rules.walk(&workflow.body, None, &scope, &mut Ids::new());
    rules.unnamed_before_long_waits();
    rules.found
}

impl Rules<'_> {
    fn walk(&mut self, expr: &Spanned<Expr>, bound_as: Option<&str>, scope: &Scope, ids: &mut Ids) {
        self.step_id(expr, bound_as, scope, ids);
        self.mark(expr, bound_as, scope);
        match &expr.node {
            Expr::Nil
            | Expr::Bool(_)
            | Expr::Int(_)
            | Expr::BigInt(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Keyword(_)
            | Expr::Var(_) => {}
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
                    self.walk(&binding.value, binding.pattern.step_name(), scope, ids);
                }
                self.walk(body, bound_as, scope, ids);
            }
            Expr::IfLet {
                binding,
                then_branch,
                else_branch,
            } => {
                self.walk(&binding.value, binding.pattern.step_name(), scope, ids);
                self.walk(then_branch, bound_as, scope, ids);
                if let Some(else_branch) = else_branch {
                    self.walk(else_branch, bound_as, scope, ids);
                }
            }
            Expr::WhenLet { binding, body } => {
                self.walk(&binding.value, binding.pattern.step_name(), scope, ids);
                self.walk(body, bound_as, scope, ids);
            }
            Expr::When { cond, body } | Expr::WhenNot { cond, body } => {
                self.walk(cond, None, scope, ids);
                self.walk(body, bound_as, scope, ids);
            }
            Expr::And(items) | Expr::Or(items) => {
                for item in items {
                    self.walk(item, None, scope, ids);
                }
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
                futures.parallels.push(self.enter_parallel());
                for branch in branches {
                    self.walk(&branch.value, Some(&branch.name.node), &futures, ids);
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
                body.loops.push(self.enter_loop());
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
                body.loops.push(self.enter_loop());
                self.walk(&looped.body, None, &body, &mut Ids::new());
            }
            Expr::Fn { body, .. } => self.walk(body, None, scope, ids),
            Expr::Call(call) => {
                if let Ok(step) = read_step(call, expr.span) {
                    self.step(&step, expr.span, scope);
                }
                let on_wait = on_wait_of(call).map(|(_, body)| std::ptr::from_ref(body));
                for arg in &call.args {
                    self.call_value(arg, None, on_wait, scope, ids);
                }
                for (key, value) in &call.options {
                    self.call_value(value, Some(key.as_str()), on_wait, scope, ids);
                }
            }
        }
    }

    /// An argument or an option of a call. A wait's `:on-wait` runs at the
    /// wait's own position: its steps keep the ids of the steps around it,
    /// and stand in an `:on-wait`. `:on-timeout` runs after the wait times
    /// out, not before it parks.
    fn call_value(
        &mut self,
        value: &Spanned<Expr>,
        option_key: Option<&str>,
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
            Expr::Fn { body, .. } if option_key == Some("on-timeout") => {
                let mut timeout_scope = scope.clone();
                timeout_scope.in_on_timeout = true;
                self.walk(body, None, &timeout_scope, ids);
            }
            Expr::Map(entries) => {
                for (key, entry) in entries {
                    self.call_value(entry, Some(key.node.as_str()), on_wait, scope, ids);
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
            Expr::Split(_) => true,
            // A loop with no effect in it is an expression, not a step.
            Expr::Loop(looped) => looped.is_effectful(),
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

    fn enter_loop(&mut self) -> usize {
        self.loops += 1;
        self.loops
    }

    fn enter_parallel(&mut self) -> usize {
        self.parallels += 1;
        self.parallels
    }

    /// Note a step that keeps a record, for W085. A workflow that is not
    /// durable keeps none, and neither does a call that says it is not
    /// durable. A journaled value (`wf/now`, `wf/rand`), a state read, a log
    /// and a `fail` are left out: served another's record, nothing is done
    /// twice or left undone.
    fn mark(&mut self, expr: &Spanned<Expr>, bound_as: Option<&str>, scope: &Scope) {
        if !scope.durable {
            return;
        }
        let long_wait = match &expr.node {
            Expr::Split(_) => false,
            Expr::Loop(looped) if looped.is_effectful() => false,
            Expr::Call(call) => match read_step(call, expr.span) {
                Ok(StepNode::Await(Await::Delay(delay))) => {
                    match constant(&delay.duration_ms.node).and_then(|ms| ms.as_i64()) {
                        Some(ms) => ms >= LONG_WAIT_MS,
                        // Computed: it may be long.
                        None => true,
                    }
                }
                Ok(StepNode::Await(Await::WaitForSignal(_))) => true,
                Ok(StepNode::Await(Await::WaitForInstances(_))) => true,
                Ok(StepNode::Effect(Effect::Agent(agent))) => {
                    if agent.durable == Some(false) {
                        return;
                    }
                    self.catalog.is_some_and(|catalog| {
                        catalog
                            .capability(&agent.agent_id, &agent.capability_id)
                            .is_some_and(|cap| {
                                cap.suspends || cap.workflow_run.as_ref().is_some_and(|wf| wf.parks)
                            })
                    })
                }
                Ok(StepNode::Effect(Effect::EmbedWorkflow(_))) => false,
                Ok(StepNode::Effect(Effect::SetState(_))) => false,
                _ => return,
            },
            _ => return,
        };
        // Ask the compiler's own `node_ids::step_ids` whether this step has an
        // explicit/bound name rather than re-implementing naming rules here.
        let named = match self.compiler_steps.get(&(expr.span.start, expr.span.end)) {
            Some(step) => step.id_from == IdFrom::Name,
            None => expr.node.explicit_id().or(bound_as).is_some(),
        };
        self.marks.push(Mark {
            at: expr.span,
            function: scope.ids_of,
            loops: scope.loops.clone(),
            parallels: scope.parallels.clone(),
            in_on_wait: scope.in_on_wait,
            in_on_timeout: scope.in_on_timeout,
            unnamed: !named,
            long_wait,
        });
    }

    /// W085: a step without an id of its own, before a long wait of its
    /// function, inside a wait's `:on-wait`, in a loop or `parallel` block
    /// that holds one, and such a wait itself. A run parked at the wait finds
    /// the step's record by the step's id; a synthetic id changes when a step
    /// is added or removed above it.
    fn unnamed_before_long_waits(&mut self) {
        let functions: HashSet<usize> = self.marks.iter().map(|mark| mark.function).collect();
        let mut found = Vec::new();
        for function in functions {
            let marks: Vec<&Mark> = self
                .marks
                .iter()
                .filter(|mark| mark.function == function)
                .collect();
            let last_wait_start = marks
                .iter()
                .filter(|mark| mark.long_wait)
                .map(|mark| mark.at.start)
                .max();
            let last_wait_end = marks
                .iter()
                .filter(|mark| mark.long_wait)
                .map(|mark| mark.at.end)
                .max();
            let loops_that_wait: HashSet<usize> = marks
                .iter()
                .filter(|mark| mark.long_wait)
                .flat_map(|mark| mark.loops.iter().copied())
                .collect();
            let parallels_that_wait: HashSet<usize> = marks
                .iter()
                .filter(|mark| mark.long_wait)
                .flat_map(|mark| mark.parallels.iter().copied())
                .collect();
            for mark in marks.iter().filter(|mark| mark.unnamed) {
                let before_wait = last_wait_start.is_some_and(|start| mark.at.start < start)
                    || (!mark.in_on_timeout
                        && last_wait_end.is_some_and(|end| mark.at.start < end));
                if mark.long_wait
                    || mark.in_on_wait
                    || before_wait
                    || mark.loops.iter().any(|l| loops_that_wait.contains(l))
                    || mark
                        .parallels
                        .iter()
                        .any(|p| parallels_that_wait.contains(p))
                {
                    found.push(
                        Diagnostic::warning(
                            "W085",
                            if mark.long_wait {
                                "unnamed long wait: a run parked here is found by this step's id, which changes when a step is added or removed above it"
                            } else {
                                "unnamed step before a long wait: a run parked at the wait finds this step's record by its id, which changes when a step is added or removed above it"
                            },
                            mark.at,
                        )
                        .with_hint("give it a `:id` (or bind it with `let`)"),
                    );
                }
            }
        }
        found.sort_by_key(|diagnostic| (diagnostic.span.start, diagnostic.span.end));
        self.found.extend(found);
    }

    fn step(&mut self, step: &StepNode<Expr>, at: Span, scope: &Scope) {
        match step {
            StepNode::Effect(Effect::Agent(agent)) => self.agent(agent, at, scope),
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

/// The value of an expression that reads nothing of a run: the language's
/// constant folding (a literal, or an operator on folded values that gives a
/// scalar), and a vector, set or map written out of such values. Anything
/// else is known only when the run gives it.
fn constant(expr: &Expr) -> Option<Value> {
    if reads_a_name(expr) || expr.is_effectful() {
        return None;
    }
    match expr {
        Expr::Vector(items) | Expr::Set(items) => items
            .iter()
            .map(|item| constant(&item.node))
            .collect::<Option<Vec<_>>>()
            .map(Value::Array),
        Expr::Map(entries) => entries
            .iter()
            .map(|(key, value)| Some((key.node.as_str().to_string(), constant(&value.node)?)))
            .collect::<Option<serde_json::Map<_, _>>>()
            .map(Value::Object),
        _ => runtara_lisp_analysis::fold_constant(expr),
    }
}

fn reads_a_name(expr: &Expr) -> bool {
    match expr {
        Expr::Var(_) => true,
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
        // A helper reads only what it is given.
        Expr::HelperCall { args, .. } => args.iter().any(|arg| reads_a_name(&arg.node)),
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
            summary: None,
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
            summary: None,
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
                type_ref: None,
                definitions: None,
            },
            has_side_effects: true,
            is_idempotent: false,
            rate_limited: false,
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

    /// The codes found in a workflow with `config` as its header, in order,
    /// but W085, which the tests at the end judge on their own: most of these
    /// write unnamed waits.
    fn codes_in(config: &str, body: &str) -> Vec<String> {
        check(config, body, Some(&catalog()))
            .into_iter()
            .map(|found| found.code)
            .filter(|code| code != "W085")
            .collect()
    }

    /// Where W085 is found, as the text it is found on.
    fn unnamed_in(config: &str, body: &str) -> Vec<String> {
        let source = format!("{REQUIRES}\n(def config {config})\n(defn run [data]\n  {body})");
        check(config, body, Some(&catalog()))
            .into_iter()
            .filter(|found| found.code == "W085")
            .map(|found| {
                let text = &source[found.span.start..found.span.end];
                text.split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect()
    }

    fn unnamed(body: &str) -> Vec<String> {
        unnamed_in(r#"{:name "x"}"#, body)
    }

    /// The codes found in a durable workflow.
    fn codes(body: &str) -> Vec<String> {
        codes_in(r#"{:name "x"}"#, body)
    }

    const PARK: &str = "^{:timeout-ms 5000} (waiter/park-until {})";

    #[test]
    fn a_step_that_suspends_needs_a_durable_workflow() {
        let non_durable = r#"{:name "x" :durable false}"#;
        assert!(codes(PARK).is_empty());
        assert_eq!(codes_in(non_durable, PARK), ["E028"]);
        let wait = "^{:mode :all} (wf/wait-for-instances [(:id data)])";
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
            codes("^{:timeout-ms 5000 :durable false} (waiter/park-until {})"),
            ["E028"]
        );
        // A control step does not suspend.
        assert!(codes_in(non_durable, r#"(control/start {:workflowId "w"})"#).is_empty());
    }

    #[test]
    fn a_step_that_suspends_needs_a_timeout_above_the_margin() {
        assert_eq!(codes("(waiter/park-until {})"), ["E029"]);
        assert_eq!(codes("^{:timeout-ms 500} (waiter/park-until {})"), ["W078"]);
        assert_eq!(
            codes("^{:timeout-ms 1000} (waiter/park-until {})"),
            ["W078"]
        );
        assert!(codes("^{:timeout-ms 1001} (waiter/park-until {})").is_empty());
        // One that is computed counts as set.
        assert!(codes("^{:timeout-ms (:t data)} (waiter/park-until {})").is_empty());
        // Neither rule is a control step's, nor a wait for instances'.
        assert!(codes(r#"(control/start {:workflowId "w"})"#).is_empty());
    }

    #[test]
    fn a_step_that_suspends_may_not_stand_in_a_try_handler() {
        assert!(codes(&format!("(try (fn [] {PARK}) (fn [e] 1))")).is_empty());
        assert_eq!(codes(&format!("(try (fn [] 1) (fn [e] {PARK}))")), ["E131"]);
        assert_eq!(
            codes("(try (fn [] 1) (fn [e] ^{:mode :all} (wf/wait-for-instances [(:id data)])))"),
            ["E131"]
        );
        assert!(codes(r#"(try (fn [] 1) (fn [e] (control/start {:workflowId "w"})))"#).is_empty());
    }

    #[test]
    fn no_operation_scoped_step_may_stand_in_on_wait() {
        let wait = |inner: &str| {
            format!(
                "^{{:on-wait (fn [request] {inner})}} (wf/wait-for-signal {{:timeout-ms 60000}})"
            )
        };
        assert!(codes(&wait(r#"(http/http-request {:url "x"})"#)).is_empty());
        assert_eq!(codes(&wait(PARK)), ["E131"]);
        assert_eq!(
            codes(&wait(r#"(control/start {:workflowId "w"})"#)),
            ["E132"]
        );
        assert_eq!(
            codes(&wait("^{:mode :all} (wf/wait-for-instances [(:id data)])")),
            ["E131"]
        );
    }

    /// A partial catalog (the browser's, loaded as needed) holds only some
    /// agents and capabilities: one it does not hold is not known yet, not
    /// missing, whether in a call or a require.
    #[test]
    fn against_a_partial_catalog_what_is_not_loaded_is_not_missing() {
        let unknown = |found: &[Diagnostic]| {
            found
                .iter()
                .filter(|d| d.code == "E020" || d.code == "E021")
                .count()
        };
        let call = "(http/nope {:url \"u\"})";

        // Complete: the required agents that are not there and the
        // capability http does not have are all reported.
        let nothing = AgentCatalog::from_agents(Vec::new());
        assert!(unknown(&check(r#"{:name "x"}"#, "1", Some(&nothing))) > 0);
        assert_eq!(unknown(&check(r#"{:name "x"}"#, call, Some(&catalog()))), 1);

        // Partial: none of them is.
        let partial = AgentCatalog::partial(Vec::new());
        let found = check(r#"{:name "x"}"#, call, Some(&partial));
        assert_eq!(unknown(&found), 0, "{found:?}");
        let partial = AgentCatalog::partial(catalog().agents().to_vec());
        let found = check(r#"{:name "x"}"#, call, Some(&partial));
        assert_eq!(unknown(&found), 0, "{found:?}");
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
                r#"(let [a (future ^{:mode :all} (wf/wait-for-instances [(:id data)])) b (future (http/http-request {:url "x"}))] [@a @b])"#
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
    fn try_handlers_nest_as_deep_as_they_are_written() {
        let mut body = "6".to_string();
        for level in (1..=8).rev() {
            body = format!("(try (fn [] {level}) (fn [e{level}] {body}))");
        }
        assert!(codes(&body).is_empty());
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
            codes(r#"^{:timeout-ms 0} (http/http-request {:url "x"})"#),
            ["E147"]
        );
        assert_eq!(
            codes("^{:mode :all :deadline-ms 0} (wf/wait-for-instances [(:id data)])"),
            ["E147"]
        );
        assert_eq!(codes("(wf/wait-for-signal {:timeout-ms -1})"), ["E147"]);
        assert_eq!(codes("^{:timeout-ms 0} (child/run {})"), ["E147"]);
    }

    #[test]
    fn a_step_in_on_wait_shares_no_id_with_a_step_around_the_wait() {
        let around = |inner: &str| {
            format!(
                r#"(let [w ^{{:on-wait (fn [s] (let [{inner} (http/http-request {{:url "a"}})] {inner}))}} (wf/wait-for-signal {{:timeout-ms 1000}})
        x (http/http-request {{:url "b"}})]
    x)"#
            )
        };
        assert!(codes(&around("x-notify")).is_empty());
        let found = check(r#"{:name "x"}"#, &around("x"), Some(&catalog()));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].code, "E152");
        assert!(found[0].message.contains("the id `x`"), "{found:?}");
        // An `:id` counts as a bound name does, whichever comes first.
        assert_eq!(
            codes(
                r#"(let [notify (http/http-request {:url "a"})
        w ^{:on-wait (fn [s] ^{:id "notify"} (http/http-request {:url "b"}))} (wf/wait-for-signal {:timeout-ms 1000})]
    w)"#
            ),
            ["E152"]
        );
        // A step in a mapping form's body is named apart from the steps
        // around it, and the language refuses it a name one of them has.
        assert_eq!(
            codes(
                r#"(let [notify (http/http-request {:url "a"})
        w ^{:on-wait (fn [s] (mapv (fn [i] ^{:id "notify"} (http/http-request {:url "b"})) [1 2]))} (wf/wait-for-signal {:timeout-ms 1000})]
    w)"#
            ),
            ["E152"]
        );
    }
    const SIGNAL: &str = r#"^{:id "approve"} (wf/wait-for-signal {})"#;

    #[test]
    fn an_unnamed_step_before_a_long_wait_is_warned() {
        let body = format!(
            r#"(do (http/http-request {{:url "a"}}) {SIGNAL} (control/start {{:workflowId "w"}}))"#
        );
        // The first call, not the one after the wait; the wait is named.
        assert_eq!(unnamed(&body), ["(http/http-request"]);
        let diags = check(r#"{:name "x"}"#, &body, Some(&catalog()));
        assert_eq!(
            diags.iter().map(|d| d.code.as_str()).collect::<Vec<_>>(),
            ["W085"],
            "{diags:?}"
        );
    }

    #[test]
    fn a_named_or_bound_step_is_not_warned() {
        let named = format!(r#"(do ^{{:id "fetch"}} (http/http-request {{:url "a"}}) {SIGNAL})"#);
        assert!(unnamed(&named).is_empty(), "{:?}", unnamed(&named));
        let bound = format!(r#"(let [fetched (http/http-request {{:url "a"}})] {SIGNAL})"#);
        assert!(unnamed(&bound).is_empty(), "{:?}", unnamed(&bound));
        // `_` names nothing: the step's id is still synthetic.
        let wildcard = format!(r#"(let [_ (http/http-request {{:url "a"}})] {SIGNAL})"#);
        assert_eq!(unnamed(&wildcard), ["(http/http-request"]);
    }

    #[test]
    fn an_unnamed_long_wait_is_warned_itself() {
        assert_eq!(unnamed("(wf/wait-for-signal {})"), ["(wf/wait-for-signal"]);
        assert_eq!(
            unnamed("^{:timeout-ms 5000} (waiter/park-until {})"),
            ["^{:timeout-ms"]
        );
    }

    #[test]
    fn only_a_long_delay_is_a_long_wait() {
        let short = r#"(do (http/http-request {:url "a"}) ^{:id "pause"} (wf/delay 5000))"#;
        assert!(unnamed(short).is_empty(), "{:?}", unnamed(short));
        let long = r#"(do (http/http-request {:url "a"}) ^{:id "pause"} (wf/delay 7200000))"#;
        assert_eq!(unnamed(long), ["(http/http-request"]);
        let computed =
            r#"(do (http/http-request {:url "a"}) ^{:id "pause"} (wf/delay (:ms data)))"#;
        assert_eq!(unnamed(computed), ["(http/http-request"]);
    }

    #[test]
    fn an_unnamed_step_in_a_loop_that_waits_is_warned() {
        let body = format!(
            r#"(mapv (fn [item] (do {SIGNAL} (http/http-request {{:url "a"}}))) (:items data))"#
        );
        // The loop too: every record inside it is found under its id.
        assert_eq!(unnamed(&body), ["(mapv", "(http/http-request"]);
    }

    #[test]
    fn a_workflow_that_is_not_durable_is_not_warned() {
        let body = format!(r#"(do (http/http-request {{:url "a"}}) {SIGNAL})"#);
        assert!(unnamed_in(r#"{:name "x" :durable false}"#, &body).is_empty());
    }

    #[test]
    fn one_map_wait_and_branch_under_let_and_on_wait_and_parallel_are_warned() {
        // One-map `(wf/wait-for-signal {:id "approve"})` gets a synthetic step
        // id in the compiler (options map is only parsed with >=2 args).
        assert_eq!(
            unnamed(r#"(wf/wait-for-signal {:id "approve"})"#),
            ["(wf/wait-for-signal"]
        );
        // Steps inside `if` branches bound by `let` receive synthetic ids.
        let branched = format!(
            r#"(let [res (if (:flag data) (http/http-request {{:url "a"}}) (http/http-request {{:url "b"}}))] {SIGNAL})"#
        );
        assert_eq!(
            unnamed(&branched),
            ["(http/http-request", "(http/http-request"]
        );
        // Steps inside `:on-wait` run right before the wait parks; steps inside
        // `:on-timeout` run after the wait times out.
        let with_hooks = r#"^{:id "approve" :on-wait (fn [req] (http/http-request {:url "notify"})) :on-timeout (fn [] (http/http-request {:url "fallback"}))} (wf/wait-for-signal {})"#;
        assert_eq!(unnamed(with_hooks), ["(http/http-request"]);
        // Arguments to the last long wait evaluate before the wait parks.
        let arg_before_wait =
            r#"^{:id "pause"} (wf/delay (:ms (http/http-request {:url "calc"})))"#;
        assert_eq!(unnamed(arg_before_wait), ["(http/http-request"]);
        // Concurrent sibling branch in `parallel` (futures `let`) after a waiting branch:
        // a multi-step branch is a step of its own named `b`, and gives that name to none
        // of its calls, so both are unnamed and warned.
        let parallel_body = format!(
            r#"(let [a (future {SIGNAL}) b (future (do (http/http-request {{:url "x"}}) (http/http-request {{:url "y"}})))] {{:a @a :b @b}})"#
        );
        assert_eq!(
            unnamed(&parallel_body),
            ["(http/http-request", "(http/http-request"]
        );
    }

    #[test]
    fn a_published_workflow_agent_that_parks_is_a_long_wait() {
        let mut agents: Vec<AgentInfo> = catalog().agents().to_vec();
        agents.push(AgentInfo {
            id: "child-wf".into(),
            name: "Child".into(),
            description: "Published workflow".into(),
            has_side_effects: true,
            supports_connections: false,
            integration_ids: vec![],
            capabilities: vec![CapabilityInfo {
                id: "run".into(),
                name: "run".into(),
                display_name: None,
                summary: None,
                description: None,
                input_type: "Value".into(),
                inputs: vec![],
                output: FieldTypeInfo {
                    type_name: "Value".into(),
                    display_name: None,
                    description: None,
                    format: None,
                    nullable: false,
                    items: None,
                    fields: None,
                    type_ref: None,
                    definitions: None,
                },
                has_side_effects: true,
                is_idempotent: false,
                rate_limited: false,
                suspends: false,
                known_errors: vec![],
                tags: vec![],
                workflow_run: Some(runtara_dsl::agent_meta::WorkflowRunTarget {
                    workflow_id: "child-wf".into(),
                    version: 1,
                    parks: true,
                }),
            }],
        });
        let cat = AgentCatalog::from_agents(agents);
        let source = r#"
(ns w
  (:require [runtara.core :as wf]
            [http :as http]
            [child-wf :as child]))
(def config {:name "x"})
(defn run [data]
  (do (http/http-request {:url "a"})
      ^{:id "call-child"} (child/run {})))
"#;
        let workflow = runtara_dsl::lisp_steps::parse_workflow(source).unwrap();
        let diags = check_lisp_workflow_against(&workflow, Some(&cat));
        let w085: Vec<_> = diags.iter().filter(|d| d.code == "W085").collect();
        assert_eq!(w085.len(), 1, "{w085:?}");
        assert!(
            !diags.iter().any(|d| d.code == "W083"),
            "W083 must not be emitted for unnamed step before wait: {diags:?}"
        );
    }
}

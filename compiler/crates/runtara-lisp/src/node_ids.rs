// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Construct ids: the name of each construct of a workflow, as a canvas and the analyses
//! refer to it.

use std::collections::{BTreeSet, HashMap, HashSet};

use runtara_durable_keys::{normalize_step_id, numbered_step_id};
pub use runtara_lisp_rt::tables::IdFrom;

use crate::ast::*;
use crate::span::{NodeId, Span, Spanned};

/// Options controlling which non-step constructs receive canvas node IDs in [`NodeIdMap`].
///
/// Durable runtime step IDs ([`step_ids`]) are unaffected by these options.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NodeIdOptions {
    /// Also expand pure `(try ...)` and `(mapv ...)` / `(pmap ...)` / `(map-indexed ...)` forms
    /// whose bodies call a `defn-` helper that can `(fail ...)`.
    pub expand_pure_control_flow: bool,
}

/// The id of every construct in a workflow that a canvas shows as a node: each step, each
/// branching form, each pure `let` binding. Ids are assigned in source order and are the same
/// on every build of the same tree.
///
/// Every id is a step ID as `runtara_durable_keys` has it: lowercase letters, digits and
/// `-`. A construct's name (its `:id`, or the name it is bound to) is normalized into one
/// (`order_total` is `order-total`).
///
/// A step with no name is named after what it does: a call after its effect
/// (`store/get-order` is `get-order`), a loop `while`, a mapping form `split`. A step's id is
/// never a number: a step's records are kept under its id, so an id that came from where the
/// step is would pass one step's records to another when an edit moves the steps (delete
/// the first of three calls, and the third would be given the second's records). A step that
/// asks for an id another step has is a clash ([`NodeIdMap::clash`]): the map numbers it
/// (`order-2`), so that a canvas can show a workflow being edited, and the compiler refuses
/// it, asking for a name of its own. A construct that is no step has no records, and one with
/// no name is numbered after its kind (`if-2`).
///
/// The maps are keyed by [`NodeId`], which a clone keeps, so a map stays valid across clones
/// and moves of the workflow tree.
pub struct NodeIdMap {
    pub let_binding_ids: HashMap<NodeId, String>,
    pub expr_node_ids: HashMap<NodeId, String>,
    /// Multi-step parallel branch step IDs, keyed by `branch.name.id`.
    pub branch_node_ids: HashMap<NodeId, String>,
    pub pure_binding_ids: BTreeSet<String>,
    pub pure_binding_order: Vec<String>,
    /// Where each construct is in the source, by id.
    spans: HashMap<String, Span>,
    /// The ids that are steps': a call's, a mapping form's, a loop's.
    steps: HashSet<String>,
    /// The ids made from a name: an `:id`, or the name a construct is bound to.
    named: HashSet<String>,
    /// The steps given a number because another step has the id they ask for: by the id
    /// given, the one asked for.
    clashes: HashMap<String, String>,
    /// Source-order list of step clashes: `(assigned_id, requested_id, span)`.
    clash_list: Vec<(String, String, Span)>,
    used_ids: HashSet<String>,
    /// Synthetic counter for non-step canvas constructs (`if-1`, `bind-2`, `try-3`, ...).
    non_step_synthetic_counter: usize,
    /// How many `fail`s have been named. They are counted apart, so naming them moves no
    /// other construct's number.
    fail_counter: usize,
    /// The ids that are `fail`s'.
    fails: HashSet<String>,
    options: NodeIdOptions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pass {
    Steps,
    NonSteps,
}

impl NodeIdMap {
    pub fn build(wf: &LispWorkflow) -> Self {
        Self::build_with_options(wf, NodeIdOptions::default())
    }

    pub fn build_with_options(wf: &LispWorkflow, options: NodeIdOptions) -> Self {
        let mut map = Self {
            let_binding_ids: HashMap::new(),
            expr_node_ids: HashMap::new(),
            branch_node_ids: HashMap::new(),
            pure_binding_ids: BTreeSet::new(),
            pure_binding_order: Vec::new(),
            spans: HashMap::new(),
            steps: HashSet::new(),
            named: HashSet::new(),
            clashes: HashMap::new(),
            clash_list: Vec::new(),
            used_ids: RESERVED_STEP_IDS.iter().map(|id| id.to_string()).collect(),
            non_step_synthetic_counter: 0,
            fail_counter: 0,
            fails: HashSet::new(),
            options,
        };
        // Pass 1: assign IDs to effect steps only, so no pure binding or control-flow
        // construct can ever steal or shift a durable step's ID.
        // Pass 2: assign IDs to non-step canvas constructs, sharing `used_ids` so every
        // canvas node ID stays globally unique.
        for pass in [Pass::Steps, Pass::NonSteps] {
            let mut later = Vec::new();
            map.visit(&wf.body, None, &mut later, pass, &wf.helpers);
            // What the values hold, in the order met; a value inside one is met in its turn.
            let mut next = 0;
            while next < later.len() {
                let held = later[next];
                next += 1;
                map.visit(held, None, &mut later, pass, &wf.helpers);
            }
        }
        // The two ids every workflow has: its parameters, and the pure expression it ends in.
        map.spans.insert("start".to_string(), wf.run_params.span);
        if let Some(span) = output_span(&wf.body) {
            map.spans.insert("finish".to_string(), span);
        }
        map
    }

    fn is_expanded(&self, expr: &Expr, helpers: &[LispHelper]) -> bool {
        if self.options.expand_pure_control_flow {
            expr.has_expandable_control_flow_with(helpers)
        } else {
            expr.has_flow_nodes()
        }
    }

    /// Where the construct with this id is in the source.
    pub fn span(&self, id: &str) -> Option<Span> {
        self.spans.get(id).copied()
    }

    /// The options this map was built with.
    pub fn options(&self) -> NodeIdOptions {
        self.options
    }

    /// Whether the construct with this id was given it from a name (an `:id`, or the name it
    /// is bound to), not made from what it is. It says nothing of a `:name`.
    pub fn is_named(&self, id: &str) -> bool {
        self.named.contains(id)
    }

    /// The id the step with id `id` asks for, where another step has it: the step was given
    /// a number in its place, which the compiler does not accept.
    pub fn clash(&self, id: &str) -> Option<&str> {
        self.clashes.get(id).map(String::as_str)
    }

    /// Every step clash in assignment order: `(assigned_id, requested_id, span)`.
    pub fn step_clashes(&self) -> &[(String, String, Span)] {
        &self.clash_list
    }

    /// The id of a step: its `:id` or the name it is bound to, else [`unnamed_step_id`]. One
    /// another step has is numbered, and noted as a clash.
    fn alloc_step_id(&mut self, preferred: Option<&str>, step: &Expr, span: Span) -> String {
        self.alloc_step_id_raw(preferred, span, || unnamed_step_id(step))
    }

    /// The id of a multi-step parallel branch: its binding name, else `"branch"`.
    fn alloc_branch_step_id(&mut self, name: &str, span: Span) -> String {
        self.alloc_step_id_raw(Some(name), span, || "branch".to_string())
    }

    fn alloc_step_id_raw(
        &mut self,
        preferred: Option<&str>,
        span: Span,
        fallback: impl FnOnce() -> String,
    ) -> String {
        let named = preferred.filter(|n| *n != "_").and_then(normalize_step_id);
        let wanted = named.clone().unwrap_or_else(fallback);
        let mut id = wanted.clone();
        let mut n = 2usize;
        while !self.used_ids.insert(id.clone()) {
            id = numbered_step_id(&wanted, n);
            n += 1;
        }
        if id != wanted {
            self.clashes.insert(id.clone(), wanted.clone());
            self.clash_list.push((id.clone(), wanted, span));
        }
        if named.is_some() {
            self.named.insert(id.clone());
        }
        id
    }

    /// An id for a non-step construct, using the non-step synthetic counter while avoiding all
    /// already-assigned IDs (including all step IDs from Pass 1).
    fn alloc_non_step_id(&mut self, preferred: Option<&str>, prefix: &str) -> String {
        if let Some(name) = preferred.filter(|n| *n != "_").and_then(normalize_step_id) {
            let mut cand = name.clone();
            let mut n = 2usize;
            while !self.used_ids.insert(cand.clone()) {
                cand = numbered_step_id(&name, n);
                n += 1;
            }
            self.named.insert(cand.clone());
            return cand;
        }
        loop {
            self.non_step_synthetic_counter += 1;
            let cand = numbered_step_id(prefix, self.non_step_synthetic_counter);
            if self.used_ids.insert(cand.clone()) {
                return cand;
            }
        }
    }

    /// Name the constructs of `spanned`. A value that is no construct itself (a literal, a
    /// function's arguments) may still hold steps: it is put in `later`, to be named once
    /// every construct outside such values has its number.
    fn visit<'a>(
        &mut self,
        spanned: &'a Spanned<Expr>,
        binding_name: Option<&str>,
        later: &mut Vec<&'a Spanned<Expr>>,
        pass: Pass,
        helpers: &[LispHelper],
    ) {
        let expr = &spanned.node;
        match expr {
            Expr::Let { bindings, body } => {
                // A `let` that is only a futures group is named as the group.
                let group_name = if is_futures_let(expr) {
                    binding_name
                } else {
                    None
                };
                for b in bindings {
                    let b_name = b.pattern.step_name().or(group_name);
                    if self.is_expanded(&b.value.node, helpers) {
                        self.visit(&b.value, b_name, later, pass, helpers);
                    } else if pass == Pass::NonSteps {
                        let id = self.alloc_non_step_id(b_name, "bind");
                        self.let_binding_ids.insert(b.value.id, id.clone());
                        self.spans.insert(id.clone(), b.span());
                        self.pure_binding_ids.insert(id.clone());
                        self.pure_binding_order.push(id);
                        self.visit_fails(&b.value);
                    }
                    for def in b.pattern.default_exprs() {
                        if def.node.is_effectful() {
                            later.push(def);
                        } else if pass == Pass::NonSteps {
                            self.visit_fails(def);
                        }
                    }
                }
                self.visit(body, binding_name, later, pass, helpers);
            }
            Expr::Do(exprs) => {
                for (i, e) in exprs.iter().enumerate() {
                    let is_last = i + 1 == exprs.len();
                    self.visit(
                        e,
                        if is_last { binding_name } else { None },
                        later,
                        pass,
                        helpers,
                    );
                }
            }
            Expr::Recur(args) => {
                for a in args {
                    self.visit(a, None, later, pass, helpers);
                }
            }
            Expr::Parallel { branches } => {
                if pass == Pass::NonSteps {
                    let id = self.alloc_non_step_id(binding_name, "parallel");
                    self.spans.insert(id.clone(), spanned.span);
                    self.expr_node_ids.insert(spanned.id, id);
                }
                for br in branches {
                    if let Some(t) = &br.timeout_ms {
                        if t.node.is_effectful() {
                            later.push(t);
                        } else if pass == Pass::NonSteps {
                            self.visit_fails(t);
                        }
                    }
                    let preferred_id = br.id.as_deref().unwrap_or(&br.name.node);
                    if is_single_step_branch(&br.value.node) {
                        self.visit_single_step_branch(
                            &br.value,
                            preferred_id,
                            later,
                            pass,
                            helpers,
                        );
                    } else {
                        // A multi-step (or pure) parallel body lowers into a `Branch` step named
                        // after the future's explicit `:id` or binding; allocate that step ID here
                        // and do not hand the branch name to an inner tail step (which would clash).
                        if pass == Pass::Steps {
                            let id = self.alloc_branch_step_id(preferred_id, br.name.span);
                            self.spans.insert(id.clone(), br.name.span);
                            self.steps.insert(id.clone());
                            self.branch_node_ids.insert(br.name.id, id);
                        }
                        self.visit(&br.value, None, later, pass, helpers);
                    }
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
                if pass == Pass::NonSteps {
                    let id = self.alloc_non_step_id(binding_name, "if");
                    self.spans.insert(id.clone(), spanned.span);
                    self.expr_node_ids.insert(spanned.id, id);
                }
                if cond.node.is_effectful() {
                    later.push(cond);
                } else if pass == Pass::NonSteps {
                    self.visit_fails(cond);
                }
                self.visit(then_branch, None, later, pass, helpers);
                if let Some(el) = else_branch {
                    self.visit(el, None, later, pass, helpers);
                }
            }
            Expr::When { cond, body } | Expr::WhenNot { cond, body } => {
                if pass == Pass::NonSteps {
                    let id = self.alloc_non_step_id(binding_name, "if");
                    self.spans.insert(id.clone(), spanned.span);
                    self.expr_node_ids.insert(spanned.id, id);
                }
                if cond.node.is_effectful() {
                    later.push(cond);
                } else if pass == Pass::NonSteps {
                    self.visit_fails(cond);
                }
                self.visit(body, None, later, pass, helpers);
            }
            Expr::IfLet {
                binding,
                then_branch,
                else_branch,
            } => {
                if pass == Pass::NonSteps {
                    for def in binding.pattern.default_exprs() {
                        self.visit_fails(def);
                    }
                }
                let val_name = binding.pattern.step_name();
                if self.is_expanded(&binding.value.node, helpers) {
                    self.visit(&binding.value, val_name, later, pass, helpers);
                } else if pass == Pass::NonSteps {
                    self.visit_fails(&binding.value);
                }
                if pass == Pass::NonSteps {
                    let id = self.alloc_non_step_id(binding_name, "if");
                    self.spans.insert(id.clone(), spanned.span);
                    self.expr_node_ids.insert(spanned.id, id);
                }
                self.visit(then_branch, None, later, pass, helpers);
                if let Some(el) = else_branch {
                    self.visit(el, None, later, pass, helpers);
                }
            }
            Expr::WhenLet { binding, body } => {
                if pass == Pass::NonSteps {
                    for def in binding.pattern.default_exprs() {
                        self.visit_fails(def);
                    }
                }
                let val_name = binding.pattern.step_name();
                if self.is_expanded(&binding.value.node, helpers) {
                    self.visit(&binding.value, val_name, later, pass, helpers);
                } else if pass == Pass::NonSteps {
                    self.visit_fails(&binding.value);
                }
                if pass == Pass::NonSteps {
                    let id = self.alloc_non_step_id(binding_name, "if");
                    self.spans.insert(id.clone(), spanned.span);
                    self.expr_node_ids.insert(spanned.id, id);
                }
                self.visit(body, None, later, pass, helpers);
            }
            Expr::And(items) | Expr::Or(items) => {
                if pass == Pass::NonSteps {
                    let id = self.alloc_non_step_id(binding_name, "if");
                    self.spans.insert(id.clone(), spanned.span);
                    self.expr_node_ids.insert(spanned.id, id);
                }
                for item in items {
                    if self.is_expanded(&item.node, helpers) {
                        self.visit(item, None, later, pass, helpers);
                    } else if pass == Pass::NonSteps {
                        self.visit_fails(item);
                    }
                }
            }
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                if pass == Pass::NonSteps {
                    let id = self.alloc_non_step_id(binding_name, "case");
                    self.spans.insert(id.clone(), spanned.span);
                    self.expr_node_ids.insert(spanned.id, id);
                }
                if scrutinee.node.is_effectful() {
                    later.push(scrutinee);
                } else if pass == Pass::NonSteps {
                    self.visit_fails(scrutinee);
                }
                for (_, arm) in arms {
                    self.visit(arm, None, later, pass, helpers);
                }
                if let Some(el) = else_branch {
                    self.visit(el, None, later, pass, helpers);
                }
            }
            Expr::Cond { arms, else_branch } => {
                if pass == Pass::NonSteps {
                    let id = self.alloc_non_step_id(binding_name, "cond");
                    self.spans.insert(id.clone(), spanned.span);
                    self.expr_node_ids.insert(spanned.id, id);
                }
                for (test, arm) in arms {
                    if test.node.is_effectful() {
                        later.push(test);
                    } else if pass == Pass::NonSteps {
                        self.visit_fails(test);
                    }
                    self.visit(arm, None, later, pass, helpers);
                }
                if let Some(el) = else_branch {
                    self.visit(el, None, later, pass, helpers);
                }
            }
            Expr::Try {
                body,
                catch_arms,
                else_branch,
                ..
            } => {
                if pass == Pass::NonSteps {
                    let id = self.alloc_non_step_id(binding_name, "try");
                    self.spans.insert(id.clone(), spanned.span);
                    self.expr_node_ids.insert(spanned.id, id);
                }
                self.visit(body, None, later, pass, helpers);
                for (cond, h) in catch_arms {
                    if cond.node.is_effectful() {
                        later.push(cond);
                    } else if pass == Pass::NonSteps {
                        self.visit_fails(cond);
                    }
                    self.visit(h, None, later, pass, helpers);
                }
                if let Some(el) = else_branch {
                    self.visit(el, None, later, pass, helpers);
                }
            }
            // A function given to a call: the steps in its body are steps like any others.
            Expr::Fn { body, .. } => self.visit(body, None, later, pass, helpers),
            step if step.is_effect_step() => {
                if pass == Pass::Steps {
                    let id =
                        self.alloc_step_id(step.explicit_id().or(binding_name), step, spanned.span);
                    self.spans.insert(id.clone(), spanned.span);
                    self.steps.insert(id.clone());
                    self.expr_node_ids.insert(spanned.id, id);
                }
                match step {
                    Expr::Split(s) => {
                        if s.collection.node.is_effectful() {
                            later.push(&s.collection);
                        } else if pass == Pass::NonSteps {
                            self.visit_fails(&s.collection);
                        }
                        if let Some(t) = &s.timeout_ms {
                            if t.node.is_effectful() {
                                later.push(t);
                            } else if pass == Pass::NonSteps {
                                self.visit_fails(t);
                            }
                        }
                        self.visit(&s.body, None, later, pass, helpers);
                    }
                    Expr::Loop(l) => {
                        for b in &l.bindings {
                            self.visit(&b.value, None, later, pass, helpers);
                            for def in b.pattern.default_exprs() {
                                if def.node.is_effectful() {
                                    later.push(def);
                                } else if pass == Pass::NonSteps {
                                    self.visit_fails(def);
                                }
                            }
                        }
                        if let Some(t) = &l.timeout_ms {
                            if t.node.is_effectful() {
                                later.push(t);
                            } else if pass == Pass::NonSteps {
                                self.visit_fails(t);
                            }
                        }
                        self.visit(&l.body, None, later, pass, helpers);
                    }
                    // A step in a call's arguments or options is a step of its own.
                    Expr::Call(call) => {
                        for arg in &call.args {
                            self.visit(arg, None, later, pass, helpers);
                        }
                        for (_, value) in &call.options {
                            self.visit(value, None, later, pass, helpers);
                        }
                    }
                    _ => {}
                }
            }
            // A place the workflow ends itself. It is a function, and nothing records it,
            // but a canvas shows it and must be able to say which one it means.
            Expr::PureCall {
                op: PureOp::Fail,
                args,
            } => {
                if pass == Pass::NonSteps {
                    self.record_fail(spanned, binding_name);
                }
                for arg in args {
                    if arg.node.is_effectful() {
                        later.push(arg);
                    } else if pass == Pass::NonSteps {
                        self.visit_fails(arg);
                    }
                }
            }
            // A value built from others. A step among them is a step of the workflow, named
            // after the constructs that stand on their own, so that none of those is
            // renumbered by what a value happens to hold.
            Expr::Vector(items) | Expr::Set(items) => {
                for item in items {
                    if self.is_expanded(&item.node, helpers) {
                        later.push(item);
                    } else if pass == Pass::NonSteps {
                        self.visit_fails(item);
                    }
                }
            }
            Expr::Map(entries) => {
                for (_, value) in entries {
                    if self.is_expanded(&value.node, helpers) {
                        later.push(value);
                    } else if pass == Pass::NonSteps {
                        self.visit_fails(value);
                    }
                }
            }
            Expr::PureCall { args, .. } | Expr::HelperCall { args, .. } => {
                for arg in args {
                    if self.is_expanded(&arg.node, helpers) {
                        later.push(arg);
                    } else if pass == Pass::NonSteps {
                        self.visit_fails(arg);
                    }
                }
            }
            Expr::KeywordLookup {
                target, default, ..
            } => {
                if self.is_expanded(&target.node, helpers) {
                    later.push(target);
                } else if pass == Pass::NonSteps {
                    self.visit_fails(target);
                }
                if let Some(def) = default {
                    if self.is_expanded(&def.node, helpers) {
                        later.push(def);
                    } else if pass == Pass::NonSteps {
                        self.visit_fails(def);
                    }
                }
            }
            Expr::Coll {
                op,
                init,
                collection,
                body,
                ..
            } => {
                let expand_as_split = matches!(op, CollOp::Mapv { .. } | CollOp::MapIndexed { .. })
                    && (self.is_expanded(&body.node, helpers)
                        || (self.options.expand_pure_control_flow
                            && body.node.can_fail_with(helpers)));
                if expand_as_split {
                    if pass == Pass::NonSteps {
                        let id = self.alloc_non_step_id(binding_name, "split");
                        self.spans.insert(id.clone(), spanned.span);
                        self.expr_node_ids.insert(spanned.id, id);
                    }
                    if let Some(i) = init {
                        if self.is_expanded(&i.node, helpers) {
                            later.push(i);
                        } else if pass == Pass::NonSteps {
                            self.visit_fails(i);
                        }
                    }
                    if self.is_expanded(&collection.node, helpers) {
                        later.push(collection);
                    } else if pass == Pass::NonSteps {
                        self.visit_fails(collection);
                    }
                    self.visit(body, None, later, pass, helpers);
                } else {
                    for sub in init
                        .as_deref()
                        .into_iter()
                        .chain([collection.as_ref(), body.as_ref()])
                    {
                        if self.is_expanded(&sub.node, helpers) {
                            later.push(sub);
                        } else if pass == Pass::NonSteps {
                            self.visit_fails(sub);
                        }
                    }
                }
            }
            Expr::Loop(_) if pass == Pass::NonSteps => {
                self.visit_fails(spanned);
            }
            _ => {}
        }
    }

    fn visit_single_step_branch<'a>(
        &mut self,
        spanned: &'a Spanned<Expr>,
        branch_name: &str,
        later: &mut Vec<&'a Spanned<Expr>>,
        pass: Pass,
        helpers: &[LispHelper],
    ) {
        match &spanned.node {
            Expr::Do(exprs) if exprs.len() == 1 => {
                self.visit_single_step_branch(&exprs[0], branch_name, later, pass, helpers);
            }
            Expr::Try {
                body,
                catch_arms,
                else_branch,
                ..
            } => {
                if pass == Pass::NonSteps {
                    let id = self.alloc_non_step_id(None, "try");
                    self.spans.insert(id.clone(), spanned.span);
                    self.expr_node_ids.insert(spanned.id, id);
                }
                self.visit_single_step_branch(body, branch_name, later, pass, helpers);
                for (cond, h) in catch_arms {
                    if cond.node.is_effectful() {
                        later.push(cond);
                    } else if pass == Pass::NonSteps {
                        self.visit_fails(cond);
                    }
                    self.visit(h, None, later, pass, helpers);
                }
                if let Some(el) = else_branch {
                    self.visit(el, None, later, pass, helpers);
                }
            }
            _ => self.visit(spanned, Some(branch_name), later, pass, helpers),
        }
    }

    fn record_fail(&mut self, spanned: &Spanned<Expr>, binding_name: Option<&str>) {
        if self.expr_node_ids.contains_key(&spanned.id) {
            return;
        }
        let id = if let Some(name) = binding_name
            .filter(|n| *n != "_")
            .and_then(normalize_step_id)
        {
            let mut cand = name.clone();
            let mut n = 2usize;
            while !self.used_ids.insert(cand.clone()) {
                cand = numbered_step_id(&name, n);
                n += 1;
            }
            self.named.insert(cand.clone());
            cand
        } else {
            loop {
                self.fail_counter += 1;
                let candidate = numbered_step_id("fail", self.fail_counter);
                if self.used_ids.insert(candidate.clone()) {
                    break candidate;
                }
            }
        };
        self.spans.insert(id.clone(), spanned.span);
        self.fails.insert(id.clone());
        self.expr_node_ids.insert(spanned.id, id);
    }

    /// Record any `fail` calls inside pure expressions without allocating construct ids for
    /// pure branching or binding forms inside them.
    fn visit_fails(&mut self, spanned: &Spanned<Expr>) {
        match &spanned.node {
            Expr::PureCall {
                op: PureOp::Fail,
                args,
            } => {
                self.record_fail(spanned, None);
                for a in args {
                    self.visit_fails(a);
                }
            }
            Expr::Vector(items) | Expr::Set(items) | Expr::Do(items) | Expr::Recur(items) => {
                for item in items {
                    self.visit_fails(item);
                }
            }
            Expr::Map(entries) => {
                for (_, v) in entries {
                    self.visit_fails(v);
                }
            }
            Expr::KeywordLookup {
                target, default, ..
            } => {
                self.visit_fails(target);
                if let Some(d) = default {
                    self.visit_fails(d);
                }
            }
            Expr::PureCall { args, .. } | Expr::HelperCall { args, .. } => {
                for a in args {
                    self.visit_fails(a);
                }
            }
            Expr::Coll {
                init,
                collection,
                body,
                ..
            } => {
                if let Some(i) = init {
                    self.visit_fails(i);
                }
                self.visit_fails(collection);
                self.visit_fails(body);
            }
            Expr::Let { bindings, body } => {
                for b in bindings {
                    self.visit_fails(&b.value);
                    for def in b.pattern.default_exprs() {
                        self.visit_fails(def);
                    }
                }
                self.visit_fails(body);
            }
            Expr::Loop(l) => {
                for b in &l.bindings {
                    self.visit_fails(&b.value);
                    for def in b.pattern.default_exprs() {
                        self.visit_fails(def);
                    }
                }
                if let Some(t) = &l.timeout_ms {
                    self.visit_fails(t);
                }
                self.visit_fails(&l.body);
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
                self.visit_fails(cond);
                self.visit_fails(then_branch);
                if let Some(el) = else_branch {
                    self.visit_fails(el);
                }
            }
            Expr::When { cond, body } | Expr::WhenNot { cond, body } => {
                self.visit_fails(cond);
                self.visit_fails(body);
            }
            Expr::IfLet {
                binding,
                then_branch,
                else_branch,
            } => {
                self.visit_fails(&binding.value);
                for def in binding.pattern.default_exprs() {
                    self.visit_fails(def);
                }
                self.visit_fails(then_branch);
                if let Some(el) = else_branch {
                    self.visit_fails(el);
                }
            }
            Expr::WhenLet { binding, body } => {
                self.visit_fails(&binding.value);
                for def in binding.pattern.default_exprs() {
                    self.visit_fails(def);
                }
                self.visit_fails(body);
            }
            Expr::And(items) | Expr::Or(items) => {
                for item in items {
                    self.visit_fails(item);
                }
            }
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                self.visit_fails(scrutinee);
                for (_, arm) in arms {
                    self.visit_fails(arm);
                }
                if let Some(el) = else_branch {
                    self.visit_fails(el);
                }
            }
            Expr::Cond { arms, else_branch } => {
                for (test, arm) in arms {
                    self.visit_fails(test);
                    self.visit_fails(arm);
                }
                if let Some(el) = else_branch {
                    self.visit_fails(el);
                }
            }
            Expr::Try {
                body,
                catch_arms,
                else_branch,
                ..
            } => {
                self.visit_fails(body);
                for (cond, h) in catch_arms {
                    self.visit_fails(cond);
                    self.visit_fails(h);
                }
                if let Some(el) = else_branch {
                    self.visit_fails(el);
                }
            }
            Expr::Fn { body, .. } => self.visit_fails(body),
            _ => {}
        }
    }
}

/// A step's id, and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepId {
    pub id: String,
    /// [`IdFrom::Name`] where the id was made from the step's `:id` or the name it is bound
    /// to, [`IdFrom::Derived`] where it was made from what the step does.
    pub id_from: IdFrom,
    /// The id the step asks for, where another step has it ([`NodeIdMap::clash`]): `id` is
    /// then numbered, which no compiled program has.
    pub clash: Option<String>,
}

/// The id of every `fail` in a workflow's body, by where it is in the source: `(start, end)`
/// of its span. A `fail` is no step and nothing records it, so its id may be numbered
/// (`fail-2`): it names the place for a canvas and for a plug that is told the `fail` ran.
/// A `fail` in a `defn-` helper's body has no id: it is no construct of the workflow's.
pub fn fail_ids(wf: &LispWorkflow) -> std::collections::BTreeMap<(usize, usize), FailId> {
    let map = NodeIdMap::build(wf);
    map.fails
        .iter()
        .filter_map(|id| {
            map.span(id).map(|span| {
                let fail = FailId {
                    id: id.clone(),
                    id_from: if map.is_named(id) {
                        IdFrom::Name
                    } else {
                        IdFrom::Derived
                    },
                };
                ((span.start, span.end), fail)
            })
        })
        .collect()
}

/// A `fail`'s id, and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailId {
    pub id: String,
    /// [`IdFrom::Name`] where the id was made from the name the `fail` is bound to,
    /// [`IdFrom::Derived`] where it is numbered (`fail-1`).
    pub id_from: IdFrom,
}

/// Whether a parallel branch's body lowers directly to a single step (`GExpr::is_step`),
/// rather than needing a wrapping `Branch` step named after the future's binding.
fn is_single_step_branch(expr: &Expr) -> bool {
    match expr {
        e if e.is_effect_step() => true,
        Expr::Do(items) if items.len() == 1 => is_single_step_branch(&items[0].node),
        Expr::Try { body, .. } => is_single_step_branch(&body.node),
        _ => false,
    }
}

/// The id of every step of a workflow (a call, a mapping form, a loop, or a multi-step
/// parallel branch), by where the form is in the source: the start and the end of its span.
/// The ids are [`NodeIdMap`]'s, so a compiled program names a step as a canvas and the
/// analyses do. A branching form, a `try` and a `fail` have ids too, and are no steps: none
/// is here, so no step is given one.
pub fn step_ids(wf: &LispWorkflow) -> std::collections::BTreeMap<(usize, usize), StepId> {
    let map = NodeIdMap::build(wf);
    map.steps
        .iter()
        .filter_map(|id| {
            map.span(id).map(|span| {
                let step = StepId {
                    id: id.clone(),
                    id_from: if map.is_named(id) {
                        IdFrom::Name
                    } else {
                        IdFrom::Derived
                    },
                    clash: map.clash(id).map(str::to_string),
                };
                ((span.start, span.end), step)
            })
        })
        .collect()
}

/// Where the pure expression a workflow ends in is, when it ends in one: its output.
pub fn output_span(expr: &Spanned<Expr>) -> Option<Span> {
    match &expr.node {
        Expr::Let { body, .. } => output_span(body),
        Expr::Do(xs) => xs.last().and_then(output_span),
        Expr::If {
            then_branch,
            else_branch,
            ..
        }
        | Expr::IfNot {
            then_branch,
            else_branch,
            ..
        }
        | Expr::IfLet {
            then_branch,
            else_branch,
            ..
        } => output_span(then_branch).or_else(|| else_branch.as_deref().and_then(output_span)),
        Expr::When { body, .. } | Expr::WhenNot { body, .. } | Expr::WhenLet { body, .. } => {
            output_span(body)
        }
        Expr::And(items) | Expr::Or(items) => items.last().and_then(output_span),
        Expr::Case {
            arms, else_branch, ..
        } => arms
            .iter()
            .find_map(|(_, arm)| output_span(arm))
            .or_else(|| else_branch.as_deref().and_then(output_span)),
        Expr::Cond { arms, else_branch } => arms
            .iter()
            .find_map(|(_, arm)| output_span(arm))
            .or_else(|| else_branch.as_deref().and_then(output_span)),
        other if !other.is_effectful() => Some(expr.span),
        _ => None,
    }
}

/// The step ID nearest to `text`: [`normalize_step_id`]'s, or `step` where nothing is left.
/// For a message that says what to write in place of an `:id` that is no step ID.
pub fn nearest_step_id(text: &str) -> String {
    normalize_step_id(text).unwrap_or_else(|| "step".to_string())
}

/// The ids no step has: the canvas's start node and finish node have them.
pub const RESERVED_STEP_IDS: [&str; 2] = ["start", "finish"];

/// The id of a step with no name: a call's is its effect's (`store/get-order` is
/// `get-order`), a loop's `while`, a mapping form's `split`.
pub fn unnamed_step_id(expr: &Expr) -> String {
    match expr {
        Expr::Call(call) => unnamed_call_id(&call.namespace, &call.member),
        _ => None,
    }
    .unwrap_or_else(|| step_prefix(expr).to_string())
}

/// The id of a call with no name: its effect's (`store/get-order` is `get-order`), or, where
/// that is reserved ([`RESERVED_STEP_IDS`]), its effect's with the namespace's
/// (`control/start` is `control-start`). Only the call says what it is, so no edit to the
/// steps around it changes it. `None` where the effect's name makes no step id.
pub fn unnamed_call_id(namespace: &str, member: &str) -> Option<String> {
    let id = normalize_step_id(member)?;
    if !RESERVED_STEP_IDS.contains(&id.as_str()) {
        return Some(id);
    }
    let namespace = namespace.rsplit('.').next().unwrap_or(namespace);
    normalize_step_id(&format!("{namespace}-{member}"))
}

/// The kind of a step, as the id of one with no name says it where its effect gives none.
pub fn step_prefix(expr: &Expr) -> &'static str {
    match expr {
        Expr::Call(_) => "call",
        Expr::Split(_) => "split",
        Expr::Loop(_) => "while",
        _ => "expr",
    }
}

/// Whether `e` is the `let` that futures are written as: one futures group, and the map of
/// its results.
pub fn is_futures_let(e: &Expr) -> bool {
    let Expr::Let { bindings, body } = e else {
        return false;
    };
    let [group] = bindings.as_slice() else {
        return false;
    };
    let (Expr::Parallel { branches }, Expr::Map(entries)) = (&group.value.node, &body.node) else {
        return false;
    };
    group
        .pattern
        .single_name()
        .is_some_and(|n| n.starts_with(crate::parse::FUTURES_PREFIX))
        && entries.len() == branches.len()
        && entries.iter().zip(branches).all(|((k, v), b)| {
            matches!(&k.node, MapKey::Keyword(k) if *k == b.name.node)
                && matches!(&v.node, Expr::PureCall { op: PureOp::Deref, args }
                    if matches!(args.as_slice(), [a] if matches!(&a.node, Expr::KeywordLookup { key, .. } if *key == b.name.node)))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse_workflow;

    const SRC: &str = r#"(ns t (:require [runtara.core :as wf] [store :as store]))
(defn run [data]
  (let [order (store/get-order {:id (:id data)})
        total (+ 1 (:total order))
        again ^{:id "order"} (store/get-order {:id 2})]
    (if (> total 10)
      (wf/log :info "big")
      (store/reserve {:sku "a"}))))"#;

    fn text(span: Span) -> &'static str {
        &SRC[span.start..span.end]
    }

    #[test]
    fn ids_come_from_names_and_explicit_ids_and_are_unique() {
        let wf = parse_workflow(SRC).unwrap();
        let ids = NodeIdMap::build(&wf);
        let mut steps: Vec<&str> = ids.expr_node_ids.values().map(String::as_str).collect();
        steps.sort_unstable();
        // A step with no name is named after its effect. The second step asks for the id
        // `order`, which the first already has: a clash, numbered for a canvas. A construct
        // that is no step is numbered after its kind (`if-1`).
        assert_eq!(steps, ["if-1", "log", "order", "order-2", "reserve"]);
        assert_eq!(ids.clash("order-2"), Some("order"));
        assert_eq!(ids.clash("order"), None);
        assert_eq!(ids.pure_binding_order, ["total"]);
        assert!(ids.pure_binding_ids.contains("total"));
    }

    #[test]
    fn names_are_made_into_step_ids() {
        let wf = parse_workflow(
            r#"(ns t (:require [store :as store]))
(defn run [data]
  (let [order_total (store/get-order {:id 1})
        valid? (store/get-order {:id 2})
        Order-Total (store/get-order {:id 3})]
    (store/reserve {:sku "a"})))"#,
        )
        .unwrap();
        let mut steps: Vec<(String, IdFrom)> = step_ids(&wf)
            .into_values()
            .map(|s| (s.id, s.id_from))
            .collect();
        steps.sort_unstable();
        let expected = [
            ("order-total", IdFrom::Name),
            ("order-total-2", IdFrom::Name),
            ("reserve", IdFrom::Derived),
            ("valid", IdFrom::Name),
        ];
        let expected: Vec<(String, IdFrom)> = expected
            .iter()
            .map(|(id, from)| (id.to_string(), *from))
            .collect();
        assert_eq!(steps, expected);
    }

    #[test]
    fn only_steps_are_among_the_step_ids() {
        let wf = parse_workflow(SRC).unwrap();
        let mut steps: Vec<String> = step_ids(&wf).into_values().map(|s| s.id).collect();
        steps.sort_unstable();
        // The `if` has an id, and is no step.
        assert_eq!(steps, ["log", "order", "order-2", "reserve"]);
        let clashes: Vec<(String, Option<String>)> = step_ids(&wf)
            .into_values()
            .filter(|s| s.clash.is_some())
            .map(|s| (s.id, s.clash))
            .collect();
        assert_eq!(
            clashes,
            [("order-2".to_string(), Some("order".to_string()))]
        );
    }

    #[test]
    fn a_fail_has_an_id_and_moves_no_other_construct_s_number() {
        let with = parse_workflow(
            r#"(ns demo (:require [runtara.core :as wf]))
(defn run [data]
  (if (:bad data)
    (fail {:code "BAD"})
    (if (:worse data) (fail {:code "WORSE"}) (wf/log :info "fine"))))"#,
        )
        .unwrap();
        let ids = NodeIdMap::build(&with);
        let mut all: Vec<&str> = ids.expr_node_ids.values().map(String::as_str).collect();
        all.sort_unstable();
        // The call is named after its effect, whatever `if`s and `fail`s are around it.
        assert_eq!(all, ["fail-1", "fail-2", "if-1", "if-2", "log"]);
        let span = ids.span("fail-2").unwrap();
        assert_eq!(span.end - span.start, r#"(fail {:code "WORSE"})"#.len());
        // `fail_ids` gives each by where it is, and no step is among them.
        let fails: Vec<(String, IdFrom)> = fail_ids(&with)
            .into_values()
            .map(|f| (f.id, f.id_from))
            .collect();
        assert_eq!(
            fails,
            [
                ("fail-1".to_string(), IdFrom::Derived),
                ("fail-2".to_string(), IdFrom::Derived)
            ]
        );
        assert!(fail_ids(&with).contains_key(&(span.start, span.end)));
    }

    #[test]
    fn a_step_inside_a_value_is_named_after_the_constructs_that_stand_alone() {
        let wf = parse_workflow(
            r#"(ns demo (:require [runtara.core :as wf] [store :as store]))
(defn run [data]
  (let [made {:id (wf/random-uuid) :parts [(store/get-order {:id 1})]}]
    (store/reserve {:sku (:id made)})))"#,
        )
        .unwrap();
        let ids = NodeIdMap::build(&wf);
        let mut steps: Vec<String> = step_ids(&wf).into_values().map(|s| s.id).collect();
        steps.sort_unstable();
        // Each is named after its effect, wherever it is.
        assert_eq!(steps, ["get-order", "random-uuid", "reserve"]);
        let at = |id: &str| {
            let span = ids.span(id).unwrap();
            (span.line, span.col)
        };
        assert_eq!(at("reserve").0, 4);
        assert_eq!(at("random-uuid").0, 3);
        assert_eq!(at("get-order").0, 3);
        assert!(at("random-uuid").1 < at("get-order").1);
    }

    #[test]
    fn building_twice_gives_the_same_ids() {
        let wf = parse_workflow(SRC).unwrap();
        let ids = |m: NodeIdMap| {
            let mut all: Vec<String> = m.expr_node_ids.into_values().collect();
            all.sort_unstable();
            all
        };
        assert_eq!(ids(NodeIdMap::build(&wf)), ids(NodeIdMap::build(&wf)));
    }

    #[test]
    fn each_id_knows_where_its_construct_is() {
        let wf = parse_workflow(SRC).unwrap();
        let ids = NodeIdMap::build(&wf);
        assert_eq!(
            text(ids.span("order").unwrap()),
            "(store/get-order {:id (:id data)})"
        );
        assert!(text(ids.span("if-1").unwrap()).starts_with("(if (> total 10)"));
        assert_eq!(text(ids.span("log").unwrap()), "(wf/log :info \"big\")");
        assert!(ids.span("total").is_some());
        assert_eq!(ids.span("missing"), None);
        // The workflow's own two ids: its parameters, and its output when it ends in a pure
        // expression. This one ends in a step.
        assert_eq!(text(ids.span("start").unwrap()), "[data]");
        assert_eq!(ids.span("finish"), None);
        let pure_end = parse_workflow("(ns t) (defn run [data] {:id (:id data)})").unwrap();
        let span = NodeIdMap::build(&pure_end).span("finish").unwrap();
        assert_eq!((span.start, span.end), (24, 40));
    }

    #[test]
    fn a_futures_let_is_recognised() {
        let src = r#"(ns t (:require [runtara.core :as wf] [store :as store]))
(defn run [data]
  (let [a (future (store/get-order {:id 1}))
        b (future (store/get-order {:id 2}))]
    {:a @a :b @b}))"#;
        let wf = parse_workflow(src).unwrap();
        fn find(e: &Expr) -> bool {
            match e {
                Expr::Let { bindings, body } => {
                    is_futures_let(e)
                        || bindings.iter().any(|b| find(&b.value.node))
                        || find(&body.node)
                }
                _ => false,
            }
        }
        assert!(find(&wf.body.node), "{:#?}", wf.body.node);
        let plain = parse_workflow(SRC).unwrap();
        assert!(!find(&plain.body.node));
    }

    #[test]
    fn pure_loop_and_default_fails_and_effectful_split_collections_get_ids() {
        let wf = parse_workflow(
            r#"(ns t (:require [store :as store]))
(defn run [data]
  (let [{:keys [x] :or {x (fail "missing")}} data
        y (loop [i 0] (if (= i 0) (fail "zero") i))]
    (mapv (fn [item] (store/reserve {:sku item})) (store/get-order {:id x}))))"#,
        )
        .unwrap();
        let ids = NodeIdMap::build(&wf);
        let mut expr_ids: Vec<&str> = ids.expr_node_ids.values().map(String::as_str).collect();
        expr_ids.sort_unstable();
        assert!(expr_ids.contains(&"fail-1"), "{expr_ids:?}");
        assert!(expr_ids.contains(&"fail-2"), "{expr_ids:?}");
        assert!(
            !expr_ids.iter().any(|id| id.starts_with("if-")),
            "pure loop `if` must not allocate a canvas `if` id: {expr_ids:?}"
        );
        let steps: Vec<String> = step_ids(&wf).into_values().map(|s| s.id).collect();
        assert_eq!(
            steps.len(),
            3,
            "split, body call, and collection call: {steps:?}"
        );
    }

    #[test]
    fn explicit_step_id_is_not_renamed_by_enclosing_non_step_container() {
        let wf = parse_workflow(
            r#"(ns workflow.repro-id
  (:require [runtara.core :as wf]))
(defn run [data]
  (let [summary (try
                  (fn [] ^{:id "summary"} (wf/log :info "done"))
                  (fn [err] {:ok false}))]
    {:summary summary}))"#,
        )
        .unwrap();
        let ids = NodeIdMap::build(&wf);
        let steps: Vec<String> = step_ids(&wf).into_values().map(|s| s.id).collect();
        assert_eq!(steps, ["summary"]);
        let mut all: Vec<&str> = ids.expr_node_ids.values().map(String::as_str).collect();
        all.sort_unstable();
        assert_eq!(all, ["summary", "summary-2"]);
        assert!(ids.is_named("summary"));
        assert!(ids.is_named("summary-2"));
    }

    #[test]
    fn fail_inside_try_expands_without_becoming_a_runtime_step() {
        let wf = parse_workflow(
            r#"(ns workflow.repro-fail
  (:require [runtara.core :as wf]))
(defn run [data]
  (let [a (try
            (fn [] (fail {:category :permanent :code "E" :message "boom"}))
            (fn [err] {:failed true}))]
    {:a a}))"#,
        )
        .unwrap();
        let ids = NodeIdMap::build(&wf);
        assert!(
            ids.pure_binding_ids.is_empty(),
            "{:?}",
            ids.pure_binding_ids
        );
        let mut all: Vec<&str> = ids.expr_node_ids.values().map(String::as_str).collect();
        all.sort_unstable();
        assert_eq!(all, ["a", "fail-1"]);
        assert!(step_ids(&wf).is_empty());
    }

    #[test]
    fn named_fail_binding_keeps_binding_name_and_marks_named() {
        let wf = parse_workflow(
            r#"(ns workflow.named-fail)
(defn run [data]
  (let [stop (fail {:category :permanent :code "E" :message "boom"})]
    stop))"#,
        )
        .unwrap();
        let ids = NodeIdMap::build(&wf);
        let all: Vec<&str> = ids.expr_node_ids.values().map(String::as_str).collect();
        assert_eq!(all, ["stop"]);
        assert!(ids.is_named("stop"));
        assert!(step_ids(&wf).is_empty());
    }

    #[test]
    fn expand_pure_control_flow_projects_try_and_mapv_over_failing_helper() {
        let wf = parse_workflow(
            r#"(ns workflow.helper-fail)
(defn- priority? [doc] (> (:total doc) 200))
(defn- check-doc [doc]
  (when (empty? (:lines doc))
    (fail {:category :permanent :code "EMPTY" :message "empty"}))
  doc)
(defn run [data]
  (let [results (mapv (fn [doc]
                        (try
                          (fn [] (assoc (check-doc doc) :lane (if (priority? doc) "p" "s")))
                          (fn [err] {:lane (if (priority? doc) "p" "s") :err err})))
                      (:docs data))]
    {:results results}))"#,
        )
        .unwrap();
        assert!(!wf.helpers[0].can_fail());
        assert!(wf.helpers[1].can_fail());

        let default_ids = NodeIdMap::build(&wf);
        assert!(default_ids.pure_binding_ids.contains("results"));

        let expanded = NodeIdMap::build_with_options(
            &wf,
            NodeIdOptions {
                expand_pure_control_flow: true,
            },
        );
        assert!(!expanded.pure_binding_ids.contains("results"));
        let mut all: Vec<&str> = expanded
            .expr_node_ids
            .values()
            .map(String::as_str)
            .collect();
        all.sort_unstable();
        assert_eq!(all, ["results", "try-1"]);
        assert!(step_ids(&wf).is_empty());
    }

    #[test]
    fn pure_binding_with_same_name_does_not_rename_step() {
        let wf = parse_workflow(
            r#"(ns t (:require [billing :as billing]))
(defn run [data]
  (let [charge (+ 1 (:amount data))
        charge (billing/charge {:amount charge})]
    charge))"#,
        )
        .unwrap();
        let ids = NodeIdMap::build(&wf);
        let steps: Vec<String> = step_ids(&wf).into_values().map(|s| s.id).collect();
        assert_eq!(steps, ["charge"]);
        assert_eq!(ids.pure_binding_order, ["charge-2"]);
        assert!(ids.pure_binding_ids.contains("charge-2"));
    }

    #[test]
    fn pure_control_flow_edits_do_not_renumber_steps() {
        let before = parse_workflow(
            r#"(ns t (:require [store :as store]))
(defn run [data]
  (store/reserve {:sku (:sku data)}))"#,
        )
        .unwrap();
        let after = parse_workflow(
            r#"(ns t (:require [store :as store]))
(defn run [data]
  (let [x (+ 1 2)]
    (if (> x 0)
      (store/reserve {:sku (:sku data)})
      :none)))"#,
        )
        .unwrap();
        let ids_before: Vec<String> = step_ids(&before).into_values().map(|s| s.id).collect();
        let ids_after: Vec<String> = step_ids(&after).into_values().map(|s| s.id).collect();
        assert_eq!(ids_before, ["reserve"]);
        assert_eq!(ids_after, ["reserve"]);
    }

    /// A step's id is never where it is: deleting, adding or moving another step gives no
    /// step an id another one had, so no step can be given another's records.
    #[test]
    fn a_step_s_id_does_not_depend_on_the_steps_before_it() {
        let ids = |body: &str| -> Vec<(String, Option<String>)> {
            let source = format!(
                "(ns t (:require [runtara.core :as wf] [store :as store] [mail :as mail] \
                 [control :as control]))\n\
                 (defn run [data]\n  (do {body}))"
            );
            let mut ids: Vec<(String, Option<String>)> =
                step_ids(&parse_workflow(&source).unwrap())
                    .into_values()
                    .map(|s| (s.id, s.clash))
                    .collect();
            ids.sort_unstable();
            ids
        };
        let three = ids("(wf/log :info \"a\") (store/get-order {:id 1}) (mail/send {:to \"b\"})");
        let two = ids("(store/get-order {:id 1}) (mail/send {:to \"b\"})");
        let moved = ids("(mail/send {:to \"b\"}) (wf/log :info \"a\") (store/get-order {:id 1})");
        let named = |id: &str| (id.to_string(), None);
        assert_eq!(three, [named("get-order"), named("log"), named("send")]);
        assert_eq!(two, [named("get-order"), named("send")]);
        assert_eq!(moved, three);
        // Two that would have one id clash: the second is numbered for a canvas, and noted,
        // so that the compiler refuses it.
        let twice = ids("(store/get-order {:id 1}) (store/get-order {:id 2})");
        assert_eq!(
            twice,
            [
                named("get-order"),
                ("get-order-2".to_string(), Some("get-order".to_string()))
            ]
        );
        // A step may not take an id the workflow itself has.
        let reserved = ids("^{:id \"start\"} (store/get-order {:id 1})");
        assert_eq!(
            reserved,
            [("start-2".to_string(), Some("start".to_string()))]
        );
        // A call with no name to an effect whose name is reserved is named with its
        // namespace too: nothing else has that id, so the call has it wherever it is.
        let start = ids("(control/start {:workflowId \"w\"}) (control/finish {})");
        assert_eq!(start, [named("control-finish"), named("control-start")]);
    }

    #[test]
    fn multi_step_future_branch_owns_its_binding_name_without_clashing_with_tail() {
        let wf = parse_workflow(
            r#"(ns t (:require [store :as store] [mail :as mail]))
(defn run [data]
  (let [a (future (let [x (store/get-order {:id 1})]
                    (mail/send {:to (:email x)})))
        b (future (store/get-order {:id 2}))]
    [@a @b]))"#,
        )
        .unwrap();
        let mut steps: Vec<(String, IdFrom, Option<String>)> = step_ids(&wf)
            .into_values()
            .map(|s| (s.id, s.id_from, s.clash))
            .collect();
        steps.sort_unstable();
        assert_eq!(
            steps,
            [
                ("a".to_string(), IdFrom::Name, None),
                ("b".to_string(), IdFrom::Name, None),
                ("send".to_string(), IdFrom::Derived, None),
                ("x".to_string(), IdFrom::Name, None),
            ]
        );
    }

    #[test]
    fn try_wrapped_single_step_future_branches_inherit_branch_names() {
        let wf = parse_workflow(
            r#"(ns t (:require [store :as store]))
(defn run [data]
  (let [order_a (future (try (fn [] (store/get-order {:id 1})) (fn [e] {:err e})))
        order_b (future (try (fn [] (store/get-order {:id 2})) (fn [e] {:err e})))]
    [@order_a @order_b]))"#,
        )
        .unwrap();
        let mut steps: Vec<(String, IdFrom, Option<String>)> = step_ids(&wf)
            .into_values()
            .map(|s| (s.id, s.id_from, s.clash))
            .collect();
        steps.sort_unstable();
        assert_eq!(
            steps,
            [
                ("order-a".to_string(), IdFrom::Name, None),
                ("order-b".to_string(), IdFrom::Name, None),
            ]
        );
    }

    #[test]
    fn try_without_else_does_not_report_body_can_fail() {
        let wf = parse_workflow(
            r#"(ns t)
(defn- safe [x]
  (try
    (fn [] (fail {:code "E"}))
    (fn [err] (cond (= (:code err) "X") :handled))))
(defn run [data] (safe data))"#,
        )
        .unwrap();
        assert!(!wf.helpers[0].can_fail());
    }
}

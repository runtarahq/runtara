// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Event-Horizon and snapshot authoring lints over [`LispWorkflow`].
//!
//! Opt-in via [`ValidationOptions::horizon_lints`] (or called directly via
//! [`horizon_lints`]) so existing callers asserting `validate_workflow(...).is_empty()`
//! on correctness-only checks remain unaffected.
//!
//! Diagnostics emitted:
//! - **W084**: `:timeout-ms` deadline when no clock effect is declared.
//! - **W099**: future read only on some control-flow paths (`MayRead`), so an error on a
//!   path that skips `@name` still escapes via `raise-unread` when the `let` ends.
//! - **W101**: loop-carried binding grows monotonically across an effect inside a durable
//!   `loop`, causing O(N) snapshot payloads on each suspension/checkpoint.
//! - **W102**: sequential `mapv` over effects bound to an unused named variable.
//! - **W103**: whole binding kept live across multiple downstream effect sites (or across a
//!   loop/split) while every downstream read only projects 1–3 keyword fields.
//! - **W104**: `future` or `:parallelism` `mapv` calling no `start`-capable effects in a
//!   runtime that supports overlapping effects.
//! - **W105**: accidentally split or degenerate single-branch `future` group in a `let`.
//! - **W106**: unbounded (`:unlimited`) or `> 512` `:parallelism` fan-out.
//! - **W107**: non-finite float live across an effect boundary (refused by `snapshot.rs`).

use std::collections::{BTreeSet, HashMap};

use runtara_lisp::ast::*;
use runtara_lisp::effect::EffectDeclarations;
use runtara_lisp::span::{Diagnostic, Span, Spanned};

use crate::validate::{ValidationOptions, fold_constant};

/// Maximum active wave tickets in `runtara-lisp-rt` before wave lookahead stops early.
pub const MAX_WAVE_TICKETS: u32 = 512;

/// Run all AST-level Event-Horizon and snapshot advisory lints on `wf`.
pub fn horizon_lints(wf: &LispWorkflow, options: &ValidationOptions<'_>) -> Vec<Diagnostic> {
    let has_clock = options
        .effects
        .is_some_and(|decls| decls.iter().any(|d| d.clock));
    let has_any_start = options
        .effects
        .is_some_and(|decls| decls.iter().any(|d| d.imports.start.is_some()));

    let mut walker = HorizonWalker {
        effects: options.effects,
        has_clock,
        has_any_start,
        diagnostics: Vec::new(),
    };
    walker.walk_workflow(wf);
    walker.diagnostics
}

struct HorizonWalker<'a> {
    effects: Option<&'a EffectDeclarations>,
    has_clock: bool,
    has_any_start: bool,
    diagnostics: Vec<Diagnostic>,
}

impl<'a> HorizonWalker<'a> {
    fn walk_workflow(&mut self, wf: &LispWorkflow) {
        // Check `data` parameter for W103 (field-narrowing across downstream effect sites).
        if let DataParam::Ident(name) = &wf.run_params.data
            && name != "_"
        {
            self.check_field_narrowing(name, wf.run_params.span, &[&wf.body]);
        }
        self.walk_expr(&wf.body, &HashMap::new());
    }

    fn walk_expr(&mut self, expr: &Spanned<Expr>, non_finite_vars: &HashMap<String, Span>) {
        match &expr.node {
            Expr::Nil
            | Expr::Bool(_)
            | Expr::Int(_)
            | Expr::BigInt(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Keyword(_)
            | Expr::Var(_) => {}
            Expr::Vector(items) | Expr::Set(items) => {
                for item in items {
                    self.walk_expr(item, non_finite_vars);
                }
            }
            Expr::Map(entries) => {
                for (_, v) in entries {
                    self.walk_expr(v, non_finite_vars);
                }
            }
            Expr::KeywordLookup {
                target, default, ..
            } => {
                self.walk_expr(target, non_finite_vars);
                if let Some(d) = default {
                    self.walk_expr(d, non_finite_vars);
                }
            }
            Expr::PureCall { args, .. } | Expr::HelperCall { args, .. } | Expr::Recur(args) => {
                for a in args {
                    self.walk_expr(a, non_finite_vars);
                }
            }
            Expr::Coll {
                body,
                collection,
                init,
                ..
            } => {
                if let Some(i) = init {
                    self.walk_expr(i, non_finite_vars);
                }
                self.walk_expr(collection, non_finite_vars);
                self.walk_expr(body, non_finite_vars);
            }
            Expr::Do(items) => {
                for item in items {
                    self.walk_expr(item, non_finite_vars);
                }
            }
            Expr::Let { bindings, body } => {
                self.check_split_futures(bindings, body);
                let mut nf = non_finite_vars.clone();

                for (i, b) in bindings.iter().enumerate() {
                    self.walk_expr(&b.value, &nf);
                    for def in b.pattern.default_exprs() {
                        self.walk_expr(def, &nf);
                    }

                    // Collect tail expressions following binding `i` in this `let`.
                    let mut rest_exprs: Vec<&Spanned<Expr>> =
                        bindings[i + 1..].iter().map(|later| &later.value).collect();
                    rest_exprs.push(body);

                    // W099: path-sensitive conditionally unread futures.
                    if let (Some(group), Expr::Parallel { branches }) =
                        (b.pattern.single_name(), &b.value.node)
                        && group.starts_with(runtara_lisp::parse::FUTURES_PREFIX)
                    {
                        for br in branches {
                            let (state, reads) =
                                analyze_future_reads(group, &br.name.node, &rest_exprs);
                            if state == ReadState::MayRead {
                                let mut diag = Diagnostic::warning(
                                    "W099",
                                    format!(
                                        "the future `{}` is only read on some paths: if it fails on a path that skips `@{}` its error will still be raised when this `let` ends",
                                        br.name.node, br.name.node
                                    ),
                                    br.name.span,
                                )
                                .with_hint(format!(
                                    "ensure `@{}` is read on every path (or inside an enclosing `try` around the `let`) to avoid unexpected `raise-unread` failures",
                                    br.name.node
                                ))
                                .with_param("future", br.name.node.as_str());
                                for rspan in reads {
                                    diag = diag.with_related(rspan, None, "conditional-read");
                                }
                                self.diagnostics.push(diag);
                            }
                        }
                    }

                    // W102: discarded sequential `mapv` over effects bound to an unused named variable.
                    if let (LetPattern::Ident(ident), Expr::Split(split)) =
                        (&b.pattern, &b.value.node)
                        && ident.node != "_"
                        && split.parallelism.is_none()
                        && split.body.node.is_effectful()
                        && !is_var_referenced_in_slice(&ident.node, &rest_exprs)
                    {
                        let step_id = split.id.clone().unwrap_or_else(|| ident.node.clone());
                        self.diagnostics.push(
                            Diagnostic::warning(
                                "W102",
                                format!(
                                    "sequential mapping step `{step_id}` is bound to `{}`, which is never used",
                                    ident.node
                                ),
                                ident.span,
                            )
                            .with_hint(
                                "bind it to `_` to make side-effect-only intent explicit (the compiler elides its result buffer), or add `^{:parallelism N}` if items can overlap",
                            )
                            .with_param("stepId", step_id)
                            .with_param("binding", ident.node.as_str()),
                        );
                    }

                    // W103: whole binding kept live across multiple effect sites when only 1–3
                    // keyword fields are ever read.
                    if let LetPattern::Ident(ident) = &b.pattern
                        && ident.node != "_"
                        && !ident.node.starts_with(runtara_lisp::parse::FUTURES_PREFIX)
                        && b.value.node.is_effectful()
                    {
                        self.check_field_narrowing(&ident.node, ident.span, &rest_exprs);
                    }

                    // W107: track bindings holding non-finite float values.
                    if let LetPattern::Ident(ident) = &b.pattern
                        && ident.node != "_"
                    {
                        if is_statically_non_finite(&b.value.node) {
                            nf.insert(ident.node.clone(), ident.span);
                            if count_effect_sites_where_live(&ident.node, &rest_exprs).0 > 0 {
                                self.diagnostics.push(
                                    Diagnostic::warning(
                                        "W107",
                                        format!(
                                            "binding `{}` holds a non-finite float (`NaN` or infinity) across an effect boundary, which causes snapshot capture to be refused",
                                            ident.node
                                        ),
                                        ident.span,
                                    )
                                    .with_hint("avoid keeping `NaN`/`Infinity` live across effects, or guard division by zero before binding")
                                    .with_param("binding", ident.node.as_str()),
                                );
                            }
                        } else {
                            nf.remove(&ident.node);
                        }
                    } else {
                        for name in b.pattern.bound_names() {
                            nf.remove(name);
                        }
                    }
                }
                self.walk_expr(body, &nf);
            }
            Expr::Parallel { branches } => {
                for b in branches {
                    if let Some(t) = &b.timeout_ms {
                        self.check_clock_for_deadline(t.span);
                        self.walk_expr(t, non_finite_vars);
                    }
                    self.walk_expr(&b.value, non_finite_vars);
                }
                // W104: false parallelism when runtime supports `start` imports.
                if self.has_any_start && branches.len() >= 2 {
                    let mut startable_branches = 0usize;
                    let mut non_startable_effects = BTreeSet::new();
                    for b in branches {
                        let (has_start, non_start) = self.inspect_branch_effects(&b.value.node);
                        if has_start {
                            startable_branches += 1;
                        } else {
                            non_startable_effects.extend(non_start);
                        }
                    }
                    if startable_branches < 2 && !non_startable_effects.is_empty() {
                        let effects_vec: Vec<String> = non_startable_effects.into_iter().collect();
                        self.diagnostics.push(
                            Diagnostic::warning(
                                "W104",
                                "these parallel `future` branches cannot overlap because fewer than two branches call a `start`-capable effect",
                                expr.span,
                            )
                            .with_hint("calls without a `start` import run sequentially while still paying branch-pair overhead")
                            .with_param("form", "future")
                            .with_param("effects", effects_vec),
                        );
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
                self.walk_expr(cond, non_finite_vars);
                self.walk_expr(then_branch, non_finite_vars);
                if let Some(el) = else_branch {
                    self.walk_expr(el, non_finite_vars);
                }
            }
            Expr::When { cond, body } | Expr::WhenNot { cond, body } => {
                self.walk_expr(cond, non_finite_vars);
                self.walk_expr(body, non_finite_vars);
            }
            Expr::IfLet {
                binding,
                then_branch,
                else_branch,
            } => {
                self.walk_expr(&binding.value, non_finite_vars);
                for def in binding.pattern.default_exprs() {
                    self.walk_expr(def, non_finite_vars);
                }
                let mut inner = non_finite_vars.clone();
                for name in binding.pattern.bound_names() {
                    inner.remove(name);
                }
                self.walk_expr(then_branch, &inner);
                if let Some(el) = else_branch {
                    self.walk_expr(el, non_finite_vars);
                }
            }
            Expr::WhenLet { binding, body } => {
                self.walk_expr(&binding.value, non_finite_vars);
                for def in binding.pattern.default_exprs() {
                    self.walk_expr(def, non_finite_vars);
                }
                let mut inner = non_finite_vars.clone();
                for name in binding.pattern.bound_names() {
                    inner.remove(name);
                }
                self.walk_expr(body, &inner);
            }
            Expr::And(items) | Expr::Or(items) => {
                for item in items {
                    self.walk_expr(item, non_finite_vars);
                }
            }
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                self.walk_expr(scrutinee, non_finite_vars);
                for (_, arm) in arms {
                    self.walk_expr(arm, non_finite_vars);
                }
                if let Some(el) = else_branch {
                    self.walk_expr(el, non_finite_vars);
                }
            }
            Expr::Cond { arms, else_branch } => {
                for (test, arm) in arms {
                    self.walk_expr(test, non_finite_vars);
                    self.walk_expr(arm, non_finite_vars);
                }
                if let Some(el) = else_branch {
                    self.walk_expr(el, non_finite_vars);
                }
            }
            Expr::Try {
                body,
                error_pattern,
                catch_arms,
                else_branch,
            } => {
                self.walk_expr(body, non_finite_vars);
                let mut inner = non_finite_vars.clone();
                for name in error_pattern.bound_names() {
                    inner.remove(name);
                }
                for (test, arm) in catch_arms {
                    self.walk_expr(test, &inner);
                    self.walk_expr(arm, &inner);
                }
                if let Some(el) = else_branch {
                    self.walk_expr(el, &inner);
                }
            }
            Expr::Fn { body, .. } => self.walk_expr(body, non_finite_vars),
            Expr::Call(call) => {
                for a in &call.args {
                    self.walk_expr(a, non_finite_vars);
                }
                for (_, v) in &call.options {
                    self.walk_expr(v, non_finite_vars);
                }
            }
            Expr::Split(s) => {
                self.walk_expr(&s.collection, non_finite_vars);
                if let Some(t) = &s.timeout_ms {
                    self.check_clock_for_deadline(t.span);
                    self.walk_expr(t, non_finite_vars);
                }
                // W104: overlapping split with no start-capable effects.
                if self.has_any_start && s.parallelism.is_some() {
                    let (has_start, non_start) = self.inspect_branch_effects(&s.body.node);
                    if !has_start && !non_start.is_empty() {
                        let effects_vec: Vec<String> = non_start.into_iter().collect();
                        self.diagnostics.push(
                            Diagnostic::warning(
                                "W104",
                                "overlapping mapping form cannot overlap items because none of its called effects support concurrent `start`",
                                expr.span,
                            )
                            .with_hint("remove `:parallelism` or call a `start`-capable effect so branch pairs are not opened without concurrency")
                            .with_param("form", "split")
                            .with_param("effects", effects_vec),
                        );
                    }
                }
                // W106: unbounded or excessive fan-out.
                if s.body.node.is_effectful() {
                    match s.parallelism {
                        Some(Parallelism::Unlimited) => {
                            let small_literal = matches!(
                                &s.collection.node,
                                Expr::Vector(items) | Expr::Set(items) if items.len() <= MAX_WAVE_TICKETS as usize
                            );
                            if !small_literal {
                                self.diagnostics.push(
                                    Diagnostic::warning(
                                        "W106",
                                        format!(
                                            "unbounded `:parallelism :unlimited` opens one concurrent branch pair per item and hits the wave ticket cap ({MAX_WAVE_TICKETS}) on large collections"
                                        ),
                                        expr.span,
                                    )
                                    .with_hint("bound concurrency explicitly, e.g. `^{:parallelism 16}`")
                                    .with_param("limit", "unlimited")
                                    .with_param("maxWaveTickets", MAX_WAVE_TICKETS),
                                );
                            }
                        }
                        Some(Parallelism::Bounded(n)) if n.get() > MAX_WAVE_TICKETS => {
                            self.diagnostics.push(
                                Diagnostic::warning(
                                    "W106",
                                    format!(
                                        "`:parallelism {}` exceeds the wave lookahead ticket cap ({MAX_WAVE_TICKETS})",
                                        n.get()
                                    ),
                                    expr.span,
                                )
                                .with_hint(format!(
                                    "choose a `:parallelism` cap at or below {MAX_WAVE_TICKETS}"
                                ))
                                .with_param("limit", n.get())
                                .with_param("maxWaveTickets", MAX_WAVE_TICKETS),
                            );
                        }
                        _ => {}
                    }
                }
                self.walk_expr(&s.body, non_finite_vars);
            }
            Expr::Loop(l) => {
                for b in &l.bindings {
                    self.walk_expr(&b.value, non_finite_vars);
                    for def in b.pattern.default_exprs() {
                        self.walk_expr(def, non_finite_vars);
                    }
                }
                if let Some(t) = &l.timeout_ms {
                    self.check_clock_for_deadline(t.span);
                    self.walk_expr(t, non_finite_vars);
                }
                // W101: loop-carried snapshot growth across effects in durable loops.
                if l.body.node.is_effectful() {
                    self.check_loop_accumulation(l);
                }
                self.walk_expr(&l.body, non_finite_vars);
            }
        }
    }

    fn check_clock_for_deadline(&mut self, span: Span) {
        if self.effects.is_some() && !self.has_clock {
            self.diagnostics.push(
                Diagnostic::warning(
                    "W084",
                    "this `:timeout-ms` deadline requires a clock effect, and no effect is declared with `clock: true`",
                    span,
                )
                .with_hint("declare a clock effect in `EffectDeclarations` or remove `:timeout-ms`"),
            );
        }
    }

    fn inspect_branch_effects(&self, expr: &Expr) -> (bool, BTreeSet<String>) {
        let mut has_start = false;
        let mut non_start = BTreeSet::new();
        self.collect_effects(expr, &mut has_start, &mut non_start);
        (has_start, non_start)
    }

    fn collect_effects(&self, expr: &Expr, has_start: &mut bool, non_start: &mut BTreeSet<String>) {
        match expr {
            Expr::Call(call) => {
                if let Some(decls) = self.effects
                    && let Some(decl) = decls.get(&call.namespace, &call.member)
                {
                    if decl.imports.start.is_some() {
                        *has_start = true;
                    } else {
                        non_start.insert(decl.name.to_string());
                    }
                }
                for a in &call.args {
                    self.collect_effects(&a.node, has_start, non_start);
                }
                for (_, v) in &call.options {
                    self.collect_effects(&v.node, has_start, non_start);
                }
            }
            _ => {
                for_each_child_expr(expr, &mut |child| {
                    self.collect_effects(child, has_start, non_start);
                });
            }
        }
    }

    /// W105: detect accidentally split or degenerate single-branch `future` groups in `let`.
    fn check_split_futures(&mut self, bindings: &[LetBinding], body: &Spanned<Expr>) {
        let par_positions: Vec<(usize, &str, &ParallelBinding)> = bindings
            .iter()
            .enumerate()
            .filter_map(|(i, b)| {
                let group = b.pattern.single_name()?;
                if !group.starts_with(runtara_lisp::parse::FUTURES_PREFIX) {
                    return None;
                }
                if let Expr::Parallel { branches } = &b.value.node
                    && branches.len() == 1
                {
                    Some((i, group, &branches[0]))
                } else {
                    None
                }
            })
            .collect();

        for &(idx, group, branch) in &par_positions {
            // Case 1: another `Expr::Parallel` appears later in the same `let` separated only
            // by pure bindings that do not read `@branch`.
            let next_par = bindings[idx + 1..].iter().enumerate().find_map(|(off, b)| {
                let is_par = matches!(&b.value.node, Expr::Parallel { .. });
                is_par.then_some(idx + 1 + off)
            });
            if let Some(next_idx) = next_par {
                let between = &bindings[idx + 1..next_idx];
                let all_pure = between.iter().all(|b| !b.value.node.is_effectful());
                let none_reads_future = between
                    .iter()
                    .all(|b| !expr_reads_future(&b.value.node, group, &branch.name.node));
                if !between.is_empty() && all_pure && none_reads_future {
                    self.diagnostics.push(
                        Diagnostic::warning(
                            "W105",
                            format!(
                                "future `{}` is separated from a later `future` by a pure binding, splitting them into sequential groups",
                                branch.name.node
                            ),
                            branch.name.span,
                        )
                        .with_hint(
                            "keep consecutive `(future ...)` bindings adjacent in the `let` so they execute concurrently in one parallel block",
                        )
                        .with_param("branch", branch.name.node.as_str())
                        .with_param("reason", "split-group"),
                    );
                    continue;
                }
            }

            // Case 2: lone future without `:timeout-ms` whose result is read immediately with no
            // intervening effectful step (and not deferred across a `try`).
            if branch.timeout_ms.is_none() {
                let next_expr: Option<&Spanned<Expr>> =
                    bindings.get(idx + 1).map(|b| &b.value).or(Some(body));
                if let Some(next) = next_expr
                    && !matches!(&next.node, Expr::Try { .. })
                    && expr_reads_future(&next.node, group, &branch.name.node)
                    && !next.node.is_effectful()
                {
                    self.diagnostics.push(
                        Diagnostic::warning(
                            "W105",
                            format!(
                                "single `future` `{}` is read immediately with no overlapping work",
                                branch.name.node
                            ),
                            branch.name.span,
                        )
                        .with_hint(
                            "remove the `future` wrapper to avoid unnecessary branch-pair overhead",
                        )
                        .with_param("branch", branch.name.node.as_str())
                        .with_param("reason", "single-branch"),
                    );
                }
            }
        }
    }

    /// W101: detect loop-carried bindings grown monotonically across effects inside a durable loop.
    fn check_loop_accumulation(&mut self, l: &LoopExpr) {
        let mut recurs: Vec<&[Spanned<Expr>]> = Vec::new();
        collect_direct_recurs(&l.body.node, &mut recurs);
        if recurs.is_empty() {
            return;
        }
        // Build pure alias map inside the loop body (e.g. `(let [next (conj acc item)] (recur next))`).
        let mut pure_aliases: HashMap<String, &Expr> = HashMap::new();
        collect_let_aliases(&l.body.node, &mut pure_aliases);

        for (idx, binding) in l.bindings.iter().enumerate() {
            let LetPattern::Ident(ident) = &binding.pattern else {
                continue;
            };
            if ident.node == "_" {
                continue;
            }
            let name = &ident.node;
            // Check whether any `recur` grows `name` via a growing op.
            let growing_op = recurs.iter().find_map(|args| {
                let arg = args.get(idx)?;
                find_growing_op(&arg.node, name, &pure_aliases, 0)
            });
            let Some(op_name) = growing_op else {
                continue;
            };
            // Check that `name` is actually live across an effect inside the loop body.
            let (sites, _) = count_effect_sites_where_live(name, &[&l.body]);
            if sites > 0 {
                self.diagnostics.push(
                    Diagnostic::warning(
                        "W101",
                        format!(
                            "loop binding `{name}` grows via `{op_name}` on each iteration and is live across an effect inside this loop"
                        ),
                        ident.span,
                    )
                    .with_hint(
                        "every suspension or checkpoint re-serializes the full accumulated value; keep only the minimal state needed across iterations",
                    )
                    .with_param("binding", name.as_str())
                    .with_param("op", op_name),
                );
            }
        }
    }

    /// W103: detect whole bindings kept live across multiple effect sites (or across a loop/split)
    /// when every downstream read only projects 1–3 keyword fields.
    fn check_field_narrowing(&mut self, name: &str, def_span: Span, rest: &[&Spanned<Expr>]) {
        let mut usage = FieldUsage::default();
        for expr in rest {
            collect_field_usage(&expr.node, name, &mut usage);
        }
        if usage.whole_use || usage.fields.is_empty() || usage.fields.len() > 3 {
            return;
        }
        let (site_count, crosses_loop) = count_effect_sites_where_live(name, rest);
        if site_count >= 2 || (crosses_loop && site_count >= 1) {
            let fields: Vec<String> = usage.fields.into_iter().collect();
            let keys_str = fields.join(" ");
            self.diagnostics.push(
                Diagnostic::warning(
                    "W103",
                    format!(
                        "binding `{name}` is kept whole across {site_count} downstream effect site(s), though only `{}` {} ever read",
                        fields
                            .iter()
                            .map(|f| format!(":{f}"))
                            .collect::<Vec<_>>()
                            .join(", "),
                        if fields.len() == 1 { "is" } else { "are" }
                    ),
                    def_span,
                )
                .with_hint(format!(
                    "destructure `{{:keys [{keys_str}]}}` early so snapshots only capture the needed field(s)"
                ))
                .with_param("binding", name)
                .with_param("fields", fields)
                .with_param("siteCount", site_count as u64),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Path-sensitive future read lattice (W099)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadState {
    Unread,
    MayRead,
    MustRead,
    /// Path unconditionally diverges (`fail` / `recur`) before reaching normal `let` exit.
    Diverged,
}

fn seq_read(a: ReadState, b: ReadState) -> ReadState {
    match (a, b) {
        (ReadState::MustRead, _) => ReadState::MustRead,
        (ReadState::Diverged, _) => ReadState::Diverged,
        (ReadState::MayRead, ReadState::MustRead) => ReadState::MustRead,
        (ReadState::MayRead, ReadState::Diverged) => ReadState::Diverged,
        (ReadState::MayRead, _) => ReadState::MayRead,
        (ReadState::Unread, other) => other,
    }
}

fn join_read(a: ReadState, b: ReadState) -> ReadState {
    match (a, b) {
        (ReadState::Diverged, other) | (other, ReadState::Diverged) => other,
        (ReadState::MustRead, ReadState::MustRead) => ReadState::MustRead,
        (ReadState::Unread, ReadState::Unread) => ReadState::Unread,
        _ => ReadState::MayRead,
    }
}

fn analyze_future_reads(
    group: &str,
    branch: &str,
    exprs: &[&Spanned<Expr>],
) -> (ReadState, Vec<Span>) {
    let mut state = ReadState::Unread;
    let mut reads = Vec::new();
    for e in exprs {
        let s = eval_future_reads(e, group, branch, &mut reads);
        state = seq_read(state, s);
    }
    (state, reads)
}

fn eval_future_reads(
    expr: &Spanned<Expr>,
    group: &str,
    branch: &str,
    reads: &mut Vec<Span>,
) -> ReadState {
    match &expr.node {
        Expr::Nil
        | Expr::Bool(_)
        | Expr::Int(_)
        | Expr::BigInt(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Keyword(_)
        | Expr::Var(_) => ReadState::Unread,
        Expr::KeywordLookup {
            key,
            target,
            default,
        } => {
            if let Expr::Var(root) = &target.node
                && root == group
                && key == branch
            {
                reads.push(expr.span);
                return ReadState::MustRead;
            }
            let s = eval_future_reads(target, group, branch, reads);
            match default {
                Some(d) => seq_read(s, eval_future_reads(d, group, branch, reads)),
                None => s,
            }
        }
        Expr::PureCall {
            op: PureOp::Fail,
            args,
        } => {
            let mut s = ReadState::Unread;
            for a in args {
                s = seq_read(s, eval_future_reads(a, group, branch, reads));
            }
            seq_read(s, ReadState::Diverged)
        }
        Expr::Recur(args) => {
            let mut s = ReadState::Unread;
            for a in args {
                s = seq_read(s, eval_future_reads(a, group, branch, reads));
            }
            seq_read(s, ReadState::Diverged)
        }
        Expr::Vector(items)
        | Expr::Set(items)
        | Expr::Do(items)
        | Expr::PureCall { args: items, .. }
        | Expr::HelperCall { args: items, .. } => {
            let mut s = ReadState::Unread;
            for item in items {
                s = seq_read(s, eval_future_reads(item, group, branch, reads));
            }
            s
        }
        Expr::Map(entries) => {
            let mut s = ReadState::Unread;
            for (_, v) in entries {
                s = seq_read(s, eval_future_reads(v, group, branch, reads));
            }
            s
        }
        Expr::Let { bindings, body } => {
            let mut s = ReadState::Unread;
            for b in bindings {
                s = seq_read(s, eval_future_reads(&b.value, group, branch, reads));
                for def in b.pattern.default_exprs() {
                    let ds = eval_future_reads(def, group, branch, reads);
                    s = seq_read(s, join_read(ds, ReadState::Unread));
                }
            }
            seq_read(s, eval_future_reads(body, group, branch, reads))
        }
        Expr::Parallel { branches } => {
            let mut s = ReadState::Unread;
            for b in branches {
                if let Some(t) = &b.timeout_ms {
                    s = seq_read(s, eval_future_reads(t, group, branch, reads));
                }
                s = seq_read(s, eval_future_reads(&b.value, group, branch, reads));
            }
            s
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
            let cs = eval_future_reads(cond, group, branch, reads);
            let ts = eval_future_reads(then_branch, group, branch, reads);
            let es = else_branch
                .as_deref()
                .map(|e| eval_future_reads(e, group, branch, reads))
                .unwrap_or(ReadState::Unread);
            seq_read(cs, join_read(ts, es))
        }
        Expr::When { cond, body } | Expr::WhenNot { cond, body } => {
            let cs = eval_future_reads(cond, group, branch, reads);
            let bs = eval_future_reads(body, group, branch, reads);
            seq_read(cs, join_read(bs, ReadState::Unread))
        }
        Expr::IfLet {
            binding,
            then_branch,
            else_branch,
        } => {
            let vs = eval_future_reads(&binding.value, group, branch, reads);
            let ts = eval_future_reads(then_branch, group, branch, reads);
            let es = else_branch
                .as_deref()
                .map(|e| eval_future_reads(e, group, branch, reads))
                .unwrap_or(ReadState::Unread);
            seq_read(vs, join_read(ts, es))
        }
        Expr::WhenLet { binding, body } => {
            let vs = eval_future_reads(&binding.value, group, branch, reads);
            let bs = eval_future_reads(body, group, branch, reads);
            seq_read(vs, join_read(bs, ReadState::Unread))
        }
        Expr::And(items) | Expr::Or(items) => {
            let Some((first, rest)) = items.split_first() else {
                return ReadState::Unread;
            };
            let mut s = eval_future_reads(first, group, branch, reads);
            for item in rest {
                let is = eval_future_reads(item, group, branch, reads);
                s = seq_read(s, join_read(is, ReadState::Unread));
            }
            s
        }
        Expr::Case {
            scrutinee,
            arms,
            else_branch,
        } => {
            let ss = eval_future_reads(scrutinee, group, branch, reads);
            let mut joined: Option<ReadState> = None;
            for (_, arm) in arms {
                let a = eval_future_reads(arm, group, branch, reads);
                joined = Some(match joined {
                    Some(prev) => join_read(prev, a),
                    None => a,
                });
            }
            if let Some(el) = else_branch {
                let e = eval_future_reads(el, group, branch, reads);
                joined = Some(match joined {
                    Some(prev) => join_read(prev, e),
                    None => e,
                });
            }
            seq_read(ss, joined.unwrap_or(ReadState::Unread))
        }
        Expr::Cond { arms, else_branch } => {
            let mut joined: Option<ReadState> = None;
            let mut prefix = ReadState::Unread;
            for (i, (test, arm)) in arms.iter().enumerate() {
                let ts = eval_future_reads(test, group, branch, reads);
                if i == 0 {
                    prefix = seq_read(prefix, ts);
                } else {
                    prefix = seq_read(prefix, join_read(ts, ReadState::Unread));
                }
                let a = eval_future_reads(arm, group, branch, reads);
                joined = Some(match joined {
                    Some(prev) => join_read(prev, a),
                    None => a,
                });
            }
            let el_state = else_branch
                .as_deref()
                .map(|e| eval_future_reads(e, group, branch, reads))
                .unwrap_or(ReadState::Unread);
            let all = match joined {
                Some(prev) => join_read(prev, el_state),
                None => el_state,
            };
            seq_read(prefix, all)
        }
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            // If `body` reads `@f` ONLY AFTER another effect/step, an earlier failure inside `try`
            // can jump into the catch handler without ever reading `@f`, leaving `@f`'s deferred
            // error to escape via `raise-unread` outside the `try`!
            let bs = eval_future_reads(body, group, branch, reads);
            let mut catch_state = ReadState::Unread;
            let mut any_handler = false;
            for (_, arm) in catch_arms {
                any_handler = true;
                let a = eval_future_reads(arm, group, branch, reads);
                catch_state = if catch_state == ReadState::Unread {
                    a
                } else {
                    join_read(catch_state, a)
                };
            }
            if let Some(el) = else_branch {
                any_handler = true;
                let e = eval_future_reads(el, group, branch, reads);
                catch_state = if catch_state == ReadState::Unread {
                    e
                } else {
                    join_read(catch_state, e)
                };
            }
            let body_has_prior_fallible =
                body_has_effect_besides_future_read(&body.node, group, branch);
            if any_handler
                && ((bs == ReadState::MustRead && body_has_prior_fallible)
                    || bs == ReadState::MayRead)
            {
                join_read(bs, catch_state)
            } else {
                bs
            }
        }
        Expr::Call(call) => {
            let mut s = ReadState::Unread;
            for a in &call.args {
                s = seq_read(s, eval_future_reads(a, group, branch, reads));
            }
            for (_, v) in &call.options {
                s = seq_read(s, eval_future_reads(v, group, branch, reads));
            }
            s
        }
        Expr::Fn { body, .. } => {
            let bs = eval_future_reads(body, group, branch, reads);
            join_read(bs, ReadState::Unread)
        }
        Expr::Split(s) => {
            let cs = eval_future_reads(&s.collection, group, branch, reads);
            let ts = s
                .timeout_ms
                .as_deref()
                .map(|t| eval_future_reads(t, group, branch, reads))
                .unwrap_or(ReadState::Unread);
            let bs = eval_future_reads(&s.body, group, branch, reads);
            // Collection may be empty, so body reads are conditional.
            seq_read(seq_read(cs, ts), join_read(bs, ReadState::Unread))
        }
        Expr::Loop(l) => {
            let mut s = ReadState::Unread;
            for b in &l.bindings {
                s = seq_read(s, eval_future_reads(&b.value, group, branch, reads));
            }
            if let Some(t) = &l.timeout_ms {
                s = seq_read(s, eval_future_reads(t, group, branch, reads));
            }
            let bs = eval_future_reads(&l.body, group, branch, reads);
            seq_read(s, bs)
        }
        Expr::Coll {
            collection,
            init,
            body,
            ..
        } => {
            let mut s = eval_future_reads(collection, group, branch, reads);
            if let Some(i) = init {
                s = seq_read(s, eval_future_reads(i, group, branch, reads));
            }
            let bs = eval_future_reads(body, group, branch, reads);
            seq_read(s, join_read(bs, ReadState::Unread))
        }
    }
}

fn body_has_effect_besides_future_read(expr: &Expr, group: &str, branch: &str) -> bool {
    match expr {
        Expr::Call(_) | Expr::Split(_) | Expr::Parallel { .. } => true,
        Expr::KeywordLookup { key, target, .. } if matches!(&target.node, Expr::Var(r) if r == group && key == branch) => {
            false
        }
        _ => {
            let mut found = false;
            for_each_child_expr(expr, &mut |c| {
                if body_has_effect_besides_future_read(c, group, branch) {
                    found = true;
                }
            });
            found
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers for W101, W102, W103, W105, W107
// ---------------------------------------------------------------------------

fn expr_reads_future(expr: &Expr, group: &str, branch: &str) -> bool {
    if let Expr::KeywordLookup { key, target, .. } = expr
        && let Expr::Var(root) = &target.node
        && root == group
        && key == branch
    {
        return true;
    }
    let mut found = false;
    for_each_child_expr(expr, &mut |c| {
        if expr_reads_future(c, group, branch) {
            found = true;
        }
    });
    found
}

fn collect_direct_recurs<'a>(expr: &'a Expr, out: &mut Vec<&'a [Spanned<Expr>]>) {
    match expr {
        Expr::Recur(args) => out.push(args.as_slice()),
        // Do not descend into nested loops (their `recur` targets the inner loop).
        Expr::Loop(_) => {}
        _ => for_each_child_expr(expr, &mut |c| collect_direct_recurs(c, out)),
    }
}

fn collect_let_aliases<'a>(expr: &'a Expr, aliases: &mut HashMap<String, &'a Expr>) {
    match expr {
        Expr::Loop(_) => {}
        Expr::Let { bindings, body } => {
            for b in bindings {
                if let LetPattern::Ident(ident) = &b.pattern
                    && ident.node != "_"
                    && !b.value.node.is_effectful()
                {
                    aliases.insert(ident.node.clone(), &b.value.node);
                }
                collect_let_aliases(&b.value.node, aliases);
            }
            collect_let_aliases(&body.node, aliases);
        }
        _ => for_each_child_expr(expr, &mut |c| collect_let_aliases(c, aliases)),
    }
}

fn find_growing_op<'a>(
    expr: &'a Expr,
    target_var: &str,
    aliases: &HashMap<String, &'a Expr>,
    depth: usize,
) -> Option<&'static str> {
    if depth > 6 {
        return None;
    }
    match expr {
        Expr::Var(name) if name != target_var => {
            let rhs = aliases.get(name)?;
            find_growing_op(rhs, target_var, aliases, depth + 1)
        }
        Expr::PureCall { op, args } => {
            // Bounded/shrinking wrappers prevent unbounded growth.
            if matches!(
                op,
                PureOp::Take | PureOp::Drop | PureOp::Dissoc | PureOp::SelectKeys | PureOp::Rest
            ) {
                return None;
            }
            if *op == PureOp::VecFn
                && let Some(first) = args.first()
            {
                return find_growing_op(&first.node, target_var, aliases, depth + 1);
            }
            let growing = match op {
                PureOp::Conj => Some("conj"),
                PureOp::Assoc => Some("assoc"),
                PureOp::AssocIn => Some("assoc-in"),
                PureOp::Merge => Some("merge"),
                PureOp::Concat => Some("concat"),
                PureOp::Str => Some("str"),
                _ => None,
            };
            if let Some(op_name) = growing
                && args
                    .iter()
                    .any(|a| references_var_or_alias(&a.node, target_var, aliases, depth + 1))
            {
                return Some(op_name);
            }
            None
        }
        Expr::Let { bindings, body } => {
            let mut inner = aliases.clone();
            for b in bindings {
                if let LetPattern::Ident(ident) = &b.pattern
                    && ident.node != "_"
                    && !b.value.node.is_effectful()
                {
                    inner.insert(ident.node.clone(), &b.value.node);
                }
            }
            find_growing_op(&body.node, target_var, &inner, depth + 1)
        }
        Expr::If {
            then_branch,
            else_branch,
            ..
        }
        | Expr::IfNot {
            then_branch,
            else_branch,
            ..
        } => find_growing_op(&then_branch.node, target_var, aliases, depth + 1).or_else(|| {
            else_branch
                .as_deref()
                .and_then(|e| find_growing_op(&e.node, target_var, aliases, depth + 1))
        }),
        _ => None,
    }
}

fn references_var_or_alias<'a>(
    expr: &'a Expr,
    target_var: &str,
    aliases: &HashMap<String, &'a Expr>,
    depth: usize,
) -> bool {
    if depth > 6 {
        return false;
    }
    match expr {
        Expr::Var(n) if n == target_var => true,
        Expr::Var(n) => aliases
            .get(n)
            .is_some_and(|rhs| references_var_or_alias(rhs, target_var, aliases, depth + 1)),
        _ => false,
    }
}

#[derive(Default)]
struct FieldUsage {
    whole_use: bool,
    fields: BTreeSet<String>,
}

fn collect_field_usage(expr: &Expr, name: &str, out: &mut FieldUsage) {
    if out.whole_use {
        return;
    }
    match expr {
        Expr::Var(v) if v == name => {
            out.whole_use = true;
        }
        Expr::KeywordLookup {
            key,
            target,
            default,
        } => {
            if matches!(&target.node, Expr::Var(v) if v == name) {
                out.fields.insert(key.clone());
            } else {
                collect_field_usage(&target.node, name, out);
            }
            if let Some(d) = default {
                collect_field_usage(&d.node, name, out);
            }
        }
        Expr::PureCall {
            op: PureOp::Get,
            args,
        } if args.len() >= 2 => {
            if matches!(&args[0].node, Expr::Var(v) if v == name)
                && let Expr::Keyword(k) | Expr::Str(k) = &args[1].node
            {
                out.fields.insert(k.clone());
                for rest in &args[2..] {
                    collect_field_usage(&rest.node, name, out);
                }
                return;
            }
            for a in args {
                collect_field_usage(&a.node, name, out);
            }
        }
        Expr::Let { bindings, body } => {
            let mut shadowed = false;
            for b in bindings {
                if !shadowed {
                    collect_field_usage(&b.value.node, name, out);
                    for def in b.pattern.default_exprs() {
                        collect_field_usage(&def.node, name, out);
                    }
                    if b.pattern.bound_names().into_iter().any(|n| n == name) {
                        shadowed = true;
                    }
                }
            }
            if !shadowed {
                collect_field_usage(&body.node, name, out);
            }
        }
        Expr::Loop(l) => {
            let mut shadowed = false;
            for b in &l.bindings {
                if !shadowed {
                    collect_field_usage(&b.value.node, name, out);
                    for def in b.pattern.default_exprs() {
                        collect_field_usage(&def.node, name, out);
                    }
                    if b.pattern.bound_names().into_iter().any(|n| n == name) {
                        shadowed = true;
                    }
                }
            }
            if let Some(t) = &l.timeout_ms {
                collect_field_usage(&t.node, name, out);
            }
            if !shadowed {
                collect_field_usage(&l.body.node, name, out);
            }
        }
        Expr::Split(s) => {
            collect_field_usage(&s.collection.node, name, out);
            if let Some(t) = &s.timeout_ms {
                collect_field_usage(&t.node, name, out);
            }
            let shadowed = s.item_pattern.bound_names().into_iter().any(|n| n == name)
                || s.index_pattern
                    .as_ref()
                    .is_some_and(|p| p.bound_names().into_iter().any(|n| n == name));
            if !shadowed {
                collect_field_usage(&s.body.node, name, out);
            }
        }
        Expr::Fn { params, body } => {
            let shadowed = params
                .iter()
                .any(|p| p.bound_names().into_iter().any(|n| n == name));
            if !shadowed {
                collect_field_usage(&body.node, name, out);
            }
        }
        Expr::Coll {
            params,
            body,
            collection,
            init,
            ..
        } => {
            collect_field_usage(&collection.node, name, out);
            if let Some(i) = init {
                collect_field_usage(&i.node, name, out);
            }
            let shadowed = params
                .iter()
                .any(|p| p.bound_names().into_iter().any(|n| n == name));
            if !shadowed {
                collect_field_usage(&body.node, name, out);
            }
        }
        _ => for_each_child_expr(expr, &mut |c| collect_field_usage(c, name, out)),
    }
}

fn is_var_referenced_in_slice(name: &str, exprs: &[&Spanned<Expr>]) -> bool {
    exprs.iter().any(|e| is_var_referenced(&e.node, name))
}

fn is_var_referenced(expr: &Expr, name: &str) -> bool {
    match expr {
        Expr::Var(v) => v == name,
        Expr::Let { bindings, body } => {
            for b in bindings {
                if is_var_referenced(&b.value.node, name)
                    || b.pattern
                        .default_exprs()
                        .iter()
                        .any(|d| is_var_referenced(&d.node, name))
                {
                    return true;
                }
                if b.pattern.bound_names().into_iter().any(|n| n == name) {
                    return false;
                }
            }
            is_var_referenced(&body.node, name)
        }
        Expr::Loop(l) => {
            for b in &l.bindings {
                if is_var_referenced(&b.value.node, name) {
                    return true;
                }
                if b.pattern.bound_names().into_iter().any(|n| n == name) {
                    return false;
                }
            }
            l.timeout_ms
                .as_deref()
                .is_some_and(|t| is_var_referenced(&t.node, name))
                || is_var_referenced(&l.body.node, name)
        }
        Expr::Split(s) => {
            if is_var_referenced(&s.collection.node, name)
                || s.timeout_ms
                    .as_deref()
                    .is_some_and(|t| is_var_referenced(&t.node, name))
            {
                return true;
            }
            let shadowed = s.item_pattern.bound_names().into_iter().any(|n| n == name)
                || s.index_pattern
                    .as_ref()
                    .is_some_and(|p| p.bound_names().into_iter().any(|n| n == name));
            !shadowed && is_var_referenced(&s.body.node, name)
        }
        Expr::Fn { params, body } => {
            let shadowed = params
                .iter()
                .any(|p| p.bound_names().into_iter().any(|n| n == name));
            !shadowed && is_var_referenced(&body.node, name)
        }
        _ => {
            let mut found = false;
            for_each_child_expr(expr, &mut |c| {
                if is_var_referenced(c, name) {
                    found = true;
                }
            });
            found
        }
    }
}

/// Count how many effect calls inside `rest` execute while `name` is still live afterward
/// (plus whether any of those sites sit inside a loop or split).
fn count_effect_sites_where_live(name: &str, rest: &[&Spanned<Expr>]) -> (usize, bool) {
    let mut sites = 0usize;
    let mut crosses_loop = false;
    let mut live_after = false;
    for expr in rest.iter().rev() {
        walk_live_sites(
            &expr.node,
            name,
            &mut live_after,
            false,
            &mut sites,
            &mut crosses_loop,
        );
    }
    (sites, crosses_loop)
}

fn walk_live_sites(
    expr: &Expr,
    name: &str,
    live_after: &mut bool,
    in_loop: bool,
    sites: &mut usize,
    crosses_loop: &mut bool,
) {
    match expr {
        Expr::Var(v) => {
            if v == name {
                *live_after = true;
            }
        }
        Expr::Call(call) => {
            if *live_after {
                *sites += 1;
                if in_loop {
                    *crosses_loop = true;
                }
            }
            for (_, v) in call.options.iter().rev() {
                walk_live_sites(&v.node, name, live_after, in_loop, sites, crosses_loop);
            }
            for a in call.args.iter().rev() {
                walk_live_sites(&a.node, name, live_after, in_loop, sites, crosses_loop);
            }
        }
        Expr::Let { bindings, body } => {
            // Find if any binding shadows `name`.
            let shadow_idx = bindings
                .iter()
                .position(|b| b.pattern.bound_names().into_iter().any(|n| n == name));
            let mut cur_live = if shadow_idx.is_some() {
                false
            } else {
                *live_after
            };
            if shadow_idx.is_none() {
                walk_live_sites(
                    &body.node,
                    name,
                    &mut cur_live,
                    in_loop,
                    sites,
                    crosses_loop,
                );
            }
            let end = shadow_idx.map(|i| i + 1).unwrap_or(bindings.len());
            for b in bindings[..end].iter().rev() {
                for def in b.pattern.default_exprs() {
                    walk_live_sites(&def.node, name, &mut cur_live, in_loop, sites, crosses_loop);
                }
                walk_live_sites(
                    &b.value.node,
                    name,
                    &mut cur_live,
                    in_loop,
                    sites,
                    crosses_loop,
                );
            }
            *live_after = cur_live;
        }
        Expr::Do(items) => {
            for item in items.iter().rev() {
                walk_live_sites(&item.node, name, live_after, in_loop, sites, crosses_loop);
            }
        }
        Expr::Loop(l) => {
            let shadowed = l
                .bindings
                .iter()
                .any(|b| b.pattern.bound_names().into_iter().any(|n| n == name));
            if !shadowed {
                // Inside a loop, if `name` is referenced anywhere in the loop body OR live after,
                // it is live on every iteration back-edge.
                let mut loop_live = *live_after || is_var_referenced(&l.body.node, name);
                walk_live_sites(
                    &l.body.node,
                    name,
                    &mut loop_live,
                    true,
                    sites,
                    crosses_loop,
                );
                *live_after = *live_after || loop_live;
            }
            if let Some(t) = &l.timeout_ms {
                walk_live_sites(&t.node, name, live_after, in_loop, sites, crosses_loop);
            }
            for b in l.bindings.iter().rev() {
                walk_live_sites(
                    &b.value.node,
                    name,
                    live_after,
                    in_loop,
                    sites,
                    crosses_loop,
                );
            }
        }
        Expr::Split(s) => {
            let shadowed = s.item_pattern.bound_names().into_iter().any(|n| n == name)
                || s.index_pattern
                    .as_ref()
                    .is_some_and(|p| p.bound_names().into_iter().any(|n| n == name));
            if !shadowed {
                let mut body_live = *live_after || is_var_referenced(&s.body.node, name);
                walk_live_sites(
                    &s.body.node,
                    name,
                    &mut body_live,
                    true,
                    sites,
                    crosses_loop,
                );
                *live_after = *live_after || body_live;
            }
            if let Some(t) = &s.timeout_ms {
                walk_live_sites(&t.node, name, live_after, in_loop, sites, crosses_loop);
            }
            walk_live_sites(
                &s.collection.node,
                name,
                live_after,
                in_loop,
                sites,
                crosses_loop,
            );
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
            let mut then_live = *live_after;
            walk_live_sites(
                &then_branch.node,
                name,
                &mut then_live,
                in_loop,
                sites,
                crosses_loop,
            );
            let mut else_live = *live_after;
            if let Some(el) = else_branch {
                walk_live_sites(&el.node, name, &mut else_live, in_loop, sites, crosses_loop);
            }
            *live_after = then_live || else_live;
            walk_live_sites(&cond.node, name, live_after, in_loop, sites, crosses_loop);
        }
        Expr::Parallel { branches } => {
            let mut any_live = *live_after;
            for b in branches {
                let mut bl = *live_after;
                walk_live_sites(&b.value.node, name, &mut bl, in_loop, sites, crosses_loop);
                any_live |= bl;
            }
            *live_after = any_live;
        }
        _ => {
            let mut children = Vec::new();
            for_each_child_expr(expr, &mut |c| children.push(c));
            for c in children.into_iter().rev() {
                walk_live_sites(c, name, live_after, in_loop, sites, crosses_loop);
            }
        }
    }
}

fn is_statically_non_finite(expr: &Expr) -> bool {
    match expr {
        Expr::Float(f) => !f.is_finite(),
        Expr::PureCall {
            op: PureOp::Div,
            args,
        } if args.len() == 2 => {
            matches!(
                fold_constant(&args[1].node).and_then(|v| v.as_f64()),
                Some(d) if d == 0.0
            )
        }
        Expr::PureCall {
            op: PureOp::MathSqrt,
            args,
        } if args.len() == 1 => {
            matches!(
                fold_constant(&args[0].node).and_then(|v| v.as_f64()),
                Some(d) if d < 0.0
            )
        }
        _ => false,
    }
}

fn for_each_child_expr<'a>(expr: &'a Expr, f: &mut impl FnMut(&'a Expr)) {
    match expr {
        Expr::Nil
        | Expr::Bool(_)
        | Expr::Int(_)
        | Expr::BigInt(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Keyword(_)
        | Expr::Var(_) => {}
        Expr::Vector(xs)
        | Expr::Set(xs)
        | Expr::Do(xs)
        | Expr::PureCall { args: xs, .. }
        | Expr::HelperCall { args: xs, .. }
        | Expr::Recur(xs)
        | Expr::And(xs)
        | Expr::Or(xs) => {
            for x in xs {
                f(&x.node);
            }
        }
        Expr::Map(entries) => {
            for (_, v) in entries {
                f(&v.node);
            }
        }
        Expr::KeywordLookup {
            target, default, ..
        } => {
            f(&target.node);
            if let Some(d) = default {
                f(&d.node);
            }
        }
        Expr::Coll {
            collection,
            init,
            body,
            ..
        } => {
            f(&collection.node);
            if let Some(i) = init {
                f(&i.node);
            }
            f(&body.node);
        }
        Expr::Let { bindings, body } => {
            for b in bindings {
                f(&b.value.node);
                for d in b.pattern.default_exprs() {
                    f(&d.node);
                }
            }
            f(&body.node);
        }
        Expr::Parallel { branches } => {
            for b in branches {
                if let Some(t) = &b.timeout_ms {
                    f(&t.node);
                }
                f(&b.value.node);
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
            f(&cond.node);
            f(&then_branch.node);
            if let Some(e) = else_branch {
                f(&e.node);
            }
        }
        Expr::When { cond, body } | Expr::WhenNot { cond, body } => {
            f(&cond.node);
            f(&body.node);
        }
        Expr::IfLet {
            binding,
            then_branch,
            else_branch,
        } => {
            f(&binding.value.node);
            f(&then_branch.node);
            if let Some(e) = else_branch {
                f(&e.node);
            }
        }
        Expr::WhenLet { binding, body } => {
            f(&binding.value.node);
            f(&body.node);
        }
        Expr::Case {
            scrutinee,
            arms,
            else_branch,
        } => {
            f(&scrutinee.node);
            for (_, a) in arms {
                f(&a.node);
            }
            if let Some(e) = else_branch {
                f(&e.node);
            }
        }
        Expr::Cond { arms, else_branch } => {
            for (t, a) in arms {
                f(&t.node);
                f(&a.node);
            }
            if let Some(e) = else_branch {
                f(&e.node);
            }
        }
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            f(&body.node);
            for (t, a) in catch_arms {
                f(&t.node);
                f(&a.node);
            }
            if let Some(e) = else_branch {
                f(&e.node);
            }
        }
        Expr::Fn { body, .. } => f(&body.node),
        Expr::Call(call) => {
            for a in &call.args {
                f(&a.node);
            }
            for (_, v) in &call.options {
                f(&v.node);
            }
        }
        Expr::Split(s) => {
            f(&s.collection.node);
            if let Some(t) = &s.timeout_ms {
                f(&t.node);
            }
            f(&s.body.node);
        }
        Expr::Loop(l) => {
            for b in &l.bindings {
                f(&b.value.node);
            }
            if let Some(t) = &l.timeout_ms {
                f(&t.node);
            }
            f(&l.body.node);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{parse_workflow, validate_workflow_with};
    use serde_json::json;

    fn mixed_effects() -> EffectDeclarations {
        serde_json::from_value(json!([
            {
                "name": "store/get-order",
                "imports": {
                    "call": {"module": "effects", "name": "store.get"},
                    "start": {"module": "effects", "name": "store.get!start"}
                }
            },
            {
                "name": "sync/log",
                "imports": {"call": {"module": "effects", "name": "sync.log"}}
            },
            {
                "name": "mail/send",
                "imports": {"call": {"module": "effects", "name": "mail.send"}}
            }
        ]))
        .unwrap()
    }

    fn lint(body: &str, effects: Option<&EffectDeclarations>) -> Vec<Diagnostic> {
        let src = format!(
            "(ns t (:require [store :as store] [sync :as sync] [mail :as mail]))\n(defn run [data]\n  {body})"
        );
        let wf = parse_workflow(&src).unwrap_or_else(|d| panic!("{d}"));
        validate_workflow_with(
            &wf,
            &ValidationOptions {
                effects,
                horizon_lints: true,
                ..ValidationOptions::default()
            },
        )
    }

    #[test]
    fn w099_catches_conditionally_unread_and_try_escaping_futures() {
        // Conditionally read in `when` -> W099 (not W098).
        let diags = lint(
            "(let [a (future (store/get-order {:id 1}))] (when (:x data) @a))",
            None,
        );
        assert!(diags.iter().any(|d| d.code == "W099"), "{diags:#?}");
        assert!(!diags.iter().any(|d| d.code == "W098"), "{diags:#?}");

        // Read on EVERY branch of `if` -> no W099!
        let both = lint(
            "(let [a (future (store/get-order {:id 1}))] (if (:x data) (:a @a) (:b @a)))",
            None,
        );
        assert!(!both.iter().any(|d| d.code == "W099"), "{both:#?}");

        // Read inside `try` after another effect, handler does NOT read `@a` -> W099!
        let try_escape = lint(
            "(let [a (future (store/get-order {:id 1}))]
               (try
                 (fn [] (let [_ (mail/send {:to \"x\"})] @a))
                 (fn [e] :fallback)))",
            None,
        );
        assert!(
            try_escape.iter().any(|d| d.code == "W099"),
            "{try_escape:#?}"
        );
    }

    #[test]
    fn w101_catches_loop_accumulation_across_effects_and_ignores_bounded_windows() {
        let growing = lint(
            "(loop [i 0 acc []]
               (if (< i 10)
                 (let [o (store/get-order {:id i})]
                   (recur (inc i) (conj acc o)))
                 acc))",
            None,
        );
        assert!(
            growing.iter().any(|d| d.code == "W101"
                && d.params["binding"] == json!("acc")
                && d.params["op"] == json!("conj")),
            "{growing:#?}"
        );

        // Bounded sliding window via `take` -> no W101.
        let bounded = lint(
            "(loop [i 0 acc []]
               (if (< i 10)
                 (let [o (store/get-order {:id i})]
                   (recur (inc i) (take 5 (conj acc o))))
                 acc))",
            None,
        );
        assert!(!bounded.iter().any(|d| d.code == "W101"), "{bounded:#?}");
    }

    #[test]
    fn w102_catches_unused_named_sequential_mapv_but_allows_wildcard() {
        let unused_named = lint(
            "(let [res (mapv (fn [id] (mail/send {:id id})) (:ids data))] :done)",
            None,
        );
        assert!(
            unused_named
                .iter()
                .any(|d| d.code == "W102" && d.params["binding"] == json!("res")),
            "{unused_named:#?}"
        );

        let wildcard = lint(
            "(let [_ (mapv (fn [id] (mail/send {:id id})) (:ids data))] :done)",
            None,
        );
        assert!(!wildcard.iter().any(|d| d.code == "W102"), "{wildcard:#?}");
    }

    #[test]
    fn w103_catches_whole_binding_kept_live_when_only_narrow_fields_are_read() {
        let bloated = lint(
            "(let [order (store/get-order {:id 1})
                   _     (mail/send {:to \"a\"})
                   _     (sync/log {:m \"b\"})]
               (:id order))",
            None,
        );
        assert!(
            bloated.iter().any(|d| d.code == "W103"
                && d.params["binding"] == json!("order")
                && d.params["fields"] == json!(["id"])),
            "{bloated:#?}"
        );

        // Passed whole -> no W103.
        let whole = lint(
            "(let [order (store/get-order {:id 1})
                   _     (mail/send {:to \"a\"})
                   _     (sync/log {:m \"b\"})]
               order)",
            None,
        );
        assert!(!whole.iter().any(|d| d.code == "W103"), "{whole:#?}");
    }

    #[test]
    fn w104_w105_w106_w084_w107_fire_accurately() {
        let effects = mixed_effects();

        // W104: two futures calling non-startable effects in a runtime that HAS startable effects.
        let false_par = lint(
            "(let [a (future (sync/log {:m 1}))
                   b (future (mail/send {:m 2}))]
               [@a @b])",
            Some(&effects),
        );
        assert!(false_par.iter().any(|d| d.code == "W104"), "{false_par:#?}");

        // W104 NOT emitted when two branches call a start-capable effect.
        let real_par = lint(
            "(let [a (future (store/get-order {:id 1}))
                   b (future (store/get-order {:id 2}))]
               [@a @b])",
            Some(&effects),
        );
        assert!(!real_par.iter().any(|d| d.code == "W104"), "{real_par:#?}");

        // W105: pure binding interleaved between two futures splits them.
        let split_f = lint(
            "(let [a (future (store/get-order {:id 1}))
                   x (+ 1 2)
                   b (future (store/get-order {:id 2}))]
               [@a x @b])",
            Some(&effects),
        );
        assert!(
            split_f
                .iter()
                .any(|d| d.code == "W105" && d.params["reason"] == json!("split-group")),
            "{split_f:#?}"
        );

        // W106: unbounded pmap over dynamic collection.
        let unbounded = lint(
            "(pmap (fn [id] (store/get-order {:id id})) (:ids data))",
            Some(&effects),
        );
        assert!(unbounded.iter().any(|d| d.code == "W106"), "{unbounded:#?}");

        // W084: deadline without declared clock.
        let no_clock = lint(
            "^{:timeout-ms 1000} (loop [i 0] (if (< i 1) (let [_ (sync/log {})] (recur (inc i))) i))",
            Some(&effects),
        );
        assert!(no_clock.iter().any(|d| d.code == "W084"), "{no_clock:#?}");

        // W107: non-finite float live across an effect.
        let nan_live = lint(
            "(let [bad (/ 1.0 0.0)
                   _   (sync/log {})]
               bad)",
            Some(&effects),
        );
        assert!(nan_live.iter().any(|d| d.code == "W107"), "{nan_live:#?}");
    }
}

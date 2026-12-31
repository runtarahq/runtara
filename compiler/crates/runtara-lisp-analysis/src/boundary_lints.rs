// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Authoring warnings for code that reads as one thing and does another.
//!
//! - **W097**: `contains?` on a vector literal of non-integers: it checks an index, not
//!   membership; use a set.
//! - **W098**: a future no one reads with `@`: it still runs, and a failure of it fails its
//!   `let` when the `let` ends, where nothing in the source shows it.

use runtara_lisp::ast::*;
use runtara_lisp::span::{Diagnostic, Spanned};

/// The warnings for `wf`.
pub fn boundary_lints(wf: &LispWorkflow) -> Vec<Diagnostic> {
    let mut lints = Lints::default();
    lints.walk_schema(&wf.inputs);
    lints.walk_schema(&wf.outputs);
    for helper in &wf.helpers {
        lints.walk(&helper.body);
    }
    if let DataParam::Destructured { defaults, .. } = &wf.run_params.data {
        lints.walk_all(defaults.values());
    }
    lints.walk(&wf.body);
    lints.out
}

#[derive(Default)]
struct Lints {
    out: Vec<Diagnostic>,
    /// The futures groups of the `let`s being walked, innermost last: each group's name, and
    /// its futures with whether one has been read.
    futures: Vec<FuturesGroup>,
}

struct FuturesGroup {
    group: String,
    futures: Vec<(Spanned<String>, bool)>,
}

impl Lints {
    fn check_call(&mut self, op: PureOp, args: &[Spanned<Expr>]) {
        if op != PureOp::Contains {
            return;
        }
        if let Some(coll) = args.first()
            && let Expr::Vector(items) = &coll.node
            && items
                .iter()
                .any(|i| !matches!(i.node, Expr::Int(_) | Expr::BigInt(_)))
        {
            self.out.push(
                Diagnostic::warning(
                    "W097",
                    "`contains?` on a vector checks an index, not whether the value is in it",
                    coll.span,
                )
                .with_hint("use a set: (contains? #{...} x)"),
            );
        }
    }

    fn walk_schema(&mut self, schema: &std::collections::BTreeMap<String, LispSchemaField>) {
        for field in schema.values() {
            self.walk_schema_field(field);
        }
    }

    fn walk_schema_field(&mut self, field: &LispSchemaField) {
        if let Some(cond) = &field.visible_when {
            self.walk(&cond.body);
        }
        if let Some(cond) = &field.required_when {
            self.walk(&cond.body);
        }
        if let Some(props) = &field.properties {
            self.walk_schema(props);
        }
        if let Some(items) = &field.items {
            self.walk_schema_field(items);
        }
    }

    fn walk_all<'a>(&mut self, items: impl IntoIterator<Item = &'a Spanned<Expr>>) {
        for item in items {
            self.walk(item);
        }
    }

    fn walk(&mut self, e: &Spanned<Expr>) {
        match &e.node {
            Expr::Nil
            | Expr::Bool(_)
            | Expr::Int(_)
            | Expr::BigInt(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Keyword(_)
            | Expr::Var(_) => {}
            Expr::Vector(items) | Expr::Set(items) | Expr::Do(items) => self.walk_all(items),
            Expr::Map(entries) => self.walk_all(entries.iter().map(|(_, v)| v)),
            Expr::KeywordLookup {
                key,
                target,
                default,
            } => {
                // `@name` reads a future off its group.
                if let Expr::Var(root) = &target.node
                    && let Some(open) = self.futures.iter_mut().rev().find(|g| g.group == *root)
                    && let Some(read) = open.futures.iter_mut().find(|(n, _)| n.node == *key)
                {
                    read.1 = true;
                }
                self.walk(target);
                self.walk_all(default.as_deref());
            }
            Expr::PureCall { op, args } => {
                self.check_call(*op, args);
                self.walk_all(args);
            }
            Expr::HelperCall { args, .. } => self.walk_all(args),
            Expr::Coll {
                body,
                collection,
                init,
                ..
            } => {
                self.walk_all(init.as_deref());
                self.walk(collection);
                self.walk(body);
            }
            Expr::Let { bindings, body } => {
                let open = self.futures.len();
                for b in bindings {
                    self.walk(&b.value);
                    self.walk_all(b.pattern.default_exprs());
                    // What follows a futures group in the `let` may read its futures.
                    if let (Some(group), Expr::Parallel { branches }) =
                        (b.pattern.single_name(), &b.value.node)
                        && group.starts_with(runtara_lisp::parse::FUTURES_PREFIX)
                    {
                        self.futures.push(FuturesGroup {
                            group: group.to_string(),
                            futures: branches.iter().map(|br| (br.name.clone(), false)).collect(),
                        });
                    }
                }
                self.walk(body);
                for closed in self.futures.split_off(open) {
                    for (name, _) in closed.futures.into_iter().filter(|(_, read)| !read) {
                        self.out.push(
                            Diagnostic::warning(
                                "W098",
                                format!(
                                    "the future `{}` is never read: a failure of it fails this `let` when the `let` ends",
                                    name.node
                                ),
                                name.span,
                            )
                            .with_hint(format!(
                                "read it with `@{}` where its value or its failure matters, or make the call without a future",
                                name.node
                            )),
                        );
                    }
                }
            }
            Expr::Parallel { branches } => {
                for b in branches {
                    self.walk_all(b.timeout_ms.as_deref());
                    self.walk(&b.value);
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
                self.walk(cond);
                self.walk(then_branch);
                self.walk_all(else_branch.as_deref());
            }
            Expr::When { cond, body } | Expr::WhenNot { cond, body } => {
                self.walk(cond);
                self.walk(body);
            }
            Expr::IfLet {
                binding,
                then_branch,
                else_branch,
            } => {
                self.walk(&binding.value);
                self.walk_all(binding.pattern.default_exprs());
                self.walk(then_branch);
                self.walk_all(else_branch.as_deref());
            }
            Expr::WhenLet { binding, body } => {
                self.walk(&binding.value);
                self.walk_all(binding.pattern.default_exprs());
                self.walk(body);
            }
            Expr::And(items) | Expr::Or(items) => self.walk_all(items),
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                self.walk(scrutinee);
                for (_, body) in arms {
                    self.walk(body);
                }
                self.walk_all(else_branch.as_deref());
            }
            Expr::Cond { arms, else_branch } => {
                for (test, body) in arms {
                    self.walk(test);
                    self.walk(body);
                }
                self.walk_all(else_branch.as_deref());
            }
            Expr::Try {
                body,
                catch_arms,
                else_branch,
                ..
            } => {
                self.walk(body);
                for (test, arm) in catch_arms {
                    self.walk(test);
                    self.walk(arm);
                }
                self.walk_all(else_branch.as_deref());
            }
            Expr::Fn { body, .. } => self.walk(body),
            Expr::Call(call) => {
                self.walk_all(&call.args);
                self.walk_all(call.options.iter().map(|(_, value)| value));
            }
            Expr::Split(s) => {
                self.walk(&s.collection);
                self.walk_all(s.timeout_ms.as_deref());
                self.walk(&s.body);
            }
            Expr::Loop(l) => {
                self.walk_all(l.timeout_ms.as_deref());
                for b in &l.bindings {
                    self.walk(&b.value);
                    self.walk_all(b.pattern.default_exprs());
                }
                self.walk(&l.body);
            }
            Expr::Recur(args) => self.walk_all(args.iter()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_workflow;

    fn codes(body: &str) -> Vec<String> {
        let src = format!(
            "(ns workflow.t (:require [runtara.core :as wf]))\n(defn run [data]\n  {body})"
        );
        let wf = parse_workflow(&src).unwrap_or_else(|d| panic!("{d}"));
        boundary_lints(&wf).into_iter().map(|d| d.code).collect()
    }

    #[test]
    fn a_future_no_one_reads_is_warned() {
        let lints = |body: &str| {
            let src = format!(
                "(ns workflow.t (:require [store :as store]))\n(defn run [data]\n  {body})"
            );
            let wf = parse_workflow(&src).unwrap_or_else(|d| panic!("{d}"));
            boundary_lints(&wf)
                .into_iter()
                .map(|d| (d.code, d.message))
                .collect::<Vec<_>>()
        };
        let unread = lints("(let [a (future (store/get {})) b (future (store/get {}))] @b)");
        assert_eq!(unread.len(), 1, "{unread:?}");
        assert_eq!(unread[0].0, "W098");
        assert!(unread[0].1.contains("`a`"), "{unread:?}");
        // Read anywhere after it in its `let`, even in a handler or a later binding: no warning.
        assert!(
            lints("(let [a (future (store/get {})) x (try (fn [] @a) (fn [e] nil))] x)").is_empty()
        );
        assert!(lints("(let [a (future (store/get {}))] (when (:x data) @a))").is_empty());
        // An inner `let` reads the outer future.
        assert!(lints("(let [a (future (store/get {}))] (let [y 1] [y @a]))").is_empty());
    }

    #[test]
    fn contains_on_a_vector_of_non_integers_is_warned() {
        assert_eq!(codes("(contains? [\"a\" \"b\"] (:x data))"), vec!["W097"]);
        assert!(codes("(contains? [0 1] (:x data))").is_empty());
        assert!(codes("(contains? [0N 1N] (:x data))").is_empty());
        assert!(codes("(contains? #{\"a\" \"b\"} (:x data))").is_empty());
    }

    #[test]
    fn lints_walk_helpers_defaults_and_schema_conditions() {
        let src = r#"(ns workflow.lints)
(def config
  {:inputs {:a {:type :string}
            :b {:type :string :visible-when (fn [r] (contains? ["x"] (:a r)))}}})
(defn- helper [x]
  (contains? ["y"] x))
(defn run [{:keys [k] :or {k (contains? ["z"] "z")}}]
  (let [{:keys [m] :or {m (contains? ["w"] "w")}} {}]
    [k m (helper "y")]))"#;
        let wf = parse_workflow(src).unwrap();
        let lints: Vec<String> = boundary_lints(&wf).into_iter().map(|d| d.code).collect();
        assert_eq!(lints, vec!["W097", "W097", "W097", "W097"]);
    }
}

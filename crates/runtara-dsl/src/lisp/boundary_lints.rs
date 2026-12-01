// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Authoring warnings for code that reads as one thing and does another.
//!
//! - **W097**: `contains?` on a vector literal of non-integers: it checks an index, not
//!   membership; use a set.

use super::ast::*;
use super::span::{Diagnostic, Spanned};

/// The warnings for `wf`.
pub fn boundary_lints(wf: &LispWorkflow) -> Vec<Diagnostic> {
    let mut lints = Lints::default();
    lints.walk(&wf.body);
    lints.out
}

#[derive(Default)]
struct Lints {
    out: Vec<Diagnostic>,
}

impl Lints {
    fn check_call(&mut self, op: PureOp, args: &[Spanned<Expr>]) {
        if op != PureOp::Contains {
            return;
        }
        if let Some(coll) = args.first()
            && let Expr::Vector(items) = &coll.node
            && items.iter().any(|i| !matches!(i.node, Expr::Int(_)))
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
            | Expr::Path(_)
            | Expr::GetState(_) => {}
            Expr::Vector(items) | Expr::Set(items) | Expr::Do(items) => self.walk_all(items),
            Expr::Map(entries) => self.walk_all(entries.iter().map(|(_, v)| v)),
            Expr::KeywordLookup {
                target, default, ..
            } => {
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
                self.walk_all(bindings.iter().map(|b| &b.value));
                self.walk(body);
            }
            Expr::Parallel { branches } => {
                self.walk_all(branches.iter().map(|b| &b.value));
            }
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.walk(cond);
                self.walk(then_branch);
                self.walk_all(else_branch.as_deref());
            }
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
            Expr::Agent(a) => {
                self.walk_all(a.input.values());
                self.walk_all(a.connection.as_deref());
                self.walk_all(a.timeout_ms.as_deref());
            }
            Expr::AiAgent(a) => {
                self.walk(&a.system);
                self.walk(&a.user);
                for opt in [
                    &a.connection,
                    &a.model,
                    &a.temperature,
                    &a.max_tokens,
                    &a.timeout_ms,
                ] {
                    self.walk_all(opt.as_deref());
                }
            }
            Expr::EmbedWorkflow(w) => {
                self.walk_all(w.input.values());
                self.walk_all(w.timeout_ms.as_deref());
            }
            Expr::Split(s) => {
                self.walk(&s.collection);
                self.walk_all(s.timeout_ms.as_deref());
                self.walk(&s.body);
            }
            Expr::Loop(l) => {
                self.walk_all(l.timeout_ms.as_deref());
                self.walk_all(l.bindings.iter().map(|b| &b.value));
                self.walk(&l.body);
            }
            Expr::Recur(args) => self.walk_all(args.iter()),
            Expr::Delay(x) => self.walk(&x.duration_ms),
            Expr::Journal(j) => self.walk_all(j.bound.as_deref()),
            Expr::WaitForSignal(w) => {
                self.walk_all(w.timeout_ms.as_deref());
                if let Some(action) = &w.action {
                    self.walk_all(action.correlation.values());
                    self.walk_all(action.context.values());
                }
                if let Some(on_wait) = &w.on_wait {
                    self.walk(&on_wait.body);
                }
                self.walk_all(w.on_timeout.as_deref());
            }
            Expr::WaitForInstances(w) => {
                self.walk(&w.instance_ids);
                self.walk_all(w.deadline_ms.as_deref());
            }
            Expr::SetState(s) => self.walk_all(s.values.values()),
            Expr::Log(l) => {
                self.walk(&l.message);
                self.walk_all(l.context.values());
            }
            Expr::Error(x) => {
                self.walk(&x.message);
                self.walk_all(x.context.values());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lisp::parse_workflow;

    fn codes(body: &str) -> Vec<String> {
        let src = format!(
            "(ns workflow.t (:require [runtara.core :as wf]))\n(defn run [data]\n  {body})"
        );
        let wf = parse_workflow(&src).unwrap_or_else(|d| panic!("{d}"));
        boundary_lints(&wf).into_iter().map(|d| d.code).collect()
    }

    #[test]
    fn contains_on_a_vector_of_non_integers_is_warned() {
        assert_eq!(codes("(contains? [\"a\" \"b\"] (:x data))"), vec!["W097"]);
        assert!(codes("(contains? [0 1] (:x data))").is_empty());
        assert!(codes("(contains? #{\"a\" \"b\"} (:x data))").is_empty());
    }
}

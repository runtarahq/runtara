// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Conservative per-step liveness over the lowered general kernel (`GExpr`).
//!
//! Computes, for every named `GExpr::Group { step: Some(_), .. }`:
//! - `result_used`: whether any downstream expression may read the step's value.
//!   This analysis is intentionally conservative (no dead-code elimination): any
//!   lexical reference to a step's bound local—even from an otherwise unused pure
//!   `let` binding—marks `result_used = true`, because pure bindings are evaluated
//!   eagerly and may fail or diverge at run time.
//! - `caught`: whether an enclosing `GExpr::Group` carries an error handler (`try`
//!   or custom form handler).
//!
//! Every `GExpr::Fail` gets `caught` the same way (its `result_used` says nothing).

use std::collections::{HashMap, HashSet};

use runtara_lisp_forms::{GExpr, GPattern};

/// Static liveness facts recorded on each step group in `tables::Group`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StepLiveness {
    pub(crate) result_used: bool,
    pub(crate) caught: bool,
}

impl Default for StepLiveness {
    fn default() -> Self {
        Self {
            result_used: true,
            caught: true,
        }
    }
}

/// Analyze `root`, returning liveness keyed by the pointer address of each named
/// `GExpr::Group` node and each `GExpr::Fail` node in `root`.
pub(crate) fn analyze(root: &GExpr) -> HashMap<*const GExpr, StepLiveness> {
    let mut out = HashMap::new();
    walk(root, true, false, &mut out);
    out
}

/// Walk `pattern` right-to-left (matching left-to-right binding of `GPattern::Vector` and
/// pre-binding default scope of `GPattern::Keys`), removing bound names from `live` and
/// adding any free locals referenced by pattern defaults.
fn walk_pattern_reverse(
    pattern: &GPattern,
    caught: bool,
    out: &mut HashMap<*const GExpr, StepLiveness>,
    live: &mut HashSet<String>,
) {
    match pattern {
        GPattern::Wildcard => {}
        GPattern::Ident { name } => {
            if name != "_" {
                live.remove(name);
            }
        }
        GPattern::Keys {
            keys,
            defaults,
            as_name,
        } => {
            for k in keys {
                if k != "_" {
                    live.remove(k);
                }
            }
            if let Some(a) = as_name
                && a != "_"
            {
                live.remove(a);
            }
            for default in defaults.values() {
                live.extend(walk(default, true, caught, out));
            }
        }
        GPattern::Vector {
            items,
            rest,
            as_name,
        } => {
            if let Some(a) = as_name
                && a != "_"
            {
                live.remove(a);
            }
            if let Some(r) = rest {
                walk_pattern_reverse(r, caught, out, live);
            }
            for item in items.iter().rev() {
                walk_pattern_reverse(item, caught, out, live);
            }
        }
    }
}

/// Walk `expr` assuming its own value is consumed iff `used` is `true`, and it executes
/// inside an error handler iff `caught` is `true`. Returns the set of free local variable
/// names referenced anywhere inside `expr`.
fn walk(
    expr: &GExpr,
    used: bool,
    caught: bool,
    out: &mut HashMap<*const GExpr, StepLiveness>,
) -> HashSet<String> {
    match expr {
        GExpr::Lit { .. } | GExpr::Kw { .. } | GExpr::Big { .. } | GExpr::Ref { .. } => {
            HashSet::new()
        }
        GExpr::Local { name } => HashSet::from([name.clone()]),
        GExpr::Vector { items } | GExpr::Set { items } | GExpr::Recur { args: items } => {
            let mut live = HashSet::new();
            for item in items {
                live.extend(walk(item, true, caught, out));
            }
            live
        }
        GExpr::Entries { entries } => {
            let mut live = HashSet::new();
            for (k, v) in entries {
                live.extend(walk(k, true, caught, out));
                live.extend(walk(v, true, caught, out));
            }
            live
        }
        GExpr::Call { args, .. } => {
            let mut live = HashSet::new();
            for arg in args {
                live.extend(walk(arg, true, caught, out));
            }
            live
        }
        GExpr::Fail { args, .. } => {
            out.insert(
                expr as *const GExpr,
                StepLiveness {
                    result_used: used,
                    caught,
                },
            );
            let mut live = HashSet::new();
            for arg in args {
                live.extend(walk(arg, true, caught, out));
            }
            live
        }
        GExpr::Coll {
            params,
            body,
            collection,
            init,
            ..
        } => {
            let mut live = walk(collection, true, caught, out);
            if let Some(i) = init {
                live.extend(walk(i, true, caught, out));
            }
            let mut body_live = walk(body, true, caught, out);
            for p in params {
                body_live.remove(p);
            }
            live.extend(body_live);
            live
        }
        GExpr::Let { bindings, body } => {
            let mut live = walk(body, used, caught, out);
            for binding in bindings.iter().rev() {
                // Destructuring patterns unpack the value eagerly, so only Wildcard and
                // unreferenced Ident bindings leave the RHS value completely unread.
                let rhs_used = match &binding.pattern {
                    GPattern::Wildcard => false,
                    GPattern::Ident { name } => name != "_" && live.contains(name),
                    GPattern::Keys { .. } | GPattern::Vector { .. } => true,
                };
                walk_pattern_reverse(&binding.pattern, caught, out, &mut live);
                live.extend(walk(&binding.value, rhs_used, caught, out));
            }
            live
        }
        GExpr::Loop { bindings, body, .. } => {
            let mut live = walk(body, used, caught, out);
            for binding in bindings.iter().rev() {
                walk_pattern_reverse(&binding.pattern, caught, out, &mut live);
                live.extend(walk(&binding.value, true, caught, out));
            }
            live
        }
        GExpr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            let mut live = walk(cond, true, caught, out);
            live.extend(walk(then_branch, used, caught, out));
            if let Some(el) = else_branch {
                live.extend(walk(el, used, caught, out));
            }
            live
        }
        GExpr::Effect(call) => {
            let mut live = walk(&call.input, true, caught, out);
            if let Some(options) = &call.options {
                live.extend(walk(options, true, caught, out));
            }
            live
        }
        GExpr::Deadline { millis, body } => {
            let mut live = walk(millis, true, caught, out);
            live.extend(walk(body, used, caught, out));
            live
        }
        GExpr::Each {
            item,
            index,
            collection,
            body,
            ..
        } => {
            let mut live = walk(collection, true, caught, out);
            let mut body_live = walk(body, used, caught, out);
            body_live.remove(item);
            if let Some(idx) = index {
                body_live.remove(idx);
            }
            live.extend(body_live);
            live
        }
        GExpr::Parallel { bodies } => {
            let mut live = HashSet::new();
            for b in bodies {
                // Branches with `defer_error: true` are caught internally by `emit.rs`
                // (wrapping failures in `RValue::DeferredError`), so steps inside them
                // are caught even without an enclosing `GExpr::Group { handler: Some(_) }`.
                live.extend(walk(&b.body, used, caught || b.defer_error, out));
            }
            live
        }
        GExpr::Group {
            step,
            handler,
            body,
        } => {
            if step.is_some() {
                out.insert(
                    expr as *const GExpr,
                    StepLiveness {
                        result_used: used,
                        caught,
                    },
                );
            }
            let inner_caught = caught || handler.is_some();
            let mut live = walk(body, used, inner_caught, out);
            if let Some(h) = handler {
                let mut h_live = walk(&h.body, used, caught, out);
                h_live.remove(&h.error);
                live.extend(h_live);
            }
            live
        }
    }
}

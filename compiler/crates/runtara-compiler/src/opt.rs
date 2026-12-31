// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Durability-safe IR optimizations on the general kernel ([`GExpr`]).
//!
//! Every transformation here preserves exact runtime semantics, error behavior, and the static
//! set and order of steps (`GExpr::Group { step: Some(_), .. }`), effect sites (`GExpr::Effect`),
//! and deadlines (`GExpr::Deadline`) so that durability keys and module descriptions are
//! unchanged:
//!
//! - Safe scalar constant folding (never folding overflowing arithmetic or non-finite floats).
//! - Constant-condition `If` branch elimination, only when the eliminated branch contains no
//!   durable structure (no effect, deadline, or named group).
//! - Dead `let` binding elimination and unused `:keys` / vector destructuring pruning for
//!   bindings whose value is provably pure and total.

use std::collections::{BTreeMap, HashSet};

use runtara_lisp::pure_expr::PureExprOp;
use runtara_lisp_forms::{EffectCall, GBinding, GExpr, GPattern, Handler};
use serde_json::Value;

/// Optimize `expr` while preserving exact evaluation semantics and durable step/site structure.
pub(crate) fn optimize(expr: &GExpr) -> GExpr {
    opt_expr(expr)
}

fn opt_expr(expr: &GExpr) -> GExpr {
    match expr {
        GExpr::Lit { .. }
        | GExpr::Kw { .. }
        | GExpr::Big { .. }
        | GExpr::Ref { .. }
        | GExpr::Local { .. } => expr.clone(),
        GExpr::Vector { items } => GExpr::Vector {
            items: items.iter().map(opt_expr).collect(),
        },
        GExpr::Set { items } => GExpr::Set {
            items: items.iter().map(opt_expr).collect(),
        },
        GExpr::Entries { entries } => GExpr::Entries {
            entries: entries
                .iter()
                .map(|(k, v)| (opt_expr(k), opt_expr(v)))
                .collect(),
        },
        GExpr::Call { op, args } => {
            let args: Vec<GExpr> = args.iter().map(opt_expr).collect();
            if let Some(folded) = fold_call(*op, &args) {
                return folded;
            }
            GExpr::Call { op: *op, args }
        }
        // A `fail` with a place is never folded: the plug is told when it runs.
        GExpr::Fail { place, args } => GExpr::Fail {
            place: place.clone(),
            args: args.iter().map(opt_expr).collect(),
        },
        GExpr::Coll {
            op,
            params,
            body,
            collection,
            init,
        } => GExpr::Coll {
            op: op.clone(),
            params: params.clone(),
            body: Box::new(opt_expr(body)),
            collection: Box::new(opt_expr(collection)),
            init: init.as_deref().map(|i| Box::new(opt_expr(i))),
        },
        GExpr::Let { bindings, body } => {
            let bindings: Vec<GBinding> = bindings.iter().map(opt_binding).collect();
            let body = opt_expr(body);
            prune_let(bindings, body)
        }
        GExpr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            let cond = opt_expr(cond);
            let then_branch = opt_expr(then_branch);
            let else_branch = else_branch.as_deref().map(opt_expr);
            if let Some(truth) = const_truthiness(&cond) {
                let (taken, dead) = if truth {
                    (then_branch, else_branch)
                } else {
                    (
                        else_branch.unwrap_or(GExpr::Lit { value: Value::Null }),
                        Some(then_branch),
                    )
                };
                if dead.as_ref().is_none_or(|d| !has_durable_structure(d)) {
                    return taken;
                }
                // Dead branch holds durable steps/sites/deadlines: keep the `If` intact.
                return if truth {
                    GExpr::If {
                        cond: Box::new(cond),
                        then_branch: Box::new(taken),
                        else_branch: dead.map(Box::new),
                    }
                } else {
                    GExpr::If {
                        cond: Box::new(cond),
                        then_branch: Box::new(dead.expect("then_branch was dead")),
                        else_branch: Some(Box::new(taken)),
                    }
                };
            }
            GExpr::If {
                cond: Box::new(cond),
                then_branch: Box::new(then_branch),
                else_branch: else_branch.map(Box::new),
            }
        }
        GExpr::Effect(call) => GExpr::Effect(EffectCall {
            effect: call.effect.clone(),
            input: Box::new(opt_expr(&call.input)),
            options: call.options.as_deref().map(|o| Box::new(opt_expr(o))),
            span: call.span,
        }),
        GExpr::Group {
            step,
            handler,
            body,
        } => GExpr::Group {
            step: step.clone(),
            handler: handler.as_ref().map(|h| Handler {
                error: h.error.clone(),
                body: Box::new(opt_expr(&h.body)),
            }),
            body: Box::new(opt_expr(body)),
        },
        GExpr::Loop {
            bindings,
            body,
            track_path,
        } => GExpr::Loop {
            bindings: bindings.iter().map(opt_binding).collect(),
            body: Box::new(opt_expr(body)),
            track_path: *track_path,
        },
        GExpr::Recur { args } => GExpr::Recur {
            args: args.iter().map(opt_expr).collect(),
        },
        GExpr::Each {
            item,
            index,
            collection,
            overlap,
            limit,
            body,
        } => GExpr::Each {
            item: item.clone(),
            index: index.clone(),
            collection: Box::new(opt_expr(collection)),
            overlap: *overlap,
            limit: *limit,
            body: Box::new(opt_expr(body)),
        },
        GExpr::Parallel { bodies } => GExpr::Parallel {
            bodies: bodies
                .iter()
                .map(|b| runtara_lisp_forms::ParallelBody {
                    name: b.name.clone(),
                    body: opt_expr(&b.body),
                    defer_error: b.defer_error,
                })
                .collect(),
        },
        GExpr::Deadline { millis, body } => GExpr::Deadline {
            millis: Box::new(opt_expr(millis)),
            body: Box::new(opt_expr(body)),
        },
    }
}

fn opt_binding(binding: &GBinding) -> GBinding {
    GBinding {
        pattern: opt_pattern(&binding.pattern),
        value: opt_expr(&binding.value),
    }
}

fn opt_pattern(pattern: &GPattern) -> GPattern {
    match pattern {
        GPattern::Wildcard | GPattern::Ident { .. } => pattern.clone(),
        GPattern::Keys {
            keys,
            defaults,
            as_name,
        } => GPattern::Keys {
            keys: keys.clone(),
            defaults: defaults
                .iter()
                .map(|(k, v)| (k.clone(), opt_expr(v)))
                .collect(),
            as_name: as_name.clone(),
        },
        GPattern::Vector {
            items,
            rest,
            as_name,
        } => GPattern::Vector {
            items: items.iter().map(opt_pattern).collect(),
            rest: rest.as_deref().map(|r| Box::new(opt_pattern(r))),
            as_name: as_name.clone(),
        },
    }
}

fn lit_bool(b: bool) -> GExpr {
    GExpr::Lit {
        value: Value::Bool(b),
    }
}

fn lit_i64(n: i64) -> GExpr {
    GExpr::Lit {
        value: Value::Number(n.into()),
    }
}

fn const_truthiness(expr: &GExpr) -> Option<bool> {
    match expr {
        GExpr::Lit { value } => Some(!matches!(value, Value::Null | Value::Bool(false))),
        GExpr::Kw { .. } => Some(true),
        _ => None,
    }
}

fn const_i64(expr: &GExpr) -> Option<i64> {
    match expr {
        GExpr::Lit {
            value: Value::Number(n),
        } => n.as_i64(),
        _ => None,
    }
}

fn const_str(expr: &GExpr) -> Option<&str> {
    match expr {
        GExpr::Lit {
            value: Value::String(s),
        } => Some(s.as_str()),
        GExpr::Kw { name } => Some(name.as_str()),
        _ => None,
    }
}

fn fold_call(op: PureExprOp, args: &[GExpr]) -> Option<GExpr> {
    match (op, args) {
        (PureExprOp::Not, [a]) => Some(lit_bool(!const_truthiness(a)?)),
        (PureExprOp::Boolean, [a]) => Some(lit_bool(const_truthiness(a)?)),
        (PureExprOp::NilPred, [GExpr::Lit { value }]) => Some(lit_bool(value.is_null())),
        (PureExprOp::NilPred, [GExpr::Kw { .. }]) => Some(lit_bool(false)),
        (PureExprOp::Some, [GExpr::Lit { value }]) => Some(lit_bool(!value.is_null())),
        (PureExprOp::Some, [GExpr::Kw { .. }]) => Some(lit_bool(true)),
        (PureExprOp::BooleanPred, [GExpr::Lit { value }]) => Some(lit_bool(value.is_boolean())),
        (PureExprOp::BooleanPred, [GExpr::Kw { .. }]) => Some(lit_bool(false)),
        (PureExprOp::StringPred, [GExpr::Lit { value }]) => Some(lit_bool(value.is_string())),
        (PureExprOp::StringPred, [GExpr::Kw { .. }]) => Some(lit_bool(true)),
        (PureExprOp::NumberPred, [GExpr::Lit { value }]) => Some(lit_bool(value.is_number())),
        (PureExprOp::NumberPred, [GExpr::Kw { .. }]) => Some(lit_bool(false)),
        (PureExprOp::IntPred | PureExprOp::IntegerPred, [GExpr::Lit { value }]) => match value {
            Value::Number(n) if n.as_i64().is_some() => Some(lit_bool(true)),
            Value::Number(n) if n.is_f64() => Some(lit_bool(false)),
            Value::Number(_) => None, // u64 > i64::MAX is BigInt
            _ => Some(lit_bool(false)),
        },
        (PureExprOp::DoublePred, [GExpr::Lit { value }]) => match value {
            Value::Number(n) if n.is_f64() => Some(lit_bool(true)),
            Value::Number(_) => Some(lit_bool(false)),
            _ => Some(lit_bool(false)),
        },
        (PureExprOp::Add, []) => Some(lit_i64(0)),
        (PureExprOp::Add, [a, b]) => Some(lit_i64(const_i64(a)?.checked_add(const_i64(b)?)?)),
        (PureExprOp::Sub, [a]) => Some(lit_i64(const_i64(a)?.checked_neg()?)),
        (PureExprOp::Sub, [a, b]) => Some(lit_i64(const_i64(a)?.checked_sub(const_i64(b)?)?)),
        (PureExprOp::Mul, []) => Some(lit_i64(1)),
        (PureExprOp::Mul, [a, b]) => Some(lit_i64(const_i64(a)?.checked_mul(const_i64(b)?)?)),
        (PureExprOp::Inc, [a]) => Some(lit_i64(const_i64(a)?.checked_add(1)?)),
        (PureExprOp::Dec, [a]) => Some(lit_i64(const_i64(a)?.checked_sub(1)?)),
        (PureExprOp::Abs, [a]) => Some(lit_i64(const_i64(a)?.checked_abs()?)),
        (PureExprOp::ZeroPred, [a]) => Some(lit_bool(const_i64(a)? == 0)),
        (PureExprOp::PosPred, [a]) => Some(lit_bool(const_i64(a)? > 0)),
        (PureExprOp::NegPred, [a]) => Some(lit_bool(const_i64(a)? < 0)),
        (PureExprOp::EvenPred, [a]) => Some(lit_bool(const_i64(a)? & 1 == 0)),
        (PureExprOp::OddPred, [a]) => Some(lit_bool(const_i64(a)? & 1 != 0)),
        (PureExprOp::Lt, [a, b]) => Some(lit_bool(const_i64(a)? < const_i64(b)?)),
        (PureExprOp::Lte, [a, b]) => Some(lit_bool(const_i64(a)? <= const_i64(b)?)),
        (PureExprOp::Gt, [a, b]) => Some(lit_bool(const_i64(a)? > const_i64(b)?)),
        (PureExprOp::Gte, [a, b]) => Some(lit_bool(const_i64(a)? >= const_i64(b)?)),
        (PureExprOp::NumEq, [a, b]) => Some(lit_bool(const_i64(a)? == const_i64(b)?)),
        (PureExprOp::Eq | PureExprOp::Ne, [a, b]) => {
            let eq = const_scalar_eq(a, b)?;
            Some(lit_bool(if op == PureExprOp::Eq { eq } else { !eq }))
        }
        (PureExprOp::Str, args) => {
            let mut out = String::new();
            for arg in args {
                match arg {
                    GExpr::Lit { value: Value::Null } => {}
                    GExpr::Lit {
                        value: Value::Bool(b),
                    } => out.push_str(if *b { "true" } else { "false" }),
                    GExpr::Lit {
                        value: Value::String(s),
                    } => out.push_str(s),
                    GExpr::Kw { name } => out.push_str(name),
                    GExpr::Lit {
                        value: Value::Number(n),
                    } => {
                        let i = n.as_i64()?;
                        out.push_str(&i.to_string());
                    }
                    _ => return None,
                }
            }
            Some(GExpr::Lit {
                value: Value::String(out),
            })
        }
        _ => None,
    }
}

fn const_scalar_eq(a: &GExpr, b: &GExpr) -> Option<bool> {
    if let (Some(x), Some(y)) = (const_i64(a), const_i64(b)) {
        return Some(x == y);
    }
    if let (Some(x), Some(y)) = (const_str(a), const_str(b)) {
        return Some(x == y);
    }
    match (a, b) {
        (GExpr::Lit { value: Value::Null }, GExpr::Lit { value }) => Some(value.is_null()),
        (GExpr::Lit { value }, GExpr::Lit { value: Value::Null }) => Some(value.is_null()),
        (GExpr::Lit { value: Value::Null }, GExpr::Kw { .. })
        | (GExpr::Kw { .. }, GExpr::Lit { value: Value::Null }) => Some(false),
        (
            GExpr::Lit {
                value: Value::Bool(x),
            },
            GExpr::Lit {
                value: Value::Bool(y),
            },
        ) => Some(x == y),
        _ => None,
    }
}

/// Whether `expr` contains any effect call, deadline, or named step group.
///
/// Such subtrees contribute to `Description.steps`/`sites` and per-group durability ordinals,
/// so they must never be pruned or reordered.
pub(crate) fn has_durable_structure(expr: &GExpr) -> bool {
    let mut found = false;
    expr.walk(&mut |node| {
        if matches!(
            node,
            GExpr::Effect(_) | GExpr::Deadline { .. } | GExpr::Group { step: Some(_), .. }
        ) {
            found = true;
        }
    });
    found
}

/// Whether `expr` is guaranteed to terminate with no side effects, no failures/refusals, and
/// no durable structure.
fn is_total_pure(expr: &GExpr) -> bool {
    match expr {
        GExpr::Lit { .. } | GExpr::Kw { .. } | GExpr::Ref { .. } | GExpr::Local { .. } => true,
        GExpr::Vector { items } | GExpr::Set { items } => items.iter().all(is_total_pure),
        GExpr::Entries { entries } => entries
            .iter()
            .all(|(k, v)| is_total_pure(k) && is_total_pure(v)),
        GExpr::Call { op, args } => {
            let safe_op = match op {
                PureExprOp::Not | PureExprOp::Eq | PureExprOp::Ne | PureExprOp::PrStr => true,
                PureExprOp::Some
                | PureExprOp::NilPred
                | PureExprOp::Boolean
                | PureExprOp::StringPred
                | PureExprOp::NumberPred
                | PureExprOp::BooleanPred
                | PureExprOp::MapPred
                | PureExprOp::VectorPred
                | PureExprOp::SetPred
                | PureExprOp::CollPred
                | PureExprOp::IntegerPred
                | PureExprOp::IntPred
                | PureExprOp::DoublePred
                | PureExprOp::Flatten => !args.is_empty(),
                PureExprOp::Get => {
                    (args.len() == 2 || args.len() == 3) && const_str(&args[1]).is_some()
                }
                _ => false,
            };
            safe_op && args.iter().all(is_total_pure)
        }
        GExpr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            is_total_pure(cond)
                && is_total_pure(then_branch)
                && else_branch.as_deref().is_none_or(is_total_pure)
        }
        GExpr::Let { bindings, body } => {
            bindings
                .iter()
                .all(|b| is_total_pure(&b.value) && pattern_is_total_pure(&b.pattern))
                && is_total_pure(body)
        }
        GExpr::Group {
            step: None,
            handler: None,
            body,
        } => is_total_pure(body),
        GExpr::Big { .. }
        | GExpr::Coll { .. }
        | GExpr::Fail { .. }
        | GExpr::Effect(_)
        | GExpr::Group { .. }
        | GExpr::Loop { .. }
        | GExpr::Recur { .. }
        | GExpr::Each { .. }
        | GExpr::Parallel { .. }
        | GExpr::Deadline { .. } => false,
    }
}

fn pattern_is_total_pure(pattern: &GPattern) -> bool {
    match pattern {
        GPattern::Wildcard | GPattern::Ident { .. } => true,
        GPattern::Keys { defaults, .. } => defaults.values().all(is_total_pure),
        // `GPattern::Vector` emits `rt_positional`, which refuses non-vector/non-nil values.
        GPattern::Vector { .. } => false,
    }
}

fn prune_let(bindings: Vec<GBinding>, body: GExpr) -> GExpr {
    let mut used = HashSet::new();
    collect_free_locals(&body, &HashSet::new(), &mut used);

    let mut kept_rev = Vec::with_capacity(bindings.len());
    for binding in bindings.into_iter().rev() {
        let GBinding { pattern, value } = binding;
        match pattern {
            GPattern::Wildcard => {
                if !is_total_pure(&value) {
                    collect_free_locals(&value, &HashSet::new(), &mut used);
                    kept_rev.push(GBinding {
                        pattern: GPattern::Wildcard,
                        value,
                    });
                }
            }
            GPattern::Ident { name } => {
                if used.remove(&name) {
                    collect_free_locals(&value, &HashSet::new(), &mut used);
                    kept_rev.push(GBinding {
                        pattern: GPattern::Ident { name },
                        value,
                    });
                } else if !is_total_pure(&value) {
                    collect_free_locals(&value, &HashSet::new(), &mut used);
                    kept_rev.push(GBinding {
                        pattern: GPattern::Wildcard,
                        value,
                    });
                }
            }
            GPattern::Keys {
                keys,
                defaults,
                as_name,
            } => {
                let mut kept_keys = Vec::with_capacity(keys.len());
                let mut kept_defaults = BTreeMap::new();
                for key in &keys {
                    let is_used = used.contains(key);
                    match defaults.get(key) {
                        Some(default_expr) => {
                            if is_used || !is_total_pure(default_expr) {
                                kept_keys.push(key.clone());
                                kept_defaults.insert(key.clone(), default_expr.clone());
                            }
                        }
                        None => {
                            if is_used {
                                kept_keys.push(key.clone());
                            }
                        }
                    }
                }
                let kept_as = as_name.as_ref().filter(|a| used.contains(*a)).cloned();
                // All originally bound keys and `:as` shadow any outer bindings of the same name.
                for key in &keys {
                    used.remove(key);
                }
                if let Some(a) = &as_name {
                    used.remove(a);
                }
                for default_expr in kept_defaults.values() {
                    collect_free_locals(default_expr, &HashSet::new(), &mut used);
                }
                if kept_keys.is_empty() && kept_as.is_none() {
                    if !is_total_pure(&value) {
                        collect_free_locals(&value, &HashSet::new(), &mut used);
                        kept_rev.push(GBinding {
                            pattern: GPattern::Wildcard,
                            value,
                        });
                    }
                } else {
                    collect_free_locals(&value, &HashSet::new(), &mut used);
                    kept_rev.push(GBinding {
                        pattern: GPattern::Keys {
                            keys: kept_keys,
                            defaults: kept_defaults,
                            as_name: kept_as,
                        },
                        value,
                    });
                }
            }
            GPattern::Vector {
                items,
                rest,
                as_name,
            } => {
                // Keep `GPattern::Vector` itself so `rt_positional` validation still runs,
                // while turning unused bound items/rest into wildcards (skipping `rt_item`/`rt_tail`).
                // Vector patterns bind left-to-right, so prune right-to-left so a later element's
                // `:or` default keeps earlier elements live.
                let pruned = prune_vector_pattern(
                    GPattern::Vector {
                        items,
                        rest,
                        as_name,
                    },
                    &mut used,
                );
                collect_free_locals(&value, &HashSet::new(), &mut used);
                kept_rev.push(GBinding {
                    pattern: pruned,
                    value,
                });
            }
        }
    }

    if kept_rev.is_empty() {
        body
    } else {
        kept_rev.reverse();
        GExpr::Let {
            bindings: kept_rev,
            body: Box::new(body),
        }
    }
}

fn prune_vector_pattern(pattern: GPattern, used: &mut HashSet<String>) -> GPattern {
    match pattern {
        GPattern::Wildcard => GPattern::Wildcard,
        GPattern::Ident { name } => {
            if used.remove(&name) {
                GPattern::Ident { name }
            } else {
                GPattern::Wildcard
            }
        }
        GPattern::Keys {
            keys,
            defaults,
            as_name,
        } => {
            let mut kept_keys = Vec::with_capacity(keys.len());
            let mut kept_defaults = BTreeMap::new();
            for key in &keys {
                let is_used = used.contains(key);
                match defaults.get(key) {
                    Some(d) => {
                        if is_used || !is_total_pure(d) {
                            kept_defaults.insert(key.clone(), d.clone());
                            kept_keys.push(key.clone());
                        }
                    }
                    None if is_used => kept_keys.push(key.clone()),
                    None => {}
                }
            }
            let kept_as = as_name.as_ref().filter(|a| used.contains(*a)).cloned();
            for key in &keys {
                used.remove(key);
            }
            if let Some(a) = &as_name {
                used.remove(a);
            }
            for d in kept_defaults.values() {
                collect_free_locals(d, &HashSet::new(), used);
            }
            if kept_keys.is_empty() && kept_as.is_none() {
                GPattern::Wildcard
            } else {
                GPattern::Keys {
                    keys: kept_keys,
                    defaults: kept_defaults,
                    as_name: kept_as,
                }
            }
        }
        GPattern::Vector {
            items,
            rest,
            as_name,
        } => {
            let kept_as = as_name.filter(|a| used.remove(a));
            let rest = rest.map(|r| Box::new(prune_vector_pattern(*r, used)));
            let mut pruned_rev = Vec::with_capacity(items.len());
            for item in items.into_iter().rev() {
                pruned_rev.push(prune_vector_pattern(item, used));
            }
            pruned_rev.reverse();
            GPattern::Vector {
                items: pruned_rev,
                rest,
                as_name: kept_as,
            }
        }
    }
}

/// Collect free locals from `pattern`'s defaults and bind `pattern`'s names into `shadowed`,
/// matching left-to-right binding order of `GPattern::Vector` and pre-binding default scope of
/// `GPattern::Keys`.
fn collect_pattern_free_locals_and_bind(
    pattern: &GPattern,
    shadowed: &mut HashSet<String>,
    out: &mut HashSet<String>,
) {
    match pattern {
        GPattern::Wildcard => {}
        GPattern::Ident { name } => {
            if name != "_" {
                shadowed.insert(name.clone());
            }
        }
        GPattern::Keys {
            keys,
            defaults,
            as_name,
        } => {
            for d in defaults.values() {
                collect_free_locals(d, shadowed, out);
            }
            if let Some(a) = as_name
                && a != "_"
            {
                shadowed.insert(a.clone());
            }
            for key in keys {
                if key != "_" {
                    shadowed.insert(key.clone());
                }
            }
        }
        GPattern::Vector {
            items,
            rest,
            as_name,
        } => {
            for item in items {
                collect_pattern_free_locals_and_bind(item, shadowed, out);
            }
            if let Some(rest) = rest {
                collect_pattern_free_locals_and_bind(rest, shadowed, out);
            }
            if let Some(a) = as_name
                && a != "_"
            {
                shadowed.insert(a.clone());
            }
        }
    }
}

fn collect_free_locals(expr: &GExpr, shadowed: &HashSet<String>, out: &mut HashSet<String>) {
    match expr {
        GExpr::Lit { .. } | GExpr::Kw { .. } | GExpr::Big { .. } | GExpr::Ref { .. } => {}
        GExpr::Local { name } => {
            if !shadowed.contains(name) {
                out.insert(name.clone());
            }
        }
        GExpr::Vector { items } | GExpr::Set { items } | GExpr::Recur { args: items } => {
            for item in items {
                collect_free_locals(item, shadowed, out);
            }
        }
        GExpr::Entries { entries } => {
            for (k, v) in entries {
                collect_free_locals(k, shadowed, out);
                collect_free_locals(v, shadowed, out);
            }
        }
        GExpr::Call { args, .. } | GExpr::Fail { args, .. } => {
            for arg in args {
                collect_free_locals(arg, shadowed, out);
            }
        }
        GExpr::Coll {
            params,
            body,
            collection,
            init,
            ..
        } => {
            collect_free_locals(collection, shadowed, out);
            if let Some(init) = init {
                collect_free_locals(init, shadowed, out);
            }
            let mut inner = shadowed.clone();
            for p in params {
                if p != "_" {
                    inner.insert(p.clone());
                }
            }
            collect_free_locals(body, &inner, out);
        }
        GExpr::Let { bindings, body } | GExpr::Loop { bindings, body, .. } => {
            let mut inner = shadowed.clone();
            for binding in bindings {
                collect_free_locals(&binding.value, &inner, out);
                collect_pattern_free_locals_and_bind(&binding.pattern, &mut inner, out);
            }
            collect_free_locals(body, &inner, out);
        }
        GExpr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_free_locals(cond, shadowed, out);
            collect_free_locals(then_branch, shadowed, out);
            if let Some(else_branch) = else_branch {
                collect_free_locals(else_branch, shadowed, out);
            }
        }
        GExpr::Effect(call) => {
            collect_free_locals(&call.input, shadowed, out);
            if let Some(options) = &call.options {
                collect_free_locals(options, shadowed, out);
            }
        }
        GExpr::Group { handler, body, .. } => {
            collect_free_locals(body, shadowed, out);
            if let Some(handler) = handler {
                let mut inner = shadowed.clone();
                if handler.error != "_" {
                    inner.insert(handler.error.clone());
                }
                collect_free_locals(&handler.body, &inner, out);
            }
        }
        GExpr::Each {
            item,
            index,
            collection,
            body,
            ..
        } => {
            collect_free_locals(collection, shadowed, out);
            let mut inner = shadowed.clone();
            if item != "_" {
                inner.insert(item.clone());
            }
            if let Some(index) = index
                && index != "_"
            {
                inner.insert(index.clone());
            }
            collect_free_locals(body, &inner, out);
        }
        GExpr::Parallel { bodies } => {
            for b in bodies {
                collect_free_locals(&b.body, shadowed, out);
            }
        }
        GExpr::Deadline { millis, body } => {
            collect_free_locals(millis, shadowed, out);
            collect_free_locals(body, shadowed, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_lisp::EffectName;
    use runtara_lisp_forms::{IdFrom, Step};
    use serde_json::json;

    #[test]
    fn folds_safe_scalar_ops_and_skips_overflow() {
        let sum = GExpr::Call {
            op: PureExprOp::Add,
            args: vec![lit_i64(20), lit_i64(22)],
        };
        assert_eq!(optimize(&sum), lit_i64(42));

        let overflow = GExpr::Call {
            op: PureExprOp::Add,
            args: vec![lit_i64(i64::MAX), lit_i64(1)],
        };
        assert_eq!(optimize(&overflow), overflow);

        let text = GExpr::Call {
            op: PureExprOp::Str,
            args: vec![
                GExpr::Kw {
                    name: "order".to_string(),
                },
                GExpr::Lit { value: json!("-") },
                lit_i64(7),
                GExpr::Lit { value: Value::Null },
            ],
        };
        assert_eq!(
            optimize(&text),
            GExpr::Lit {
                value: json!("order-7")
            }
        );
    }

    #[test]
    fn prunes_pure_dead_branch_but_keeps_durable_dead_branch() {
        let pure_if = GExpr::If {
            cond: Box::new(lit_bool(false)),
            then_branch: Box::new(lit_i64(1)),
            else_branch: Some(Box::new(lit_i64(2))),
        };
        assert_eq!(optimize(&pure_if), lit_i64(2));

        let durable_if = GExpr::If {
            cond: Box::new(lit_bool(false)),
            then_branch: Box::new(GExpr::Group {
                step: Some(Step {
                    id: "charge".to_string(),
                    kind: "Effect".to_string(),
                    effect: Some("pay/charge".to_string()),
                    name: None,
                    id_from: IdFrom::Name,
                    span: None,
                }),
                handler: None,
                body: Box::new(GExpr::Effect(EffectCall {
                    effect: EffectName::new("pay", "charge"),
                    input: Box::new(GExpr::map([])),
                    options: None,
                    span: None,
                })),
            }),
            else_branch: Some(Box::new(lit_i64(2))),
        };
        assert!(matches!(optimize(&durable_if), GExpr::If { .. }));
    }

    #[test]
    fn drops_unused_total_bindings_and_keys_but_keeps_fallible_ones() {
        let expr = GExpr::Let {
            bindings: vec![
                GBinding {
                    pattern: GPattern::Ident {
                        name: "unused".to_string(),
                    },
                    value: lit_i64(10),
                },
                GBinding {
                    pattern: GPattern::Ident {
                        name: "may_fail".to_string(),
                    },
                    value: GExpr::Call {
                        op: PureExprOp::Div,
                        args: vec![lit_i64(1), lit_i64(0)],
                    },
                },
                GBinding {
                    pattern: GPattern::Keys {
                        keys: vec!["a".to_string(), "b".to_string()],
                        defaults: BTreeMap::from([("b".to_string(), lit_i64(0))]),
                        as_name: None,
                    },
                    value: GExpr::Ref {
                        path: "data".to_string(),
                    },
                },
            ],
            body: Box::new(GExpr::Local {
                name: "a".to_string(),
            }),
        };
        let optimized = optimize(&expr);
        let GExpr::Let { bindings, .. } = optimized else {
            panic!("expected let");
        };
        assert_eq!(bindings.len(), 2);
        // `unused` dropped; `may_fail` kept as wildcard; `:keys` kept only `"a"`.
        assert_eq!(bindings[0].pattern, GPattern::Wildcard);
        assert_eq!(
            bindings[1].pattern,
            GPattern::Keys {
                keys: vec!["a".to_string()],
                defaults: BTreeMap::new(),
                as_name: None,
            }
        );
    }

    #[test]
    fn preserves_earlier_vector_element_referenced_by_later_default() {
        // `(let [a 99 [a {:keys [b] :or {b a}}] [10 {}]] b)` -> outer `a` is dead, inner `a` is
        // live solely because `b`'s default reads it.
        let expr = GExpr::Let {
            bindings: vec![
                GBinding {
                    pattern: GPattern::Ident {
                        name: "a".to_string(),
                    },
                    value: lit_i64(99),
                },
                GBinding {
                    pattern: GPattern::Vector {
                        items: vec![
                            GPattern::Ident {
                                name: "a".to_string(),
                            },
                            GPattern::Keys {
                                keys: vec!["b".to_string()],
                                defaults: BTreeMap::from([(
                                    "b".to_string(),
                                    GExpr::Local {
                                        name: "a".to_string(),
                                    },
                                )]),
                                as_name: None,
                            },
                        ],
                        rest: None,
                        as_name: None,
                    },
                    value: GExpr::Vector {
                        items: vec![lit_i64(10), GExpr::Entries { entries: vec![] }],
                    },
                },
            ],
            body: Box::new(GExpr::Local {
                name: "b".to_string(),
            }),
        };
        let optimized = optimize(&expr);
        let GExpr::Let { bindings, .. } = optimized else {
            panic!("expected let");
        };
        // Outer `a = 99` is dropped because inner vector element `a` shadows it.
        assert_eq!(bindings.len(), 1);
        let GPattern::Vector { items, .. } = &bindings[0].pattern else {
            panic!("expected vector pattern");
        };
        // Inner `a` MUST stay bound so `b`'s default can read it.
        assert_eq!(
            items[0],
            GPattern::Ident {
                name: "a".to_string()
            }
        );
    }
}

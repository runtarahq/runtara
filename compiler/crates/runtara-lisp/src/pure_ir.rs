// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Lowering of pure Lisp expressions to [`PureExprIr`].
//!
//! A surface expression is expanded into the kernel ([`crate::kernel`]) and lowered from there
//! to [`PureExprIr`], which the compiler compiles to WebAssembly and validation uses for
//! constant folding. Callers supply how a free name (`data`, a step binding, ...) resolves.

use std::collections::{BTreeMap, HashSet};

use serde_json::Value;

use crate::ast::{Expr, LetPattern, LispHelper, MapKey};
use crate::kernel::{Control, KExpr, Lit, expand_expr, expand_expr_with_helpers};
use crate::pure_expr::{PureExprIr, PureExprOp, PureLetBinding, PureLetPattern};

/// Why an expression has no pure lowering: it contains an effectful form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectfulInPureContext {
    /// The form that is not pure: `try`, `loop`, a call of an effect, and so on.
    pub form: &'static str,
}

/// Resolves a free variable name (`data`, `variables`, a step binding, ...) to the IR that reads it.
pub type ResolvePath<'a> = dyn Fn(&str) -> PureExprIr + 'a;

/// The name of the effectful form `expr` is, if it is one.
pub fn effectful_form_name(expr: &Expr) -> Option<&'static str> {
    kernel_form_name(&expand_expr(expr))
}

/// What kind of form `expr` is, when it is not pure: a call of an effect or a control op.
pub fn kernel_form_name(expr: &KExpr) -> Option<&'static str> {
    Some(match expr {
        KExpr::Control(Control::Parallel(_)) => "future",
        KExpr::Control(Control::Try { .. }) => "try",
        KExpr::Control(Control::Split(_)) => "mapv",
        KExpr::Control(Control::Loop(_)) => "loop",
        KExpr::Effect(_) => "a call of an effect",
        _ => return None,
    })
}

type Lowered = Result<PureExprIr, EffectfulInPureContext>;

/// Lower a pure surface expression: expand it into the kernel, then lower that
/// ([`kernel_to_pure_ir`]).
pub fn expr_to_pure_ir(
    expr: &Expr,
    resolve: &ResolvePath<'_>,
    locals: &HashSet<String>,
) -> Lowered {
    expr_to_pure_ir_with_helpers(expr, &[], resolve, locals)
}

/// Lower a pure surface expression with file-local `defn-` helpers.
pub fn expr_to_pure_ir_with_helpers(
    expr: &Expr,
    helpers: &[LispHelper],
    resolve: &ResolvePath<'_>,
    locals: &HashSet<String>,
) -> Lowered {
    kernel_to_pure_ir(&expand_expr_with_helpers(expr, helpers), resolve, locals)
}

/// The IR of a literal.
pub fn lit_to_pure_ir(lit: &Lit) -> PureExprIr {
    match lit {
        Lit::Nil => PureExprIr::Lit { value: Value::Null },
        Lit::Bool(v) => PureExprIr::Lit {
            value: Value::Bool(*v),
        },
        Lit::Int(n) => PureExprIr::Lit {
            value: Value::from(*n),
        },
        Lit::BigInt(s) => PureExprIr::Big {
            digits: s.strip_suffix('N').unwrap_or(s).to_string(),
        },
        // Literal floats are finite: the lexer refuses anything else.
        Lit::Float(f) => PureExprIr::Lit {
            value: serde_json::Number::from_f64(*f)
                .map(Value::Number)
                .unwrap_or(Value::Null),
        },
        Lit::Str(s) => PureExprIr::Lit {
            value: Value::String(s.clone()),
        },
        Lit::Keyword(k) => PureExprIr::Kw { name: k.clone() },
    }
}

/// Lower a pure kernel expression. `locals` are the names bound inside the expression's
/// enclosing pure scope (they read as [`PureExprIr::Local`]); any other path root goes to
/// `resolve`.
pub fn kernel_to_pure_ir(
    expr: &KExpr,
    resolve: &ResolvePath<'_>,
    locals: &HashSet<String>,
) -> Lowered {
    let lower = |e: &KExpr, l: &HashSet<String>| kernel_to_pure_ir(e, resolve, l);
    let lower_all = |items: &[crate::span::Spanned<KExpr>], l: &HashSet<String>| {
        items
            .iter()
            .map(|i| kernel_to_pure_ir(&i.node, resolve, l))
            .collect::<Result<Vec<_>, _>>()
    };
    Ok(match expr {
        KExpr::Lit(lit) => lit_to_pure_ir(lit),
        KExpr::Ref(name) => var_to_pure_ir(name, resolve, locals),
        KExpr::Vector(items) => PureExprIr::Vector {
            items: lower_all(items, locals)?,
        },
        KExpr::Set(items) => PureExprIr::Set {
            items: lower_all(items, locals)?,
        },
        KExpr::Map(entries) => PureExprIr::Entries {
            entries: entries
                .iter()
                .map(|(k, v)| {
                    let key = match &k.node {
                        MapKey::Keyword(name) => PureExprIr::Kw { name: name.clone() },
                        MapKey::Str(s) => PureExprIr::Lit {
                            value: Value::String(s.clone()),
                        },
                    };
                    Ok((key, lower(&v.node, locals)?))
                })
                .collect::<Result<_, _>>()?,
        },
        KExpr::Pure { op, args } => PureExprIr::Call {
            op: op.to_pure_expr_op(),
            args: lower_all(args, locals)?,
        },
        KExpr::If {
            cond,
            then_branch,
            else_branch,
        } => PureExprIr::If {
            cond: Box::new(lower(&cond.node, locals)?),
            then_branch: Box::new(lower(&then_branch.node, locals)?),
            else_branch: match else_branch {
                Some(e) => Some(Box::new(lower(&e.node, locals)?)),
                None => None,
            },
        },
        KExpr::Let { bindings, body } | KExpr::Loop { bindings, body } => {
            let mut inner = locals.clone();
            let mut ir_bindings = Vec::with_capacity(bindings.len());
            for b in bindings {
                let value = lower(&b.value.node, &inner)?;
                let pattern = let_pattern_to_pure_ir(&b.pattern, resolve, &mut inner)?;
                ir_bindings.push(PureLetBinding { pattern, value });
            }
            let body = Box::new(lower(&body.node, &inner)?);
            match expr {
                KExpr::Loop { .. } => PureExprIr::Loop {
                    bindings: ir_bindings,
                    body,
                },
                _ => PureExprIr::Let {
                    bindings: ir_bindings,
                    body,
                },
            }
        }
        KExpr::Recur(args) => PureExprIr::Recur {
            args: lower_all(args, locals)?,
        },
        KExpr::Coll {
            op,
            f,
            collection,
            init,
        } => {
            let params: Vec<String> = f.params.iter().map(|p| p.node.clone()).collect();
            let mut inner = locals.clone();
            inner.extend(params.iter().filter(|p| p.as_str() != "_").cloned());
            let body = Box::new(lower(&f.body.node, &inner)?);
            let collection = Box::new(lower(&collection.node, locals)?);
            PureExprIr::Coll {
                op: op.clone(),
                params,
                body,
                collection,
                init: match init {
                    Some(i) => Some(Box::new(lower(&i.node, locals)?)),
                    None => None,
                },
            }
        }
        KExpr::Control(Control::Try {
            body,
            error_var,
            handler,
        }) => {
            let body = Box::new(lower(&body.node, locals)?);
            let mut inner = locals.clone();
            if error_var.node != "_" {
                inner.insert(error_var.node.clone());
            }
            let handler = Box::new(lower(&handler.node, &inner)?);
            PureExprIr::Try {
                body,
                error_var: error_var.node.clone(),
                handler,
            }
        }
        other => {
            return Err(EffectfulInPureContext {
                form: kernel_form_name(other).unwrap_or("effectful form"),
            });
        }
    })
}

/// Lower a `let` pattern, adding the names it binds to `locals`.
pub fn let_pattern_to_pure_ir(
    pattern: &LetPattern<KExpr>,
    resolve: &ResolvePath<'_>,
    locals: &mut HashSet<String>,
) -> Result<PureLetPattern, EffectfulInPureContext> {
    Ok(match pattern {
        LetPattern::Wildcard(_) => PureLetPattern::Wildcard,
        LetPattern::Ident(s) => {
            if s.node != "_" {
                locals.insert(s.node.clone());
            }
            PureLetPattern::Ident {
                name: s.node.clone(),
            }
        }
        LetPattern::Keys {
            keys,
            defaults,
            as_name,
            ..
        } => {
            // Defaults see the scope before the pattern binds anything.
            let mut ir_defaults = BTreeMap::new();
            for (k, def_expr) in defaults {
                ir_defaults.insert(
                    k.clone(),
                    kernel_to_pure_ir(&def_expr.node, resolve, locals)?,
                );
            }
            if let Some(a) = as_name
                && a.node != "_"
            {
                locals.insert(a.node.clone());
            }
            let keys = keys
                .iter()
                .map(|k| {
                    if k.node != "_" {
                        locals.insert(k.node.clone());
                    }
                    k.node.clone()
                })
                .collect();
            PureLetPattern::Keys {
                keys,
                defaults: ir_defaults,
                as_name: as_name.as_ref().map(|a| a.node.clone()),
            }
        }
        LetPattern::Vector {
            items,
            rest,
            as_name,
            ..
        } => {
            let mut ir_items = Vec::with_capacity(items.len());
            for item in items {
                ir_items.push(let_pattern_to_pure_ir(item, resolve, locals)?);
            }
            let rest = match rest {
                Some(r) => Some(Box::new(let_pattern_to_pure_ir(r, resolve, locals)?)),
                None => None,
            };
            if let Some(a) = as_name
                && a.node != "_"
            {
                locals.insert(a.node.clone());
            }
            PureLetPattern::Vector {
                items: ir_items,
                rest,
                as_name: as_name.as_ref().map(|a| a.node.clone()),
            }
        }
    })
}

fn var_to_pure_ir(name: &str, resolve: &ResolvePath<'_>, locals: &HashSet<String>) -> PureExprIr {
    if locals.contains(name) {
        PureExprIr::Local {
            name: name.to_string(),
        }
    } else {
        resolve(name)
    }
}

/// `base` followed by a `get` per path segment: a numeric segment indexes a vector, any other is
/// a key.
pub fn get_chain(base: PureExprIr, segments: &[String]) -> PureExprIr {
    segments.iter().fold(base, |cur, seg| {
        let key = match seg.parse::<i64>() {
            Ok(idx) => PureExprIr::Lit {
                value: Value::from(idx),
            },
            Err(_) => PureExprIr::Kw { name: seg.clone() },
        };
        PureExprIr::Call {
            op: PureExprOp::Get,
            args: vec![cur, key],
        }
    })
}

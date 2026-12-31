// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A pure expression lowered to the IR the compiler compiles.
//!
//! Nothing here evaluates. An expression is evaluated in one place, a compiled module:
//! [`lower_pure_expr`] gives what `runtara-compiler`'s `pure::compile` takes.
//!
//! An [`EvalContext`] says how a free name reads. In a workflow `data`, `variables` and `run`
//! are references into the program's input. In form mode, for a schema field's
//! `:visible-when` and `:required-when`, any other name is a field of the form.

use std::collections::{BTreeMap, HashSet};

use serde_json::Value;

use crate::ast::{Expr, LispHelper};
use crate::pure_expr::{PureExprIr, PureLetBinding, PureLetPattern};
use crate::pure_ir::{expr_to_pure_ir_with_helpers, get_chain};

/// Lowering context for pure Runtara Lisp expressions.
#[derive(Debug, Clone, Default)]
pub struct EvalContext {
    pub locals: BTreeMap<String, Value>,
    /// When true (form-mode lowering), bare symbols also fall back to `data`.
    pub form_mode: bool,
}

impl EvalContext {
    /// Context for lowering workflow pure expressions.
    pub fn workflow() -> Self {
        Self {
            locals: BTreeMap::new(),
            form_mode: false,
        }
    }

    /// Context for lowering form / `SchemaField` `:visible-when` and `:required-when`.
    pub fn form() -> Self {
        Self {
            locals: BTreeMap::new(),
            form_mode: true,
        }
    }

    pub fn with_local(mut self, name: impl Into<String>, value: Value) -> Self {
        self.locals.insert(name.into(), value);
        self
    }
}

/// Why an expression has no pure IR.
#[derive(Debug, Clone, PartialEq)]
pub enum EvalError {
    /// The expression holds a form that is not pure: its name.
    EffectfulExpression(&'static str),
}

impl std::fmt::Display for EvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EffectfulExpression(kind) => {
                write!(
                    f,
                    "effectful form `{kind}` is not allowed in a pure expression"
                )
            }
        }
    }
}

impl std::error::Error for EvalError {}

/// Lower a pure expression to the IR the compiler compiles. The context decides how a free name reads: `data`, `variables` and `run`
/// are references, by those names, into what the expression is evaluated against.
pub fn lower_pure_expr(expr: &Expr, ctx: &EvalContext) -> Result<PureExprIr, EvalError> {
    lower_pure_expr_with_helpers(expr, &[], ctx)
}

/// Lower a pure expression to the IR, inlining calls to `helpers`.
pub fn lower_pure_expr_with_helpers(
    expr: &Expr,
    helpers: &[LispHelper],
    ctx: &EvalContext,
) -> Result<PureExprIr, EvalError> {
    let locals: HashSet<String> = ctx.locals.keys().cloned().collect();
    let resolve = |name: &str| resolve_root(name, ctx);
    let body = expr_to_pure_ir_with_helpers(expr, helpers, &resolve, &locals)
        .map_err(|e| EvalError::EffectfulExpression(e.form))?;
    if ctx.locals.is_empty() {
        return Ok(body);
    }
    let bindings = ctx
        .locals
        .iter()
        .map(|(name, value)| PureLetBinding {
            pattern: PureLetPattern::Ident { name: name.clone() },
            value: PureExprIr::Lit {
                value: value.clone(),
            },
        })
        .collect();
    Ok(PureExprIr::Let {
        bindings,
        body: Box::new(body),
    })
}

/// A free name: `data`, `variables` or `run` (in form mode any other name is a form field).
fn resolve_root(name: &str, ctx: &EvalContext) -> PureExprIr {
    let data = || PureExprIr::Ref {
        path: "data".to_string(),
    };
    match name {
        "data" => data(),
        "form" if ctx.form_mode => data(),
        "variables" | "run" if !ctx.form_mode => PureExprIr::Ref {
            path: name.to_string(),
        },
        other if ctx.form_mode => get_chain(data(), &[other.to_string()]),
        _ => PureExprIr::Lit { value: Value::Null },
    }
}

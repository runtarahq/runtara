// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Strict pure expression evaluator for the language.
//!
//! Used for client-side form/schema predicates (`:visible-when`, `:required-when`),
//! workflow pure expressions, REPL evaluation, and conformance testing.
//! - Truthiness: `nil` and `false` are falsy; everything else is truthy.
//! - Equality (`=`, `not=`) is strict on JSON types (`"5" != 5`, `true != 1`).
//! - Ordering (`<`, `<=`, `>`, `>=`) is multi-arity (`(<= 1 x 10)`)
//!   and compares only number-to-number or string-to-string.
//! - Effectful forms are rejected explicitly with [`EvalError::EffectfulExpression`].

use std::collections::{BTreeMap, HashSet};

use serde_json::{Map, Value};

use super::ast::{Expr, PathExpr, SchemaCondition};
use super::pure_ir::{expr_to_pure_ir, get_chain};
use crate::pure_expr::{PureExprIr, eval_pure_ir};

/// Evaluation context for pure Runtara Lisp expressions.
#[derive(Debug, Clone, Default)]
pub struct EvalContext {
    pub data: Value,
    pub variables: Value,
    pub run: Value,
    pub locals: BTreeMap<String, Value>,
    /// When true (legacy form-mode evaluation), bare symbols also fall back to `data`.
    pub form_mode: bool,
}

impl EvalContext {
    /// Context for evaluating workflow pure expressions.
    pub fn workflow(data: Value, variables: Value, run: Value) -> Self {
        Self {
            data,
            variables,
            run,
            locals: BTreeMap::new(),
            form_mode: false,
        }
    }

    /// Context for evaluating form / `SchemaField` `:visible-when` and `:required-when`.
    pub fn form(form_data: Value) -> Self {
        Self {
            data: form_data,
            variables: Value::Object(Map::new()),
            run: Value::Object(Map::new()),
            locals: BTreeMap::new(),
            form_mode: true,
        }
    }

    pub fn with_local(mut self, name: impl Into<String>, value: Value) -> Self {
        self.locals.insert(name.into(), value);
        self
    }
}

/// Errors returned by [`eval_pure_expr`].
#[derive(Debug, Clone, PartialEq)]
pub enum EvalError {
    EffectfulExpression(&'static str),
    NotAnArray {
        op: &'static str,
        got: &'static str,
    },
    TypeError {
        op: &'static str,
        expected: &'static str,
        got: &'static str,
    },
    IndexOutOfBounds {
        op: &'static str,
        index: i64,
        len: usize,
    },
    DivisionByZero,
    NonFiniteNumber {
        op: &'static str,
    },
    Invalid {
        op: &'static str,
        message: String,
    },
}

impl From<crate::pure_expr::PureExprError> for EvalError {
    fn from(err: crate::pure_expr::PureExprError) -> Self {
        match err {
            crate::pure_expr::PureExprError::TypeError {
                op,
                expected: "an array or nil" | "a collection or nil",
                got,
            } => Self::NotAnArray { op, got },
            crate::pure_expr::PureExprError::TypeError { op, expected, got } => {
                Self::TypeError { op, expected, got }
            }
            crate::pure_expr::PureExprError::IndexOutOfBounds { op, index, len } => {
                Self::IndexOutOfBounds { op, index, len }
            }
            crate::pure_expr::PureExprError::DivisionByZero => Self::DivisionByZero,
            crate::pure_expr::PureExprError::NonFiniteNumber { op } => Self::NonFiniteNumber { op },
            crate::pure_expr::PureExprError::Invalid { op, message } => {
                Self::Invalid { op, message }
            }
        }
    }
}

impl std::fmt::Display for EvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EffectfulExpression(kind) => {
                write!(
                    f,
                    "effectful form `{kind}` cannot be evaluated in a pure context"
                )
            }
            Self::NotAnArray { op, got } => {
                write!(f, "`{op}` expected an array or nil, got {got}")
            }
            Self::TypeError { op, expected, got } => {
                write!(f, "`{op}` expected {expected}, got {got}")
            }
            Self::IndexOutOfBounds { op, index, len } => {
                write!(f, "`{op}` index {index} out of bounds for length {len}")
            }
            Self::DivisionByZero => write!(f, "division by zero"),
            Self::NonFiniteNumber { op } => {
                write!(f, "`{op}` produced a non-finite number")
            }
            Self::Invalid { op, message } => write!(f, "`{op}`: {message}"),
        }
    }
}

impl std::error::Error for EvalError {}

/// Evaluate a schema field `:visible-when` / `:required-when` predicate `(fn [form] ...)`.
pub fn eval_schema_condition(cond: &SchemaCondition, form_data: Value) -> Result<bool, EvalError> {
    let ctx = EvalContext::form(form_data.clone()).with_local(&cond.param.node, form_data);
    eval_condition(&cond.body.node, &ctx)
}

/// Evaluate a pure expression to a JSON value.
///
/// The expression is lowered to [`crate::pure_expr::PureExprIr`] and evaluated by
/// [`crate::pure_expr::eval_pure_ir`]: the same lowering and the same evaluator compiled
/// workflows use, so a value seen here is the value a run produces.
pub fn eval_pure_expr(expr: &Expr, ctx: &EvalContext) -> Result<Value, EvalError> {
    let locals: HashSet<String> = ctx.locals.keys().cloned().collect();
    let resolve = |p: &PathExpr| resolve_root(p, ctx);
    let ir = expr_to_pure_ir(expr, &resolve, &locals)
        .map_err(|e| EvalError::EffectfulExpression(e.form))?;
    let resolve_ref = |path: &str| match path {
        "data" => ctx.data.clone(),
        "variables" => ctx.variables.clone(),
        "run" => ctx.run.clone(),
        _ => Value::Null,
    };
    Ok(eval_pure_ir(&ir, &resolve_ref, &ctx.locals)?)
}

/// Evaluate a pure expression as a boolean condition (truthiness).
pub fn eval_condition(expr: &Expr, ctx: &EvalContext) -> Result<bool, EvalError> {
    Ok(is_truthy(&eval_pure_expr(expr, ctx)?))
}

/// A free name: `data`, `variables` or `run` (in form mode any other name is a form field).
fn resolve_root(path: &PathExpr, ctx: &EvalContext) -> PureExprIr {
    let data = || PureExprIr::Ref {
        path: "data".to_string(),
    };
    let base = match path.root.as_str() {
        "data" => data(),
        "form" if ctx.form_mode => data(),
        "variables" | "run" if !ctx.form_mode => PureExprIr::Ref {
            path: path.root.clone(),
        },
        other if ctx.form_mode => get_chain(data(), &[other.to_string()]),
        _ => PureExprIr::Lit { value: Value::Null },
    };
    get_chain(base, &path.segments)
}

pub use crate::pure_expr::{is_truthy, strict_equal, strict_ordering};

// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Clean-room, deterministic pure expression IR and evaluator shared by
//! `runtara-dsl` (REPL / browser validator) and `runtara-workflow-stdlib`
//! (direct-emitted `workflow.wasm` components).
//!
//! Zero host or runtime dependencies beyond `serde` and `serde_json`.
//! Semantics on JSON values:
//! - Truthiness: only `null` and `false` are falsy.
//! - Equality (`=` / `not=`): strict on JSON types (`"5" != 5`, `true != 1`),
//!   numeric comparison within `f64::EPSILON`.
//! - Ordering (`<`, `<=`, `>`, `>=`): multi-arity, number-to-number or
//!   string-to-string only.
//! - Arithmetic (`+`, `-`, `*`, `/`, `quot`, `mod`, `rem`, `inc`, `dec`, `min`,
//!   `max`): preserves exact `i64` when all operands are integers and result fits
//!   without overflow; uses finite `f64` otherwise and rejects division by zero
//!   or non-finite results cleanly.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

/// Pure operator supported in [`PureExprIr`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum PureExprOp {
    // Boolean & comparison
    Not,
    Eq,
    Ne,
    Lt,
    Lte,
    Gt,
    Gte,
    // Strings & predicates
    Str,
    StartsWith,
    EndsWith,
    Includes,
    StrTrim,
    StrLowerCase,
    StrUpperCase,
    StrJoin,
    StrSplit,
    StrReplace,
    StrBlank,
    Contains,
    Empty,
    Count,
    Some,
    NilPred,
    // Lookups & coercions
    Get,
    GetIn,
    ParseLong,
    ParseDouble,
    ParseBoolean,
    Boolean,
    StringPred,
    NumberPred,
    BooleanPred,
    MapPred,
    VectorPred,
    // Map & vector transforms
    Assoc,
    AssocIn,
    Dissoc,
    Merge,
    SelectKeys,
    Conj,
    Concat,
    Keys,
    Vals,
    // Pure sequence / vector basics
    Last,
    Rest,
    Nth,
    Take,
    Drop,
    Distinct,
    Reverse,
    Flatten,
    Range,
    Subs,
    Compare,
    // Arithmetic & numeric predicates
    Add,
    Sub,
    Mul,
    Div,
    Quot,
    Mod,
    Rem,
    Inc,
    Dec,
    Min,
    Max,
    Abs,
    ZeroPred,
    PosPred,
    NegPred,
    EvenPred,
    OddPred,
    IntCast,
    DoubleCast,
    // `runtara.math`
    MathRound,
    MathFloor,
    MathCeil,
    MathPow,
    MathSqrt,
    // `runtara.time`
    TimeParse,
    TimeFormatIso,
    TimeFormat,
    TimePlus,
    TimeBetween,
    TimeRound,
    TimeField,
    // Derivations of a journaled random value (internal: `wf/rand`,
    // `wf/rand-int`, `wf/random-uuid` lower to a Journal step recording 128
    // random bits as a 32-hex-digit string, then one of these).
    JournalRandDouble,
    JournalRandInt,
    JournalRandomUuid,
    // Core functions, on language values (see `pure_eval`)
    First,
    Second,
    #[serde(rename = "==")]
    NumEq,
    PrStr,
    NoMatchingClause,
    Deref,
    SetPred,
    CollPred,
    IntegerPred,
    IntPred,
    DoublePred,
    Name,
    KeywordFn,
    SetFn,
    VecFn,
}

/// Left-hand binding pattern inside [`PureExprIr::Let`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PureLetPattern {
    Wildcard,
    Ident {
        name: String,
    },
    Keys {
        keys: Vec<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        defaults: BTreeMap<String, PureExprIr>,
    },
    Vector {
        #[cfg_attr(feature = "utoipa", schema(no_recursion))]
        items: Vec<PureLetPattern>,
        #[cfg_attr(feature = "utoipa", schema(no_recursion))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rest: Option<Box<PureLetPattern>>,
    },
}

impl PureLetPattern {
    fn collect_refs_into<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            Self::Wildcard | Self::Ident { .. } => {}
            Self::Keys { defaults, .. } => {
                for def in defaults.values() {
                    def.collect_refs_into(out);
                }
            }
            Self::Vector { items, rest } => {
                for item in items {
                    item.collect_refs_into(out);
                }
                if let Some(r) = rest {
                    r.collect_refs_into(out);
                }
            }
        }
    }
}

/// Binding entry inside [`PureExprIr::Let`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PureLetBinding {
    pub pattern: PureLetPattern,
    pub value: PureExprIr,
}

/// A pure higher-order collection op: what [`PureExprIr::Coll`] does with its function.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "name", rename_all = "camelCase")]
pub enum CollOp {
    Filter,
    GroupBy,
    /// `mapv`, or `map` when `lazy` is set: both give a vector; the flag keeps how it was
    /// written, for formatting.
    Mapv {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        lazy: bool,
    },
    /// `map-indexed`; `vector` when it was written wrapped in `vec` (it gives a vector either
    /// way; the flag is for formatting).
    MapIndexed {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        vector: bool,
    },
    Mapcat,
    Some,
    Every,
    SortBy,
    /// `reduce`; `empty_identity` is the result for an empty collection without `init`, when
    /// the reducing function is a built-in op with one.
    Reduce {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        empty_identity: Option<Value>,
    },
}

impl CollOp {
    /// The function this op is, as errors name it.
    pub fn symbol(&self) -> &'static str {
        match self {
            Self::Filter => "filter",
            Self::GroupBy => "group-by",
            Self::Mapv { .. } => "map",
            Self::MapIndexed { .. } => "map-indexed",
            Self::Mapcat => "mapcat",
            Self::Some => "some",
            Self::Every => "every?",
            Self::SortBy => "sort-by",
            Self::Reduce { .. } => "reduce",
        }
    }
}

/// Canonical, span-free, deterministic pure expression IR embedded in
/// direct-wasm manifests (`{"valueType": "expr", "expr": ...}` and
/// `{"type": "pureExpr", "expr": ...}`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PureExprIr {
    /// Constant JSON literal (`null`, `bool`, `number`, `string`, etc.).
    Lit { value: Value },
    /// Keyword literal; `name` is its text without the colon (`ns/name` or `name`).
    Kw { name: String },
    /// Big integer literal (`digits` with an optional sign).
    Big { digits: String },
    /// Workflow scope reference path resolved against the runtime source
    /// (`data.x`, `variables.env`, `steps.foo.outputs.bar`, `item.qty`, `loop.outputs`).
    Ref { path: String },
    /// Lexically bound local variable (`let`, `filter`, `group-by`).
    Local { name: String },
    /// Ordered JSON array constructor.
    Vector { items: Vec<PureExprIr> },
    /// Set literal constructor (evaluated as array; used with `contains?`).
    Set { items: Vec<PureExprIr> },
    /// Map with string keys (`name` → value), as the compiler builds them.
    Map {
        entries: BTreeMap<String, PureExprIr>,
    },
    /// Map literal: keys of any kind, in source order.
    Entries {
        entries: Vec<(PureExprIr, PureExprIr)>,
    },
    /// Keyword lookup `(:key target default?)`.
    GetKey {
        key: String,
        target: Box<PureExprIr>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<Box<PureExprIr>>,
    },
    /// Pure operator invocation.
    Call {
        op: PureExprOp,
        args: Vec<PureExprIr>,
    },
    /// A higher-order collection op `(op (fn [params] body) init? collection)`: `filter`,
    /// `mapv`, `reduce` and the rest. The parameters are `[item]`, except `map-indexed`'s
    /// (`[index item]`) and `reduce`'s (`[acc item]`); `init` is `reduce`'s initial value.
    Coll {
        op: CollOp,
        params: Vec<String>,
        body: Box<PureExprIr>,
        collection: Box<PureExprIr>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        init: Option<Box<PureExprIr>>,
    },
    /// Lexical `let` bindings.
    Let {
        bindings: Vec<PureLetBinding>,
        body: Box<PureExprIr>,
    },
    /// Conditional `(if cond then else?)`.
    If {
        cond: Box<PureExprIr>,
        then_branch: Box<PureExprIr>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        else_branch: Option<Box<PureExprIr>>,
    },
}

impl PureExprIr {
    /// Collect every scope reference path referenced anywhere inside this IR tree.
    pub fn collect_references(&self) -> Vec<&str> {
        let mut out = Vec::new();
        self.collect_refs_into(&mut out);
        out
    }

    /// Whether this IR tree references any scope path (`data.*`, `steps.*`, etc.).
    pub fn has_references(&self) -> bool {
        !self.collect_references().is_empty()
    }

    fn collect_refs_into<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            Self::Lit { .. } | Self::Kw { .. } | Self::Big { .. } | Self::Local { .. } => {}
            Self::Ref { path } => out.push(path.as_str()),
            Self::Vector { items } | Self::Set { items } => {
                for item in items {
                    item.collect_refs_into(out);
                }
            }
            Self::Map { entries } => {
                for val in entries.values() {
                    val.collect_refs_into(out);
                }
            }
            Self::Entries { entries } => {
                for (k, val) in entries {
                    k.collect_refs_into(out);
                    val.collect_refs_into(out);
                }
            }
            Self::GetKey {
                target, default, ..
            } => {
                target.collect_refs_into(out);
                if let Some(def) = default {
                    def.collect_refs_into(out);
                }
            }
            Self::Call { args, .. } => {
                for a in args {
                    a.collect_refs_into(out);
                }
            }
            Self::Coll {
                body,
                collection,
                init,
                ..
            } => {
                if let Some(i) = init {
                    i.collect_refs_into(out);
                }
                collection.collect_refs_into(out);
                body.collect_refs_into(out);
            }
            Self::Let { bindings, body } => {
                for b in bindings {
                    b.pattern.collect_refs_into(out);
                    b.value.collect_refs_into(out);
                }
                body.collect_refs_into(out);
            }
            Self::If {
                cond,
                then_branch,
                else_branch,
            } => {
                cond.collect_refs_into(out);
                then_branch.collect_refs_into(out);
                if let Some(el) = else_branch {
                    el.collect_refs_into(out);
                }
            }
        }
    }
}

/// Errors produced during pure expression evaluation.
#[derive(Debug, Clone, PartialEq)]
pub enum PureExprError {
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
    /// A well-typed argument the operation cannot use (unknown time zone,
    /// unit or pattern; a result out of range).
    Invalid {
        op: &'static str,
        message: String,
    },
}

impl std::fmt::Display for PureExprError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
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

impl std::error::Error for PureExprError {}

/// Evaluate a [`PureExprIr`] tree with a caller-supplied scope path resolver.
///
/// The evaluation computes on language values ([`crate::pure_value::RValue`]): references and
/// `locals` are decoded from JSON by the boundary rule, and the result is encoded back.
pub fn eval_pure_ir(
    expr: &PureExprIr,
    resolve_ref: &dyn Fn(&str) -> Value,
    locals: &BTreeMap<String, Value>,
) -> Result<Value, PureExprError> {
    let locals = locals
        .iter()
        .map(|(k, v)| {
            crate::pure_value::decode(v)
                .map(|d| (k.clone(), d))
                .map_err(|e| PureExprError::Invalid {
                    op: "input",
                    message: e.0,
                })
        })
        .collect::<Result<_, _>>()?;
    let value = crate::pure_eval::eval(expr, resolve_ref, &locals)?;
    crate::pure_value::encode(&value).map_err(|e| PureExprError::Invalid {
        op: "result",
        message: e.0,
    })
}

/// [`eval_pure_ir`] for a value handed on to another step: the result is
/// [`crate::pure_value::carry`]'d, so a value JSON would change (a keyword, a set, a list, map
/// key order) reaches the next step as it was.
pub fn eval_pure_ir_carried(
    expr: &PureExprIr,
    resolve_ref: &dyn Fn(&str) -> Value,
    locals: &BTreeMap<String, Value>,
) -> Result<Value, PureExprError> {
    let locals = locals
        .iter()
        .map(|(k, v)| {
            crate::pure_value::decode(v)
                .map(|d| (k.clone(), d))
                .map_err(|e| PureExprError::Invalid {
                    op: "input",
                    message: e.0,
                })
        })
        .collect::<Result<_, _>>()?;
    let value = crate::pure_eval::eval(expr, resolve_ref, &locals)?;
    crate::pure_value::carry(&value).map_err(|e| PureExprError::Invalid {
        op: "result",
        message: e.0,
    })
}

/// Evaluate any eager (non-short-circuiting) [`PureExprOp`] on already-evaluated
/// JSON arguments. Shared directly by `runtara-dsl::lisp::eval` and [`eval_pure_ir`].
pub fn eval_eager_op(op: PureExprOp, vals: &[Value]) -> Result<Value, PureExprError> {
    match op {
        PureExprOp::Not => Ok(Value::Bool(!vals.first().is_some_and(is_truthy))),
        PureExprOp::Eq => {
            if vals.len() < 2 {
                return Ok(Value::Bool(true));
            }
            let first = &vals[0];
            Ok(Value::Bool(
                vals[1..].iter().all(|v| strict_equal(first, v)),
            ))
        }
        PureExprOp::Ne => {
            if vals.len() < 2 {
                return Ok(Value::Bool(false));
            }
            let first = &vals[0];
            Ok(Value::Bool(
                vals[1..].iter().any(|v| !strict_equal(first, v)),
            ))
        }
        PureExprOp::Lt => Ok(Value::Bool(chain_ordering(vals, |o| o == Ordering::Less))),
        PureExprOp::Lte => Ok(Value::Bool(chain_ordering(vals, |o| {
            matches!(o, Ordering::Less | Ordering::Equal)
        }))),
        PureExprOp::Gt => Ok(Value::Bool(chain_ordering(vals, |o| {
            o == Ordering::Greater
        }))),
        PureExprOp::Gte => Ok(Value::Bool(chain_ordering(vals, |o| {
            matches!(o, Ordering::Greater | Ordering::Equal)
        }))),
        PureExprOp::Str => {
            let mut out = String::new();
            for v in vals {
                match v {
                    Value::Null => {}
                    Value::String(s) => out.push_str(s),
                    Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
                    Value::Number(n) => out.push_str(&n.to_string()),
                    other => out.push_str(&other.to_string()),
                }
            }
            Ok(Value::String(out))
        }
        PureExprOp::StartsWith => Ok(Value::Bool(
            match (
                vals.first().and_then(Value::as_str),
                vals.get(1).and_then(Value::as_str),
            ) {
                (Some(s), Some(p)) => s.starts_with(p),
                _ => false,
            },
        )),
        PureExprOp::EndsWith => Ok(Value::Bool(
            match (
                vals.first().and_then(Value::as_str),
                vals.get(1).and_then(Value::as_str),
            ) {
                (Some(s), Some(p)) => s.ends_with(p),
                _ => false,
            },
        )),
        PureExprOp::Includes => Ok(Value::Bool(
            match (
                vals.first().and_then(Value::as_str),
                vals.get(1).and_then(Value::as_str),
            ) {
                (Some(h), Some(n)) => h.contains(n),
                _ => false,
            },
        )),
        PureExprOp::Contains => {
            let Some(coll) = vals.first() else {
                return Ok(Value::Bool(false));
            };
            let Some(key) = vals.get(1) else {
                return Ok(Value::Bool(false));
            };
            // A set is a JSON array at run time, so `contains?` on an array is
            // membership wherever the set came from (a literal, a `let`, config,
            // `(set xs)`). Deliberately not an index check on vectors.
            Ok(Value::Bool(match (coll, key) {
                (Value::Object(map), Value::String(k)) => map.contains_key(k),
                (Value::Array(arr), needle) => arr.iter().any(|v| strict_equal(v, needle)),
                _ => false,
            }))
        }
        PureExprOp::Empty => Ok(Value::Bool(match vals.first() {
            None | Some(Value::Null) => true,
            Some(Value::String(s)) => s.is_empty(),
            Some(Value::Array(a)) => a.is_empty(),
            Some(Value::Object(o)) => o.is_empty(),
            _ => false,
        })),
        PureExprOp::Count => {
            let len: u64 = match vals.first() {
                None | Some(Value::Null) => 0,
                Some(Value::String(s)) => s.chars().count() as u64,
                Some(Value::Array(a)) => a.len() as u64,
                Some(Value::Object(o)) => o.len() as u64,
                _ => 0,
            };
            Ok(Value::from(len))
        }
        PureExprOp::Some => Ok(Value::Bool(vals.first().is_some_and(|v| !v.is_null()))),
        PureExprOp::NilPred => Ok(Value::Bool(vals.first().is_none_or(Value::is_null))),
        PureExprOp::Get => {
            let Some(coll) = vals.first() else {
                return Ok(Value::Null);
            };
            let Some(key) = vals.get(1) else {
                return Ok(Value::Null);
            };
            if let Some(found) = get_one(coll, key) {
                Ok(found.clone())
            } else if let Some(def) = vals.get(2) {
                Ok(def.clone())
            } else {
                Ok(Value::Null)
            }
        }
        PureExprOp::GetIn => {
            let Some(coll) = vals.first() else {
                return Ok(Value::Null);
            };
            let Some(steps) = vals.get(1).and_then(Value::as_array) else {
                return Ok(vals.get(2).cloned().unwrap_or(Value::Null));
            };
            let mut cursor = coll;
            for step in steps {
                let Some(next) = get_one(cursor, step) else {
                    return Ok(vals.get(2).cloned().unwrap_or(Value::Null));
                };
                cursor = next;
            }
            Ok(cursor.clone())
        }
        PureExprOp::ParseLong => Ok(vals
            .first()
            .and_then(Value::as_str)
            .and_then(|s| s.trim().parse::<i64>().ok())
            .map(Value::from)
            .unwrap_or(Value::Null)),
        PureExprOp::ParseDouble => Ok(vals
            .first()
            .and_then(Value::as_str)
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|f| f.is_finite())
            .and_then(Number::from_f64)
            .map(Value::Number)
            .unwrap_or(Value::Null)),
        PureExprOp::ParseBoolean => Ok(match vals.first().and_then(Value::as_str) {
            Some("true") => Value::Bool(true),
            Some("false") => Value::Bool(false),
            _ => Value::Null,
        }),
        PureExprOp::Boolean => Ok(Value::Bool(vals.first().is_some_and(is_truthy))),
        PureExprOp::StringPred => Ok(Value::Bool(matches!(vals.first(), Some(Value::String(_))))),
        PureExprOp::NumberPred => Ok(Value::Bool(matches!(vals.first(), Some(Value::Number(_))))),
        PureExprOp::BooleanPred => Ok(Value::Bool(matches!(vals.first(), Some(Value::Bool(_))))),
        PureExprOp::MapPred => Ok(Value::Bool(matches!(vals.first(), Some(Value::Object(_))))),
        PureExprOp::VectorPred => Ok(Value::Bool(matches!(vals.first(), Some(Value::Array(_))))),
        PureExprOp::StrTrim => eval_str_unary(vals, "str/trim", |s| s.trim().to_string()),
        PureExprOp::StrLowerCase => eval_str_unary(vals, "str/lower-case", str::to_lowercase),
        PureExprOp::StrUpperCase => eval_str_unary(vals, "str/upper-case", str::to_uppercase),
        PureExprOp::StrBlank => eval_str_blank(vals),
        PureExprOp::StrJoin => eval_str_join(vals),
        PureExprOp::StrSplit => eval_str_split(vals),
        PureExprOp::StrReplace => eval_str_replace(vals),
        PureExprOp::Assoc => eval_assoc(vals),
        PureExprOp::AssocIn => eval_assoc_in(vals),
        PureExprOp::Dissoc => eval_dissoc(vals),
        PureExprOp::Merge => eval_merge(vals),
        PureExprOp::SelectKeys => eval_select_keys(vals),
        PureExprOp::Conj => eval_conj(vals),
        PureExprOp::Concat => eval_concat(vals),
        PureExprOp::Keys => eval_keys(vals),
        PureExprOp::Vals => eval_vals(vals),
        PureExprOp::Last => eval_last(vals),
        PureExprOp::Rest => eval_rest(vals),
        PureExprOp::Nth => eval_nth(vals),
        PureExprOp::Take => eval_take(vals),
        PureExprOp::Drop => eval_drop(vals),
        PureExprOp::Distinct => eval_distinct(vals),
        PureExprOp::Reverse => eval_reverse(vals),
        PureExprOp::Flatten => eval_flatten(vals),
        PureExprOp::Range => eval_range(vals),
        PureExprOp::Subs => eval_subs(vals),
        PureExprOp::Compare => eval_compare(vals),
        PureExprOp::Add => eval_add(vals),
        PureExprOp::Sub => eval_sub(vals),
        PureExprOp::Mul => eval_mul(vals),
        PureExprOp::Div => eval_div(vals),
        PureExprOp::Quot => eval_quot(vals),
        PureExprOp::Mod => eval_mod(vals),
        PureExprOp::Rem => eval_rem(vals),
        PureExprOp::Inc => eval_inc_dec(vals, 1, "inc"),
        PureExprOp::Dec => eval_inc_dec(vals, -1, "dec"),
        PureExprOp::Min => eval_min_max(vals, true),
        PureExprOp::Max => eval_min_max(vals, false),
        PureExprOp::Abs => eval_abs(vals),
        PureExprOp::ZeroPred => eval_num_pred(vals, "zero?", |n| n.as_f64() == 0.0),
        PureExprOp::PosPred => eval_num_pred(vals, "pos?", |n| n.as_f64() > 0.0),
        PureExprOp::NegPred => eval_num_pred(vals, "neg?", |n| n.as_f64() < 0.0),
        PureExprOp::EvenPred => eval_int_parity(vals, "even?", 0),
        PureExprOp::OddPred => eval_int_parity(vals, "odd?", 1),
        PureExprOp::IntCast => eval_int_cast(vals),
        PureExprOp::DoubleCast => eval_double_cast(vals),
        PureExprOp::MathRound => eval_math_round(vals),
        PureExprOp::MathFloor => eval_math_unary(vals, "math/floor", f64::floor),
        PureExprOp::MathCeil => eval_math_unary(vals, "math/ceil", f64::ceil),
        PureExprOp::MathSqrt => eval_math_unary(vals, "math/sqrt", f64::sqrt),
        PureExprOp::MathPow => {
            let base = Num::from_value(&vals[0], "math/pow")?.as_f64();
            let exp = Num::from_value(&vals[1], "math/pow")?.as_f64();
            Num::Float(base.powf(exp)).into_value("math/pow")
        }
        PureExprOp::TimeParse => crate::pure_time::parse(vals),
        PureExprOp::TimeFormatIso => crate::pure_time::format_iso(vals),
        PureExprOp::TimeFormat => crate::pure_time::format(vals),
        PureExprOp::TimePlus => crate::pure_time::plus(vals),
        PureExprOp::TimeBetween => crate::pure_time::between(vals),
        PureExprOp::TimeRound => crate::pure_time::round(vals),
        PureExprOp::TimeField => crate::pure_time::field(vals),
        PureExprOp::JournalRandDouble => {
            let (hi, _) = journal_bits(vals, "wf/rand")?;
            // 53 random bits scaled into [0, 1).
            Num::Float((hi >> 11) as f64 * (1.0 / (1u64 << 53) as f64)).into_value("wf/rand")
        }
        PureExprOp::JournalRandInt => {
            let (hi, _) = journal_bits(vals, "wf/rand-int")?;
            let n = vals
                .get(1)
                .and_then(as_exact_i64)
                .ok_or(PureExprError::TypeError {
                    op: "wf/rand-int",
                    expected: "an integer bound",
                    got: vals.get(1).map_or("nil", value_type_name),
                })?;
            if n <= 0 {
                return Err(PureExprError::Invalid {
                    op: "wf/rand-int",
                    message: format!("bound must be positive, got {n}"),
                });
            }
            // Lemire's multiply-shift: bias at most n / 2^64.
            Ok(Value::from(((u128::from(hi) * n as u128) >> 64) as i64))
        }
        PureExprOp::JournalRandomUuid => {
            let (hi, lo) = journal_bits(vals, "wf/random-uuid")?;
            let hi = (hi & 0xffff_ffff_ffff_0fff) | 0x0000_0000_0000_4000; // version 4
            let lo = (lo & 0x3fff_ffff_ffff_ffff) | 0x8000_0000_0000_0000; // RFC 4122 variant
            Ok(Value::String(format!(
                "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
                hi >> 32,
                (hi >> 16) & 0xffff,
                hi & 0xffff,
                lo >> 48,
                lo & 0xffff_ffff_ffff
            )))
        }
        PureExprOp::First
        | PureExprOp::Second
        | PureExprOp::NumEq
        | PureExprOp::PrStr
        | PureExprOp::NoMatchingClause
        | PureExprOp::Deref
        | PureExprOp::SetPred
        | PureExprOp::CollPred
        | PureExprOp::IntegerPred
        | PureExprOp::IntPred
        | PureExprOp::DoublePred
        | PureExprOp::Name
        | PureExprOp::KeywordFn
        | PureExprOp::SetFn
        | PureExprOp::VecFn => Err(PureExprError::Invalid {
            op: "eval",
            message: "evaluated on language values only (pure_eval)".to_string(),
        }),
    }
}

fn expect_array_or_nil(val: Value, op: &'static str) -> Result<Vec<Value>, PureExprError> {
    match val {
        Value::Null => Ok(Vec::new()),
        Value::Array(arr) => Ok(arr),
        other => Err(PureExprError::TypeError {
            op,
            expected: "an array or nil",
            got: value_type_name(&other),
        }),
    }
}

// ============================================================================
// Map & Vector Transforms (Exact Semantics on JSON)
// ============================================================================

fn eval_assoc(vals: &[Value]) -> Result<Value, PureExprError> {
    if vals.len() < 3 || !(vals.len() - 1).is_multiple_of(2) {
        return Err(PureExprError::TypeError {
            op: "assoc",
            expected: "a collection followed by key/value pairs",
            got: "invalid argument count",
        });
    }
    match &vals[0] {
        Value::Null | Value::Object(_) => {
            let mut map = match &vals[0] {
                Value::Object(m) => m.clone(),
                _ => Map::new(),
            };
            for [key, val] in vals[1..].as_chunks::<2>().0 {
                let Some(k) = key.as_str() else {
                    return Err(PureExprError::TypeError {
                        op: "assoc",
                        expected: "a keyword or string map key",
                        got: value_type_name(key),
                    });
                };
                map.insert(k.to_string(), val.clone());
            }
            Ok(Value::Object(map))
        }
        Value::Array(arr) => {
            let mut out = arr.clone();
            for [idx_val, val] in vals[1..].as_chunks::<2>().0 {
                let Some(idx) = as_exact_i64(idx_val) else {
                    return Err(PureExprError::TypeError {
                        op: "assoc",
                        expected: "an integer vector index",
                        got: value_type_name(idx_val),
                    });
                };
                if idx < 0 || (idx as usize) > out.len() {
                    return Err(PureExprError::IndexOutOfBounds {
                        op: "assoc",
                        index: idx,
                        len: out.len(),
                    });
                }
                let u = idx as usize;
                if u == out.len() {
                    out.push(val.clone());
                } else {
                    out[u] = val.clone();
                }
            }
            Ok(Value::Array(out))
        }
        other => Err(PureExprError::TypeError {
            op: "assoc",
            expected: "a map, vector, or nil",
            got: value_type_name(other),
        }),
    }
}

fn eval_dissoc(vals: &[Value]) -> Result<Value, PureExprError> {
    let Some(first) = vals.first() else {
        return Ok(Value::Null);
    };
    match first {
        Value::Null => Ok(Value::Null),
        Value::Object(m) => {
            let mut out = m.clone();
            for k in &vals[1..] {
                if let Some(key) = k.as_str() {
                    out.remove(key);
                }
            }
            Ok(Value::Object(out))
        }
        other => Err(PureExprError::TypeError {
            op: "dissoc",
            expected: "a map or nil",
            got: value_type_name(other),
        }),
    }
}

fn eval_merge(vals: &[Value]) -> Result<Value, PureExprError> {
    let mut out: Option<Map<String, Value>> = None;
    for v in vals {
        match v {
            Value::Null => {}
            Value::Object(m) => {
                let target = out.get_or_insert_with(Map::new);
                for (k, val) in m {
                    target.insert(k.clone(), val.clone());
                }
            }
            other => {
                return Err(PureExprError::TypeError {
                    op: "merge",
                    expected: "a map or nil",
                    got: value_type_name(other),
                });
            }
        }
    }
    Ok(out.map(Value::Object).unwrap_or(Value::Null))
}

fn eval_select_keys(vals: &[Value]) -> Result<Value, PureExprError> {
    let target = vals.first().unwrap_or(&Value::Null);
    let keys = vals.get(1).unwrap_or(&Value::Null);
    let key_list = match keys {
        Value::Null => return Ok(Value::Object(Map::new())),
        Value::Array(arr) => arr,
        other => {
            return Err(PureExprError::TypeError {
                op: "select-keys",
                expected: "a vector or set of keys",
                got: value_type_name(other),
            });
        }
    };
    let map = match target {
        Value::Null => return Ok(Value::Object(Map::new())),
        Value::Object(m) => m,
        other => {
            return Err(PureExprError::TypeError {
                op: "select-keys",
                expected: "a map or nil",
                got: value_type_name(other),
            });
        }
    };
    let mut out = Map::new();
    for k in key_list {
        if let Some(key_str) = k.as_str()
            && let Some(val) = map.get(key_str)
        {
            out.insert(key_str.to_string(), val.clone());
        }
    }
    Ok(Value::Object(out))
}

fn eval_conj(vals: &[Value]) -> Result<Value, PureExprError> {
    let Some(first) = vals.first() else {
        return Ok(Value::Array(Vec::new()));
    };
    match first {
        Value::Array(arr) => {
            let mut out = arr.clone();
            out.extend_from_slice(&vals[1..]);
            Ok(Value::Array(out))
        }
        Value::Null => {
            // `(conj nil x)` is `(x)` and `(conj nil x y)` is `(y x)`: a list grows at the front,
            // so multi-arg `(conj nil a b)` is reversed.
            let mut out = Vec::with_capacity(vals.len().saturating_sub(1));
            for item in vals[1..].iter().rev() {
                out.push(item.clone());
            }
            Ok(Value::Array(out))
        }
        Value::Object(m) => {
            let mut out = m.clone();
            for entry in &vals[1..] {
                match entry {
                    Value::Null => {}
                    Value::Object(other) => {
                        for (k, v) in other {
                            out.insert(k.clone(), v.clone());
                        }
                    }
                    Value::Array(pair) if pair.len() == 2 => {
                        let Some(k) = pair[0].as_str() else {
                            return Err(PureExprError::TypeError {
                                op: "conj",
                                expected: "a keyword or string key in [k v] pair",
                                got: value_type_name(&pair[0]),
                            });
                        };
                        out.insert(k.to_string(), pair[1].clone());
                    }
                    other => {
                        return Err(PureExprError::TypeError {
                            op: "conj",
                            expected: "a [k v] pair, map, or nil",
                            got: value_type_name(other),
                        });
                    }
                }
            }
            Ok(Value::Object(out))
        }
        other => Err(PureExprError::TypeError {
            op: "conj",
            expected: "a vector, map, or nil",
            got: value_type_name(other),
        }),
    }
}

fn eval_concat(vals: &[Value]) -> Result<Value, PureExprError> {
    let mut out = Vec::new();
    for v in vals {
        match v {
            Value::Null => {}
            Value::Array(arr) => out.extend(arr.iter().cloned()),
            other => {
                return Err(PureExprError::TypeError {
                    op: "concat",
                    expected: "an array or nil",
                    got: value_type_name(other),
                });
            }
        }
    }
    Ok(Value::Array(out))
}

fn eval_keys(vals: &[Value]) -> Result<Value, PureExprError> {
    match vals.first().unwrap_or(&Value::Null) {
        Value::Null => Ok(Value::Null),
        Value::Object(m) => {
            if m.is_empty() {
                Ok(Value::Null)
            } else {
                Ok(Value::Array(
                    m.keys().map(|k| Value::String(k.clone())).collect(),
                ))
            }
        }
        other => Err(PureExprError::TypeError {
            op: "keys",
            expected: "a map or nil",
            got: value_type_name(other),
        }),
    }
}

fn eval_vals(vals: &[Value]) -> Result<Value, PureExprError> {
    match vals.first().unwrap_or(&Value::Null) {
        Value::Null => Ok(Value::Null),
        Value::Object(m) => {
            if m.is_empty() {
                Ok(Value::Null)
            } else {
                Ok(Value::Array(m.values().cloned().collect()))
            }
        }
        other => Err(PureExprError::TypeError {
            op: "vals",
            expected: "a map or nil",
            got: value_type_name(other),
        }),
    }
}

// ============================================================================
// Arithmetic (Integer-preserving where exact, finite f64 otherwise)
// ============================================================================

#[derive(Debug, Clone, Copy)]
enum Num {
    Int(i64),
    Float(f64),
}

impl Num {
    fn from_value(v: &Value, op: &'static str) -> Result<Self, PureExprError> {
        let Value::Number(n) = v else {
            return Err(PureExprError::TypeError {
                op,
                expected: "a number",
                got: value_type_name(v),
            });
        };
        if let Some(i) = n.as_i64() {
            Ok(Self::Int(i))
        } else if let Some(u) = n.as_u64() {
            match i64::try_from(u) {
                Ok(i) => Ok(Self::Int(i)),
                Err(_) => Ok(Self::Float(u as f64)),
            }
        } else if let Some(f) = n.as_f64() {
            if !f.is_finite() {
                return Err(PureExprError::NonFiniteNumber { op });
            }
            Ok(Self::Float(f))
        } else {
            Err(PureExprError::NonFiniteNumber { op })
        }
    }

    fn as_f64(self) -> f64 {
        match self {
            Self::Int(i) => i as f64,
            Self::Float(f) => f,
        }
    }

    fn into_value(self, op: &'static str) -> Result<Value, PureExprError> {
        match self {
            Self::Int(i) => Ok(Value::from(i)),
            Self::Float(f) => {
                if !f.is_finite() {
                    return Err(PureExprError::NonFiniteNumber { op });
                }
                Number::from_f64(f)
                    .map(Value::Number)
                    .ok_or(PureExprError::NonFiniteNumber { op })
            }
        }
    }
}

/// Integer arithmetic never silently becomes floating point: a result outside
/// the 64-bit range is an error.
fn overflow(op: &'static str) -> PureExprError {
    PureExprError::Invalid {
        op,
        message: "integer overflow".to_string(),
    }
}

/// Exact comparison: two integers compare as integers, anything else as doubles.
fn num_cmp(a: Num, b: Num) -> Ordering {
    match (a, b) {
        (Num::Int(x), Num::Int(y)) => x.cmp(&y),
        (x, y) => x.as_f64().total_cmp(&y.as_f64()),
    }
}

fn eval_add(vals: &[Value]) -> Result<Value, PureExprError> {
    let mut acc = Num::Int(0);
    for v in vals {
        let n = Num::from_value(v, "+")?;
        acc = match (acc, n) {
            (Num::Int(a), Num::Int(b)) => match a.checked_add(b) {
                Some(sum) => Num::Int(sum),
                None => return Err(overflow("+")),
            },
            (a, b) => Num::Float(a.as_f64() + b.as_f64()),
        };
    }
    acc.into_value("+")
}

fn eval_sub(vals: &[Value]) -> Result<Value, PureExprError> {
    let first = Num::from_value(&vals[0], "-")?;
    if vals.len() == 1 {
        let neg = match first {
            Num::Int(i) => match i.checked_neg() {
                Some(n) => Num::Int(n),
                None => return Err(overflow("-")),
            },
            Num::Float(f) => Num::Float(-f),
        };
        return neg.into_value("-");
    }
    let mut acc = first;
    for v in &vals[1..] {
        let n = Num::from_value(v, "-")?;
        acc = match (acc, n) {
            (Num::Int(a), Num::Int(b)) => match a.checked_sub(b) {
                Some(d) => Num::Int(d),
                None => return Err(overflow("-")),
            },
            (a, b) => Num::Float(a.as_f64() - b.as_f64()),
        };
    }
    acc.into_value("-")
}

fn eval_mul(vals: &[Value]) -> Result<Value, PureExprError> {
    let mut acc = Num::Int(1);
    for v in vals {
        let n = Num::from_value(v, "*")?;
        acc = match (acc, n) {
            (Num::Int(a), Num::Int(b)) => match a.checked_mul(b) {
                Some(p) => Num::Int(p),
                None => return Err(overflow("*")),
            },
            (a, b) => Num::Float(a.as_f64() * b.as_f64()),
        };
    }
    acc.into_value("*")
}

fn eval_div(vals: &[Value]) -> Result<Value, PureExprError> {
    let first = Num::from_value(&vals[0], "/")?;
    if vals.len() == 1 {
        let denom = first.as_f64();
        if denom == 0.0 {
            return Err(PureExprError::DivisionByZero);
        }
        return match first {
            Num::Int(1) => Ok(Value::from(1i64)),
            Num::Int(-1) => Ok(Value::from(-1i64)),
            _ => Num::Float(1.0 / denom).into_value("/"),
        };
    }
    let mut acc = first;
    for v in &vals[1..] {
        let n = Num::from_value(v, "/")?;
        let denom = n.as_f64();
        if denom == 0.0 {
            return Err(PureExprError::DivisionByZero);
        }
        acc = match (acc, n) {
            (Num::Int(a), Num::Int(b)) if a.checked_rem(b) == Some(0) => match a.checked_div(b) {
                Some(q) => Num::Int(q),
                None => return Err(overflow("/")),
            },
            (a, b) => Num::Float(a.as_f64() / b.as_f64()),
        };
    }
    acc.into_value("/")
}

fn eval_quot(vals: &[Value]) -> Result<Value, PureExprError> {
    let a = Num::from_value(&vals[0], "quot")?;
    let b = Num::from_value(&vals[1], "quot")?;
    if b.as_f64() == 0.0 {
        return Err(PureExprError::DivisionByZero);
    }
    match (a, b) {
        (Num::Int(x), Num::Int(y)) => match x.checked_div(y) {
            Some(q) => Ok(Value::from(q)),
            None => Err(overflow("quot")),
        },
        (x, y) => Num::Float((x.as_f64() / y.as_f64()).trunc()).into_value("quot"),
    }
}

fn eval_rem(vals: &[Value]) -> Result<Value, PureExprError> {
    let a = Num::from_value(&vals[0], "rem")?;
    let b = Num::from_value(&vals[1], "rem")?;
    if b.as_f64() == 0.0 {
        return Err(PureExprError::DivisionByZero);
    }
    match (a, b) {
        (Num::Int(x), Num::Int(y)) => Ok(Value::from(x.checked_rem(y).unwrap_or(0))),
        (x, y) => Num::Float(x.as_f64() % y.as_f64()).into_value("rem"),
    }
}

fn eval_mod(vals: &[Value]) -> Result<Value, PureExprError> {
    let a = Num::from_value(&vals[0], "mod")?;
    let b = Num::from_value(&vals[1], "mod")?;
    if b.as_f64() == 0.0 {
        return Err(PureExprError::DivisionByZero);
    }
    match (a, b) {
        (Num::Int(x), Num::Int(y)) => {
            let r = x.checked_rem(y).unwrap_or(0);
            let m = if r == 0 || (r > 0) == (y > 0) {
                r
            } else {
                r + y
            };
            Ok(Value::from(m))
        }
        (x, y) => {
            let xf = x.as_f64();
            let yf = y.as_f64();
            let r = xf % yf;
            let m = if r == 0.0 || (r > 0.0) == (yf > 0.0) {
                r
            } else {
                r + yf
            };
            Num::Float(m).into_value("mod")
        }
    }
}

fn eval_inc_dec(vals: &[Value], delta: i64, op: &'static str) -> Result<Value, PureExprError> {
    let n = Num::from_value(&vals[0], op)?;
    let res = match n {
        Num::Int(i) => match i.checked_add(delta) {
            Some(v) => Num::Int(v),
            None => return Err(overflow(op)),
        },
        Num::Float(f) => Num::Float(f + delta as f64),
    };
    res.into_value(op)
}

fn eval_min_max(vals: &[Value], is_min: bool) -> Result<Value, PureExprError> {
    let op = if is_min { "min" } else { "max" };
    let mut best = Num::from_value(&vals[0], op)?;
    for v in &vals[1..] {
        let cur = Num::from_value(v, op)?;
        let ord = num_cmp(cur, best);
        let take = if is_min {
            ord == Ordering::Less
        } else {
            ord == Ordering::Greater
        };
        if take {
            best = cur;
        }
    }
    best.into_value(op)
}

fn eval_abs(vals: &[Value]) -> Result<Value, PureExprError> {
    let n = Num::from_value(&vals[0], "abs")?;
    let res = match n {
        Num::Int(i) => match i.checked_abs() {
            Some(v) => Num::Int(v),
            None => return Err(overflow("abs")),
        },
        Num::Float(f) => Num::Float(f.abs()),
    };
    res.into_value("abs")
}

fn eval_num_pred(
    vals: &[Value],
    op: &'static str,
    pred: impl Fn(Num) -> bool,
) -> Result<Value, PureExprError> {
    let n = Num::from_value(&vals[0], op)?;
    Ok(Value::Bool(pred(n)))
}

fn eval_int_parity(vals: &[Value], op: &'static str, rem: i64) -> Result<Value, PureExprError> {
    let Some(i) = as_exact_i64(&vals[0]) else {
        return Err(PureExprError::TypeError {
            op,
            expected: "an integer",
            got: value_type_name(&vals[0]),
        });
    };
    Ok(Value::Bool((i & 1) == rem))
}

fn eval_int_cast(vals: &[Value]) -> Result<Value, PureExprError> {
    let n = Num::from_value(&vals[0], "int")?;
    match n {
        Num::Int(i) => Ok(Value::from(i)),
        Num::Float(f) => {
            let t = f.trunc();
            if t < i64::MIN as f64 || t >= (i64::MAX as f64) {
                return Err(PureExprError::NonFiniteNumber { op: "int" });
            }
            Ok(Value::from(t as i64))
        }
    }
}

/// The 128 recorded bits of a journaled random value: a 32-hex-digit string.
fn journal_bits(vals: &[Value], op: &'static str) -> Result<(u64, u64), PureExprError> {
    let raw = vals
        .first()
        .and_then(Value::as_str)
        .filter(|s| s.len() == 32);
    let parsed = raw.and_then(|s| {
        Some((
            u64::from_str_radix(&s[..16], 16).ok()?,
            u64::from_str_radix(&s[16..], 16).ok()?,
        ))
    });
    parsed.ok_or(PureExprError::TypeError {
        op,
        expected: "a recorded random value",
        got: vals.first().map_or("nil", value_type_name),
    })
}

/// `runtara.math` functions take doubles (`^double`): integers coerce, the
/// result is always a double.
fn eval_math_unary(
    vals: &[Value],
    op: &'static str,
    f: impl Fn(f64) -> f64,
) -> Result<Value, PureExprError> {
    let n = Num::from_value(&vals[0], op)?;
    Num::Float(f(n.as_f64())).into_value(op)
}

/// `runtara.math/round`: `Math.round`, half-up toward positive infinity,
/// returning a long (saturating like the JVM).
fn eval_math_round(vals: &[Value]) -> Result<Value, PureExprError> {
    let x = Num::from_value(&vals[0], "math/round")?.as_f64();
    if let Some(places) = vals.get(1) {
        let max = crate::pure_value::MAX_ROUND_PLACES;
        let places = match places.as_i64() {
            Some(p) if (0..=max).contains(&p) => p as u32,
            _ => {
                return Err(PureExprError::Invalid {
                    op: "math/round",
                    message: format!("decimal places are a whole number from 0 to {max}"),
                });
            }
        };
        let rounded = crate::pure_value::round_to_places(x, places);
        return serde_json::Number::from_f64(rounded)
            .map(Value::Number)
            .ok_or(PureExprError::NonFiniteNumber { op: "math/round" });
    }
    let r = (x + 0.5).floor();
    // `x + 0.5` rounds up for the largest doubles below 0.5; Java checks this.
    let r = if (r - x) > 0.5 { r - 1.0 } else { r };
    let clamped = if r >= i64::MAX as f64 {
        i64::MAX
    } else if r <= i64::MIN as f64 {
        i64::MIN
    } else {
        r as i64
    };
    Ok(Value::from(clamped))
}

/// Most elements `range` may produce: it builds a vector, so it is bounded.
const RANGE_MAX_LEN: i64 = 100_000;

/// `(range end)`, `(range start end)`, `(range start end step)`: integers,
/// end exclusive, eager.
/// `(subs s start)` / `(subs s start end)`: characters `start..end` of `s` (Unicode scalar
/// values, as `count` counts them). An index outside `0..=len`, or `end < start`, is an error.
fn eval_subs(vals: &[Value]) -> Result<Value, PureExprError> {
    let Value::String(s) = &vals[0] else {
        return Err(PureExprError::TypeError {
            op: "subs",
            expected: "a string",
            got: value_type_name(&vals[0]),
        });
    };
    let len = s.chars().count();
    let index = |v: &Value| -> Result<usize, PureExprError> {
        let i = as_exact_i64(v).ok_or(PureExprError::TypeError {
            op: "subs",
            expected: "an integer index",
            got: value_type_name(v),
        })?;
        usize::try_from(i)
            .ok()
            .filter(|i| *i <= len)
            .ok_or(PureExprError::IndexOutOfBounds {
                op: "subs",
                index: i,
                len,
            })
    };
    let start = index(&vals[1])?;
    let end = match vals.get(2) {
        Some(v) => index(v)?,
        None => len,
    };
    if end < start {
        return Err(PureExprError::IndexOutOfBounds {
            op: "subs",
            index: end as i64,
            len,
        });
    }
    Ok(Value::String(
        s.chars().skip(start).take(end - start).collect(),
    ))
}

/// `(compare a b)`: -1, 0 or 1 for two numbers, two strings, two booleans or nils; anything
/// else is not comparable.
fn eval_compare(vals: &[Value]) -> Result<Value, PureExprError> {
    let ord = match (&vals[0], &vals[1]) {
        (Value::Null, Value::Null) => Some(Ordering::Equal),
        (Value::Null, _) => Some(Ordering::Less),
        (_, Value::Null) => Some(Ordering::Greater),
        (Value::Bool(a), Value::Bool(b)) => Some(a.cmp(b)),
        (a, b) => strict_ordering(a, b),
    };
    let ord = ord.ok_or(PureExprError::TypeError {
        op: "compare",
        expected: "two numbers, two strings or two booleans",
        got: value_type_name(&vals[1]),
    })?;
    Ok(Value::from(match ord {
        Ordering::Less => -1i64,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }))
}

fn eval_range(vals: &[Value]) -> Result<Value, PureExprError> {
    let int = |v: &Value| {
        as_exact_i64(v).ok_or(PureExprError::TypeError {
            op: "range",
            expected: "an integer",
            got: value_type_name(v),
        })
    };
    let (start, end, step) = match vals {
        [end] => (0, int(end)?, 1),
        [start, end] => (int(start)?, int(end)?, 1),
        [start, end, step] => (int(start)?, int(end)?, int(step)?),
        _ => unreachable!("arity checked at parse time"),
    };
    if step == 0 {
        return Err(PureExprError::Invalid {
            op: "range",
            message: "step must not be 0".to_string(),
        });
    }
    let len = if (step > 0 && end > start) || (step < 0 && end < start) {
        let span = (i128::from(end) - i128::from(start)).abs();
        let step_abs = i128::from(step).abs();
        ((span + step_abs - 1) / step_abs) as i64
    } else {
        0
    };
    if len > RANGE_MAX_LEN {
        return Err(PureExprError::Invalid {
            op: "range",
            message: format!("would produce {len} elements; at most {RANGE_MAX_LEN} are allowed"),
        });
    }
    Ok(Value::Array(
        (0..len).map(|i| Value::from(start + i * step)).collect(),
    ))
}

fn eval_double_cast(vals: &[Value]) -> Result<Value, PureExprError> {
    let n = Num::from_value(&vals[0], "double")?;
    Num::Float(n.as_f64()).into_value("double")
}

// ============================================================================
// Nested Map Updates & Pure Sequence Ops
// ============================================================================

fn eval_assoc_in(vals: &[Value]) -> Result<Value, PureExprError> {
    let Some(keys) = vals.get(1).and_then(Value::as_array) else {
        return Err(PureExprError::TypeError {
            op: "assoc-in",
            expected: "a path vector",
            got: vals.get(1).map_or("nil", value_type_name),
        });
    };
    if keys.is_empty() {
        return Err(PureExprError::TypeError {
            op: "assoc-in",
            expected: "a non-empty path vector",
            got: "empty vector",
        });
    }
    assoc_in_recursive(&vals[0], keys, vals[2].clone())
}

fn assoc_in_recursive(
    target: &Value,
    keys: &[Value],
    value: Value,
) -> Result<Value, PureExprError> {
    let key = &keys[0];
    let rest = &keys[1..];
    match target {
        Value::Null | Value::Object(_) => {
            let Some(k) = key.as_str() else {
                return Err(PureExprError::TypeError {
                    op: "assoc-in",
                    expected: "a keyword or string map key",
                    got: value_type_name(key),
                });
            };
            let mut map = match target {
                Value::Object(m) => m.clone(),
                _ => Map::new(),
            };
            let new_child = if rest.is_empty() {
                value
            } else {
                let existing = map.get(k).unwrap_or(&Value::Null);
                assoc_in_recursive(existing, rest, value)?
            };
            map.insert(k.to_string(), new_child);
            Ok(Value::Object(map))
        }
        Value::Array(arr) => {
            let Some(idx) = as_exact_i64(key) else {
                return Err(PureExprError::TypeError {
                    op: "assoc-in",
                    expected: "an integer vector index",
                    got: value_type_name(key),
                });
            };
            if idx < 0 || (idx as usize) > arr.len() {
                return Err(PureExprError::IndexOutOfBounds {
                    op: "assoc-in",
                    index: idx,
                    len: arr.len(),
                });
            }
            let u = idx as usize;
            let mut out = arr.clone();
            let new_child = if rest.is_empty() {
                value
            } else {
                let existing = out.get(u).unwrap_or(&Value::Null);
                assoc_in_recursive(existing, rest, value)?
            };
            if u == out.len() {
                out.push(new_child);
            } else {
                out[u] = new_child;
            }
            Ok(Value::Array(out))
        }
        other => Err(PureExprError::TypeError {
            op: "assoc-in",
            expected: "a map, vector, or nil",
            got: value_type_name(other),
        }),
    }
}

fn eval_last(vals: &[Value]) -> Result<Value, PureExprError> {
    match &vals[0] {
        Value::Null => Ok(Value::Null),
        Value::Array(arr) => Ok(arr.last().cloned().unwrap_or(Value::Null)),
        other => Err(PureExprError::TypeError {
            op: "last",
            expected: "an array or nil",
            got: value_type_name(other),
        }),
    }
}

fn eval_rest(vals: &[Value]) -> Result<Value, PureExprError> {
    match &vals[0] {
        Value::Null => Ok(Value::Array(Vec::new())),
        Value::Array(arr) => Ok(Value::Array(if arr.len() > 1 {
            arr[1..].to_vec()
        } else {
            Vec::new()
        })),
        other => Err(PureExprError::TypeError {
            op: "rest",
            expected: "an array or nil",
            got: value_type_name(other),
        }),
    }
}

fn eval_nth(vals: &[Value]) -> Result<Value, PureExprError> {
    let Some(idx) = as_exact_i64(&vals[1]) else {
        return Err(PureExprError::TypeError {
            op: "nth",
            expected: "an integer index",
            got: value_type_name(&vals[1]),
        });
    };
    let not_found = vals.get(2);
    match &vals[0] {
        Value::Null => Ok(not_found.cloned().unwrap_or(Value::Null)),
        Value::Array(arr) => {
            if idx >= 0 && (idx as usize) < arr.len() {
                Ok(arr[idx as usize].clone())
            } else if let Some(fallback) = not_found {
                Ok(fallback.clone())
            } else {
                Err(PureExprError::IndexOutOfBounds {
                    op: "nth",
                    index: idx,
                    len: arr.len(),
                })
            }
        }
        other => Err(PureExprError::TypeError {
            op: "nth",
            expected: "an array or nil",
            got: value_type_name(other),
        }),
    }
}

fn eval_take(vals: &[Value]) -> Result<Value, PureExprError> {
    let Some(n) = as_exact_i64(&vals[0]) else {
        return Err(PureExprError::TypeError {
            op: "take",
            expected: "an integer count",
            got: value_type_name(&vals[0]),
        });
    };
    let arr = expect_array_or_nil(vals[1].clone(), "take")?;
    if n <= 0 {
        return Ok(Value::Array(Vec::new()));
    }
    let count = (n as usize).min(arr.len());
    Ok(Value::Array(arr.into_iter().take(count).collect()))
}

fn eval_drop(vals: &[Value]) -> Result<Value, PureExprError> {
    let Some(n) = as_exact_i64(&vals[0]) else {
        return Err(PureExprError::TypeError {
            op: "drop",
            expected: "an integer count",
            got: value_type_name(&vals[0]),
        });
    };
    let arr = expect_array_or_nil(vals[1].clone(), "drop")?;
    if n <= 0 {
        return Ok(Value::Array(arr));
    }
    let skip = (n as usize).min(arr.len());
    Ok(Value::Array(arr.into_iter().skip(skip).collect()))
}

fn eval_distinct(vals: &[Value]) -> Result<Value, PureExprError> {
    let arr = expect_array_or_nil(vals[0].clone(), "distinct")?;
    let mut out: Vec<Value> = Vec::with_capacity(arr.len());
    for item in arr {
        if !out.iter().any(|seen| strict_equal(seen, &item)) {
            out.push(item);
        }
    }
    Ok(Value::Array(out))
}

fn eval_reverse(vals: &[Value]) -> Result<Value, PureExprError> {
    let mut arr = expect_array_or_nil(vals[0].clone(), "reverse")?;
    arr.reverse();
    Ok(Value::Array(arr))
}

fn eval_flatten(vals: &[Value]) -> Result<Value, PureExprError> {
    let Value::Array(_) = &vals[0] else {
        return Ok(Value::Array(Vec::new()));
    };
    let mut out = Vec::new();
    let mut stack = vec![vals[0].clone()];
    while let Some(cur) = stack.pop() {
        match cur {
            Value::Array(items) => {
                for item in items.into_iter().rev() {
                    stack.push(item);
                }
            }
            other => out.push(other),
        }
    }
    Ok(Value::Array(out))
}

// ============================================================================
// Basic `runtara.string` Ops (Zero External Dependencies)
// ============================================================================

fn eval_str_unary(
    vals: &[Value],
    op: &'static str,
    f: impl FnOnce(&str) -> String,
) -> Result<Value, PureExprError> {
    let Some(s) = vals[0].as_str() else {
        return Err(PureExprError::TypeError {
            op,
            expected: "a string",
            got: value_type_name(&vals[0]),
        });
    };
    Ok(Value::String(f(s)))
}

fn eval_str_blank(vals: &[Value]) -> Result<Value, PureExprError> {
    match &vals[0] {
        Value::Null => Ok(Value::Bool(true)),
        Value::String(s) => Ok(Value::Bool(s.trim().is_empty())),
        other => Err(PureExprError::TypeError {
            op: "str/blank?",
            expected: "a string or nil",
            got: value_type_name(other),
        }),
    }
}

fn value_to_str_part(v: &Value, out: &mut String) {
    match v {
        Value::Null => {}
        Value::String(s) => out.push_str(s),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        other => out.push_str(&other.to_string()),
    }
}

fn eval_str_join(vals: &[Value]) -> Result<Value, PureExprError> {
    let (sep, coll_val) = if vals.len() == 1 {
        (String::new(), &vals[0])
    } else {
        let mut s = String::new();
        value_to_str_part(&vals[0], &mut s);
        (s, &vals[1])
    };
    let arr = expect_array_or_nil(coll_val.clone(), "str/join")?;
    let mut out = String::new();
    for (i, item) in arr.iter().enumerate() {
        if i > 0 {
            out.push_str(&sep);
        }
        value_to_str_part(item, &mut out);
    }
    Ok(Value::String(out))
}

fn eval_str_replace(vals: &[Value]) -> Result<Value, PureExprError> {
    let Some(s) = vals[0].as_str() else {
        return Err(PureExprError::TypeError {
            op: "str/replace",
            expected: "a string",
            got: value_type_name(&vals[0]),
        });
    };
    let Some(pat) = vals[1].as_str() else {
        return Err(PureExprError::TypeError {
            op: "str/replace",
            expected: "a string match pattern",
            got: value_type_name(&vals[1]),
        });
    };
    let Some(rep) = vals[2].as_str() else {
        return Err(PureExprError::TypeError {
            op: "str/replace",
            expected: "a string replacement",
            got: value_type_name(&vals[2]),
        });
    };
    Ok(Value::String(s.replace(pat, rep)))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SplitDelimiter {
    Literal(String),
    WhitespaceRun,
    SingleWhitespace,
    CrlfOrLf,
}

impl SplitDelimiter {
    fn parse(pat: &str) -> Result<Self, String> {
        match pat {
            "" => return Ok(Self::Literal(String::new())),
            r"\s+" => return Ok(Self::WhitespaceRun),
            r"\s" => return Ok(Self::SingleWhitespace),
            r"\r?\n" => return Ok(Self::CrlfOrLf),
            _ => {}
        }
        let mut lit = String::with_capacity(pat.len());
        let mut chars = pat.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => {
                    let Some(esc) = chars.next() else {
                        return Err("dangling trailing backslash in `str/split` pattern".into());
                    };
                    match esc {
                        '.' | '*' | '+' | '?' | '|' | '(' | ')' | '[' | ']' | '{' | '}' | '^'
                        | '$' | '\\' | '/' | '-' => lit.push(esc),
                        'n' => lit.push('\n'),
                        'r' => lit.push('\r'),
                        't' => lit.push('\t'),
                        other => {
                            return Err(format!(
                                "unsupported regex escape `\\{other}` in `str/split`; supported patterns are literal/escaped delimiters, `\\s+`, `\\s`, `\\n`, `\\t`, and `\\r?\\n`"
                            ));
                        }
                    }
                }
                '.' | '*' | '+' | '?' | '|' | '(' | ')' | '[' | ']' | '{' | '}' | '^' | '$' => {
                    return Err(format!(
                        "unsupported regex metacharacter `{ch}` in `str/split`; escape it (`\\{ch}`) for a literal delimiter or use the `common.text` agent for full regexes"
                    ));
                }
                other => lit.push(other),
            }
        }
        Ok(Self::Literal(lit))
    }

    fn find_next(&self, s: &str, from: usize) -> Option<(usize, usize)> {
        let tail = &s[from..];
        match self {
            Self::Literal(delim) => {
                if delim.is_empty() {
                    if from <= s.len() {
                        Some((from, from))
                    } else {
                        None
                    }
                } else {
                    tail.find(delim.as_str())
                        .map(|off| (from + off, from + off + delim.len()))
                }
            }
            Self::WhitespaceRun => {
                let mut iter = tail.char_indices();
                let (start_off, _) = iter.find(|(_, c)| c.is_whitespace())?;
                let mut end_off = start_off + tail[start_off..].chars().next()?.len_utf8();
                for (off, c) in iter {
                    if c.is_whitespace() {
                        end_off = off + c.len_utf8();
                    } else {
                        break;
                    }
                }
                Some((from + start_off, from + end_off))
            }
            Self::SingleWhitespace => {
                let (off, c) = tail.char_indices().find(|(_, c)| c.is_whitespace())?;
                Some((from + off, from + off + c.len_utf8()))
            }
            Self::CrlfOrLf => {
                for (off, c) in tail.char_indices() {
                    if c == '\r' && tail[off + 1..].starts_with('\n') {
                        return Some((from + off, from + off + 2));
                    }
                    if c == '\n' {
                        return Some((from + off, from + off + 1));
                    }
                }
                None
            }
        }
    }
}

/// Validate that `pat` is a supported zero-dependency `str/split` delimiter pattern.
pub fn validate_split_pattern(pat: &str) -> Result<(), String> {
    SplitDelimiter::parse(pat).map(|_| ())
}

fn eval_str_split(vals: &[Value]) -> Result<Value, PureExprError> {
    let Some(s) = vals[0].as_str() else {
        return Err(PureExprError::TypeError {
            op: "str/split",
            expected: "a string",
            got: value_type_name(&vals[0]),
        });
    };
    let Some(pat) = vals[1].as_str() else {
        return Err(PureExprError::TypeError {
            op: "str/split",
            expected: "a delimiter pattern",
            got: value_type_name(&vals[1]),
        });
    };
    let limit = match vals.get(2) {
        None => 0i64,
        Some(v) => as_exact_i64(v).ok_or_else(|| PureExprError::TypeError {
            op: "str/split",
            expected: "an integer limit",
            got: value_type_name(v),
        })?,
    };
    let delim = SplitDelimiter::parse(pat).map_err(|_| PureExprError::TypeError {
        op: "str/split",
        expected: "a supported delimiter pattern",
        got: "unsupported regex",
    })?;

    if matches!(&delim, SplitDelimiter::Literal(d) if d.is_empty()) {
        // `(str/split "abc" #"")` gives `["a" "b" "c"]`
        if s.is_empty() {
            return Ok(Value::Array(vec![Value::String(String::new())]));
        }
        let mut parts: Vec<String> = Vec::new();
        if limit == 1 {
            parts.push(s.to_string());
        } else {
            let max_pieces = if limit > 0 {
                limit as usize
            } else {
                usize::MAX
            };
            let mut byte_idx = 0;
            for (idx, ch) in s.char_indices() {
                if parts.len() + 1 >= max_pieces {
                    break;
                }
                parts.push(ch.to_string());
                byte_idx = idx + ch.len_utf8();
            }
            if byte_idx < s.len() {
                parts.push(s[byte_idx..].to_string());
            } else if limit < 0 {
                parts.push(String::new());
            }
        }
        return Ok(Value::Array(parts.into_iter().map(Value::String).collect()));
    }

    let max_matches = if limit > 0 {
        (limit - 1) as usize
    } else {
        usize::MAX
    };
    let mut parts: Vec<String> = Vec::new();
    let mut cursor = 0usize;
    let mut matched = false;
    while parts.len() < max_matches {
        let Some((m_start, m_end)) = delim.find_next(s, cursor) else {
            break;
        };
        matched = true;
        parts.push(s[cursor..m_start].to_string());
        cursor = m_end;
    }
    if !matched {
        return Ok(Value::Array(vec![Value::String(s.to_string())]));
    }
    parts.push(s[cursor..].to_string());
    if limit == 0 {
        while parts.last().is_some_and(String::is_empty) {
            parts.pop();
        }
    }
    Ok(Value::Array(parts.into_iter().map(Value::String).collect()))
}

/// Deterministic total ordering over JSON values used by `sort-by`:
/// matches `compare` on homogeneous numbers/strings, with total
/// fallback (`nil < bool < number < string < array < object`) so mixed/nullable
/// keys never panic.
pub fn total_json_ordering(left: &Value, right: &Value) -> Ordering {
    if let Some(ord) = strict_ordering(left, right) {
        return ord;
    }
    fn rank(v: &Value) -> u8 {
        match v {
            Value::Null => 0,
            Value::Bool(_) => 1,
            Value::Number(_) => 2,
            Value::String(_) => 3,
            Value::Array(_) => 4,
            Value::Object(_) => 5,
        }
    }
    match rank(left).cmp(&rank(right)) {
        Ordering::Equal => match (left, right) {
            (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
            (Value::Array(a), Value::Array(b)) => {
                for (x, y) in a.iter().zip(b.iter()) {
                    let o = total_json_ordering(x, y);
                    if o != Ordering::Equal {
                        return o;
                    }
                }
                a.len().cmp(&b.len())
            }
            (Value::Object(a), Value::Object(b)) => {
                let mut ak: Vec<_> = a.iter().collect();
                let mut bk: Vec<_> = b.iter().collect();
                ak.sort_by_key(|(k, _)| *k);
                bk.sort_by_key(|(k, _)| *k);
                for ((ka, va), (kb, vb)) in ak.into_iter().zip(bk) {
                    let ko = ka.cmp(kb);
                    if ko != Ordering::Equal {
                        return ko;
                    }
                    let vo = total_json_ordering(va, vb);
                    if vo != Ordering::Equal {
                        return vo;
                    }
                }
                a.len().cmp(&b.len())
            }
            _ => Ordering::Equal,
        },
        other => other,
    }
}

// ============================================================================
// Shared Leaf Semantics
// ============================================================================

fn as_exact_i64(v: &Value) -> Option<i64> {
    let Value::Number(n) = v else {
        return None;
    };
    if let Some(i) = n.as_i64() {
        Some(i)
    } else if let Some(u) = n.as_u64() {
        i64::try_from(u).ok()
    } else {
        None
    }
}

fn chain_ordering(vals: &[Value], pred: impl Fn(Ordering) -> bool) -> bool {
    if vals.len() < 2 {
        return true;
    }
    for pair in vals.windows(2) {
        let Some(ord) = strict_ordering(&pair[0], &pair[1]) else {
            return false;
        };
        if !pred(ord) {
            return false;
        }
    }
    true
}

pub fn get_one<'a>(coll: &'a Value, key: &Value) -> Option<&'a Value> {
    match (coll, key) {
        (Value::Object(map), Value::String(k)) => map.get(k),
        (Value::Array(arr), Value::Number(n)) => n
            .as_u64()
            .and_then(|idx| usize::try_from(idx).ok())
            .and_then(|idx| arr.get(idx)),
        _ => None,
    }
}

/// Strict equality: no `"5" == 5` and no `true == 1`. Two integers compare
/// exactly; otherwise numbers compare by value as doubles (so `1` equals `1.0`,
/// as JSON numbers do).
pub fn strict_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Number(a), Value::Number(b)) => number_ordering(a, b) == Some(Ordering::Equal),
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| strict_equal(x, y))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, v)| b.get(k).is_some_and(|other| strict_equal(v, other)))
        }
        _ => false,
    }
}

/// Strict ordering: number-to-number or string-to-string only.
pub fn strict_ordering(left: &Value, right: &Value) -> Option<Ordering> {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => number_ordering(a, b),
        (Value::String(a), Value::String(b)) => Some(a.cmp(b)),
        _ => None,
    }
}

/// Compare two JSON numbers exactly: integers (signed or unsigned 64-bit) as
/// integers, and only a pair involving a non-integer as doubles.
fn number_ordering(a: &Number, b: &Number) -> Option<Ordering> {
    match (a.as_i64(), b.as_i64(), a.as_u64(), b.as_u64()) {
        (Some(x), Some(y), _, _) => Some(x.cmp(&y)),
        (Some(_), None, _, Some(_)) => Some(Ordering::Less), // b > i64::MAX
        (None, Some(_), Some(_), _) => Some(Ordering::Greater),
        (None, None, Some(x), Some(y)) => Some(x.cmp(&y)),
        _ => a.as_f64()?.partial_cmp(&b.as_f64()?),
    }
}

/// truthiness: only `nil` and `false` are falsy; everything else is truthy.
pub fn is_truthy(value: &Value) -> bool {
    !matches!(value, Value::Null | Value::Bool(false))
}

pub fn group_key_string(value: &Value) -> String {
    match value {
        Value::Null => "_null".to_string(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

pub fn value_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "nil",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod journal_derivation_tests {
    use super::*;
    use serde_json::json;

    fn call(op: PureExprOp, args: Vec<Value>) -> Result<Value, PureExprError> {
        eval_pure_ir(
            &PureExprIr::Call {
                op,
                args: args
                    .into_iter()
                    .map(|value| PureExprIr::Lit { value })
                    .collect(),
            },
            &|_| Value::Null,
            &BTreeMap::new(),
        )
    }

    #[test]
    fn derivations_are_deterministic_and_in_range() {
        let zero = json!("00000000000000000000000000000000");
        let ones = json!("ffffffffffffffffffffffffffffffff");
        assert_eq!(
            call(PureExprOp::JournalRandDouble, vec![zero.clone()]).unwrap(),
            json!(0.0)
        );
        let top = call(PureExprOp::JournalRandDouble, vec![ones.clone()]).unwrap();
        assert!(top.as_f64().unwrap() < 1.0);
        assert_eq!(
            call(PureExprOp::JournalRandInt, vec![zero.clone(), json!(10)]).unwrap(),
            json!(0)
        );
        assert_eq!(
            call(PureExprOp::JournalRandInt, vec![ones.clone(), json!(10)]).unwrap(),
            json!(9)
        );
        assert!(call(PureExprOp::JournalRandInt, vec![ones.clone(), json!(0)]).is_err());
        assert_eq!(
            call(PureExprOp::JournalRandomUuid, vec![zero]).unwrap(),
            json!("00000000-0000-4000-8000-000000000000")
        );
        assert_eq!(
            call(PureExprOp::JournalRandomUuid, vec![ones]).unwrap(),
            json!("ffffffff-ffff-4fff-bfff-ffffffffffff")
        );
        assert!(call(PureExprOp::JournalRandDouble, vec![json!("xyz")]).is_err());
    }
}

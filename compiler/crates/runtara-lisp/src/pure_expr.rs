// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The pure expression IR: [`PureExprIr`], its operators ([`PureExprOp`], [`CollOp`]) and its
//! errors, with the entry points that evaluate a tree against JSON inputs.
//!
//! Nothing here evaluates: `runtara-compiler` compiles the IR.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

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
    StrChars,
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
    // Core functions, on language values
    First,
    Second,
    #[serde(rename = "==")]
    NumEq,
    PrStr,
    NoMatchingClause,
    Deref,
    RaiseUnread,
    SetPred,
    CollPred,
    IntegerPred,
    IntPred,
    DoublePred,
    Name,
    KeywordFn,
    SetFn,
    VecFn,
    /// `fail`: raise the argument as an error.
    Fail,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        as_name: Option<String>,
    },
    Vector {
        #[cfg_attr(feature = "utoipa", schema(no_recursion))]
        items: Vec<PureLetPattern>,
        #[cfg_attr(feature = "utoipa", schema(no_recursion))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rest: Option<Box<PureLetPattern>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        as_name: Option<String>,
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
            Self::Vector { items, rest, .. } => {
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

impl PureExprOp {
    /// The runtime's operator this one is.
    pub const fn rt_op(self) -> runtara_lisp_rt::Op {
        use runtara_lisp_rt::Op;
        match self {
            Self::Not => Op::Not,
            Self::Eq => Op::Eq,
            Self::Ne => Op::Ne,
            Self::Lt => Op::Lt,
            Self::Lte => Op::Lte,
            Self::Gt => Op::Gt,
            Self::Gte => Op::Gte,
            Self::Str => Op::Str,
            Self::StartsWith => Op::StartsWith,
            Self::EndsWith => Op::EndsWith,
            Self::Includes => Op::Includes,
            Self::StrTrim => Op::StrTrim,
            Self::StrLowerCase => Op::StrLowerCase,
            Self::StrUpperCase => Op::StrUpperCase,
            Self::StrJoin => Op::StrJoin,
            Self::StrSplit => Op::StrSplit,
            Self::StrReplace => Op::StrReplace,
            Self::StrBlank => Op::StrBlank,
            Self::StrChars => Op::StrChars,
            Self::Contains => Op::Contains,
            Self::Empty => Op::Empty,
            Self::Count => Op::Count,
            Self::Some => Op::Some,
            Self::NilPred => Op::NilPred,
            Self::Get => Op::Get,
            Self::GetIn => Op::GetIn,
            Self::ParseLong => Op::ParseLong,
            Self::ParseDouble => Op::ParseDouble,
            Self::ParseBoolean => Op::ParseBoolean,
            Self::Boolean => Op::Boolean,
            Self::StringPred => Op::StringPred,
            Self::NumberPred => Op::NumberPred,
            Self::BooleanPred => Op::BooleanPred,
            Self::MapPred => Op::MapPred,
            Self::VectorPred => Op::VectorPred,
            Self::Assoc => Op::Assoc,
            Self::AssocIn => Op::AssocIn,
            Self::Dissoc => Op::Dissoc,
            Self::Merge => Op::Merge,
            Self::SelectKeys => Op::SelectKeys,
            Self::Conj => Op::Conj,
            Self::Concat => Op::Concat,
            Self::Keys => Op::Keys,
            Self::Vals => Op::Vals,
            Self::Last => Op::Last,
            Self::Rest => Op::Rest,
            Self::Nth => Op::Nth,
            Self::Take => Op::Take,
            Self::Drop => Op::Drop,
            Self::Distinct => Op::Distinct,
            Self::Reverse => Op::Reverse,
            Self::Flatten => Op::Flatten,
            Self::Range => Op::Range,
            Self::Subs => Op::Subs,
            Self::Compare => Op::Compare,
            Self::Add => Op::Add,
            Self::Sub => Op::Sub,
            Self::Mul => Op::Mul,
            Self::Div => Op::Div,
            Self::Quot => Op::Quot,
            Self::Mod => Op::Mod,
            Self::Rem => Op::Rem,
            Self::Inc => Op::Inc,
            Self::Dec => Op::Dec,
            Self::Min => Op::Min,
            Self::Max => Op::Max,
            Self::Abs => Op::Abs,
            Self::ZeroPred => Op::ZeroPred,
            Self::PosPred => Op::PosPred,
            Self::NegPred => Op::NegPred,
            Self::EvenPred => Op::EvenPred,
            Self::OddPred => Op::OddPred,
            Self::IntCast => Op::IntCast,
            Self::DoubleCast => Op::DoubleCast,
            Self::MathRound => Op::MathRound,
            Self::MathFloor => Op::MathFloor,
            Self::MathCeil => Op::MathCeil,
            Self::MathPow => Op::MathPow,
            Self::MathSqrt => Op::MathSqrt,
            Self::TimeParse => Op::TimeParse,
            Self::TimeFormatIso => Op::TimeFormatIso,
            Self::TimeFormat => Op::TimeFormat,
            Self::TimePlus => Op::TimePlus,
            Self::TimeBetween => Op::TimeBetween,
            Self::TimeRound => Op::TimeRound,
            Self::TimeField => Op::TimeField,
            Self::First => Op::First,
            Self::Second => Op::Second,
            Self::NumEq => Op::NumEq,
            Self::PrStr => Op::PrStr,
            Self::NoMatchingClause => Op::NoMatchingClause,
            Self::Deref => Op::Deref,
            Self::RaiseUnread => Op::RaiseUnread,
            Self::SetPred => Op::SetPred,
            Self::CollPred => Op::CollPred,
            Self::IntegerPred => Op::IntegerPred,
            Self::IntPred => Op::IntPred,
            Self::DoublePred => Op::DoublePred,
            Self::Name => Op::Name,
            Self::KeywordFn => Op::KeywordFn,
            Self::SetFn => Op::SetFn,
            Self::VecFn => Op::VecFn,
            Self::Fail => Op::Fail,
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
    /// Map literal: keys of any kind, in source order.
    Entries {
        entries: Vec<(PureExprIr, PureExprIr)>,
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
    /// `(loop [bindings] body)` with no effect in it. The bindings are bound as a `let`'s;
    /// the body's value is the loop's, unless a tail of it is a [`PureExprIr::Recur`].
    Loop {
        bindings: Vec<PureLetBinding>,
        body: Box<PureExprIr>,
    },
    /// `(recur args...)`, in tail position of a [`PureExprIr::Loop`]: its bindings are bound
    /// again, one to each argument, and the body runs again.
    Recur { args: Vec<PureExprIr> },
    /// `(try (fn [] body) (fn [error_var] handler))` with no effect in it.
    Try {
        body: Box<PureExprIr>,
        error_var: String,
        handler: Box<PureExprIr>,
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
            Self::Entries { entries } => {
                for (k, val) in entries {
                    k.collect_refs_into(out);
                    val.collect_refs_into(out);
                }
            }
            Self::Call { args, .. } | Self::Recur { args } => {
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
            Self::Let { bindings, body } | Self::Loop { bindings, body } => {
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
            Self::Try { body, handler, .. } => {
                body.collect_refs_into(out);
                handler.collect_refs_into(out);
            }
        }
    }
}

#[cfg(test)]
mod operator_tests {
    use super::PureExprOp;
    use runtara_lisp_rt::Op;

    /// The IR's operators and the runtime's are the same set under the same names: every
    /// runtime operator's name reads as the IR operator that converts back to it.
    #[test]
    fn every_runtime_operator_is_an_ir_operator_and_back() {
        for op in Op::ALL {
            let ir: PureExprOp = serde_json::from_value(serde_json::json!(op.name()))
                .unwrap_or_else(|e| panic!("`{}` is not an IR operator: {e}", op.name()));
            assert_eq!(ir.rt_op(), *op, "{}", op.name());
            assert_eq!(
                serde_json::to_value(ir).unwrap(),
                serde_json::json!(op.name())
            );
        }
    }
}

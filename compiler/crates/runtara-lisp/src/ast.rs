// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Strongly typed AST and LayoutSidecar types for the Runtara Lisp PoC.

use std::collections::BTreeMap;
use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::Position;
pub use crate::pure_expr::CollOp;

use crate::span::{Span, Spanned};

/// Unified data type enum for DSL 4.0 (replaces `SchemaFieldType`, `VariableType`, `ValueType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum DataType {
    String,
    Integer,
    Number,
    Boolean,
    Array,
    Object,
    File,
    Connection,
}

impl DataType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Array => "array",
            Self::Object => "object",
            Self::File => "file",
            Self::Connection => "connection",
        }
    }

    pub fn parse_keyword(kw: &str) -> Option<Self> {
        Some(match kw {
            "string" => Self::String,
            "integer" => Self::Integer,
            "number" => Self::Number,
            "boolean" => Self::Boolean,
            "array" => Self::Array,
            "object" => Self::Object,
            "file" => Self::File,
            "connection" => Self::Connection,
            _ => return None,
        })
    }
}

/// Split concurrency setting: bounded positive integer or `:unlimited`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Parallelism {
    Bounded(NonZeroU32),
    Unlimited,
}

/// Pure predicate on a schema field (`:visible-when (fn [form] ...)`).
#[derive(Debug, Clone, PartialEq)]
pub struct SchemaCondition {
    pub param: LetPattern,
    pub body: Box<Spanned<Expr>>,
}

impl SchemaCondition {
    /// The condition as the JSON field condition the server and forms check
    /// (`{"field", "equals"}` / `{"field", "notEquals"}`), when it has one of
    /// the shapes that maps onto it: `(= (:sibling r) value)`,
    /// `(not= (:sibling r) value)` (either argument order), or `(:sibling r)`
    /// (the sibling is `true`). `None` for any other condition.
    pub fn to_field_condition(&self) -> Option<Value> {
        let form_name = match &self.param {
            LetPattern::Ident(s) => Some(s.node.as_str()),
            LetPattern::Keys { as_name, .. } => as_name.as_ref().map(|s| s.node.as_str()),
            _ => None,
        };
        let sibling = |expr: &Expr| -> Option<String> {
            match expr {
                Expr::KeywordLookup {
                    key,
                    target,
                    default: None,
                } => match &target.node {
                    Expr::Var(name) if form_name.is_some_and(|n| name == n) => Some(key.clone()),
                    _ => None,
                },
                _ => None,
            }
        };
        let literal = |expr: &Expr| -> Option<Value> {
            Some(match expr {
                Expr::Nil => Value::Null,
                Expr::Bool(b) => Value::Bool(*b),
                Expr::Int(i) => Value::from(*i),
                Expr::Float(f) => serde_json::Number::from_f64(*f).map(Value::Number)?,
                Expr::Str(s) => Value::String(s.clone()),
                Expr::Keyword(k) => Value::String(k.clone()),
                _ => return None,
            })
        };
        let mut condition = Map::new();
        match &self.body.node {
            Expr::PureCall { op, args }
                if matches!(op, PureOp::Eq | PureOp::Ne) && args.len() == 2 =>
            {
                let (field, value) = match (sibling(&args[0].node), sibling(&args[1].node)) {
                    (Some(field), None) => (field, literal(&args[1].node)?),
                    (None, Some(field)) => (field, literal(&args[0].node)?),
                    _ => return None,
                };
                condition.insert("field".into(), Value::String(field));
                let key = if matches!(op, PureOp::Eq) {
                    "equals"
                } else {
                    "notEquals"
                };
                condition.insert(key.into(), value);
            }
            other => {
                condition.insert("field".into(), Value::String(sibling(other)?));
                condition.insert("equals".into(), Value::Bool(true));
            }
        }
        Some(Value::Object(condition))
    }
}

/// Schema field declared in `:inputs`, `:outputs`, `:state`, `:response-schema`, etc.
#[derive(Debug, Clone, PartialEq)]
pub struct LispSchemaField {
    pub field_type: DataType,
    pub description: Option<String>,
    pub required: bool,
    pub nullable: Option<bool>,
    pub default: Option<Value>,
    pub example: Option<Value>,
    pub items: Option<Box<LispSchemaField>>,
    pub enum_values: Option<Vec<Value>>,
    pub integration: Option<String>,
    pub properties: Option<BTreeMap<String, LispSchemaField>>,
    pub label: Option<String>,
    pub placeholder: Option<String>,
    pub order: Option<i32>,
    pub format: Option<String>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub pattern: Option<String>,
    pub visible_when: Option<SchemaCondition>,
    pub required_when: Option<SchemaCondition>,
}

impl LispSchemaField {
    /// Render this field into the standard flat-map JSON schema shape used by
    /// runtime input validation and API metadata DTOs (zero DSL 3.9 dependency).
    pub fn to_schema_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert(
            "type".to_string(),
            Value::String(self.field_type.as_str().to_string()),
        );
        if self.required {
            obj.insert("required".to_string(), Value::Bool(true));
        }
        if let Some(nullable) = self.nullable {
            obj.insert("nullable".to_string(), Value::Bool(nullable));
        }
        if let Some(desc) = &self.description {
            obj.insert("description".to_string(), Value::String(desc.clone()));
        }
        if let Some(def) = &self.default {
            obj.insert("default".to_string(), def.clone());
        }
        if let Some(example) = &self.example {
            obj.insert("example".to_string(), example.clone());
        }
        if let Some(items) = &self.items {
            obj.insert("items".to_string(), items.to_schema_json());
        }
        if let Some(vals) = &self.enum_values {
            obj.insert("enum".to_string(), Value::Array(vals.clone()));
        }
        if let Some(integration) = &self.integration {
            obj.insert(
                "integration".to_string(),
                Value::String(integration.clone()),
            );
        }
        if let Some(props) = &self.properties {
            let mut pmap = Map::new();
            for (k, v) in props {
                pmap.insert(k.clone(), v.to_schema_json());
            }
            obj.insert("properties".to_string(), Value::Object(pmap));
        }
        if let Some(label) = &self.label {
            obj.insert("label".to_string(), Value::String(label.clone()));
        }
        if let Some(placeholder) = &self.placeholder {
            obj.insert(
                "placeholder".to_string(),
                Value::String(placeholder.clone()),
            );
        }
        if let Some(order) = self.order {
            obj.insert("order".to_string(), Value::from(order));
        }
        if let Some(fmt) = &self.format {
            obj.insert("format".to_string(), Value::String(fmt.clone()));
        }
        if let Some(min) = self.min
            && let Some(n) = serde_json::Number::from_f64(min)
        {
            obj.insert("min".to_string(), Value::Number(n));
        }
        if let Some(max) = self.max
            && let Some(n) = serde_json::Number::from_f64(max)
        {
            obj.insert("max".to_string(), Value::Number(n));
        }
        if let Some(pattern) = &self.pattern {
            obj.insert("pattern".to_string(), Value::String(pattern.clone()));
        }
        if let Some(condition) = self
            .visible_when
            .as_ref()
            .and_then(SchemaCondition::to_field_condition)
        {
            obj.insert("visibleWhen".to_string(), condition);
        }
        if let Some(condition) = self
            .required_when
            .as_ref()
            .and_then(SchemaCondition::to_field_condition)
        {
            obj.insert("requiredWhen".to_string(), condition);
        }
        Value::Object(obj)
    }
}

/// Workflow variable declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct LispVariable {
    pub var_type: DataType,
    pub value: Value,
    pub description: Option<String>,
}

/// Map key inside a data map expression (preserves keyword vs string authoring form).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MapKey {
    Keyword(String),
    Str(String),
}

impl MapKey {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Keyword(s) | Self::Str(s) => s.as_str(),
        }
    }
}

/// Built-in pure operators evaluable both in workflows and client-side (`eval.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PureOp {
    Not,
    Eq,
    Ne,
    Lt,
    Lte,
    Gt,
    Gte,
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
    First,
    Second,
    PrStr,
    /// The default a `case` expands to: fails with the value no clause matched. Internal;
    /// no symbol names it.
    NoMatchingClause,
    /// `@x` / `(deref x)` of a future bound in the same `let`: the future's value. Only the
    /// parser makes it, around a future's name.
    Deref,
    /// At the end of a `let` with futures, one of them: its failure, if no `@` raised it, is
    /// raised there; anything else gives `nil`. Internal; no symbol names it.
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
    // Arithmetic & numeric predicates
    NumEq,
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
    // `runtara.time` (instants are epoch milliseconds, UTC)
    TimeParse,
    TimeFormatIso,
    TimeFormat,
    TimePlus,
    TimeBetween,
    TimeRound,
    TimeField,
}

impl PureOp {
    /// Every variant of [`PureOp`], in declaration order.
    pub const ALL: &'static [Self] = &[
        Self::Not,
        Self::Eq,
        Self::Ne,
        Self::Lt,
        Self::Lte,
        Self::Gt,
        Self::Gte,
        Self::Str,
        Self::StartsWith,
        Self::EndsWith,
        Self::Includes,
        Self::StrTrim,
        Self::StrLowerCase,
        Self::StrUpperCase,
        Self::StrJoin,
        Self::StrSplit,
        Self::StrReplace,
        Self::StrBlank,
        Self::StrChars,
        Self::Contains,
        Self::Empty,
        Self::Count,
        Self::Some,
        Self::NilPred,
        Self::Get,
        Self::GetIn,
        Self::ParseLong,
        Self::ParseDouble,
        Self::ParseBoolean,
        Self::Boolean,
        Self::StringPred,
        Self::NumberPred,
        Self::BooleanPred,
        Self::MapPred,
        Self::VectorPred,
        Self::Assoc,
        Self::AssocIn,
        Self::Dissoc,
        Self::Merge,
        Self::SelectKeys,
        Self::Conj,
        Self::Concat,
        Self::Keys,
        Self::Vals,
        Self::Last,
        Self::Rest,
        Self::Nth,
        Self::Take,
        Self::Drop,
        Self::Distinct,
        Self::Reverse,
        Self::Flatten,
        Self::Range,
        Self::Subs,
        Self::Compare,
        Self::First,
        Self::Second,
        Self::PrStr,
        Self::NoMatchingClause,
        Self::Deref,
        Self::RaiseUnread,
        Self::SetPred,
        Self::CollPred,
        Self::IntegerPred,
        Self::IntPred,
        Self::DoublePred,
        Self::Name,
        Self::KeywordFn,
        Self::SetFn,
        Self::VecFn,
        Self::Fail,
        Self::NumEq,
        Self::Add,
        Self::Sub,
        Self::Mul,
        Self::Div,
        Self::Quot,
        Self::Mod,
        Self::Rem,
        Self::Inc,
        Self::Dec,
        Self::Min,
        Self::Max,
        Self::Abs,
        Self::ZeroPred,
        Self::PosPred,
        Self::NegPred,
        Self::EvenPred,
        Self::OddPred,
        Self::IntCast,
        Self::DoubleCast,
        Self::MathRound,
        Self::MathFloor,
        Self::MathCeil,
        Self::MathPow,
        Self::MathSqrt,
        Self::TimeParse,
        Self::TimeFormatIso,
        Self::TimeFormat,
        Self::TimePlus,
        Self::TimeBetween,
        Self::TimeRound,
        Self::TimeField,
    ];

    pub const fn as_symbol(self) -> &'static str {
        match self {
            Self::Not => "not",
            Self::Eq => "=",
            Self::Ne => "not=",
            Self::Lt => "<",
            Self::Lte => "<=",
            Self::Gt => ">",
            Self::Gte => ">=",
            Self::Str => "str",
            Self::StartsWith => "str/starts-with?",
            Self::EndsWith => "str/ends-with?",
            Self::Includes => "str/includes?",
            Self::StrTrim => "str/trim",
            Self::StrLowerCase => "str/lower-case",
            Self::StrUpperCase => "str/upper-case",
            Self::StrJoin => "str/join",
            Self::StrSplit => "str/split",
            Self::StrReplace => "str/replace",
            Self::StrBlank => "str/blank?",
            Self::StrChars => "str/chars",
            Self::Contains => "contains?",
            Self::Empty => "empty?",
            Self::Count => "count",
            Self::Some => "some?",
            Self::NilPred => "nil?",
            Self::Get => "get",
            Self::GetIn => "get-in",
            Self::ParseLong => "parse-long",
            Self::ParseDouble => "parse-double",
            Self::ParseBoolean => "parse-boolean",
            Self::Boolean => "boolean",
            Self::StringPred => "string?",
            Self::NumberPred => "number?",
            Self::BooleanPred => "boolean?",
            Self::MapPred => "map?",
            Self::VectorPred => "vector?",
            Self::Assoc => "assoc",
            Self::AssocIn => "assoc-in",
            Self::Dissoc => "dissoc",
            Self::Merge => "merge",
            Self::SelectKeys => "select-keys",
            Self::Conj => "conj",
            Self::Concat => "concat",
            Self::Keys => "keys",
            Self::Vals => "vals",
            Self::Last => "last",
            Self::Rest => "rest",
            Self::Nth => "nth",
            Self::Take => "take",
            Self::Drop => "drop",
            Self::Distinct => "distinct",
            Self::Reverse => "reverse",
            Self::Flatten => "flatten",
            Self::Range => "range",
            Self::Subs => "subs",
            Self::Compare => "compare",
            Self::First => "first",
            Self::Second => "second",
            Self::PrStr => "pr-str",
            Self::NoMatchingClause => "case",
            Self::Deref => "deref",
            Self::RaiseUnread => "future",
            Self::SetPred => "set?",
            Self::CollPred => "coll?",
            Self::IntegerPred => "integer?",
            Self::IntPred => "int?",
            Self::DoublePred => "double?",
            Self::Name => "name",
            Self::KeywordFn => "keyword",
            Self::SetFn => "set",
            Self::VecFn => "vec",
            Self::Fail => "fail",
            Self::NumEq => "==",
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "/",
            Self::Quot => "quot",
            Self::Mod => "mod",
            Self::Rem => "rem",
            Self::Inc => "inc",
            Self::Dec => "dec",
            Self::Min => "min",
            Self::Max => "max",
            Self::Abs => "abs",
            Self::ZeroPred => "zero?",
            Self::PosPred => "pos?",
            Self::NegPred => "neg?",
            Self::EvenPred => "even?",
            Self::OddPred => "odd?",
            Self::IntCast => "int",
            Self::DoubleCast => "double",
            Self::MathRound => "math/round",
            Self::MathFloor => "math/floor",
            Self::MathCeil => "math/ceil",
            Self::MathPow => "math/pow",
            Self::MathSqrt => "math/sqrt",
            Self::TimeParse => "time/parse",
            Self::TimeFormatIso => "time/format-iso",
            Self::TimeFormat => "time/format",
            Self::TimePlus => "time/plus",
            Self::TimeBetween => "time/between",
            Self::TimeRound => "time/round",
            Self::TimeField => "time/field",
        }
    }

    /// The namespace-qualified member name (`round`, `parse`, ...) for ops that
    /// live in a required namespace, with the namespace they belong to.
    pub const fn namespaced_member(self) -> Option<(RequireKind, &'static str)> {
        Some(match self {
            Self::StartsWith => (RequireKind::RuntaraString, "starts-with?"),
            Self::EndsWith => (RequireKind::RuntaraString, "ends-with?"),
            Self::Includes => (RequireKind::RuntaraString, "includes?"),
            Self::StrTrim => (RequireKind::RuntaraString, "trim"),
            Self::StrLowerCase => (RequireKind::RuntaraString, "lower-case"),
            Self::StrUpperCase => (RequireKind::RuntaraString, "upper-case"),
            Self::StrJoin => (RequireKind::RuntaraString, "join"),
            Self::StrSplit => (RequireKind::RuntaraString, "split"),
            Self::StrReplace => (RequireKind::RuntaraString, "replace"),
            Self::StrBlank => (RequireKind::RuntaraString, "blank?"),
            Self::StrChars => (RequireKind::RuntaraString, "chars"),
            Self::MathRound => (RequireKind::RuntaraMath, "round"),
            Self::MathFloor => (RequireKind::RuntaraMath, "floor"),
            Self::MathCeil => (RequireKind::RuntaraMath, "ceil"),
            Self::MathPow => (RequireKind::RuntaraMath, "pow"),
            Self::MathSqrt => (RequireKind::RuntaraMath, "sqrt"),
            Self::TimeParse => (RequireKind::RuntaraTime, "parse"),
            Self::TimeFormatIso => (RequireKind::RuntaraTime, "format-iso"),
            Self::TimeFormat => (RequireKind::RuntaraTime, "format"),
            Self::TimePlus => (RequireKind::RuntaraTime, "plus"),
            Self::TimeBetween => (RequireKind::RuntaraTime, "between"),
            Self::TimeRound => (RequireKind::RuntaraTime, "round"),
            Self::TimeField => (RequireKind::RuntaraTime, "field"),
            _ => return None,
        })
    }

    /// Resolve `member` of a required pure namespace (`runtara.string`,
    /// `runtara.math`, `runtara.time`).
    pub fn parse_namespaced_op(kind: &RequireKind, member: &str) -> Option<Self> {
        match kind {
            RequireKind::RuntaraString => Self::parse_string_op(member),
            RequireKind::RuntaraMath => Self::parse_math_op(member),
            RequireKind::RuntaraTime => Self::parse_time_op(member),
            _ => None,
        }
    }

    /// Call signature and one-line meaning, for `:doc` and arity errors.
    pub const fn signature(self) -> Option<&'static str> {
        Some(match self {
            Self::StartsWith => "(str/starts-with? s substr) — true when s starts with substr",
            Self::EndsWith => "(str/ends-with? s substr) — true when s ends with substr",
            Self::Includes => "(str/includes? s substr) — true when s contains substr",
            Self::StrTrim => "(str/trim s) — s with leading and trailing whitespace removed",
            Self::StrLowerCase => "(str/lower-case s) — s in lower case",
            Self::StrUpperCase => "(str/upper-case s) — s in upper case",
            Self::StrJoin => {
                "(str/join coll) / (str/join sep coll) — string of coll's elements joined by sep"
            }
            Self::StrSplit => {
                "(str/split s #\"delim\") / (str/split s #\"delim\" limit) — vector of parts split on a regex literal (literal/escaped text, `\\s+`, `\\s`, `\\n`, `\\r`, `\\t`, `\\r?\\n`)"
            }
            Self::StrReplace => {
                "(str/replace s match replacement) — s with every literal match replaced"
            }
            Self::StrBlank => {
                "(str/blank? s) — true when s is nil, empty, or contains only whitespace"
            }
            Self::StrChars => "(str/chars s) — vector of single-character strings",
            Self::MathRound => {
                "(math/round x) — nearest long, halves up toward +inf; (math/round x places) — a decimal rounded to 0-15 places, e.g. (math/round 220.7999 2) is 220.8"
            }
            Self::MathFloor => "(math/floor x) — largest double <= x",
            Self::MathCeil => "(math/ceil x) — smallest double >= x",
            Self::MathPow => "(math/pow base exponent) — double",
            Self::MathSqrt => "(math/sqrt x) — double",
            Self::TimeParse => {
                "(time/parse s) / (time/parse s zone) — ISO-8601 string -> epoch ms (nil if unparseable; offset-less date-times need `zone`)"
            }
            Self::TimeFormatIso => {
                "(time/format-iso ms) / (time/format-iso ms zone) — epoch ms -> \"yyyy-MM-ddTHH:mm:ss.SSS\" + Z or offset"
            }
            Self::TimeFormat => {
                "(time/format ms pattern) / (time/format ms pattern zone) — pattern tokens: yyyy yy M MM MMM MMMM d dd EEE EEEE H HH h hh m mm s ss SSS a XXX VV, and 'quoted literals'"
            }
            Self::TimePlus => {
                "(time/plus ms n unit) / (time/plus ms n unit zone) — unit :millis :seconds :minutes :hours :days :weeks :months :years; calendar units in `zone`; negative n subtracts"
            }
            Self::TimeBetween => {
                "(time/between a b unit) / (time/between a b unit zone) — whole units from a to b, truncated toward zero"
            }
            Self::TimeRound => {
                "(time/round ms unit mode) / (time/round ms unit mode zone) — mode :floor :ceil :half-expand"
            }
            Self::TimeField => {
                "(time/field ms k) / (time/field ms k zone) — k :year :month :day :hour :minute :second :millis :day-of-week (1=Mon..7=Sun) :day-of-year :offset-seconds"
            }
            _ => return None,
        })
    }

    pub fn parse_math_op(member: &str) -> Option<Self> {
        Some(match member {
            "round" => Self::MathRound,
            "floor" => Self::MathFloor,
            "ceil" => Self::MathCeil,
            "pow" => Self::MathPow,
            "sqrt" => Self::MathSqrt,
            _ => return None,
        })
    }

    pub fn parse_time_op(member: &str) -> Option<Self> {
        Some(match member {
            "parse" => Self::TimeParse,
            "format-iso" => Self::TimeFormatIso,
            "format" => Self::TimeFormat,
            "plus" => Self::TimePlus,
            "between" => Self::TimeBetween,
            "round" => Self::TimeRound,
            "field" => Self::TimeField,
            _ => return None,
        })
    }

    pub fn parse_core_symbol(sym: &str) -> Option<Self> {
        Some(match sym {
            "not" => Self::Not,
            "=" => Self::Eq,
            "not=" => Self::Ne,
            "<" => Self::Lt,
            "<=" => Self::Lte,
            ">" => Self::Gt,
            ">=" => Self::Gte,
            "str" => Self::Str,
            "contains?" => Self::Contains,
            "empty?" => Self::Empty,
            "count" => Self::Count,
            "some?" => Self::Some,
            "nil?" => Self::NilPred,
            "get" => Self::Get,
            "get-in" => Self::GetIn,
            "parse-long" => Self::ParseLong,
            "parse-double" => Self::ParseDouble,
            "parse-boolean" => Self::ParseBoolean,
            "boolean" => Self::Boolean,
            "string?" => Self::StringPred,
            "number?" => Self::NumberPred,
            "boolean?" => Self::BooleanPred,
            "map?" => Self::MapPred,
            "vector?" => Self::VectorPred,
            "assoc" => Self::Assoc,
            "assoc-in" => Self::AssocIn,
            "dissoc" => Self::Dissoc,
            "merge" => Self::Merge,
            "select-keys" => Self::SelectKeys,
            "conj" => Self::Conj,
            "concat" => Self::Concat,
            "keys" => Self::Keys,
            "vals" => Self::Vals,
            "last" => Self::Last,
            "first" => Self::First,
            "second" => Self::Second,
            "rest" => Self::Rest,
            "nth" => Self::Nth,
            "take" => Self::Take,
            "drop" => Self::Drop,
            "distinct" => Self::Distinct,
            "reverse" => Self::Reverse,
            "flatten" => Self::Flatten,
            "range" => Self::Range,
            "subs" => Self::Subs,
            "compare" => Self::Compare,
            "pr-str" => Self::PrStr,
            "fail" => Self::Fail,
            "set?" => Self::SetPred,
            "coll?" => Self::CollPred,
            "integer?" => Self::IntegerPred,
            "int?" => Self::IntPred,
            "double?" => Self::DoublePred,
            "name" => Self::Name,
            "keyword" => Self::KeywordFn,
            "set" => Self::SetFn,
            "vec" => Self::VecFn,
            "==" => Self::NumEq,
            "+" => Self::Add,
            "-" => Self::Sub,
            "*" => Self::Mul,
            "/" => Self::Div,
            "quot" => Self::Quot,
            "mod" => Self::Mod,
            "rem" => Self::Rem,
            "inc" => Self::Inc,
            "dec" => Self::Dec,
            "min" => Self::Min,
            "max" => Self::Max,
            "abs" => Self::Abs,
            "zero?" => Self::ZeroPred,
            "pos?" => Self::PosPred,
            "neg?" => Self::NegPred,
            "even?" => Self::EvenPred,
            "odd?" => Self::OddPred,
            "int" => Self::IntCast,
            "double" => Self::DoubleCast,
            _ => return None,
        })
    }

    pub fn parse_string_op(member: &str) -> Option<Self> {
        Some(match member {
            "starts-with?" => Self::StartsWith,
            "ends-with?" => Self::EndsWith,
            "includes?" => Self::Includes,
            "trim" => Self::StrTrim,
            "lower-case" => Self::StrLowerCase,
            "upper-case" => Self::StrUpperCase,
            "join" => Self::StrJoin,
            "split" => Self::StrSplit,
            "replace" => Self::StrReplace,
            "blank?" => Self::StrBlank,
            "chars" => Self::StrChars,
            _ => return None,
        })
    }

    /// Returns true if this pure op accepts 1 argument (usable as a direct callback in
    /// `filter`, `group-by`, `mapv`, `some`, `every?`, `mapcat`, `sort-by`, `pmap`).
    pub const fn accepts_unary(self) -> bool {
        matches!(
            self,
            Self::Not
                | Self::Empty
                | Self::Count
                | Self::Some
                | Self::NilPred
                | Self::ParseLong
                | Self::ParseDouble
                | Self::ParseBoolean
                | Self::Boolean
                | Self::StringPred
                | Self::NumberPred
                | Self::BooleanPred
                | Self::MapPred
                | Self::VectorPred
                | Self::Str
                | Self::StrTrim
                | Self::StrLowerCase
                | Self::StrUpperCase
                | Self::StrJoin
                | Self::StrBlank
                | Self::StrChars
                | Self::Keys
                | Self::Vals
                | Self::Last
                | Self::Rest
                | Self::Distinct
                | Self::Reverse
                | Self::Flatten
                | Self::Range
                | Self::Inc
                | Self::Dec
                | Self::Abs
                | Self::ZeroPred
                | Self::PosPred
                | Self::NegPred
                | Self::EvenPred
                | Self::OddPred
                | Self::IntCast
                | Self::DoubleCast
                | Self::MathRound
                | Self::MathFloor
                | Self::MathCeil
                | Self::MathSqrt
                | Self::TimeParse
                | Self::TimeFormatIso
                | Self::Add
                | Self::Sub
                | Self::Mul
                | Self::Div
                | Self::Min
                | Self::Max
                | Self::Merge
                | Self::Conj
                | Self::Concat
                | Self::Dissoc
                | Self::First
                | Self::Second
                | Self::PrStr
                | Self::SetPred
                | Self::CollPred
                | Self::IntegerPred
                | Self::IntPred
                | Self::DoublePred
                | Self::Name
                | Self::KeywordFn
                | Self::SetFn
                | Self::VecFn
        )
    }

    /// Returns true if this pure op can be passed directly as the 2-arg reducer
    /// function in `(reduce f coll)` or `(reduce f init coll)`.
    pub const fn accepts_binary_reduce(self) -> bool {
        matches!(
            self,
            Self::Add
                | Self::Sub
                | Self::Mul
                | Self::Div
                | Self::Quot
                | Self::Mod
                | Self::Rem
                | Self::Min
                | Self::Max
                | Self::Conj
                | Self::Merge
                | Self::Concat
                | Self::Str
        )
    }

    /// 0-arg identity value for 2-arg `(reduce f [])` when `f` is a built-in `PureOp`.
    pub fn reduce_empty_identity(self) -> Option<Value> {
        Some(match self {
            Self::Add => Value::from(0i64),
            Self::Mul => Value::from(1i64),
            Self::Str => Value::String(String::new()),
            Self::Merge => Value::Null,
            Self::Concat => Value::Array(Vec::new()),
            Self::Conj => Value::Array(Vec::new()),
            _ => return None,
        })
    }

    /// Map 1:1 to the runtime [`crate::pure_expr::PureExprOp`].
    pub const fn to_pure_expr_op(self) -> crate::pure_expr::PureExprOp {
        use crate::pure_expr::PureExprOp as E;
        match self {
            Self::Not => E::Not,
            Self::Eq => E::Eq,
            Self::Ne => E::Ne,
            Self::Lt => E::Lt,
            Self::Lte => E::Lte,
            Self::Gt => E::Gt,
            Self::Gte => E::Gte,
            Self::Str => E::Str,
            Self::StartsWith => E::StartsWith,
            Self::EndsWith => E::EndsWith,
            Self::Includes => E::Includes,
            Self::StrTrim => E::StrTrim,
            Self::StrLowerCase => E::StrLowerCase,
            Self::StrUpperCase => E::StrUpperCase,
            Self::StrJoin => E::StrJoin,
            Self::StrSplit => E::StrSplit,
            Self::StrReplace => E::StrReplace,
            Self::StrBlank => E::StrBlank,
            Self::StrChars => E::StrChars,
            Self::Contains => E::Contains,
            Self::Empty => E::Empty,
            Self::Count => E::Count,
            Self::Some => E::Some,
            Self::NilPred => E::NilPred,
            Self::Get => E::Get,
            Self::GetIn => E::GetIn,
            Self::ParseLong => E::ParseLong,
            Self::ParseDouble => E::ParseDouble,
            Self::ParseBoolean => E::ParseBoolean,
            Self::Boolean => E::Boolean,
            Self::StringPred => E::StringPred,
            Self::NumberPred => E::NumberPred,
            Self::BooleanPred => E::BooleanPred,
            Self::MapPred => E::MapPred,
            Self::VectorPred => E::VectorPred,
            Self::Assoc => E::Assoc,
            Self::AssocIn => E::AssocIn,
            Self::Dissoc => E::Dissoc,
            Self::Merge => E::Merge,
            Self::SelectKeys => E::SelectKeys,
            Self::Conj => E::Conj,
            Self::Concat => E::Concat,
            Self::Keys => E::Keys,
            Self::Vals => E::Vals,
            Self::Last => E::Last,
            Self::Rest => E::Rest,
            Self::Nth => E::Nth,
            Self::Take => E::Take,
            Self::Drop => E::Drop,
            Self::Distinct => E::Distinct,
            Self::Reverse => E::Reverse,
            Self::Flatten => E::Flatten,
            Self::Range => E::Range,
            Self::Subs => E::Subs,
            Self::Compare => E::Compare,
            Self::First => E::First,
            Self::Second => E::Second,
            Self::PrStr => E::PrStr,
            Self::NoMatchingClause => E::NoMatchingClause,
            Self::Deref => E::Deref,
            Self::RaiseUnread => E::RaiseUnread,
            Self::SetPred => E::SetPred,
            Self::CollPred => E::CollPred,
            Self::IntegerPred => E::IntegerPred,
            Self::IntPred => E::IntPred,
            Self::DoublePred => E::DoublePred,
            Self::Name => E::Name,
            Self::KeywordFn => E::KeywordFn,
            Self::SetFn => E::SetFn,
            Self::VecFn => E::VecFn,
            Self::Fail => E::Fail,
            Self::NumEq => E::NumEq,
            Self::Add => E::Add,
            Self::Sub => E::Sub,
            Self::Mul => E::Mul,
            Self::Div => E::Div,
            Self::Quot => E::Quot,
            Self::Mod => E::Mod,
            Self::Rem => E::Rem,
            Self::Inc => E::Inc,
            Self::Dec => E::Dec,
            Self::Min => E::Min,
            Self::Max => E::Max,
            Self::Abs => E::Abs,
            Self::ZeroPred => E::ZeroPred,
            Self::PosPred => E::PosPred,
            Self::NegPred => E::NegPred,
            Self::EvenPred => E::EvenPred,
            Self::OddPred => E::OddPred,
            Self::IntCast => E::IntCast,
            Self::DoubleCast => E::DoubleCast,
            Self::MathRound => E::MathRound,
            Self::MathFloor => E::MathFloor,
            Self::MathCeil => E::MathCeil,
            Self::MathPow => E::MathPow,
            Self::MathSqrt => E::MathSqrt,
            Self::TimeParse => E::TimeParse,
            Self::TimeFormatIso => E::TimeFormatIso,
            Self::TimeFormat => E::TimeFormat,
            Self::TimePlus => E::TimePlus,
            Self::TimeBetween => E::TimeBetween,
            Self::TimeRound => E::TimeRound,
            Self::TimeField => E::TimeField,
        }
    }
}

/// Literal pattern in a `(case ...)` arm.
#[derive(Debug, Clone, PartialEq)]
pub enum CaseLiteral {
    Nil,
    Bool(bool),
    Int(i64),
    BigInt(String),
    Float(f64),
    Str(String),
    Keyword(String),
}

impl CaseLiteral {
    pub fn to_json(&self) -> Value {
        match self {
            Self::Nil => Value::Null,
            Self::Bool(b) => Value::Bool(*b),
            Self::Int(n) => Value::from(*n),
            Self::BigInt(s) => Value::String(s.clone()),
            Self::Float(n) => serde_json::Number::from_f64(*n)
                .map(Value::Number)
                .unwrap_or(Value::Null),
            Self::Str(s) | Self::Keyword(s) => Value::String(s.clone()),
        }
    }
}

/// Left-hand side binding pattern inside `(let [pattern expr ...])`.
#[derive(Debug, Clone, PartialEq)]
pub enum LetPattern<E = Expr> {
    /// `_` wildcard (discards value).
    Wildcard(Span),
    /// Single lexical identifier (`order`, `req-id`).
    Ident(Spanned<String>),
    /// Map destructuring `{:keys [shipping tax] :or {tax 0} :as whole}`.
    Keys {
        keys: Vec<Spanned<String>>,
        defaults: BTreeMap<String, Spanned<E>>,
        as_name: Option<Spanned<String>>,
        span: Span,
    },
    /// Vector destructuring `[first-item second-item & more :as all]`.
    Vector {
        items: Vec<LetPattern<E>>,
        rest: Option<Box<LetPattern<E>>>,
        as_name: Option<Spanned<String>>,
        span: Span,
    },
}

impl<E> LetPattern<E> {
    pub fn span(&self) -> Span {
        match self {
            Self::Wildcard(s) => *s,
            Self::Ident(s) => s.span,
            Self::Keys { span, .. } | Self::Vector { span, .. } => *span,
        }
    }

    pub fn single_name(&self) -> Option<&str> {
        match self {
            Self::Ident(s) => Some(s.node.as_str()),
            Self::Wildcard(_) | Self::Keys { .. } | Self::Vector { .. } => None,
        }
    }

    /// The name a step bound by this pattern takes: its single name (or outer `:as` name),
    /// unless that name is one an expansion made (it starts with `__`, as `__and` or `__recur_0`
    /// do), which names nothing a user wrote.
    pub fn step_name(&self) -> Option<&str> {
        let name = match self {
            Self::Ident(s) => Some(s.node.as_str()),
            Self::Keys { as_name, .. } | Self::Vector { as_name, .. } => {
                as_name.as_ref().map(|s| s.node.as_str())
            }
            Self::Wildcard(_) => None,
        };
        name.filter(|n| !n.starts_with("__"))
    }

    pub fn bound_names(&self) -> Vec<&str> {
        let mut out = Vec::new();
        self.collect_bound_names(&mut out);
        out
    }

    fn collect_bound_names<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            Self::Wildcard(_) => {}
            Self::Ident(s) => out.push(s.node.as_str()),
            Self::Keys { keys, as_name, .. } => {
                if let Some(a) = as_name {
                    out.push(a.node.as_str());
                }
                for k in keys {
                    out.push(k.node.as_str());
                }
            }
            Self::Vector {
                items,
                rest,
                as_name,
                ..
            } => {
                if let Some(a) = as_name {
                    out.push(a.node.as_str());
                }
                for item in items {
                    item.collect_bound_names(out);
                }
                if let Some(r) = rest {
                    r.collect_bound_names(out);
                }
            }
        }
    }

    pub fn default_exprs(&self) -> Vec<&Spanned<E>> {
        let mut out = Vec::new();
        self.collect_default_exprs(&mut out);
        out
    }

    fn collect_default_exprs<'a>(&'a self, out: &mut Vec<&'a Spanned<E>>) {
        match self {
            Self::Wildcard(_) | Self::Ident(_) => {}
            Self::Keys { defaults, .. } => {
                for def in defaults.values() {
                    out.push(def);
                }
            }
            Self::Vector { items, rest, .. } => {
                for item in items {
                    item.collect_default_exprs(out);
                }
                if let Some(r) = rest {
                    r.collect_default_exprs(out);
                }
            }
        }
    }
}

/// Binding inside `(let [pattern expr ...])`.
#[derive(Debug, Clone, PartialEq)]
pub struct LetBinding<E = Expr> {
    pub pattern: LetPattern<E>,
    pub value: Spanned<E>,
}

impl<E> LetBinding<E> {
    /// Where the binding starts for its note: the pattern's outer span when present, else the
    /// value.
    pub fn span(&self) -> Span {
        let ps = self.pattern.span();
        if ps.start < ps.end && self.value.span.start < self.value.span.end {
            ps.merge(self.value.span)
        } else if ps.start < ps.end {
            ps
        } else {
            self.value.span
        }
    }

    /// The key a note above this binding is stored under ([`LispWorkflow::notes`]).
    pub fn note_key(&self) -> usize {
        self.span().start
    }
}

/// One future of a futures group: `name ^{opts}? (future expr)` in a `let`.
#[derive(Debug, Clone, PartialEq)]
pub struct ParallelBinding<E = Expr> {
    pub name: Spanned<String>,
    pub value: Spanned<E>,
    /// Span of the `(future ...)` (or `^{...} (future ...)`) form in source (`Span::default()` when constructed synthetically).
    pub form_span: Span,
    /// Optional explicit step ID (`^{:id "..."} (future ...)`).
    pub id: Option<String>,
    /// Optional human-readable step name (`^{:name "..."} (future ...)`).
    pub step_name: Option<String>,
    /// Optional deadline in milliseconds (`^{:timeout-ms ...} (future ...)`).
    pub timeout_ms: Option<Box<Spanned<E>>>,
}

/// Kind of module imported via `(ns ... (:require ...))`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequireKind {
    /// `[runtara.string :as str]`
    RuntaraString,
    /// `[runtara.math :as math]`
    RuntaraMath,
    /// `[runtara.time :as time]`
    RuntaraTime,
    /// A namespace of effects, which an embedder declares.
    Effects,
}

/// First parameter of `(defn run [data-param ctx-param?] ...)` receiving workflow input directly.
#[derive(Debug, Clone, PartialEq)]
pub enum DataParam {
    /// `(defn run [_] ...)` (input unused).
    Wildcard,
    /// `(defn run [data] ...)` (input map bound to `data` or chosen identifier).
    Ident(String),
    /// `(defn run [{:keys [orderId limit] :or {limit 20} :as data}] ...)` (direct input map destructuring).
    Destructured {
        keys: Vec<String>,
        defaults: BTreeMap<String, Spanned<Expr>>,
        as_name: Option<String>,
    },
}

/// Optional second parameter of `(defn run [data ctx-param] ...)` receiving `{:variables ... :run ...}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CtxParam {
    /// `(defn run [data ctx] ...)` where `ctx` is `{:variables ... :run ...}`.
    Ident(String),
    /// `(defn run [data {:keys [variables run]}] ...)` (any subset of `variables`, `run`).
    Destructured(Vec<String>),
}

/// Entrypoint parameter signature on `(defn run [data] ...)` or `(defn run [data {:keys [variables run]}] ...)`.
#[derive(Debug, Clone, PartialEq)]
pub struct RunParams {
    pub data: DataParam,
    pub ctx: Option<CtxParam>,
    pub span: Span,
}

impl Default for RunParams {
    fn default() -> Self {
        Self {
            data: DataParam::Ident("data".to_string()),
            ctx: None,
            span: Span::default(),
        }
    }
}

/// A file-local, strictly pure, non-recursive helper declared via `(defn- name [p1 ...] body)`.
#[derive(Debug, Clone, PartialEq)]
pub struct LispHelper {
    pub name: Spanned<String>,
    pub params: Vec<LetPattern>,
    pub body: Spanned<Expr>,
    pub span: Span,
}

impl LispHelper {
    /// Returns true if calling this helper can raise an uncaught `(fail ...)` (directly or
    /// through another `defn-` helper it calls).
    pub fn can_fail(&self) -> bool {
        self.body.node.can_fail()
    }

    /// Returns true if calling this helper can raise an uncaught `(fail ...)`, resolving calls
    /// to other helpers in `helpers`.
    pub fn can_fail_with(&self, helpers: &[LispHelper]) -> bool {
        self.body.node.can_fail_with(helpers)
    }
}

/// Module import entry declared in `(ns ... (:require [common.utils :as utils] ...))`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequireSpec {
    /// The namespace: one of the language's (`runtara.string`, `runtara.math`,
    /// `runtara.time`), or a namespace of effects.
    pub namespace: String,
    /// Optional local alias declared via `:as <alias>`.
    pub alias: Option<String>,
    pub kind: RequireKind,
    pub span: Span,
}

impl RequireKind {
    /// The language's own namespaces, each with its usual alias. All are pure. Standalone
    /// expressions may use their aliases directly; workflow files require them in
    /// `(ns ... (:require ...))` (or call them by their full `runtara.*` namespace name).
    pub const BUILTINS: [(RequireKind, &'static str, &'static str); 3] = [
        (RequireKind::RuntaraString, "runtara.string", "str"),
        (RequireKind::RuntaraMath, "runtara.math", "math"),
        (RequireKind::RuntaraTime, "runtara.time", "time"),
    ];

    /// Classify a required namespace.
    pub fn for_namespace(namespace: &str) -> Self {
        match Self::BUILTINS.iter().find(|(_, ns, _)| *ns == namespace) {
            Some((kind, _, _)) => *kind,
            None => Self::Effects,
        }
    }

    /// True for the language's own namespaces.
    pub const fn is_builtin(&self) -> bool {
        !matches!(self, Self::Effects)
    }

    /// Canonical namespace and alias of a built-in namespace.
    pub fn builtin_names(&self) -> Option<(&'static str, &'static str)> {
        Self::BUILTINS
            .iter()
            .find(|(kind, _, _)| kind == self)
            .map(|(_, ns, alias)| (*ns, *alias))
    }
}

/// `:doc` text for a built-in pure namespace (`runtara.string`, `runtara.math`, `runtara.time`,
/// or their aliases `str`, `math`, `time`); `None` for anything else.
pub fn builtin_namespace_doc(ns_or_alias: &str) -> Option<String> {
    let (title, ops): (&str, &[PureOp]) = match ns_or_alias {
        "str" | "runtara.string" => (
            "runtara.string — pure string functions.",
            &[
                PureOp::StartsWith,
                PureOp::EndsWith,
                PureOp::Includes,
                PureOp::StrTrim,
                PureOp::StrLowerCase,
                PureOp::StrUpperCase,
                PureOp::StrJoin,
                PureOp::StrSplit,
                PureOp::StrReplace,
                PureOp::StrBlank,
                PureOp::StrChars,
            ],
        ),
        "time" | "runtara.time" => (
            "runtara.time — pure, timezone-aware date functions. Instants are epoch milliseconds; zones are IANA names, \"UTC\", or offsets like \"+05:30\".",
            &[
                PureOp::TimeParse,
                PureOp::TimeFormatIso,
                PureOp::TimeFormat,
                PureOp::TimePlus,
                PureOp::TimeBetween,
                PureOp::TimeRound,
                PureOp::TimeField,
            ],
        ),
        "math" | "runtara.math" => (
            "runtara.math — numeric functions.",
            &[
                PureOp::MathRound,
                PureOp::MathFloor,
                PureOp::MathCeil,
                PureOp::MathPow,
                PureOp::MathSqrt,
            ],
        ),
        _ => return None,
    };
    let mut out = title.to_string();
    for op in ops {
        if let Some(sig) = op.signature() {
            out.push_str("\n  ");
            out.push_str(sig);
        }
    }
    Some(out)
}

impl RequireSpec {
    /// The symbol prefix used to invoke this module (`alias` if given, else `namespace`).
    pub fn call_name(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.namespace)
    }
}

/// Root workflow AST.
#[derive(Debug, Clone, PartialEq)]
pub struct LispWorkflow {
    /// The namespace from `(ns <namespace> ...)`.
    pub namespace: Option<String>,
    /// Human-readable name from `(:name config)` or derived from `namespace`.
    pub name: String,
    pub description: Option<String>,
    pub requires: Vec<RequireSpec>,
    pub helpers: Vec<LispHelper>,
    pub run_params: RunParams,
    pub inputs: BTreeMap<String, LispSchemaField>,
    pub outputs: BTreeMap<String, LispSchemaField>,
    pub variables: BTreeMap<String, LispVariable>,
    /// Every other key of `(def config {...})`, as written and in the order written. The
    /// language does not read these: they are the embedder's settings.
    pub settings: Vec<(String, Spanned<crate::sexpr::SExpr>)>,
    pub body: Spanned<Expr>,
    pub span: Span,
    /// Span of the `(ns …)` form.
    pub ns_span: Span,
    /// Span of the `(def config …)` form, when the file has one.
    pub config_span: Option<Span>,
    /// Span of the `(defn run …)` form.
    pub run_span: Span,
    /// The workflow's own note: comments above `(ns …)`, inside it, or after the last form.
    pub note: Option<String>,
    /// Every other note, keyed by the original byte offset of the construct it belongs to
    /// (see [`LispWorkflow::note_at`]). A construct a UI edit creates has no original offset,
    /// so it has no note until one is set.
    pub notes: BTreeMap<usize, String>,
    /// Sugar forms (`when`, `->`, `first`, `update`, point-free callbacks, ...) as written, so
    /// formatting prints them back instead of their expansion. Formatting metadata only: it
    /// takes no part in equality.
    pub surface: SurfaceForms,
}

/// A sugar form as written, with the expansion parsing gave it.
#[derive(Debug, Clone)]
pub struct SurfaceForm {
    pub sexpr: Spanned<crate::sexpr::SExpr>,
    pub expanded: Expr,
}

/// The sugar forms of a parsed workflow, keyed by the `(start, end)` byte span of the form.
///
/// The formatter prints a form as written only while the node at that span is still exactly
/// the expansion parsing produced: an edited node prints canonically, so the table can never
/// print something the tree no longer says.
#[derive(Debug, Clone, Default)]
pub struct SurfaceForms(pub BTreeMap<(usize, usize), Vec<SurfaceForm>>);

impl PartialEq for SurfaceForms {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl SurfaceForms {
    /// The form as written for `node` at `span`, if `node` is still its unedited expansion.
    pub fn written(&self, span: Span, node: &Expr) -> Option<&Spanned<crate::sexpr::SExpr>> {
        self.0
            .get(&(span.start, span.end))?
            .iter()
            // Forms a threading macro builds share its span and expansion; the last one
            // recorded is the outermost, the form as written.
            .rev()
            .find(|f| &f.expanded == node)
            .map(|f| &f.sexpr)
    }
}

/// Surface syntax form used when authoring a `Split` step (preserved for canonical formatting).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SplitSyntax {
    /// `(mapv (fn [item] body) coll)`
    #[default]
    Mapv,
    /// `(pmap (fn [item] body) coll)`: the items in parallel.
    Pmap,
    /// `(map-indexed (fn [idx item] body) coll)`
    MapIndexed,
    /// `(vec (map-indexed (fn [idx item] body) coll))`
    VecMapIndexed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SplitExpr {
    pub id: Option<String>,
    pub name: Option<String>,
    pub syntax: SplitSyntax,
    pub item_pattern: LetPattern,
    pub index_pattern: Option<LetPattern>,
    pub collection: Box<Spanned<Expr>>,
    /// How many items' bodies may overlap.
    pub parallelism: Option<Parallelism>,
    /// How long the whole form has, in milliseconds.
    pub timeout_ms: Option<Box<Spanned<Expr>>>,
    pub body: Box<Spanned<Expr>>,
}

/// `(loop [binding init ...] body)`. Each `recur` in tail position starts the next iteration
/// with new bindings; any other tail value is the loop's value.
///
/// A loop with an effect in it is a step, and its options come from metadata,
/// `^{:id "pages" :timeout-ms 60000} (loop ...)`. A loop with none is a pure expression like
/// any other, and has no options: [`LoopExpr::is_effectful`] tells the two apart.
#[derive(Debug, Clone, PartialEq)]
pub struct LoopExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub bindings: Vec<LetBinding<E>>,
    /// How long the whole loop has, in milliseconds.
    pub timeout_ms: Option<Box<Spanned<E>>>,
    pub body: Box<Spanned<E>>,
}

impl LoopExpr {
    /// Whether a binding's value, a pattern's default or the body holds an effect.
    pub fn is_effectful(&self) -> bool {
        self.bindings.iter().any(|b| {
            b.value.node.is_effectful()
                || b.pattern
                    .default_exprs()
                    .iter()
                    .any(|d| d.node.is_effectful())
        }) || self.body.node.is_effectful()
    }
}

/// A call of an effect, `^{options}? (ns/member args...)`. Which effect it is, and what its
/// arguments mean, is the embedder's declaration to say; the language knows only the call.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectCallExpr<E = Expr> {
    /// The effect's namespace, in full.
    pub namespace: String,
    pub member: String,
    /// The prefix the call was written with: the namespace, or the alias it was required as.
    pub invoke_alias: String,
    /// The effect's arguments, in order.
    pub args: Vec<Spanned<E>>,
    /// `:id` of the metadata options: the step's id.
    pub id: Option<String>,
    /// `:name` of the metadata options: the step's name.
    pub name: Option<String>,
    /// The other metadata options, in the order written.
    pub options: Vec<(String, Spanned<E>)>,
}

/// Unified expression AST covering pure values/ops, structured control flow, and effects.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    // Pure literals & data constructors
    Nil,
    Bool(bool),
    Int(i64),
    /// An integer literal read as a `BigInt` (beyond 64 bits, or written with `N`), as written.
    BigInt(String),
    Float(f64),
    Str(String),
    Keyword(String),
    Var(String),
    Vector(Vec<Spanned<Expr>>),
    Set(Vec<Spanned<Expr>>),
    Map(Vec<(Spanned<MapKey>, Spanned<Expr>)>),
    /// Keyword-as-function lookup `(:orderId data)` or `(:orderId data "default")`.
    KeywordLookup {
        key: String,
        target: Box<Spanned<Expr>>,
        default: Option<Box<Spanned<Expr>>>,
    },

    // Pure operations & collection combinators
    PureCall {
        op: PureOp,
        args: Vec<Spanned<Expr>>,
    },
    /// Non-destructive call to a file-local `(defn- name ...)` helper.
    /// Inlined capture-avoidingly during kernel expansion (`crate::kernel::expand_with_helpers`).
    HelperCall {
        name: String,
        args: Vec<Spanned<Expr>>,
    },
    /// A strictly pure higher-order op `(op (fn [params] body) init? collection)`: `filter`,
    /// `group-by`, `mapv`/`map`, `map-indexed`, `mapcat`, `some`, `every?`, `sort-by`,
    /// `reduce`. The parameters are `[item]`, except `map-indexed`'s (`[index item]`) and
    /// `reduce`'s (`[acc item]`); `init` is `reduce`'s initial value. An effectful `mapv`
    /// lowers to `Expr::Split` instead.
    Coll {
        op: CollOp,
        params: Vec<LetPattern>,
        body: Box<Spanned<Expr>>,
        collection: Box<Spanned<Expr>>,
        init: Option<Box<Spanned<Expr>>>,
    },

    // Structured control flow
    Let {
        bindings: Vec<LetBinding>,
        body: Box<Spanned<Expr>>,
    },
    Do(Vec<Spanned<Expr>>),
    /// A group of `(future ...)` bindings of one `let`: each branch runs in parallel.
    /// Evaluates each branch concurrently and returns `{:branch-a v1 :branch-b v2}`.
    Parallel {
        branches: Vec<ParallelBinding>,
    },
    If {
        cond: Box<Spanned<Expr>>,
        then_branch: Box<Spanned<Expr>>,
        else_branch: Option<Box<Spanned<Expr>>>,
    },
    When {
        cond: Box<Spanned<Expr>>,
        body: Box<Spanned<Expr>>,
    },
    WhenNot {
        cond: Box<Spanned<Expr>>,
        body: Box<Spanned<Expr>>,
    },
    IfNot {
        cond: Box<Spanned<Expr>>,
        then_branch: Box<Spanned<Expr>>,
        else_branch: Option<Box<Spanned<Expr>>>,
    },
    IfLet {
        binding: Box<LetBinding>,
        then_branch: Box<Spanned<Expr>>,
        else_branch: Option<Box<Spanned<Expr>>>,
    },
    WhenLet {
        binding: Box<LetBinding>,
        body: Box<Spanned<Expr>>,
    },
    And(Vec<Spanned<Expr>>),
    Or(Vec<Spanned<Expr>>),
    Case {
        scrutinee: Box<Spanned<Expr>>,
        arms: Vec<(Spanned<CaseLiteral>, Spanned<Expr>)>,
        else_branch: Option<Box<Spanned<Expr>>>,
    },
    Cond {
        arms: Vec<(Spanned<Expr>, Spanned<Expr>)>,
        else_branch: Option<Box<Spanned<Expr>>>,
    },
    Try {
        body: Box<Spanned<Expr>>,
        error_pattern: LetPattern,
        catch_arms: Vec<(Spanned<Expr>, Spanned<Expr>)>,
        else_branch: Option<Box<Spanned<Expr>>>,
    },

    // Effects and the control forms that hold them
    /// A call of an effect: `(ns/member args... {options})`.
    Call(EffectCallExpr),
    /// `(fn [params] body)` as an argument or an option of a call. The language gives it no
    /// meaning there: a form of the embedder's takes it, or the call is refused.
    Fn {
        params: Vec<LetPattern>,
        body: Box<Spanned<Expr>>,
    },
    Split(SplitExpr),
    Loop(LoopExpr),
    Recur(Vec<Spanned<Expr>>),
}

impl Expr {
    /// Returns true if this expression is an effectful step form (or contains one).
    pub fn is_effectful(&self) -> bool {
        match self {
            Expr::Nil
            | Expr::Bool(_)
            | Expr::Int(_)
            | Expr::BigInt(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Keyword(_)
            | Expr::Var(_) => false,
            Expr::Vector(items) | Expr::Set(items) => items.iter().any(|i| i.node.is_effectful()),
            Expr::Map(entries) => entries.iter().any(|(_, v)| v.node.is_effectful()),
            Expr::KeywordLookup {
                target, default, ..
            } => {
                target.node.is_effectful()
                    || default.as_ref().is_some_and(|d| d.node.is_effectful())
            }
            Expr::PureCall { args, .. } => args.iter().any(|a| a.node.is_effectful()),
            Expr::HelperCall { args, .. } => args.iter().any(|a| a.node.is_effectful()),
            Expr::Coll {
                body,
                collection,
                init,
                ..
            } => {
                init.as_ref().is_some_and(|i| i.node.is_effectful())
                    || collection.node.is_effectful()
                    || body.node.is_effectful()
            }
            Expr::Let { bindings, body } => {
                bindings.iter().any(|b| {
                    b.value.node.is_effectful()
                        || b.pattern
                            .default_exprs()
                            .iter()
                            .any(|d| d.node.is_effectful())
                }) || body.node.is_effectful()
            }
            Expr::Do(exprs) => exprs.iter().any(|e| e.node.is_effectful()),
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
                cond.node.is_effectful()
                    || then_branch.node.is_effectful()
                    || else_branch.as_ref().is_some_and(|e| e.node.is_effectful())
            }
            Expr::When { cond, body } | Expr::WhenNot { cond, body } => {
                cond.node.is_effectful() || body.node.is_effectful()
            }
            Expr::IfLet {
                binding,
                then_branch,
                else_branch,
            } => {
                binding.value.node.is_effectful()
                    || binding
                        .pattern
                        .default_exprs()
                        .iter()
                        .any(|d| d.node.is_effectful())
                    || then_branch.node.is_effectful()
                    || else_branch.as_ref().is_some_and(|e| e.node.is_effectful())
            }
            Expr::WhenLet { binding, body } => {
                binding.value.node.is_effectful()
                    || binding
                        .pattern
                        .default_exprs()
                        .iter()
                        .any(|d| d.node.is_effectful())
                    || body.node.is_effectful()
            }
            Expr::And(items) | Expr::Or(items) => items.iter().any(|i| i.node.is_effectful()),
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                scrutinee.node.is_effectful()
                    || arms.iter().any(|(_, b)| b.node.is_effectful())
                    || else_branch.as_ref().is_some_and(|e| e.node.is_effectful())
            }
            Expr::Cond { arms, else_branch } => {
                arms.iter()
                    .any(|(c, b)| c.node.is_effectful() || b.node.is_effectful())
                    || else_branch.as_ref().is_some_and(|e| e.node.is_effectful())
            }
            // A function is a value where it stands: what it does, it does when a form runs it.
            Expr::Fn { .. } => false,
            Expr::Try {
                body,
                catch_arms,
                else_branch,
                ..
            } => {
                body.node.is_effectful()
                    || catch_arms
                        .iter()
                        .any(|(c, b)| c.node.is_effectful() || b.node.is_effectful())
                    || else_branch.as_ref().is_some_and(|e| e.node.is_effectful())
            }
            Expr::Parallel { .. } | Expr::Call(_) | Expr::Split(_) => true,
            Expr::Loop(l) => l.is_effectful(),
            // `recur` starts the next iteration; it is as effectful as its arguments.
            Expr::Recur(args) => args.iter().any(|a| a.node.is_effectful()),
        }
    }

    /// Returns true if this expression is a step: a call of an effect, a split, or a loop
    /// with an effect in it.
    pub fn is_effect_step(&self) -> bool {
        match self {
            Expr::Call(_) | Expr::Split(_) => true,
            Expr::Loop(l) => l.is_effectful(),
            _ => false,
        }
    }

    /// Returns true if this expression directly contains `(fail ...)` (without descending into
    /// inlined `defn-` helper bodies or pure `loop` bodies).
    pub fn contains_direct_fail(&self) -> bool {
        match self {
            Expr::Nil
            | Expr::Bool(_)
            | Expr::Int(_)
            | Expr::BigInt(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Keyword(_)
            | Expr::Var(_)
            | Expr::Fn { .. } => false,
            Expr::PureCall {
                op: PureOp::Fail, ..
            } => true,
            Expr::PureCall { args, .. }
            | Expr::HelperCall { args, .. }
            | Expr::Vector(args)
            | Expr::Set(args)
            | Expr::Do(args)
            | Expr::Recur(args) => args.iter().any(|a| a.node.contains_direct_fail()),
            Expr::Map(entries) => entries.iter().any(|(_, v)| v.node.contains_direct_fail()),
            Expr::KeywordLookup {
                target, default, ..
            } => {
                target.node.contains_direct_fail()
                    || default
                        .as_ref()
                        .is_some_and(|d| d.node.contains_direct_fail())
            }
            Expr::Coll {
                op,
                params,
                body,
                collection,
                init,
                ..
            } => {
                init.as_ref().is_some_and(|i| i.node.contains_direct_fail())
                    || collection.node.contains_direct_fail()
                    || params.iter().any(|p| {
                        p.default_exprs()
                            .iter()
                            .any(|d| d.node.contains_direct_fail())
                    })
                    || (matches!(op, CollOp::Mapv { .. } | CollOp::MapIndexed { .. })
                        && body.node.contains_direct_fail())
            }
            Expr::Let { bindings, body } => {
                bindings.iter().any(|b| {
                    b.value.node.contains_direct_fail()
                        || b.pattern
                            .default_exprs()
                            .iter()
                            .any(|d| d.node.contains_direct_fail())
                }) || body.node.contains_direct_fail()
            }
            Expr::Parallel { branches } => {
                branches.iter().any(|b| b.value.node.contains_direct_fail())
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
                cond.node.contains_direct_fail()
                    || then_branch.node.contains_direct_fail()
                    || else_branch
                        .as_ref()
                        .is_some_and(|e| e.node.contains_direct_fail())
            }
            Expr::When { cond, body } | Expr::WhenNot { cond, body } => {
                cond.node.contains_direct_fail() || body.node.contains_direct_fail()
            }
            Expr::IfLet {
                binding,
                then_branch,
                else_branch,
            } => {
                binding.value.node.contains_direct_fail()
                    || binding
                        .pattern
                        .default_exprs()
                        .iter()
                        .any(|d| d.node.contains_direct_fail())
                    || then_branch.node.contains_direct_fail()
                    || else_branch
                        .as_ref()
                        .is_some_and(|e| e.node.contains_direct_fail())
            }
            Expr::WhenLet { binding, body } => {
                binding.value.node.contains_direct_fail()
                    || binding
                        .pattern
                        .default_exprs()
                        .iter()
                        .any(|d| d.node.contains_direct_fail())
                    || body.node.contains_direct_fail()
            }
            Expr::And(items) | Expr::Or(items) => {
                items.iter().any(|i| i.node.contains_direct_fail())
            }
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                scrutinee.node.contains_direct_fail()
                    || arms.iter().any(|(_, b)| b.node.contains_direct_fail())
                    || else_branch
                        .as_ref()
                        .is_some_and(|e| e.node.contains_direct_fail())
            }
            Expr::Cond { arms, else_branch } => {
                arms.iter()
                    .any(|(c, b)| c.node.contains_direct_fail() || b.node.contains_direct_fail())
                    || else_branch
                        .as_ref()
                        .is_some_and(|e| e.node.contains_direct_fail())
            }
            Expr::Try {
                body,
                error_pattern,
                catch_arms,
                else_branch,
            } => {
                body.node.contains_direct_fail()
                    || error_pattern
                        .default_exprs()
                        .iter()
                        .any(|d| d.node.contains_direct_fail())
                    || catch_arms.iter().any(|(c, b)| {
                        c.node.contains_direct_fail() || b.node.contains_direct_fail()
                    })
                    || else_branch
                        .as_ref()
                        .is_some_and(|e| e.node.contains_direct_fail())
            }
            Expr::Call(call) => {
                call.args.iter().any(|a| a.node.contains_direct_fail())
                    || call
                        .options
                        .iter()
                        .any(|(_, v)| v.node.contains_direct_fail())
            }
            Expr::Split(s) => {
                s.collection.node.contains_direct_fail()
                    || s.item_pattern
                        .default_exprs()
                        .iter()
                        .any(|d| d.node.contains_direct_fail())
                    || s.index_pattern.as_ref().is_some_and(|p| {
                        p.default_exprs()
                            .iter()
                            .any(|d| d.node.contains_direct_fail())
                    })
                    || s.timeout_ms
                        .as_ref()
                        .is_some_and(|t| t.node.contains_direct_fail())
                    || s.body.node.contains_direct_fail()
            }
            Expr::Loop(l) => {
                l.is_effectful()
                    && (l.bindings.iter().any(|b| {
                        b.value.node.contains_direct_fail()
                            || b.pattern
                                .default_exprs()
                                .iter()
                                .any(|d| d.node.contains_direct_fail())
                    }) || l
                        .timeout_ms
                        .as_ref()
                        .is_some_and(|t| t.node.contains_direct_fail())
                        || l.body.node.contains_direct_fail())
            }
        }
    }

    /// Returns true if this expression should project as structured flow nodes rather than a
    /// single pure binding chip: either it is effectful, or it directly contains `(fail ...)`.
    /// Unlike [`Expr::is_effectful`], this does not affect durability or lowering.
    pub fn has_flow_nodes(&self) -> bool {
        self.is_effectful() || self.contains_direct_fail()
    }

    /// Returns true if evaluating this expression can raise an uncaught `(fail ...)` directly
    /// (without resolving `defn-` helper bodies).
    pub fn can_fail(&self) -> bool {
        self.can_fail_with(&[])
    }

    /// Returns true if evaluating this expression can raise an uncaught `(fail ...)` (directly or
    /// transitively through a `defn-` helper call in `helpers`).
    pub fn can_fail_with(&self, helpers: &[LispHelper]) -> bool {
        let mut visiting = std::collections::HashSet::new();
        self.can_fail_inner(helpers, &mut visiting)
    }

    fn can_fail_inner<'a>(
        &'a self,
        helpers: &'a [LispHelper],
        visiting: &mut std::collections::HashSet<&'a str>,
    ) -> bool {
        let cf =
            |e: &'a Expr, v: &mut std::collections::HashSet<&'a str>| e.can_fail_inner(helpers, v);
        match self {
            Expr::Nil
            | Expr::Bool(_)
            | Expr::Int(_)
            | Expr::BigInt(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Keyword(_)
            | Expr::Var(_)
            | Expr::Fn { .. } => false,
            Expr::PureCall {
                op: PureOp::Fail | PureOp::NoMatchingClause,
                ..
            } => true,
            Expr::PureCall { args, .. }
            | Expr::Vector(args)
            | Expr::Set(args)
            | Expr::Do(args)
            | Expr::Recur(args) => args.iter().any(|a| cf(&a.node, visiting)),
            Expr::HelperCall { name, args } => {
                if args.iter().any(|a| cf(&a.node, visiting)) {
                    return true;
                }
                if let Some(h) = helpers.iter().find(|h| h.name.node == *name)
                    && visiting.insert(h.name.node.as_str())
                {
                    let res = h
                        .params
                        .iter()
                        .any(|p| p.default_exprs().iter().any(|d| cf(&d.node, visiting)))
                        || cf(&h.body.node, visiting);
                    visiting.remove(h.name.node.as_str());
                    return res;
                }
                false
            }
            Expr::Map(entries) => entries.iter().any(|(_, v)| cf(&v.node, visiting)),
            Expr::KeywordLookup {
                target, default, ..
            } => {
                cf(&target.node, visiting)
                    || default.as_ref().is_some_and(|d| cf(&d.node, visiting))
            }
            Expr::Coll {
                params,
                body,
                collection,
                init,
                ..
            } => {
                init.as_ref().is_some_and(|i| cf(&i.node, visiting))
                    || cf(&collection.node, visiting)
                    || params
                        .iter()
                        .any(|p| p.default_exprs().iter().any(|d| cf(&d.node, visiting)))
                    || cf(&body.node, visiting)
            }
            Expr::Let { bindings, body } => {
                bindings.iter().any(|b| {
                    cf(&b.value.node, visiting)
                        || b.pattern
                            .default_exprs()
                            .iter()
                            .any(|d| cf(&d.node, visiting))
                }) || cf(&body.node, visiting)
            }
            Expr::Parallel { branches } => branches.iter().any(|b| cf(&b.value.node, visiting)),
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
                cf(&cond.node, visiting)
                    || cf(&then_branch.node, visiting)
                    || else_branch.as_ref().is_some_and(|e| cf(&e.node, visiting))
            }
            Expr::When { cond, body } | Expr::WhenNot { cond, body } => {
                cf(&cond.node, visiting) || cf(&body.node, visiting)
            }
            Expr::IfLet {
                binding,
                then_branch,
                else_branch,
            } => {
                cf(&binding.value.node, visiting)
                    || binding
                        .pattern
                        .default_exprs()
                        .iter()
                        .any(|d| cf(&d.node, visiting))
                    || cf(&then_branch.node, visiting)
                    || else_branch.as_ref().is_some_and(|e| cf(&e.node, visiting))
            }
            Expr::WhenLet { binding, body } => {
                cf(&binding.value.node, visiting)
                    || binding
                        .pattern
                        .default_exprs()
                        .iter()
                        .any(|d| cf(&d.node, visiting))
                    || cf(&body.node, visiting)
            }
            Expr::And(items) | Expr::Or(items) => items.iter().any(|i| cf(&i.node, visiting)),
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                cf(&scrutinee.node, visiting)
                    || arms.iter().any(|(_, b)| cf(&b.node, visiting))
                    || else_branch.as_ref().is_some_and(|e| cf(&e.node, visiting))
            }
            Expr::Cond { arms, else_branch } => {
                arms.iter()
                    .any(|(c, b)| cf(&c.node, visiting) || cf(&b.node, visiting))
                    || else_branch.as_ref().is_some_and(|e| cf(&e.node, visiting))
            }
            Expr::Try {
                error_pattern,
                catch_arms,
                else_branch,
                ..
            } => {
                // `try` always catches errors from `body` (a `cond` handler without `:else`
                // evaluates to `nil` when unmatched), so only a failing handler can propagate.
                error_pattern
                    .default_exprs()
                    .iter()
                    .any(|d| cf(&d.node, visiting))
                    || catch_arms
                        .iter()
                        .any(|(c, b)| cf(&c.node, visiting) || cf(&b.node, visiting))
                    || else_branch.as_ref().is_some_and(|e| cf(&e.node, visiting))
            }
            Expr::Call(call) => {
                call.args.iter().any(|a| cf(&a.node, visiting))
                    || call.options.iter().any(|(_, v)| cf(&v.node, visiting))
            }
            Expr::Split(s) => {
                cf(&s.collection.node, visiting)
                    || s.item_pattern
                        .default_exprs()
                        .iter()
                        .any(|d| cf(&d.node, visiting))
                    || s.index_pattern
                        .as_ref()
                        .is_some_and(|p| p.default_exprs().iter().any(|d| cf(&d.node, visiting)))
                    || s.timeout_ms.as_ref().is_some_and(|t| cf(&t.node, visiting))
                    || cf(&s.body.node, visiting)
            }
            Expr::Loop(l) => {
                l.bindings.iter().any(|b| {
                    cf(&b.value.node, visiting)
                        || b.pattern
                            .default_exprs()
                            .iter()
                            .any(|d| cf(&d.node, visiting))
                }) || l.timeout_ms.as_ref().is_some_and(|t| cf(&t.node, visiting))
                    || cf(&l.body.node, visiting)
            }
        }
    }

    /// Returns true if this expression contains pure error-handling / mapping control flow over
    /// calls that can fail (without resolving `defn-` helper bodies).
    pub fn has_expandable_control_flow(&self) -> bool {
        self.has_expandable_control_flow_with(&[])
    }

    /// Returns true if this expression contains pure error-handling / mapping control flow over
    /// calls that can fail (such as `(try ...)` or `(mapv (fn [x] (try ...)) xs)` over a `defn-`
    /// helper that calls `(fail ...)`), used when `expand_pure_control_flow` is enabled.
    pub fn has_expandable_control_flow_with(&self, helpers: &[LispHelper]) -> bool {
        if self.has_flow_nodes() {
            return true;
        }
        let hcf = |e: &Expr| e.has_expandable_control_flow_with(helpers);
        let cf = |e: &Expr| e.can_fail_with(helpers);
        match self {
            Expr::Try {
                body,
                catch_arms,
                else_branch,
                ..
            } => {
                cf(&body.node)
                    || hcf(&body.node)
                    || catch_arms
                        .iter()
                        .any(|(c, b)| cf(&c.node) || cf(&b.node) || hcf(&b.node))
                    || else_branch
                        .as_ref()
                        .is_some_and(|e| cf(&e.node) || hcf(&e.node))
            }
            Expr::Coll {
                op: CollOp::Mapv { .. } | CollOp::MapIndexed { .. },
                body,
                collection,
                init,
                ..
            } => {
                init.as_ref().is_some_and(|i| hcf(&i.node))
                    || hcf(&collection.node)
                    || hcf(&body.node)
                    || cf(&body.node)
            }
            Expr::Let { bindings, body } => {
                bindings.iter().any(|b| {
                    hcf(&b.value.node) || b.pattern.default_exprs().iter().any(|d| hcf(&d.node))
                }) || hcf(&body.node)
            }
            Expr::Do(items) | Expr::Vector(items) | Expr::Set(items) | Expr::Recur(items) => {
                items.iter().any(|e| hcf(&e.node))
            }
            Expr::Map(entries) => entries.iter().any(|(_, v)| hcf(&v.node)),
            Expr::PureCall { args, .. } | Expr::HelperCall { args, .. } => {
                args.iter().any(|a| hcf(&a.node))
            }
            Expr::KeywordLookup {
                target, default, ..
            } => hcf(&target.node) || default.as_ref().is_some_and(|d| hcf(&d.node)),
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
                hcf(&cond.node)
                    || hcf(&then_branch.node)
                    || else_branch.as_ref().is_some_and(|e| hcf(&e.node))
            }
            Expr::When { cond, body } | Expr::WhenNot { cond, body } => {
                hcf(&cond.node) || hcf(&body.node)
            }
            Expr::IfLet {
                binding,
                then_branch,
                else_branch,
            } => {
                hcf(&binding.value.node)
                    || binding.pattern.default_exprs().iter().any(|d| hcf(&d.node))
                    || hcf(&then_branch.node)
                    || else_branch.as_ref().is_some_and(|e| hcf(&e.node))
            }
            Expr::WhenLet { binding, body } => {
                hcf(&binding.value.node)
                    || binding.pattern.default_exprs().iter().any(|d| hcf(&d.node))
                    || hcf(&body.node)
            }
            Expr::And(items) | Expr::Or(items) => items.iter().any(|i| hcf(&i.node)),
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                hcf(&scrutinee.node)
                    || arms.iter().any(|(_, b)| hcf(&b.node))
                    || else_branch.as_ref().is_some_and(|e| hcf(&e.node))
            }
            Expr::Cond { arms, else_branch } => {
                arms.iter().any(|(c, b)| hcf(&c.node) || hcf(&b.node))
                    || else_branch.as_ref().is_some_and(|e| hcf(&e.node))
            }
            _ => false,
        }
    }

    /// Returns the explicit `:id` configured on a step, if any.
    pub fn explicit_id(&self) -> Option<&str> {
        match self {
            Expr::Call(s) => s.id.as_deref(),
            Expr::Split(s) => s.id.as_deref(),
            Expr::Loop(s) => s.id.as_deref(),
            _ => None,
        }
    }

    /// Returns the human-readable `:name` configured on a step, if any.
    pub fn step_name(&self) -> Option<&str> {
        match self {
            Expr::Call(s) => s.name.as_deref(),
            Expr::Split(s) => s.name.as_deref(),
            Expr::Loop(s) => s.name.as_deref(),
            _ => None,
        }
    }
}

// ============================================================================
// Visual Layout Sidecar (strictly decoupled from Lisp source)
// ============================================================================

pub const LAYOUT_SIDECAR_VERSION: u32 = 1;

fn default_layout_version() -> u32 {
    LAYOUT_SIDECAR_VERSION
}

/// Canvas viewport state stored in `LayoutSidecar`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Viewport {
    pub x: f64,
    pub y: f64,
    pub zoom: f64,
}

/// Per-node layout overrides keyed by durable step ID.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NodeLayout {
    #[serde(default)]
    pub position: Position,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collapsed: Option<bool>,
}

/// Optional visual layout sidecar decoupled from the Lisp workflow source.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LayoutSidecar {
    #[serde(default = "default_layout_version")]
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport: Option<Viewport>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub nodes: BTreeMap<String, NodeLayout>,
}

impl Default for LayoutSidecar {
    fn default() -> Self {
        Self {
            schema_version: LAYOUT_SIDECAR_VERSION,
            viewport: None,
            nodes: BTreeMap::new(),
        }
    }
}

impl LispWorkflow {
    /// The note of the construct whose original span starts at `key`, if it has one.
    pub fn note_at(&self, key: usize) -> Option<&str> {
        if key == 0 {
            return None;
        }
        self.notes.get(&key).map(String::as_str)
    }
}

/// Storage/API document pairing Lisp source with its optional visual sidecar.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkflowDocument {
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<LayoutSidecar>,
}

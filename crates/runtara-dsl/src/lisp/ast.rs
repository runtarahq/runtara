// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Strongly typed AST and LayoutSidecar types for the Runtara Lisp PoC.

use std::collections::{BTreeMap, BTreeSet};
use std::num::{NonZeroU32, NonZeroU64};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub use crate::pure_expr::CollOp;
use crate::{ErrorCategory, ErrorSeverity, LabelConcurrency, Position, WaitForInstancesMode};

use super::span::{Span, Spanned};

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

/// Log level (aligned with `ErrorSeverity::Warning` using `"warning"`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum LispLogLevel {
    Debug,
    #[default]
    Info,
    Warning,
    Error,
}

impl LispLogLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }

    pub fn parse_keyword(kw: &str) -> Option<Self> {
        Some(match kw {
            "debug" => Self::Debug,
            "info" => Self::Info,
            "warning" => Self::Warning,
            "error" => Self::Error,
            _ => return None,
        })
    }
}

/// Child workflow version: `:latest` or a positive integer (`>= 1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LispChildVersion {
    Latest,
    Specific(NonZeroU32),
}

/// Split concurrency setting: bounded positive integer or `:unlimited`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Parallelism {
    Bounded(NonZeroU32),
    Unlimited,
}

/// Conversation compaction strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LispCompactionStrategy {
    Summarize,
    SlidingWindow,
}

impl LispCompactionStrategy {
    pub const fn as_keyword(self) -> &'static str {
        match self {
            Self::Summarize => "summarize",
            Self::SlidingWindow => "sliding-window",
        }
    }
}

/// Compaction config for `ai-agent` `:memory`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LispCompactionConfig {
    pub max_messages: Option<NonZeroU32>,
    pub strategy: Option<LispCompactionStrategy>,
}

/// Inline memory provider configuration on `ai-agent`.
#[derive(Debug, Clone, PartialEq)]
pub struct LispAiMemory<E = Expr> {
    pub agent_id: String,
    pub connection: Option<Box<Spanned<E>>>,
    pub conversation_id: Box<Spanned<E>>,
    pub compaction: Option<LispCompactionConfig>,
}

/// Inline MCP server configuration on `ai-agent`.
#[derive(Debug, Clone, PartialEq)]
pub struct LispAiMcpServer<E = Expr> {
    pub connection: Box<Spanned<E>>,
}

/// Inline tool declaration on `ai-agent`.
#[derive(Debug, Clone, PartialEq)]
pub enum LispAiTool<E = Expr> {
    Agent {
        description: Option<String>,
        agent_id: String,
        capability_id: String,
        connection: Option<Box<Spanned<E>>>,
        fixed_inputs: BTreeMap<String, Spanned<E>>,
        max_retries: Option<u32>,
        retry_delay_ms: Option<u64>,
        timeout_ms: Option<Box<Spanned<E>>>,
    },
    EmbedWorkflow {
        description: Option<String>,
        child_workflow_id: String,
        child_version: LispChildVersion,
        fixed_inputs: BTreeMap<String, Spanned<E>>,
        max_retries: Option<u32>,
        retry_delay_ms: Option<u64>,
        timeout_ms: Option<Box<Spanned<E>>>,
    },
    WaitForSignal {
        description: Option<String>,
        timeout_ms: Option<Box<Spanned<E>>>,
        response_schema: BTreeMap<String, LispSchemaField>,
        action: Option<LispWaitForSignalAction<E>>,
    },
}

/// Pure predicate on a schema field (`:visible-when (fn [form] ...)`).
#[derive(Debug, Clone, PartialEq)]
pub struct SchemaCondition {
    pub param: Spanned<String>,
    pub body: Box<Spanned<Expr>>,
}

impl SchemaCondition {
    /// The condition as the JSON field condition the server and forms check
    /// (`{"field", "equals"}` / `{"field", "notEquals"}`), when it has one of
    /// the shapes that maps onto it: `(= (:sibling r) value)`,
    /// `(not= (:sibling r) value)` (either argument order), or `(:sibling r)`
    /// (the sibling is `true`). `None` for any other condition.
    pub fn to_field_condition(&self) -> Option<Value> {
        let sibling = |expr: &Expr| -> Option<String> {
            match expr {
                Expr::KeywordLookup {
                    key,
                    target,
                    default: None,
                } => match &target.node {
                    Expr::Path(p) if p.root == self.param.node && p.segments.is_empty() => {
                        Some(key.clone())
                    }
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

/// Dot-separated lexical path (e.g. `data.orderId`, `order.customer.name`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathExpr {
    pub root: String,
    pub segments: Vec<String>,
}

impl PathExpr {
    pub fn from_symbol(sym: &str) -> Self {
        let mut parts = sym.split('.');
        let root = parts.next().unwrap_or("").to_string();
        let segments = parts.map(str::to_string).collect();
        Self { root, segments }
    }

    pub fn to_dotted(&self) -> String {
        if self.segments.is_empty() {
            self.root.clone()
        } else {
            format!("{}.{}", self.root, self.segments.join("."))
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
    SetPred,
    CollPred,
    IntegerPred,
    IntPred,
    DoublePred,
    Name,
    KeywordFn,
    SetFn,
    VecFn,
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
            Self::SetPred => "set?",
            Self::CollPred => "coll?",
            Self::IntegerPred => "integer?",
            Self::IntPred => "int?",
            Self::DoublePred => "double?",
            Self::Name => "name",
            Self::KeywordFn => "keyword",
            Self::SetFn => "set",
            Self::VecFn => "vec",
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
                "(time/format ms pattern) / (time/format ms pattern zone) — Java pattern letters, e.g. \"dd MMM yyyy HH:mm\", \"EEEE\""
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
                "(time/field ms k) / (time/field ms k zone) — k :year :month :day :hour :minute :second :millis :day-of-week :day-of-year :offset-seconds"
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
            "set?" => Self::SetPred,
            "coll?" => Self::CollPred,
            "integer?" => Self::IntegerPred,
            "int?" => Self::IntPred,
            "double?" => Self::DoublePred,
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
                | Self::NoMatchingClause
                | Self::Deref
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
            Self::SetPred => E::SetPred,
            Self::CollPred => E::CollPred,
            Self::IntegerPred => E::IntegerPred,
            Self::IntPred => E::IntPred,
            Self::DoublePred => E::DoublePred,
            Self::Name => E::Name,
            Self::KeywordFn => E::KeywordFn,
            Self::SetFn => E::SetFn,
            Self::VecFn => E::VecFn,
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
    Wildcard,
    /// Single lexical identifier (`order`, `req-id`).
    Ident(Spanned<String>),
    /// Map destructuring `{:keys [shipping tax] :or {tax 0}}`.
    Keys {
        keys: Vec<Spanned<String>>,
        defaults: BTreeMap<String, Spanned<E>>,
    },
    /// Vector destructuring `[first-item second-item & more]`.
    Vector {
        items: Vec<LetPattern<E>>,
        rest: Option<Box<LetPattern<E>>>,
    },
}

impl<E> LetPattern<E> {
    pub fn single_name(&self) -> Option<&str> {
        match self {
            Self::Ident(s) => Some(s.node.as_str()),
            Self::Wildcard | Self::Keys { .. } | Self::Vector { .. } => None,
        }
    }

    /// The name a step bound by this pattern takes: its single name, unless that name is one
    /// an expansion made (it starts with `__`, as `__and` or `__recur_0` do), which names
    /// nothing a user wrote.
    pub fn step_name(&self) -> Option<&str> {
        self.single_name().filter(|n| !n.starts_with("__"))
    }

    pub fn bound_names(&self) -> Vec<&str> {
        let mut out = Vec::new();
        self.collect_bound_names(&mut out);
        out
    }

    fn collect_bound_names<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            Self::Wildcard => {}
            Self::Ident(s) => out.push(s.node.as_str()),
            Self::Keys { keys, .. } => {
                for k in keys {
                    out.push(k.node.as_str());
                }
            }
            Self::Vector { items, rest } => {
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
            Self::Wildcard | Self::Ident(_) => {}
            Self::Keys { defaults, .. } => {
                for def in defaults.values() {
                    out.push(def);
                }
            }
            Self::Vector { items, rest } => {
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
    /// Where the binding starts for its note: the bound name (or first destructured key) when
    /// the pattern carries a span, else the value.
    pub fn span(&self) -> Span {
        let pat_span = match &self.pattern {
            LetPattern::Ident(s) => Some(s.span),
            LetPattern::Keys { keys, .. } => keys.first().map(|k| k.span),
            LetPattern::Wildcard | LetPattern::Vector { .. } => None,
        };
        match pat_span {
            Some(ps) if ps.start < ps.end && self.value.span.start < self.value.span.end => {
                ps.merge(self.value.span)
            }
            _ => self.value.span,
        }
    }

    /// The key a note above this binding is stored under ([`LispWorkflow::notes`]).
    pub fn note_key(&self) -> usize {
        self.span().start
    }
}

/// One future of a futures group: `name (future expr)` in a `let`.
#[derive(Debug, Clone, PartialEq)]
pub struct ParallelBinding<E = Expr> {
    pub name: Spanned<String>,
    pub value: Spanned<E>,
}

/// Kind of module imported via `(ns ... (:require ...))`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequireKind {
    /// `[runtara.core :as wf]`
    Core,
    /// `[runtara.string :as str]`
    RuntaraString,
    /// `[runtara.math :as math]`
    RuntaraMath,
    /// `[runtara.time :as time]`
    RuntaraTime,
    /// Agent namespace (e.g. `common.utils`, `premium.shopify`, `my-agent`)
    Agent,
    /// Child workflow namespace (`workflow.<child-id>`)
    Workflow { version: LispChildVersion },
}

/// First parameter of `(defn run [data-param ctx-param?] ...)` receiving workflow input directly.
#[derive(Debug, Clone, PartialEq)]
pub enum DataParam {
    /// `(defn run [_] ...)` (input unused).
    Wildcard,
    /// `(defn run [data] ...)` (input map bound to `data` or chosen identifier).
    Ident(String),
    /// `(defn run [{:keys [orderId limit] :or {limit 20}}] ...)` (direct input map destructuring).
    Destructured {
        keys: Vec<String>,
        defaults: BTreeMap<String, Spanned<Expr>>,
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
    pub params: Vec<Spanned<String>>,
    pub body: Spanned<Expr>,
    pub span: Span,
}

/// Module import entry declared in `(ns ... (:require [common.utils :as utils] ...))`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequireSpec {
    /// Dot-separated namespace on disk (e.g. `common.utils`, `premium.shopify`, `my-agent`),
    /// `runtara.core`, `runtara.string`, or `workflow.<child-id>` for child workflows.
    pub namespace: String,
    /// Optional local alias declared via `:as <alias>`.
    pub alias: Option<String>,
    pub kind: RequireKind,
    pub span: Span,
}

impl RequireKind {
    /// Built-in namespaces every workflow and REPL session may use, with their
    /// canonical alias: `runtara.core`, `runtara.string`, `runtara.math`,
    /// `runtara.time`.
    pub const BUILTINS: [(RequireKind, &'static str, &'static str); 4] = [
        (RequireKind::Core, "runtara.core", "wf"),
        (RequireKind::RuntaraString, "runtara.string", "str"),
        (RequireKind::RuntaraMath, "runtara.math", "math"),
        (RequireKind::RuntaraTime, "runtara.time", "time"),
    ];

    /// Classify a required namespace.
    pub fn for_namespace(namespace: &str) -> Self {
        if let Some((kind, _, _)) = Self::BUILTINS.iter().find(|(_, ns, _)| *ns == namespace) {
            *kind
        } else if namespace.starts_with("workflow.") {
            Self::Workflow {
                version: LispChildVersion::Latest,
            }
        } else {
            Self::Agent
        }
    }

    /// True for the built-in namespaces (not agents or child workflows).
    pub const fn is_builtin(&self) -> bool {
        matches!(
            self,
            Self::Core | Self::RuntaraString | Self::RuntaraMath | Self::RuntaraTime
        )
    }

    /// Canonical namespace and alias of a built-in namespace.
    pub fn builtin_names(&self) -> Option<(&'static str, &'static str)> {
        Self::BUILTINS
            .iter()
            .find(|(kind, _, _)| kind == self)
            .map(|(_, ns, alias)| (*ns, *alias))
    }
}

/// `:doc` text for a built-in pure namespace (`runtara.math`, `runtara.time`,
/// or their aliases `math`, `time`); `None` for anything else.
pub fn builtin_namespace_doc(ns_or_alias: &str) -> Option<String> {
    if matches!(ns_or_alias, "wf" | "runtara.core") {
        return Some(
            [
                "runtara.core — durable workflow primitives (bind each call in `let`, or give it `{:id \"...\"}`).",
                "  control flow: (mapv f coll) / (pmap f coll) over an effectful f is a split, options as ^{:parallelism 4}; (loop [x init] ... (recur next)) a durable loop; (let [a (future expr)] ... @a) parallel work",
                "  (wf/try (fn [] body) (fn [err] handler)) / (wf/fail {:category :permanent :code \"...\" :message \"...\"})",
                "  (wf/delay ms) — durable sleep",
                "  (wf/now) — epoch ms; (wf/rand) — double in [0,1); (wf/rand-int n) — long in [0,n); (wf/random-uuid) — recorded once, replayed on resume",
                "  (wf/wait-for-signal {:id \"...\" :response-schema {...} :timeout-ms ms :on-timeout value}) — waits for an answer; with no answer by :timeout-ms it gives :on-timeout's value (without one it fails with WAIT_TIMEOUT)",
                "  (wf/wait-for-instances ids {...})",
                "  (wf/get-state) / (wf/set-state {...}) — needs a :state schema in (def config ...)",
                "  (wf/log :info msg) / (wf/ai-agent {:system ... :user ...})",
                "  see also `:doc time` (runtara.time) and `:doc math` (runtara.math)",
            ]
            .join("\n"),
        );
    }
    let (title, ops): (&str, &[PureOp]) = match ns_or_alias {
        "time" | "runtara.time" => (
            "runtara.time — pure, timezone-aware date functions. Instants are epoch milliseconds (read the clock with `(wf/now)`); zones are IANA names, \"UTC\", or offsets like \"+05:30\".",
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
    if title.starts_with("runtara.time") {
        out.push_str("\n  recorded once and replayed: (wf/now) -> epoch ms, (wf/rand), (wf/rand-int n), (wf/random-uuid)");
    }
    Some(out)
}

impl RequireSpec {
    /// The symbol prefix used to invoke this module (`alias` if given, else `namespace`).
    pub fn call_name(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.namespace)
    }

    /// For workflow requires, returns the child workflow ID (stripping a leading `workflow.` prefix).
    pub fn child_workflow_id(&self) -> &str {
        self.namespace
            .strip_prefix("workflow.")
            .unwrap_or(&self.namespace)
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
    pub state: BTreeMap<String, LispSchemaField>,
    pub variables: BTreeMap<String, LispVariable>,
    pub durable: Option<bool>,
    pub rate_limit_budget_ms: u64,
    pub execution_timeout_ms: Option<NonZeroU64>,
    /// `:max-lifetime "30d"`: how long a run may live, parks included, as written. The engine
    /// fails a run still going after it.
    pub max_lifetime: Option<String>,
    pub label_concurrency: Option<LabelConcurrency>,
    pub label_required: Option<bool>,
    pub keep_latest_per_label: Option<bool>,
    pub carry_state_forward: Option<bool>,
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
    pub sexpr: Spanned<crate::lisp::sexpr::SExpr>,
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
    pub fn written(&self, span: Span, node: &Expr) -> Option<&Spanned<crate::lisp::sexpr::SExpr>> {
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

#[derive(Debug, Clone, PartialEq)]
pub struct AgentExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub agent_id: String,
    pub capability_id: String,
    /// When authored via `:require` as `(alias/cap ...)` or `(ns/cap ...)`, remembers the prefix
    /// so `format_workflow` preserves qualified call syntax.
    pub invoke_alias: Option<String>,
    pub connection: Option<Box<Spanned<E>>>,
    pub input: BTreeMap<String, Spanned<E>>,
    pub max_retries: Option<u32>,
    pub retry_delay_ms: Option<u64>,
    pub timeout_ms: Option<Box<Spanned<E>>>,
    pub durable: Option<bool>,
    pub breakpoint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AiAgentExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub connection: Option<Box<Spanned<E>>>,
    pub system: Box<Spanned<E>>,
    pub user: Box<Spanned<E>>,
    pub model: Option<Box<Spanned<E>>>,
    pub temperature: Option<Box<Spanned<E>>>,
    pub max_tokens: Option<Box<Spanned<E>>>,
    pub max_iterations: Option<NonZeroU32>,
    pub max_retries: Option<u32>,
    pub retry_delay_ms: Option<u64>,
    pub timeout_ms: Option<Box<Spanned<E>>>,
    pub turn_timeout_ms: Option<u64>,
    pub output_schema: BTreeMap<String, LispSchemaField>,
    pub tools: BTreeMap<String, LispAiTool<E>>,
    pub memory: Option<LispAiMemory<E>>,
    pub mcp: BTreeMap<String, LispAiMcpServer<E>>,
    pub durable: Option<bool>,
    pub breakpoint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EmbedWorkflowExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub child_workflow_id: String,
    pub child_version: LispChildVersion,
    /// When authored via `:require` as `(alias {:input ...})`, preserves call syntax on format.
    pub invoke_alias: Option<String>,
    pub input: BTreeMap<String, Spanned<E>>,
    pub max_retries: Option<u32>,
    pub retry_delay_ms: Option<u64>,
    pub timeout_ms: Option<Box<Spanned<E>>>,
    pub durable: Option<bool>,
    pub breakpoint: Option<bool>,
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
pub struct SplitExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub syntax: SplitSyntax,
    pub item_var: Spanned<String>,
    pub index_var: Option<Spanned<String>>,
    pub collection: Box<Spanned<E>>,
    pub parallelism: Option<Parallelism>,
    pub batch_size: Option<NonZeroU32>,
    pub input_schema: BTreeMap<String, LispSchemaField>,
    pub output_schema: BTreeMap<String, LispSchemaField>,
    pub max_retries: Option<u32>,
    pub retry_delay_ms: Option<u64>,
    pub timeout_ms: Option<Box<Spanned<E>>>,
    pub durable: Option<bool>,
    pub breakpoint: Option<bool>,
    pub body: Box<Spanned<E>>,
}

/// `(loop [binding init ...] body)`: a durable loop. Each `recur` in tail position starts the
/// next iteration with new bindings; any other tail value is the loop's value. Its options come
/// from metadata, `^{:id "pages" :timeout-ms 60000} (loop ...)`.
#[derive(Debug, Clone, PartialEq)]
pub struct LoopExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub bindings: Vec<LetBinding<E>>,
    pub timeout_ms: Option<Box<Spanned<E>>>,
    pub durable: Option<bool>,
    pub breakpoint: Option<bool>,
    pub body: Box<Spanned<E>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WhileExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub prev_var: Spanned<String>,
    pub index_var: Option<Spanned<String>>,
    pub condition: Box<Spanned<E>>,
    pub max_iterations: Option<NonZeroU32>,
    pub timeout_ms: Option<Box<Spanned<E>>>,
    pub durable: Option<bool>,
    pub breakpoint: Option<bool>,
    pub body: Box<Spanned<E>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DelayExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub duration_ms: Box<Spanned<E>>,
    pub breakpoint: Option<bool>,
}

/// What a journaled primitive records on first execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalKind {
    /// `(wf/now)`: epoch milliseconds from the persistence clock.
    Now,
    /// `(wf/rand)`: a double in `[0, 1)`.
    Rand,
    /// `(wf/rand-int n)`: a long in `[0, n)`.
    RandInt,
    /// `(wf/random-uuid)`: a v4 UUID string.
    RandomUuid,
}

impl JournalKind {
    /// Member name in `runtara.core` (`now`, `rand`, ...).
    pub const fn member(self) -> &'static str {
        match self {
            Self::Now => "now",
            Self::Rand => "rand",
            Self::RandInt => "rand-int",
            Self::RandomUuid => "random-uuid",
        }
    }

    /// The form as written with the canonical alias (`wf/now`, ...).
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Now => "wf/now",
            Self::Rand => "wf/rand",
            Self::RandInt => "wf/rand-int",
            Self::RandomUuid => "wf/random-uuid",
        }
    }

    pub fn from_member(member: &str) -> Option<Self> {
        Some(match member {
            "now" => Self::Now,
            "rand" => Self::Rand,
            "rand-int" => Self::RandInt,
            "random-uuid" => Self::RandomUuid,
            _ => return None,
        })
    }

    /// The step's `kind` in the compiled graph.
    pub const fn step_kind(self) -> &'static str {
        match self {
            Self::Now => "now",
            _ => "random",
        }
    }
}

/// `(wf/now)`, `(wf/rand)`, `(wf/rand-int n)`, `(wf/random-uuid)`: a value
/// that differs between evaluations (clock, randomness), produced once,
/// checkpointed, and replayed on every later execution.
#[derive(Debug, Clone, PartialEq)]
pub struct JournalExpr<E = Expr> {
    pub kind: JournalKind,
    pub id: Option<String>,
    pub name: Option<String>,
    /// `n` of `(wf/rand-int n)`; evaluated after the draw, purely.
    pub bound: Option<Box<Spanned<E>>>,
    pub breakpoint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LispWaitForSignalAction<E = Expr> {
    pub key: Option<String>,
    pub correlation: BTreeMap<String, Spanned<E>>,
    pub context: BTreeMap<String, Spanned<E>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OnWaitClause<E = Expr> {
    pub signal_var: Spanned<String>,
    pub body: Box<Spanned<E>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WaitForSignalExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub timeout_ms: Option<Box<Spanned<E>>>,
    pub response_schema: BTreeMap<String, LispSchemaField>,
    pub action: Option<LispWaitForSignalAction<E>>,
    pub on_wait: Option<OnWaitClause<E>>,
    /// `:on-timeout`: what the wait gives when `:timeout-ms` passes with no answer, instead of
    /// failing with `WAIT_TIMEOUT`.
    pub on_timeout: Option<Box<Spanned<E>>>,
    pub breakpoint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WaitForInstancesExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub instance_ids: Box<Spanned<E>>,
    pub mode: WaitForInstancesMode,
    pub deadline_ms: Option<Box<Spanned<E>>>,
    pub breakpoint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SetStateExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub values: BTreeMap<String, Spanned<E>>,
    pub breakpoint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GetStateExpr {
    pub id: Option<String>,
    pub name: Option<String>,
    pub breakpoint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LogExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub level: LispLogLevel,
    pub message: Box<Spanned<E>>,
    pub context: BTreeMap<String, Spanned<E>>,
    pub breakpoint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ErrorExpr<E = Expr> {
    pub id: Option<String>,
    pub name: Option<String>,
    pub category: ErrorCategory,
    pub code: String,
    pub message: Box<Spanned<E>>,
    pub severity: Option<ErrorSeverity>,
    pub context: BTreeMap<String, Spanned<E>>,
    pub breakpoint: Option<bool>,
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
    Path(PathExpr),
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
    /// `args` preserves call-site AST for formatting, validation, and data-flow;
    /// `inlined` preserves capture-avoiding expansion for `eval` and `lisp_lower`.
    HelperCall {
        name: String,
        args: Vec<Spanned<Expr>>,
        inlined: Box<Spanned<Expr>>,
    },
    /// A strictly pure higher-order op `(op (fn [params] body) init? collection)`: `filter`,
    /// `group-by`, `mapv`/`map`, `map-indexed`, `mapcat`, `some`, `every?`, `sort-by`,
    /// `reduce`. The parameters are `[item]`, except `map-indexed`'s (`[index item]`) and
    /// `reduce`'s (`[acc item]`); `init` is `reduce`'s initial value. An effectful `mapv`
    /// lowers to `Expr::Split` instead.
    Coll {
        op: CollOp,
        params: Vec<Spanned<String>>,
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
        error_var: Spanned<String>,
        catch_arms: Vec<(Spanned<Expr>, Spanned<Expr>)>,
        else_branch: Option<Box<Spanned<Expr>>>,
    },

    // Effectful step forms
    Agent(AgentExpr),
    AiAgent(AiAgentExpr),
    EmbedWorkflow(EmbedWorkflowExpr),
    Split(SplitExpr),
    Loop(LoopExpr),
    /// `(recur args...)`, in tail position of a `loop`.
    Recur(Vec<Spanned<Expr>>),
    Delay(DelayExpr),
    Journal(JournalExpr),
    WaitForSignal(WaitForSignalExpr),
    WaitForInstances(WaitForInstancesExpr),
    SetState(SetStateExpr),
    GetState(GetStateExpr),
    Log(LogExpr),
    Error(ErrorExpr),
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
            | Expr::Path(_) => false,
            Expr::Vector(items) | Expr::Set(items) => items.iter().any(|i| i.node.is_effectful()),
            Expr::Map(entries) => entries.iter().any(|(_, v)| v.node.is_effectful()),
            Expr::KeywordLookup {
                target, default, ..
            } => {
                target.node.is_effectful()
                    || default.as_ref().is_some_and(|d| d.node.is_effectful())
            }
            Expr::PureCall { args, .. } => args.iter().any(|a| a.node.is_effectful()),
            Expr::HelperCall { args, inlined, .. } => {
                args.iter().any(|a| a.node.is_effectful()) || inlined.node.is_effectful()
            }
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
            } => {
                cond.node.is_effectful()
                    || then_branch.node.is_effectful()
                    || else_branch.as_ref().is_some_and(|e| e.node.is_effectful())
            }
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
            Expr::Parallel { .. }
            | Expr::Try { .. }
            | Expr::Agent(_)
            | Expr::AiAgent(_)
            | Expr::EmbedWorkflow(_)
            | Expr::Split(_)
            | Expr::Loop(_)
            | Expr::Delay(_)
            | Expr::Journal(_)
            | Expr::WaitForSignal(_)
            | Expr::WaitForInstances(_)
            | Expr::SetState(_)
            | Expr::GetState(_)
            | Expr::Log(_)
            | Expr::Error(_) => true,
            // `recur` starts the next iteration; it is as effectful as its arguments.
            Expr::Recur(args) => args.iter().any(|a| a.node.is_effectful()),
        }
    }

    /// Returns true if this expression is a direct effectful step form that owns a step ID.
    pub fn is_effect_step(&self) -> bool {
        matches!(
            self,
            Expr::Agent(_)
                | Expr::AiAgent(_)
                | Expr::EmbedWorkflow(_)
                | Expr::Split(_)
                | Expr::Loop(_)
                | Expr::Delay(_)
                | Expr::Journal(_)
                | Expr::WaitForSignal(_)
                | Expr::WaitForInstances(_)
                | Expr::SetState(_)
                | Expr::GetState(_)
                | Expr::Log(_)
                | Expr::Error(_)
        )
    }

    /// Returns true if this effectful step keeps durable checkpoints (requires a stable unique ID).
    pub fn keeps_checkpoint(&self) -> bool {
        match self {
            Expr::Agent(_)
            | Expr::AiAgent(_)
            | Expr::EmbedWorkflow(_)
            | Expr::Split(_)
            | Expr::Loop(_)
            | Expr::Delay(_)
            | Expr::Journal(_)
            | Expr::WaitForSignal(_)
            | Expr::WaitForInstances(_)
            | Expr::SetState(_)
            | Expr::GetState(_) => true,
            Expr::Log(l) => l.breakpoint == Some(true),
            Expr::Error(e) => e.breakpoint == Some(true),
            _ => false,
        }
    }

    /// Returns the explicit `:id` configured on an effectful step form, if any.
    pub fn explicit_id(&self) -> Option<&str> {
        match self {
            Expr::Agent(s) => s.id.as_deref(),
            Expr::AiAgent(s) => s.id.as_deref(),
            Expr::EmbedWorkflow(s) => s.id.as_deref(),
            Expr::Split(s) => s.id.as_deref(),
            Expr::Loop(s) => s.id.as_deref(),
            Expr::Delay(s) => s.id.as_deref(),
            Expr::Journal(s) => s.id.as_deref(),
            Expr::WaitForSignal(s) => s.id.as_deref(),
            Expr::WaitForInstances(s) => s.id.as_deref(),
            Expr::SetState(s) => s.id.as_deref(),
            Expr::GetState(s) => s.id.as_deref(),
            Expr::Log(s) => s.id.as_deref(),
            Expr::Error(s) => s.id.as_deref(),
            _ => None,
        }
    }

    /// Returns the human-readable `:name` configured on an effectful step form, if any.
    pub fn step_name(&self) -> Option<&str> {
        match self {
            Expr::Agent(s) => s.name.as_deref(),
            Expr::AiAgent(s) => s.name.as_deref(),
            Expr::EmbedWorkflow(s) => s.name.as_deref(),
            Expr::Split(s) => s.name.as_deref(),
            Expr::Loop(s) => s.name.as_deref(),
            Expr::Delay(s) => s.name.as_deref(),
            Expr::Journal(s) => s.name.as_deref(),
            Expr::WaitForSignal(s) => s.name.as_deref(),
            Expr::WaitForInstances(s) => s.name.as_deref(),
            Expr::SetState(s) => s.name.as_deref(),
            Expr::GetState(s) => s.name.as_deref(),
            Expr::Log(s) => s.name.as_deref(),
            Expr::Error(s) => s.name.as_deref(),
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

/// One embedded child workflow call extracted from a [`LispWorkflow`] AST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LispEmbedRef {
    pub step_id: String,
    pub child_workflow_id: String,
    pub version_requested: String,
}

/// One connection usage on an `Agent`, `AiAgent`, or `AiAgent` tool/memory/MCP block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LispConnectionUse {
    pub step_id: String,
    pub agent_id: String,
    pub connection_id: Option<String>,
    pub has_dynamic_connection: bool,
    pub is_ai_agent: bool,
}

impl LispWorkflow {
    /// The note of the construct whose original span starts at `key`, if it has one.
    pub fn note_at(&self, key: usize) -> Option<&str> {
        if key == 0 {
            return None;
        }
        self.notes.get(&key).map(String::as_str)
    }

    /// Produce a lightweight metadata-only JSON summary (name, description, schemas,
    /// variables, timeout, durability, label policy) with zero DSL 3.9 steps.
    pub fn metadata_summary_json(&self) -> Value {
        let schema_map = |m: &BTreeMap<String, LispSchemaField>| -> Value {
            let mut out = Map::new();
            for (k, f) in m {
                out.insert(k.clone(), f.to_schema_json());
            }
            Value::Object(out)
        };
        let mut vars = Map::new();
        for (k, v) in &self.variables {
            let mut entry = Map::new();
            entry.insert(
                "type".to_string(),
                Value::String(v.var_type.as_str().to_string()),
            );
            entry.insert("value".to_string(), v.value.clone());
            if let Some(desc) = &v.description {
                entry.insert("description".to_string(), Value::String(desc.clone()));
            }
            vars.insert(k.clone(), Value::Object(entry));
        }
        let mut out = Map::new();
        out.insert("format".to_string(), Value::String("lisp".to_string()));
        out.insert("name".to_string(), Value::String(self.name.clone()));
        if let Some(desc) = &self.description {
            out.insert("description".to_string(), Value::String(desc.clone()));
        }
        out.insert("inputSchema".to_string(), schema_map(&self.inputs));
        out.insert("outputSchema".to_string(), schema_map(&self.outputs));
        out.insert("stateSchema".to_string(), schema_map(&self.state));
        out.insert("variables".to_string(), Value::Object(vars));
        out.insert("steps".to_string(), json!({}));
        out.insert("executionPlan".to_string(), json!([]));
        if let Some(ms) = self.execution_timeout_ms {
            let secs = ms.get().div_ceil(1000).max(1);
            out.insert(
                "executionTimeoutSeconds".to_string(),
                Value::from(secs as u32),
            );
        }
        if let Some(secs) = self.max_lifetime.as_deref().and_then(parse_lifetime_secs) {
            out.insert("maxLifetimeSeconds".to_string(), Value::from(secs));
        }
        if let Some(durable) = self.durable {
            out.insert("durable".to_string(), Value::Bool(durable));
        }
        if let Some(lc) = &self.label_concurrency
            && let Ok(v) = serde_json::to_value(lc)
        {
            out.insert("labelConcurrency".to_string(), v);
        }
        if let Some(lr) = self.label_required {
            out.insert("labelRequired".to_string(), Value::Bool(lr));
        }
        if let Some(kl) = self.keep_latest_per_label {
            out.insert("keepLatestPerLabel".to_string(), Value::Bool(kl));
        }
        if let Some(csf) = self.carry_state_forward {
            out.insert("carryStateForward".to_string(), Value::Bool(csf));
        }
        Value::Object(out)
    }

    /// Collect all canonical agent IDs invoked by this workflow (excluding `AiAgent` LLM calls,
    /// matching `walk_graph_for_agents`, while including `AiAgent` agent tools and memory providers).
    pub fn collect_agent_ids(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        collect_agents_in_expr(&self.body.node, &mut out);
        out
    }

    /// Collect all embedded child workflow references (including inside `AiAgent` tools,
    /// `Split`, `While`, `WaitForSignal.on_wait`, `Parallel`, `Try`, etc.).
    pub fn collect_embed_steps(&self) -> Vec<LispEmbedRef> {
        let mut out = Vec::new();
        let mut counter = 0usize;
        collect_embeds_in_expr(&self.body.node, None, &mut counter, &mut out);
        out
    }

    /// Collect all connection references on `Agent`, `AiAgent`, and `AiAgent` tool/memory/MCP blocks.
    pub fn collect_static_connections(&self) -> Vec<LispConnectionUse> {
        let mut out = Vec::new();
        let mut counter = 0usize;
        collect_connections_in_expr(&self.body.node, None, &mut counter, &mut out);
        out
    }

    /// Whether this workflow participates in native conversations (waits for signals or
    /// invokes the built-in `conversation` agent).
    pub fn supports_chat(&self) -> bool {
        expr_supports_chat(&self.body.node)
    }
}

fn child_version_string(v: LispChildVersion) -> String {
    match v {
        LispChildVersion::Latest => "latest".to_string(),
        LispChildVersion::Specific(n) => n.get().to_string(),
    }
}

fn collect_agents_in_expr(expr: &Expr, out: &mut BTreeSet<String>) {
    match expr {
        Expr::Agent(a) => {
            out.insert(crate::agent_meta::canonical_agent_id(&a.agent_id));
            for v in a.input.values() {
                collect_agents_in_expr(&v.node, out);
            }
        }
        Expr::AiAgent(ai) => {
            for tool in ai.tools.values() {
                if let LispAiTool::Agent { agent_id, .. } = tool {
                    out.insert(crate::agent_meta::canonical_agent_id(agent_id));
                }
            }
            if let Some(mem) = &ai.memory {
                out.insert(crate::agent_meta::canonical_agent_id(&mem.agent_id));
            }
        }
        Expr::Split(s) => {
            collect_agents_in_expr(&s.collection.node, out);
            collect_agents_in_expr(&s.body.node, out);
        }
        Expr::Loop(l) => {
            for b in &l.bindings {
                collect_agents_in_expr(&b.value.node, out);
            }
            collect_agents_in_expr(&l.body.node, out);
        }
        Expr::Recur(args) => {
            for a in args {
                collect_agents_in_expr(&a.node, out);
            }
        }
        Expr::WaitForSignal(w) => {
            if let Some(ow) = &w.on_wait {
                collect_agents_in_expr(&ow.body.node, out);
            }
            if let Some(t) = &w.on_timeout {
                collect_agents_in_expr(&t.node, out);
            }
        }
        Expr::Let { bindings, body } => {
            for b in bindings {
                collect_agents_in_expr(&b.value.node, out);
            }
            collect_agents_in_expr(&body.node, out);
        }
        Expr::Do(xs) => {
            for x in xs {
                collect_agents_in_expr(&x.node, out);
            }
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_agents_in_expr(&cond.node, out);
            collect_agents_in_expr(&then_branch.node, out);
            if let Some(el) = else_branch {
                collect_agents_in_expr(&el.node, out);
            }
        }
        Expr::Case {
            scrutinee,
            arms,
            else_branch,
        } => {
            collect_agents_in_expr(&scrutinee.node, out);
            for (_, b) in arms {
                collect_agents_in_expr(&b.node, out);
            }
            if let Some(el) = else_branch {
                collect_agents_in_expr(&el.node, out);
            }
        }
        Expr::Cond { arms, else_branch } => {
            for (c, b) in arms {
                collect_agents_in_expr(&c.node, out);
                collect_agents_in_expr(&b.node, out);
            }
            if let Some(el) = else_branch {
                collect_agents_in_expr(&el.node, out);
            }
        }
        Expr::Parallel { branches } => {
            for br in branches {
                collect_agents_in_expr(&br.value.node, out);
            }
        }
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            collect_agents_in_expr(&body.node, out);
            for (c, h) in catch_arms {
                collect_agents_in_expr(&c.node, out);
                collect_agents_in_expr(&h.node, out);
            }
            if let Some(el) = else_branch {
                collect_agents_in_expr(&el.node, out);
            }
        }
        _ => {}
    }
}

fn collect_embeds_in_expr(
    expr: &Expr,
    binding_hint: Option<&str>,
    counter: &mut usize,
    out: &mut Vec<LispEmbedRef>,
) {
    match expr {
        Expr::EmbedWorkflow(e) => {
            *counter += 1;
            let step_id =
                e.id.clone()
                    .or_else(|| binding_hint.map(str::to_string))
                    .unwrap_or_else(|| format!("embed_{}", *counter));
            out.push(LispEmbedRef {
                step_id,
                child_workflow_id: e.child_workflow_id.clone(),
                version_requested: child_version_string(e.child_version),
            });
        }
        Expr::AiAgent(ai) => {
            let base = ai.id.as_deref().or(binding_hint).unwrap_or("ai_agent");
            for (tool_name, tool) in &ai.tools {
                if let LispAiTool::EmbedWorkflow {
                    child_workflow_id,
                    child_version,
                    ..
                } = tool
                {
                    out.push(LispEmbedRef {
                        step_id: format!("{base}__tool_{tool_name}"),
                        child_workflow_id: child_workflow_id.clone(),
                        version_requested: child_version_string(*child_version),
                    });
                }
            }
        }
        Expr::Split(s) => collect_embeds_in_expr(&s.body.node, None, counter, out),
        Expr::Loop(l) => {
            for b in &l.bindings {
                collect_embeds_in_expr(&b.value.node, None, counter, out);
            }
            collect_embeds_in_expr(&l.body.node, None, counter, out);
        }
        Expr::Recur(args) => {
            for a in args {
                collect_embeds_in_expr(&a.node, None, counter, out);
            }
        }
        Expr::WaitForSignal(w) => {
            if let Some(ow) = &w.on_wait {
                collect_embeds_in_expr(&ow.body.node, None, counter, out);
            }
            if let Some(t) = &w.on_timeout {
                collect_embeds_in_expr(&t.node, None, counter, out);
            }
        }
        Expr::Let { bindings, body } => {
            for b in bindings {
                collect_embeds_in_expr(&b.value.node, b.pattern.single_name(), counter, out);
            }
            collect_embeds_in_expr(&body.node, None, counter, out);
        }
        Expr::Do(xs) => {
            for x in xs {
                collect_embeds_in_expr(&x.node, None, counter, out);
            }
        }
        Expr::If {
            then_branch,
            else_branch,
            ..
        } => {
            collect_embeds_in_expr(&then_branch.node, None, counter, out);
            if let Some(el) = else_branch {
                collect_embeds_in_expr(&el.node, None, counter, out);
            }
        }
        Expr::Case {
            arms, else_branch, ..
        } => {
            for (_, b) in arms {
                collect_embeds_in_expr(&b.node, None, counter, out);
            }
            if let Some(el) = else_branch {
                collect_embeds_in_expr(&el.node, None, counter, out);
            }
        }
        Expr::Cond { arms, else_branch } => {
            for (_, b) in arms {
                collect_embeds_in_expr(&b.node, None, counter, out);
            }
            if let Some(el) = else_branch {
                collect_embeds_in_expr(&el.node, None, counter, out);
            }
        }
        Expr::Parallel { branches } => {
            for br in branches {
                collect_embeds_in_expr(&br.value.node, Some(&br.name.node), counter, out);
            }
        }
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            collect_embeds_in_expr(&body.node, None, counter, out);
            for (_, h) in catch_arms {
                collect_embeds_in_expr(&h.node, None, counter, out);
            }
            if let Some(el) = else_branch {
                collect_embeds_in_expr(&el.node, None, counter, out);
            }
        }
        _ => {}
    }
}

fn classify_conn_expr(conn: Option<&Spanned<Expr>>) -> (Option<String>, bool) {
    match conn {
        None => (None, false),
        Some(sp) => match &sp.node {
            Expr::Str(s) if !s.trim().is_empty() => (Some(s.trim().to_string()), false),
            Expr::Str(_) | Expr::Nil => (None, false),
            _ => (None, true),
        },
    }
}

fn collect_connections_in_expr(
    expr: &Expr,
    binding_hint: Option<&str>,
    counter: &mut usize,
    out: &mut Vec<LispConnectionUse>,
) {
    match expr {
        Expr::Agent(a) => {
            *counter += 1;
            let step_id =
                a.id.clone()
                    .or_else(|| binding_hint.map(str::to_string))
                    .unwrap_or_else(|| format!("agent_{}", *counter));
            let (connection_id, has_dynamic_connection) =
                classify_conn_expr(a.connection.as_deref());
            out.push(LispConnectionUse {
                step_id,
                agent_id: crate::agent_meta::canonical_agent_id(&a.agent_id),
                connection_id,
                has_dynamic_connection,
                is_ai_agent: false,
            });
        }
        Expr::AiAgent(ai) => {
            *counter += 1;
            let step_id = ai
                .id
                .clone()
                .or_else(|| binding_hint.map(str::to_string))
                .unwrap_or_else(|| format!("ai_agent_{}", *counter));
            let (connection_id, has_dynamic_connection) =
                classify_conn_expr(ai.connection.as_deref());
            out.push(LispConnectionUse {
                step_id: step_id.clone(),
                agent_id: "ai-agent".to_string(),
                connection_id,
                has_dynamic_connection,
                is_ai_agent: true,
            });
            for (tool_name, tool) in &ai.tools {
                if let LispAiTool::Agent {
                    agent_id,
                    connection,
                    ..
                } = tool
                {
                    let (cid, dyn_conn) = classify_conn_expr(connection.as_deref());
                    out.push(LispConnectionUse {
                        step_id: format!("{step_id}__tool_{tool_name}"),
                        agent_id: crate::agent_meta::canonical_agent_id(agent_id),
                        connection_id: cid,
                        has_dynamic_connection: dyn_conn,
                        is_ai_agent: false,
                    });
                }
            }
            if let Some(mem) = &ai.memory {
                let (cid, dyn_conn) = classify_conn_expr(mem.connection.as_deref());
                out.push(LispConnectionUse {
                    step_id: format!("{step_id}__memory"),
                    agent_id: crate::agent_meta::canonical_agent_id(&mem.agent_id),
                    connection_id: cid,
                    has_dynamic_connection: dyn_conn,
                    is_ai_agent: false,
                });
            }
            for (mcp_name, mcp) in &ai.mcp {
                let (cid, dyn_conn) = classify_conn_expr(Some(&mcp.connection));
                out.push(LispConnectionUse {
                    step_id: format!("{step_id}__mcp_{mcp_name}"),
                    agent_id: "mcp-client".to_string(),
                    connection_id: cid,
                    has_dynamic_connection: dyn_conn,
                    is_ai_agent: false,
                });
            }
        }
        Expr::Split(s) => collect_connections_in_expr(&s.body.node, None, counter, out),
        Expr::Loop(l) => {
            for b in &l.bindings {
                collect_connections_in_expr(&b.value.node, None, counter, out);
            }
            collect_connections_in_expr(&l.body.node, None, counter, out);
        }
        Expr::WaitForSignal(w) => {
            if let Some(ow) = &w.on_wait {
                collect_connections_in_expr(&ow.body.node, None, counter, out);
            }
            if let Some(t) = &w.on_timeout {
                collect_connections_in_expr(&t.node, None, counter, out);
            }
        }
        Expr::Let { bindings, body } => {
            for b in bindings {
                collect_connections_in_expr(&b.value.node, b.pattern.single_name(), counter, out);
            }
            collect_connections_in_expr(&body.node, None, counter, out);
        }
        Expr::Do(xs) => {
            for x in xs {
                collect_connections_in_expr(&x.node, None, counter, out);
            }
        }
        Expr::If {
            then_branch,
            else_branch,
            ..
        } => {
            collect_connections_in_expr(&then_branch.node, None, counter, out);
            if let Some(el) = else_branch {
                collect_connections_in_expr(&el.node, None, counter, out);
            }
        }
        Expr::Case {
            arms, else_branch, ..
        } => {
            for (_, b) in arms {
                collect_connections_in_expr(&b.node, None, counter, out);
            }
            if let Some(el) = else_branch {
                collect_connections_in_expr(&el.node, None, counter, out);
            }
        }
        Expr::Cond { arms, else_branch } => {
            for (_, b) in arms {
                collect_connections_in_expr(&b.node, None, counter, out);
            }
            if let Some(el) = else_branch {
                collect_connections_in_expr(&el.node, None, counter, out);
            }
        }
        Expr::Parallel { branches } => {
            for br in branches {
                collect_connections_in_expr(&br.value.node, Some(&br.name.node), counter, out);
            }
        }
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            collect_connections_in_expr(&body.node, None, counter, out);
            for (_, h) in catch_arms {
                collect_connections_in_expr(&h.node, None, counter, out);
            }
            if let Some(el) = else_branch {
                collect_connections_in_expr(&el.node, None, counter, out);
            }
        }
        _ => {}
    }
}

fn expr_supports_chat(expr: &Expr) -> bool {
    match expr {
        Expr::Agent(a) => crate::agent_meta::canonical_agent_id(&a.agent_id) == "conversation",
        Expr::WaitForSignal(_) => true,
        Expr::Split(s) => expr_supports_chat(&s.body.node),
        Expr::Loop(l) => expr_supports_chat(&l.body.node),
        Expr::Let { bindings, body } => {
            bindings.iter().any(|b| expr_supports_chat(&b.value.node))
                || expr_supports_chat(&body.node)
        }
        Expr::Do(xs) => xs.iter().any(|x| expr_supports_chat(&x.node)),
        Expr::If {
            then_branch,
            else_branch,
            ..
        } => {
            expr_supports_chat(&then_branch.node)
                || else_branch
                    .as_deref()
                    .is_some_and(|e| expr_supports_chat(&e.node))
        }
        Expr::Case {
            arms, else_branch, ..
        } => {
            arms.iter().any(|(_, b)| expr_supports_chat(&b.node))
                || else_branch
                    .as_deref()
                    .is_some_and(|e| expr_supports_chat(&e.node))
        }
        Expr::Cond { arms, else_branch } => {
            arms.iter().any(|(_, b)| expr_supports_chat(&b.node))
                || else_branch
                    .as_deref()
                    .is_some_and(|e| expr_supports_chat(&e.node))
        }
        Expr::Parallel { branches } => branches.iter().any(|b| expr_supports_chat(&b.value.node)),
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            expr_supports_chat(&body.node)
                || catch_arms.iter().any(|(_, h)| expr_supports_chat(&h.node))
                || else_branch
                    .as_deref()
                    .is_some_and(|e| expr_supports_chat(&e.node))
        }
        _ => false,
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

/// A run's `:max-lifetime` in seconds: a whole number and a unit, `s`, `m`, `h`, `d`, `w` or
/// `y` (365 days), e.g. `"90s"`, `"10m"`, `"30d"`. `None` for anything else or for zero.
pub fn parse_lifetime_secs(text: &str) -> Option<u64> {
    let text = text.trim();
    let unit_at = text.find(|c: char| !c.is_ascii_digit())?;
    let (digits, unit) = text.split_at(unit_at);
    let n: u64 = digits.parse().ok()?;
    let per = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        "w" => 604_800,
        "y" => 31_536_000,
        _ => return None,
    };
    n.checked_mul(per).filter(|secs| *secs > 0)
}

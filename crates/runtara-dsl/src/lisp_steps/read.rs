// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Reads a call of the language as the step Runtara makes of it.
//!
//! The language hands over a call as it was written: its arguments, and its
//! options when the last of two or more arguments is a map. This says what
//! each means for the step the call is, and refuses what Runtara has no
//! meaning for: an option it does not know, a retry count that is not a
//! number, a tool of a kind there is none of.
//!
//! One reader serves the surface tree and the kernel: both are expressions
//! a literal, a map, a function or a call can be read out of ([`StepExpr`]).

use std::collections::BTreeMap;
use std::num::NonZeroU32;

use runtara_lisp::ast::{DataType, EffectCallExpr, Expr, LispSchemaField};
use runtara_lisp::kernel::{KExpr, Lit};
use runtara_lisp::{Diagnostic, Span, Spanned};
use serde_json::Value;

use super::model::*;
use super::{Recorded, StepKind, step_of};
use crate::{ErrorCategory, ErrorSeverity, WaitForInstancesMode};

/// An expression a step's parts can be read out of.
pub trait StepExpr: Sized + Clone {
    /// A whole number, written as one.
    fn as_int(&self) -> Option<i64>;
    fn as_bool(&self) -> Option<bool>;
    /// A string, written as one.
    fn as_string(&self) -> Option<&str>;
    /// A keyword, without its colon.
    fn as_keyword(&self) -> Option<&str>;
    /// A map literal's entries, in the order written.
    fn as_map(&self) -> Option<Vec<(&str, &Spanned<Self>)>>;
    fn as_vector(&self) -> Option<&[Spanned<Self>]>;
    /// `(fn [params] body)`.
    fn as_function(&self) -> Option<(&[Spanned<String>], &Spanned<Self>)>;
    /// The JSON value of a literal: of nothing that is computed.
    fn as_json(&self) -> Option<Value>;
}

fn json_of_parts<E: StepExpr>(expr: &E) -> Option<Value> {
    if let Some(entries) = expr.as_map() {
        let mut object = serde_json::Map::new();
        for (key, value) in entries {
            object.insert(key.to_string(), value.node.as_json()?);
        }
        return Some(Value::Object(object));
    }
    if let Some(items) = expr.as_vector() {
        return items
            .iter()
            .map(|item| item.node.as_json())
            .collect::<Option<Vec<_>>>()
            .map(Value::Array);
    }
    None
}

impl StepExpr for Expr {
    fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn as_string(&self) -> Option<&str> {
        match self {
            Self::Str(text) => Some(text),
            _ => None,
        }
    }

    fn as_keyword(&self) -> Option<&str> {
        match self {
            Self::Keyword(name) => Some(name),
            _ => None,
        }
    }

    fn as_map(&self) -> Option<Vec<(&str, &Spanned<Self>)>> {
        match self {
            Self::Map(entries) => Some(
                entries
                    .iter()
                    .map(|(key, value)| (key.node.as_str(), value))
                    .collect(),
            ),
            _ => None,
        }
    }

    fn as_vector(&self) -> Option<&[Spanned<Self>]> {
        match self {
            Self::Vector(items) => Some(items),
            _ => None,
        }
    }

    fn as_function(&self) -> Option<(&[Spanned<String>], &Spanned<Self>)> {
        match self {
            Self::Fn { params, body } => Some((params, body)),
            _ => None,
        }
    }

    fn as_json(&self) -> Option<Value> {
        Some(match self {
            Self::Nil => Value::Null,
            Self::Bool(b) => Value::Bool(*b),
            Self::Int(n) => Value::from(*n),
            Self::Float(f) => Value::from(*f),
            Self::Str(text) | Self::Keyword(text) => Value::String(text.clone()),
            other => return json_of_parts(other),
        })
    }
}

impl StepExpr for KExpr {
    fn as_int(&self) -> Option<i64> {
        match self {
            Self::Lit(Lit::Int(n)) => Some(*n),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Lit(Lit::Bool(b)) => Some(*b),
            _ => None,
        }
    }

    fn as_string(&self) -> Option<&str> {
        match self {
            Self::Lit(Lit::Str(text)) => Some(text),
            _ => None,
        }
    }

    fn as_keyword(&self) -> Option<&str> {
        match self {
            Self::Lit(Lit::Keyword(name)) => Some(name),
            _ => None,
        }
    }

    fn as_map(&self) -> Option<Vec<(&str, &Spanned<Self>)>> {
        match self {
            Self::Map(entries) => Some(
                entries
                    .iter()
                    .map(|(key, value)| (key.node.as_str(), value))
                    .collect(),
            ),
            _ => None,
        }
    }

    fn as_vector(&self) -> Option<&[Spanned<Self>]> {
        match self {
            Self::Vector(items) => Some(items),
            _ => None,
        }
    }

    fn as_function(&self) -> Option<(&[Spanned<String>], &Spanned<Self>)> {
        match self {
            Self::Fn(lambda) => Some((&lambda.params, &lambda.body)),
            _ => None,
        }
    }

    fn as_json(&self) -> Option<Value> {
        Some(match self {
            Self::Lit(Lit::Nil) => Value::Null,
            Self::Lit(Lit::Bool(b)) => Value::Bool(*b),
            Self::Lit(Lit::Int(n)) => Value::from(*n),
            Self::Lit(Lit::Float(f)) => Value::from(*f),
            Self::Lit(Lit::Str(text) | Lit::Keyword(text)) => Value::String(text.clone()),
            Self::Lit(Lit::BigInt(_)) => return None,
            other => return json_of_parts(other),
        })
    }
}

fn accepted(options: &[&str]) -> String {
    let listed: Vec<String> = options
        .iter()
        .map(|option| format!("`:{option}`"))
        .collect();
    format!("accepted: {}", listed.join(", "))
}

fn unknown(what: &str, option: &str, at: Span, options: &[&str]) -> Diagnostic {
    Diagnostic::error("L021", format!("unknown {what} option `:{option}`"), at)
        .with_hint(accepted(options))
}

fn string_of<E: StepExpr>(value: &Spanned<E>, role: &str) -> Result<String, Diagnostic> {
    value
        .node
        .as_string()
        .map(str::to_string)
        .ok_or_else(|| Diagnostic::error("L023", format!("`{role}` must be a string"), value.span))
}

fn keyword_of<'a, E: StepExpr>(value: &'a Spanned<E>, role: &str) -> Result<&'a str, Diagnostic> {
    value
        .node
        .as_keyword()
        .ok_or_else(|| Diagnostic::error("L023", format!("`{role}` must be a keyword"), value.span))
}

fn bool_of<E: StepExpr>(value: &Spanned<E>, role: &str) -> Result<bool, Diagnostic> {
    value.node.as_bool().ok_or_else(|| {
        Diagnostic::error(
            "L023",
            format!("`{role}` must be `true` or `false`"),
            value.span,
        )
    })
}

fn nonneg_of<E: StepExpr>(value: &Spanned<E>, role: &str) -> Result<u64, Diagnostic> {
    value
        .node
        .as_int()
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| {
            Diagnostic::error(
                "L023",
                format!("`{role}` must be a whole number that is not negative"),
                value.span,
            )
        })
}

fn u32_of<E: StepExpr>(value: &Spanned<E>, role: &str) -> Result<u32, Diagnostic> {
    nonneg_of(value, role).and_then(|n| {
        u32::try_from(n)
            .map_err(|_| Diagnostic::error("L023", format!("`{role}` is too large"), value.span))
    })
}

fn positive_of<E: StepExpr>(value: &Spanned<E>, role: &str) -> Result<NonZeroU32, Diagnostic> {
    u32_of(value, role).and_then(|n| {
        NonZeroU32::new(n).ok_or_else(|| {
            Diagnostic::error("L023", format!("`{role}` must be at least 1"), value.span)
        })
    })
}

fn boxed<E: StepExpr>(value: &Spanned<E>) -> Box<Spanned<E>> {
    Box::new(value.clone())
}

/// A map literal whose values are expressions: an agent's inputs, a state
/// patch, a log line's context.
fn expr_map<E: StepExpr>(
    value: &Spanned<E>,
    role: &str,
) -> Result<BTreeMap<String, Spanned<E>>, Diagnostic> {
    let entries = value.node.as_map().ok_or_else(|| {
        Diagnostic::error("L023", format!("{role} must be a map literal"), value.span)
    })?;
    Ok(entries
        .into_iter()
        .map(|(key, value)| (key.to_string(), value.clone()))
        .collect())
}

fn data_type(name: &str) -> Option<DataType> {
    Some(match name {
        "string" => DataType::String,
        "integer" => DataType::Integer,
        "number" => DataType::Number,
        "boolean" => DataType::Boolean,
        "array" => DataType::Array,
        "object" => DataType::Object,
        "file" => DataType::File,
        "connection" => DataType::Connection,
        _ => return None,
    })
}

/// A schema field from the literal that describes it.
pub(super) fn schema_field(value: &Value, at: Span) -> Result<LispSchemaField, Diagnostic> {
    let object = value.as_object().ok_or_else(|| {
        Diagnostic::error("L023", "a schema field must be a map `{:type ...}`", at)
    })?;
    let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_string);
    let field_type = text("type")
        .as_deref()
        .and_then(data_type)
        .ok_or_else(|| Diagnostic::error("L023", "a schema field needs a known `:type`", at))?;
    for key in ["visible-when", "required-when"] {
        if object.contains_key(key) {
            return Err(Diagnostic::error(
                "L023",
                format!("`:{key}` is not read in a step's schema"),
                at,
            ));
        }
    }
    Ok(LispSchemaField {
        field_type,
        description: text("description"),
        required: object
            .get("required")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        nullable: object.get("nullable").and_then(Value::as_bool),
        default: object.get("default").cloned(),
        example: object.get("example").cloned(),
        items: match object.get("items") {
            Some(items) => Some(Box::new(schema_field(items, at)?)),
            None => None,
        },
        enum_values: object.get("enum").and_then(Value::as_array).cloned(),
        integration: text("integration"),
        properties: match object.get("properties") {
            Some(properties) => Some(schema_fields(properties, at)?),
            None => None,
        },
        label: text("label"),
        placeholder: text("placeholder"),
        order: object
            .get("order")
            .and_then(Value::as_i64)
            .and_then(|n| i32::try_from(n).ok()),
        format: text("format"),
        min: object.get("min").and_then(Value::as_f64),
        max: object.get("max").and_then(Value::as_f64),
        pattern: text("pattern"),
        visible_when: None,
        required_when: None,
    })
}

pub(super) fn schema_fields(
    value: &Value,
    at: Span,
) -> Result<BTreeMap<String, LispSchemaField>, Diagnostic> {
    let object = value
        .as_object()
        .ok_or_else(|| Diagnostic::error("L023", "a schema must be a map of fields", at))?;
    object
        .iter()
        .map(|(name, field)| Ok((name.clone(), schema_field(field, at)?)))
        .collect()
}

/// A schema written as a map literal of literals.
fn schema_map<E: StepExpr>(
    value: &Spanned<E>,
    role: &str,
) -> Result<BTreeMap<String, LispSchemaField>, Diagnostic> {
    let json = value.node.as_json().ok_or_else(|| {
        Diagnostic::error(
            "L023",
            format!("`{role}` must be written out: a schema is not computed"),
            value.span,
        )
    })?;
    schema_fields(&json, value.span)
}

pub(super) fn child_version<E: StepExpr>(
    value: &Spanned<E>,
) -> Result<LispChildVersion, Diagnostic> {
    if let Some("latest" | "current") = value.node.as_keyword() {
        return Ok(LispChildVersion::Latest);
    }
    positive_of(value, ":version")
        .map(LispChildVersion::Specific)
        .map_err(|_| {
            Diagnostic::error(
                "L023",
                "`:version` must be `:latest` or a version number",
                value.span,
            )
        })
}

pub(super) fn wait_action<E: StepExpr>(
    value: &Spanned<E>,
) -> Result<LispWaitForSignalAction<E>, Diagnostic> {
    let entries = value.node.as_map().ok_or_else(|| {
        Diagnostic::error("L023", "`:action` must be a map `{:key ...}`", value.span)
    })?;
    let mut action = LispWaitForSignalAction {
        key: None,
        correlation: BTreeMap::new(),
        context: BTreeMap::new(),
    };
    for (key, entry) in entries {
        match key {
            "key" => action.key = Some(string_of(entry, ":key")?),
            "correlation" => action.correlation = expr_map(entry, "`:correlation`")?,
            "context" => action.context = expr_map(entry, "`:context`")?,
            other => {
                return Err(unknown(
                    "`:action`",
                    other,
                    entry.span,
                    &["key", "correlation", "context"],
                ));
            }
        }
    }
    Ok(action)
}

/// The options of a call: `:id` and `:name`, which the language takes out,
/// and the rest as written. A form written with one map (the AI agent, a
/// wait for a signal) has its options among that map's keys.
struct Options<'a, E> {
    id: Option<String>,
    name: Option<String>,
    rest: Vec<(&'a str, &'a Spanned<E>)>,
}

fn options_of<E: StepExpr>(call: &EffectCallExpr<E>) -> Options<'_, E> {
    Options {
        id: call.id.clone(),
        name: call.name.clone(),
        rest: call
            .options
            .iter()
            .map(|(key, value)| (key.as_str(), value))
            .collect(),
    }
}

/// The options and the keys of the one map a form is written with, as one
/// list: either place may hold any of them.
fn options_with_map<'a, E: StepExpr>(
    call: &'a EffectCallExpr<E>,
    what: &str,
    at: Span,
) -> Result<Options<'a, E>, Diagnostic> {
    let mut options = options_of(call);
    match call.args.as_slice() {
        [] => {}
        [map] => {
            let entries = map.node.as_map().ok_or_else(|| {
                Diagnostic::error("L022", format!("`{what}` takes one map"), map.span)
            })?;
            for (key, value) in entries {
                match key {
                    "id" => options.id = Some(string_of(value, ":id")?),
                    "name" => options.name = Some(string_of(value, ":name")?),
                    _ => options.rest.push((key, value)),
                }
            }
        }
        _ => {
            return Err(Diagnostic::error(
                "L022",
                format!("`{what}` takes one map, and its options"),
                at,
            ));
        }
    }
    Ok(options)
}

const AGENT_OPTIONS: [&str; 8] = [
    "id",
    "name",
    "connection",
    "max-retries",
    "retry-delay-ms",
    "timeout-ms",
    "durable",
    "breakpoint",
];

fn agent<E: StepExpr>(
    call: &EffectCallExpr<E>,
    agent_id: &str,
    capability_id: &str,
    at: Span,
) -> Result<AgentExpr<E>, Diagnostic> {
    if call.args.len() > 1 {
        return Err(Diagnostic::error(
            "L022",
            format!(
                "`{}/{capability_id}` expects 0, 1 (input map), or 2 (input map + options map) arguments",
                call.invoke_alias
            ),
            at,
        ));
    }
    let mut agent = AgentExpr {
        id: call.id.clone(),
        name: call.name.clone(),
        agent_id: agent_id.to_string(),
        capability_id: capability_id.to_string(),
        invoke_alias: Some(call.invoke_alias.clone()),
        connection: None,
        input: match call.args.first() {
            Some(input) => expr_map(input, "an agent's input")?,
            None => BTreeMap::new(),
        },
        max_retries: None,
        retry_delay_ms: None,
        timeout_ms: None,
        durable: None,
        breakpoint: None,
    };
    for (key, value) in options_of(call).rest {
        match key {
            "connection" => agent.connection = Some(boxed(value)),
            "max-retries" => agent.max_retries = Some(u32_of(value, ":max-retries")?),
            "retry-delay-ms" => agent.retry_delay_ms = Some(nonneg_of(value, ":retry-delay-ms")?),
            "timeout-ms" => agent.timeout_ms = Some(boxed(value)),
            "durable" => agent.durable = Some(bool_of(value, ":durable")?),
            "breakpoint" => agent.breakpoint = Some(bool_of(value, ":breakpoint")?),
            other => return Err(unknown("agent", other, value.span, &AGENT_OPTIONS)),
        }
    }
    Ok(agent)
}

fn embed<E: StepExpr>(
    call: &EffectCallExpr<E>,
    child_workflow_id: &str,
    at: Span,
) -> Result<EmbedWorkflowExpr<E>, Diagnostic> {
    if call.args.len() > 1 {
        return Err(Diagnostic::error(
            "L022",
            format!(
                "`{}` expects 0, 1 (input map), or 2 (input map + options map) arguments",
                call.invoke_alias
            ),
            at,
        ));
    }
    let mut embed = EmbedWorkflowExpr {
        id: call.id.clone(),
        name: call.name.clone(),
        child_workflow_id: child_workflow_id.to_string(),
        child_version: LispChildVersion::Latest,
        invoke_alias: Some(call.invoke_alias.clone()),
        input: match call.args.first() {
            Some(input) => expr_map(input, "a child workflow's input")?,
            None => BTreeMap::new(),
        },
        max_retries: None,
        retry_delay_ms: None,
        timeout_ms: None,
        durable: None,
        breakpoint: None,
    };
    for (key, value) in options_of(call).rest {
        match key {
            "version" => embed.child_version = child_version(value)?,
            "max-retries" => embed.max_retries = Some(u32_of(value, ":max-retries")?),
            "retry-delay-ms" => embed.retry_delay_ms = Some(nonneg_of(value, ":retry-delay-ms")?),
            "timeout-ms" => embed.timeout_ms = Some(boxed(value)),
            "durable" => embed.durable = Some(bool_of(value, ":durable")?),
            "breakpoint" => embed.breakpoint = Some(bool_of(value, ":breakpoint")?),
            other => {
                return Err(unknown(
                    "child-workflow",
                    other,
                    value.span,
                    &[
                        "id",
                        "name",
                        "version",
                        "max-retries",
                        "retry-delay-ms",
                        "timeout-ms",
                        "durable",
                        "breakpoint",
                    ],
                ));
            }
        }
    }
    Ok(embed)
}

/// The one option a step with no other has.
fn breakpoint_only<E: StepExpr>(
    call: &EffectCallExpr<E>,
    what: &str,
    more: &[&str],
) -> Result<Option<bool>, Diagnostic> {
    let mut breakpoint = None;
    for (key, value) in options_of(call).rest {
        match key {
            "breakpoint" => breakpoint = Some(bool_of(value, ":breakpoint")?),
            other if more.contains(&other) => {}
            other => {
                let mut options = vec!["id", "name", "breakpoint"];
                options.extend(more);
                return Err(unknown(what, other, value.span, &options));
            }
        }
    }
    Ok(breakpoint)
}

/// The arguments of a call, for a step that takes none. A call with options
/// and no argument is written with an empty map where an argument would
/// stand, `(wf/now {} {:id "t"})`, since the language reads a lone map as an
/// argument: that map is no argument.
fn arguments<E: StepExpr>(call: &EffectCallExpr<E>) -> &[Spanned<E>] {
    match call.args.as_slice() {
        [placeholder] if placeholder.node.as_map().is_some_and(|map| map.is_empty()) => &[],
        arguments => arguments,
    }
}

fn arity(call_name: &str, takes: &str, at: Span) -> Diagnostic {
    Diagnostic::error("L022", format!("`{call_name}` takes {takes}"), at)
}

pub(super) fn ai_tools<E: StepExpr>(
    value: &Spanned<E>,
) -> Result<BTreeMap<String, LispAiTool<E>>, Diagnostic> {
    let entries = value.node.as_map().ok_or_else(|| {
        Diagnostic::error(
            "L023",
            "`:tools` must be a map `{:toolName {:tool-type ...}}`",
            value.span,
        )
    })?;
    let mut tools = BTreeMap::new();
    for (name, tool) in entries {
        let fields = tool.node.as_map().ok_or_else(|| {
            Diagnostic::error(
                "L023",
                "tool definition must be a map `{:tool-type :agent ...}`",
                tool.span,
            )
        })?;
        let mut tool_type = None;
        let mut description = None;
        let mut agent_id = None;
        let mut capability_id = None;
        let mut child_workflow_id = None;
        let mut version = None;
        let mut connection = None;
        let mut fixed_inputs = BTreeMap::new();
        let mut max_retries = None;
        let mut retry_delay_ms = None;
        let mut timeout_ms = None;
        let mut response_schema = BTreeMap::new();
        let mut action = None;
        for (key, field) in fields {
            match key {
                "tool-type" => tool_type = Some(keyword_of(field, ":tool-type")?),
                "description" => description = Some(string_of(field, ":description")?),
                "agent-id" => agent_id = Some(string_of(field, ":agent-id")?),
                "capability-id" => capability_id = Some(string_of(field, ":capability-id")?),
                "child-workflow-id" => {
                    child_workflow_id = Some(string_of(field, ":child-workflow-id")?);
                }
                "child-version" => version = Some(child_version(field)?),
                "connection" => connection = Some(boxed(field)),
                "fixed-inputs" => fixed_inputs = expr_map(field, "`:fixed-inputs`")?,
                "max-retries" => max_retries = Some(u32_of(field, ":max-retries")?),
                "retry-delay-ms" => retry_delay_ms = Some(nonneg_of(field, ":retry-delay-ms")?),
                "timeout-ms" => timeout_ms = Some(boxed(field)),
                "response-schema" => response_schema = schema_map(field, ":response-schema")?,
                "action" => action = Some(wait_action(field)?),
                other => {
                    return Err(unknown(
                        "tool",
                        other,
                        field.span,
                        &[
                            "tool-type",
                            "description",
                            "agent-id",
                            "capability-id",
                            "child-workflow-id",
                            "child-version",
                            "connection",
                            "fixed-inputs",
                            "max-retries",
                            "retry-delay-ms",
                            "timeout-ms",
                            "response-schema",
                            "action",
                        ],
                    ));
                }
            }
        }
        let needs = |what: &str| Diagnostic::error("L025", what.to_string(), tool.span);
        let read = match tool_type {
            Some("agent") => LispAiTool::Agent {
                description,
                agent_id: agent_id.ok_or_else(|| needs("agent tool requires `:agent-id`"))?,
                capability_id: capability_id
                    .ok_or_else(|| needs("agent tool requires `:capability-id`"))?,
                connection,
                fixed_inputs,
                max_retries,
                retry_delay_ms,
                timeout_ms,
            },
            Some("embed-workflow") => LispAiTool::EmbedWorkflow {
                description,
                child_workflow_id: child_workflow_id
                    .ok_or_else(|| needs("embed-workflow tool requires `:child-workflow-id`"))?,
                child_version: version.unwrap_or(LispChildVersion::Latest),
                fixed_inputs,
                max_retries,
                retry_delay_ms,
                timeout_ms,
            },
            Some("wait-for-signal") => LispAiTool::WaitForSignal {
                description,
                timeout_ms,
                response_schema,
                action,
            },
            Some(other) => {
                return Err(Diagnostic::error(
                    "L023",
                    format!(
                        "invalid `:tool-type` `:{other}` (expected `:agent`, `:embed-workflow`, or `:wait-for-signal`)"
                    ),
                    tool.span,
                ));
            }
            None => return Err(needs("tool definition requires `:tool-type`")),
        };
        tools.insert(name.to_string(), read);
    }
    Ok(tools)
}

pub(super) fn ai_memory<E: StepExpr>(value: &Spanned<E>) -> Result<LispAiMemory<E>, Diagnostic> {
    let entries = value
        .node
        .as_map()
        .ok_or_else(|| Diagnostic::error("L023", "`:memory` must be a map", value.span))?;
    let mut agent_id = None;
    let mut connection = None;
    let mut conversation_id = None;
    let mut compaction = None;
    for (key, entry) in entries {
        match key {
            "agent-id" => agent_id = Some(string_of(entry, ":agent-id")?),
            "connection" => connection = Some(boxed(entry)),
            "conversation-id" => conversation_id = Some(boxed(entry)),
            "compaction" => {
                let fields = entry.node.as_map().ok_or_else(|| {
                    Diagnostic::error("L023", "`:compaction` must be a map", entry.span)
                })?;
                let mut config = LispCompactionConfig {
                    max_messages: None,
                    strategy: None,
                };
                for (field, setting) in fields {
                    match field {
                        "max-messages" => {
                            config.max_messages = Some(positive_of(setting, ":max-messages")?);
                        }
                        "strategy" => {
                            config.strategy = Some(match keyword_of(setting, ":strategy")? {
                                "sliding-window" => LispCompactionStrategy::SlidingWindow,
                                "summarize" => LispCompactionStrategy::Summarize,
                                other => {
                                    return Err(Diagnostic::error(
                                        "L023",
                                        format!(
                                            "invalid `:strategy` `:{other}` (expected `:summarize` or `:sliding-window`)"
                                        ),
                                        setting.span,
                                    ));
                                }
                            });
                        }
                        other => {
                            return Err(unknown(
                                "`:compaction`",
                                other,
                                setting.span,
                                &["max-messages", "strategy"],
                            ));
                        }
                    }
                }
                compaction = Some(config);
            }
            other => {
                return Err(unknown(
                    "`:memory`",
                    other,
                    entry.span,
                    &["agent-id", "connection", "conversation-id", "compaction"],
                ));
            }
        }
    }
    Ok(LispAiMemory {
        agent_id: agent_id.ok_or_else(|| {
            Diagnostic::error("L025", "`:memory` requires `:agent-id`", value.span)
        })?,
        connection,
        conversation_id: conversation_id.ok_or_else(|| {
            Diagnostic::error("L025", "`:memory` requires `:conversation-id`", value.span)
        })?,
        compaction,
    })
}

pub(super) fn ai_mcp<E: StepExpr>(
    value: &Spanned<E>,
) -> Result<BTreeMap<String, LispAiMcpServer<E>>, Diagnostic> {
    let entries = value
        .node
        .as_map()
        .ok_or_else(|| Diagnostic::error("L023", "`:mcp` must be a map of servers", value.span))?;
    let mut servers = BTreeMap::new();
    for (name, server) in entries {
        let fields = server.node.as_map().ok_or_else(|| {
            Diagnostic::error(
                "L023",
                "an MCP server must be a map `{:connection ...}`",
                server.span,
            )
        })?;
        let mut connection = None;
        for (key, field) in fields {
            match key {
                "connection" => connection = Some(boxed(field)),
                other => return Err(unknown("MCP server", other, field.span, &["connection"])),
            }
        }
        servers.insert(
            name.to_string(),
            LispAiMcpServer {
                connection: connection.ok_or_else(|| {
                    Diagnostic::error("L025", "an MCP server requires `:connection`", server.span)
                })?,
            },
        );
    }
    Ok(servers)
}

const AI_AGENT_OPTIONS: [&str; 19] = [
    "id",
    "name",
    "connection",
    "system",
    "user",
    "model",
    "temperature",
    "max-tokens",
    "max-iterations",
    "max-retries",
    "retry-delay-ms",
    "timeout-ms",
    "turn-timeout-ms",
    "output-schema",
    "tools",
    "memory",
    "mcp",
    "durable",
    "breakpoint",
];

fn ai_agent<E: StepExpr>(call: &EffectCallExpr<E>, at: Span) -> Result<AiAgentExpr<E>, Diagnostic> {
    let options = options_with_map(call, "wf/ai-agent", at)?;
    let Some(first) = call.args.first() else {
        return Err(Diagnostic::error(
            "L025",
            "`wf/ai-agent` requires `:system` and `:user`",
            at,
        ));
    };
    let mut system = None;
    let mut user = None;
    let mut agent = AiAgentExpr {
        id: options.id,
        name: options.name,
        connection: None,
        // Replaced below: both are required.
        system: boxed(first),
        user: boxed(first),
        model: None,
        temperature: None,
        max_tokens: None,
        max_iterations: None,
        max_retries: None,
        retry_delay_ms: None,
        timeout_ms: None,
        turn_timeout_ms: None,
        output_schema: BTreeMap::new(),
        tools: BTreeMap::new(),
        memory: None,
        mcp: BTreeMap::new(),
        durable: None,
        breakpoint: None,
    };
    for (key, value) in options.rest {
        match key {
            "connection" => agent.connection = Some(boxed(value)),
            "system" => system = Some(boxed(value)),
            "user" => user = Some(boxed(value)),
            "model" => agent.model = Some(boxed(value)),
            "temperature" => agent.temperature = Some(boxed(value)),
            "max-tokens" => agent.max_tokens = Some(boxed(value)),
            "max-iterations" => agent.max_iterations = Some(positive_of(value, ":max-iterations")?),
            "max-retries" => agent.max_retries = Some(u32_of(value, ":max-retries")?),
            "retry-delay-ms" => agent.retry_delay_ms = Some(nonneg_of(value, ":retry-delay-ms")?),
            "timeout-ms" => agent.timeout_ms = Some(boxed(value)),
            "turn-timeout-ms" => {
                agent.turn_timeout_ms = Some(nonneg_of(value, ":turn-timeout-ms")?);
            }
            "output-schema" => agent.output_schema = schema_map(value, ":output-schema")?,
            "tools" => agent.tools = ai_tools(value)?,
            "memory" => agent.memory = Some(ai_memory(value)?),
            "mcp" => agent.mcp = ai_mcp(value)?,
            "durable" => agent.durable = Some(bool_of(value, ":durable")?),
            "breakpoint" => agent.breakpoint = Some(bool_of(value, ":breakpoint")?),
            other => {
                return Err(unknown(
                    "`wf/ai-agent`",
                    other,
                    value.span,
                    &AI_AGENT_OPTIONS,
                ));
            }
        }
    }
    agent.system =
        system.ok_or_else(|| Diagnostic::error("L025", "`wf/ai-agent` requires `:system`", at))?;
    agent.user =
        user.ok_or_else(|| Diagnostic::error("L025", "`wf/ai-agent` requires `:user`", at))?;
    Ok(agent)
}

fn wait_for_signal<E: StepExpr>(
    call: &EffectCallExpr<E>,
    at: Span,
) -> Result<WaitForSignalExpr<E>, Diagnostic> {
    let options = options_with_map(call, "wf/wait-for-signal", at)?;
    let mut wait = WaitForSignalExpr {
        id: options.id,
        name: options.name,
        timeout_ms: None,
        message: None,
        response_schema: BTreeMap::new(),
        action: None,
        on_wait: None,
        on_timeout: None,
        breakpoint: None,
    };
    for (key, value) in options.rest {
        match key {
            "timeout-ms" => wait.timeout_ms = Some(boxed(value)),
            "message" => wait.message = Some(boxed(value)),
            "response-schema" => wait.response_schema = schema_map(value, ":response-schema")?,
            "action" => wait.action = Some(wait_action(value)?),
            "on-wait" => {
                let clause = match value.node.as_function() {
                    Some(([signal], body)) => OnWaitClause {
                        signal_var: signal.clone(),
                        body: boxed(body),
                    },
                    _ => {
                        return Err(Diagnostic::error(
                            "L023",
                            "`:on-wait` must be `(fn [signal] ...)`",
                            value.span,
                        ));
                    }
                };
                wait.on_wait = Some(clause);
            }
            // The value a wait gives when nobody answers in time: written as
            // itself, or as a function of nothing that gives it.
            "on-timeout" => {
                wait.on_timeout = Some(match value.node.as_function() {
                    Some(([], body)) => boxed(body),
                    Some(_) => {
                        return Err(Diagnostic::error(
                            "L023",
                            "`:on-timeout` takes a value, or `(fn [] ...)`",
                            value.span,
                        ));
                    }
                    None => boxed(value),
                });
            }
            "breakpoint" => wait.breakpoint = Some(bool_of(value, ":breakpoint")?),
            other => {
                return Err(unknown(
                    "`wf/wait-for-signal`",
                    other,
                    value.span,
                    &[
                        "id",
                        "name",
                        "timeout-ms",
                        "message",
                        "response-schema",
                        "action",
                        "on-wait",
                        "on-timeout",
                        "breakpoint",
                    ],
                ));
            }
        }
    }
    Ok(wait)
}

fn wait_for_instances<E: StepExpr>(
    call: &EffectCallExpr<E>,
    at: Span,
) -> Result<WaitForInstancesExpr<E>, Diagnostic> {
    let [instance_ids] = call.args.as_slice() else {
        return Err(arity(
            "wf/wait-for-instances",
            "the runs to wait for, and its options",
            at,
        ));
    };
    let mut wait = WaitForInstancesExpr {
        id: call.id.clone(),
        name: call.name.clone(),
        instance_ids: boxed(instance_ids),
        mode: WaitForInstancesMode::All,
        deadline_ms: None,
        breakpoint: None,
    };
    for (key, value) in options_of(call).rest {
        match key {
            "mode" => {
                wait.mode = match keyword_of(value, ":mode")? {
                    "all" => WaitForInstancesMode::All,
                    "any" => WaitForInstancesMode::Any,
                    other => {
                        return Err(Diagnostic::error(
                            "L023",
                            format!("invalid `:mode` `:{other}` (expected `:all` or `:any`)"),
                            value.span,
                        ));
                    }
                };
            }
            "deadline-ms" => wait.deadline_ms = Some(boxed(value)),
            "breakpoint" => wait.breakpoint = Some(bool_of(value, ":breakpoint")?),
            other => {
                return Err(unknown(
                    "`wf/wait-for-instances`",
                    other,
                    value.span,
                    &["id", "name", "mode", "deadline-ms", "breakpoint"],
                ));
            }
        }
    }
    Ok(wait)
}

fn log<E: StepExpr>(call: &EffectCallExpr<E>, at: Span) -> Result<LogExpr<E>, Diagnostic> {
    let [level, message] = call.args.as_slice() else {
        return Err(arity(
            "wf/log",
            "a level and a message, and its options",
            at,
        ));
    };
    let level =
        LispLogLevel::parse_keyword(keyword_of(level, "a log level")?).ok_or_else(|| {
            Diagnostic::error(
                "L023",
                "a log level is `:debug`, `:info`, `:warning` or `:error`",
                level.span,
            )
        })?;
    let mut log = LogExpr {
        id: call.id.clone(),
        name: call.name.clone(),
        level,
        message: boxed(message),
        context: BTreeMap::new(),
        breakpoint: None,
    };
    for (key, value) in options_of(call).rest {
        match key {
            "context" => log.context = expr_map(value, "`:context`")?,
            "breakpoint" => log.breakpoint = Some(bool_of(value, ":breakpoint")?),
            other => {
                return Err(unknown(
                    "`wf/log`",
                    other,
                    value.span,
                    &["id", "name", "context", "breakpoint"],
                ));
            }
        }
    }
    Ok(log)
}

/// The step a call is, with every part of it read.
pub fn read_step<E: StepExpr>(
    call: &EffectCallExpr<E>,
    at: Span,
) -> Result<StepNode<E>, Diagnostic> {
    let name = format!("{}/{}", call.invoke_alias, call.member);
    Ok(match step_of(call).kind {
        StepKind::Agent {
            agent_id,
            capability_id,
        } => StepNode::Effect(Effect::Agent(agent(call, agent_id, capability_id, at)?)),
        StepKind::AiAgent => StepNode::Effect(Effect::AiAgent(ai_agent(call, at)?)),
        StepKind::EmbedWorkflow { child_workflow_id } => {
            StepNode::Effect(Effect::EmbedWorkflow(embed(call, child_workflow_id, at)?))
        }
        StepKind::Delay => {
            let [duration_ms] = call.args.as_slice() else {
                return Err(arity(
                    &name,
                    "a number of milliseconds, and its options",
                    at,
                ));
            };
            StepNode::Await(Await::Delay(DelayExpr {
                id: call.id.clone(),
                name: call.name.clone(),
                duration_ms: boxed(duration_ms),
                breakpoint: breakpoint_only(call, "`wf/delay`", &[])?,
            }))
        }
        StepKind::Recorded(recorded) => {
            let given = match recorded {
                Recorded::RandInt => call.args.as_slice(),
                _ => arguments(call),
            };
            let (kind, bound) = match (recorded, given) {
                (Recorded::Now, []) => (JournalKind::Now, None),
                (Recorded::Rand, []) => (JournalKind::Rand, None),
                (Recorded::RandomUuid, []) => (JournalKind::RandomUuid, None),
                (Recorded::RandInt, [bound]) => (JournalKind::RandInt, Some(boxed(bound))),
                (Recorded::RandInt, _) => return Err(arity(&name, "a bound", at)),
                _ => return Err(arity(&name, "no argument", at)),
            };
            StepNode::Effect(Effect::Journal(JournalExpr {
                kind,
                id: call.id.clone(),
                name: call.name.clone(),
                bound,
                breakpoint: breakpoint_only(call, &format!("`{name}`"), &[])?,
            }))
        }
        StepKind::WaitForSignal => {
            StepNode::Await(Await::WaitForSignal(wait_for_signal(call, at)?))
        }
        StepKind::WaitForInstances => {
            StepNode::Await(Await::WaitForInstances(wait_for_instances(call, at)?))
        }
        StepKind::SetState => {
            let [values] = call.args.as_slice() else {
                return Err(arity(&name, "a map of values, and its options", at));
            };
            StepNode::Effect(Effect::SetState(SetStateExpr {
                id: call.id.clone(),
                name: call.name.clone(),
                values: expr_map(values, "a state patch")?,
                breakpoint: breakpoint_only(call, "`wf/set-state`", &[])?,
            }))
        }
        StepKind::GetState => {
            if !arguments(call).is_empty() {
                return Err(arity(&name, "no argument", at));
            }
            StepNode::Effect(Effect::GetState(GetStateExpr {
                id: call.id.clone(),
                name: call.name.clone(),
                breakpoint: breakpoint_only(call, "`wf/get-state`", &[])?,
            }))
        }
        StepKind::Log => StepNode::Effect(Effect::Log(log(call, at)?)),
        StepKind::UnknownCore => {
            return Err(Diagnostic::error(
                "L015",
                format!("`{name}` is not something a workflow can do"),
                at,
            ));
        }
    })
}

/// `(fail {...})`: the error a workflow raises, as the error step it is.
/// `argument` is what `fail` was called with.
pub fn read_fail<E: StepExpr>(argument: &Spanned<E>, at: Span) -> Result<ErrorExpr<E>, Diagnostic> {
    let entries = argument.node.as_map().ok_or_else(|| {
        Diagnostic::error(
            "L023",
            "`fail` takes a map `{:code ... :message ...}`",
            argument.span,
        )
    })?;
    let mut error = ErrorExpr {
        id: None,
        name: None,
        category: ErrorCategory::Permanent,
        code: String::new(),
        // Replaced below: a message is required.
        message: boxed(argument),
        severity: None,
        context: BTreeMap::new(),
        breakpoint: None,
    };
    let mut code = None;
    let mut message = None;
    // A category and a severity are written as a keyword or as a string.
    let word = |value: &Spanned<E>| {
        value
            .node
            .as_keyword()
            .or_else(|| value.node.as_string())
            .map(str::to_string)
    };
    for (key, value) in entries {
        match key {
            "id" => error.id = Some(string_of(value, ":id")?),
            "name" => error.name = Some(string_of(value, ":name")?),
            "category" => {
                error.category = match word(value).as_deref() {
                    Some("transient") => ErrorCategory::Transient,
                    Some("permanent") => ErrorCategory::Permanent,
                    _ => {
                        return Err(Diagnostic::error(
                            "L023",
                            "`:category` is `:transient` or `:permanent`",
                            value.span,
                        ));
                    }
                };
            }
            "code" => code = Some(string_of(value, ":code")?),
            "message" => message = Some(boxed(value)),
            "severity" => {
                error.severity = Some(match word(value).as_deref() {
                    Some("info") => ErrorSeverity::Info,
                    Some("warning") => ErrorSeverity::Warning,
                    Some("error") => ErrorSeverity::Error,
                    Some("critical") => ErrorSeverity::Critical,
                    _ => {
                        return Err(Diagnostic::error(
                            "L023",
                            "`:severity` is `:info`, `:warning`, `:error` or `:critical`",
                            value.span,
                        ));
                    }
                });
            }
            "context" => error.context = expr_map(value, "`:context`")?,
            "breakpoint" => error.breakpoint = Some(bool_of(value, ":breakpoint")?),
            other => {
                return Err(unknown(
                    "`fail`",
                    other,
                    value.span,
                    &[
                        "id",
                        "name",
                        "category",
                        "code",
                        "message",
                        "severity",
                        "context",
                        "breakpoint",
                    ],
                ));
            }
        }
    }
    error.code = code.ok_or_else(|| Diagnostic::error("L025", "`fail` requires `:code`", at))?;
    error.message =
        message.ok_or_else(|| Diagnostic::error("L025", "`fail` requires `:message`", at))?;
    Ok(error)
}

/// [`step_of_expr`], for an expression whose place in the source is not at
/// hand: nothing is reported, so nothing needs one.
pub fn step_of_node(expr: &Expr) -> Option<StepNode<Expr>> {
    let nowhere = Span {
        start: 0,
        end: 0,
        line: 0,
        col: 0,
    };
    step_of_expr(&Spanned::new(expr.clone(), nowhere))
}

/// A wait's `:on-wait (fn [request] body)`, as it stands in the call: the
/// name and the body are the tree's own, not copies. It is among the call's
/// options, or among the keys of the one map the wait is written with.
pub fn on_wait_of<E: StepExpr>(
    call: &EffectCallExpr<E>,
) -> Option<(&Spanned<String>, &Spanned<E>)> {
    let among_options = call
        .options
        .iter()
        .find(|(key, _)| key == "on-wait")
        .map(|(_, value)| value);
    let in_the_map = || {
        let [map] = call.args.as_slice() else {
            return None;
        };
        map.node
            .as_map()?
            .into_iter()
            .find(|(key, _)| *key == "on-wait")
            .map(|(_, value)| value)
    };
    match among_options.or_else(in_the_map)?.node.as_function()? {
        ([request], body) => Some((request, body)),
        _ => None,
    }
}

/// The step a surface expression is, when it is one Runtara can read: a call,
/// or `fail`. What cannot be read is no step here; a workflow's check says why.
pub fn step_of_expr(expr: &Spanned<Expr>) -> Option<StepNode<Expr>> {
    match &expr.node {
        Expr::Call(call) => read_step(call, expr.span).ok(),
        Expr::PureCall {
            op: runtara_lisp::ast::PureOp::Fail,
            args,
        } if args.len() == 1 => read_fail(&args[0], expr.span)
            .ok()
            .map(|error| StepNode::Effect(Effect::Fail(error))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_lisp::kernel::expand;
    use runtara_lisp::parse_workflow;

    /// Every call in a workflow's body, in source order, with where it is.
    fn calls(expr: &Spanned<Expr>, out: &mut Vec<(EffectCallExpr, Span)>) {
        match &expr.node {
            Expr::Call(call) => out.push((call.clone(), expr.span)),
            Expr::Let { bindings, body } => {
                for binding in bindings {
                    calls(&binding.value, out);
                }
                calls(body, out);
            }
            _ => {}
        }
    }

    fn steps_of(body: &str) -> Vec<Result<StepNode, Diagnostic>> {
        let source = format!(
            "(ns demo (:require [runtara.core :as wf] [http :as http] [workflow.pricing :as pricing]))\n\
             (def config {{:name \"demo\"}})\n(defn run [data]\n  {body})"
        );
        let workflow = parse_workflow(&source).unwrap_or_else(|d| panic!("{d}\n{source}"));
        let mut found = Vec::new();
        calls(&workflow.body, &mut found);
        found
            .iter()
            .map(|(call, at)| read_step(call, *at))
            .collect()
    }

    fn step(body: &str) -> StepNode {
        let mut steps = steps_of(body);
        assert_eq!(steps.len(), 1, "{body}");
        steps.remove(0).unwrap_or_else(|d| panic!("{d}\n{body}"))
    }

    fn refused(body: &str) -> Diagnostic {
        steps_of(body).remove(0).expect_err(body)
    }

    #[test]
    fn an_agent_call_has_its_input_and_its_options() {
        let StepNode::Effect(Effect::Agent(agent)) = step(
            r#"(http/http-request {:url (:url data) :method "GET"}
                 {:id "fetch" :name "Fetch" :connection "c-1" :max-retries 2
                  :retry-delay-ms 500 :timeout-ms (:limit data) :durable false :breakpoint true})"#,
        ) else {
            panic!()
        };
        assert_eq!(
            (agent.agent_id.as_str(), agent.capability_id.as_str()),
            ("http", "http-request")
        );
        assert_eq!(agent.id.as_deref(), Some("fetch"));
        assert_eq!(agent.name.as_deref(), Some("Fetch"));
        assert_eq!(agent.input.keys().collect::<Vec<_>>(), ["method", "url"]);
        assert_eq!(
            (agent.max_retries, agent.retry_delay_ms),
            (Some(2), Some(500))
        );
        assert_eq!((agent.durable, agent.breakpoint), (Some(false), Some(true)));
        assert!(agent.connection.is_some() && agent.timeout_ms.is_some());

        // No input and no options is a call too.
        let StepNode::Effect(Effect::Agent(bare)) = step("(http/ping)") else {
            panic!()
        };
        assert!(bare.input.is_empty() && bare.max_retries.is_none());

        let error = refused(r#"(http/http-request {:url "u"} {:retries 3})"#);
        assert_eq!(error.code, "L021");
        assert!(error.message.contains("`:retries`"), "{error}");
        assert_eq!(
            refused(r#"(http/http-request {:url "u"} {:max-retries "many"})"#).code,
            "L023"
        );
    }

    #[test]
    fn the_engine_s_own_steps_are_read_with_their_parts() {
        assert!(matches!(
            step(r#"(wf/delay 1500 {:id "pause"})"#),
            StepNode::Await(Await::Delay(DelayExpr { id: Some(id), .. })) if id == "pause"
        ));
        assert!(matches!(
            step("(wf/rand-int 10)"),
            StepNode::Effect(Effect::Journal(JournalExpr {
                kind: JournalKind::RandInt,
                bound: Some(_),
                ..
            }))
        ));
        assert!(matches!(
            step("(wf/now)"),
            StepNode::Effect(Effect::Journal(JournalExpr {
                kind: JournalKind::Now,
                bound: None,
                ..
            }))
        ));
        let StepNode::Effect(Effect::Log(log)) =
            step(r#"(wf/log :warning "careful" {:context {:n 1}})"#)
        else {
            panic!()
        };
        assert_eq!(log.level, LispLogLevel::Warning);
        assert_eq!(log.context.keys().collect::<Vec<_>>(), ["n"]);
        let StepNode::Effect(Effect::SetState(state)) =
            step(r#"(wf/set-state {:stage "done"} {:id "mark"})"#)
        else {
            panic!()
        };
        assert_eq!(state.values.keys().collect::<Vec<_>>(), ["stage"]);
        assert!(matches!(
            step("(wf/get-state)"),
            StepNode::Effect(Effect::GetState(_))
        ));
        let StepNode::Await(Await::WaitForInstances(wait)) =
            step("(wf/wait-for-instances (:ids data) {:mode :any :deadline-ms 60000})")
        else {
            panic!()
        };
        assert_eq!(wait.mode, WaitForInstancesMode::Any);
        assert!(wait.deadline_ms.is_some());
        let StepNode::Effect(Effect::EmbedWorkflow(child)) =
            step("(pricing/run {:n 1} {:version 3 :max-retries 0})")
        else {
            panic!()
        };
        assert_eq!(child.child_workflow_id, "pricing");
        assert_eq!(
            child.child_version,
            LispChildVersion::Specific(3.try_into().unwrap())
        );
        assert_eq!(child.max_retries, Some(0));

        // A step that takes no argument is written with an empty map before
        // its options, which is no argument.
        assert!(matches!(
            step(r#"(wf/get-state {} {:id "peek"})"#),
            StepNode::Effect(Effect::GetState(GetStateExpr { id: Some(id), .. })) if id == "peek"
        ));
        assert!(matches!(
            step(r#"(wf/now {} {:id "t"})"#),
            StepNode::Effect(Effect::Journal(JournalExpr { id: Some(id), bound: None, .. })) if id == "t"
        ));
        assert_eq!(refused("(wf/now 5)").code, "L022");
        assert_eq!(refused("(wf/delay)").code, "L022");
        assert_eq!(refused("(wf/no-such-thing 1)").code, "L015");
        assert_eq!(refused("(wf/log :loud \"x\")").code, "L023");
    }

    #[test]
    fn a_wait_for_a_signal_keeps_its_schema_its_action_and_its_handlers() {
        let StepNode::Await(Await::WaitForSignal(wait)) = step(
            r#"(wf/wait-for-signal
                 {:timeout-ms 86400000
                  :response-schema {:decision {:type :string :required true :enum ["approve" "reject"]}}
                  :action {:key "review" :correlation {:caseId (:caseId data)}}}
                 {:id "approval"
                  :on-wait (fn [request] (http/notify {:id (:signalId request)}))
                  :on-timeout (fn [] {:decision "nobody"})})"#,
        ) else {
            panic!()
        };
        assert_eq!(wait.id.as_deref(), Some("approval"));
        let decision = &wait.response_schema["decision"];
        assert!(decision.required);
        assert_eq!(decision.enum_values.as_ref().map(Vec::len), Some(2));
        let action = wait.action.unwrap();
        assert_eq!(action.key.as_deref(), Some("review"));
        assert_eq!(action.correlation.keys().collect::<Vec<_>>(), ["caseId"]);
        assert_eq!(wait.on_wait.unwrap().signal_var.node, "request");
        assert!(wait.on_timeout.is_some());

        // Its id and its handlers may be written in the one map as well.
        let StepNode::Await(Await::WaitForSignal(wait)) =
            step(r#"(wf/wait-for-signal {:id "approval" :timeout-ms 1000})"#)
        else {
            panic!()
        };
        assert_eq!(wait.id.as_deref(), Some("approval"));
        assert_eq!(
            refused("(wf/wait-for-signal {:timeout-ms 1} {:on-wait 5})").code,
            "L023"
        );

        // What whoever answers is told: any expression.
        let StepNode::Await(Await::WaitForSignal(wait)) = step(
            r#"(wf/wait-for-signal {:message (str "Number is " (:n data)) :timeout-ms 1000})"#,
        ) else {
            panic!()
        };
        assert!(wait.message.is_some());
        let unknown = refused(r#"(wf/wait-for-signal {:prompt "Go?"})"#);
        assert_eq!(unknown.code, "L021");
        assert!(unknown.hint.unwrap().contains("`:message`"));
    }

    #[test]
    fn the_ai_agent_keeps_its_tools_its_memory_and_its_servers() {
        let StepNode::Effect(Effect::AiAgent(agent)) = step(
            r#"(wf/ai-agent
                 {:id "assistant"
                  :connection "llm-1"
                  :system "You help."
                  :user (:question data)
                  :max-iterations 4
                  :output-schema {:answer {:type :string :required true}}
                  :tools {:lookup {:tool-type :agent :agent-id "http" :capability-id "http-request"
                                   :description "Look something up" :fixed-inputs {:method "GET"}}
                          :price {:tool-type :embed-workflow :child-workflow-id "pricing"}
                          :ask {:tool-type :wait-for-signal :action {:key "ask"}}}
                  :memory {:agent-id "memory" :conversation-id (:thread data)
                           :compaction {:max-messages 20 :strategy :sliding-window}}
                  :mcp {:docs {:connection "mcp-1"}}})"#,
        ) else {
            panic!()
        };
        assert_eq!(agent.id.as_deref(), Some("assistant"));
        assert_eq!(agent.max_iterations.map(NonZeroU32::get), Some(4));
        assert!(agent.output_schema["answer"].required);
        assert_eq!(
            agent.tools.keys().collect::<Vec<_>>(),
            ["ask", "lookup", "price"]
        );
        assert!(matches!(
            &agent.tools["lookup"],
            LispAiTool::Agent { agent_id, fixed_inputs, .. }
                if agent_id == "http" && fixed_inputs.contains_key("method")
        ));
        let memory = agent.memory.unwrap();
        assert_eq!(
            memory.compaction.unwrap().strategy,
            Some(LispCompactionStrategy::SlidingWindow)
        );
        assert!(agent.mcp.contains_key("docs"));

        assert_eq!(refused(r#"(wf/ai-agent {:system "s"})"#).code, "L025");
        assert_eq!(
            refused(r#"(wf/ai-agent {:system "s" :user "u" :tools {:t {:tool-type :magic}}})"#)
                .code,
            "L023"
        );
    }

    #[test]
    fn the_kernel_s_calls_read_the_same_and_fail_is_an_error_step() {
        let workflow = parse_workflow(
            "(ns demo (:require [runtara.core :as wf] [http :as http]))\n\
             (defn run [data]\n  (http/http-request {:url (:url data)} {:max-retries 1}))",
        )
        .unwrap();
        let kernel = expand(&workflow.body);
        let KExpr::Effect(call) = &kernel.node else {
            panic!("{kernel:?}")
        };
        let StepNode::Effect(Effect::Agent(agent)) = read_step(call, kernel.span).unwrap() else {
            panic!()
        };
        assert_eq!(agent.max_retries, Some(1));
        assert!(agent.input.contains_key("url"));

        let failing = parse_workflow(
            "(ns demo)\n(defn run [data]\n  (fail {:code \"TOO_MANY\" :message (str \"n=\" (:n data)) \
             :category :transient :severity \"warning\" :context {:n (:n data)}}))",
        )
        .unwrap();
        let Expr::PureCall { args, .. } = &failing.body.node else {
            panic!("{:?}", failing.body.node)
        };
        let error = read_fail(&args[0], failing.body.span).unwrap();
        assert_eq!(error.code, "TOO_MANY");
        assert_eq!(error.category, ErrorCategory::Transient);
        assert_eq!(error.severity, Some(ErrorSeverity::Warning));
        assert!(error.context.contains_key("n"));
    }
}

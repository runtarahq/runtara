// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Writes a step back as the call it is read from: the inverse of
//! [`super::read`].
//!
//! A visual edit reads a call as a step, changes the step, and writes it
//! here. What the edit did not touch is written as it stood: an argument or
//! an option that still says the same keeps its place, its spelling and its
//! span, and a key keeps its position among the others. Only what is new is
//! written in the one way this module has for it.

use std::collections::{BTreeMap, BTreeSet};

use runtara_lisp::ast::{EffectCallExpr, Expr, LispSchemaField, MapKey, PureOp};
use runtara_lisp::sexpr::SExpr;
use runtara_lisp::{Span, Spanned};
use serde_json::Value;

use super::model::*;
use super::read::{
    StepExpr, ai_mcp, ai_memory, ai_tools, child_version, schema_field, schema_fields, wait_action,
};
use super::{CORE_NAMESPACE, StepKind, WORKFLOW_NAMESPACE_PREFIX, step_of};
use crate::{ErrorCategory, ErrorSeverity, WaitForInstancesMode};

/// A written value that is a literal: what a schema and its defaults are
/// made of, in a call (`Expr`) and in the header (`SExpr`).
pub(super) trait Literal: Sized {
    fn nil() -> Self;
    fn bool(value: bool) -> Self;
    fn int(value: i64) -> Self;
    fn float(value: f64) -> Self;
    fn string(value: String) -> Self;
    fn keyword(value: String) -> Self;
    fn vector(items: Vec<Self>) -> Self;
    fn map(entries: Vec<(String, Self)>) -> Self;
}

fn at<T>(node: T) -> Spanned<T> {
    Spanned::new(node, Span::default())
}

/// Whether `key` can be written as a keyword; any other is written as a
/// string.
pub(super) fn is_plain_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && !key.starts_with(|c: char| c.is_ascii_digit())
}

fn map_key(key: &str) -> MapKey {
    if is_plain_key(key) {
        MapKey::Keyword(key.to_string())
    } else {
        MapKey::Str(key.to_string())
    }
}

impl Literal for Expr {
    fn nil() -> Self {
        Self::Nil
    }
    fn bool(value: bool) -> Self {
        Self::Bool(value)
    }
    fn int(value: i64) -> Self {
        Self::Int(value)
    }
    fn float(value: f64) -> Self {
        Self::Float(value)
    }
    fn string(value: String) -> Self {
        Self::Str(value)
    }
    fn keyword(value: String) -> Self {
        Self::Keyword(value)
    }
    fn vector(items: Vec<Self>) -> Self {
        Self::Vector(items.into_iter().map(at).collect())
    }
    fn map(entries: Vec<(String, Self)>) -> Self {
        Self::Map(
            entries
                .into_iter()
                .map(|(key, value)| (at(map_key(&key)), at(value)))
                .collect(),
        )
    }
}

impl Literal for SExpr {
    fn nil() -> Self {
        Self::Nil
    }
    fn bool(value: bool) -> Self {
        Self::Bool(value)
    }
    fn int(value: i64) -> Self {
        Self::Int(value)
    }
    fn float(value: f64) -> Self {
        Self::Float(value)
    }
    fn string(value: String) -> Self {
        Self::Str(value)
    }
    fn keyword(value: String) -> Self {
        Self::Keyword(value)
    }
    fn vector(items: Vec<Self>) -> Self {
        Self::Vector(items.into_iter().map(at).collect())
    }
    fn map(entries: Vec<(String, Self)>) -> Self {
        Self::Map(
            entries
                .into_iter()
                .map(|(key, value)| {
                    let key = if is_plain_key(&key) {
                        Self::Keyword(key)
                    } else {
                        Self::Str(key)
                    };
                    (at(key), at(value))
                })
                .collect(),
        )
    }
}

/// A JSON value, written as the literal that reads back as it.
pub(super) fn json_literal<L: Literal>(value: &Value) -> L {
    match value {
        Value::Null => L::nil(),
        Value::Bool(b) => L::bool(*b),
        Value::Number(n) => match n.as_i64() {
            Some(i) => L::int(i),
            None => L::float(n.as_f64().unwrap_or(0.0)),
        },
        Value::String(text) => L::string(text.clone()),
        Value::Array(items) => L::vector(items.iter().map(json_literal).collect()),
        Value::Object(object) => L::map(
            object
                .iter()
                .map(|(key, value)| (key.clone(), json_literal(value)))
                .collect(),
        ),
    }
}

/// A schema field, written as the map [`schema_field`] reads. Its
/// `:visible-when` and `:required-when` are not written: a step's schema and
/// a workflow's state have none.
pub(super) fn schema_field_literal<L: Literal>(field: &LispSchemaField) -> L {
    let mut entries: Vec<(String, L)> = vec![(
        "type".to_string(),
        L::keyword(field.field_type.as_str().to_string()),
    )];
    let mut put = |key: &str, value: L| entries.push((key.to_string(), value));
    if let Some(description) = &field.description {
        put("description", L::string(description.clone()));
    }
    if field.required {
        put("required", L::bool(true));
    }
    if let Some(nullable) = field.nullable {
        put("nullable", L::bool(nullable));
    }
    if let Some(default) = &field.default {
        put("default", json_literal(default));
    }
    if let Some(example) = &field.example {
        put("example", json_literal(example));
    }
    if let Some(items) = &field.items {
        put("items", schema_field_literal(items));
    }
    if let Some(values) = &field.enum_values {
        put("enum", L::vector(values.iter().map(json_literal).collect()));
    }
    if let Some(integration) = &field.integration {
        put("integration", L::string(integration.clone()));
    }
    if let Some(properties) = &field.properties {
        put("properties", schema_fields_literal(properties));
    }
    if let Some(label) = &field.label {
        put("label", L::string(label.clone()));
    }
    if let Some(placeholder) = &field.placeholder {
        put("placeholder", L::string(placeholder.clone()));
    }
    if let Some(order) = field.order {
        put("order", L::int(i64::from(order)));
    }
    if let Some(format) = &field.format {
        put("format", L::string(format.clone()));
    }
    if let Some(min) = field.min {
        put("min", L::float(min));
    }
    if let Some(max) = field.max {
        put("max", L::float(max));
    }
    if let Some(pattern) = &field.pattern {
        put("pattern", L::string(pattern.clone()));
    }
    L::map(entries)
}

pub(super) fn schema_fields_literal<L: Literal>(fields: &BTreeMap<String, LispSchemaField>) -> L {
    L::map(
        fields
            .iter()
            .map(|(name, field)| (name.clone(), schema_field_literal(field)))
            .collect(),
    )
}

fn whole(n: u64) -> Expr {
    Expr::Int(i64::try_from(n).unwrap_or(i64::MAX))
}

/// `new`, as it stood in the original when it says the same there.
fn kept(original: Option<&Spanned<Expr>>, new: Expr) -> Spanned<Expr> {
    match original {
        Some(original) if original.node == new => original.clone(),
        _ => at(new),
    }
}

/// A word that is read from a keyword or a string: as it stood when it says
/// the same, and otherwise a keyword.
fn word(original: Option<&Spanned<Expr>>, text: &str) -> Spanned<Expr> {
    match original {
        Some(original) if matches!(&original.node, Expr::Keyword(w) | Expr::Str(w) if w == text) => {
            original.clone()
        }
        _ => at(Expr::Keyword(text.to_string())),
    }
}

fn entries_of(map: Option<&Spanned<Expr>>) -> &[(Spanned<MapKey>, Spanned<Expr>)] {
    match map.map(|map| &map.node) {
        Some(Expr::Map(entries)) => entries,
        _ => &[],
    }
}

fn entry<'a>(map: Option<&'a Spanned<Expr>>, key: &str) -> Option<&'a Spanned<Expr>> {
    entries_of(map)
        .iter()
        .find(|(written, _)| written.node.as_str() == key)
        .map(|(_, value)| value)
}

/// A map literal of `wanted`, with the keys `original` has in the order and
/// the spelling they have there, and the others after them.
fn map_like(
    original: Option<&Spanned<Expr>>,
    wanted: Vec<(String, Spanned<Expr>)>,
) -> Spanned<Expr> {
    let mut wanted: Vec<Option<(String, Spanned<Expr>)>> = wanted.into_iter().map(Some).collect();
    let mut entries = Vec::with_capacity(wanted.len());
    let mut written = BTreeSet::new();
    for (key, _) in entries_of(original) {
        if !written.insert(key.node.as_str()) {
            continue;
        }
        if let Some(found) = wanted
            .iter_mut()
            .find(|slot| matches!(slot, Some((name, _)) if name == key.node.as_str()))
            && let Some((_, value)) = found.take()
        {
            entries.push((key.clone(), value));
        }
    }
    for (key, value) in wanted.into_iter().flatten() {
        entries.push((at(map_key(&key)), value));
    }
    let node = Expr::Map(entries);
    match original {
        Some(original) => Spanned::new(node, original.span),
        None => at(node),
    }
}

/// A map of expressions: an agent's inputs, a state patch, a log line's
/// context.
fn expr_map(
    original: Option<&Spanned<Expr>>,
    values: &BTreeMap<String, Spanned<Expr>>,
) -> Spanned<Expr> {
    map_like(
        original,
        values
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    )
}

/// A schema, as it stood when it still says the same, and otherwise with
/// each field that does as it stood.
fn schema_map(
    original: Option<&Spanned<Expr>>,
    fields: &BTreeMap<String, LispSchemaField>,
) -> Spanned<Expr> {
    if let Some(original) = original
        && let Some(json) = original.node.as_json()
        && schema_fields(&json, original.span).as_ref() == Ok(fields)
    {
        return original.clone();
    }
    let wanted = fields
        .iter()
        .map(|(name, field)| {
            let stands = entry(original, name).filter(|written| {
                written
                    .node
                    .as_json()
                    .and_then(|json| schema_field(&json, written.span).ok())
                    .as_ref()
                    == Some(field)
            });
            let value = match stands {
                Some(written) => written.clone(),
                None => at(schema_field_literal(field)),
            };
            (name.clone(), value)
        })
        .collect();
    map_like(original, wanted)
}

fn version(original: Option<&Spanned<Expr>>, version: LispChildVersion) -> Option<Spanned<Expr>> {
    if let Some(original) = original
        && child_version(original) == Ok(version)
    {
        return Some(original.clone());
    }
    match version {
        LispChildVersion::Latest => None,
        LispChildVersion::Specific(n) => Some(at(Expr::Int(i64::from(n.get())))),
    }
}

fn action(original: Option<&Spanned<Expr>>, action: &LispWaitForSignalAction) -> Spanned<Expr> {
    if let Some(original) = original
        && wait_action(original).as_ref() == Ok(action)
    {
        return original.clone();
    }
    let mut wanted = Vec::new();
    if let Some(key) = &action.key {
        wanted.push((
            "key".to_string(),
            kept(entry(original, "key"), Expr::Str(key.clone())),
        ));
    }
    if !action.correlation.is_empty() {
        wanted.push((
            "correlation".to_string(),
            expr_map(entry(original, "correlation"), &action.correlation),
        ));
    }
    if !action.context.is_empty() {
        wanted.push((
            "context".to_string(),
            expr_map(entry(original, "context"), &action.context),
        ));
    }
    map_like(original, wanted)
}

fn tool(original: Option<&Spanned<Expr>>, tool: &LispAiTool) -> Spanned<Expr> {
    let mut wanted: Vec<(String, Spanned<Expr>)> = Vec::new();
    let mut put = |key: &str, value: Spanned<Expr>| wanted.push((key.to_string(), value));
    let text = |key: &str, value: &str| kept(entry(original, key), Expr::Str(value.to_string()));
    let kind = |name: &str| {
        kept(
            entry(original, "tool-type"),
            Expr::Keyword(name.to_string()),
        )
    };
    match tool {
        LispAiTool::Agent {
            description,
            agent_id,
            capability_id,
            connection,
            fixed_inputs,
            max_retries,
            retry_delay_ms,
            timeout_ms,
        } => {
            put("tool-type", kind("agent"));
            if let Some(description) = description {
                put("description", text("description", description));
            }
            put("agent-id", text("agent-id", agent_id));
            put("capability-id", text("capability-id", capability_id));
            if let Some(connection) = connection {
                put("connection", (**connection).clone());
            }
            if !fixed_inputs.is_empty() {
                put(
                    "fixed-inputs",
                    expr_map(entry(original, "fixed-inputs"), fixed_inputs),
                );
            }
            if let Some(n) = max_retries {
                put(
                    "max-retries",
                    kept(entry(original, "max-retries"), whole(u64::from(*n))),
                );
            }
            if let Some(n) = retry_delay_ms {
                put(
                    "retry-delay-ms",
                    kept(entry(original, "retry-delay-ms"), whole(*n)),
                );
            }
            if let Some(timeout) = timeout_ms {
                put("timeout-ms", (**timeout).clone());
            }
        }
        LispAiTool::EmbedWorkflow {
            description,
            child_workflow_id,
            child_version,
            fixed_inputs,
            max_retries,
            retry_delay_ms,
            timeout_ms,
        } => {
            put("tool-type", kind("embed-workflow"));
            if let Some(description) = description {
                put("description", text("description", description));
            }
            put(
                "child-workflow-id",
                text("child-workflow-id", child_workflow_id),
            );
            if let Some(written) = version(entry(original, "child-version"), *child_version) {
                put("child-version", written);
            }
            if !fixed_inputs.is_empty() {
                put(
                    "fixed-inputs",
                    expr_map(entry(original, "fixed-inputs"), fixed_inputs),
                );
            }
            if let Some(n) = max_retries {
                put(
                    "max-retries",
                    kept(entry(original, "max-retries"), whole(u64::from(*n))),
                );
            }
            if let Some(n) = retry_delay_ms {
                put(
                    "retry-delay-ms",
                    kept(entry(original, "retry-delay-ms"), whole(*n)),
                );
            }
            if let Some(timeout) = timeout_ms {
                put("timeout-ms", (**timeout).clone());
            }
        }
        LispAiTool::WaitForSignal {
            description,
            timeout_ms,
            response_schema,
            action: tool_action,
        } => {
            put("tool-type", kind("wait-for-signal"));
            if let Some(description) = description {
                put("description", text("description", description));
            }
            if let Some(timeout) = timeout_ms {
                put("timeout-ms", (**timeout).clone());
            }
            if !response_schema.is_empty() {
                put(
                    "response-schema",
                    schema_map(entry(original, "response-schema"), response_schema),
                );
            }
            if let Some(tool_action) = tool_action {
                put("action", action(entry(original, "action"), tool_action));
            }
        }
    }
    map_like(original, wanted)
}

fn tools(original: Option<&Spanned<Expr>>, tools: &BTreeMap<String, LispAiTool>) -> Spanned<Expr> {
    if let Some(original) = original
        && ai_tools(original).as_ref() == Ok(tools)
    {
        return original.clone();
    }
    map_like(
        original,
        tools
            .iter()
            .map(|(name, one)| (name.clone(), tool(entry(original, name), one)))
            .collect(),
    )
}

fn memory(original: Option<&Spanned<Expr>>, memory: &LispAiMemory) -> Spanned<Expr> {
    if let Some(original) = original
        && ai_memory(original).as_ref() == Ok(memory)
    {
        return original.clone();
    }
    let mut wanted = vec![(
        "agent-id".to_string(),
        kept(
            entry(original, "agent-id"),
            Expr::Str(memory.agent_id.clone()),
        ),
    )];
    if let Some(connection) = &memory.connection {
        wanted.push(("connection".to_string(), (**connection).clone()));
    }
    wanted.push((
        "conversation-id".to_string(),
        (*memory.conversation_id).clone(),
    ));
    if let Some(compaction) = &memory.compaction {
        let written = entry(original, "compaction");
        let mut fields = Vec::new();
        if let Some(n) = compaction.max_messages {
            fields.push((
                "max-messages".to_string(),
                kept(
                    entry(written, "max-messages"),
                    Expr::Int(i64::from(n.get())),
                ),
            ));
        }
        if let Some(strategy) = compaction.strategy {
            fields.push((
                "strategy".to_string(),
                kept(
                    entry(written, "strategy"),
                    Expr::Keyword(strategy.as_keyword().to_string()),
                ),
            ));
        }
        wanted.push(("compaction".to_string(), map_like(written, fields)));
    }
    map_like(original, wanted)
}

fn mcp(
    original: Option<&Spanned<Expr>>,
    servers: &BTreeMap<String, LispAiMcpServer>,
) -> Spanned<Expr> {
    if let Some(original) = original
        && ai_mcp(original).as_ref() == Ok(servers)
    {
        return original.clone();
    }
    map_like(
        original,
        servers
            .iter()
            .map(|(name, server)| {
                (
                    name.clone(),
                    map_like(
                        entry(original, name),
                        vec![("connection".to_string(), (*server.connection).clone())],
                    ),
                )
            })
            .collect(),
    )
}

/// The parts a call is written with, each put where it stood in the
/// original call: among the keys of the one map a form is written with, or
/// among its options.
struct Parts<'a> {
    original: &'a EffectCallExpr,
    /// The one map, of a form that is written with one (`wf/ai-agent`,
    /// `wf/wait-for-signal`).
    map: Option<&'a Spanned<Expr>>,
    one_map: bool,
    in_map: Vec<(String, Spanned<Expr>)>,
    in_options: Vec<(String, Spanned<Expr>)>,
    id: Option<String>,
    name: Option<String>,
}

impl<'a> Parts<'a> {
    fn new(original: &'a EffectCallExpr, one_map: bool) -> Self {
        let map = match original.args.as_slice() {
            [map] if one_map && matches!(map.node, Expr::Map(_)) => Some(map),
            _ => None,
        };
        Self {
            original,
            map,
            one_map,
            in_map: Vec::new(),
            in_options: Vec::new(),
            id: None,
            name: None,
        }
    }

    fn option(&self, key: &str) -> Option<&'a Spanned<Expr>> {
        self.original
            .options
            .iter()
            .find(|(written, _)| written == key)
            .map(|(_, value)| value)
    }

    /// What the original says for `key`: the one map's entry, which is read
    /// after the options, or the option.
    fn written(&self, key: &str) -> Option<&'a Spanned<Expr>> {
        entry(self.map, key).or_else(|| self.option(key))
    }

    /// Writes `key`: where it stood, or, when it is new, in the one map
    /// (`new_in_map`, of a form that has one) or among the options.
    fn put(&mut self, key: &str, value: Spanned<Expr>, new_in_map: bool) {
        let in_map = if entry(self.map, key).is_some() {
            true
        } else if self.option(key).is_some() {
            false
        } else {
            self.one_map && new_in_map
        };
        if in_map {
            self.in_map.push((key.to_string(), value));
        } else {
            self.in_options.push((key.to_string(), value));
        }
    }

    fn expr(&mut self, key: &str, value: Option<&Spanned<Expr>>, new_in_map: bool) {
        if let Some(value) = value {
            self.put(key, value.clone(), new_in_map);
        }
    }

    fn scalar(&mut self, key: &str, value: Option<Expr>, new_in_map: bool) {
        if let Some(value) = value {
            self.put(key, kept(self.written(key), value), new_in_map);
        }
    }

    /// The step's `:id` and `:name`: among the options, where the language
    /// reads them, unless the one map held them.
    fn meta(&mut self, id: &Option<String>, name: &Option<String>) {
        for (key, value, slot) in [("id", id, 0), ("name", name, 1)] {
            let Some(value) = value else { continue };
            if entry(self.map, key).is_some() {
                let written = kept(entry(self.map, key), Expr::Str(value.clone()));
                self.in_map.push((key.to_string(), written));
            } else if slot == 0 {
                self.id = Some(value.clone());
            } else {
                self.name = Some(value.clone());
            }
        }
    }

    fn finish(
        self,
        namespace: String,
        member: &str,
        invoke_alias: String,
        mut args: Vec<Spanned<Expr>>,
    ) -> EffectCallExpr {
        if self.one_map && !self.in_map.is_empty() {
            args = vec![map_like(self.map, self.in_map)];
        }
        // The options in the order they stood, then the new ones.
        let mut wanted: Vec<Option<(String, Spanned<Expr>)>> =
            self.in_options.into_iter().map(Some).collect();
        let mut options = Vec::with_capacity(wanted.len());
        for (key, _) in &self.original.options {
            if let Some(found) = wanted
                .iter_mut()
                .find(|slot| matches!(slot, Some((name, _)) if name == key))
                && let Some(option) = found.take()
            {
                options.push(option);
            }
        }
        options.extend(wanted.into_iter().flatten());
        // An options map that was written empty stays; and one must be
        // written, if only empty, when the last of several arguments is a
        // map: the language would read that map as the options.
        let stood_empty = self.original.has_options
            && self.original.id.is_none()
            && self.original.name.is_none()
            && self.original.options.is_empty();
        let read_as_options =
            args.len() >= 2 && matches!(args.last().map(|a| &a.node), Some(Expr::Map(_)));
        EffectCallExpr {
            namespace,
            member: member.to_string(),
            invoke_alias,
            args,
            id: self.id,
            name: self.name,
            options,
            has_options: stood_empty || read_as_options,
        }
    }
}

/// The alias a call under `runtara.core` is written with: the original's,
/// when it is such a call, and `wf` otherwise.
fn core_alias(original: &EffectCallExpr) -> String {
    if original.namespace == CORE_NAMESPACE {
        original.invoke_alias.clone()
    } else {
        "wf".to_string()
    }
}

/// `step`, written as the call it reads from. `original` is the call the
/// step was read from: what the step still says as that call does is written
/// as it stands there.
pub fn write_step(step: &StepNode<Expr>, original: &EffectCallExpr) -> Expr {
    let core = || (CORE_NAMESPACE.to_string(), core_alias(original));
    let first = original.args.first();
    let call = match step {
        StepNode::Effect(Effect::Agent(agent)) => {
            let mut parts = Parts::new(original, false);
            parts.meta(&agent.id, &agent.name);
            parts.expr("connection", agent.connection.as_deref(), false);
            parts.scalar(
                "max-retries",
                agent.max_retries.map(|n| whole(u64::from(n))),
                false,
            );
            parts.scalar("retry-delay-ms", agent.retry_delay_ms.map(whole), false);
            parts.expr("timeout-ms", agent.timeout_ms.as_deref(), false);
            parts.scalar("durable", agent.durable.map(Expr::Bool), false);
            parts.scalar("breakpoint", agent.breakpoint.map(Expr::Bool), false);
            let same_agent = matches!(
                step_of(original).kind,
                StepKind::Agent { agent_id, .. } if agent_id == agent.agent_id
            );
            let alias = match &agent.invoke_alias {
                Some(alias) => alias.clone(),
                None if same_agent => original.invoke_alias.clone(),
                None => agent.agent_id.clone(),
            };
            let args = if agent.input.is_empty() && first.is_none() {
                Vec::new()
            } else {
                vec![expr_map(first, &agent.input)]
            };
            parts.finish(agent.agent_id.clone(), &agent.capability_id, alias, args)
        }
        StepNode::Effect(Effect::EmbedWorkflow(embed)) => {
            let mut parts = Parts::new(original, false);
            parts.meta(&embed.id, &embed.name);
            if let Some(written) = version(parts.option("version"), embed.child_version) {
                parts.put("version", written, false);
            }
            parts.scalar(
                "max-retries",
                embed.max_retries.map(|n| whole(u64::from(n))),
                false,
            );
            parts.scalar("retry-delay-ms", embed.retry_delay_ms.map(whole), false);
            parts.expr("timeout-ms", embed.timeout_ms.as_deref(), false);
            parts.scalar("durable", embed.durable.map(Expr::Bool), false);
            parts.scalar("breakpoint", embed.breakpoint.map(Expr::Bool), false);
            let namespace = format!("{WORKFLOW_NAMESPACE_PREFIX}{}", embed.child_workflow_id);
            let alias = match &embed.invoke_alias {
                Some(alias) => alias.clone(),
                None if original.namespace == namespace => original.invoke_alias.clone(),
                None => namespace.clone(),
            };
            let args = if embed.input.is_empty() && first.is_none() {
                Vec::new()
            } else {
                vec![expr_map(first, &embed.input)]
            };
            parts.finish(namespace, "run", alias, args)
        }
        StepNode::Effect(Effect::AiAgent(agent)) => {
            let mut parts = Parts::new(original, true);
            parts.meta(&agent.id, &agent.name);
            parts.expr("connection", agent.connection.as_deref(), true);
            parts.expr("system", Some(&agent.system), true);
            parts.expr("user", Some(&agent.user), true);
            parts.expr("model", agent.model.as_deref(), true);
            parts.expr("temperature", agent.temperature.as_deref(), true);
            parts.expr("max-tokens", agent.max_tokens.as_deref(), true);
            parts.scalar(
                "max-iterations",
                agent.max_iterations.map(|n| Expr::Int(i64::from(n.get()))),
                true,
            );
            parts.scalar(
                "max-retries",
                agent.max_retries.map(|n| whole(u64::from(n))),
                true,
            );
            parts.scalar("retry-delay-ms", agent.retry_delay_ms.map(whole), true);
            parts.expr("timeout-ms", agent.timeout_ms.as_deref(), true);
            parts.scalar("turn-timeout-ms", agent.turn_timeout_ms.map(whole), true);
            if !agent.output_schema.is_empty() || parts.written("output-schema").is_some() {
                let written = schema_map(parts.written("output-schema"), &agent.output_schema);
                parts.put("output-schema", written, true);
            }
            if !agent.tools.is_empty() || parts.written("tools").is_some() {
                let written = tools(parts.written("tools"), &agent.tools);
                parts.put("tools", written, true);
            }
            if let Some(configured) = &agent.memory {
                let written = memory(parts.written("memory"), configured);
                parts.put("memory", written, true);
            }
            if !agent.mcp.is_empty() || parts.written("mcp").is_some() {
                let written = mcp(parts.written("mcp"), &agent.mcp);
                parts.put("mcp", written, true);
            }
            parts.scalar("durable", agent.durable.map(Expr::Bool), true);
            parts.scalar("breakpoint", agent.breakpoint.map(Expr::Bool), true);
            let (namespace, alias) = core();
            parts.finish(namespace, "ai-agent", alias, Vec::new())
        }
        StepNode::Effect(Effect::SetState(state)) => {
            let mut parts = Parts::new(original, false);
            parts.meta(&state.id, &state.name);
            parts.scalar("breakpoint", state.breakpoint.map(Expr::Bool), false);
            let (namespace, alias) = core();
            let args = vec![expr_map(first, &state.values)];
            parts.finish(namespace, "set-state", alias, args)
        }
        StepNode::Effect(Effect::GetState(state)) => {
            let mut parts = Parts::new(original, false);
            parts.meta(&state.id, &state.name);
            parts.scalar("breakpoint", state.breakpoint.map(Expr::Bool), false);
            let (namespace, alias) = core();
            parts.finish(namespace, "get-state", alias, Vec::new())
        }
        StepNode::Effect(Effect::Journal(journal)) => {
            let mut parts = Parts::new(original, false);
            parts.meta(&journal.id, &journal.name);
            parts.scalar("breakpoint", journal.breakpoint.map(Expr::Bool), false);
            let (namespace, alias) = core();
            let args = journal
                .bound
                .as_deref()
                .map(|bound| vec![bound.clone()])
                .unwrap_or_default();
            parts.finish(namespace, journal.kind.member(), alias, args)
        }
        StepNode::Effect(Effect::Log(log)) => {
            let mut parts = Parts::new(original, false);
            parts.meta(&log.id, &log.name);
            if !log.context.is_empty() || parts.option("context").is_some() {
                let written = expr_map(parts.option("context"), &log.context);
                parts.put("context", written, false);
            }
            parts.scalar("breakpoint", log.breakpoint.map(Expr::Bool), false);
            let (namespace, alias) = core();
            let level = kept(first, Expr::Keyword(log.level.as_str().to_string()));
            parts.finish(namespace, "log", alias, vec![level, (*log.message).clone()])
        }
        // `fail` is no call: it is written by `write_fail`.
        StepNode::Effect(Effect::Fail(error)) => return write_fail(error, None),
        StepNode::Await(Await::Delay(delay)) => {
            let mut parts = Parts::new(original, false);
            parts.meta(&delay.id, &delay.name);
            parts.scalar("breakpoint", delay.breakpoint.map(Expr::Bool), false);
            let (namespace, alias) = core();
            let args = vec![(*delay.duration_ms).clone()];
            parts.finish(namespace, "delay", alias, args)
        }
        StepNode::Await(Await::WaitForSignal(wait)) => {
            let mut parts = Parts::new(original, true);
            parts.meta(&wait.id, &wait.name);
            parts.expr("timeout-ms", wait.timeout_ms.as_deref(), true);
            parts.expr("message", wait.message.as_deref(), true);
            if !wait.response_schema.is_empty() || parts.written("response-schema").is_some() {
                let written = schema_map(parts.written("response-schema"), &wait.response_schema);
                parts.put("response-schema", written, true);
            }
            if let Some(wait_action) = &wait.action {
                let written = action(parts.written("action"), wait_action);
                parts.put("action", written, true);
            }
            if let Some(clause) = &wait.on_wait {
                let function = Expr::Fn {
                    params: vec![clause.signal_var.clone()],
                    body: clause.body.clone(),
                };
                let written = kept(parts.written("on-wait"), function);
                parts.put("on-wait", written, false);
            }
            if let Some(value) = &wait.on_timeout {
                // As it stood, a value or a function of nothing that gives
                // it; a new one is the function.
                let stands = parts.written("on-timeout").filter(|written| {
                    match written.node.as_function() {
                        Some(([], body)) => body == &**value,
                        Some(_) => false,
                        None => *written == &**value,
                    }
                });
                let written = match stands {
                    Some(written) => written.clone(),
                    None => at(Expr::Fn {
                        params: Vec::new(),
                        body: value.clone(),
                    }),
                };
                parts.put("on-timeout", written, false);
            }
            parts.scalar("breakpoint", wait.breakpoint.map(Expr::Bool), false);
            let (namespace, alias) = core();
            parts.finish(namespace, "wait-for-signal", alias, Vec::new())
        }
        StepNode::Await(Await::WaitForInstances(wait)) => {
            let mut parts = Parts::new(original, false);
            parts.meta(&wait.id, &wait.name);
            let mode = match wait.mode {
                WaitForInstancesMode::All => "all",
                WaitForInstancesMode::Any => "any",
            };
            if wait.mode != WaitForInstancesMode::All || parts.option("mode").is_some() {
                parts.scalar("mode", Some(Expr::Keyword(mode.to_string())), false);
            }
            parts.expr("deadline-ms", wait.deadline_ms.as_deref(), false);
            parts.scalar("breakpoint", wait.breakpoint.map(Expr::Bool), false);
            let (namespace, alias) = core();
            let args = vec![(*wait.instance_ids).clone()];
            parts.finish(namespace, "wait-for-instances", alias, args)
        }
    };
    Expr::Call(call)
}

/// `(fail {...})`, written from the error step it reads as. `original` is
/// what `fail` was called with, when the step was read from a `fail`.
pub fn write_fail(error: &ErrorExpr<Expr>, original: Option<&Spanned<Expr>>) -> Expr {
    let mut wanted: Vec<(String, Spanned<Expr>)> = Vec::new();
    let mut put = |key: &str, value: Spanned<Expr>| wanted.push((key.to_string(), value));
    let text = |key: &str, value: &str| kept(entry(original, key), Expr::Str(value.to_string()));
    if let Some(id) = &error.id {
        put("id", text("id", id));
    }
    if let Some(name) = &error.name {
        put("name", text("name", name));
    }
    if error.category != ErrorCategory::Permanent || entry(original, "category").is_some() {
        let category = match error.category {
            ErrorCategory::Transient => "transient",
            ErrorCategory::Permanent => "permanent",
        };
        put("category", word(entry(original, "category"), category));
    }
    put("code", text("code", &error.code));
    put("message", (*error.message).clone());
    if let Some(severity) = error.severity {
        let severity = match severity {
            ErrorSeverity::Info => "info",
            ErrorSeverity::Warning => "warning",
            ErrorSeverity::Error => "error",
            ErrorSeverity::Critical => "critical",
        };
        put("severity", word(entry(original, "severity"), severity));
    }
    if !error.context.is_empty() || entry(original, "context").is_some() {
        put(
            "context",
            expr_map(entry(original, "context"), &error.context),
        );
    }
    if let Some(breakpoint) = error.breakpoint {
        put(
            "breakpoint",
            kept(entry(original, "breakpoint"), Expr::Bool(breakpoint)),
        );
    }
    Expr::PureCall {
        op: PureOp::Fail,
        args: vec![map_like(original, wanted)],
    }
}

/// `step`, written in place of `original`: the call or the `fail` it was
/// read from.
pub fn write_node(step: &StepNode<Expr>, original: &Expr) -> Expr {
    match (step, original) {
        (
            StepNode::Effect(Effect::Fail(error)),
            Expr::PureCall {
                op: PureOp::Fail,
                args,
            },
        ) => write_fail(error, args.first()),
        (StepNode::Effect(Effect::Fail(error)), _) => write_fail(error, None),
        (step, Expr::Call(call)) => write_step(step, call),
        // A step that is no `fail` is read from a call, and from nothing
        // else: with none to write it as, it is left as it stood.
        (_, other) => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::parse_workflow;
    use super::super::read::step_of_expr;
    use super::*;
    use runtara_lisp::ast::LispWorkflow;
    use runtara_lisp_analysis::format_workflow;

    const HEAD: &str = "(ns demo\n  (:require [runtara.core :as wf]\n            [http :as http]\n            [workflow.pricing :as pricing]))\n\n(defn run [data]\n  ";

    fn workflow(step: &str) -> LispWorkflow {
        let source = format!("{HEAD}{step})");
        parse_workflow(&source).unwrap_or_else(|d| panic!("{d}\n{source}"))
    }

    fn read(workflow: &LispWorkflow) -> StepNode {
        step_of_expr(&workflow.body).unwrap_or_else(|| panic!("no step: {:?}", workflow.body.node))
    }

    /// A step's debug text with where each part is in the source left out:
    /// two steps that say the same have the same one.
    fn said(step: &StepNode) -> String {
        let text = format!("{step:?}");
        let mut out = String::new();
        let mut rest = text.as_str();
        while let Some(start) = rest.find("Span {") {
            out.push_str(&rest[..start]);
            let end = rest[start..].find('}').expect("a span closes");
            rest = &rest[start + end + 1..];
        }
        out.push_str(rest);
        out
    }

    /// Reads the step of `source`, writes it, formats and parses what was
    /// written, and reads that: the two steps say the same, and writing an
    /// unchanged step changes nothing of how the workflow is formatted.
    fn round_trips(step: &str) -> String {
        let original = workflow(step);
        let first = read(&original);
        let mut written = original.clone();
        written.body.node = write_node(&first, &original.body.node);
        let text = format_workflow(&written);
        assert_eq!(text, format_workflow(&original), "{step}");
        let again = parse_workflow(&text).unwrap_or_else(|d| panic!("{d}\n{text}"));
        assert_eq!(said(&read(&again)), said(&first), "{text}");
        text
    }

    /// Writes `step` with nothing of the original to keep: every part in
    /// the one way this module writes a new one. What is written parses and
    /// reads as the same step.
    fn written_anew(step: &str) -> String {
        let original = workflow(step);
        let first = read(&original);
        let bare = match &original.body.node {
            Expr::Call(call) => Expr::Call(EffectCallExpr {
                namespace: call.namespace.clone(),
                member: call.member.clone(),
                invoke_alias: call.invoke_alias.clone(),
                args: Vec::new(),
                id: None,
                name: None,
                options: Vec::new(),
                has_options: false,
            }),
            _ => Expr::Nil,
        };
        let mut written = original.clone();
        written.body.node = write_node(&first, &bare);
        let text = format_workflow(&written);
        let again = parse_workflow(&text).unwrap_or_else(|d| panic!("{d}\n{text}"));
        assert_eq!(said(&read(&again)), said(&first), "{text}");
        text
    }

    const STEPS: &[&str] = &[
        r#"(http/http-request {:url (:url data) :method "GET"}
             {:id "fetch" :name "Fetch" :connection "c-1" :max-retries 2
              :retry-delay-ms 500 :timeout-ms (:limit data) :durable false :breakpoint true})"#,
        "(http/ping)",
        r#"(http/ping {} {:id "ping"})"#,
        r#"(pricing/run {:n 1 :sku (:sku data)} {:id "price" :version 3 :max-retries 0})"#,
        "(pricing/run {:n 1} {:version :latest})",
        r#"(wf/delay 1500 {:id "pause" :breakpoint true})"#,
        "(wf/delay (:ms data))",
        "(wf/now)",
        "(wf/rand)",
        r#"(wf/rand-int 10 {:id "roll"})"#,
        "(wf/random-uuid)",
        r#"(wf/set-state {:stage "done" :n (:n data)} {:id "mark" :name "Mark"})"#,
        r#"(wf/get-state {} {:id "peek"})"#,
        "(wf/get-state)",
        r#"(wf/log :warning (str "careful " (:n data)) {:id "note" :context {:n 1 :b (:b data)}})"#,
        r#"(wf/log :info "plain")"#,
        r#"(wf/wait-for-signal
             {:timeout-ms 86400000
              :response-schema {:decision {:type :string :required true :enum ["approve" "reject"]}
                                :amount {:type :number :min 1 :description "How much"}}
              :action {:key "review" :correlation {:caseId (:caseId data)} :context {:n 1}}}
             {:id "approval"
              :name "Approval"
              :on-wait (fn [request] (http/notify {:id (:signalId request)}))
              :on-timeout (fn [] {:decision "nobody"})
              :breakpoint true})"#,
        r#"(wf/wait-for-signal {:id "approval" :timeout-ms 1000})"#,
        "(wf/wait-for-signal)",
        r#"(wf/wait-for-instances (:ids data) {:id "all" :mode :any :deadline-ms 60000})"#,
        "(wf/wait-for-instances (:ids data))",
        r#"(wf/ai-agent
             {:id "assistant"
              :connection "llm-1"
              :system "You help."
              :user (:question data)
              :model "large"
              :temperature 0.2
              :max-tokens 500
              :max-iterations 4
              :max-retries 1
              :retry-delay-ms 100
              :timeout-ms 60000
              :turn-timeout-ms 5000
              :output-schema {:answer {:type :string :required true}
                              :tags {:type :array :items {:type :string}}}
              :tools {:lookup {:tool-type :agent :agent-id "http" :capability-id "http-request"
                               :description "Look something up" :connection "c-2"
                               :fixed-inputs {:method "GET"} :max-retries 1 :timeout-ms 100}
                      :price {:tool-type :embed-workflow :child-workflow-id "pricing"
                              :child-version 2 :fixed-inputs {:currency "EUR"}}
                      :ask {:tool-type :wait-for-signal :description "Ask a person"
                            :response-schema {:reply {:type :string}}
                            :action {:key "ask" :correlation {:thread (:thread data)}}}}
              :memory {:agent-id "memory" :connection "m-1" :conversation-id (:thread data)
                       :compaction {:max-messages 20 :strategy :sliding-window}}
              :mcp {:docs {:connection "mcp-1"}}
              :durable false}
             {:name "Assistant" :breakpoint true})"#,
        r#"(wf/ai-agent {:system "s" :user "u"})"#,
        r#"(fail {:code "TOO_MANY" :message (str "n=" (:n data)) :category :transient
                 :severity "warning" :context {:n (:n data)} :id "stop" :breakpoint true})"#,
        r#"(fail {:code "NO" :message "no"})"#,
    ];

    #[test]
    fn a_step_written_as_it_was_read_is_the_call_it_was() {
        for step in STEPS {
            round_trips(step);
        }
    }

    #[test]
    fn a_step_written_anew_reads_as_the_same_step() {
        for step in STEPS {
            written_anew(step);
        }
    }

    #[test]
    fn what_is_new_is_written_where_the_language_reads_it() {
        // A wait's limit in its one map; its id and its handlers among its
        // options, the answer when nobody answers as a function.
        let text = written_anew(
            r#"(wf/wait-for-signal {:timeout-ms 5}
                 {:id "approval" :on-timeout {:decision "nobody"}
                  :on-wait (fn [r] (http/notify {:id (:signalId r)}))})"#,
        );
        let step = text.split("(defn run [data]\n").nth(1).unwrap();
        assert_eq!(
            step.split_whitespace().collect::<Vec<_>>().join(" "),
            "(wf/wait-for-signal {:timeout-ms 5} {:id \"approval\" \
             :on-wait (fn [r] (http/notify {:id (:signalId r)})) \
             :on-timeout (fn [] {:decision \"nobody\"})}))"
        );
        // A step that takes no argument has none written; the language
        // writes the empty map its options need before them.
        let text = written_anew(r#"(wf/get-state {} {:id "peek"})"#);
        assert!(text.contains("(wf/get-state {}"), "{text}");
        // A log line whose message is a map keeps an options map, which the
        // language would otherwise take the message for.
        let text = round_trips("(wf/log :info {:n 1} {})");
        let step = text.split("(defn run [data]\n").nth(1).unwrap();
        assert_eq!(
            step.split_whitespace().collect::<Vec<_>>().join(" "),
            "(wf/log :info {:n 1} {}))"
        );
    }

    #[test]
    fn a_changed_step_keeps_what_the_change_left() {
        let original = workflow(
            r#"(http/http-request {:url (:url data) :method "GET"}
                 {:timeout-ms 3000 :id "fetch" :max-retries 2})"#,
        );
        let StepNode::Effect(Effect::Agent(mut agent)) = read(&original) else {
            panic!()
        };
        agent.max_retries = Some(5);
        agent.durable = Some(false);
        agent.timeout_ms = None;
        agent.input.insert("body".to_string(), at(Expr::Int(1)));
        let Expr::Call(call) = &original.body.node else {
            panic!()
        };
        let mut written = original.clone();
        written.body.node = write_step(&StepNode::Effect(Effect::Agent(agent)), call);
        let text = format_workflow(&written);
        // The inputs in the order they were written, the new one last; the
        // options as they stood, without the one removed.
        let step = text.split("(defn run [data]\n").nth(1).unwrap();
        assert_eq!(
            step.split_whitespace().collect::<Vec<_>>().join(" "),
            "(http/http-request {:url (:url data) :method \"GET\" :body 1} \
             {:id \"fetch\" :max-retries 5 :durable false}))"
        );
    }

    #[test]
    fn a_schema_is_written_as_the_literal_that_reads_back() {
        let field = LispSchemaField {
            field_type: runtara_lisp::ast::DataType::Object,
            description: Some("An order".to_string()),
            required: true,
            nullable: Some(false),
            default: Some(serde_json::json!({"n": 1, "tags": ["a"], "odd key": null})),
            example: Some(serde_json::json!(1.5)),
            items: None,
            enum_values: Some(vec![serde_json::json!("a"), serde_json::json!(2)]),
            integration: Some("shop".to_string()),
            properties: Some(BTreeMap::from([(
                "lines".to_string(),
                LispSchemaField {
                    field_type: runtara_lisp::ast::DataType::Array,
                    description: None,
                    required: false,
                    nullable: None,
                    default: None,
                    example: None,
                    items: Some(Box::new(LispSchemaField {
                        field_type: runtara_lisp::ast::DataType::String,
                        description: None,
                        required: false,
                        nullable: None,
                        default: None,
                        example: None,
                        items: None,
                        enum_values: None,
                        integration: None,
                        properties: None,
                        label: None,
                        placeholder: None,
                        order: None,
                        format: None,
                        min: None,
                        max: None,
                        pattern: None,
                        visible_when: None,
                        required_when: None,
                    })),
                    enum_values: None,
                    integration: None,
                    properties: None,
                    label: None,
                    placeholder: None,
                    order: None,
                    format: None,
                    min: None,
                    max: None,
                    pattern: None,
                    visible_when: None,
                    required_when: None,
                },
            )])),
            label: Some("Order".to_string()),
            placeholder: Some("...".to_string()),
            order: Some(3),
            format: Some("json".to_string()),
            min: Some(1.0),
            max: Some(9.5),
            pattern: Some("^a".to_string()),
            visible_when: None,
            required_when: None,
        };
        let fields = BTreeMap::from([("order".to_string(), field)]);
        let written: Expr = schema_fields_literal(&fields);
        let json = written.as_json().unwrap();
        assert_eq!(schema_fields(&json, Span::default()).unwrap(), fields);
    }
}

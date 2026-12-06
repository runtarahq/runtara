// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What a dry run of a workflow has to answer: every effectful form, in
//! source order, keyed as the run reports it, with a ready-to-edit mock
//! skeleton. Static: nothing runs.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use runtara_lisp::ast::{Expr, LetPattern, LispSchemaField, LispWorkflow};

use super::flow_projection::{FlowProjectionOptions, project_flow_graph_with_options};
use super::model::{self, JournalKind, StepNode};
use super::read::step_of_expr;
use crate::agent_meta::{AgentCatalog, FieldTypeInfo, OutputField};
use runtara_lisp::span::{LineIndex, Spanned};
use runtara_lisp_analysis::format::format_expr_in_workflow;

/// One effectful form.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Effect {
    /// The step id the run reports it under. In a child it is
    /// `<child-id>/<id>`, or, for a run compiled to a module,
    /// `<id of the call that runs the child>/<id>`.
    pub key: String,
    /// `agent`, `ai-agent`, `journal`, `signal`, `action`, `delay`, `embed`,
    /// `wait-instances` or `state`.
    pub kind: String,
    pub line: usize,
    pub col: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capability: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_side_effects: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_idempotent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    /// Argument expressions as written.
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub arguments: Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    /// Enclosing Split/While step ids, outermost first.
    pub in_loop: Vec<String>,
    /// The embedded child this effect is in.
    pub in_child: Option<String>,
    /// The author's note on the step, when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// The answer of `dry_run_prepare`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DryRunPlan {
    pub input: Value,
    pub output: Value,
    pub variables: Value,
    pub effects: Vec<Effect>,
    /// Mock key → example answer, to edit and pass to `dry_run`. Journal
    /// effects are answered by `clock` and `seed` instead.
    pub mocks: Map<String, Value>,
}

/// Walk `wf` (parsed from `source`) and its embedded `children`
/// (`child workflow id → (source, parsed)`), keying each effect as the run
/// reports it (`docs/lisp-module.md`): by the Runtara Lisp compiler's id of
/// the step (`runtara_lisp::node_ids::step_ids`). A child's step is under the
/// id of the call that runs the child (`first/page`), once for each such
/// call, and the AI agent is answered a turn at a time, under `<id>.turn`.
pub fn dry_run_prepare(
    source: &str,
    wf: &LispWorkflow,
    catalog: Option<&AgentCatalog>,
    children: &BTreeMap<String, (String, LispWorkflow)>,
) -> DryRunPlan {
    let mut effects = Vec::new();
    collect(source, wf, catalog, None, children, &mut effects, 0);
    let mut mocks = Map::new();
    for effect in &effects {
        if effect.kind == "journal" {
            continue;
        }
        if let Some(example) = example_for(effect) {
            mocks.insert(effect.key.clone(), example);
        }
    }
    DryRunPlan {
        input: schema_json(&wf.inputs),
        output: schema_json(&wf.outputs),
        variables: super::summary::metadata_summary_json(wf)
            .get("variables")
            .cloned()
            .unwrap_or(Value::Null),
        effects,
        mocks,
    }
}

#[allow(clippy::too_many_arguments)]
fn collect(
    source: &str,
    wf: &LispWorkflow,
    catalog: Option<&AgentCatalog>,
    in_child: Option<&str>,
    children: &BTreeMap<String, (String, LispWorkflow)>,
    out: &mut Vec<Effect>,
    depth: usize,
) {
    let view =
        project_flow_graph_with_options(wf, Some(source), None, &FlowProjectionOptions::default());
    let mut ids: HashMap<usize, String> = HashMap::new();
    let mut notes: HashMap<String, String> = HashMap::new();
    for node in &view.nodes {
        if let Some(id) = &node.runtime_step_id
            && node.span.start < node.span.end
        {
            ids.entry(node.span.start).or_insert_with(|| id.clone());
            if let Some(note) = &node.note {
                notes.entry(id.clone()).or_insert_with(|| note.clone());
            }
        }
    }
    let mut walker = Walker {
        wf,
        source,
        lines: LineIndex::new(source),
        ids,
        // The compiler's own ids: a step the canvas draws no node for (one
        // held inside a value) has one.
        step_ids: runtara_lisp::node_ids::step_ids(wf)
            .into_iter()
            .map(|(at, step)| (at, step.id))
            .collect(),
        catalog,
        in_child,
        loops: Vec::new(),
        out: Vec::new(),
        embeds: Vec::new(),
    };
    walker.walk(&wf.body, None);
    for effect in walker.out.iter_mut() {
        effect.note = notes.get(&effect.key).cloned();
    }
    let embeds = std::mem::take(&mut walker.embeds);
    out.extend(walker.out);
    if depth < 8 {
        for (child_id, embed_key, loops) in embeds {
            if let Some((child_source, child_wf)) = children.get(&child_id) {
                let mut nested = Vec::new();
                collect(
                    child_source,
                    child_wf,
                    catalog,
                    Some(&child_id),
                    children,
                    &mut nested,
                    depth + 1,
                );
                for mut effect in nested {
                    // A child's steps are under the call that runs it, however
                    // deep.
                    effect.key = super::inner_step_id(&embed_key, &effect.key);
                    let mut in_loop = loops.clone();
                    in_loop.extend(effect.in_loop);
                    effect.in_loop = in_loop;
                    out.push(effect);
                }
            }
        }
    }
}

struct Walker<'a> {
    wf: &'a LispWorkflow,
    source: &'a str,
    lines: LineIndex<'a>,
    ids: HashMap<usize, String>,
    /// Each step's id by where its form starts and ends.
    step_ids: BTreeMap<(usize, usize), String>,
    catalog: Option<&'a AgentCatalog>,
    in_child: Option<&'a str>,
    loops: Vec<String>,
    out: Vec<Effect>,
    /// The children run: each child's id, the key of the call that runs it,
    /// and the loops the call is in.
    embeds: Vec<(String, String, Vec<String>)>,
}

impl Walker<'_> {
    fn key(&self, expr: &Spanned<Expr>, binding: Option<&str>) -> String {
        if let Some(id) = self.step_ids.get(&(expr.span.start, expr.span.end)) {
            return id.clone();
        }
        if let Some(id) = expr.node.explicit_id() {
            return id.to_string();
        }
        if let Some(id) = self.ids.get(&expr.span.start) {
            return id.clone();
        }
        binding
            .map(str::to_string)
            .unwrap_or_else(|| format!("step@{}", self.lines.line_col(expr.span.start).0))
    }

    fn text(&self, expr: &Spanned<Expr>) -> String {
        if expr.span.start < expr.span.end && expr.span.end <= self.source.len() {
            self.source[expr.span.start..expr.span.end].to_string()
        } else {
            format_expr_in_workflow(self.wf, &expr.node)
        }
    }

    fn push(&mut self, expr: &Spanned<Expr>, binding: Option<&str>, kind: &str) -> usize {
        let (line, col) = self.lines.line_col(expr.span.start);
        self.out.push(Effect {
            key: self.key(expr, binding),
            kind: kind.to_string(),
            line,
            col,
            capability: None,
            has_side_effects: None,
            is_idempotent: None,
            connection: None,
            input_schema: None,
            arguments: Map::new(),
            output_schema: None,
            in_loop: self.loops.clone(),
            in_child: self.in_child.map(str::to_string),
            note: None,
        });
        self.out.len() - 1
    }

    fn walk(&mut self, expr: &Spanned<Expr>, binding: Option<&str>) {
        // A call, or `fail`: the step Runtara makes of it.
        if let Some(node) = step_of_expr(expr) {
            match &node {
                StepNode::Effect(model::Effect::Agent(agent)) => {
                    let at = self.push(expr, binding, "agent");
                    let capability = format!("{}/{}", agent.agent_id, agent.capability_id);
                    let meta = self.catalog.and_then(|c| {
                        c.agent(&agent.agent_id).and_then(|a| {
                            a.capabilities
                                .iter()
                                .find(|cap| cap.id == agent.capability_id)
                                .cloned()
                        })
                    });
                    let arguments: Map<String, Value> = agent
                        .input
                        .iter()
                        .map(|(k, v)| (k.clone(), Value::String(self.text(v))))
                        .collect();
                    let connection = agent.connection.as_ref().map(|c| self.text(c));
                    let effect = &mut self.out[at];
                    effect.capability = Some(capability);
                    effect.arguments = arguments;
                    effect.connection = connection;
                    if let Some(meta) = meta {
                        effect.has_side_effects = Some(meta.has_side_effects);
                        effect.is_idempotent = Some(meta.is_idempotent);
                        effect.input_schema = serde_json::to_value(&meta.inputs).ok();
                        effect.output_schema = serde_json::to_value(&meta.output).ok();
                    }
                    for value in agent.input.values() {
                        self.walk(value, None);
                    }
                }
                StepNode::Effect(model::Effect::AiAgent(ai)) => {
                    let at = self.push(expr, binding, "ai-agent");
                    let mut arguments = Map::new();
                    arguments.insert("system".into(), Value::String(self.text(&ai.system)));
                    arguments.insert("user".into(), Value::String(self.text(&ai.user)));
                    let connection = ai.connection.as_ref().map(|c| self.text(c));
                    let effect = &mut self.out[at];
                    // The agent is a loop of calls, and the one a dry run
                    // answers is a turn of its model.
                    effect.key = super::inner_step_id(&effect.key, "turn");
                    effect.capability = Some("ai-agent".to_string());
                    effect.arguments = arguments;
                    effect.connection = connection;
                    effect.has_side_effects = Some(!ai.tools.is_empty() || !ai.mcp.is_empty());
                    if !ai.output_schema.is_empty() {
                        effect.output_schema = Some(schema_json(&ai.output_schema));
                    }
                }
                StepNode::Effect(model::Effect::EmbedWorkflow(embed)) => {
                    let at = self.push(expr, binding, "embed");
                    let arguments: Map<String, Value> = embed
                        .input
                        .iter()
                        .map(|(k, v)| (k.clone(), Value::String(self.text(v))))
                        .collect();
                    self.out[at].arguments = arguments;
                    self.out[at].capability = Some(format!("workflow.{}", embed.child_workflow_id));
                    let key = self.out[at].key.clone();
                    self.embeds
                        .push((embed.child_workflow_id.clone(), key, self.loops.clone()));
                }
                StepNode::Await(model::Await::Delay(d)) => {
                    let at = self.push(expr, binding, "delay");
                    let ms = self.text(&d.duration_ms);
                    self.out[at]
                        .arguments
                        .insert("ms".into(), Value::String(ms));
                }
                StepNode::Effect(model::Effect::Journal(j)) => {
                    let at = self.push(expr, binding, "journal");
                    self.out[at].capability = Some(
                        match j.kind {
                            JournalKind::Now => "wf/now",
                            JournalKind::Rand => "wf/rand",
                            JournalKind::RandInt => "wf/rand-int",
                            JournalKind::RandomUuid => "wf/random-uuid",
                        }
                        .to_string(),
                    );
                }
                StepNode::Await(model::Await::WaitForSignal(w)) => {
                    let kind = if w.action.is_some() {
                        "action"
                    } else {
                        "signal"
                    };
                    let at = self.push(expr, binding, kind);
                    if !w.response_schema.is_empty() {
                        self.out[at].output_schema = Some(schema_json(&w.response_schema));
                    }
                    if let Some(on_wait) = &w.on_wait {
                        self.walk(&on_wait.body, None);
                    }
                    if let Some(t) = &w.on_timeout {
                        self.walk(t, None);
                    }
                }
                StepNode::Await(model::Await::WaitForInstances(w)) => {
                    self.push(expr, binding, "wait-instances");
                    self.walk(&w.instance_ids, None);
                }
                StepNode::Effect(model::Effect::SetState(s)) => {
                    let at = self.push(expr, binding, "state");
                    self.out[at].capability = Some("wf/set-state".into());
                    for value in s.values.values() {
                        self.walk(value, None);
                    }
                }
                StepNode::Effect(model::Effect::GetState(_)) => {
                    let at = self.push(expr, binding, "state");
                    self.out[at].capability = Some("wf/get-state".into());
                }
                StepNode::Effect(model::Effect::Log(_) | model::Effect::Fail(_)) => {}
            }
            return;
        }
        match &expr.node {
            Expr::Split(split) => {
                let key = self.key(expr, binding);
                self.walk(&split.collection, None);
                self.loops.push(key);
                self.walk(&split.body, None);
                self.loops.pop();
            }
            Expr::Loop(l) => {
                let key = self.key(expr, binding);
                self.loops.push(key);
                for b in &l.bindings {
                    self.walk(&b.value, None);
                }
                self.walk(&l.body, None);
                self.loops.pop();
            }
            Expr::Recur(args) => {
                for a in args {
                    self.walk(a, None);
                }
            }
            Expr::Let { bindings, body } => {
                for b in bindings {
                    let name = match &b.pattern {
                        LetPattern::Ident(name) => Some(name.node.as_str()),
                        _ => None,
                    };
                    self.walk(&b.value, name);
                }
                self.walk(body, None);
            }
            Expr::Parallel { branches } => {
                for branch in branches {
                    self.walk(&branch.value, Some(branch.name.node.as_str()));
                }
            }
            Expr::Try {
                body,
                catch_arms,
                else_branch,
                ..
            } => {
                self.walk(body, None);
                for (cond, arm) in catch_arms {
                    self.walk(cond, None);
                    self.walk(arm, None);
                }
                if let Some(e) = else_branch {
                    self.walk(e, None);
                }
            }
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.walk(cond, None);
                self.walk(then_branch, None);
                if let Some(e) = else_branch {
                    self.walk(e, None);
                }
            }
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                self.walk(scrutinee, None);
                for (_, arm) in arms {
                    self.walk(arm, None);
                }
                if let Some(e) = else_branch {
                    self.walk(e, None);
                }
            }
            Expr::Cond { arms, else_branch } => {
                for (c, arm) in arms {
                    self.walk(c, None);
                    self.walk(arm, None);
                }
                if let Some(e) = else_branch {
                    self.walk(e, None);
                }
            }
            Expr::Do(items) | Expr::Vector(items) | Expr::Set(items) => {
                for item in items {
                    self.walk(item, None);
                }
            }
            Expr::Map(entries) => {
                for (_, value) in entries {
                    self.walk(value, None);
                }
            }
            // A call that is no step of Runtara's: the workflow's check says
            // so, and what it is given may still hold steps.
            Expr::Call(call) => {
                for arg in &call.args {
                    self.walk(arg, None);
                }
                for (_, option) in &call.options {
                    self.walk(option, None);
                }
            }
            Expr::Fn { body, .. } => self.walk(body, None),
            Expr::KeywordLookup {
                target, default, ..
            } => {
                self.walk(target, None);
                if let Some(d) = default {
                    self.walk(d, None);
                }
            }
            Expr::PureCall { args, .. } => {
                for a in args {
                    self.walk(a, None);
                }
            }
            Expr::HelperCall { args, .. } => {
                for a in args {
                    self.walk(a, None);
                }
            }
            Expr::Coll {
                init, collection, ..
            } => {
                if let Some(i) = init {
                    self.walk(i, None);
                }
                self.walk(collection, None);
            }
            Expr::Nil
            | Expr::Bool(_)
            | Expr::Int(_)
            | Expr::BigInt(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Keyword(_)
            | Expr::Path(_) => {}
        }
    }
}

/// A schema map as JSON: `{field: {type, required, ...}}`.
fn schema_json(fields: &BTreeMap<String, LispSchemaField>) -> Value {
    Value::Object(
        fields
            .iter()
            .map(|(name, field)| (name.clone(), field.to_schema_json()))
            .collect(),
    )
}

/// An example answer for one effect.
fn example_for(effect: &Effect) -> Option<Value> {
    match effect.kind.as_str() {
        "agent" => Some(
            effect
                .output_schema
                .as_ref()
                .and_then(|s| serde_json::from_value::<FieldTypeInfo>(s.clone()).ok())
                // A compact output names its nested types; the example
                // writes them out.
                .map(|info| example_from_type(&info.expanded(), 0))
                .unwrap_or_else(|| json!({})),
        ),
        // A turn of the model, for a run compiled to a module: the answer
        // that ends the agent's loop.
        "ai-agent" if effect.key.ends_with("-turn") => Some(json!({
            "action": "complete",
            "response": effect
                .output_schema
                .as_ref()
                .map(example_from_schema_map)
                .unwrap_or_else(|| json!("")),
            "iterations": 1,
            "tool_call_log": [],
        })),
        "ai-agent" | "signal" | "action" => Some(
            effect
                .output_schema
                .as_ref()
                .map(example_from_schema_map)
                .unwrap_or_else(|| json!({})),
        ),
        "embed" => Some(json!({})),
        // What the wait observed: one output per waited-on run, in order
        // (or the step's own shape, `{"finished": [{status, output, error}]}`).
        "wait-instances" => Some(json!([{}])),
        _ => None,
    }
}

fn example_from_type(info: &FieldTypeInfo, depth: usize) -> Value {
    if depth > 6 {
        return Value::Null;
    }
    match info.type_name.as_str() {
        "object" | "Object" => match &info.fields {
            Some(fields) => Value::Object(
                fields
                    .iter()
                    .map(|f| (f.name.clone(), example_from_field(f, depth + 1)))
                    .collect(),
            ),
            None => json!({}),
        },
        _ => scalar_example(&info.type_name, info.items.as_deref(), depth),
    }
}

fn example_from_field(field: &OutputField, depth: usize) -> Value {
    if let Some(example) = &field.example {
        return example.clone();
    }
    match &field.fields {
        Some(fields) if !fields.is_empty() => Value::Object(
            fields
                .iter()
                .map(|f| (f.name.clone(), example_from_field(f, depth + 1)))
                .collect(),
        ),
        _ => scalar_example(&field.type_name, field.items.as_deref(), depth),
    }
}

fn scalar_example(type_name: &str, items: Option<&FieldTypeInfo>, depth: usize) -> Value {
    match type_name.to_ascii_lowercase().as_str() {
        "string" | "file" | "connection" => json!(""),
        "integer" | "int" | "long" => json!(0),
        "number" | "double" | "float" => json!(0.0),
        "boolean" | "bool" => json!(false),
        "array" | "list" => match items {
            Some(item) => json!([example_from_type(item, depth + 1)]),
            None => json!([]),
        },
        "object" | "map" => json!({}),
        _ => Value::Null,
    }
}

fn example_from_schema_map(schema: &Value) -> Value {
    let Some(fields) = schema.as_object() else {
        return json!({});
    };
    Value::Object(
        fields
            .iter()
            .map(|(name, field)| {
                let ty = field
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("string");
                (name.clone(), scalar_example(ty, None, 0))
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_lisp_analysis::parse_workflow;

    const WF: &str = r#"(ns demo.dry
  (:require [runtara.core :as wf]
            [http :as http]))

(def config
  {:name "Dry"
   :durable true
   :inputs {:ids {:type :array :required true}}})

(defn run [data]
  (let [started (wf/now)
        lines ^{:parallelism 2} (map-indexed (fn [idx id] (let [line (http/http-request {:url (str "/lines/" id)} {:id "fetch-line"})]
                    line)) (:ids data))
        pause (wf/delay 10)
        answer (wf/wait-for-signal {:response-schema {:ok {:type :boolean}}})]
    (try (fn [] (http/http-request {:url "/x"} {:id "risky"}))
            (fn [err] {:failed true}))
    {:n (count lines) :at started :ok (:ok answer)}))
"#;

    #[test]
    fn every_effect_is_listed_in_source_order_with_its_loop() {
        let wf = parse_workflow(WF).expect("parses");
        let plan = dry_run_prepare(WF, &wf, None, &BTreeMap::new());
        let kinds: Vec<(&str, &str)> = plan
            .effects
            .iter()
            .map(|e| (e.key.as_str(), e.kind.as_str()))
            .collect();
        assert!(kinds.contains(&("started", "journal")), "{kinds:?}");
        assert!(kinds.contains(&("fetch-line", "agent")), "{kinds:?}");
        assert!(kinds.contains(&("pause", "delay")), "{kinds:?}");
        assert!(kinds.contains(&("answer", "signal")), "{kinds:?}");
        assert!(kinds.contains(&("risky", "agent")), "{kinds:?}");
        let fetch = plan.effects.iter().find(|e| e.key == "fetch-line").unwrap();
        assert_eq!(fetch.in_loop, vec!["lines".to_string()], "{fetch:?}");
        assert_eq!(fetch.capability.as_deref(), Some("http/http-request"));
        assert_eq!(
            fetch.arguments.get("url"),
            Some(&json!("(str \"/lines/\" id)"))
        );
        let lines: Vec<usize> = plan.effects.iter().map(|e| e.line).collect();
        let mut sorted = lines.clone();
        sorted.sort();
        assert_eq!(lines, sorted, "source order");
    }

    /// An agent's compact output (nested types named, defined once) gives
    /// the same example as written out inline.
    #[test]
    fn an_agent_example_writes_out_a_compact_output() {
        let output = json!({
            "type": "object",
            "typeRef": "Order",
            "fields": [
                {"name": "id", "type": "string"},
                {"name": "customer", "type": "object", "typeRef": "Customer"},
                {"name": "lines", "type": "array", "items": {"type": "object", "typeRef": "Line"}}
            ],
            "definitions": {
                "Customer": {"type": "object", "fields": [{"name": "name", "type": "string"}]},
                "Line": {"type": "object", "fields": [{"name": "qty", "type": "integer"}]},
                "Order": {"type": "object", "fields": []}
            }
        });
        let effect = Effect {
            key: "get".into(),
            kind: "agent".into(),
            line: 1,
            col: 1,
            capability: None,
            has_side_effects: None,
            is_idempotent: None,
            connection: None,
            input_schema: None,
            arguments: Map::new(),
            output_schema: Some(output),
            in_loop: vec![],
            in_child: None,
            note: None,
        };
        assert_eq!(
            example_for(&effect),
            Some(json!({"id": "", "customer": {"name": ""}, "lines": [{"qty": 0}]}))
        );
    }

    #[test]
    fn the_mock_skeleton_has_every_answerable_effect_but_journal() {
        let wf = parse_workflow(WF).expect("parses");
        let plan = dry_run_prepare(WF, &wf, None, &BTreeMap::new());
        assert!(plan.mocks.contains_key("fetch-line"));
        assert!(plan.mocks.contains_key("risky"));
        assert_eq!(plan.mocks.get("answer"), Some(&json!({"ok": false})));
        assert!(!plan.mocks.contains_key("started"));
        assert!(!plan.mocks.contains_key("pause"));
    }

    #[test]
    fn a_wait_for_instances_gets_a_mock_skeleton() {
        let src = "(ns demo.w (:require [runtara.core :as wf]))\n(def config {:name \"W\" :durable true})\n(defn run [data]\n  (let [settled (wf/wait-for-instances (:ids data) {:mode :all})]\n    settled))\n";
        let wf = parse_workflow(src).expect("parses");
        let plan = dry_run_prepare(src, &wf, None, &BTreeMap::new());
        assert_eq!(plan.mocks.get("settled"), Some(&json!([{}])), "{plan:?}");
    }

    #[test]
    fn a_child_s_effects_are_keyed_under_the_child() {
        let child = r#"(ns workflow.child
  (:require [runtara.core :as wf] [http :as http]))
(defn run [data]
  (let [got (http/http-request {:url "/c"} {})]
    got))
"#;
        let parent = r#"(ns demo.parent
  (:require [runtara.core :as wf] [workflow.child :as child]))
(defn run [data]
  (let [res (child/run {:x 1})]
    res))
"#;
        let pwf = parse_workflow(parent).expect("parent parses");
        let cwf = parse_workflow(child).expect("child parses");
        let mut children = BTreeMap::new();
        children.insert("child".to_string(), (child.to_string(), cwf));
        let plan = dry_run_prepare(parent, &pwf, None, &children);
        let keys: Vec<&str> = plan.effects.iter().map(|e| e.key.as_str()).collect();
        assert!(keys.contains(&"res"), "{keys:?}");
        // Under the call that runs the child.
        assert!(keys.contains(&"res-got"), "{keys:?}");
        let got = plan.effects.iter().find(|e| e.key == "res-got").unwrap();
        assert_eq!(got.in_child.as_deref(), Some("child"));
    }

    /// A run compiled to a module reports its steps under the Runtara Lisp
    /// compiler's ids, and a dry run of one is answered under them: a child's
    /// step under the call that runs the child, once for each such call, and
    /// a call held inside a value under the id the compiler gives it.
    #[test]
    fn a_run_compiled_to_a_module_is_keyed_by_the_compiler_s_ids() {
        let child = r#"(ns workflow.child
  (:require [runtara.core :as wf] [http :as http]))
(defn run [data]
  (let [got (http/http-request {:url "/c"} {})]
    got))
"#;
        let parent = r#"(ns demo.parent
  (:require [runtara.core :as wf] [workflow.child :as child] [http :as http]))
(defn run [data]
  (let [res (child/run {:x 1})
        again (child/run {:x 2} {:id "second"})
        answer (wf/wait-for-signal {:id "approval" :timeout-ms 1000})
        each ^{:id "lines"} (mapv (fn [id] (http/http-request {:url id})) (:ids data))]
    {:res res :held (http/http-request {:url "/held"})}))
"#;
        let pwf = parse_workflow(parent).expect("parent parses");
        let cwf = parse_workflow(child).expect("child parses");
        let mut children = BTreeMap::new();
        children.insert("child".to_string(), (child.to_string(), cwf));
        let plan = dry_run_prepare(parent, &pwf, None, &children);
        let keys: Vec<&str> = plan.effects.iter().map(|e| e.key.as_str()).collect();
        // Every key is a step of the compiler's, by the compiler's own word.
        let steps: Vec<String> = runtara_lisp::node_ids::step_ids(&pwf)
            .into_values()
            .map(|step| step.id)
            .collect();
        for key in keys.iter().filter(|key| !key.ends_with("-got")) {
            assert!(steps.iter().any(|step| step == key), "{key} of {steps:?}");
        }
        for key in ["res", "res-got", "second", "second-got", "answer"] {
            assert!(keys.contains(&key), "{key} of {keys:?}");
        }
        // The wait is named by its binding: `:id` is a key of its map here.
        assert!(!keys.contains(&"approval"), "{keys:?}");
        let in_loop = plan
            .effects
            .iter()
            .find(|e| e.in_loop == ["lines".to_string()])
            .expect("the call inside the mapping form");
        assert!(steps.contains(&in_loop.key), "{in_loop:?}");
        // The call held inside the map the workflow ends in has an id too.
        let held = plan
            .effects
            .iter()
            .find(|e| e.arguments.get("url") == Some(&json!("\"/held\"")))
            .expect("the call inside the value");
        assert!(steps.contains(&held.key), "{held:?} of {steps:?}");
        assert!(plan.mocks.contains_key(&held.key));
        assert!(plan.mocks.contains_key("second-got"));
    }
}

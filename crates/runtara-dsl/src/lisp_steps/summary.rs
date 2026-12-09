// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What Runtara asks of a workflow without running it: the agents it calls,
//! the workflows it runs as children, the connections it names, whether it
//! takes part in a conversation, and its metadata.
//!
//! All are read from the workflow's steps as Runtara makes them
//! ([`super::kernel`]), so they agree with what is compiled.

use std::collections::{BTreeMap, BTreeSet};

use runtara_lisp::Spanned;
use runtara_lisp::ast::{Expr, LetPattern, LispSchemaField, LispWorkflow, PureOp};
use serde_json::{Map, Value, json};

use super::kernel::{Await, Control, Effect, KExpr, Lit, expand};
use super::model::{LispAiTool, LispChildVersion};
use super::read::read_fail;
use super::settings::{parse_lifetime_secs, read_settings};
use crate::agent_meta::canonical_agent_id;
use crate::{ErrorCategory, ErrorSeverity, TerminalErrorInfo};

/// One child workflow a workflow runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LispEmbedRef {
    pub step_id: String,
    pub child_workflow_id: String,
    pub version_requested: String,
}

/// One use of a connection: by an agent call, the AI agent, or one of its
/// tools or its memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LispConnectionUse {
    pub step_id: String,
    pub agent_id: String,
    pub connection_id: Option<String>,
    pub has_dynamic_connection: bool,
    pub is_ai_agent: bool,
}

/// Call `f` on every node of `e` with where it stands, outermost first, with the name the node's
/// value is bound to when it is a `let` binding's value.
pub fn each_spanned_node<'a>(
    e: &'a Spanned<KExpr>,
    bound_as: Option<&'a str>,
    f: &mut dyn FnMut(&'a Spanned<KExpr>, Option<&'a str>),
) {
    f(e, bound_as);
    let all = |items: &mut dyn Iterator<Item = &'a Spanned<KExpr>>,
               f: &mut dyn FnMut(&'a Spanned<KExpr>, Option<&'a str>)| {
        for item in items {
            each_spanned_node(item, None, f);
        }
    };
    match &e.node {
        KExpr::Lit(_) | KExpr::Ref(_) => {}
        KExpr::Vector(items) | KExpr::Set(items) | KExpr::Recur(items) => all(&mut items.iter(), f),
        KExpr::Map(entries) => all(&mut entries.iter().map(|(_, value)| value), f),
        KExpr::Let { bindings, body } | KExpr::Loop { bindings, body } => {
            for binding in bindings {
                let name = match &binding.pattern {
                    LetPattern::Ident(name) => Some(name.node.as_str()),
                    _ => None,
                };
                each_spanned_node(&binding.value, name, f);
            }
            each_spanned_node(body, None, f);
        }
        KExpr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            each_spanned_node(cond, None, f);
            each_spanned_node(then_branch, None, f);
            if let Some(else_branch) = else_branch {
                each_spanned_node(else_branch, None, f);
            }
        }
        KExpr::Pure { args, .. } => all(&mut args.iter(), f),
        KExpr::Coll {
            f: lambda,
            collection,
            init,
            ..
        } => {
            each_spanned_node(&lambda.body, None, f);
            each_spanned_node(collection, None, f);
            if let Some(init) = init {
                each_spanned_node(init, None, f);
            }
        }
        // A helper's call is its inlined body.
        KExpr::Helper { inlined, .. } => each_spanned_node(inlined, None, f),
        KExpr::Effect(effect) => match effect {
            Effect::Agent(a) => all(&mut a.input.values(), f),
            Effect::EmbedWorkflow(w) => all(&mut w.input.values(), f),
            Effect::SetState(s) => all(&mut s.values.values(), f),
            Effect::Log(l) => all(&mut l.context.values(), f),
            Effect::Fail(err) => all(&mut err.context.values(), f),
            Effect::AiAgent(_) | Effect::GetState(_) | Effect::Journal(_) => {}
        },
        KExpr::Await(Await::WaitForSignal(w)) => {
            if let Some(message) = &w.message {
                each_spanned_node(message, None, f);
            }
            if let Some(on_wait) = &w.on_wait {
                each_spanned_node(&on_wait.body, None, f);
            }
            if let Some(on_timeout) = &w.on_timeout {
                each_spanned_node(on_timeout, None, f);
            }
        }
        KExpr::Await(_) => {}
        KExpr::Control(Control::Split(s)) => {
            each_spanned_node(&s.collection, None, f);
            each_spanned_node(&s.body, None, f);
        }
        KExpr::Control(Control::While(w)) => {
            each_spanned_node(&w.condition, None, f);
            each_spanned_node(&w.body, None, f);
        }
        KExpr::Control(Control::Parallel(branches)) => {
            for branch in branches {
                each_spanned_node(&branch.value, Some(branch.name.node.as_str()), f);
            }
        }
        KExpr::Control(Control::Try { body, handler, .. }) => {
            each_spanned_node(body, bound_as, f);
            each_spanned_node(handler, None, f);
        }
    }
}

/// [`each_spanned_node`], for a reader that does not ask where a node stands.
pub fn each_node<'a>(
    e: &'a Spanned<KExpr>,
    bound_as: Option<&'a str>,
    f: &mut dyn FnMut(&'a KExpr, Option<&'a str>),
) {
    each_spanned_node(e, bound_as, &mut |node, bound_as| f(&node.node, bound_as));
}

fn version_text(version: LispChildVersion) -> String {
    match version {
        LispChildVersion::Latest => "latest".to_string(),
        LispChildVersion::Specific(n) => n.get().to_string(),
    }
}

/// A connection as it is written: its id when it is a string, and whether it
/// is computed when it is neither that nor absent.
fn connection_of(connection: Option<&Spanned<KExpr>>) -> (Option<String>, bool) {
    match connection.map(|c| &c.node) {
        None | Some(KExpr::Lit(Lit::Nil)) => (None, false),
        Some(KExpr::Lit(Lit::Str(id))) if !id.trim().is_empty() => {
            (Some(id.trim().to_string()), false)
        }
        Some(KExpr::Lit(Lit::Str(_))) => (None, false),
        Some(_) => (None, true),
    }
}

/// The canonical id of every agent the workflow calls: its agent calls, and
/// the agents the AI agent has as tools or as its memory. The AI agent's own
/// model calls are not an agent's.
pub fn collect_agent_ids(workflow: &LispWorkflow) -> BTreeSet<String> {
    let mut agents = BTreeSet::new();
    each_node(&expand(&workflow.body), None, &mut |node, _| match node {
        KExpr::Effect(Effect::Agent(a)) => {
            agents.insert(canonical_agent_id(&a.agent_id));
        }
        KExpr::Effect(Effect::AiAgent(ai)) => {
            for tool in ai.tools.values() {
                if let LispAiTool::Agent { agent_id, .. } = tool {
                    agents.insert(canonical_agent_id(agent_id));
                }
            }
            if let Some(memory) = &ai.memory {
                agents.insert(canonical_agent_id(&memory.agent_id));
            }
        }
        _ => {}
    });
    agents
}

/// Every child workflow the workflow runs, as a step or as a tool of the AI
/// agent, in the order they stand.
pub fn collect_embed_steps(workflow: &LispWorkflow) -> Vec<LispEmbedRef> {
    let mut found = Vec::new();
    let mut counter = 0_usize;
    each_node(
        &expand(&workflow.body),
        None,
        &mut |node, bound_as| match node {
            KExpr::Effect(Effect::EmbedWorkflow(embed)) => {
                counter += 1;
                found.push(LispEmbedRef {
                    step_id: embed
                        .id
                        .clone()
                        .or_else(|| bound_as.map(str::to_string))
                        .unwrap_or_else(|| format!("embed_{counter}")),
                    child_workflow_id: embed.child_workflow_id.clone(),
                    version_requested: version_text(embed.child_version),
                });
            }
            KExpr::Effect(Effect::AiAgent(ai)) => {
                let base = ai.id.as_deref().or(bound_as).unwrap_or("ai_agent");
                for (tool_name, tool) in &ai.tools {
                    if let LispAiTool::EmbedWorkflow {
                        child_workflow_id,
                        child_version,
                        ..
                    } = tool
                    {
                        found.push(LispEmbedRef {
                            step_id: format!("{base}__tool_{tool_name}"),
                            child_workflow_id: child_workflow_id.clone(),
                            version_requested: version_text(*child_version),
                        });
                    }
                }
            }
            _ => {}
        },
    );
    found
}

/// Every use of a connection in the workflow.
pub fn collect_static_connections(workflow: &LispWorkflow) -> Vec<LispConnectionUse> {
    let mut found = Vec::new();
    let mut counter = 0_usize;
    each_node(
        &expand(&workflow.body),
        None,
        &mut |node, bound_as| match node {
            KExpr::Effect(Effect::Agent(a)) => {
                counter += 1;
                let (connection_id, has_dynamic_connection) =
                    connection_of(a.connection.as_deref());
                found.push(LispConnectionUse {
                    step_id: a
                        .id
                        .clone()
                        .or_else(|| bound_as.map(str::to_string))
                        .unwrap_or_else(|| format!("agent_{counter}")),
                    agent_id: canonical_agent_id(&a.agent_id),
                    connection_id,
                    has_dynamic_connection,
                    is_ai_agent: false,
                });
            }
            KExpr::Effect(Effect::AiAgent(ai)) => {
                counter += 1;
                let step_id = ai
                    .id
                    .clone()
                    .or_else(|| bound_as.map(str::to_string))
                    .unwrap_or_else(|| format!("ai_agent_{counter}"));
                let (connection_id, has_dynamic_connection) =
                    connection_of(ai.connection.as_deref());
                found.push(LispConnectionUse {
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
                        let (connection_id, has_dynamic_connection) =
                            connection_of(connection.as_deref());
                        found.push(LispConnectionUse {
                            step_id: format!("{step_id}__tool_{tool_name}"),
                            agent_id: canonical_agent_id(agent_id),
                            connection_id,
                            has_dynamic_connection,
                            is_ai_agent: false,
                        });
                    }
                }
                if let Some(memory) = &ai.memory {
                    let (connection_id, has_dynamic_connection) =
                        connection_of(memory.connection.as_deref());
                    found.push(LispConnectionUse {
                        step_id: format!("{step_id}__memory"),
                        agent_id: canonical_agent_id(&memory.agent_id),
                        connection_id,
                        has_dynamic_connection,
                        is_ai_agent: false,
                    });
                }
                for (server_name, server) in &ai.mcp {
                    let (connection_id, has_dynamic_connection) =
                        connection_of(Some(&server.connection));
                    found.push(LispConnectionUse {
                        step_id: format!("{step_id}__mcp_{server_name}"),
                        agent_id: "mcp-client".to_string(),
                        connection_id,
                        has_dynamic_connection,
                        is_ai_agent: false,
                    });
                }
            }
            _ => {}
        },
    );
    found
}

/// Whether the workflow takes part in a conversation: it waits for a signal,
/// or calls the built-in `conversation` agent.
pub fn supports_chat(workflow: &LispWorkflow) -> bool {
    let mut chats = false;
    each_node(&expand(&workflow.body), None, &mut |node, _| match node {
        KExpr::Await(Await::WaitForSignal(_)) => chats = true,
        KExpr::Effect(Effect::Agent(a)) if canonical_agent_id(&a.agent_id) == "conversation" => {
            chats = true;
        }
        _ => {}
    });
    chats
}

/// The workflow's metadata as the API gives it: its name, description,
/// schemas, variables, time limits, durability and label policy, with no
/// steps.
pub fn metadata_summary_json(workflow: &LispWorkflow) -> Value {
    let schema = |fields: &BTreeMap<String, LispSchemaField>| -> Value {
        Value::Object(
            fields
                .iter()
                .map(|(name, field)| (name.clone(), field.to_schema_json()))
                .collect(),
        )
    };
    // A header whose settings cannot be read has none here: the workflow's
    // check says what is wrong with it.
    let settings = read_settings(workflow).unwrap_or_default();
    let mut variables = Map::new();
    for (name, variable) in &workflow.variables {
        let mut entry = Map::new();
        entry.insert(
            "type".to_string(),
            Value::String(variable.var_type.as_str().to_string()),
        );
        entry.insert("value".to_string(), variable.value.clone());
        if let Some(description) = &variable.description {
            entry.insert(
                "description".to_string(),
                Value::String(description.clone()),
            );
        }
        variables.insert(name.clone(), Value::Object(entry));
    }
    let mut out = Map::new();
    out.insert("format".to_string(), Value::String("lisp".to_string()));
    out.insert("name".to_string(), Value::String(workflow.name.clone()));
    if let Some(description) = &workflow.description {
        out.insert(
            "description".to_string(),
            Value::String(description.clone()),
        );
    }
    out.insert("inputSchema".to_string(), schema(&workflow.inputs));
    out.insert("outputSchema".to_string(), schema(&workflow.outputs));
    out.insert("stateSchema".to_string(), schema(&settings.state));
    out.insert("variables".to_string(), Value::Object(variables));
    out.insert("steps".to_string(), json!({}));
    out.insert("executionPlan".to_string(), json!([]));
    if let Some(ms) = settings.execution_timeout_ms {
        out.insert(
            "executionTimeoutSeconds".to_string(),
            Value::from(ms.div_ceil(1000).max(1) as u32),
        );
    }
    if let Some(secs) = settings
        .max_lifetime
        .as_deref()
        .and_then(parse_lifetime_secs)
    {
        out.insert("maxLifetimeSeconds".to_string(), Value::from(secs));
    }
    if let Some(durable) = settings.durable {
        out.insert("durable".to_string(), Value::Bool(durable));
    }
    if let Some(label_concurrency) = &settings.label_concurrency
        && let Ok(value) = serde_json::to_value(label_concurrency)
    {
        out.insert("labelConcurrency".to_string(), value);
    }
    if let Some(label_required) = settings.label_required {
        out.insert("labelRequired".to_string(), Value::Bool(label_required));
    }
    if let Some(keep_latest) = settings.keep_latest_per_label {
        out.insert("keepLatestPerLabel".to_string(), Value::Bool(keep_latest));
    }
    if let Some(carry) = settings.carry_state_forward {
        out.insert("carryStateForward".to_string(), Value::Bool(carry));
    }
    Value::Object(out)
}

/// Every `fail` a run of `workflow` can end in, among its steps and the
/// branches they are in: one inside a mapping form, a loop or a function
/// given to a call (a wait's `:on-wait`) is marked as coming from a subgraph,
/// and one under a `try` that handles every error is none.
pub fn get_terminal_errors(workflow: &LispWorkflow) -> Vec<TerminalErrorInfo> {
    let mut out = Vec::new();
    collect_terminal_errors(&workflow.body, None, false, false, &mut out);
    out
}

fn collect_terminal_errors(
    expr: &Spanned<Expr>,
    binding_name: Option<&str>,
    from_subgraph: bool,
    caught_by_catch_all: bool,
    out: &mut Vec<TerminalErrorInfo>,
) {
    let mut under = |child: &Spanned<Expr>, name: Option<&str>, subgraph: bool, caught: bool| {
        collect_terminal_errors(child, name, subgraph, caught, out);
    };
    match &expr.node {
        Expr::PureCall {
            op: PureOp::Fail,
            args,
        } if args.len() == 1 => {
            if !caught_by_catch_all && let Ok(error) = read_fail(&args[0], expr.span) {
                let message = match &error.message.node {
                    Expr::Str(text) => text.clone(),
                    other => runtara_lisp_analysis::format_expr(other),
                };
                out.push(TerminalErrorInfo {
                    step_id: error
                        .id
                        .as_deref()
                        .or(binding_name)
                        .unwrap_or("error")
                        .to_string(),
                    step_name: error.name.clone(),
                    code: error.code.clone(),
                    message,
                    category: match error.category {
                        ErrorCategory::Transient => "transient".to_string(),
                        ErrorCategory::Permanent => "permanent".to_string(),
                    },
                    severity: match error.severity.unwrap_or_default() {
                        ErrorSeverity::Info => "info".to_string(),
                        ErrorSeverity::Warning => "warning".to_string(),
                        ErrorSeverity::Error => "error".to_string(),
                        ErrorSeverity::Critical => "critical".to_string(),
                    },
                    from_subgraph,
                });
            }
        }
        Expr::Let { bindings, body } => {
            for binding in bindings {
                under(
                    &binding.value,
                    binding.pattern.single_name(),
                    from_subgraph,
                    caught_by_catch_all,
                );
            }
            under(body, binding_name, from_subgraph, caught_by_catch_all);
        }
        Expr::Do(exprs) => {
            for e in exprs {
                under(e, None, from_subgraph, caught_by_catch_all);
            }
        }
        Expr::Parallel { branches } => {
            for branch in branches {
                under(
                    &branch.value,
                    Some(&branch.name.node),
                    from_subgraph,
                    caught_by_catch_all,
                );
            }
        }
        Expr::If {
            then_branch,
            else_branch,
            ..
        } => {
            under(
                then_branch,
                binding_name,
                from_subgraph,
                caught_by_catch_all,
            );
            if let Some(otherwise) = else_branch {
                under(otherwise, binding_name, from_subgraph, caught_by_catch_all);
            }
        }
        Expr::Case {
            arms, else_branch, ..
        } => {
            for (_, arm) in arms {
                under(arm, binding_name, from_subgraph, caught_by_catch_all);
            }
            if let Some(otherwise) = else_branch {
                under(otherwise, binding_name, from_subgraph, caught_by_catch_all);
            }
        }
        Expr::Cond { arms, else_branch } => {
            for (_, arm) in arms {
                under(arm, binding_name, from_subgraph, caught_by_catch_all);
            }
            if let Some(otherwise) = else_branch {
                under(otherwise, binding_name, from_subgraph, caught_by_catch_all);
            }
        }
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            under(
                body,
                None,
                from_subgraph,
                caught_by_catch_all || else_branch.is_some(),
            );
            for (_, handler) in catch_arms {
                under(handler, binding_name, from_subgraph, caught_by_catch_all);
            }
            if let Some(otherwise) = else_branch {
                under(otherwise, binding_name, from_subgraph, caught_by_catch_all);
            }
        }
        Expr::Split(split) => under(&split.body, None, true, caught_by_catch_all),
        // `fail` is a function to the language: a mapping whose function
        // only fails is a pure one.
        Expr::Coll { body, .. } => under(body, None, true, caught_by_catch_all),
        Expr::Loop(looped) => under(&looped.body, None, true, caught_by_catch_all),
        // A function given to a call: a wait's `:on-wait`.
        Expr::Call(call) => {
            for value in call
                .args
                .iter()
                .chain(call.options.iter().map(|(_, value)| value))
            {
                if let Expr::Fn { body, .. } = &value.node {
                    under(body, None, true, caught_by_catch_all);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_lisp::parse_workflow;

    fn workflow(config: &str, body: &str) -> LispWorkflow {
        let source = format!(
            "(ns demo (:require [runtara.core :as wf] [http :as http] [crm :as crm] \
             [conversation :as chat] [workflow.pricing :as pricing]))\n(def config {config})\n\
             (defn run [data]\n  {body})"
        );
        parse_workflow(&source).unwrap_or_else(|d| panic!("{d}\n{source}"))
    }

    #[test]
    fn a_workflow_s_agents_children_and_connections_are_read_from_its_steps() {
        let wf = workflow(
            r#"{:name "x"}"#,
            r#"(let [page (http/http-request {:url "u"} {:connection "c-1"})
                    each (mapv (fn [x] (crm/find {:id x} {:connection (:conn data)})) (:ids data))
                    price (pricing/run {:n 1} {:version 3})
                    answer (wf/ai-agent {:system "s" :user "u" :connection "llm"
                                         :tools {:lookup {:tool-type :agent :agent-id "crm" :capability-id "find" :connection "c-2"}
                                                 :cost {:tool-type :embed-workflow :child-workflow-id "pricing"}}
                                         :memory {:agent-id "memory_store" :conversation-id "t"}})]
                 page)"#,
        );
        assert_eq!(
            collect_agent_ids(&wf).into_iter().collect::<Vec<_>>(),
            ["crm", "http", "memory-store"]
        );
        assert_eq!(
            collect_embed_steps(&wf),
            [
                LispEmbedRef {
                    step_id: "price".into(),
                    child_workflow_id: "pricing".into(),
                    version_requested: "3".into()
                },
                LispEmbedRef {
                    step_id: "answer__tool_cost".into(),
                    child_workflow_id: "pricing".into(),
                    version_requested: "latest".into()
                },
            ]
        );
        let connections = collect_static_connections(&wf);
        let by_step: Vec<(&str, Option<&str>, bool)> = connections
            .iter()
            .map(|c| {
                (
                    c.step_id.as_str(),
                    c.connection_id.as_deref(),
                    c.has_dynamic_connection,
                )
            })
            .collect();
        assert_eq!(by_step[0], ("page", Some("c-1"), false));
        // A connection that is computed is known to be one, and no more.
        assert_eq!((by_step[1].1, by_step[1].2), (None, true));
        assert!(by_step.contains(&("answer", Some("llm"), false)));
        assert!(by_step.contains(&("answer__tool_lookup", Some("c-2"), false)));
        assert!(by_step.contains(&("answer__memory", None, false)));
        assert!(
            connections
                .iter()
                .any(|c| c.is_ai_agent && c.agent_id == "ai-agent")
        );
    }

    #[test]
    fn a_workflow_that_waits_or_talks_takes_part_in_a_conversation() {
        assert!(!supports_chat(&workflow(
            r#"{:name "x"}"#,
            r#"(http/ping)"#
        )));
        assert!(supports_chat(&workflow(
            r#"{:name "x"}"#,
            "(if (:ask data) (wf/wait-for-signal {:timeout-ms 1000}) nil)"
        )));
        assert!(supports_chat(&workflow(
            r#"{:name "x"}"#,
            r#"(mapv (fn [m] (chat/reply {:text m})) (:messages data))"#
        )));
    }

    #[test]
    fn a_workflow_s_metadata_has_its_settings_and_no_steps() {
        let meta = metadata_summary_json(&workflow(
            r#"{:name "Order" :description "Handles one" :durable false :execution-timeout-ms 1500
                :max-lifetime "2h" :label-concurrency :queue :label-required true
                :inputs {:id {:type :string :required true}}
                :state {:stage {:type :string}}
                :variables {:rate {:type :integer :value 2}}}"#,
            "(http/ping)",
        ));
        assert_eq!(meta["format"], "lisp");
        assert_eq!(meta["name"], "Order");
        assert_eq!(meta["description"], "Handles one");
        assert_eq!(meta["inputSchema"]["id"]["required"], true);
        assert_eq!(meta["stateSchema"]["stage"]["type"], "string");
        assert_eq!(meta["variables"]["rate"]["value"], 2);
        assert_eq!(meta["executionTimeoutSeconds"], 2);
        assert_eq!(meta["maxLifetimeSeconds"], 7200);
        assert_eq!(meta["durable"], false);
        assert_eq!(meta["labelRequired"], true);
        assert_eq!(meta["steps"], json!({}));
        assert!(meta.get("keepLatestPerLabel").is_none());
    }

    #[test]
    fn the_errors_a_run_can_end_in_are_its_fails_that_nothing_handles() {
        let workflow = super::super::parse_workflow(
            r#"(ns demo (:require [runtara.core :as wf] [http :as http]))
(defn run [data]
  (let [checked (if (:ok data)
                  (http/ping)
                  (fail {:id "refused" :name "Refused" :code "NOT_OK" :message "not ok"
                         :category :transient :severity :warning}))
        handled (try (fn [] (fail {:code "INNER" :message "inner"}))
                     (fn [err] nil))
        each (mapv (fn [item] (if item item (fail {:code "EMPTY" :message (str "no " item)})))
                   (:items data))
        answer (wf/wait-for-signal {:timeout-ms 5}
                 {:on-wait (fn [request] (fail {:code "NO_NOTIFY" :message "cannot notify"}))})]
    checked))"#,
        )
        .unwrap();
        let errors = get_terminal_errors(&workflow);
        let seen: Vec<(&str, &str, bool)> = errors
            .iter()
            .map(|e| (e.step_id.as_str(), e.code.as_str(), e.from_subgraph))
            .collect();
        assert_eq!(
            seen,
            [
                ("refused", "NOT_OK", false),
                ("error", "EMPTY", true),
                ("error", "NO_NOTIFY", true),
            ]
        );
        assert_eq!(errors[0].step_name.as_deref(), Some("Refused"));
        assert_eq!(
            (errors[0].category.as_str(), errors[0].severity.as_str()),
            ("transient", "warning")
        );
        assert_eq!(errors[1].message, "(str \"no \" item)");
    }
}

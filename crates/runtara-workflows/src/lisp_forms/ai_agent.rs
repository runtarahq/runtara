// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The AI agent, `(wf/ai-agent {:system .. :user .. :tools {..} ..})`, as a
//! form: a model asked in turns, each of which answers or asks for tools,
//! until it answers or its turns run out.
//!
//! Nothing here is the host's. A turn is a call of the `ai-tools` agent's
//! `chat-turn`, which keeps the conversation: it is given the conversation so
//! far and what the tools answered, and gives the conversation back with the
//! model's answer or the tools it asks for. A tool is the call it names: a
//! capability of an agent, a child workflow run in place, a wait for a
//! signal, a tool of an MCP server. Memory is the memory agent's
//! `load-memory` and `save-memory`.
//!
//! The loop around them is a workflow in Runtara Lisp, written here for the
//! call ([`Template`]) and lowered like a child workflow run in place: the
//! compiler compiles it as it compiles any loop. Every turn is a pass of that
//! loop and every tool call an item of a mapping form, so each has its own
//! place in the run's record, and a relaunch asks the model nothing it has
//! already answered.
//!
//! What the call was written with is read by `runtara_dsl::lisp_steps`, as
//! for the manifest lowering, so both read the same options the same way.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use runtara_dsl::agent_meta::canonical_agent_id;
use runtara_dsl::lisp_steps::model::{
    AiAgentExpr, Effect, LispAiTool, LispChildVersion, LispCompactionStrategy,
    LispWaitForSignalAction, StepNode,
};
use runtara_dsl::lisp_steps::read::{StepExpr, read_step};
use runtara_lisp::ast::EffectCallExpr;
use runtara_lisp::{Span, Spanned, parse_workflow};
use runtara_lisp_forms::{
    Arg, FormCall, GBinding, GExpr, GPattern, LowerError, Step, lower_workflow_with,
};
use serde_json::{Value, json};

use super::{RuntaraForms, WORKFLOW_NAMESPACE_PREFIX, lit};
use crate::direct_wasm::lisp_lower::{
    build_agent_tool_def, lisp_schema_to_json_schema, serialize_schema_map,
};
use crate::lisp_module::CORE_NAMESPACE;

/// The agent that asks a model, and its capabilities the form calls.
const MODEL_AGENT: &str = "ai-tools";
const TURN: &str = "chat-turn";
const SUMMARIZE: &str = "summarize-memory";
/// The agent that reaches an MCP server, and its capabilities.
const MCP_AGENT: &str = "mcp";
const MCP_SEARCH: &str = "mcp-tool-search";
const MCP_INVOKE: &str = "mcp-tool-invoke";
/// What a memory agent is called to load and save a conversation.
const MEMORY_LOAD: &str = "load-memory";
const MEMORY_SAVE: &str = "save-memory";

/// How many turns a model has when the call does not say.
pub const DEFAULT_MAX_ITERATIONS: u32 = 10;
/// How many messages a conversation keeps when its memory does not say.
pub const DEFAULT_MAX_MESSAGES: u32 = 50;
/// How long after a turn's own time limit the host gives up on the call.
const TURN_TIMEOUT_GRACE_MS: u64 = 5_000;

/// The local the form's values are bound to, which its loop reads.
const VALUES: &str = "__ai_agent";

/// An argument of the call as it was written, and as it was lowered: the
/// literal parts `runtara_dsl::lisp_steps` reads a step from, each with the
/// expression the compiler made of it.
#[derive(Debug, Clone)]
pub(super) struct Written {
    expr: GExpr,
    /// The entries, when it is a map literal.
    entries: Option<Vec<(String, Spanned<Written>)>>,
    /// The items, when it is a vector literal.
    items: Option<Vec<Spanned<Written>>>,
}

impl Written {
    fn of(expr: &GExpr, at: Span) -> Spanned<Self> {
        let entries = match expr {
            GExpr::Entries { entries } => entries
                .iter()
                .map(|(key, value)| {
                    let key = match key {
                        GExpr::Kw { name } => name.clone(),
                        GExpr::Lit {
                            value: Value::String(text),
                        } => text.clone(),
                        _ => return None,
                    };
                    Some((key, Self::of(value, at)))
                })
                .collect::<Option<Vec<_>>>(),
            _ => None,
        };
        let items = match expr {
            GExpr::Vector { items } => Some(items.iter().map(|item| Self::of(item, at)).collect()),
            _ => None,
        };
        Spanned::new(
            Self {
                expr: expr.clone(),
                entries,
                items,
            },
            at,
        )
    }
}

impl StepExpr for Written {
    fn as_int(&self) -> Option<i64> {
        match &self.expr {
            GExpr::Lit { value } => value.as_i64(),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match &self.expr {
            GExpr::Lit { value } => value.as_bool(),
            _ => None,
        }
    }

    fn as_string(&self) -> Option<&str> {
        match &self.expr {
            GExpr::Lit { value } => value.as_str(),
            _ => None,
        }
    }

    fn as_keyword(&self) -> Option<&str> {
        match &self.expr {
            GExpr::Kw { name } => Some(name),
            _ => None,
        }
    }

    fn as_map(&self) -> Option<Vec<(&str, &Spanned<Self>)>> {
        self.entries.as_ref().map(|entries| {
            entries
                .iter()
                .map(|(key, value)| (key.as_str(), value))
                .collect()
        })
    }

    fn as_vector(&self) -> Option<&[Spanned<Self>]> {
        self.items.as_deref()
    }

    fn as_function(&self) -> Option<(&[Spanned<String>], &Spanned<Self>)> {
        None
    }

    fn as_json(&self) -> Option<Value> {
        match &self.expr {
            GExpr::Lit { value } => Some(value.clone()),
            GExpr::Kw { name } => Some(Value::String(name.clone())),
            _ => {
                if let Some(entries) = &self.entries {
                    let mut object = serde_json::Map::new();
                    for (key, value) in entries {
                        object.insert(key.clone(), value.node.as_json()?);
                    }
                    return Some(Value::Object(object));
                }
                self.items
                    .as_ref()?
                    .iter()
                    .map(|item| item.node.as_json())
                    .collect::<Option<Vec<_>>>()
                    .map(Value::Array)
            }
        }
    }
}

/// Whether `name` can be written into the loop's source as the name it is:
/// an agent's id, a capability's, a workflow's.
fn plain(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// A map with the keys given, in the order given.
fn entries(of: Vec<(String, GExpr)>) -> GExpr {
    GExpr::Entries {
        entries: of
            .into_iter()
            .map(|(key, value)| (GExpr::string(&key), value))
            .collect(),
    }
}

fn expr_of(written: &Spanned<Written>) -> GExpr {
    written.node.expr.clone()
}

/// A map of expressions as written, as the map it is.
fn map_of(values: &BTreeMap<String, Spanned<Written>>) -> GExpr {
    entries(
        values
            .iter()
            .map(|(key, value)| (key.clone(), expr_of(value)))
            .collect(),
    )
}

/// What a wait used as a tool is called with: what a wait is written with.
fn wait_input(
    timeout_ms: Option<&Spanned<Written>>,
    response_schema: &BTreeMap<String, runtara_lisp::ast::LispSchemaField>,
    action: Option<&LispWaitForSignalAction<Written>>,
) -> GExpr {
    let mut input = Vec::new();
    if let Some(timeout) = timeout_ms {
        input.push(("timeout-ms".to_string(), expr_of(timeout)));
    }
    if !response_schema.is_empty() {
        input.push((
            "response-schema".to_string(),
            lit(serialize_schema_map(response_schema)),
        ));
    }
    if let Some(action) = action {
        let mut of = Vec::new();
        if let Some(key) = &action.key {
            of.push(("key".to_string(), GExpr::string(key)));
        }
        if !action.correlation.is_empty() {
            of.push(("correlation".to_string(), map_of(&action.correlation)));
        }
        if !action.context.is_empty() {
            of.push(("context".to_string(), map_of(&action.context)));
        }
        input.push(("action".to_string(), entries(of)));
    }
    entries(input)
}

/// The two tools a model is offered for an MCP server: one that finds the
/// server's tools, one that calls a tool it found.
fn mcp_tool_defs(toolset: &str) -> [Value; 2] {
    [
        json!({
            "name": format!("{toolset}_search"),
            "description": format!(
                "Search the `{toolset}` MCP toolset for tools matching a free-text query. \
                 Use this before `{toolset}_invoke` to discover tool names and argument shapes."
            ),
            "parameters": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Free-text description of what you need." },
                    "limit": { "type": "integer", "description": "Maximum number of tools to return (default 5, max 20)." }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": format!("{toolset}_invoke"),
            "description": format!(
                "Invoke a specific tool from the `{toolset}` MCP toolset. The `tool_name` must be \
                 one returned by `{toolset}_search`; `args` must match its input schema."
            ),
            "parameters": {
                "type": "object",
                "properties": {
                    "tool_name": { "type": "string", "description": "Exact tool name from the search result." },
                    "args": { "type": "object", "description": "Tool arguments matching the tool's input schema." }
                },
                "required": ["tool_name", "args"]
            }
        }),
    ]
}

/// What a model is told of the MCP servers it may use, after its own
/// instructions.
fn mcp_prompt_addition<'a>(toolsets: impl Iterator<Item = &'a String>) -> String {
    let names = toolsets
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "\n\nExternal toolsets are available: {names}. To use one, first call \
         `<toolset>_search` with a description of what you need to find available \
         tools, then call `<toolset>_invoke` with the exact tool name and args \
         from the search result. Do not guess tool names. The search matches the \
         toolset's tools by their names and descriptions (an action, such as \
         \"list agents\"), not the data they return: to find data, search for \
         the tool that lists or reads it, then invoke that tool."
    )
}

/// The loop of one AI agent, as a workflow in Runtara Lisp, with what it
/// reads: the call's own values, which the workflow finds in its input.
///
/// Only names are written into the source: an alias for each namespace, a
/// capability's id, a step's id. Every value of the call, a tool's name
/// included, is in `values`, so nothing of the author's is ever source.
struct Template {
    /// The namespaces the loop calls into, each with its alias.
    requires: Vec<(String, String)>,
    /// The call's values, by the key the loop reads each under.
    values: Vec<(String, GExpr)>,
    /// One arm of the tool dispatch for each tool: its test and its call.
    arms: String,
    /// The id each step of the loop has in the workflow, by its id here.
    steps: HashMap<String, String>,
    /// The tools a model is offered, in the order it is offered them.
    tools: Vec<Value>,
}

impl Template {
    fn alias(&mut self, namespace: &str) -> String {
        if let Some((_, alias)) = self.requires.iter().find(|(name, _)| name == namespace) {
            return alias.clone();
        }
        let alias = format!("n{}", self.requires.len());
        self.requires.push((namespace.to_string(), alias.clone()));
        alias
    }

    /// Offer a model the tool `definition`, as the step `step` of the loop.
    /// `call` is what calling it is, given the model's arguments as `args`
    /// and the tool's own values as `tool`.
    fn tool(&mut self, definition: Value, step: &str, values: Vec<(String, GExpr)>, call: &str) {
        let key = format!("t{}", self.tools.len());
        let name = definition["name"].as_str().unwrap_or_default().to_string();
        self.steps.insert(step.to_string(), format!("tool.{name}"));
        let mut of = vec![("name".to_string(), GExpr::string(&name))];
        of.extend(values);
        self.values.push((key.clone(), entries(of)));
        self.tools.push(definition);
        // What a tool fails with is what the model is answered: it goes on.
        let _ = write!(
            self.arms,
            "\n(= name (:name (:{key} data)))\n(let [tool (:{key} data)] (try (fn [] {call}) (fn [failure] failure)))"
        );
    }
}

/// The options of a call in the loop: its step, and those the form gives it.
fn options(step: &str, more: &[(&str, String)]) -> String {
    let mut text = format!("{{:id \"{step}\"");
    for (key, value) in more {
        let _ = write!(text, " :{key} {value}");
    }
    text.push('}');
    text
}

impl RuntaraForms<'_> {
    /// `(wf/ai-agent {..})`.
    ///
    /// ```text
    /// step
    ///   let values = what the call was written with
    ///   [deadline, when the call has a time limit]
    ///     conversation = memory's, loaded            (with memory)
    ///     loop while the model asks for tools and has turns left
    ///       turn = the model, given the conversation and the tools' answers
    ///       for each tool it asks for: the tool's call, or its failure
    ///     memory, saved: the conversation, kept short (with memory)
    ///     {response, iterations, toolCalls}
    /// ```
    pub(super) fn ai_agent(&self, call: &FormCall<'_>) -> Result<GExpr, LowerError> {
        let refused = |what: String| LowerError::Arguments {
            effect: call.effect.clone(),
            what,
            at: call.at,
        };
        let agent = self.read_ai_agent(call)?;
        for (option, set, unsupported) in [
            ("durable", agent.durable, false),
            ("breakpoint", agent.breakpoint, true),
        ] {
            if set == Some(unsupported) {
                return Err(refused(format!(
                    "is given `:{option} {unsupported}`, which a workflow compiled to a module does not have yet"
                )));
            }
        }
        // The id an agent is declared under, which its effects are named by.
        let agent_named = |id: &str| self.catalog.agent(id).map(|agent| agent.id.clone());
        let capability = |agent: &str, capability: &str, what: &str| {
            let namespace = agent_named(agent)
                .filter(|namespace| self.effects.get(namespace, capability).is_some())
                .filter(|namespace| plain(namespace) && plain(capability))
                .ok_or_else(|| {
                    refused(format!(
                        "{what} is `{}/{capability}`, which no agent has",
                        canonical_agent_id(agent)
                    ))
                })?;
            Ok::<_, LowerError>(namespace)
        };

        let mut template = Template {
            requires: vec![(CORE_NAMESPACE.to_string(), "wf".to_string())],
            values: Vec::new(),
            arms: String::new(),
            steps: HashMap::from([
                ("turn".to_string(), "turn".to_string()),
                ("memory_load".to_string(), "memory_load".to_string()),
                ("memory_compact".to_string(), "memory.compact".to_string()),
                ("memory_save".to_string(), "memory_save".to_string()),
            ]),
            tools: Vec::new(),
        };
        let model = template.alias(&capability(MODEL_AGENT, TURN, "a model's turn")?);

        for (index, (name, tool)) in agent.tools.iter().enumerate() {
            let step = format!("tool{index}");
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
                    let namespace =
                        capability(agent_id, capability_id, &format!("the tool `{name}`"))?;
                    let definition = build_agent_tool_def(
                        name,
                        description.as_deref(),
                        Some(self.catalog),
                        &namespace,
                        capability_id,
                        fixed_inputs.keys().cloned().collect(),
                    );
                    let mut values = vec![("fixed".to_string(), map_of(fixed_inputs))];
                    let mut more = Vec::new();
                    if let Some(connection) = connection {
                        values.push(("connection".to_string(), expr_of(connection)));
                        more.push(("connection", "(:connection tool)".to_string()));
                    }
                    if let Some(timeout) = timeout_ms {
                        values.push(("timeout".to_string(), expr_of(timeout)));
                        more.push(("timeout-ms", "(:timeout tool)".to_string()));
                    }
                    if let Some(retries) = max_retries {
                        more.push(("max-retries", retries.to_string()));
                    }
                    if let Some(delay) = retry_delay_ms {
                        more.push(("retry-delay-ms", delay.to_string()));
                    }
                    let alias = template.alias(&namespace);
                    template.tool(
                        definition,
                        &step,
                        values,
                        &format!(
                            "({alias}/{capability_id} (merge args (:fixed tool)) {})",
                            options(&step, &more)
                        ),
                    );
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
                    let unsupported = [
                        (
                            "child-version",
                            !matches!(child_version, LispChildVersion::Latest),
                        ),
                        ("max-retries", max_retries.is_some()),
                        ("retry-delay-ms", retry_delay_ms.is_some()),
                        ("timeout-ms", timeout_ms.is_some()),
                    ];
                    if let Some((option, _)) = unsupported.iter().find(|(_, given)| *given) {
                        return Err(refused(format!(
                            "gives the tool `{name}`, a child workflow, `:{option}`, which a \
                             child workflow run in place does not have yet"
                        )));
                    }
                    if !plain(child_workflow_id) {
                        return Err(refused(format!(
                            "gives the tool `{name}` the workflow `{child_workflow_id}`, which \
                             is not a workflow's id"
                        )));
                    }
                    let source = self.children.get(child_workflow_id).ok_or_else(|| {
                        refused(format!(
                            "gives the tool `{name}` the workflow `{child_workflow_id}`, whose \
                             source was not given"
                        ))
                    })?;
                    let child = parse_workflow(source).map_err(|diagnostic| {
                        refused(format!(
                            "gives the tool `{name}` the workflow `{child_workflow_id}`, which \
                             does not parse: {diagnostic}"
                        ))
                    })?;
                    // A model is asked for the child's inputs, less those fixed.
                    let mut asked = child.inputs.clone();
                    for key in fixed_inputs.keys() {
                        asked.remove(key);
                    }
                    let definition = json!({
                        "name": name,
                        "description": description
                            .as_deref()
                            .or(child.description.as_deref())
                            .unwrap_or(&child.name),
                        "parameters": lisp_schema_to_json_schema(&asked),
                    });
                    let alias =
                        template.alias(&format!("{WORKFLOW_NAMESPACE_PREFIX}{child_workflow_id}"));
                    template.tool(
                        definition,
                        &step,
                        vec![("fixed".to_string(), map_of(fixed_inputs))],
                        &format!(
                            "({alias}/run (merge args (:fixed tool)) {})",
                            options(&step, &[])
                        ),
                    );
                }
                LispAiTool::WaitForSignal {
                    description,
                    timeout_ms,
                    response_schema,
                    action,
                } => {
                    let definition = json!({
                        "name": name,
                        "description": description.as_deref().unwrap_or("Wait for external input"),
                        "parameters": { "type": "object", "properties": {} },
                    });
                    template.tool(
                        definition,
                        &step,
                        vec![(
                            "wait".to_string(),
                            wait_input(timeout_ms.as_deref(), response_schema, action.as_ref()),
                        )],
                        &format!(
                            "{{:status \"received\" :human_response (wf/wait-for-signal (:wait tool) {})}}",
                            options(&step, &[])
                        ),
                    );
                }
            }
        }

        // An MCP server is two tools, after the call's own.
        for (index, (toolset, server)) in agent.mcp.iter().enumerate() {
            let namespace = capability(
                MCP_AGENT,
                MCP_SEARCH,
                &format!("the MCP server `{toolset}`"),
            )?;
            capability(
                MCP_AGENT,
                MCP_INVOKE,
                &format!("the MCP server `{toolset}`"),
            )?;
            let alias = template.alias(&namespace);
            let [search, invoke] = mcp_tool_defs(toolset);
            for (definition, capability_id, step) in [
                (search, MCP_SEARCH, format!("mcp{index}search")),
                (invoke, MCP_INVOKE, format!("mcp{index}invoke")),
            ] {
                let name = definition["name"].as_str().unwrap_or_default();
                if template.tools.iter().any(|tool| tool["name"] == name) {
                    return Err(refused(format!(
                        "has two tools named `{name}`: one of its own, and one of the MCP \
                         server `{toolset}`"
                    )));
                }
                template.tool(
                    definition,
                    &step,
                    vec![("connection".to_string(), expr_of(&server.connection))],
                    &format!(
                        "({alias}/{capability_id} args {})",
                        options(&step, &[("connection", "(:connection tool)".to_string())])
                    ),
                );
            }
        }

        // What every turn is asked with, beside the conversation.
        let mut base = vec![
            ("system_prompt".to_string(), expr_of(&agent.system)),
            ("user_prompt".to_string(), expr_of(&agent.user)),
        ];
        for (key, value) in [
            ("model", &agent.model),
            ("temperature", &agent.temperature),
            ("max_tokens", &agent.max_tokens),
        ] {
            if let Some(value) = value {
                base.push((key.to_string(), expr_of(value)));
            }
        }
        if !agent.output_schema.is_empty() {
            base.push((
                "output_schema".to_string(),
                lit(lisp_schema_to_json_schema(&agent.output_schema)),
            ));
        } else {
            // A step whose name does not begin with `_`, and that asks for no
            // shape of answer, says its answer to the run's conversation as
            // it is written.
            let named = agent
                .name
                .as_deref()
                .or(call.step.name.as_deref())
                .filter(|name| !name.trim().is_empty())
                .or(agent.id.as_deref())
                .unwrap_or(&call.step.id);
            if !named.trim_start().starts_with('_') {
                base.push(("stream".to_string(), lit(serde_json::Value::Bool(true))));
            }
        }
        let mut turn_options = vec![
            ("max-retries", agent.max_retries.unwrap_or(0).to_string()),
            (
                "retry-delay-ms",
                agent.retry_delay_ms.unwrap_or(1_000).to_string(),
            ),
        ];
        if let Some(timeout) = agent.turn_timeout_ms {
            // The agent ends a turn that takes longer; the host waits a
            // little more for it to say so.
            base.push(("timeout_ms".to_string(), lit(json!(timeout))));
            turn_options.push((
                "timeout-ms",
                timeout.saturating_add(TURN_TIMEOUT_GRACE_MS).to_string(),
            ));
        }
        if !template.tools.is_empty() {
            base.push((
                "tools".to_string(),
                lit(Value::Array(template.tools.clone())),
            ));
        }
        if !agent.mcp.is_empty() {
            base.push((
                "system_prompt_suffix".to_string(),
                GExpr::string(&mcp_prompt_addition(agent.mcp.keys())),
            ));
        }
        template.values.push(("base".to_string(), entries(base)));
        template.values.push((
            "max_iterations".to_string(),
            lit(json!(
                agent
                    .max_iterations
                    .map_or(DEFAULT_MAX_ITERATIONS, |limit| limit.get())
            )),
        ));
        let mut model_options = Vec::new();
        if let Some(connection) = &agent.connection {
            template
                .values
                .push(("connection".to_string(), expr_of(connection)));
            model_options.push(("connection", "(:connection data)".to_string()));
        }
        turn_options.extend(model_options.iter().cloned());

        // The conversation a turn starts from, and what is done with the one
        // it ends with.
        let mut before = String::new();
        let mut after = String::new();
        let mut history = "[]".to_string();
        if let Some(memory) = &agent.memory {
            let namespace = capability(&memory.agent_id, MEMORY_LOAD, "the memory")?;
            capability(&memory.agent_id, MEMORY_SAVE, "the memory")?;
            let alias = template.alias(&namespace);
            template
                .values
                .push(("conversation".to_string(), expr_of(&memory.conversation_id)));
            let mut memory_options = Vec::new();
            if let Some(connection) = &memory.connection {
                template
                    .values
                    .push(("memory_connection".to_string(), expr_of(connection)));
                memory_options.push(("connection", "(:memory_connection data)".to_string()));
            }
            let _ = writeln!(
                before,
                "loaded ({alias}/{MEMORY_LOAD} {{:conversation_id (:conversation data)}} {})",
                options("memory_load", &memory_options)
            );
            history = "(or (:messages loaded) [])".to_string();
            // A conversation is kept short before it is saved: its oldest
            // messages dropped, or made one message by a model.
            let compaction = memory.compaction.as_ref();
            let max = compaction
                .and_then(|compaction| compaction.max_messages)
                .map_or(DEFAULT_MAX_MESSAGES, |max| max.get());
            let kept = match compaction.and_then(|compaction| compaction.strategy) {
                Some(LispCompactionStrategy::Summarize) => {
                    capability(MODEL_AGENT, SUMMARIZE, "a conversation's summary")?;
                    format!(
                        "(:chat_history (:state ({model}/{SUMMARIZE} {{:model (:model (:base data)) :max_messages {max} :state final}} {})))",
                        options("memory_compact", &model_options)
                    )
                }
                Some(LispCompactionStrategy::SlidingWindow) | None => format!(
                    "(let [said (:chat_history final)] (if (> (count said) {max}) (drop (- (count said) {max}) said) said))"
                ),
            };
            let _ = writeln!(
                after,
                "kept {kept}\n_ ({alias}/{MEMORY_SAVE} {{:conversation_id (:conversation data) :messages kept}} {})",
                options("memory_save", &memory_options)
            );
        }

        let mut source = String::from("(ns runtara.ai-agent (:require");
        for (namespace, alias) in &template.requires {
            let _ = write!(source, " [{namespace} :as {alias}]");
        }
        let dispatch = if template.arms.is_empty() {
            // A tool the model was never offered answers nothing.
            "[]".to_string()
        } else {
            format!("(cond {}\n:else [])", template.arms)
        };
        let _ = write!(
            source,
            r#"))
(def config {{:name "ai-agent"}})
(defn run [data]
  (let [{before}start {{:chat_history {history} :iterations 0 :tool_call_log [] :pending []}}
        final (loop [state start turns 0]
                (let [turn ({model}/{TURN}
                             (merge (:base data)
                                    {{:chat_history (:chat_history state)
                                     :iterations (:iterations state)
                                     :tool_call_log (:tool_call_log state)
                                     :pending_tool_results (:pending state)}})
                             {turn_options})]
                  (if (= (:action turn) "complete")
                    turn
                    (let [results (mapv (fn [asked]
                                          (let [name (:name asked)
                                                given (:arguments asked)
                                                args (if (map? given) given {{}})]
                                            {{:tool_call_id (:tool_call_id asked)
                                             :content {dispatch}}}))
                                        (:tool_calls turn))
                          answered (assoc turn :pending results)]
                      (if (< (+ turns 1) (:max_iterations data))
                        (recur answered (+ turns 1))
                        answered)))))
        {after}]
    {{:response (:response final)
     :iterations (:iterations final)
     :toolCalls (:tool_call_log final)}}))
"#,
            turn_options = options("turn", &turn_options),
        );

        let workflow = parse_workflow(&source).map_err(|diagnostic| {
            refused(format!(
                "names something its loop cannot be written with: {diagnostic}"
            ))
        })?;
        let mut body = lower_workflow_with(&workflow, self.effects, self)?;
        let step = Step {
            id: agent.id.clone().unwrap_or_else(|| call.step.id.clone()),
            kind: "AiAgent".to_string(),
            name: agent.name.clone().or_else(|| call.step.name.clone()),
        };
        // The loop and the mapping form are how the agent works, not steps
        // of the workflow: only their calls are. What a child workflow
        // brought has the tool's id before its own, and is left as it is.
        body.walk_mut(&mut |expr| {
            if let GExpr::Group {
                step: Some(step),
                handler: None,
                body: inner,
            } = expr
                && matches!(step.kind.as_str(), "Loop" | "Each")
                && !step.id.contains('/')
            {
                *expr = std::mem::replace(inner.as_mut(), lit(Value::Null));
            }
        });
        // The loop's steps are the agent's: `<agent>.turn`, `<agent>.tool.<name>`.
        // What a child workflow brought keeps its own id after the tool's.
        let prefix = step.id.clone();
        let steps = &template.steps;
        body.rename_steps(&|id| {
            let (own, brought) = match id.split_once('/') {
                Some((own, brought)) => (own, Some(brought)),
                None => (id, None),
            };
            let own = steps.get(own).map_or(own, String::as_str);
            match brought {
                Some(brought) => format!("{prefix}.{own}/{brought}"),
                None => format!("{prefix}.{own}"),
            }
        });
        body.replace_refs(&|path| {
            (path == "data").then(|| GExpr::Local {
                name: VALUES.to_string(),
            })
        });
        if let Some(timeout) = &agent.timeout_ms {
            body = GExpr::Deadline {
                millis: Box::new(expr_of(timeout)),
                body: Box::new(body),
            };
        }
        Ok(GExpr::Group {
            step: Some(step),
            handler: None,
            body: Box::new(GExpr::Let {
                bindings: vec![GBinding {
                    pattern: GPattern::Ident {
                        name: VALUES.to_string(),
                    },
                    value: entries(template.values),
                }],
                body: Box::new(body),
            }),
        })
    }

    /// The call, as the AI agent `runtara_dsl::lisp_steps` reads it.
    fn read_ai_agent(&self, call: &FormCall<'_>) -> Result<AiAgentExpr<Written>, LowerError> {
        let refused = |what: String| LowerError::Arguments {
            effect: call.effect.clone(),
            what,
            at: call.at,
        };
        let written = |arg: &Arg| match arg {
            Arg::Value(value) => Ok(Written::of(value, call.at)),
            Arg::Function { .. } => Err(refused(
                "is given a function, and the AI agent takes values".to_string(),
            )),
        };
        let read = EffectCallExpr {
            namespace: call.effect.namespace().to_string(),
            member: call.effect.member().to_string(),
            invoke_alias: "wf".to_string(),
            args: call.args.iter().map(written).collect::<Result<_, _>>()?,
            // The step's id is the one the compiler gave the call, unless
            // the call's one map names another.
            id: None,
            name: call.step.name.clone(),
            options: call
                .options
                .iter()
                .map(|(key, value)| Ok((key.clone(), written(value)?)))
                .collect::<Result<_, LowerError>>()?,
            has_options: !call.options.is_empty(),
        };
        match read_step(&read, call.at) {
            Ok(StepNode::Effect(Effect::AiAgent(agent))) => Ok(agent),
            Ok(_) => Err(refused("is not the AI agent".to_string())),
            Err(diagnostic) => Err(refused(format!("is not written right: {diagnostic}"))),
        }
    }
}

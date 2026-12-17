// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The providers' contract: the same cases, run against every provider.
//!
//! A workflow written against `ai-tools` is to run on any provider, chosen by
//! its connection. What makes that so is checked here, case by case, for
//! each provider: what it is sent for a uniform [`CompletionRequest`], what a
//! recorded answer of its own becomes, and how its HTTP errors are told
//! apart. Nothing here reaches a network.
//!
//! A provider is described by a [`Wire`]: how to build its request body, how
//! to read the parts of one this suite checks, and what its answers look
//! like. A new provider is one more `Wire` in [`wires`]; every case then runs
//! against it.

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::completion::{CompletionError, CompletionRequest, CompletionResponse};
use crate::message::{AssistantContent, Message, ToolResultContent, UserContent};
use crate::one_or_many::OneOrMany;
use crate::providers::{anthropic, bedrock, gemini, openai};
use crate::types::ToolDefinition;

/// One call the model asks for, as a provider's answer carries it.
struct Call<'a> {
    id: Option<&'a str>,
    name: &'a str,
    args: Value,
}

/// A provider as this suite drives it.
trait Wire {
    fn name(&self) -> &'static str;
    /// The implementation that serves it.
    fn provider(&self) -> &'static str {
        self.name()
    }
    /// The integration id its connections have.
    fn integration(&self) -> &'static str;
    fn body(&self, request: CompletionRequest) -> Value;
    fn parse(&self, answer: Value) -> Result<CompletionResponse, CompletionError>;
    fn finish(
        &self,
        status: u16,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Result<CompletionResponse, CompletionError>;

    /// An answer of text, with usage reported.
    fn text_answer(&self, text: &str) -> Value;
    /// An answer asking for `calls`, in order.
    fn calls_answer(&self, calls: &[Call<'_>]) -> Value;

    /// The system prompt a body carries.
    fn system_of(&self, body: &Value) -> Option<String>;
    /// The names of the tools a body offers.
    fn tools_of(&self, body: &Value) -> Vec<String>;
    /// The tool results a body sends back: what each names its call by, and
    /// its content.
    fn results_of(&self, body: &Value) -> Vec<(String, String)>;
    /// What a result names the call `id` of tool `name` by.
    fn result_ref(&self, id: &str, name: &str) -> String;
    /// Where a body carries a structured-output schema, if it does.
    fn schema_of<'b>(&self, body: &'b Value) -> Option<&'b Value>;
}

fn wires() -> Vec<Box<dyn Wire>> {
    vec![
        Box::new(OpenAi::OPENAI),
        Box::new(OpenAi::MISTRAL),
        Box::new(OpenAi::COMPATIBLE),
        Box::new(Bedrock),
        Box::new(Gemini),
        Box::new(Anthropic),
    ]
}

fn headers(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| (key.to_ascii_lowercase(), value.to_string()))
        .collect()
}

fn response(status: u16, pairs: &[(&str, &str)], body: &str) -> runtara_http::HttpResponse {
    runtara_http::HttpResponse {
        status,
        body: body.as_bytes().to_vec(),
        headers: headers(pairs),
    }
}

// ----------------------------------------------------------------------------
// OpenAI chat completions (and every OpenAI-compatible API)
// ----------------------------------------------------------------------------

/// OpenAI, and the connections its implementation serves.
struct OpenAi {
    name: &'static str,
    integration: &'static str,
}

impl OpenAi {
    const OPENAI: Self = Self {
        name: "openai",
        integration: "openai_api_key",
    };
    const MISTRAL: Self = Self {
        name: "mistral",
        integration: "mistral_api_key",
    };
    const COMPATIBLE: Self = Self {
        name: "openai-compatible",
        integration: "openai_compatible",
    };

    fn model() -> openai::OpenAICompletionModel {
        openai::Client::from_url("test-key", "http://openai.test/v1").completion_model("gpt-4o")
    }
}

impl Wire for OpenAi {
    fn name(&self) -> &'static str {
        self.name
    }
    fn provider(&self) -> &'static str {
        "openai"
    }
    fn integration(&self) -> &'static str {
        self.integration
    }
    fn body(&self, request: CompletionRequest) -> Value {
        Self::model().build_request_body(request).expect("a body")
    }
    fn parse(&self, answer: Value) -> Result<CompletionResponse, CompletionError> {
        Self::model().parse_json(answer)
    }
    fn finish(
        &self,
        status: u16,
        pairs: &[(&str, &str)],
        body: &str,
    ) -> Result<CompletionResponse, CompletionError> {
        Self::model().finish_http_response(response(status, pairs, body))
    }
    fn text_answer(&self, text: &str) -> Value {
        json!({
            "choices": [{"message": {"role": "assistant", "content": text}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}
        })
    }
    fn calls_answer(&self, calls: &[Call<'_>]) -> Value {
        let tool_calls: Vec<Value> = calls
            .iter()
            .map(|call| {
                let mut tool_call = json!({
                    "type": "function",
                    "function": {"name": call.name, "arguments": call.args.to_string()}
                });
                if let Some(id) = call.id {
                    tool_call["id"] = json!(id);
                }
                tool_call
            })
            .collect();
        json!({
            "choices": [{"message": {"role": "assistant", "content": null, "tool_calls": tool_calls},
                         "finish_reason": "tool_calls"}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}
        })
    }
    fn system_of(&self, body: &Value) -> Option<String> {
        body["messages"]
            .as_array()?
            .iter()
            .find(|message| message["role"] == "system")
            .and_then(|message| message["content"].as_str())
            .map(str::to_string)
    }
    fn tools_of(&self, body: &Value) -> Vec<String> {
        body["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_string))
            .collect()
    }
    fn results_of(&self, body: &Value) -> Vec<(String, String)> {
        body["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|message| message["role"] == "tool")
            .map(|message| {
                (
                    message["tool_call_id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    message["content"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    }
    fn result_ref(&self, id: &str, _name: &str) -> String {
        id.to_string()
    }
    fn schema_of<'b>(&self, body: &'b Value) -> Option<&'b Value> {
        body.pointer("/response_format/json_schema/schema")
    }
}

// ----------------------------------------------------------------------------
// Amazon Bedrock Converse
// ----------------------------------------------------------------------------

struct Bedrock;

impl Bedrock {
    fn model() -> bedrock::BedrockCompletionModel {
        bedrock::Client::from_connection_id("conn-bedrock")
            .completion_model(Some("anthropic.claude-sonnet-4-6"))
    }
}

impl Wire for Bedrock {
    fn name(&self) -> &'static str {
        "bedrock"
    }
    fn integration(&self) -> &'static str {
        "aws_credentials"
    }
    fn body(&self, request: CompletionRequest) -> Value {
        Self::model().build_request_body(request).expect("a body")
    }
    fn parse(&self, answer: Value) -> Result<CompletionResponse, CompletionError> {
        Self::model().parse_response(answer)
    }
    fn finish(
        &self,
        status: u16,
        pairs: &[(&str, &str)],
        body: &str,
    ) -> Result<CompletionResponse, CompletionError> {
        Self::model().finish_http_response(response(status, pairs, body))
    }
    fn text_answer(&self, text: &str) -> Value {
        json!({
            "output": {"message": {"role": "assistant", "content": [{"text": text}]}},
            "stopReason": "end_turn",
            "usage": {"inputTokens": 3, "outputTokens": 2, "totalTokens": 5}
        })
    }
    fn calls_answer(&self, calls: &[Call<'_>]) -> Value {
        let content: Vec<Value> = calls
            .iter()
            .enumerate()
            .map(|(index, call)| {
                // Converse always names a call.
                let id = call
                    .id
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("tooluse_{index}"));
                json!({"toolUse": {"toolUseId": id, "name": call.name, "input": call.args}})
            })
            .collect();
        json!({
            "output": {"message": {"role": "assistant", "content": content}},
            "stopReason": "tool_use",
            "usage": {"inputTokens": 3, "outputTokens": 2, "totalTokens": 5}
        })
    }
    fn system_of(&self, body: &Value) -> Option<String> {
        body.pointer("/system/0/text")
            .and_then(Value::as_str)
            .map(str::to_string)
    }
    fn tools_of(&self, body: &Value) -> Vec<String> {
        body.pointer("/toolConfig/tools")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|tool| tool.pointer("/toolSpec/name").and_then(Value::as_str))
            .map(str::to_string)
            .collect()
    }
    fn results_of(&self, body: &Value) -> Vec<(String, String)> {
        body["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|message| message["content"].as_array().cloned().unwrap_or_default())
            .filter_map(|block| block.get("toolResult").cloned())
            .map(|result| {
                (
                    result["toolUseId"].as_str().unwrap_or_default().to_string(),
                    result
                        .pointer("/content/0/text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                )
            })
            .collect()
    }
    fn result_ref(&self, id: &str, _name: &str) -> String {
        id.to_string()
    }
    fn schema_of<'b>(&self, body: &'b Value) -> Option<&'b Value> {
        body.pointer("/outputConfig/textFormat/structure/jsonSchema/schema")
    }
}

// ----------------------------------------------------------------------------
// Google Gemini generateContent
// ----------------------------------------------------------------------------

struct Gemini;

impl Gemini {
    fn model() -> gemini::GeminiCompletionModel {
        gemini::Client::from_connection_id("conn-gemini").completion_model(Some("gemini-2.5-pro"))
    }
}

impl Wire for Gemini {
    fn name(&self) -> &'static str {
        "gemini"
    }
    fn integration(&self) -> &'static str {
        "gemini_api_key"
    }
    fn body(&self, request: CompletionRequest) -> Value {
        Self::model().build_request_body(request).expect("a body")
    }
    fn parse(&self, answer: Value) -> Result<CompletionResponse, CompletionError> {
        Self::model().parse_response(answer)
    }
    fn finish(
        &self,
        status: u16,
        pairs: &[(&str, &str)],
        body: &str,
    ) -> Result<CompletionResponse, CompletionError> {
        Self::model().finish_http_response(response(status, pairs, body))
    }
    fn text_answer(&self, text: &str) -> Value {
        json!({
            "candidates": [{"content": {"role": "model", "parts": [{"text": text}]}, "finishReason": "STOP"}],
            "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 2, "totalTokenCount": 5}
        })
    }
    fn calls_answer(&self, calls: &[Call<'_>]) -> Value {
        let parts: Vec<Value> = calls
            .iter()
            .map(|call| {
                let mut function_call = json!({"name": call.name, "args": call.args});
                if let Some(id) = call.id {
                    function_call["id"] = json!(id);
                }
                json!({"functionCall": function_call})
            })
            .collect();
        json!({
            "candidates": [{"content": {"role": "model", "parts": parts}, "finishReason": "STOP"}],
            "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 2, "totalTokenCount": 5}
        })
    }
    fn system_of(&self, body: &Value) -> Option<String> {
        body.pointer("/systemInstruction/parts/0/text")
            .and_then(Value::as_str)
            .map(str::to_string)
    }
    fn tools_of(&self, body: &Value) -> Vec<String> {
        body.pointer("/tools/0/functionDeclarations")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|declaration| declaration["name"].as_str().map(str::to_string))
            .collect()
    }
    fn results_of(&self, body: &Value) -> Vec<(String, String)> {
        body["contents"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|content| content["parts"].as_array().cloned().unwrap_or_default())
            .filter_map(|part| part.get("functionResponse").cloned())
            .map(|response| {
                // Gemini matches a result to its call by name, and by id
                // when the call had one of Gemini's own.
                let reference = match response["id"].as_str() {
                    Some(id) => format!("{}#{id}", response["name"].as_str().unwrap_or_default()),
                    None => response["name"].as_str().unwrap_or_default().to_string(),
                };
                (
                    reference,
                    response
                        .pointer("/response/result")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                )
            })
            .collect()
    }
    fn result_ref(&self, id: &str, name: &str) -> String {
        format!("{name}#{id}")
    }
    fn schema_of<'b>(&self, body: &'b Value) -> Option<&'b Value> {
        body.pointer("/generationConfig/responseJsonSchema")
    }
}

// ----------------------------------------------------------------------------
// Anthropic Messages
// ----------------------------------------------------------------------------

struct Anthropic;

impl Anthropic {
    fn model() -> anthropic::AnthropicCompletionModel {
        anthropic::Client::from_connection_id("conn-anthropic").completion_model(None)
    }
}

impl Wire for Anthropic {
    fn name(&self) -> &'static str {
        "anthropic"
    }
    fn integration(&self) -> &'static str {
        "anthropic_api_key"
    }
    fn body(&self, request: CompletionRequest) -> Value {
        Self::model().build_request_body(request).expect("a body")
    }
    fn parse(&self, answer: Value) -> Result<CompletionResponse, CompletionError> {
        Self::model().parse_response(answer)
    }
    fn finish(
        &self,
        status: u16,
        pairs: &[(&str, &str)],
        body: &str,
    ) -> Result<CompletionResponse, CompletionError> {
        Self::model().finish_http_response(response(status, pairs, body))
    }
    fn text_answer(&self, text: &str) -> Value {
        json!({
            "content": [{"type": "text", "text": text}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 3, "output_tokens": 2}
        })
    }
    fn calls_answer(&self, calls: &[Call<'_>]) -> Value {
        let content: Vec<Value> = calls
            .iter()
            .enumerate()
            .map(|(index, call)| {
                // The Messages API always names a call.
                let id = call
                    .id
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("toolu_{index}"));
                json!({"type": "tool_use", "id": id, "name": call.name, "input": call.args})
            })
            .collect();
        json!({
            "content": content,
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 3, "output_tokens": 2}
        })
    }
    fn system_of(&self, body: &Value) -> Option<String> {
        body["system"].as_str().map(str::to_string)
    }
    fn tools_of(&self, body: &Value) -> Vec<String> {
        body["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|tool| tool["name"].as_str().map(str::to_string))
            .collect()
    }
    fn results_of(&self, body: &Value) -> Vec<(String, String)> {
        body["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|message| message["content"].as_array().cloned().unwrap_or_default())
            .filter(|block| block["type"] == "tool_result")
            .map(|block| {
                (
                    block["tool_use_id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    block["content"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    }
    fn result_ref(&self, id: &str, _name: &str) -> String {
        id.to_string()
    }
    fn schema_of<'b>(&self, body: &'b Value) -> Option<&'b Value> {
        body.pointer("/output_config/format/schema")
    }
}

// ----------------------------------------------------------------------------
// Requests the cases send
// ----------------------------------------------------------------------------

fn request(prompt: &str) -> CompletionRequest {
    CompletionRequest {
        prompt: Message::user(prompt),
        preamble: None,
        chat_history: Vec::new(),
        tools: Vec::new(),
        temperature: None,
        max_tokens: None,
        additional_params: None,
        settings: Default::default(),
    }
}

fn tool(name: &str) -> ToolDefinition {
    ToolDefinition {
        name: name.to_string(),
        description: format!("The {name} tool"),
        parameters: json!({"type": "object", "properties": {"sku": {"type": "string"}}}),
    }
}

fn tool_result(id: &str, text: &str) -> UserContent {
    UserContent::tool_result(id, OneOrMany::one(ToolResultContent::text(text)))
}

fn calls_of(response: &CompletionResponse) -> Vec<(String, String, Value)> {
    response
        .choice
        .iter()
        .filter_map(|item| match item {
            AssistantContent::ToolCall(call) => Some((
                call.id.clone(),
                call.function.name.clone(),
                call.function.arguments.clone(),
            )),
            AssistantContent::Text(_) | AssistantContent::Reasoning(_) => None,
        })
        .collect()
}

fn text_of(response: &CompletionResponse) -> String {
    response
        .choice
        .iter()
        .filter_map(|item| match item {
            AssistantContent::Text(text) => Some(text.text.as_str()),
            AssistantContent::ToolCall(_) | AssistantContent::Reasoning(_) => None,
        })
        .collect()
}

// ----------------------------------------------------------------------------
// The cases
// ----------------------------------------------------------------------------

#[test]
fn a_plain_answer_is_its_text_with_usage() {
    for wire in wires() {
        let answered = wire
            .parse(wire.text_answer("Hello there"))
            .unwrap_or_else(|error| panic!("{}: {error}", wire.name()));
        assert_eq!(text_of(&answered), "Hello there", "{}", wire.name());
        assert!(calls_of(&answered).is_empty(), "{}", wire.name());
        assert!(
            answered.model.as_deref().is_some_and(|m| !m.is_empty()),
            "{}: no model",
            wire.name()
        );
        let usage = answered
            .usage
            .unwrap_or_else(|| panic!("{}: no usage", wire.name()));
        assert_eq!(
            (
                usage.prompt_tokens,
                usage.completion_tokens,
                usage.total_tokens
            ),
            (3, 2, 5),
            "{}",
            wire.name()
        );
    }
}

#[test]
fn the_system_prompt_is_sent_the_providers_way() {
    for wire in wires() {
        let mut asked = request("hi");
        asked.preamble = Some("You are terse.".to_string());
        let body = wire.body(asked);
        assert_eq!(
            wire.system_of(&body).as_deref(),
            Some("You are terse."),
            "{}: {body}",
            wire.name()
        );
    }
}

#[test]
fn every_tool_is_offered_by_name_in_order() {
    for wire in wires() {
        let mut asked = request("hi");
        asked.tools = vec![tool("price"), tool("stock")];
        let body = wire.body(asked);
        assert_eq!(
            wire.tools_of(&body),
            ["price", "stock"],
            "{}: {body}",
            wire.name()
        );
    }
}

#[test]
fn one_tool_call_is_read_into_the_uniform_shape() {
    for wire in wires() {
        let answered = wire
            .parse(wire.calls_answer(&[Call {
                id: Some("call-1"),
                name: "price",
                args: json!({"sku": "A"}),
            }]))
            .unwrap_or_else(|error| panic!("{}: {error}", wire.name()));
        let calls = calls_of(&answered);
        assert_eq!(calls.len(), 1, "{}", wire.name());
        let (id, name, args) = &calls[0];
        assert_eq!(id, "call-1", "{}", wire.name());
        assert_eq!(name, "price", "{}", wire.name());
        assert_eq!(
            args,
            &json!({"sku": "A"}),
            "{}: arguments are an object",
            wire.name()
        );
    }
}

#[test]
fn parallel_tool_calls_are_all_read_in_order() {
    for wire in wires() {
        let answered = wire
            .parse(wire.calls_answer(&[
                Call {
                    id: Some("c1"),
                    name: "price",
                    args: json!({"sku": "A"}),
                },
                Call {
                    id: Some("c2"),
                    name: "stock",
                    args: json!({"sku": "A"}),
                },
                Call {
                    id: Some("c3"),
                    name: "price",
                    args: json!({"sku": "B"}),
                },
            ]))
            .unwrap_or_else(|error| panic!("{}: {error}", wire.name()));
        let calls: Vec<(String, String)> = calls_of(&answered)
            .into_iter()
            .map(|(id, name, _)| (id, name))
            .collect();
        assert_eq!(
            calls,
            [
                ("c1".to_string(), "price".to_string()),
                ("c2".to_string(), "stock".to_string()),
                ("c3".to_string(), "price".to_string())
            ],
            "{}",
            wire.name()
        );
    }
}

#[test]
fn a_call_without_an_id_gets_one_unique_in_its_answer() {
    for wire in wires() {
        let answered = wire
            .parse(wire.calls_answer(&[
                Call {
                    id: None,
                    name: "price",
                    args: json!({}),
                },
                Call {
                    id: None,
                    name: "stock",
                    args: json!({}),
                },
            ]))
            .unwrap_or_else(|error| panic!("{}: {error}", wire.name()));
        let ids: Vec<String> = calls_of(&answered)
            .into_iter()
            .map(|(id, _, _)| id)
            .collect();
        assert_eq!(ids.len(), 2, "{}", wire.name());
        assert!(
            ids.iter().all(|id| !id.is_empty()),
            "{}: {ids:?}",
            wire.name()
        );
        assert_ne!(ids[0], ids[1], "{}", wire.name());
    }
}

#[test]
fn tool_results_go_back_matched_to_their_calls() {
    for wire in wires() {
        let answered = wire
            .parse(wire.calls_answer(&[
                Call {
                    id: Some("c1"),
                    name: "price",
                    args: json!({"sku": "A"}),
                },
                Call {
                    id: Some("c2"),
                    name: "stock",
                    args: json!({"sku": "A"}),
                },
            ]))
            .unwrap_or_else(|error| panic!("{}: {error}", wire.name()));
        let mut asked = request("");
        asked.tools = vec![tool("price"), tool("stock")];
        asked.chat_history = vec![
            Message::user("Price and stock for A?"),
            Message::Assistant {
                content: answered.choice.clone(),
            },
            Message::User {
                content: OneOrMany::many(vec![
                    tool_result("c1", "10"),
                    tool_result("c2", "out of stock"),
                ])
                .expect("two results"),
            },
        ];
        let body = wire.body(asked);
        assert_eq!(
            wire.results_of(&body),
            [
                (wire.result_ref("c1", "price"), "10".to_string()),
                (wire.result_ref("c2", "stock"), "out of stock".to_string())
            ],
            "{}: {body}",
            wire.name()
        );
    }
}

#[test]
fn structured_output_is_asked_for_the_providers_way() {
    let schema = json!({
        "type": "object",
        "properties": {"answer": {"type": "string"}},
        "required": ["answer"],
        "additionalProperties": false
    });
    for wire in wires() {
        let mut asked = request("hi");
        asked.additional_params =
            crate::provider::structured_output_params(wire.integration(), schema.clone());
        assert!(asked.additional_params.is_some(), "{}", wire.name());
        let body = wire.body(asked);
        let sent = wire
            .schema_of(&body)
            .unwrap_or_else(|| panic!("{}: no schema in {body}", wire.name()));
        // Bedrock sends the schema as a JSON string.
        let sent = match sent {
            Value::String(text) => serde_json::from_str(text).expect("a schema"),
            other => other.clone(),
        };
        assert_eq!(sent, schema, "{}", wire.name());
    }
}

#[test]
fn a_structured_answer_reads_as_the_json_text() {
    for wire in wires() {
        let answered = wire
            .parse(wire.text_answer(r#"{"answer":"yes"}"#))
            .unwrap_or_else(|error| panic!("{}: {error}", wire.name()));
        let parsed: Value = serde_json::from_str(&text_of(&answered))
            .unwrap_or_else(|error| panic!("{}: {error}", wire.name()));
        assert_eq!(parsed, json!({"answer": "yes"}), "{}", wire.name());
    }
}

#[test]
fn a_throttle_is_rate_limited_with_the_wait_it_asks_for() {
    for wire in wires() {
        match wire.finish(429, &[("Retry-After", "2")], "slow down") {
            Err(CompletionError::RateLimited {
                status,
                retry_after_ms,
                ..
            }) => assert_eq!(
                (status, retry_after_ms),
                (429, Some(2_000)),
                "{}",
                wire.name()
            ),
            other => panic!("{}: {other:?}", wire.name()),
        }
    }
}

#[test]
fn an_outage_may_be_retried() {
    for wire in wires() {
        for status in [500, 502, 503, 529] {
            assert!(
                matches!(
                    wire.finish(status, &[], "overloaded"),
                    Err(CompletionError::ProviderError(_))
                ),
                "{} {status}",
                wire.name()
            );
        }
    }
}

#[test]
fn a_refused_request_is_permanent_and_says_why() {
    for wire in wires() {
        for status in [400, 401, 403, 404] {
            match wire.finish(status, &[], "model not found") {
                Err(CompletionError::Rejected {
                    status: got,
                    message,
                }) => {
                    assert_eq!(got, status, "{}", wire.name());
                    assert!(
                        message.contains("model not found"),
                        "{}: {message}",
                        wire.name()
                    );
                    assert!(!message.contains("test-key"), "{}: no secret", wire.name());
                }
                other => panic!("{} {status}: {other:?}", wire.name()),
            }
        }
    }
}

#[test]
fn every_provider_is_reached_through_its_connection() {
    for wire in wires() {
        assert_eq!(
            crate::provider::provider_for_integration(wire.integration()),
            Some(wire.provider()),
            "{}",
            wire.name()
        );
    }
}

#[test]
fn a_strict_schema_is_only_asked_of_an_api_known_to_keep_it() {
    let closed = json!({
        "type": "object",
        "properties": {"answer": {"type": "string"}},
        "required": ["answer"],
        "additionalProperties": false
    });
    for (integration, strict) in [
        ("openai_api_key", true),
        ("mistral_api_key", true),
        ("openai_compatible", false),
    ] {
        let params = crate::provider::structured_output_params(integration, closed.clone())
            .expect("an envelope");
        assert_eq!(
            params["response_format"]["json_schema"]["strict"], strict,
            "{integration}"
        );
    }
}

#[test]
fn a_connection_with_no_default_model_asks_for_one() {
    use crate::provider::{ProviderError, create_completion_model_with_connection};
    let params = json!({"api_key": "k"});
    assert!(matches!(
        create_completion_model_with_connection("openai_compatible", &params, None, Some("c")),
        Err(ProviderError::MissingModel(_))
    ));
    assert!(
        create_completion_model_with_connection(
            "openai_compatible",
            &params,
            Some("llama-3.3"),
            Some("c")
        )
        .is_ok()
    );
    assert_eq!(
        crate::provider::default_model_for_integration("mistral_api_key"),
        Some(crate::defaults::DEFAULT_MISTRAL_MODEL)
    );
}

// ----------------------------------------------------------------------------
// Answers recorded from the real APIs
// ----------------------------------------------------------------------------
//
// What the cases above build from each provider's documentation, these take
// from its real answers (`fixtures/recorded/<provider>/`, the reasoning text
// trimmed): shapes the documentation does not stress. `e2e/test_ai_providers_live.py`
// is where new ones are found.

fn recorded(path: &str) -> Value {
    let file = format!("{}/fixtures/recorded/{path}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(&file).expect(&file)).expect(&file)
}

/// A reasoning model's answer is its reasoning, then its text: the text
/// alone is the answer.
#[test]
fn a_recorded_reasoning_answer_is_its_text_alone() {
    let response = OpenAi::MISTRAL
        .parse(recorded("mistral/mistral-large-latest-structured.json"))
        .unwrap();
    let text = text_of(&response);
    assert!(
        !text.contains("trimmed"),
        "reasoning is not the answer: {text}"
    );
    let answer: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(answer["city"], "Warsaw");
    assert!(calls_of(&response).is_empty());
    assert_eq!(response.usage.unwrap().total_tokens, 216);
}

/// A reasoning model asking for a tool says nothing else: its content is
/// reasoning only.
#[test]
fn a_recorded_tool_call_after_reasoning_is_the_call_alone() {
    let response = OpenAi::MISTRAL
        .parse(recorded("mistral/mistral-large-latest-tools.json"))
        .unwrap();
    assert_eq!(text_of(&response), "");
    let calls = calls_of(&response);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].0, "erK4gSQRC");
    assert_eq!(calls[0].1, "order_status");
    assert_eq!(calls[0].2, json!({"order": "4711"}));
}

/// An unknown model is refused with the provider's own words.
#[test]
fn a_recorded_unknown_model_is_refused_with_its_reason() {
    let body = recorded("mistral/mistral-large-latest-badmodel.json").to_string();
    match OpenAi::MISTRAL.finish(400, &[], &body) {
        Err(CompletionError::Rejected { status, message }) => {
            assert_eq!(status, 400);
            assert!(message.contains("Invalid model"), "{message}");
        }
        other => panic!("{other:?}"),
    }
}

/// A tool call may come with a sentence before it: both are the answer,
/// in order.
#[test]
fn a_recorded_anthropic_tool_call_keeps_what_it_says_first() {
    let answer = recorded("anthropic/claude-sonnet-4-6-tools.json");
    let said = answer["content"][0]["text"].as_str().unwrap().to_string();
    let id = answer["content"][1]["id"].as_str().unwrap().to_string();
    let response = Anthropic.parse(answer).unwrap();
    assert_eq!(text_of(&response), said);
    let calls = calls_of(&response);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].0, id);
    assert_eq!(calls[0].1, "order_status");
    assert_eq!(calls[0].2, json!({"order": "4711"}));
}

/// A structured answer, asked for natively (`output_config`), is its JSON
/// text.
#[test]
fn a_recorded_anthropic_structured_answer_is_its_json() {
    let response = Anthropic
        .parse(recorded("anthropic/claude-sonnet-5-5-structured.json"))
        .unwrap();
    let answer: Value = serde_json::from_str(&text_of(&response)).unwrap();
    assert_eq!(answer["city"], "Warsaw");
    assert!(calls_of(&response).is_empty());
}

#[test]
fn a_recorded_anthropic_unknown_model_is_refused_with_its_reason() {
    let body = recorded("anthropic/claude-sonnet-4-6-badmodel.json").to_string();
    match Anthropic.finish(404, &[], &body) {
        Err(CompletionError::Rejected { status, message }) => {
            assert_eq!(status, 404);
            assert!(message.contains("no-such-model-x"), "{message}");
        }
        other => panic!("{other:?}"),
    }
}

/// llama.cpp's server keeps a model's reasoning beside its answer
/// (`reasoning_content`): the answer is `content` alone.
#[test]
fn a_recorded_llama_cpp_answer_leaves_its_reasoning_out() {
    let response = OpenAi::COMPATIBLE
        .parse(recorded("llama-cpp/qwen3.8-27b-text.json"))
        .unwrap();
    assert_eq!(text_of(&response), "Warsaw");
}

/// A tool call comes with an empty `content`: no text, the call alone.
#[test]
fn a_recorded_llama_cpp_tool_call_has_no_text() {
    let answer = recorded("llama-cpp/qwen3.8-27b-tools.json");
    let id = answer["choices"][0]["message"]["tool_calls"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let response = OpenAi::COMPATIBLE.parse(answer).unwrap();
    assert_eq!(text_of(&response), "");
    let calls = calls_of(&response);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].0, id);
    assert_eq!(calls[0].1, "order_status");
    assert_eq!(calls[0].2, json!({"order": "4711"}));
}

/// Gemini 3 signs what it says: a tool call keeps its own id and its
/// signature, which goes back with it on the next turn.
#[test]
fn a_recorded_gemini_tool_call_keeps_its_id_and_signature() {
    let response = Gemini
        .parse(recorded("gemini/gemini-3.6-flash-tools.json"))
        .unwrap();
    let call = response
        .choice
        .iter()
        .find_map(|item| match item {
            AssistantContent::ToolCall(call) => Some(call.clone()),
            AssistantContent::Text(_) | AssistantContent::Reasoning(_) => None,
        })
        .expect("a call");
    assert_eq!(call.id, "call_1987170969805366036");
    assert_eq!(call.function.name, "order_status");
    assert_eq!(call.function.arguments, json!({"order": "4711"}));
    assert!(
        call.signature
            .as_deref()
            .is_some_and(|s| s.ends_with("...trimmed"))
    );
}

#[test]
fn a_recorded_gemini_signed_answer_is_its_text() {
    let response = Gemini
        .parse(recorded("gemini/gemini-3.6-flash-text.json"))
        .unwrap();
    assert_eq!(text_of(&response), "Warsaw");
    assert!(calls_of(&response).is_empty());
}

/// OpenAI's tool call: `content` is null, the call alone is the answer.
#[test]
fn a_recorded_openai_tool_call_is_the_call_alone() {
    let response = OpenAi::OPENAI
        .parse(recorded("openai/gpt-4o-tools.json"))
        .unwrap();
    assert_eq!(text_of(&response), "");
    let calls = calls_of(&response);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].0, "call_bpduqyFvqcxaAsjXu18WQrVO");
    assert_eq!(calls[0].1, "order_status");
    assert_eq!(calls[0].2, json!({"order": "4711"}));
}

#[test]
fn a_recorded_openai_structured_answer_is_its_json() {
    let response = OpenAi::OPENAI
        .parse(recorded("openai/gpt-4o-structured.json"))
        .unwrap();
    let answer: Value = serde_json::from_str(&text_of(&response)).unwrap();
    assert_eq!(answer, json!({"city": "Warsaw", "country": "Poland"}));
}

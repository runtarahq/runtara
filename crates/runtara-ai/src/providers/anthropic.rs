// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Anthropic Messages API provider (`POST /v1/messages`).
//!
//! Requests go through Runtara's HTTP proxy: the workflow binary only sends a
//! connection id, and the proxy adds the API key (seal), the API version
//! header and pins the host.
//!
//! Structured output is asked for natively (`output_config.format`): the
//! answer is JSON text, like every other provider's structured answer, and
//! tools may still be called. (A forced tool, the older way, is refused by
//! current Claude models.)

use crate::completion::{
    CompletionError, CompletionModel, CompletionRequest, CompletionRequestBuilder,
    CompletionResponse, Usage,
};
use crate::defaults::DEFAULT_ANTHROPIC_MODEL;
use crate::message::{self, AssistantContent, Message, UserContent};
use crate::one_or_many::OneOrMany;
use serde_json::{Map, Value, json};

/// The key of `additional_params` that carries a structured-output schema
/// (see [`crate::provider::structured_output_params`]).
pub(crate) const STRUCTURED_SCHEMA_PARAM: &str = "anthropic_output_schema";

/// Anthropic requires `max_tokens`; this is sent when a request has none.
const DEFAULT_MAX_TOKENS: u64 = 4096;

// ================================================================
// Client
// ================================================================

#[derive(Clone)]
pub struct Client {
    connection_id: String,
    http: runtara_http::HttpClient,
}

impl Client {
    /// Create an Anthropic client that uses the proxy pattern.
    pub fn from_connection_id(connection_id: &str) -> Self {
        Self {
            connection_id: connection_id.to_string(),
            http: runtara_http::HttpClient::new(),
        }
    }

    /// Get a completion model handle for the given Anthropic model id.
    pub fn completion_model(&self, model: Option<&str>) -> AnthropicCompletionModel {
        AnthropicCompletionModel {
            client: self.clone(),
            model: model.unwrap_or(DEFAULT_ANTHROPIC_MODEL).to_string(),
            timeout_ms: None,
        }
    }
}

// ================================================================
// CompletionModel impl
// ================================================================

#[derive(Clone)]
pub struct AnthropicCompletionModel {
    client: Client,
    model: String,
    /// Per-request outbound-HTTP timeout in milliseconds. `None` leaves the
    /// request unbounded client-side (the proxy applies its own default).
    timeout_ms: Option<u64>,
}

impl CompletionModel for AnthropicCompletionModel {
    fn completion_request(&self, prompt: Message) -> CompletionRequestBuilder {
        CompletionRequestBuilder::new(prompt)
    }

    fn set_timeout(&mut self, timeout_ms: u64) {
        self.timeout_ms = Some(timeout_ms);
    }

    fn completion(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, CompletionError> {
        let response = self
            .prepare_http_request(request)?
            .call_agent()
            .map_err(|e| CompletionError::HttpError(e.to_string()))?;
        self.finish_http_response(response)
    }

    fn completion_async(
        &self,
        request: CompletionRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<CompletionResponse, CompletionError>> + '_>,
    > {
        Box::pin(async move {
            let response = self
                .prepare_http_request(request)?
                .call_agent_async()
                .await
                .map_err(|e| CompletionError::HttpError(e.to_string()))?;
            self.finish_http_response(response)
        })
    }
}

impl AnthropicCompletionModel {
    fn prepare_http_request(
        &self,
        request: CompletionRequest,
    ) -> Result<runtara_http::RequestBuilder, CompletionError> {
        let body = self.build_request_body(request)?;
        let mut req = self
            .client
            .http
            .request("POST", "/v1/messages")
            .connection_id(&self.client.connection_id)
            .ai_provider(crate::provider::PROVIDER_ANTHROPIC)
            .header("Content-Type", "application/json")
            .body_json(&body);
        if let Some(ms) = self.timeout_ms {
            req = req.timeout(std::time::Duration::from_millis(ms));
        }
        Ok(req)
    }

    pub(crate) fn finish_http_response(
        &self,
        response: runtara_http::HttpResponse,
    ) -> Result<CompletionResponse, CompletionError> {
        if response.status >= 400 {
            let error_body = String::from_utf8_lossy(&response.body).to_string();
            #[cfg(feature = "tracing")]
            tracing::error!(
                target: "runtara_ai",
                status = response.status,
                body = %error_body,
                "Anthropic API error"
            );
            return Err(CompletionError::from_http_status(
                "Anthropic API",
                response.status,
                &response.headers,
                &error_body,
            ));
        }

        let response_text = response.into_string().map_err(|e| {
            CompletionError::HttpError(format!("Failed to read response body: {e}"))
        })?;
        let response_json: Value = serde_json::from_str(&response_text)?;
        self.parse_response(response_json)
    }

    /// Build the `/v1/messages` body.
    pub(crate) fn build_request_body(
        &self,
        request: CompletionRequest,
    ) -> Result<Value, CompletionError> {
        let messages = messages_to_anthropic(request.chat_history.iter().chain([&request.prompt]));
        if messages.is_empty() {
            return Err(CompletionError::RequestError(
                "Anthropic request requires at least one non-empty message".into(),
            ));
        }

        let mut body = json!({
            "model": self.model,
            "max_tokens": request.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
            "messages": messages,
        });

        if let Some(ref preamble) = request.preamble
            && !preamble.trim().is_empty()
        {
            body["system"] = json!(preamble);
        }
        if let Some(temperature) = request.temperature {
            body["temperature"] = json!(temperature);
        }

        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|td| {
                json!({
                    "name": td.name,
                    "description": td.description,
                    "input_schema": td.parameters
                })
            })
            .collect();

        if let Some(Value::Object(params)) = request.additional_params {
            for (key, value) in params {
                if key == STRUCTURED_SCHEMA_PARAM {
                    body["output_config"] =
                        json!({"format": {"type": "json_schema", "schema": value}});
                } else {
                    body[key] = value;
                }
            }
        }

        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
        }
        Ok(body)
    }

    /// Parse a `/v1/messages` answer.
    pub(crate) fn parse_response(
        &self,
        resp: Value,
    ) -> Result<CompletionResponse, CompletionError> {
        let blocks = resp
            .get("content")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                CompletionError::ResponseError(format!(
                    "Anthropic response contained no content (stop_reason: {})",
                    resp.get("stop_reason").unwrap_or(&Value::Null)
                ))
            })?;

        let mut contents: Vec<AssistantContent> = Vec::new();
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(text) = block.get("text").and_then(Value::as_str)
                        && !text.is_empty()
                    {
                        contents.push(AssistantContent::text(text));
                    }
                }
                Some("tool_use") => {
                    let name = block.get("name").and_then(Value::as_str).ok_or_else(|| {
                        CompletionError::ResponseError(
                            "Anthropic tool_use block missing name".into(),
                        )
                    })?;
                    let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                    let id = block.get("id").and_then(Value::as_str).ok_or_else(|| {
                        CompletionError::ResponseError("Anthropic tool_use block missing id".into())
                    })?;
                    contents.push(AssistantContent::tool_call(id, name, input));
                }
                // Thinking and other blocks are not part of the answer.
                _ => {}
            }
        }

        let choice = OneOrMany::many(contents).map_err(|_| {
            CompletionError::ResponseError(format!(
                "Anthropic response contained neither text nor tool use (stop_reason: {})",
                resp.get("stop_reason").unwrap_or(&Value::Null)
            ))
        })?;

        let usage = resp.get("usage").map(|u| {
            let count = |key: &str| u.get(key).and_then(Value::as_u64).unwrap_or(0);
            let prompt_tokens = count("input_tokens")
                + count("cache_creation_input_tokens")
                + count("cache_read_input_tokens");
            let completion_tokens = count("output_tokens");
            Usage {
                prompt_tokens,
                completion_tokens,
                total_tokens: prompt_tokens + completion_tokens,
            }
        });

        let model = resp
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_string)
            .or_else(|| Some(self.model.clone()));

        Ok(CompletionResponse {
            choice,
            model,
            usage,
        })
    }
}

// ================================================================
// Message conversion: our types -> Anthropic JSON
// ================================================================

/// The messages of a conversation, Anthropic's way: each a list of content
/// blocks, and roles alternating (consecutive messages of one role are
/// joined, as a tool's results and the next prompt are).
fn messages_to_anthropic<'a>(messages: impl Iterator<Item = &'a Message>) -> Vec<Value> {
    let mut out: Vec<(String, Vec<Value>)> = Vec::new();
    for msg in messages {
        let (role, blocks) = match msg {
            Message::User { content } => ("user", user_blocks(content)),
            Message::Assistant { content } => ("assistant", assistant_blocks(content)),
        };
        if blocks.is_empty() {
            continue;
        }
        match out.last_mut() {
            Some((last, joined)) if last == role => joined.extend(blocks),
            _ => out.push((role.to_string(), blocks)),
        }
    }
    out.into_iter()
        .map(|(role, content)| json!({"role": role, "content": content}))
        .collect()
}

fn user_blocks(content: &OneOrMany<UserContent>) -> Vec<Value> {
    let mut blocks = Vec::new();
    for item in content.iter() {
        match item {
            UserContent::Text(t) => {
                if !t.text.trim().is_empty() {
                    blocks.push(json!({"type": "text", "text": t.text}));
                }
            }
            UserContent::ToolResult(tr) => {
                let text = tr
                    .content
                    .iter()
                    .map(|c| match c {
                        message::ToolResultContent::Text(t) => t.text.as_str(),
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                blocks.push(json!({
                    "type": "tool_result",
                    "tool_use_id": tr.id,
                    "content": text
                }));
            }
            UserContent::Document(doc) => {
                // Document bytes live on the host; direct WASM chat replays
                // represent them as lightweight metadata placeholders.
                let label = doc.filename.as_deref().unwrap_or(&doc.blob_id);
                blocks.push(json!({
                    "type": "text",
                    "text": format!("[Document: {label} ({}, blob_id={})]", doc.content_type, doc.blob_id)
                }));
            }
        }
    }
    // Anthropic wants a tool's results before any text in the same message.
    blocks.sort_by_key(|block| block["type"] != "tool_result");
    blocks
}

fn assistant_blocks(content: &OneOrMany<AssistantContent>) -> Vec<Value> {
    let mut blocks = Vec::new();
    for item in content.iter() {
        match item {
            AssistantContent::Text(t) => {
                if !t.text.trim().is_empty() {
                    blocks.push(json!({"type": "text", "text": t.text}));
                }
            }
            AssistantContent::ToolCall(tc) => {
                let input = match &tc.function.arguments {
                    Value::Object(_) => tc.function.arguments.clone(),
                    // Anthropic takes an object; anything else is wrapped.
                    other => Value::Object(Map::from_iter([("value".to_string(), other.clone())])),
                };
                blocks.push(json!({
                    "type": "tool_use",
                    "id": tc.id,
                    "name": tc.function.name,
                    "input": input
                }));
            }
        }
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::ToolResultContent;

    fn model() -> AnthropicCompletionModel {
        Client::from_connection_id("conn-1").completion_model(None)
    }

    fn request(prompt: &str) -> CompletionRequest {
        CompletionRequest {
            prompt: Message::user(prompt),
            preamble: None,
            chat_history: Vec::new(),
            tools: Vec::new(),
            temperature: None,
            max_tokens: None,
            additional_params: None,
        }
    }

    #[test]
    fn a_request_has_the_model_and_a_max_tokens_anthropic_requires() {
        let body = model().build_request_body(request("hi")).unwrap();
        assert_eq!(body["model"], DEFAULT_ANTHROPIC_MODEL);
        assert_eq!(body["max_tokens"], DEFAULT_MAX_TOKENS);
        assert_eq!(
            body["messages"],
            json!([{"role": "user", "content": [{"type": "text", "text": "hi"}]}])
        );
    }

    #[test]
    fn tool_results_and_the_next_prompt_are_one_user_message_results_first() {
        let mut asked = request("and now?");
        asked.chat_history = vec![
            Message::user("price of A?"),
            Message::Assistant {
                content: OneOrMany::one(AssistantContent::tool_call(
                    "tu_1",
                    "price",
                    json!({"sku": "A"}),
                )),
            },
            Message::User {
                content: OneOrMany::one(UserContent::tool_result(
                    "tu_1",
                    OneOrMany::one(ToolResultContent::text("10")),
                )),
            },
        ];
        let body = model().build_request_body(asked).unwrap();
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3, "{body}");
        assert_eq!(messages[2]["role"], "user");
        assert_eq!(messages[2]["content"][0]["type"], "tool_result");
        assert_eq!(messages[2]["content"][0]["tool_use_id"], "tu_1");
        assert_eq!(messages[2]["content"][1]["text"], "and now?");
    }

    #[test]
    fn an_empty_prompt_after_a_tool_turn_is_left_out() {
        let mut asked = request("");
        asked.chat_history = vec![Message::user("hi")];
        let body = model().build_request_body(asked).unwrap();
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_structured_answer_is_asked_for_natively_and_read_as_json_text() {
        let schema = json!({"type": "object", "properties": {"ok": {"type": "boolean"}}});
        let mut asked = request("hi");
        asked.additional_params = Some(json!({ STRUCTURED_SCHEMA_PARAM: schema }));
        let body = model().build_request_body(asked).unwrap();
        assert_eq!(
            body["output_config"],
            json!({"format": {"type": "json_schema", "schema": schema}})
        );
        assert!(body.get("tool_choice").is_none() && body.get("tools").is_none());

        let answered = model()
            .parse_response(json!({
                "content": [{"type": "text", "text": "{\"ok\":true}"}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 3, "output_tokens": 2}
            }))
            .unwrap();
        assert_eq!(
            crate::message::assistant_text(answered.choice.iter()).as_deref(),
            Some(r#"{"ok":true}"#)
        );
    }

    #[test]
    fn thinking_blocks_are_not_part_of_the_answer() {
        let answered = model()
            .parse_response(json!({
                "content": [{"type": "thinking", "thinking": "hmm"}, {"type": "text", "text": "Yes."}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 3, "output_tokens": 2}
            }))
            .unwrap();
        assert_eq!(answered.choice.len(), 1);
    }

    #[test]
    fn model_is_captured_from_response_or_falls_back_to_requested() {
        let client = Client::from_connection_id("conn-1");
        let requested = client.completion_model(Some("claude-sonnet-4-6"));

        let from_resp = requested
            .parse_response(json!({
                "model": "claude-sonnet-4-6-20260217",
                "content": [{"type": "text", "text": "Yes."}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 3, "output_tokens": 2}
            }))
            .unwrap();
        assert_eq!(
            from_resp.model.as_deref(),
            Some("claude-sonnet-4-6-20260217")
        );

        let fallback = requested
            .parse_response(json!({
                "content": [{"type": "text", "text": "Yes."}],
                "stop_reason": "end_turn"
            }))
            .unwrap();
        assert_eq!(fallback.model.as_deref(), Some("claude-sonnet-4-6"));
    }
}

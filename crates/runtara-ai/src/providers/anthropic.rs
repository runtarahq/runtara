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
    CompletionResponse, StopReason, ToolChoice, Usage,
};
use crate::defaults::DEFAULT_ANTHROPIC_MODEL;
use crate::message::{self, AssistantContent, Message, ReasoningContent, UserContent};
use crate::one_or_many::OneOrMany;
use serde_json::{Map, Value, json};

/// The key of `additional_params` that carries a structured-output schema
/// (see [`crate::provider::structured_output_params`]).
pub(crate) const STRUCTURED_SCHEMA_PARAM: &str = "anthropic_output_schema";

/// A cache breakpoint: the request up to and including the block that
/// carries it is cached (for five minutes).
fn ephemeral() -> Value {
    json!({"type": "ephemeral"})
}

/// Anthropic requires `max_tokens`; this is sent when a request has none:
/// what a request may write when it names no limit: room for a long
/// extraction or a long answer, within every current model's limit.
const DEFAULT_MAX_TOKENS: u64 = 8192;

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
    fn completion_streamed<'a>(
        &'a self,
        request: CompletionRequest,
        pieces: &'a mut dyn crate::completion::Pieces,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<CompletionResponse, CompletionError>> + 'a>,
    > {
        Box::pin(async move {
            let mut response = self
                .prepare_http_request_with(request, |body| {
                    body["stream"] = json!(true);
                })?
                .call_streamed_async()
                .await
                .map_err(|e| CompletionError::HttpError(e.to_string()))?;
            if response.status >= 400 || !super::sse::is_event_stream(&response.headers) {
                return self.finish_http_response(super::sse::whole(response).await?);
            }
            let mut events = super::sse::Events::default();
            let mut gathered = Gathered::default();
            while let Some(piece) = response.next_piece().await {
                let piece = piece.map_err(super::sse::cut)?;
                for data in events.push(&piece) {
                    if let Some(text) = gathered.take(&data)? {
                        pieces.piece(&text).await;
                    }
                }
            }
            if let Some(data) = events.finish()
                && let Some(text) = gathered.take(&data)?
            {
                pieces.piece(&text).await;
            }
            self.parse_response(gathered.into_response())
        })
    }
}

/// A streamed answer, gathered from its events into one `/v1/messages`
/// answer: each content block by its index (text, tool use with its input in
/// pieces, thinking with its signature), the stop reason and the usage.
#[derive(Default)]
struct Gathered {
    model: Option<String>,
    blocks: std::collections::BTreeMap<u64, Value>,
    /// Each block's pieces, joined as they come: its text, its thinking, its
    /// signature, its tool use's input (JSON text), by block index and field.
    pieces: std::collections::BTreeMap<(u64, &'static str), String>,
    stop_reason: Option<Value>,
    usage: Map<String, Value>,
}

impl Gathered {
    /// One event's `data`; the answer text it adds, if any.
    fn take(&mut self, data: &str) -> Result<Option<String>, CompletionError> {
        let event: Value = serde_json::from_str(data)?;
        let index = event.get("index").and_then(Value::as_u64).unwrap_or(0);
        match event.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                let message = &event["message"];
                self.model = message["model"].as_str().map(str::to_owned);
                self.take_usage(&message["usage"]);
            }
            Some("content_block_start") => {
                self.blocks.insert(index, event["content_block"].clone());
            }
            Some("content_block_delta") => {
                let delta = &event["delta"];
                match delta["type"].as_str() {
                    Some("text_delta") => {
                        let text = delta["text"].as_str().unwrap_or_default();
                        self.add(index, "text", text);
                        if !text.is_empty() {
                            return Ok(Some(text.to_owned()));
                        }
                    }
                    Some("input_json_delta") => self.add(
                        index,
                        "input",
                        delta["partial_json"].as_str().unwrap_or_default(),
                    ),
                    Some("thinking_delta") => self.add(
                        index,
                        "thinking",
                        delta["thinking"].as_str().unwrap_or_default(),
                    ),
                    // A signature may come in pieces too.
                    Some("signature_delta") => self.add(
                        index,
                        "signature",
                        delta["signature"].as_str().unwrap_or_default(),
                    ),
                    _ => {}
                }
            }
            Some("message_delta") => {
                if let Some(reason) = event["delta"].get("stop_reason") {
                    self.stop_reason = Some(reason.clone());
                }
                self.take_usage(&event["usage"]);
            }
            Some("error") => {
                return Err(CompletionError::ResponseError(format!(
                    "Anthropic API error while streaming: {}",
                    event["error"]
                )));
            }
            _ => {}
        }
        Ok(None)
    }

    fn add(&mut self, index: u64, field: &'static str, piece: &str) {
        self.pieces
            .entry((index, field))
            .or_default()
            .push_str(piece);
    }

    /// Usage the event reports: a field it leaves null keeps what was said.
    fn take_usage(&mut self, usage: &Value) {
        if let Some(usage) = usage.as_object() {
            self.usage.extend(
                usage
                    .iter()
                    .filter(|(_, value)| !value.is_null())
                    .map(|(key, value)| (key.clone(), value.clone())),
            );
        }
    }

    fn into_response(mut self) -> Value {
        for ((index, field), joined) in std::mem::take(&mut self.pieces) {
            let block = self.blocks.entry(index).or_insert_with(|| json!({}));
            block[field] = if field == "input" {
                if joined.trim().is_empty() {
                    json!({})
                } else {
                    serde_json::from_str(&joined).unwrap_or(Value::String(joined))
                }
            } else {
                // What the block's start held, and what came after it.
                let start = block[field].as_str().unwrap_or_default().to_owned();
                Value::String(start + &joined)
            };
        }
        let mut response = json!({
            "content": self.blocks.into_values().collect::<Vec<_>>(),
            "usage": Value::Object(self.usage),
        });
        if let Some(model) = self.model {
            response["model"] = json!(model);
        }
        if let Some(reason) = self.stop_reason {
            response["stop_reason"] = reason;
        }
        response
    }
}

impl AnthropicCompletionModel {
    fn prepare_http_request(
        &self,
        request: CompletionRequest,
    ) -> Result<runtara_http::RequestBuilder, CompletionError> {
        self.prepare_http_request_with(request, |_| {})
    }

    /// The request, its body changed by `adjust` (streaming asks for events).
    fn prepare_http_request_with(
        &self,
        request: CompletionRequest,
        adjust: impl FnOnce(&mut Value),
    ) -> Result<runtara_http::RequestBuilder, CompletionError> {
        let blobs = crate::documents::blob_ids(&request);
        let mut body = self.build_request_body(request)?;
        adjust(&mut body);
        let mut req = self
            .client
            .http
            .request("POST", "/v1/messages")
            .connection_id(&self.client.connection_id)
            .ai_provider(crate::provider::PROVIDER_ANTHROPIC)
            .header("Content-Type", "application/json")
            .body_json(&body)
            .blobs(blobs);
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
        crate::documents::check(crate::documents::Wire::Anthropic, &request)?;
        let messages = messages_to_anthropic(request.chat_history.iter().chain([&request.prompt]));
        if messages.is_empty() {
            return Err(CompletionError::RequestError(
                "Anthropic request requires at least one non-empty message".into(),
            ));
        }

        let settings = &request.settings;
        let thinking = settings.reasoning().and_then(|r| r.budget());
        // Thinking counts against `max_tokens`: without a limit of the
        // caller's, the answer still has the default's room after it.
        let max_tokens = request
            .max_tokens
            .unwrap_or(DEFAULT_MAX_TOKENS + thinking.unwrap_or(0));
        let mut body = json!({
            "model": self.model,
            "max_tokens": max_tokens,
            "messages": messages,
        });

        if let Some(ref preamble) = request.preamble
            && !preamble.trim().is_empty()
        {
            body["system"] = if settings.cache {
                json!([{"type": "text", "text": preamble, "cache_control": ephemeral()}])
            } else {
                json!(preamble)
            };
        }
        if let Some(temperature) = request.temperature {
            body["temperature"] = json!(temperature);
        }
        if !settings.stop.is_empty() {
            body["stop_sequences"] = json!(settings.stop);
        }
        if let Some(budget) = thinking {
            body["thinking"] = json!({"type": "enabled", "budget_tokens": budget});
        }
        // A tool choice without tools is refused: there is nothing to choose.
        if let Some(choice) = settings
            .tool_choice
            .as_ref()
            .filter(|_| !request.tools.is_empty())
        {
            body["tool_choice"] = match choice {
                ToolChoice::Auto => json!({"type": "auto"}),
                ToolChoice::Required => json!({"type": "any"}),
                ToolChoice::None => json!({"type": "none"}),
                ToolChoice::Tool(name) => json!({"type": "tool", "name": name}),
            };
        }
        if settings.cache {
            // The conversation so far: its last block ends the cached prefix.
            // A thinking block takes no breakpoint: the last block that is
            // not one does.
            if let Some(block) = body["messages"]
                .as_array_mut()
                .and_then(|messages| messages.last_mut())
                .and_then(|message| message["content"].as_array_mut())
                .and_then(|content| {
                    content.iter_mut().rev().find(|block| {
                        !matches!(
                            block["type"].as_str(),
                            Some("thinking" | "redacted_thinking")
                        )
                    })
                })
            {
                block["cache_control"] = ephemeral();
            }
        }

        let mut tools: Vec<Value> = request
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
            if settings.cache
                && let Some(last) = tools.last_mut()
            {
                last["cache_control"] = ephemeral();
            }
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
                // Thinking is not the answer, but goes back with the turn.
                Some("thinking") => contents.push(AssistantContent::Reasoning(ReasoningContent {
                    reasoning: block
                        .get("thinking")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    signature: block
                        .get("signature")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    redacted: None,
                })),
                Some("redacted_thinking") => {
                    contents.push(AssistantContent::Reasoning(ReasoningContent {
                        reasoning: String::new(),
                        signature: None,
                        redacted: block.get("data").and_then(Value::as_str).map(str::to_owned),
                    }))
                }
                _ => {}
            }
        }

        let stop_reason = resp
            .get("stop_reason")
            .and_then(Value::as_str)
            .map(StopReason::from_anthropic_or_bedrock);
        let choice = crate::completion::answer_contents(contents, stop_reason, || {
            CompletionError::ResponseError(format!(
                "Anthropic response contained neither text nor tool use (stop_reason: {})",
                resp.get("stop_reason").unwrap_or(&Value::Null)
            ))
        })?;

        let usage = resp.get("usage").map(|u| {
            let count = |key: &str| u.get(key).and_then(Value::as_u64).unwrap_or(0);
            let cache_read_tokens = count("cache_read_input_tokens");
            let cache_write_tokens = count("cache_creation_input_tokens");
            let prompt_tokens = count("input_tokens") + cache_write_tokens + cache_read_tokens;
            let completion_tokens = count("output_tokens");
            Usage {
                prompt_tokens,
                completion_tokens,
                total_tokens: prompt_tokens + completion_tokens,
                cache_read_tokens,
                cache_write_tokens,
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
            stop_reason,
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
                let content: Vec<Value> =
                    tr.content
                        .iter()
                        .filter_map(|c| match c {
                            message::ToolResultContent::Text(t) => (!t.text.is_empty())
                                .then(|| json!({"type": "text", "text": t.text})),
                            message::ToolResultContent::Document(doc) => {
                                Some(crate::documents::anthropic_block(doc))
                            }
                        })
                        .collect();
                // Text alone goes as a string; with documents, as blocks.
                let content = match content.as_slice() {
                    [] => json!(""),
                    [only] if only["type"] == "text" => only["text"].clone(),
                    _ if content.iter().all(|block| block["type"] == "text") => json!(
                        content
                            .iter()
                            .filter_map(|block| block["text"].as_str())
                            .collect::<Vec<_>>()
                            .join("\n")
                    ),
                    _ => Value::Array(content),
                };
                let mut block = json!({
                    "type": "tool_result",
                    "tool_use_id": tr.id,
                    "content": content
                });
                if tr.is_error {
                    block["is_error"] = json!(true);
                }
                blocks.push(block);
            }
            UserContent::Document(doc) => blocks.push(crate::documents::anthropic_block(doc)),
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
            AssistantContent::Reasoning(r) => match &r.redacted {
                Some(data) => blocks.push(json!({"type": "redacted_thinking", "data": data})),
                None => {
                    let mut block = json!({"type": "thinking", "thinking": r.reasoning});
                    if let Some(signature) = &r.signature {
                        block["signature"] = json!(signature);
                    }
                    blocks.push(block);
                }
            },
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
            settings: Default::default(),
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

    /// Thinking is not the answer, but is kept and sent back with the turn,
    /// signed, as Anthropic requires when the turn called tools.
    #[test]
    fn thinking_is_kept_apart_from_the_answer_and_sent_back() {
        let answered = model()
            .parse_response(json!({
                "content": [
                    {"type": "thinking", "thinking": "hmm", "signature": "sig"},
                    {"type": "text", "text": "Yes."}
                ],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 3, "output_tokens": 2}
            }))
            .unwrap();
        assert_eq!(
            crate::message::assistant_text(answered.choice.iter()).as_deref(),
            Some("Yes.")
        );
        assert_eq!(answered.stop_reason, Some(StopReason::End));

        let mut asked = request("Next?");
        asked.chat_history = vec![
            Message::user("First?"),
            Message::Assistant {
                content: answered.choice,
            },
        ];
        let body = model().build_request_body(asked).unwrap();
        assert_eq!(
            body["messages"][1]["content"][0],
            json!({"type": "thinking", "thinking": "hmm", "signature": "sig"})
        );
    }

    /// A streamed answer is gathered into the answer a whole one gives:
    /// its text in order, a tool use with its input, thinking with its
    /// signature, the stop reason and the usage.
    #[test]
    fn a_streamed_answer_is_gathered_from_its_events() {
        let mut gathered = Gathered::default();
        let mut said = String::new();
        for event in [
            json!({"type": "message_start", "message": {"model": "claude-x", "usage": {"input_tokens": 9}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": ""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "hm"}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "si"}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "g"}}),
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "Look"}}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "ing up."}}),
            json!({"type": "content_block_start", "index": 2, "content_block": {"type": "tool_use", "id": "t1", "name": "lookup", "input": {}}}),
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "{\"order\": "}}),
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "\"4711\"}"}}),
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"input_tokens": null, "output_tokens": 7}}),
            json!({"type": "message_stop"}),
        ] {
            if let Some(text) = gathered.take(&event.to_string()).unwrap() {
                said.push_str(&text);
            }
        }
        assert_eq!(said, "Looking up.");
        let answered = model().parse_response(gathered.into_response()).unwrap();
        assert_eq!(answered.stop_reason, Some(StopReason::ToolUse));
        assert_eq!(answered.usage.unwrap().total_tokens, 16);
        assert_eq!(answered.model.as_deref(), Some("claude-x"));
        let items: Vec<_> = answered.choice.iter().collect();
        assert!(
            matches!(items[0], AssistantContent::Reasoning(r) if r.signature.as_deref() == Some("sig"))
        );
        assert!(
            matches!(items[2], AssistantContent::ToolCall(c) if c.function.arguments == json!({"order": "4711"}))
        );
    }

    #[test]
    fn settings_go_where_anthropic_reads_them() {
        use crate::completion::{Reasoning, ReasoningEffort, RequestSettings};
        let mut asked = request("hi");
        asked.preamble = Some("Be brief.".into());
        asked.tools = vec![crate::types::ToolDefinition {
            name: "lookup".into(),
            description: "Look up".into(),
            parameters: json!({"type": "object"}),
        }];
        asked.settings = RequestSettings {
            tool_choice: Some(ToolChoice::Tool("lookup".into())),
            stop: vec!["END".into()],
            cache: true,
            reasoning: Some(Reasoning {
                effort: Some(ReasoningEffort::Low),
                budget_tokens: None,
            }),
        };
        let body = model().build_request_body(asked).unwrap();
        assert_eq!(
            body["tool_choice"],
            json!({"type": "tool", "name": "lookup"})
        );
        assert_eq!(body["stop_sequences"], json!(["END"]));
        assert_eq!(
            body["thinking"],
            json!({"type": "enabled", "budget_tokens": 2048})
        );
        assert_eq!(body["max_tokens"], json!(DEFAULT_MAX_TOKENS + 2048));
        assert_eq!(
            body["system"][0]["cache_control"],
            json!({"type": "ephemeral"})
        );
        assert_eq!(
            body["tools"][0]["cache_control"],
            json!({"type": "ephemeral"})
        );
        assert_eq!(
            body["messages"][0]["content"][0]["cache_control"],
            json!({"type": "ephemeral"})
        );
    }

    #[test]
    fn a_failed_tool_and_cached_tokens_are_reported() {
        let mut asked = request("");
        asked.chat_history = vec![Message::User {
            content: OneOrMany::one(UserContent::ToolResult(message::ToolResult {
                id: "c1".into(),
                content: OneOrMany::one(ToolResultContent::text("timed out")),
                is_error: true,
            })),
        }];
        let body = model().build_request_body(asked).unwrap();
        assert_eq!(body["messages"][0]["content"][0]["is_error"], json!(true));

        let answered = model()
            .parse_response(json!({
                "content": [{"type": "text", "text": "ok"}],
                "stop_reason": "max_tokens",
                "usage": {"input_tokens": 3, "cache_read_input_tokens": 100,
                          "cache_creation_input_tokens": 20, "output_tokens": 2}
            }))
            .unwrap();
        let usage = answered.usage.unwrap();
        assert_eq!(
            (
                usage.prompt_tokens,
                usage.cache_read_tokens,
                usage.cache_write_tokens
            ),
            (123, 100, 20)
        );
        assert_eq!(answered.stop_reason, Some(StopReason::MaxTokens));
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

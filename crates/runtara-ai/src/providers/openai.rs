// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! OpenAI-compatible completion provider (synchronous, ureq-based).
//!
//! Supports any API that follows the OpenAI `/v1/chat/completions` format
//! (OpenAI, Azure OpenAI, vLLM, Ollama, etc.).

use crate::completion::{
    CompletionError, CompletionModel, CompletionRequest, CompletionRequestBuilder,
    CompletionResponse, ReasoningEffort, StopReason, ToolChoice, Usage,
};
use crate::message::{self, AssistantContent, Message, UserContent};
#[cfg(test)]
use crate::one_or_many::OneOrMany;
use serde::Deserialize;
use serde_json::{Value, json};

const OPENAI_API_BASE_URL: &str = "https://api.openai.com/v1";

// ================================================================
// Client
// ================================================================

/// An OpenAI-compatible API client.
///
/// Supports two modes:
/// - **Direct**: uses `api_key` + `base_url` to call the API directly
/// - **Proxy**: uses `connection_id` header with relative paths; a proxy
///   resolves credentials and base URL from the connection
#[derive(Clone)]
pub struct Client {
    /// API key for direct mode (empty when using proxy)
    api_key: String,
    /// Base URL for direct mode (empty when using proxy)
    base_url: String,
    /// Connection ID for proxy mode (empty when using direct)
    connection_id: String,
    http: runtara_http::HttpClient,
}

impl Client {
    /// Create a client pointing at the official OpenAI API (direct mode).
    pub fn new(api_key: &str) -> Self {
        Self::from_url(api_key, OPENAI_API_BASE_URL)
    }

    /// Create a client pointing at a custom base URL (direct mode).
    pub fn from_url(api_key: &str, base_url: &str) -> Self {
        Self {
            api_key: api_key.to_string(),
            base_url: base_url.trim_end_matches('/').to_string(),
            connection_id: String::new(),
            http: runtara_http::HttpClient::new(),
        }
    }

    /// Create a client that uses the proxy pattern (connection_id header + relative paths).
    pub fn from_connection_id(connection_id: &str) -> Self {
        Self {
            api_key: String::new(),
            base_url: String::new(),
            connection_id: connection_id.to_string(),
            http: runtara_http::HttpClient::new(),
        }
    }

    /// Whether this client uses the proxy pattern.
    fn uses_proxy(&self) -> bool {
        !self.connection_id.is_empty()
    }

    /// Get a completion model handle for the given model ID.
    pub fn completion_model(&self, model: &str) -> OpenAICompletionModel {
        OpenAICompletionModel {
            client: self.clone(),
            model: model.to_string(),
            openai_api: false,
            timeout_ms: None,
        }
    }
}

// ================================================================
// CompletionModel impl
// ================================================================

/// A handle to a specific OpenAI model.
#[derive(Clone)]
pub struct OpenAICompletionModel {
    client: Client,
    model: String,
    /// OpenAI's own API: its models take `max_completion_tokens`, and its
    /// newer ones refuse `max_tokens`. Other APIs of the protocol (Mistral,
    /// a local server) take `max_tokens`.
    openai_api: bool,
    /// Per-request outbound-HTTP timeout in milliseconds. `None` leaves the
    /// request unbounded client-side (the proxy applies its own default).
    timeout_ms: Option<u64>,
}

impl CompletionModel for OpenAICompletionModel {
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
        let stops = !request.settings.stop.is_empty();
        let req = self.prepare_http_request(request)?;
        let response = if self.client.uses_proxy() {
            req.call_agent()
        } else {
            req.call()
        }
        .map_err(|e| CompletionError::HttpError(e.to_string()))?;
        self.finish_http_response_for(response, stops)
    }

    fn completion_async(
        &self,
        request: CompletionRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<CompletionResponse, CompletionError>> + '_>,
    > {
        Box::pin(async move {
            let stops = !request.settings.stop.is_empty();
            let req = self.prepare_http_request(request)?;
            let response = if self.client.uses_proxy() {
                req.call_agent_async().await
            } else {
                req.call_async().await
            }
            .map_err(|e| CompletionError::HttpError(e.to_string()))?;
            self.finish_http_response_for(response, stops)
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
            let stops = !request.settings.stop.is_empty();
            let blobs = crate::documents::blob_ids(&request);
            let mut body = self.build_request_body(request)?;
            body["stream"] = json!(true);
            body["stream_options"] = json!({"include_usage": true});
            let mut response = self
                .http_request(body)
                .blobs(blobs)
                .call_streamed_async()
                .await
                .map_err(|e| CompletionError::HttpError(e.to_string()))?;
            // An error, or an API that answered whole: read as unstreamed.
            if response.status >= 400 || !super::sse::is_event_stream(&response.headers) {
                return self.finish_http_response_for(super::sse::whole(response).await?, stops);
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
            self.parse_response_for(gathered.into_response(), stops)
        })
    }
}

/// A streamed answer, gathered from its events: the text, each tool call by
/// its index, and the usage the last event reports.
#[derive(Default)]
struct Gathered {
    model: Option<String>,
    finish_reason: Option<String>,
    text: String,
    tool_calls: Vec<ApiToolCall>,
    usage: Option<ApiUsage>,
}

impl Gathered {
    /// One event's `data`; the text it adds, if any.
    fn take(&mut self, data: &str) -> Result<Option<String>, CompletionError> {
        if data.trim() == "[DONE]" {
            return Ok(None);
        }
        let event: Value = serde_json::from_str(data)?;
        if let Some(error) = event.get("error").filter(|error| !error.is_null()) {
            return Err(CompletionError::ResponseError(format!(
                "OpenAI API error while streaming: {error}"
            )));
        }
        if let Some(model) = event
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|model| !model.is_empty())
        {
            self.model = Some(model.to_owned());
        }
        if let Some(usage) = event.get("usage").filter(|usage| !usage.is_null()) {
            self.usage = Some(serde_json::from_value(usage.clone())?);
        }
        if let Some(reason) = event
            .pointer("/choices/0/finish_reason")
            .and_then(Value::as_str)
        {
            self.finish_reason = Some(reason.to_owned());
        }
        let Some(delta) = event.pointer("/choices/0/delta") else {
            return Ok(None);
        };
        for call in delta
            .get("tool_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            while self.tool_calls.len() <= index {
                self.tool_calls.push(ApiToolCall {
                    id: None,
                    function: ApiFunction {
                        name: String::new(),
                        arguments: String::new(),
                    },
                });
            }
            let gathered = &mut self.tool_calls[index];
            if let Some(id) = call.get("id").and_then(Value::as_str) {
                gathered.id = Some(id.to_owned());
            }
            if let Some(name) = call.pointer("/function/name").and_then(Value::as_str) {
                gathered.function.name.push_str(name);
            }
            if let Some(arguments) = call.pointer("/function/arguments").and_then(Value::as_str) {
                gathered.function.arguments.push_str(arguments);
            }
        }
        match delta.get("content").and_then(text_of) {
            Some(text) if !text.is_empty() => {
                self.text.push_str(&text);
                Ok(Some(text))
            }
            _ => Ok(None),
        }
    }

    fn into_response(self) -> ApiCompletionResponse {
        ApiCompletionResponse {
            model: self.model,
            choices: vec![ApiChoice {
                finish_reason: self.finish_reason,
                message: ApiMessage {
                    content: (!self.text.is_empty()).then_some(self.text),
                    tool_calls: (!self.tool_calls.is_empty()).then_some(self.tool_calls),
                },
            }],
            usage: self.usage,
        }
    }
}

impl OpenAICompletionModel {
    /// Say that this is OpenAI's own API, not another of its protocol.
    pub fn on_openai_api(mut self, yes: bool) -> Self {
        self.openai_api = yes;
        self
    }

    fn max_tokens_field(&self) -> &'static str {
        if self.openai_api {
            "max_completion_tokens"
        } else {
            "max_tokens"
        }
    }

    fn prepare_http_request(
        &self,
        request: CompletionRequest,
    ) -> Result<runtara_http::RequestBuilder, CompletionError> {
        let blobs = crate::documents::blob_ids(&request);
        Ok(self
            .http_request(self.build_request_body(request)?)
            .blobs(blobs))
    }

    fn http_request(&self, body: Value) -> runtara_http::RequestBuilder {
        if self.client.uses_proxy() {
            // Proxy mode: relative path + connection_id header
            let mut req = self
                .client
                .http
                .request("POST", "/v1/chat/completions")
                .connection_id(&self.client.connection_id)
                .ai_provider(crate::provider::PROVIDER_OPENAI)
                .header("Content-Type", "application/json")
                .body_json(&body);
            if let Some(ms) = self.timeout_ms {
                req = req.timeout(std::time::Duration::from_millis(ms));
            }
            req
        } else {
            // Direct mode: full URL + API key
            let url = format!("{}/chat/completions", self.client.base_url);
            let mut req = self
                .client
                .http
                .request("POST", &url)
                .header("Authorization", &format!("Bearer {}", self.client.api_key))
                .header("Content-Type", "application/json")
                .body_json(&body);
            if let Some(ms) = self.timeout_ms {
                req = req.timeout(std::time::Duration::from_millis(ms));
            }
            req
        }
    }

    #[cfg(test)]
    pub(crate) fn finish_http_response(
        &self,
        response: runtara_http::HttpResponse,
    ) -> Result<CompletionResponse, CompletionError> {
        self.finish_http_response_for(response, false)
    }

    /// As [`Self::finish_http_response`], for a request that `stops` on
    /// stop sequences of its own.
    fn finish_http_response_for(
        &self,
        response: runtara_http::HttpResponse,
        stops: bool,
    ) -> Result<CompletionResponse, CompletionError> {
        if response.status >= 400 {
            let error_body = String::from_utf8_lossy(&response.body).to_string();
            #[cfg(feature = "tracing")]
            tracing::error!(
                target: "runtara_ai",
                status = response.status,
                body = %error_body,
                "OpenAI API error"
            );
            return Err(CompletionError::from_http_status(
                "OpenAI API",
                response.status,
                &response.headers,
                &error_body,
            ));
        }

        let response_text = response.into_string().map_err(|e| {
            CompletionError::HttpError(format!("Failed to read response body: {e}"))
        })?;

        #[cfg(feature = "tracing")]
        tracing::debug!(target: "runtara_ai", "OpenAI raw response: {}", response_text);

        let api_resp: ApiCompletionResponse = serde_json::from_str(&response_text)?;

        self.parse_response_for(api_resp, stops)
    }

    /// Build the JSON body for the OpenAI `/chat/completions` endpoint.
    pub(crate) fn build_request_body(
        &self,
        request: CompletionRequest,
    ) -> Result<Value, CompletionError> {
        let wire = if self.openai_api {
            crate::documents::Wire::OpenAi
        } else {
            crate::documents::Wire::OpenAiCompatible
        };
        crate::documents::check(wire, &request)?;
        // Assemble the `messages` array.
        let mut messages: Vec<Value> = Vec::new();

        // System / preamble
        if let Some(ref preamble) = request.preamble {
            messages.push(json!({
                "role": "system",
                "content": preamble,
            }));
        }

        // Chat history
        for msg in &request.chat_history {
            messages.extend(message_to_openai(msg));
        }

        // User prompt (last)
        messages.extend(message_to_openai(&request.prompt));
        let messages = tool_results_together(messages);

        let mut body = json!({
            "model": self.model,
            "messages": messages,
        });

        // Tools
        if !request.tools.is_empty() {
            let tools: Vec<Value> = request
                .tools
                .iter()
                .map(|td| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": td.name,
                            "description": td.description,
                            "parameters": td.parameters,
                        }
                    })
                })
                .collect();
            body["tools"] = Value::Array(tools);
            body["tool_choice"] = json!("auto");
        }
        let settings = &request.settings;
        // A tool choice without tools is refused: there is nothing to choose.
        if let Some(choice) = settings
            .tool_choice
            .as_ref()
            .filter(|_| !request.tools.is_empty())
        {
            body["tool_choice"] = match choice {
                ToolChoice::Auto => json!("auto"),
                ToolChoice::Required => json!("required"),
                ToolChoice::None => json!("none"),
                ToolChoice::Tool(name) => json!({"type": "function", "function": {"name": name}}),
            };
        }
        if !settings.stop.is_empty() {
            body["stop"] = json!(settings.stop);
        }
        // OpenAI's protocol has an effort, not a budget: a budget alone is
        // taken as the effort nearest to it.
        if let Some(reasoning) = settings.reasoning() {
            let effort = reasoning.effort.unwrap_or(match reasoning.budget_tokens {
                Some(budget) if budget < 4_096 => ReasoningEffort::Low,
                Some(budget) if budget < 16_384 => ReasoningEffort::Medium,
                Some(_) => ReasoningEffort::High,
                None => ReasoningEffort::Medium,
            });
            body["reasoning_effort"] = json!(effort.as_str());
        }

        // What the caller asks for is sent as asked: a model that does not
        // take it (OpenAI's reasoning models and a temperature) refuses the
        // call, and says so.
        if let Some(temp) = request.temperature {
            body["temperature"] = json!(temp);
        }
        if let Some(mt) = request.max_tokens {
            body[self.max_tokens_field()] = json!(mt);
        }

        // Additional params (shallow merge)
        if let Some(Value::Object(map)) = request.additional_params
            && let Value::Object(ref mut body_map) = body
        {
            for (k, v) in map {
                body_map.insert(k, v);
            }
        }

        Ok(body)
    }

    /// Parse a raw `/chat/completions` answer.
    #[cfg(test)]
    pub(crate) fn parse_json(&self, resp: Value) -> Result<CompletionResponse, CompletionError> {
        self.parse_response(serde_json::from_value(resp)?)
    }

    /// Parse a raw answer to a request that does, or does not, stop on stop
    /// sequences.
    #[cfg(test)]
    pub(crate) fn parse_response_for_test(
        &self,
        resp: Value,
        stops: bool,
    ) -> Result<CompletionResponse, CompletionError> {
        self.parse_response_for(serde_json::from_value(resp)?, stops)
    }

    /// Parse the OpenAI response into our `CompletionResponse`.
    #[cfg(test)]
    fn parse_response(
        &self,
        resp: ApiCompletionResponse,
    ) -> Result<CompletionResponse, CompletionError> {
        self.parse_response_for(resp, false)
    }

    /// As [`Self::parse_response`], for a request that `stops` on stop
    /// sequences of its own: OpenAI's protocol says `stop` for those as for
    /// an answer's end, and an empty answer that ends so is one a stop
    /// sequence cut before it began.
    fn parse_response_for(
        &self,
        resp: ApiCompletionResponse,
        stops: bool,
    ) -> Result<CompletionResponse, CompletionError> {
        let choice = resp.choices.first().ok_or_else(|| {
            CompletionError::ResponseError("Response contained no choices".into())
        })?;
        let calls = choice
            .message
            .tool_calls
            .as_ref()
            .is_some_and(|c| !c.is_empty());
        let empty = !calls && choice.message.content.as_deref().is_none_or(str::is_empty);
        let stop_reason = choice.finish_reason.as_deref().map(|reason| {
            let reason = StopReason::from_openai(reason).with_tool_calls(calls);
            if stops && empty && reason == StopReason::End {
                StopReason::StopSequence
            } else {
                reason
            }
        });

        let mut contents: Vec<AssistantContent> = Vec::new();

        // Text content
        if let Some(ref text) = choice.message.content
            && !text.is_empty()
        {
            contents.push(AssistantContent::text(text));
        }

        // Tool calls. Some OpenAI-compatible APIs send none or an empty id:
        // each call then gets one of its own, unique within the answer, so
        // its result can be matched to it.
        if let Some(ref tool_calls) = choice.message.tool_calls {
            for (index, tc) in tool_calls.iter().enumerate() {
                let id = tc
                    .id
                    .as_deref()
                    .filter(|id| !id.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("call_{index}"));
                let arguments: serde_json::Value = serde_json::from_str(&tc.function.arguments)
                    .unwrap_or_else(|_| {
                        // If arguments isn't valid JSON, wrap as string
                        Value::String(tc.function.arguments.clone())
                    });
                contents.push(AssistantContent::tool_call(
                    &id,
                    &tc.function.name,
                    arguments,
                ));
            }
        }

        let choice = crate::completion::answer_contents(contents, stop_reason, || {
            CompletionError::ResponseError("Response contained neither text nor tool calls".into())
        })?;

        let usage = resp.usage.map(|u| Usage {
            prompt_tokens: u.prompt_tokens,
            completion_tokens: u.completion_tokens.unwrap_or(0),
            total_tokens: u.total_tokens,
            // OpenAI caches on its own, and says what it served.
            cache_read_tokens: u
                .prompt_tokens_details
                .and_then(|details| details.cached_tokens)
                .unwrap_or(0),
            cache_write_tokens: 0,
        });

        let model = resp
            .model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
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
// OpenAI API wire types
// ================================================================

#[derive(Debug, Deserialize)]
struct ApiCompletionResponse {
    #[serde(default)]
    model: Option<String>,
    choices: Vec<ApiChoice>,
    usage: Option<ApiUsage>,
}

#[derive(Debug, Deserialize)]
struct ApiChoice {
    message: ApiMessage,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ApiMessage {
    #[serde(default, deserialize_with = "content_text")]
    content: Option<String>,
    tool_calls: Option<Vec<ApiToolCall>>,
}

/// A message's text: a string, or (Mistral, other OpenAI-compatible APIs) a
/// list of content chunks whose text chunks are joined. Other chunks
/// (reasoning, references) are not the answer.
fn text_of(content: &Value) -> Option<String> {
    match content {
        Value::String(text) => Some(text.clone()),
        Value::Array(chunks) => {
            let text: Vec<&str> = chunks
                .iter()
                .filter(|chunk| chunk["type"] == "text")
                .filter_map(|chunk| chunk["text"].as_str())
                .collect();
            (!text.is_empty()).then(|| text.concat())
        }
        _ => None,
    }
}

fn content_text<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<Value>::deserialize(deserializer)?.and_then(|content| text_of(&content)))
}

#[derive(Debug, Deserialize)]
struct ApiToolCall {
    #[serde(default)]
    id: Option<String>,
    function: ApiFunction,
}

#[derive(Debug, Deserialize)]
struct ApiFunction {
    name: String,
    arguments: String,
}

#[derive(Debug, Deserialize)]
struct ApiPromptTokensDetails {
    #[serde(default)]
    cached_tokens: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct ApiUsage {
    prompt_tokens: u64,
    completion_tokens: Option<u64>,
    total_tokens: u64,
    #[serde(default)]
    prompt_tokens_details: Option<ApiPromptTokensDetails>,
}

// ================================================================
// Message conversion: our types → OpenAI JSON
// ================================================================

/// Convert one of our `Message` values into one or more OpenAI message
/// JSON objects. A single `Message::User` with tool results expands into
/// Marks, until [`tool_results_together`] takes it out, the user message
/// that carries the documents tools returned.
const RETURNED: &str = "__runtara_returned_documents";

/// The conversation with each run of tool messages unbroken: OpenAI refuses
/// a user message between the answers to one turn's calls, so the documents
/// tools returned follow the last of them, in one message.
fn tool_results_together(messages: Vec<Value>) -> Vec<Value> {
    fn flush(out: &mut Vec<Value>, held: &mut Vec<Value>) {
        if held.is_empty() {
            return;
        }
        let mut content = vec![json!({
            "type": "text",
            "text": "The documents the tools returned:",
        })];
        for message in held.drain(..) {
            if let Some(parts) = message["content"].as_array() {
                content.extend(parts.iter().skip(1).cloned());
            }
        }
        out.push(json!({ "role": "user", "content": content }));
    }
    let mut out: Vec<Value> = Vec::with_capacity(messages.len());
    let mut held: Vec<Value> = Vec::new();
    for message in messages {
        if message.get(RETURNED).is_some() {
            held.push(message);
        } else if message["role"] == "tool" {
            out.push(message);
        } else {
            flush(&mut out, &mut held);
            out.push(message);
        }
    }
    flush(&mut out, &mut held);
    out
}

/// multiple `role: "tool"` messages.
fn message_to_openai(msg: &Message) -> Vec<Value> {
    match msg {
        Message::User { content } => {
            // Separate tool results from other content.
            let mut tool_results: Vec<Value> = Vec::new();
            let mut text_parts: Vec<Value> = Vec::new();
            // A tool message carries only text: the documents a tool
            // returned follow the results, in a message of their own.
            let mut returned: Vec<Value> = Vec::new();

            for item in content.iter() {
                match item {
                    UserContent::ToolResult(tr) => {
                        // Each tool result becomes a separate `role: "tool"` message.
                        let text = tr
                            .content
                            .iter()
                            .filter_map(|c| match c {
                                message::ToolResultContent::Text(t) => Some(t.text.clone()),
                                message::ToolResultContent::Document(doc) => {
                                    returned.push(crate::documents::openai_part(doc));
                                    None
                                }
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        // OpenAI's protocol has no mark for a failed tool:
                        // its answer says so.
                        let text = if tr.is_error {
                            format!("The tool failed: {text}")
                        } else {
                            text
                        };
                        tool_results.push(json!({
                            "role": "tool",
                            "tool_call_id": tr.id,
                            "content": text,
                        }));
                    }
                    // Blank text is no message: a later turn's empty prompt
                    // is left out, as the other providers leave it.
                    UserContent::Text(t) if t.text.trim().is_empty() => {}
                    UserContent::Text(t) => {
                        text_parts.push(json!({
                            "type": "text",
                            "text": t.text,
                        }));
                    }
                    UserContent::Document(doc) => {
                        text_parts.push(crate::documents::openai_part(doc));
                    }
                }
            }

            let mut out = Vec::new();

            // If there are plain text parts, emit a user message.
            if !text_parts.is_empty() {
                if text_parts.len() == 1
                    && let Some(Value::Object(map)) = text_parts.first()
                    && let Some(Value::String(s)) = map.get("text")
                {
                    out.push(json!({
                        "role": "user",
                        "content": s,
                    }));
                } else {
                    out.push(json!({
                        "role": "user",
                        "content": text_parts,
                    }));
                }
            }

            // Tool results come after (or stand alone).
            out.extend(tool_results);
            if !returned.is_empty() {
                let mut content = vec![json!({
                    "type": "text",
                    "text": "The documents the tools returned:",
                })];
                content.extend(returned);
                out.push(json!({ "role": "user", "content": content, RETURNED: true }));
            }
            out
        }
        Message::Assistant { content } => {
            let mut text_parts: Vec<String> = Vec::new();
            let mut tool_calls: Vec<Value> = Vec::new();

            for item in content.iter() {
                match item {
                    AssistantContent::Text(t) => {
                        text_parts.push(t.text.clone());
                    }
                    // OpenAI's protocol takes no thinking back.
                    AssistantContent::Reasoning(_) => {}
                    AssistantContent::ToolCall(tc) => {
                        let args = match &tc.function.arguments {
                            Value::String(s) => s.clone(),
                            other => serde_json::to_string(other).unwrap_or_default(),
                        };
                        tool_calls.push(json!({
                            "id": tc.id,
                            "type": "function",
                            "function": {
                                "name": tc.function.name,
                                "arguments": args,
                            }
                        }));
                    }
                }
            }

            let text = if text_parts.is_empty() {
                Value::Null
            } else {
                Value::String(text_parts.join(""))
            };

            let mut msg = json!({
                "role": "assistant",
                "content": text,
            });

            if !tool_calls.is_empty() {
                msg["tool_calls"] = Value::Array(tool_calls);
            }

            vec![msg]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ToolDefinition;

    #[test]
    fn a_streamed_answer_is_gathered_from_its_events() {
        let mut gathered = Gathered::default();
        let events = [
            r#"{"choices":[{"delta":{"role":"assistant","content":""}}]}"#,
            r#"{"choices":[{"delta":{"content":"Checking"}}]}"#,
            r#"{"choices":[{"delta":{"content":" now."}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"lookup","arguments":""}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"sku\":"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"A1\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":null}"#,
            r#"{"choices":[],"usage":{"prompt_tokens":9,"completion_tokens":4,"total_tokens":13}}"#,
            "[DONE]",
        ];
        let mut said = Vec::new();
        for event in events {
            said.extend(gathered.take(event).unwrap());
        }
        assert_eq!(said, ["Checking", " now."]);
        let model = Client::new("k").completion_model("gpt-4o");
        let response = model.parse_response(gathered.into_response()).unwrap();
        let choice: Vec<_> = response.choice.iter().cloned().collect();
        assert_eq!(choice.len(), 2);
        assert_eq!(
            crate::message::assistant_text(choice.iter()).as_deref(),
            Some("Checking now.")
        );
        let AssistantContent::ToolCall(call) = &choice[1] else {
            panic!("{choice:?}")
        };
        assert_eq!(call.id, "call_1");
        assert_eq!(call.function.name, "lookup");
        assert_eq!(call.function.arguments, json!({"sku": "A1"}));
        assert_eq!(response.usage.unwrap().total_tokens, 13);
    }

    #[test]
    fn an_answer_in_content_chunks_is_its_text_chunks() {
        let model = Client::new("k").completion_model("mistral-large-latest");
        let response = model
            .parse_json(json!({
                "choices": [{"message": {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": [{"type": "text", "text": "hmm"}]},
                    {"type": "text", "text": "Wawel "},
                    {"type": "text", "text": "order desk"}
                ]}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 5, "completion_tokens": 3, "total_tokens": 8}
            }))
            .unwrap();
        let choice: Vec<_> = response.choice.iter().cloned().collect();
        assert_eq!(
            crate::message::assistant_text(choice.iter()).as_deref(),
            Some("Wawel order desk")
        );

        // Streamed: a reasoning piece says nothing, and is not the answer.
        let mut gathered = Gathered::default();
        let thinking = r#"{"choices":[{"delta":{"content":[{"type":"thinking","thinking":[{"type":"text","text":"The user"}]}]}}]}"#;
        assert_eq!(gathered.take(thinking).unwrap(), None);
        let said = gathered
            .take(r#"{"choices":[{"delta":{"content":[{"type":"text","text":"Hi"}]}}]}"#)
            .unwrap();
        assert_eq!(said.as_deref(), Some("Hi"));
        assert_eq!(gathered.text, "Hi");
    }

    #[test]
    fn an_error_in_the_stream_fails_the_call() {
        let error = Gathered::default()
            .take(r#"{"error":{"message":"overloaded"}}"#)
            .unwrap_err();
        assert!(error.to_string().contains("overloaded"), "{error}");
    }

    #[test]
    fn a_streamed_call_asks_to_stream_and_hands_on_the_text() {
        use super::super::sse::stand_in;
        let (base, served) = stand_in::serve(
            "text/event-stream",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n\
             data: [DONE]\n\n",
        );
        let model = Client::from_url("k", &base).completion_model("gpt-4o");
        let mut kept = stand_in::Kept::default();
        let request = model.completion_request(Message::user("hi")).build();
        let response = stand_in::wait(model.completion_streamed(request, &mut kept)).unwrap();
        assert_eq!(
            crate::message::assistant_text(response.choice.iter()).as_deref(),
            Some("Hello")
        );
        // The native client reads an answer whole: one piece here.
        assert_eq!(kept.0.concat(), "Hello");
        let asked = served.join().unwrap();
        assert!(asked.contains("\"stream\":true"), "{asked}");
        assert!(asked.contains("\"include_usage\":true"), "{asked}");
    }

    #[test]
    fn a_streamed_call_answered_whole_is_read_whole() {
        use super::super::sse::stand_in;
        let (base, _served) = stand_in::serve(
            "application/json",
            r#"{"choices":[{"message":{"content":"Whole"}}]}"#,
        );
        let model = Client::from_url("k", &base).completion_model("gpt-4o");
        let mut kept = stand_in::Kept::default();
        let request = model.completion_request(Message::user("hi")).build();
        let response = stand_in::wait(model.completion_streamed(request, &mut kept)).unwrap();
        assert_eq!(
            crate::message::assistant_text(response.choice.iter()).as_deref(),
            Some("Whole")
        );
        assert!(kept.0.is_empty(), "{:?}", kept.0);
    }

    #[test]
    fn test_message_to_openai_user_text() {
        let msg = Message::user("hello");
        let json_msgs = message_to_openai(&msg);
        assert_eq!(json_msgs.len(), 1);
        assert_eq!(json_msgs[0]["role"], "user");
        assert_eq!(json_msgs[0]["content"], "hello");
    }

    #[test]
    fn test_message_to_openai_tool_result() {
        let msg = Message::User {
            content: OneOrMany::one(UserContent::tool_result(
                "call_123",
                OneOrMany::one(message::ToolResultContent::text("result")),
            )),
        };
        let json_msgs = message_to_openai(&msg);
        assert_eq!(json_msgs.len(), 1);
        assert_eq!(json_msgs[0]["role"], "tool");
        assert_eq!(json_msgs[0]["tool_call_id"], "call_123");
        assert_eq!(json_msgs[0]["content"], "result");
    }

    #[test]
    fn test_message_to_openai_assistant_with_tool_calls() {
        let msg = Message::Assistant {
            content: OneOrMany::many(vec![
                AssistantContent::text("thinking"),
                AssistantContent::tool_call("call_1", "search", json!({"q": "test"})),
            ])
            .unwrap(),
        };
        let json_msgs = message_to_openai(&msg);
        assert_eq!(json_msgs.len(), 1);
        assert_eq!(json_msgs[0]["role"], "assistant");
        assert_eq!(json_msgs[0]["content"], "thinking");
        assert!(json_msgs[0]["tool_calls"].is_array());
        assert_eq!(json_msgs[0]["tool_calls"][0]["function"]["name"], "search");
    }

    /// OpenAI's own API takes `max_completion_tokens` of every model (its
    /// newer ones refuse `max_tokens`); another API of the protocol takes
    /// `max_tokens`.
    #[test]
    fn the_token_limit_goes_where_the_api_takes_it() {
        let request = || {
            CompletionRequestBuilder::new(Message::user("hi"))
                .max_tokens(100)
                .build()
        };
        let openai = Client::new("k")
            .completion_model("gpt-5.5")
            .on_openai_api(true);
        let body = openai.build_request_body(request()).unwrap();
        assert_eq!(body["max_completion_tokens"], 100);
        assert!(body.get("max_tokens").is_none());

        let mistral = Client::new("k").completion_model("mistral-large-latest");
        let body = mistral.build_request_body(request()).unwrap();
        assert_eq!(body["max_tokens"], 100);
        assert!(body.get("max_completion_tokens").is_none());
    }

    /// A temperature is sent as asked, and none when none is asked: the
    /// model's default, the one a reasoning model takes.
    #[test]
    fn a_temperature_is_sent_only_when_asked() {
        let model = Client::new("k")
            .completion_model("o3-mini")
            .on_openai_api(true);
        let asked = CompletionRequestBuilder::new(Message::user("hi"))
            .temperature(0.7)
            .build();
        assert_eq!(model.build_request_body(asked).unwrap()["temperature"], 0.7);
        let none = CompletionRequestBuilder::new(Message::user("hi")).build();
        assert!(
            model
                .build_request_body(none)
                .unwrap()
                .get("temperature")
                .is_none()
        );
    }

    #[test]
    fn test_tool_definition_serialization() {
        let td = ToolDefinition {
            name: "my_tool".into(),
            description: "Does stuff".into(),
            parameters: json!({"type": "object", "properties": {"x": {"type": "string"}}}),
        };
        let openai_tool = json!({
            "type": "function",
            "function": {
                "name": td.name,
                "description": td.description,
                "parameters": td.parameters,
            }
        });
        assert_eq!(openai_tool["type"], "function");
        assert_eq!(openai_tool["function"]["name"], "my_tool");
    }

    #[test]
    fn model_is_captured_from_response_streaming_or_requested_fallback() {
        let model = Client::new("k").completion_model("gpt-4o");

        let from_resp = model
            .parse_json(json!({
                "model": "gpt-4o-2024-08-06",
                "choices": [{"message": {"role": "assistant", "content": "hi"}}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            }))
            .unwrap();
        assert_eq!(from_resp.model.as_deref(), Some("gpt-4o-2024-08-06"));

        let fallback = model
            .parse_json(json!({
                "choices": [{"message": {"role": "assistant", "content": "hi"}}]
            }))
            .unwrap();
        assert_eq!(fallback.model.as_deref(), Some("gpt-4o"));

        let mut gathered = Gathered::default();
        gathered
            .take(r#"{"model":"gpt-4o-mini-2024-07-18","choices":[{"delta":{"content":"ok"}}]}"#)
            .unwrap();
        let streamed = model.parse_response(gathered.into_response()).unwrap();
        assert_eq!(streamed.model.as_deref(), Some("gpt-4o-mini-2024-07-18"));
    }
}

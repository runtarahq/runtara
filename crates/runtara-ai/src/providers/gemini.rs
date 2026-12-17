// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Google Gemini `generateContent` provider.
//!
//! Requests go through Runtara's HTTP proxy: the workflow binary only sends a
//! connection id, and the proxy adds the API key and pins the host. Paths are
//! relative to the connection's base URL, which already names the API version.

use crate::completion::{
    CompletionError, CompletionModel, CompletionRequest, CompletionRequestBuilder,
    CompletionResponse, StopReason, ToolChoice, Usage,
};
use crate::defaults::DEFAULT_GEMINI_MODEL;
use crate::message::{self, AssistantContent, Message, UserContent};
#[cfg(test)]
use crate::one_or_many::OneOrMany;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

/// Gemini may omit a function call's id. Calls without one get an id with this
/// prefix for the tool loop, and it is never sent back to Gemini.
const GENERATED_ID_PREFIX: &str = "gemini_call_";

/// Google's documented value for a function call that has no signature of its
/// own, such as one in a history written by another provider. Gemini 3 models
/// reject the first call of a step without a signature.
const UNSIGNED_CALL_SIGNATURE: &str = "skip_thought_signature_validator";

// ================================================================
// Client
// ================================================================

#[derive(Clone)]
pub struct Client {
    connection_id: String,
    http: runtara_http::HttpClient,
}

impl Client {
    /// Create a Gemini client that uses the proxy pattern.
    pub fn from_connection_id(connection_id: &str) -> Self {
        Self {
            connection_id: connection_id.to_string(),
            http: runtara_http::HttpClient::new(),
        }
    }

    /// Get a completion model handle for the given Gemini model id.
    pub fn completion_model(&self, model: Option<&str>) -> GeminiCompletionModel {
        GeminiCompletionModel {
            client: self.clone(),
            model: model.unwrap_or(DEFAULT_GEMINI_MODEL).to_string(),
            timeout_ms: None,
        }
    }
}

// ================================================================
// CompletionModel impl
// ================================================================

#[derive(Clone)]
pub struct GeminiCompletionModel {
    client: Client,
    model: String,
    /// Per-request outbound-HTTP timeout in milliseconds. `None` leaves the
    /// request unbounded client-side (the proxy applies its own default).
    timeout_ms: Option<u64>,
}

impl CompletionModel for GeminiCompletionModel {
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
        let response = self
            .prepare_http_request(request)?
            .call_agent()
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
            let response = self
                .prepare_http_request(request)?
                .call_agent_async()
                .await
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
            let mut response = self
                .http_request(
                    self.build_request_body(request)?,
                    "streamGenerateContent?alt=sse",
                )
                .blobs(blobs)
                .call_streamed_async()
                .await
                .map_err(|e| CompletionError::HttpError(e.to_string()))?;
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

/// A streamed answer, gathered from its events into one `generateContent`
/// answer: each event carries the next parts, and the last the finish reason
/// and the usage.
#[derive(Default)]
struct Gathered {
    parts: Vec<Value>,
    /// The fields of the latest event that has them.
    last: Map<String, Value>,
    finish: Map<String, Value>,
}

impl Gathered {
    /// One event's `data`; the answer text it adds, if any.
    fn take(&mut self, data: &str) -> Result<Option<String>, CompletionError> {
        let event: Value = serde_json::from_str(data)?;
        if let Some(error) = event.get("error") {
            return Err(CompletionError::ResponseError(format!(
                "Gemini API error while streaming: {error}"
            )));
        }
        for field in ["promptFeedback", "usageMetadata", "modelVersion"] {
            if let Some(value) = event.get(field) {
                self.last.insert(field.to_owned(), value.clone());
            }
        }
        let Some(candidate) = event.pointer("/candidates/0") else {
            return Ok(None);
        };
        for field in ["finishReason", "finishMessage"] {
            if let Some(value) = candidate.get(field) {
                self.finish.insert(field.to_owned(), value.clone());
            }
        }
        let mut said = String::new();
        for part in candidate
            .pointer("/content/parts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let thought = part.get("thought").and_then(Value::as_bool) == Some(true);
            let plain_text = part
                .get("text")
                .and_then(Value::as_str)
                .filter(|_| part.as_object().is_some_and(|fields| fields.len() == 1));
            if !thought && let Some(text) = part.get("text").and_then(Value::as_str) {
                said.push_str(text);
            }
            // Unsigned text continues the text before it; any other part stays
            // its own, as Google rules out merging a signed part.
            match (plain_text, self.parts.last_mut()) {
                (Some(text), Some(Value::Object(last)))
                    if last.len() == 1 && last.get("text").is_some_and(Value::is_string) =>
                {
                    let joined = format!("{}{text}", last["text"].as_str().unwrap_or_default());
                    last.insert("text".to_owned(), Value::String(joined));
                }
                _ => self.parts.push(part.clone()),
            }
        }
        Ok((!said.is_empty()).then_some(said))
    }

    fn into_response(self) -> Value {
        let mut candidate = self.finish;
        candidate.insert(
            "content".to_owned(),
            json!({"role": "model", "parts": self.parts}),
        );
        let mut response = self.last;
        response.insert("candidates".to_owned(), json!([candidate]));
        Value::Object(response)
    }
}

impl GeminiCompletionModel {
    fn prepare_http_request(
        &self,
        request: CompletionRequest,
    ) -> Result<runtara_http::RequestBuilder, CompletionError> {
        let blobs = crate::documents::blob_ids(&request);
        Ok(self
            .http_request(self.build_request_body(request)?, "generateContent")
            .blobs(blobs))
    }

    fn http_request(&self, body: Value, method: &str) -> runtara_http::RequestBuilder {
        let model = self.model.strip_prefix("models/").unwrap_or(&self.model);
        let path = format!("/models/{model}:{method}");

        let mut req = self
            .client
            .http
            .request("POST", &path)
            .connection_id(&self.client.connection_id)
            .ai_provider(crate::provider::PROVIDER_GEMINI)
            .header("Content-Type", "application/json")
            .body_json(&body);
        if let Some(ms) = self.timeout_ms {
            req = req.timeout(std::time::Duration::from_millis(ms));
        }
        req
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
                "Gemini API error"
            );
            return Err(CompletionError::from_http_status(
                "Gemini API",
                response.status,
                &response.headers,
                &error_body,
            ));
        }

        let response_text = response.into_string().map_err(|e| {
            CompletionError::HttpError(format!("Failed to read response body: {e}"))
        })?;
        #[cfg(feature = "tracing")]
        tracing::debug!(target: "runtara_ai", "Gemini raw response: {}", response_text);

        let response_json: Value = serde_json::from_str(&response_text)?;
        self.parse_response_for(response_json, stops)
    }

    /// Build the `generateContent` body. `request.temperature` is deliberately
    /// not sent: Gemini ignores it from 3.6 on, and Google has announced an
    /// error for it in later model generations.
    pub(crate) fn build_request_body(
        &self,
        request: CompletionRequest,
    ) -> Result<Value, CompletionError> {
        crate::documents::check(crate::documents::Wire::Gemini, &request)?;
        let contents = messages_to_contents(request.chat_history.iter().chain([&request.prompt]));
        if contents.is_empty() {
            return Err(CompletionError::RequestError(
                "Gemini request requires at least one non-empty message".into(),
            ));
        }

        let mut body = json!({ "contents": contents });

        if let Some(ref preamble) = request.preamble
            && !preamble.trim().is_empty()
        {
            body["systemInstruction"] = json!({ "parts": [{ "text": preamble }] });
        }

        if !request.tools.is_empty() {
            let declarations: Vec<Value> = request
                .tools
                .iter()
                .map(|td| {
                    json!({
                        "name": td.name,
                        "description": td.description,
                        "parametersJsonSchema": td.parameters
                    })
                })
                .collect();
            body["tools"] = json!([{ "functionDeclarations": declarations }]);
        }

        let settings = &request.settings;
        // A tool choice without tools: there is nothing to choose.
        if let Some(choice) = settings
            .tool_choice
            .as_ref()
            .filter(|_| !request.tools.is_empty())
        {
            body["toolConfig"] = json!({ "functionCallingConfig": match choice {
                ToolChoice::Auto => json!({ "mode": "AUTO" }),
                ToolChoice::Required => json!({ "mode": "ANY" }),
                ToolChoice::None => json!({ "mode": "NONE" }),
                ToolChoice::Tool(name) => json!({ "mode": "ANY", "allowedFunctionNames": [name] }),
            }});
        }

        let mut generation_config = Map::new();
        if let Some(max_tokens) = request.max_tokens {
            generation_config.insert("maxOutputTokens".to_string(), json!(max_tokens));
        }
        if !settings.stop.is_empty() {
            generation_config.insert("stopSequences".to_string(), json!(settings.stop));
        }
        // A budget where one is given; otherwise the level (Gemini 3).
        if let Some(reasoning) = settings.reasoning() {
            let thinking = match (reasoning.budget_tokens, reasoning.effort) {
                (Some(budget), _) => json!({ "thinkingBudget": budget }),
                (None, Some(effort)) => json!({ "thinkingLevel": effort.as_str() }),
                (None, None) => unreachable!("an empty reasoning setting is none"),
            };
            generation_config.insert("thinkingConfig".to_string(), thinking);
        }

        if let Some(Value::Object(params)) = request.additional_params
            && let Value::Object(ref mut body_map) = body
        {
            for (key, value) in params {
                match (key.as_str(), value) {
                    ("generationConfig", Value::Object(config)) => {
                        generation_config.extend(config);
                    }
                    (_, value) => {
                        body_map.insert(key, value);
                    }
                }
            }
        }

        if !generation_config.is_empty() {
            body["generationConfig"] = Value::Object(generation_config);
        }

        Ok(body)
    }

    #[cfg(test)]
    pub(crate) fn parse_response(
        &self,
        resp: Value,
    ) -> Result<CompletionResponse, CompletionError> {
        self.parse_response_for(resp, false)
    }

    /// As [`Self::parse_response`], for a request that `stops` on stop
    /// sequences of its own: Gemini says `STOP` for those as for an
    /// answer's end, and an empty answer that ends so is one a stop sequence
    /// cut before it began.
    pub(crate) fn parse_response_for(
        &self,
        resp: Value,
        stops: bool,
    ) -> Result<CompletionResponse, CompletionError> {
        // An answer the token limit or a stop sequence cut off before it
        // began (a thinking model can spend every token, or meet the
        // sequence, thinking) is an empty answer whose stop reason says why,
        // as for every provider.
        let finish = resp
            .pointer("/candidates/0/finishReason")
            .and_then(Value::as_str);
        let cut_short = resp.pointer("/promptFeedback/blockReason").is_none()
            && (finish == Some("MAX_TOKENS") || (stops && finish == Some("STOP")));
        let parts = match answer_parts(&resp) {
            Ok(parts) => parts,
            Err(_) if cut_short => Vec::new(),
            Err(message) => return Err(CompletionError::ResponseError(message)),
        };

        let mut contents: Vec<AssistantContent> = Vec::new();
        let mut calls = 0usize;
        for part in parts {
            let signature = part
                .get("thoughtSignature")
                .and_then(Value::as_str)
                .map(str::to_string);

            // Each part stays its own item: Google rules out merging a signed
            // part with another, and a signature can sit on an empty part.
            if let Some(text) = part.get("text").and_then(Value::as_str)
                && (!text.is_empty() || signature.is_some())
            {
                contents.push(AssistantContent::signed_text(text, signature.clone()));
            }

            if let Some(call) = part.get("functionCall") {
                let name = call.get("name").and_then(Value::as_str).ok_or_else(|| {
                    CompletionError::ResponseError("Gemini functionCall part missing name".into())
                })?;
                let id = call
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{GENERATED_ID_PREFIX}{calls}"));
                let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
                contents.push(AssistantContent::signed_tool_call(
                    id, name, args, signature,
                ));
                calls += 1;
            }
        }

        let answered = contents.iter().any(|item| match item {
            AssistantContent::Text(text) => !text.text.is_empty(),
            AssistantContent::ToolCall(_) => true,
            AssistantContent::Reasoning(_) => false,
        });
        let stop_reason = finish.map(|reason| {
            let reason = StopReason::from_gemini(reason).with_tool_calls(calls > 0);
            if stops && !answered && reason == StopReason::End {
                StopReason::StopSequence
            } else {
                reason
            }
        });
        let choice = crate::completion::answer_contents(contents, stop_reason, || {
            CompletionError::ResponseError(format!(
                "Gemini response contained neither text nor a function call ({})",
                finish_detail(&resp)
            ))
        })?;

        let usage = resp.get("usageMetadata").map(|u| {
            let count = |key: &str| u.get(key).and_then(Value::as_u64).unwrap_or(0);
            let prompt_tokens = count("promptTokenCount");
            // Thinking tokens are reported apart from the answer but are output.
            let completion_tokens = count("candidatesTokenCount") + count("thoughtsTokenCount");
            Usage {
                prompt_tokens,
                completion_tokens,
                total_tokens: u
                    .get("totalTokenCount")
                    .and_then(Value::as_u64)
                    .unwrap_or(prompt_tokens + completion_tokens),
                // Gemini caches on its own, and says what it served.
                cache_read_tokens: count("cachedContentTokenCount"),
                cache_write_tokens: 0,
            }
        });

        let model = resp
            .get("modelVersion")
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

/// The parts of a `generateContent` answer, without the model's thoughts.
///
/// A blocked prompt, an answer Gemini stopped for a reason such as `SAFETY`, and
/// an answer with nothing in it all arrive as successful responses, so this is
/// where they become errors. Text cut off by the token limit is still an answer.
pub fn answer_parts(resp: &Value) -> Result<Vec<&Value>, String> {
    if let Some(reason) = resp
        .pointer("/promptFeedback/blockReason")
        .and_then(Value::as_str)
    {
        return Err(format!("Gemini blocked the prompt: {reason}"));
    }

    let candidate = resp
        .pointer("/candidates/0")
        .ok_or("Gemini response contained no candidates")?;
    let finish_reason = candidate.get("finishReason").and_then(Value::as_str);
    if !matches!(
        finish_reason,
        None | Some("STOP" | "MAX_TOKENS" | "FINISH_REASON_UNSPECIFIED")
    ) {
        return Err(format!(
            "Gemini stopped the answer ({})",
            finish_detail(resp)
        ));
    }

    let parts: Vec<&Value> = candidate
        .pointer("/content/parts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|part| part.get("thought").and_then(Value::as_bool) != Some(true))
        .collect();
    if parts.is_empty() {
        if finish_reason == Some("MAX_TOKENS") {
            return Err(
                "Gemini reached the token limit before answering: thinking counts \
                 towards it, so raise max_tokens"
                    .to_string(),
            );
        }
        return Err(format!(
            "Gemini response contained no content ({})",
            finish_detail(resp)
        ));
    }
    Ok(parts)
}

fn finish_detail(resp: &Value) -> String {
    let reason = resp
        .pointer("/candidates/0/finishReason")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    match resp
        .pointer("/candidates/0/finishMessage")
        .and_then(Value::as_str)
    {
        Some(message) => format!("finishReason {reason}: {message}"),
        None => format!("finishReason {reason}"),
    }
}

// ================================================================
// Message conversion: our types -> Gemini contents
// ================================================================

fn messages_to_contents<'a>(messages: impl Iterator<Item = &'a Message>) -> Vec<Value> {
    let mut contents: Vec<Value> = Vec::new();
    // Calls of the latest model turn, by id: a `functionResponse` must name its
    // function, and our tool results only carry the id.
    let mut pending_calls: HashMap<&str, &str> = HashMap::new();

    for message in messages {
        match message {
            Message::Assistant { content } => {
                // Memory compaction can cut a history so it starts with a model
                // turn. Gemini needs a user turn first, and the tool results of
                // a skipped turn are dropped with it below.
                if contents.is_empty() {
                    continue;
                }
                pending_calls.clear();
                let mut parts: Vec<Value> = Vec::new();
                let mut first_call = true;
                for item in content.iter() {
                    match item {
                        AssistantContent::Text(t) => {
                            let mut part = json!({ "text": t.text });
                            if let Some(signature) = &t.signature {
                                part["thoughtSignature"] = json!(signature);
                            } else if t.text.trim().is_empty() {
                                continue;
                            }
                            parts.push(part);
                        }
                        AssistantContent::ToolCall(tc) => {
                            pending_calls.insert(&tc.id, &tc.function.name);
                            parts.push(function_call_part(tc, first_call));
                            first_call = false;
                        }
                        // Gemini's thinking goes back as signatures on the
                        // parts, not as text.
                        AssistantContent::Reasoning(_) => {}
                    }
                }
                push_parts(&mut contents, "model", parts);
            }
            Message::User { content } => {
                let mut parts: Vec<Value> = Vec::new();
                for item in content.iter() {
                    match item {
                        UserContent::Text(t) => {
                            if !t.text.trim().is_empty() {
                                parts.push(json!({ "text": t.text }));
                            }
                        }
                        UserContent::ToolResult(tr) => {
                            // A result whose call was compacted away has no
                            // function name to answer, and no call to answer.
                            if let Some(name) = pending_calls.get(tr.id.as_str()) {
                                parts.push(function_response_part(tr, name));
                                // A document the tool returned follows its
                                // response, for the model to read.
                                for part in tr.content.iter() {
                                    if let message::ToolResultContent::Document(doc) = part {
                                        parts.push(crate::documents::gemini_part(doc));
                                    }
                                }
                            }
                        }
                        UserContent::Document(doc) => {
                            parts.push(crate::documents::gemini_part(doc));
                        }
                    }
                }
                push_parts(&mut contents, "user", parts);
            }
        }
    }

    contents
}

/// Append `parts` as a turn. Adjacent parts of one role share a turn, because
/// the responses to parallel calls have to arrive together.
fn push_parts(contents: &mut Vec<Value>, role: &str, parts: Vec<Value>) {
    if parts.is_empty() {
        return;
    }
    if let Some(previous) = contents.last_mut()
        && previous["role"] == role
        && let Some(existing) = previous["parts"].as_array_mut()
    {
        existing.extend(parts);
        return;
    }
    contents.push(json!({ "role": role, "parts": parts }));
}

fn function_call_part(call: &message::ToolCall, first_call: bool) -> Value {
    let mut function_call = json!({
        "name": call.function.name,
        "args": call.function.arguments
    });
    if let Some(id) = sendable_id(&call.id) {
        function_call["id"] = json!(id);
    }

    let mut part = json!({ "functionCall": function_call });
    // Only the first of several parallel calls carries a signature.
    match &call.signature {
        Some(signature) => part["thoughtSignature"] = json!(signature),
        None if first_call => part["thoughtSignature"] = json!(UNSIGNED_CALL_SIGNATURE),
        None => {}
    }
    part
}

fn function_response_part(result: &message::ToolResult, name: &str) -> Value {
    let text = result
        .content
        .iter()
        .filter_map(|c| match c {
            message::ToolResultContent::Text(t) => Some(t.text.as_str()),
            message::ToolResultContent::Document(_) => None,
        })
        .collect::<Vec<_>>()
        .join("\n");

    // Gemini reads a failed call from its response's `error` key.
    let key = if result.is_error { "error" } else { "result" };
    let mut function_response = json!({
        "name": name,
        "response": { key: text }
    });
    if let Some(id) = sendable_id(&result.id) {
        function_response["id"] = json!(id);
    }
    json!({ "functionResponse": function_response })
}

/// The id to send to Gemini, or `None` for one we generated ourselves.
fn sendable_id(id: &str) -> Option<&str> {
    (!id.starts_with(GENERATED_ID_PREFIX)).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ToolDefinition;

    #[test]
    fn a_streamed_answer_is_gathered_from_its_events() {
        let mut gathered = Gathered::default();
        let events = [
            r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"pondering","thought":true}]}}]}"#,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"Let me"}]}}]}"#,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"text":" check."}]}}],"usageMetadata":{"promptTokenCount":5}}"#,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"lookup","args":{"sku":"A1"}},"thoughtSignature":"sig"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":7,"totalTokenCount":12}}"#,
        ];
        let mut said = Vec::new();
        for event in events {
            said.extend(gathered.take(event).unwrap());
        }
        assert_eq!(said, ["Let me", " check."]);
        let response = model().parse_response(gathered.into_response()).unwrap();
        let choice: Vec<_> = response.choice.iter().cloned().collect();
        assert_eq!(choice.len(), 2, "{choice:?}");
        assert_eq!(
            message::assistant_text(choice.iter()).as_deref(),
            Some("Let me check.")
        );
        let AssistantContent::ToolCall(call) = &choice[1] else {
            panic!("{choice:?}")
        };
        assert_eq!(call.function.name, "lookup");
        assert_eq!(call.function.arguments, json!({"sku": "A1"}));
        assert_eq!(response.usage.unwrap().total_tokens, 12);
    }

    #[test]
    fn model_version_is_captured_from_response_streaming_or_requested_fallback() {
        let requested = Client::from_connection_id("conn").completion_model(Some("gemini-2.5-pro"));

        let from_resp = requested
            .parse_response(json!({
                "modelVersion": "gemini-2.5-pro-002",
                "candidates": [{"content": {"role": "model", "parts": [{"text": "ok"}]}, "finishReason": "STOP"}]
            }))
            .unwrap();
        assert_eq!(from_resp.model.as_deref(), Some("gemini-2.5-pro-002"));

        let fallback = requested
            .parse_response(json!({
                "candidates": [{"content": {"role": "model", "parts": [{"text": "ok"}]}, "finishReason": "STOP"}]
            }))
            .unwrap();
        assert_eq!(fallback.model.as_deref(), Some("gemini-2.5-pro"));

        let mut gathered = Gathered::default();
        gathered
            .take(r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"hi"}]},"finishReason":"STOP"}],"modelVersion":"gemini-2.5-flash-001"}"#)
            .unwrap();
        let streamed = requested.parse_response(gathered.into_response()).unwrap();
        assert_eq!(streamed.model.as_deref(), Some("gemini-2.5-flash-001"));
    }

    #[test]
    fn a_streamed_answer_stopped_for_safety_fails() {
        let mut gathered = Gathered::default();
        gathered
            .take(r#"{"candidates":[{"content":{"parts":[{"text":"Sure"}]}}]}"#)
            .unwrap();
        gathered
            .take(r#"{"candidates":[{"finishReason":"SAFETY"}]}"#)
            .unwrap();
        let Err(error) = model().parse_response(gathered.into_response()) else {
            panic!("an answer stopped for safety was taken")
        };
        assert!(error.to_string().contains("SAFETY"), "{error}");
    }

    fn model() -> GeminiCompletionModel {
        Client::from_connection_id("conn").completion_model(None)
    }

    fn tool_result(id: &str, text: &str) -> Message {
        Message::User {
            content: OneOrMany::one(UserContent::tool_result(
                id,
                OneOrMany::one(message::ToolResultContent::text(text)),
            )),
        }
    }

    fn assistant(content: Vec<AssistantContent>) -> Message {
        Message::Assistant {
            content: OneOrMany::many(content).unwrap(),
        }
    }

    fn body_for(history: Vec<Message>) -> Value {
        let model = model();
        let mut builder = model.completion_request(Message::user(""));
        for message in history {
            builder = builder.message(message);
        }
        model.build_request_body(builder.build()).unwrap()
    }

    #[test]
    fn default_model_is_used_when_none_is_given() {
        assert_eq!(model().model, DEFAULT_GEMINI_MODEL);
    }

    #[test]
    fn request_maps_preamble_tools_and_generation_config() {
        let model = model();
        let request = model
            .completion_request(Message::user("weather?"))
            .preamble("system")
            .max_tokens(256)
            .tool(ToolDefinition {
                name: "get_weather".into(),
                description: "Get weather".into(),
                parameters: json!({"type": "object", "additionalProperties": {}}),
            })
            .build();

        let body = model.build_request_body(request).unwrap();

        assert_eq!(body["systemInstruction"]["parts"][0]["text"], "system");
        assert_eq!(
            body["contents"],
            json!([{"role": "user", "parts": [{"text": "weather?"}]}])
        );
        let declaration = &body["tools"][0]["functionDeclarations"][0];
        assert_eq!(declaration["name"], "get_weather");
        assert_eq!(
            declaration["parametersJsonSchema"],
            json!({"type": "object", "additionalProperties": {}})
        );
        assert_eq!(body["generationConfig"]["maxOutputTokens"], 256);
    }

    #[test]
    fn blank_preamble_and_empty_prompt_are_left_out() {
        let model = model();
        let request = model
            .completion_request(Message::user(""))
            .preamble("  ")
            .message(Message::user("hello"))
            .build();

        let body = model.build_request_body(request).unwrap();

        assert!(body.get("systemInstruction").is_none());
        assert_eq!(
            body["contents"],
            json!([{"role": "user", "parts": [{"text": "hello"}]}])
        );
    }

    #[test]
    fn a_request_with_no_content_is_refused() {
        let model = model();
        let request = model.completion_request(Message::user(" ")).build();

        assert!(matches!(
            model.build_request_body(request),
            Err(CompletionError::RequestError(_))
        ));
    }

    #[test]
    fn temperature_is_never_sent() {
        let model = model();
        let request = model
            .completion_request(Message::user("hi"))
            .temperature(0.7)
            .build();

        let body = model.build_request_body(request).unwrap();

        assert!(body.get("generationConfig").is_none());
        assert!(!body.to_string().contains("temperature"));
    }

    #[test]
    fn structured_output_joins_the_generation_config_instead_of_replacing_it() {
        let model = model();
        let params = crate::provider::structured_output_params(
            crate::provider::PROVIDER_GEMINI,
            json!({"type": "object"}),
        )
        .unwrap();
        let request = model
            .completion_request(Message::user("hi"))
            .max_tokens(64)
            .additional_params(params)
            .build();

        let body = model.build_request_body(request).unwrap();

        assert_eq!(
            body["generationConfig"],
            json!({
                "maxOutputTokens": 64,
                "responseMimeType": "application/json",
                "responseJsonSchema": {"type": "object"}
            })
        );
    }

    #[test]
    fn tool_results_answer_their_calls_by_name_in_one_user_turn() {
        let body = body_for(vec![
            Message::user("look both up"),
            assistant(vec![
                AssistantContent::signed_tool_call(
                    "a",
                    "first",
                    json!({"q": 1}),
                    Some("sig".to_string()),
                ),
                AssistantContent::tool_call("b", "second", json!({"q": 2})),
            ]),
            tool_result("a", "one"),
            tool_result("b", "two"),
        ]);

        assert_eq!(
            body["contents"],
            json!([
                {"role": "user", "parts": [{"text": "look both up"}]},
                {"role": "model", "parts": [
                    {
                        "functionCall": {"id": "a", "name": "first", "args": {"q": 1}},
                        "thoughtSignature": "sig"
                    },
                    {"functionCall": {"id": "b", "name": "second", "args": {"q": 2}}}
                ]},
                {"role": "user", "parts": [
                    {"functionResponse": {
                        "id": "a", "name": "first", "response": {"result": "one"}
                    }},
                    {"functionResponse": {
                        "id": "b", "name": "second", "response": {"result": "two"}
                    }}
                ]}
            ])
        );
    }

    #[test]
    fn a_first_call_without_a_signature_gets_the_documented_fallback() {
        let body = body_for(vec![
            Message::user("hi"),
            assistant(vec![
                AssistantContent::tool_call("call_abc", "from_openai", json!({})),
                AssistantContent::tool_call("call_def", "also_openai", json!({})),
            ]),
            tool_result("call_abc", "ok"),
            tool_result("call_def", "ok"),
        ]);

        let parts = &body["contents"][1]["parts"];
        assert_eq!(parts[0]["thoughtSignature"], UNSIGNED_CALL_SIGNATURE);
        assert!(parts[1].get("thoughtSignature").is_none());
    }

    #[test]
    fn signatures_and_generated_ids_survive_a_saved_history() {
        let model = model();
        let parsed = model
            .parse_response(json!({
                "candidates": [{"content": {"role": "model", "parts": [
                    {"functionCall": {"name": "first", "args": {}}, "thoughtSignature": "sig"},
                    {"functionCall": {"name": "second", "args": {}}}
                ]}}]
            }))
            .unwrap();

        // The tool loop keeps its history as JSON between turns.
        let saved = serde_json::to_value(Message::Assistant {
            content: parsed.choice,
        })
        .unwrap();
        let restored: Message = serde_json::from_value(saved).unwrap();

        let body = body_for(vec![
            Message::user("hi"),
            restored,
            tool_result("gemini_call_0", "one"),
            tool_result("gemini_call_1", "two"),
        ]);
        assert_eq!(
            body["contents"][1]["parts"],
            json!([
                {"functionCall": {"name": "first", "args": {}}, "thoughtSignature": "sig"},
                {"functionCall": {"name": "second", "args": {}}}
            ])
        );
        assert_eq!(
            body["contents"][2]["parts"],
            json!([
                {"functionResponse": {"name": "first", "response": {"result": "one"}}},
                {"functionResponse": {"name": "second", "response": {"result": "two"}}}
            ])
        );
    }

    #[test]
    fn ids_only_need_to_be_unique_within_a_model_turn() {
        let body = body_for(vec![
            Message::user("hi"),
            assistant(vec![AssistantContent::tool_call(
                "gemini_call_0",
                "first_turn",
                json!({}),
            )]),
            tool_result("gemini_call_0", "one"),
            assistant(vec![AssistantContent::tool_call(
                "gemini_call_0",
                "second_turn",
                json!({}),
            )]),
            tool_result("gemini_call_0", "two"),
        ]);

        assert_eq!(
            body["contents"][4]["parts"][0]["functionResponse"]["name"],
            "second_turn"
        );
    }

    #[test]
    fn a_history_cut_by_compaction_starts_on_a_user_turn() {
        let body = body_for(vec![
            tool_result("gone", "orphaned"),
            assistant(vec![AssistantContent::tool_call("a", "f", json!({}))]),
            tool_result("a", "also orphaned"),
            Message::user("next question"),
        ]);

        assert_eq!(
            body["contents"],
            json!([{"role": "user", "parts": [{"text": "next question"}]}])
        );
    }

    #[test]
    fn a_signed_answer_goes_back_part_for_part_on_the_next_turn() {
        let parts = json!([
            {"text": "First part. "},
            {"text": "Second part.", "thoughtSignature": "sig-1"},
            {"text": "", "thoughtSignature": "sig-2"}
        ]);
        let parsed = model()
            .parse_response(json!({
                "candidates": [{"content": {"parts": parts}, "finishReason": "STOP"}]
            }))
            .unwrap();

        // Conversation memory keeps the history as JSON between runs.
        let saved = serde_json::to_value(Message::Assistant {
            content: parsed.choice,
        })
        .unwrap();
        let restored: Message = serde_json::from_value(saved).unwrap();

        let body = body_for(vec![
            Message::user("first question"),
            restored,
            Message::user("follow-up question"),
        ]);
        assert_eq!(
            body["contents"],
            json!([
                {"role": "user", "parts": [{"text": "first question"}]},
                {"role": "model", "parts": parts},
                {"role": "user", "parts": [{"text": "follow-up question"}]}
            ])
        );
    }

    #[test]
    fn an_unsigned_blank_text_item_is_not_replayed() {
        let body = body_for(vec![
            Message::user("hi"),
            assistant(vec![
                AssistantContent::text("  "),
                AssistantContent::text("hello"),
            ]),
        ]);

        assert_eq!(body["contents"][1]["parts"], json!([{"text": "hello"}]));
    }

    #[test]
    fn each_text_part_stays_an_item_and_thoughts_are_skipped() {
        let parsed = model()
            .parse_response(json!({
                "candidates": [{"content": {"parts": [
                    {"text": "planning", "thought": true},
                    {"text": "{\"a\":"},
                    {"text": "1}", "thoughtSignature": "sig"}
                ]}, "finishReason": "STOP"}],
                "usageMetadata": {
                    "promptTokenCount": 10,
                    "candidatesTokenCount": 5,
                    "thoughtsTokenCount": 7,
                    "totalTokenCount": 22
                }
            }))
            .unwrap();

        assert_eq!(
            parsed.choice.iter().cloned().collect::<Vec<_>>(),
            vec![
                AssistantContent::text("{\"a\":"),
                AssistantContent::signed_text("1}", Some("sig".to_string())),
            ]
        );
        assert_eq!(
            crate::message::assistant_text(parsed.choice.iter()).as_deref(),
            Some("{\"a\":1}")
        );
        let usage = parsed.usage.unwrap();
        assert_eq!(usage.prompt_tokens, 10);
        assert_eq!(usage.completion_tokens, 12);
        assert_eq!(usage.total_tokens, 22);
    }

    #[test]
    fn function_calls_keep_their_id_args_and_signature() {
        let parsed = model()
            .parse_response(json!({
                "candidates": [{"content": {"parts": [{
                    "functionCall": {"id": "abc", "name": "lookup", "args": {"q": "x"}},
                    "thoughtSignature": "sig"
                }]}}]
            }))
            .unwrap();

        assert_eq!(
            parsed.choice.first(),
            AssistantContent::signed_tool_call(
                "abc",
                "lookup",
                json!({"q": "x"}),
                Some("sig".to_string())
            )
        );
    }

    // An answer the token limit cut off while the model was thinking is not
    // among these: it is an empty answer with `max_tokens`, as for every
    // provider (`settings_tests`).
    #[test]
    fn answers_gemini_refused_become_errors_not_empty_text() {
        for (response, expected) in [
            (
                json!({"promptFeedback": {"blockReason": "SAFETY"}}),
                "blocked the prompt: SAFETY",
            ),
            (json!({"candidates": []}), "no candidates"),
            (
                json!({"candidates": [{"finishReason": "SAFETY"}]}),
                "finishReason SAFETY",
            ),
            (
                json!({"candidates": [{
                    "content": {"parts": []},
                    "finishReason": "MALFORMED_FUNCTION_CALL",
                    "finishMessage": "bad args"
                }]}),
                "finishReason MALFORMED_FUNCTION_CALL: bad args",
            ),
            (
                json!({"candidates": [{
                    "content": {"parts": [{"text": "partial answer"}]},
                    "finishReason": "SAFETY"
                }]}),
                "finishReason SAFETY",
            ),
            (
                json!({"candidates": [{
                    "content": {"parts": [{"text": "", "thoughtSignature": "sig"}]},
                    "finishReason": "STOP"
                }]}),
                "neither text nor a function call",
            ),
        ] {
            match model().parse_response(response) {
                Err(CompletionError::ResponseError(message)) => {
                    assert!(message.contains(expected), "{message}");
                }
                Err(other) => panic!("{expected}: {other}"),
                Ok(_) => panic!("{expected}: expected an error"),
            }
        }
    }

    #[test]
    fn a_partial_answer_cut_off_by_the_token_limit_is_still_returned() {
        let parsed = model()
            .parse_response(json!({
                "candidates": [{
                    "content": {"parts": [{"text": "partial"}]},
                    "finishReason": "MAX_TOKENS"
                }]
            }))
            .unwrap();

        assert_eq!(parsed.choice.first(), AssistantContent::text("partial"));
    }
}

// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared AI-agent orchestration primitives.
//!
//! [`run_completion`] is the single source of truth for issuing one LLM chat
//! completion in the AI Agent loop. It backs the `chat-completion` agent
//! capability that the direct-WASM emitter wires into the AI Agent loop (see
//! `runtara-workflows/src/direct_wasm/compile/ai_agent_loop.rs`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(feature = "completion")]
use crate::completion::CompletionResponse;
use crate::message::Message;
use crate::types::ToolDefinition;

/// Parameters for a single LLM chat completion.
///
/// Field set and semantics match the generated `__ai_llm_durable` parameters so
/// the two call sites stay in lockstep.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletionInvokeRequest {
    /// Provider integration id (e.g. `"openai"`, `"bedrock"`, `"gemini"`).
    pub integration_id: String,
    /// Connection parameters JSON (provider-specific).
    #[serde(default)]
    pub conn_params: Value,
    /// Connection id; empty string means "no connection".
    #[serde(default)]
    pub connection_id: String,
    /// Optional model override.
    #[serde(default)]
    pub model_id: Option<String>,
    /// System prompt / preamble.
    #[serde(default)]
    pub system_prompt: String,
    /// User prompt for this turn (empty after the first iteration).
    #[serde(default)]
    pub user_prompt: String,
    /// Documents (blobs) the model reads with this turn's prompt, in the same
    /// message, ahead of it (`docs/ai-documents.md`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub documents: Vec<crate::message::DocumentRef>,
    /// Prior conversation messages.
    #[serde(default)]
    pub chat_history: Vec<Message>,
    /// Tool definitions advertised to the model.
    #[serde(default)]
    pub tools: Vec<ToolDefinition>,
    /// Sampling temperature; none: the model's own default (OpenAI's
    /// reasoning models take no other).
    #[serde(default)]
    pub temperature: Option<f64>,
    /// Optional max tokens.
    #[serde(default)]
    pub max_tokens: Option<u64>,
    /// Optional structured-output JSON Schema, serialized as a string.
    #[serde(default)]
    pub output_schema_json: Option<String>,
    /// Per-attempt outbound-HTTP timeout for this LLM call, in milliseconds.
    /// `None` resolves to [`runtara_dsl::DEFAULT_STEP_TIMEOUT_MS`].
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Tool choice, stop sequences, caching and reasoning.
    #[serde(default)]
    pub settings: crate::completion::RequestSettings,
}

/// A failed completion: a human-readable message, and whether the provider
/// throttled the call so the caller can report it as rate-limited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionFailure {
    pub message: String,
    /// The provider's throttling status (429, or Bedrock's throttling
    /// exception status) when it rate-limited the call.
    pub rate_limited_status: Option<u16>,
    pub retry_after_ms: Option<u64>,
    /// The provider refused the request as made; repeating it fails the same
    /// way.
    pub permanent: bool,
    /// The error code to report, when the failure has one of its own
    /// (`AI_TOOLS_UNSUPPORTED_FEATURE`, `AI_DOCUMENT_TOO_LARGE`).
    pub code: Option<&'static str>,
}

impl std::fmt::Display for CompletionFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<String> for CompletionFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            rate_limited_status: None,
            retry_after_ms: None,
            permanent: false,
            code: None,
        }
    }
}

#[cfg(feature = "completion")]
impl From<crate::CompletionError> for CompletionFailure {
    fn from(error: crate::CompletionError) -> Self {
        let (rate_limited_status, retry_after_ms) = match &error {
            crate::CompletionError::RateLimited {
                status,
                retry_after_ms,
                ..
            } => (Some(*status), *retry_after_ms),
            _ => (None, None),
        };
        let code = match &error {
            crate::CompletionError::Unsupported(_) => Some("AI_TOOLS_UNSUPPORTED_FEATURE"),
            crate::CompletionError::DocumentTooLarge(_) => Some("AI_DOCUMENT_TOO_LARGE"),
            _ => None,
        };
        let permanent = code.is_some() || matches!(error, crate::CompletionError::Rejected { .. });
        Self {
            message: format!("LLM call failed: {error}"),
            rate_limited_status,
            retry_after_ms,
            permanent,
            code,
        }
    }
}

/// Issue one LLM chat completion. Returns the model's response (choice + usage)
/// or a [`CompletionFailure`].
#[cfg(feature = "completion")]
pub fn run_completion(
    req: CompletionInvokeRequest,
) -> Result<CompletionResponse, CompletionFailure> {
    let (model, request) = prepare_completion(req)?;
    Ok(model.completion(request)?)
}

/// Issue a completion through awaitable component I/O in WASM. Provider
/// selection, request construction and errors match [`run_completion`].
#[cfg(feature = "completion")]
pub async fn run_completion_async(
    req: CompletionInvokeRequest,
) -> Result<CompletionResponse, CompletionFailure> {
    let (model, request) = prepare_completion(req)?;
    Ok(model.completion_async(request).await?)
}

/// As [`run_completion_async`], with the answer's text handed to `pieces` as
/// the model writes it.
#[cfg(feature = "completion")]
pub async fn run_completion_streamed(
    req: CompletionInvokeRequest,
    pieces: &mut dyn crate::completion::Pieces,
) -> Result<CompletionResponse, CompletionFailure> {
    let (model, request) = prepare_completion(req)?;
    Ok(model.completion_streamed(request, pieces).await?)
}

#[cfg(feature = "completion")]
fn prepare_completion(
    req: CompletionInvokeRequest,
) -> Result<(Box<dyn crate::CompletionModel>, crate::CompletionRequest), String> {
    let conn_id_opt = if req.connection_id.is_empty() {
        None
    } else {
        Some(req.connection_id.as_str())
    };
    let mut model = crate::provider::create_completion_model_with_connection(
        &req.integration_id,
        &req.conn_params,
        req.model_id.as_deref(),
        conn_id_opt,
    )
    .map_err(|e| format!("LLM model creation failed: {e}"))?;

    // Bound the LLM HTTP call at the configured per-attempt timeout (or the
    // shared default). Enforced at the proxy via the serialized `timeout_ms`.
    model.set_timeout(
        req.timeout_ms
            .unwrap_or(runtara_dsl::DEFAULT_STEP_TIMEOUT_MS),
    );

    let prompt = if req.documents.is_empty() {
        Message::user(&req.user_prompt)
    } else {
        let mut content: Vec<crate::message::UserContent> = req
            .documents
            .iter()
            .cloned()
            .map(crate::message::UserContent::Document)
            .collect();
        if !req.user_prompt.trim().is_empty() {
            content.push(crate::message::UserContent::text(&req.user_prompt));
        }
        Message::User {
            content: crate::OneOrMany::many(content).expect("documents are not empty"),
        }
    };
    let mut builder = model
        .completion_request(prompt)
        .preamble(req.system_prompt.clone())
        .settings(req.settings.clone());
    if let Some(temperature) = req.temperature {
        builder = builder.temperature(temperature);
    }
    if let Some(mt) = req.max_tokens {
        builder = builder.max_tokens(mt);
    }
    // Inject structured output via additional_params when output_schema is set.
    if let Some(params) =
        resolve_structured_output_params(&req.integration_id, req.output_schema_json.as_deref())?
    {
        builder = builder.additional_params(params);
    }
    for tool in &req.tools {
        builder = builder.tool(tool.clone());
    }
    for msg in &req.chat_history {
        builder = builder.message(msg.clone());
    }

    Ok((model, builder.build()))
}

/// Resolve the provider-specific structured-output `additional_params` for a
/// declared output schema.
///
/// An unparseable schema is an error rather than a silent skip: swallowing it
/// would drop structured output from the request while the caller still expects
/// a schema-conforming response. `None` means either no schema was declared, or
/// the provider has no structured-output mode (best-effort via the prompt, as
/// documented on [`crate::provider::structured_output_params`]).
#[cfg(any(feature = "completion", test))]
fn resolve_structured_output_params(
    integration_id: &str,
    output_schema_json: Option<&str>,
) -> Result<Option<Value>, String> {
    let Some(schema_str) = output_schema_json else {
        return Ok(None);
    };
    let schema_val = serde_json::from_str::<Value>(schema_str)
        .map_err(|e| format!("invalid output schema: {e}"))?;
    Ok(crate::provider::structured_output_params(
        integration_id,
        schema_val,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_ms_defaults_to_none_when_absent() {
        // A payload without `timeoutMs` deserializes to None, which
        // run_completion resolves to DEFAULT_STEP_TIMEOUT_MS.
        let req: CompletionInvokeRequest =
            serde_json::from_value(serde_json::json!({ "integrationId": "openai" }))
                .expect("deserialize");
        assert_eq!(req.timeout_ms, None);
        assert_eq!(
            req.timeout_ms
                .unwrap_or(runtara_dsl::DEFAULT_STEP_TIMEOUT_MS),
            180_000,
            "unset timeout must resolve to the shared 180s default"
        );
    }

    #[test]
    fn timeout_ms_passes_through_explicit_value() {
        let req: CompletionInvokeRequest = serde_json::from_value(
            serde_json::json!({ "integrationId": "openai", "timeoutMs": 4321 }),
        )
        .expect("deserialize");
        assert_eq!(req.timeout_ms, Some(4321));
    }

    #[test]
    fn structured_output_params_absent_without_a_schema() {
        assert_eq!(
            resolve_structured_output_params(crate::provider::PROVIDER_OPENAI, None),
            Ok(None)
        );
    }

    #[test]
    fn unparseable_output_schema_is_an_error() {
        // The empty string is what the capabilities' old
        // `to_string(..).unwrap_or_default()` produced on a serialization
        // failure — it used to silently disable structured output.
        for schema in ["", "{not json}"] {
            let err =
                resolve_structured_output_params(crate::provider::PROVIDER_OPENAI, Some(schema))
                    .expect_err("unparseable schema must not be swallowed");
            assert!(err.starts_with("invalid output schema:"), "{err}");
        }
    }

    #[test]
    fn valid_output_schema_yields_provider_params() {
        let params = resolve_structured_output_params(
            crate::provider::PROVIDER_OPENAI,
            Some(r#"{"type":"object"}"#),
        )
        .expect("valid schema")
        .expect("openai supports structured output");
        assert_eq!(params["response_format"]["type"], "json_schema");
    }

    #[test]
    fn unsupported_provider_stays_best_effort() {
        // No structured-output mode for this provider — still not an error.
        assert_eq!(
            resolve_structured_output_params("some_other_provider", Some(r#"{"type":"object"}"#)),
            Ok(None)
        );
    }
}

//! AI Tools integration agent — WebAssembly Component.
//!
//! Provider-router for deterministic AI capabilities (text completion, image
//! generation, vision, embeddings) across multiple LLM providers (OpenAI, AWS
//! Bedrock, Google Gemini). Each capability routes from an explicit `provider`
//! input; the outbound host service validates that provider against the selected
//! connection, then handles credential injection and base-URL rewriting per
//! provider (OpenAI: the connection's base URL; Bedrock:
//! `https://bedrock-runtime.{region}.amazonaws.com`; Gemini: the Gemini API).
//!
//! Capability metadata travels through `#[capability_input]` / `#[capability]` /
//! `#[capability_output]` annotations on the same Rust types and functions that
//! the wasm cdylib's `invoke` dispatcher calls into. The workspace binary
//! `runtara-agent-bundle-emit` reads the macro-emitted `&'static` statics on
//! the host architecture and writes `runtara_agent_ai_tools.meta.json` next to
//! the `.wasm` — the JSON is a build artifact, never hand-edited.
//!
//! Capabilities:
//! - `text-completion`   — text generation with optional structured output
//! - `image-generation`  — image generation
//! - `vision-to-text`    — image analysis with optional structured output
//! - `vision-to-image`   — image editing/manipulation
//! - `embed-text`        — vector embedding for one or more strings
#![allow(clippy::result_large_err)]

pub use runtara_agent_kit::{AgentError, RawConnection};
use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Duration;

// ============================================================================
// Provider routing
// ============================================================================

const PROVIDER_OPENAI: &str = runtara_ai::provider::PROVIDER_OPENAI;
const PROVIDER_BEDROCK: &str = runtara_ai::provider::PROVIDER_BEDROCK;
const PROVIDER_GEMINI: &str = runtara_ai::provider::PROVIDER_GEMINI;
const PROVIDER_ANTHROPIC: &str = runtara_ai::provider::PROVIDER_ANTHROPIC;
use runtara_ai::features::Feature;
const DEFAULT_OPENAI_MODEL: &str = runtara_ai::defaults::DEFAULT_OPENAI_MODEL;
const DEFAULT_OPENAI_MINI_MODEL: &str = runtara_ai::defaults::DEFAULT_OPENAI_MINI_MODEL;
const DEFAULT_BEDROCK_MODEL: &str = runtara_ai::defaults::DEFAULT_BEDROCK_MODEL;
const DEFAULT_GEMINI_MODEL: &str = runtara_ai::defaults::DEFAULT_GEMINI_MODEL;
// Only referenced from the host-only `agent_info()`; the wasm component
// resolves integrations at runtime via the connection service.
#[cfg(not(target_arch = "wasm32"))]
const INTEGRATION_OPENAI_API_KEY: &str = "openai_api_key";
#[cfg(not(target_arch = "wasm32"))]
const INTEGRATION_AWS_CREDENTIALS: &str = "aws_credentials";
#[cfg(not(target_arch = "wasm32"))]
const INTEGRATION_BEDROCK_API_KEY: &str = "bedrock_api_key";
#[cfg(not(target_arch = "wasm32"))]
const INTEGRATION_GEMINI_API_KEY: &str = "gemini_api_key";
#[cfg(not(target_arch = "wasm32"))]
const INTEGRATION_ANTHROPIC_API_KEY: &str = "anthropic_api_key";
#[cfg(not(target_arch = "wasm32"))]
const INTEGRATION_MISTRAL_API_KEY: &str = "mistral_api_key";
#[cfg(not(target_arch = "wasm32"))]
const INTEGRATION_OPENAI_COMPATIBLE: &str = "openai_compatible";

fn require_connection(connection: Option<&RawConnection>) -> Result<&RawConnection, AgentError> {
    connection.ok_or_else(|| {
        AgentError::permanent("AI_TOOLS_MISSING_CONNECTION", "LLM connection is required")
    })
}

fn require_provider(provider: &str) -> Result<&str, AgentError> {
    let provider = provider.trim();
    if provider.is_empty() {
        return Err(AgentError::permanent(
            "AI_TOOLS_MISSING_PROVIDER",
            "LLM provider is required",
        ));
    }
    if runtara_ai::provider::compatible_integration_ids_for_provider(provider).is_none() {
        return Err(unsupported_provider(provider));
    }
    Ok(provider)
}

fn require_provider_for_connection(connection: &RawConnection) -> Result<&str, AgentError> {
    let provider = runtara_ai::provider::provider_for_integration(&connection.integration_id)
        .ok_or_else(|| {
            AgentError::permanent(
                "AI_TOOLS_UNSUPPORTED_CONNECTION",
                format!(
                    "connection integration '{}' is not AI-compatible",
                    connection.integration_id
                ),
            )
            .with_attr("integration_id", &connection.integration_id)
        })?;
    require_provider(provider)
}

/// The provider implementation a call uses: the connection's own, which a
/// call need not name. A call that names one must name the connection's
/// (a Mistral or OpenAI-compatible connection is served by `openai`).
fn provider_for_call<'a>(
    provider: &str,
    connection: &'a RawConnection,
) -> Result<&'a str, AgentError> {
    let own = require_provider_for_connection(connection)?;
    let named = provider.trim();
    if named.is_empty() || named == own {
        return Ok(own);
    }
    Err(AgentError::permanent(
        "AI_TOOLS_PROVIDER_MISMATCH",
        format!(
            "a '{}' connection is served by provider '{own}', not '{named}': leave `provider` out",
            connection.integration_id
        ),
    )
    .with_attr("provider", named)
    .with_attr("connection_provider", own)
    .with_attr("integration_id", &connection.integration_id))
}

/// The model a call through the OpenAI implementation uses: the one it
/// names, else the connection's default (`fallback` for OpenAI itself). A
/// generic OpenAI-compatible API has no default, and a call must name one.
fn openai_family_model(
    model: Option<&String>,
    connection: &RawConnection,
    fallback: &str,
) -> Result<String, AgentError> {
    if let Some(model) = model {
        return Ok(model.clone());
    }
    match connection.integration_id.as_str() {
        "openai_api_key" => Ok(fallback.to_string()),
        other => runtara_ai::provider::default_model_for_integration(other)
            .map(str::to_string)
            .ok_or_else(|| {
                AgentError::permanent(
                    "AI_TOOLS_MISSING_MODEL",
                    format!("a '{other}' connection has no default model: name one in `model`"),
                )
            }),
    }
}

/// The embedding model a call uses: the one it names, else the connection's
/// default embedding model.
fn embedding_model(
    model: Option<&String>,
    connection: &RawConnection,
) -> Result<String, AgentError> {
    if let Some(model) = model {
        return Ok(model.clone());
    }
    runtara_ai::features::default_embedding_model(&connection.integration_id)
        .map(str::to_string)
        .ok_or_else(|| {
            AgentError::permanent(
                "AI_TOOLS_MISSING_MODEL",
                format!(
                    "a '{}' connection has no default embedding model: name one in `model`",
                    connection.integration_id
                ),
            )
        })
}

/// What a connection cannot do: the same error whichever provider and
/// feature. Nothing is emulated.
fn unsupported_feature(integration_id: &str, feature: Feature, model: Option<&str>) -> AgentError {
    let provider =
        runtara_ai::provider::provider_for_integration(integration_id).unwrap_or(integration_id);
    let what = match model {
        Some(model) => format!("model '{model}' of a '{integration_id}' connection"),
        None => format!("a '{integration_id}' connection"),
    };
    let mut error = AgentError::permanent(
        "AI_TOOLS_UNSUPPORTED_FEATURE",
        format!("{} is not supported by {what}", feature.name()),
    )
    .with_attr("provider", provider)
    .with_attr("integration_id", integration_id)
    .with_attr("feature", feature.name());
    if let Some(model) = model {
        error = error.with_attr("model", model);
    }
    error
}

/// Refuse a call the connection (and model) cannot make, before any provider
/// is asked: see `runtara_ai::features`.
fn require_feature(
    connection: &RawConnection,
    feature: Feature,
    model: Option<&str>,
) -> Result<(), AgentError> {
    if runtara_ai::features::supports(&connection.integration_id, feature, model) {
        Ok(())
    } else {
        Err(unsupported_feature(
            &connection.integration_id,
            feature,
            model,
        ))
    }
}

fn unsupported_provider(provider: &str) -> AgentError {
    AgentError::permanent(
        "AI_TOOLS_UNSUPPORTED_PROVIDER",
        format!("LLM provider not supported: {}", provider),
    )
    .with_attr("provider", provider)
}

// ============================================================================
// Shared types
// ============================================================================

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmUsage {
    pub prompt_tokens: i32,
    pub completion_tokens: i32,
    pub total_tokens: i32,
}

// ============================================================================
// OpenAI HTTP helper
// ============================================================================

/// POST `body` to `{path}` under the connection's base URL via the outbound host
/// service, so any OpenAI-compatible endpoint the connection names is honored.
async fn openai_post(
    connection: &RawConnection,
    path: &str,
    body: Value,
    timeout_ms: u64,
) -> Result<Value, AgentError> {
    let body_bytes = serde_json::to_vec(&body)
        .map_err(|e| AgentError::permanent("SERIALIZATION_ERROR", e.to_string()))?;

    let client = runtara_http::HttpClient::with_timeout(Duration::from_millis(timeout_ms));
    let response = client
        .request("POST", path)
        .header("Content-Type", "application/json")
        .connection_id(&connection.connection_id)
        .ai_provider(PROVIDER_OPENAI)
        .body_bytes(&body_bytes)
        .call_agent_async()
        .await
        .map_err(|e| {
            AgentError::transient(
                "NETWORK_ERROR",
                format!("OpenAI request to {path} failed: {e}"),
            )
        })?;

    let status = response.status;
    if !(200..300).contains(&status) {
        let body_text = String::from_utf8_lossy(&response.body).to_string();
        let (category, code) = classify_http_status(status);
        let retry_after_ms = parse_retry_after(&response.headers);
        let mut err = if category == "transient" {
            AgentError::transient(
                code,
                format!("OpenAI HTTP {status}: {}", truncate(&body_text, 512)),
            )
        } else {
            AgentError::permanent(
                code,
                format!("OpenAI HTTP {status}: {}", truncate(&body_text, 512)),
            )
        };
        err = err
            .with_attr("status_code", status.to_string())
            .with_attr("path", path)
            .with_attr("body", truncate(&body_text, 512));
        if let Some(ms) = retry_after_ms {
            err = err.with_retry_after_ms(ms);
        }
        return Err(err);
    }

    serde_json::from_slice(&response.body).map_err(|e| {
        AgentError::permanent(
            "RESPONSE_PARSE_ERROR",
            format!("OpenAI response parse error: {e}"),
        )
    })
}

// ============================================================================
// Bedrock HTTP helper
// ============================================================================

/// POST `body` to `https://bedrock-runtime.{region}.amazonaws.com{path}` via
/// the outbound host service. The outbound host service injects SigV4 signing and resolves the regional
/// base URL from the aws_credentials connection parameters. We send a relative
/// path so the outbound host service constructs the regional endpoint (e.g.
/// `https://bedrock-runtime.us-east-1.amazonaws.com`).
async fn bedrock_post(
    connection: &RawConnection,
    path: &str,
    body: Value,
    timeout_ms: u64,
) -> Result<Value, AgentError> {
    let body_bytes = serde_json::to_vec(&body)
        .map_err(|e| AgentError::permanent("SERIALIZATION_ERROR", e.to_string()))?;

    let client = runtara_http::HttpClient::with_timeout(Duration::from_millis(timeout_ms));
    let response = client
        .request("POST", path)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .connection_id(&connection.connection_id)
        .ai_provider(PROVIDER_BEDROCK)
        .body_bytes(&body_bytes)
        .call_agent_async()
        .await
        .map_err(|e| {
            AgentError::transient(
                "NETWORK_ERROR",
                format!("Bedrock request to {path} failed: {e}"),
            )
        })?;

    let status = response.status;
    if !(200..300).contains(&status) {
        let body_text = String::from_utf8_lossy(&response.body).to_string();
        let (category, code) = classify_http_status(status);
        let retry_after_ms = parse_retry_after(&response.headers);
        let mut err = if category == "transient" {
            AgentError::transient(
                code,
                format!("Bedrock HTTP {status}: {}", truncate(&body_text, 512)),
            )
        } else {
            AgentError::permanent(
                code,
                format!("Bedrock HTTP {status}: {}", truncate(&body_text, 512)),
            )
        };
        err = err
            .with_attr("status_code", status.to_string())
            .with_attr("path", path)
            .with_attr("body", truncate(&body_text, 512));
        if let Some(ms) = retry_after_ms {
            err = err.with_retry_after_ms(ms);
        }
        return Err(err);
    }

    serde_json::from_slice(&response.body).map_err(|e| {
        AgentError::permanent(
            "RESPONSE_PARSE_ERROR",
            format!("Bedrock response parse error: {e}"),
        )
    })
}

// ============================================================================
// Capability 1: Text Completion
// ============================================================================

#[derive(Debug, Default, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "AI Text Completion Input")]
pub struct TextCompletionInput {
    /// Connection data injected by the wasm Guest::invoke wrapper before
    /// dispatching to the capability executor. `#[field(skip)]` keeps this
    /// out of the capability metadata (the UI/runtime fills it from the
    /// configured connection, not from user input).
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Provider",
        description = "Optional: the connection decides it. If given, it must be the connection's provider: \"openai\" (OpenAI, Mistral and OpenAI-compatible connections), \"anthropic\", \"bedrock\" or \"gemini\""
    )]
    #[serde(default)]
    pub provider: String,

    #[field(
        display_name = "Prompt",
        description = "The user message or prompt to send to the LLM",
        example = "Explain quantum computing in simple terms"
    )]
    #[serde(default)]
    pub prompt: String,

    #[field(
        display_name = "System Prompt",
        description = "Optional system instructions to set the assistant's behavior",
        example = "You are a helpful assistant"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,

    #[field(
        display_name = "Model",
        description = "The model identifier to use (auto-selects based on provider if not specified)",
        example = "gpt-5.5"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,

    #[field(
        display_name = "Max Tokens",
        description = "Maximum number of tokens to generate in the response",
        example = "1024"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i32>,

    #[field(
        display_name = "Temperature",
        description = "Sampling temperature (0-2). Higher values increase randomness",
        example = "0.7"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,

    #[field(
        display_name = "Top P",
        description = "Nucleus sampling parameter for controlling diversity",
        example = "0.9"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,

    #[field(
        display_name = "Stop Sequences",
        description = "Sequences where the model will stop generating further tokens",
        example = "[\"END\", \"STOP\"]"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_sequences: Option<Vec<String>>,

    #[field(
        display_name = "Output Schema",
        summary = "The shape the answer must have, if it must have one.",
        description = "Optional JSON schema for structured output. When provided, the model returns JSON conforming to this schema.",
        example = "{\"type\": \"object\", \"properties\": {\"name\": {\"type\": \"string\"}}}"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "AI Text Completion Output")]
pub struct TextCompletionOutput {
    #[field(
        display_name = "Text",
        description = "The generated text response from the model"
    )]
    pub text: String,

    #[field(display_name = "Model", description = "The model used for generation")]
    pub model: String,

    #[field(display_name = "Usage", description = "Token usage statistics")]
    pub usage: LlmUsage,

    #[field(
        display_name = "Finish Reason",
        description = "The reason generation stopped (e.g., 'stop', 'length')"
    )]
    pub finish_reason: String,

    #[field(
        display_name = "Structured Output",
        description = "Parsed JSON output when output_schema was provided"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_output: Option<Value>,
}

#[capability(
    module = "ai_tools",
    display_name = "Text Completion",
    summary = "Ask an AI model to write or answer something.",
    description = "Generate text completion using any LLM provider. Supports optional structured output via output_schema.",
    side_effects = true,
    idempotent = false,
    rate_limited = true,
    tags = "ai,llm"
)]
pub async fn text_completion(
    input: TextCompletionInput,
) -> Result<TextCompletionOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    require_feature(connection, Feature::Chat, input.model.as_deref())?;
    match provider_for_call(&input.provider, connection)? {
        PROVIDER_OPENAI => text_completion_openai(&input, connection).await,
        PROVIDER_BEDROCK => text_completion_bedrock(&input, connection).await,
        PROVIDER_GEMINI => text_completion_gemini(&input, connection).await,
        PROVIDER_ANTHROPIC => text_completion_anthropic(&input, connection).await,
        other => Err(unsupported_provider(other)),
    }
}

async fn text_completion_openai(
    input: &TextCompletionInput,
    connection: &RawConnection,
) -> Result<TextCompletionOutput, AgentError> {
    // If output_schema is provided, use OpenAI structured output path.
    if let Some(ref schema) = input.output_schema {
        return text_completion_openai_structured(input, connection, schema).await;
    }

    let mut messages = Vec::new();
    if let Some(system) = &input.system_prompt {
        messages.push(json!({"role": "system", "content": system}));
    }
    messages.push(json!({"role": "user", "content": input.prompt}));

    let model = openai_family_model(input.model.as_ref(), connection, DEFAULT_OPENAI_MODEL)?;

    // What the call asks for is sent as asked: a model that does not take it
    // (OpenAI's reasoning models and a temperature, `top_p` or `stop`)
    // refuses the call, and says so.
    let mut body = json!({
        "model": model,
        "messages": messages,
    });
    if let Some(max_tokens) = input.max_tokens {
        body[openai_max_tokens_field(connection)] = json!(max_tokens);
    }
    if let Some(temperature) = input.temperature {
        body["temperature"] = json!(temperature);
    }
    if let Some(top_p) = input.top_p {
        body["top_p"] = json!(top_p);
    }
    if let Some(stop) = &input.stop_sequences {
        body["stop"] = json!(stop);
    }

    let resp = openai_post(connection, "/v1/chat/completions", body, 120_000).await?;
    let text = openai_extract_content(&resp)?;
    let model_used = resp["model"].as_str().unwrap_or("unknown").to_string();
    let finish_reason = resp["choices"][0]["finish_reason"]
        .as_str()
        .unwrap_or("stop")
        .to_string();
    let usage = extract_openai_usage(&resp);

    Ok(TextCompletionOutput {
        text,
        model: model_used,
        usage,
        finish_reason,
        structured_output: None,
    })
}

async fn text_completion_openai_structured(
    input: &TextCompletionInput,
    connection: &RawConnection,
    schema: &Value,
) -> Result<TextCompletionOutput, AgentError> {
    let mut messages = Vec::new();
    if let Some(system) = &input.system_prompt {
        messages.push(json!({"role": "system", "content": system}));
    }
    messages.push(json!({"role": "user", "content": input.prompt}));

    let model = openai_family_model(input.model.as_ref(), connection, DEFAULT_OPENAI_MINI_MODEL)?;
    let mut body = json!({
        "model": model,
        "messages": messages,
        "response_format": {
            "type": "json_schema",
            "json_schema": {
                "name": "structured_response",
                "strict": runtara_ai::provider::openai_strict_compatible(schema),
                "schema": schema
            }
        }
    });
    if let Some(temperature) = input.temperature {
        body["temperature"] = json!(temperature);
    }

    let resp = openai_post(connection, "/v1/chat/completions", body, 120_000).await?;
    parse_openai_structured_output(&resp, schema)
}

fn parse_openai_structured_output(
    resp: &Value,
    schema: &Value,
) -> Result<TextCompletionOutput, AgentError> {
    let content = openai_extract_content(resp)?;
    let structured_output = structured_response(&content, schema)?;
    let model_used = resp["model"].as_str().unwrap_or("unknown").to_string();
    let usage = extract_openai_usage(resp);
    let text = serde_json::to_string(&structured_output).unwrap_or_default();

    Ok(TextCompletionOutput {
        text,
        model: model_used,
        usage,
        finish_reason: "stop".to_string(),
        structured_output: Some(structured_output),
    })
}

async fn text_completion_bedrock(
    input: &TextCompletionInput,
    connection: &RawConnection,
) -> Result<TextCompletionOutput, AgentError> {
    let model = input
        .model
        .clone()
        .unwrap_or_else(|| DEFAULT_BEDROCK_MODEL.to_string());
    let body = bedrock_converse_body(
        json!([{"text": input.prompt}]),
        input.system_prompt.as_deref(),
        BedrockInference {
            max_tokens: input.max_tokens,
            temperature: input.temperature,
            top_p: input.top_p,
            stop_sequences: input.stop_sequences.as_deref(),
        },
        input.output_schema.as_ref(),
    );
    let resp = bedrock_post(connection, &bedrock_converse_path(&model), body, 120_000).await?;
    let text = bedrock_converse_text(&resp)?;
    let structured_output = input
        .output_schema
        .as_ref()
        .map(|schema| structured_response(&text, schema))
        .transpose()?;
    Ok(TextCompletionOutput {
        text,
        model,
        usage: bedrock_converse_usage(&resp),
        finish_reason: resp["stopReason"]
            .as_str()
            .unwrap_or("end_turn")
            .to_string(),
        structured_output,
    })
}

// ============================================================================
// Capability: Chat Completion (Ai Agent loop primitive)
// ============================================================================
//
// One LLM chat completion turn, the building block of the Ai Agent orchestration
// loop. Unlike `text-completion` (which builds provider JSON directly and
// returns plain text), this capability uses `runtara_ai::run_completion` — the
// exact logic the generated `__ai_llm_durable` runs inline — and returns the
// raw assistant `choice` (which may contain tool calls). This lets the
// direct-WASM emitter run the Ai Agent loop without linking `runtara-ai` into
// every workflow.wasm, while staying byte-identical with the generated path.

#[derive(Debug, Default, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "AI Chat Completion Input")]
pub struct ChatCompletionInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "System Prompt",
        description = "System instructions / preamble for the model"
    )]
    #[serde(default)]
    pub system_prompt: String,

    #[field(
        display_name = "User Prompt",
        description = "The user message for this turn (empty after the first iteration)"
    )]
    #[serde(default)]
    pub user_prompt: String,

    #[field(
        display_name = "Model",
        description = "Model identifier (auto-selected by provider when absent)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,

    #[field(
        display_name = "Temperature",
        description = "Sampling temperature (default 0.7)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,

    #[field(
        display_name = "Max Tokens",
        description = "Maximum tokens to generate"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i64>,

    #[field(
        display_name = "Chat History",
        summary = "The conversation so far.",
        description = "Prior conversation messages (rig Message JSON)"
    )]
    #[serde(default)]
    pub chat_history: Vec<Value>,

    #[field(
        display_name = "Tools",
        description = "Tool definitions advertised to the model"
    )]
    #[serde(default)]
    pub tools: Vec<Value>,

    #[field(
        display_name = "Output Schema",
        summary = "The shape the answer must have, if it must have one.",
        description = "Optional JSON Schema for structured output"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,

    #[field(
        display_name = "Tool Choice",
        summary = "Whether the model must use a tool, may choose, or must not.",
        description = "Whether the model must call tools: \"auto\" (it decides), \"required\" (any tool), \"none\" (no tool), or {\"tool\": \"<name>\"} (that tool)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<Value>,
    #[field(
        display_name = "Stop Sequences",
        description = "Sequences that end the answer when the model writes one"
    )]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stop: Vec<String>,
    #[field(
        display_name = "Cache",
        description = "Ask the provider to cache the request's stable start (system prompt, tools, conversation so far): cheaper repeated calls on Anthropic and Bedrock; OpenAI and Gemini cache on their own"
    )]
    #[serde(default)]
    pub cache: bool,
    #[field(
        display_name = "Reasoning",
        summary = "How much the model thinks before it answers.",
        description = "How much the model thinks before answering: \"low\", \"medium\", \"high\", or {\"effort\": ..., \"budget_tokens\": n}"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Value>,
    #[field(
        display_name = "Timeout (ms)",
        description = "Per-attempt outbound-HTTP timeout for the LLM call, in milliseconds (defaults to 180000 when absent)",
        example = "180000"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "AI Chat Completion Output")]
pub struct ChatCompletionOutput {
    #[field(
        display_name = "Choice",
        description = "The assistant response content (serialized OneOrMany<AssistantContent>); may contain tool calls"
    )]
    pub choice: Value,

    #[field(
        display_name = "Model",
        description = "Model identifier reported by the provider (or the requested model)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,

    #[field(
        display_name = "Usage",
        description = "Token usage statistics, when reported"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,

    #[field(
        display_name = "Structured Output",
        description = "Parsed JSON response when an output schema was requested and the model returned valid JSON"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_output: Option<Value>,
    #[field(
        display_name = "Stop Reason",
        description = "Why the model stopped: end, max_tokens (the answer is cut off), tool_use, stop_sequence, refusal or other"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
}

#[capability(
    module = "ai_tools",
    display_name = "Chat Completion",
    summary = "Send a conversation to an AI model and get its next reply.",
    description = "Run one LLM chat-completion turn and return the raw assistant choice (with tool calls). Primitive used by the Ai Agent loop.",
    side_effects = true,
    idempotent = false,
    rate_limited = true,
    tags = "ai,llm,internal"
)]
pub async fn chat_completion(
    input: ChatCompletionInput,
) -> Result<ChatCompletionOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    require_feature(connection, Feature::Chat, input.model.as_deref())?;
    // The connection must be one an AI provider serves; the completion
    // takes the connection's own integration, which says how to speak to it.
    require_provider_for_connection(connection)?;

    let chat_history = serde_json::from_value::<Vec<runtara_ai::Message>>(Value::Array(
        input.chat_history.clone(),
    ))
    .map_err(|e| {
        AgentError::permanent("AI_CHAT_BAD_HISTORY", format!("invalid chatHistory: {e}"))
    })?;
    let tools = serde_json::from_value::<Vec<runtara_ai::types::ToolDefinition>>(Value::Array(
        input.tools.clone(),
    ))
    .map_err(|e| AgentError::permanent("AI_CHAT_BAD_TOOLS", format!("invalid tools: {e}")))?;

    let req = runtara_ai::CompletionInvokeRequest {
        integration_id: connection.integration_id.clone(),
        conn_params: connection.parameters.clone(),
        connection_id: connection.connection_id.clone(),
        model_id: input.model.clone(),
        system_prompt: input.system_prompt.clone(),
        user_prompt: input.user_prompt.clone(),
        documents: Vec::new(),
        chat_history,
        tools,
        temperature: input.temperature,
        max_tokens: input.max_tokens.map(|v| v.max(0) as u64),
        output_schema_json: serialize_output_schema(input.output_schema.as_ref())?,
        // Author-configurable per-attempt timeout; None resolves to
        // DEFAULT_STEP_TIMEOUT_MS in run_completion.
        timeout_ms: input.timeout_ms,
        settings: request_settings(
            input.tool_choice.as_ref(),
            &input.stop,
            input.cache,
            input.reasoning.as_ref(),
        )?,
    };

    let response = runtara_ai::run_completion_async(req)
        .await
        .map_err(|e| completion_error("AI_CHAT_COMPLETION_FAILED", e))?;

    build_chat_completion_output(response, input.output_schema.as_ref())
}

fn build_chat_completion_output(
    response: runtara_ai::CompletionResponse,
    output_schema: Option<&Value>,
) -> Result<ChatCompletionOutput, AgentError> {
    let choice = serde_json::to_value(&response.choice).map_err(|e| {
        AgentError::permanent(
            "AI_CHAT_BAD_CHOICE",
            format!("choice serialization failed: {e}"),
        )
    })?;
    let usage = response
        .usage
        .as_ref()
        .and_then(|u| serde_json::to_value(u).ok());

    // When an output schema was requested, parse and validate the final
    // assistant text against it. We surface the result as `structured_output`
    // so `ai-agent-output` can use it as the response value; a response that
    // isn't valid JSON, or that doesn't match the schema, fails the step rather
    // than degrading to the raw text.
    let structured_output = match output_schema {
        Some(schema) => {
            let final_text =
                runtara_ai::message::assistant_text(response.choice.iter()).unwrap_or_default();
            Some(structured_response(&final_text, schema)?)
        }
        None => None,
    };

    Ok(ChatCompletionOutput {
        choice,
        model: response.model,
        usage,
        structured_output,
        stop_reason: response.stop_reason.map(|r| r.as_str().to_owned()),
    })
}

// ============================================================================
// Capability: Ai Agent Turn (tool-loop primitive)
// ============================================================================
//
// One turn of the Ai Agent tool loop. It appends the previous turn's tool
// results to the conversation, runs the LLM, and decides whether the agent is
// done (`complete`) or wants to call tools (`tools`). All conversation state
// management lives here (in Rust) so the direct-WASM emitter's core loop only
// has to: invoke this, dispatch returned tool calls back through the workflow's
// agent invokes, and pass the results into the next turn. Mirrors the generated
// agentic loop body.

#[derive(Debug, Default, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "AI Agent Turn Input")]
pub struct ChatTurnInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(display_name = "Model", description = "Model identifier")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[field(display_name = "Temperature", description = "Sampling temperature")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[field(
        display_name = "Max Tokens",
        description = "Maximum tokens to generate"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i64>,
    #[field(
        display_name = "Output Schema",
        summary = "The shape the answer must have, if it must have one.",
        description = "Optional JSON Schema for structured output"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,

    #[field(display_name = "System Prompt", description = "System instructions")]
    #[serde(default)]
    pub system_prompt: String,
    #[field(
        display_name = "System Prompt Suffix",
        description = "Text appended to the system prompt (e.g. the MCP toolset usage guide)"
    )]
    #[serde(default)]
    pub system_prompt_suffix: String,
    #[field(
        display_name = "User Prompt",
        description = "Original user prompt (sent on the first turn only)"
    )]
    #[serde(default)]
    pub user_prompt: String,
    #[field(
        display_name = "Documents",
        summary = "PDFs or images for the model to read with the first message.",
        description = "Documents the model reads with the first turn's prompt: BlobRefs, PDFs or images. They stay in the conversation by reference."
    )]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub documents: Vec<Value>,
    #[field(
        display_name = "Tools",
        description = "Tool definitions advertised to the model"
    )]
    #[serde(default)]
    pub tools: Vec<Value>,

    #[field(
        display_name = "Chat History",
        summary = "The conversation so far.",
        description = "Accumulated conversation (rig Message JSON)"
    )]
    #[serde(default)]
    pub chat_history: Vec<Value>,
    #[field(display_name = "Iterations", description = "Turns completed so far")]
    #[serde(default)]
    pub iterations: u32,
    #[field(
        display_name = "Tool Call Log",
        description = "Accumulated tool-call log entries"
    )]
    #[serde(default)]
    pub tool_call_log: Vec<Value>,
    #[field(
        display_name = "Pending Tool Results",
        summary = "What the tools the model asked for returned.",
        description = "Results of tools dispatched after the previous turn: [{tool_call_id, content}]"
    )]
    #[serde(default)]
    pub pending_tool_results: Vec<Value>,

    #[field(
        display_name = "Tool Choice",
        summary = "Whether the model must use a tool, may choose, or must not.",
        description = "Whether the model must call tools: \"auto\" (it decides), \"required\" (any tool), \"none\" (no tool), or {\"tool\": \"<name>\"} (that tool)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<Value>,
    #[field(
        display_name = "Stop Sequences",
        description = "Sequences that end the answer when the model writes one"
    )]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stop: Vec<String>,
    #[field(
        display_name = "Cache",
        description = "Ask the provider to cache the request's stable start (system prompt, tools, conversation so far): cheaper repeated calls on Anthropic and Bedrock; OpenAI and Gemini cache on their own"
    )]
    #[serde(default)]
    pub cache: bool,
    #[field(
        display_name = "Reasoning",
        summary = "How much the model thinks before it answers.",
        description = "How much the model thinks before answering: \"low\", \"medium\", \"high\", or {\"effort\": ..., \"budget_tokens\": n}"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Value>,
    #[field(
        display_name = "Stream",
        summary = "Show the answer as it is written.",
        description = "Send the answer's text as it is written, as the run's `ai.output` events: `{text, turn}` pieces, then `{done: true, turn}`. Clients see them live (`run.output` on the run's topic)."
    )]
    #[serde(default)]
    pub stream: bool,
    #[field(
        display_name = "On Invalid",
        summary = "What to do with an answer that does not have the shape asked for.",
        description = "With an output schema, what an answer that does not match it does: \"fail\" (the default) fails the turn; \"return\" returns action \"invalid\" with the errors and the conversation, for the loop to ask again"
    )]
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub on_invalid: String,
    #[field(
        display_name = "Follow Up",
        description = "A user message for this turn, after the tool results: what to fix in an invalid answer, or a person's reply"
    )]
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub follow_up: String,
    #[field(
        display_name = "Turn Timeout (ms)",
        description = "Per-attempt outbound-HTTP timeout for this LLM turn, in milliseconds (defaults to 180000 when absent)",
        example = "180000"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "AI Agent Turn Output")]
pub struct ChatTurnOutput {
    #[field(
        display_name = "Action",
        description = "`tools` to dispatch tool calls, or `complete`"
    )]
    pub action: String,
    #[field(display_name = "Chat History", description = "Updated conversation")]
    pub chat_history: Vec<Value>,
    #[field(
        display_name = "Iterations",
        description = "Turns completed including this one"
    )]
    pub iterations: u32,
    #[field(display_name = "Tool Call Log", description = "Updated tool-call log")]
    pub tool_call_log: Vec<Value>,
    #[field(
        display_name = "Tool Calls",
        description = "Tool calls to dispatch when action is `tools`: [{tool_call_id, name, arguments}]"
    )]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<Value>,
    #[field(
        display_name = "Response",
        description = "Final response when action is `complete` (parsed object for structured output, else string)"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<Value>,
    #[field(
        display_name = "Model",
        description = "Model identifier reported by the provider (or the requested model)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[field(
        display_name = "Usage",
        description = "Token usage statistics, when reported"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
    #[field(
        display_name = "Stop Reason",
        description = "Why the model stopped: end, max_tokens (the answer is cut off), tool_use, stop_sequence, refusal or other"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    #[field(
        display_name = "Validation Errors",
        description = "When action is `invalid`: how the answer fails the output schema"
    )]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub validation_errors: Vec<String>,
}

#[capability(
    module = "ai_tools",
    display_name = "Ai Agent Turn",
    summary = "Run one step of an AI agent: the model answers or asks to use a tool.",
    description = "Run one turn of the Ai Agent tool loop: append prior tool results, call the LLM, and return either a `complete` response or `tools` to dispatch. Used by the direct emitter's tool loop.",
    side_effects = true,
    idempotent = false,
    rate_limited = true,
    tags = "ai,llm,internal"
)]
pub async fn chat_turn(input: ChatTurnInput) -> Result<ChatTurnOutput, AgentError> {
    use runtara_ai::OneOrMany;
    use runtara_ai::message::{Message, ToolResultContent, UserContent};

    let connection = require_connection(input._connection.as_ref())?;
    require_feature(connection, Feature::Chat, input.model.as_deref())?;
    // The connection must be one an AI provider serves; the completion
    // takes the connection's own integration, which says how to speak to it.
    require_provider_for_connection(connection)?;

    let mut history =
        serde_json::from_value::<Vec<Message>>(Value::Array(input.chat_history.clone())).map_err(
            |e| AgentError::permanent("AI_TURN_BAD_HISTORY", format!("invalid chatHistory: {e}")),
        )?;
    let tools = serde_json::from_value::<Vec<runtara_ai::types::ToolDefinition>>(Value::Array(
        input.tools.clone(),
    ))
    .map_err(|e| AgentError::permanent("AI_TURN_BAD_TOOLS", format!("invalid tools: {e}")))?;
    // Tool names captured before `tools` is moved into the completion request,
    // so we can resolve each tool call's name to its index.
    let tool_names: Vec<String> = tools.iter().map(|t| t.name.clone()).collect();

    // Append the previous turn's tool results to the conversation: what each
    // tool answered (text, and documents it returned), and whether it failed.
    // A turn's tool results go back together, in one message: providers
    // take a turn's answers to its calls together.
    let mut returned_documents = false;
    let mut results: Vec<UserContent> = Vec::new();
    for pending in &input.pending_tool_results {
        let id = pending
            .get("tool_call_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let content = tool_result_content(pending.get("content"))?;
        returned_documents |= content
            .iter()
            .any(|part| matches!(part, ToolResultContent::Document(_)));
        results.push(UserContent::ToolResult(runtara_ai::message::ToolResult {
            id,
            content: OneOrMany::many(content).expect("a tool result has content"),
            is_error: pending
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }));
    }
    if let Ok(content) = OneOrMany::many(results) {
        history.push(Message::User { content });
    }

    let iterations = input.iterations + 1;
    let is_first = iterations == 1;
    // A follow-up (what to fix, or a person's reply) after the results.
    if !is_first && !input.follow_up.trim().is_empty() {
        history.push(Message::user(&input.follow_up));
    }
    let documents = if is_first {
        document_refs(None, &input.documents)?
    } else {
        Vec::new()
    };
    if !documents.is_empty() || returned_documents {
        require_feature(connection, Feature::Document, input.model.as_deref())?;
    }
    if !input.on_invalid.is_empty() && !matches!(input.on_invalid.as_str(), "fail" | "return") {
        return Err(AgentError::permanent(
            "AI_TOOLS_INVALID_INPUT",
            format!(
                "on_invalid is \"fail\" or \"return\", not {:?}",
                input.on_invalid
            ),
        ));
    }

    let req = runtara_ai::CompletionInvokeRequest {
        integration_id: connection.integration_id.clone(),
        conn_params: connection.parameters.clone(),
        connection_id: connection.connection_id.clone(),
        model_id: input.model.clone(),
        // The MCP toolset usage guide (if any) is appended to the system prompt,
        // mirroring the generated loop's `system_prompt + mcp_prompt_addition`.
        system_prompt: if input.system_prompt_suffix.is_empty() {
            input.system_prompt.clone()
        } else {
            format!("{}{}", input.system_prompt, input.system_prompt_suffix)
        },
        user_prompt: if is_first {
            input.user_prompt.clone()
        } else {
            String::new()
        },
        documents: documents.clone(),
        chat_history: history.clone(),
        tools,
        temperature: input.temperature,
        max_tokens: input.max_tokens.map(|v| v.max(0) as u64),
        output_schema_json: serialize_output_schema(input.output_schema.as_ref())?,
        // Author-configurable per-attempt timeout; None resolves to
        // DEFAULT_STEP_TIMEOUT_MS in run_completion.
        timeout_ms: input.timeout_ms,
        settings: request_settings(
            input.tool_choice.as_ref(),
            &input.stop,
            input.cache,
            input.reasoning.as_ref(),
        )?,
    };
    let response = if input.stream {
        let mut out = OutputEvents::new(iterations);
        let response = runtara_ai::run_completion_streamed(req, &mut out).await;
        out.end(response.is_ok()).await;
        response
    } else {
        runtara_ai::run_completion_async(req).await
    }
    .map_err(|e| completion_error("AI_TURN_COMPLETION_FAILED", e))?;

    // Record the user message (first turn only) then the assistant message.
    // Its documents stay in the conversation by reference.
    if is_first {
        if documents.is_empty() {
            history.push(Message::user(&input.user_prompt));
        } else {
            let mut content: Vec<UserContent> =
                documents.into_iter().map(UserContent::Document).collect();
            if !input.user_prompt.trim().is_empty() {
                content.push(UserContent::text(&input.user_prompt));
            }
            history.push(Message::User {
                content: OneOrMany::many(content).expect("documents are not empty"),
            });
        }
    }

    build_chat_turn_output(
        response,
        history,
        iterations,
        input.tool_call_log,
        &tool_names,
        input.output_schema.as_ref(),
        input.on_invalid == "return",
    )
}

/// A streamed turn's text, sent as the run's `ai.output` events: in pieces
/// of about a line, so a client sees it as it is written without an event
/// per token. Best effort: a piece that cannot be sent is dropped, and the
/// turn's answer is the same either way.
struct OutputEvents {
    turn: u32,
    pending: String,
}

/// The event kind of a streamed turn's text.
const AI_OUTPUT_EVENT: &str = "ai.output";

impl OutputEvents {
    fn new(turn: u32) -> Self {
        Self {
            turn,
            pending: String::new(),
        }
    }

    async fn send(&self, payload: Value) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = runtara_workflow_sdk::emit_events(&[runtara_workflow_api::Event {
                kind: AI_OUTPUT_EVENT.to_owned(),
                payload,
            }])
            .await;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let _ = (AI_OUTPUT_EVENT, payload);
    }

    async fn flush(&mut self) {
        if !self.pending.is_empty() {
            let text = std::mem::take(&mut self.pending);
            self.send(serde_json::json!({"text": text, "turn": self.turn}))
                .await;
        }
    }

    /// The rest of the text, then the end of the turn's output: `done`, or
    /// `failed` when the answer did not come (what was sent of it is not the
    /// answer, and the turn fails).
    async fn end(&mut self, answered: bool) {
        self.flush().await;
        let end = if answered { "done" } else { "failed" };
        self.send(serde_json::json!({end: true, "turn": self.turn}))
            .await;
    }
}

impl runtara_ai::Pieces for OutputEvents {
    fn piece<'a>(
        &'a mut self,
        text: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + 'a>> {
        Box::pin(async move {
            self.pending.push_str(text);
            if self.pending.len() >= 120 || text.contains('\n') {
                self.flush().await;
            }
        })
    }
}

fn build_chat_turn_output(
    response: runtara_ai::CompletionResponse,
    mut history: Vec<runtara_ai::Message>,
    iterations: u32,
    mut tool_call_log: Vec<Value>,
    tool_names: &[String],
    output_schema: Option<&Value>,
    return_invalid: bool,
) -> Result<ChatTurnOutput, AgentError> {
    use runtara_ai::OneOrMany;
    use runtara_ai::message::{AssistantContent, Message};

    let model = response.model.clone();
    let stop_reason = response.stop_reason.map(|r| r.as_str().to_owned());
    let usage = response
        .usage
        .as_ref()
        .and_then(|u| serde_json::to_value(u).ok());

    let mut tool_calls: Vec<Value> = Vec::new();
    let mut assistant_contents: Vec<AssistantContent> = Vec::new();
    let mut final_text: Option<String> = None;
    for content in response.choice.iter() {
        match content {
            AssistantContent::ToolCall(tc) => {
                assistant_contents.push(AssistantContent::ToolCall(tc.clone()));
                // Resolve the tool name to its index in the advertised tools so
                // the direct loop can dispatch by index (out of range when the
                // model names an unknown tool).
                let tool_index = tool_names
                    .iter()
                    .position(|name| name == &tc.function.name)
                    .unwrap_or(tool_names.len()) as u32;
                tool_calls.push(serde_json::json!({
                    "tool_call_id": tc.id,
                    "name": tc.function.name,
                    "tool_index": tool_index,
                    "arguments": tc.function.arguments,
                }));
                tool_call_log.push(serde_json::json!({
                    "tool_name": tc.function.name,
                    "arguments": tc.function.arguments,
                }));
            }
            AssistantContent::Text(text) => {
                final_text
                    .get_or_insert_with(String::new)
                    .push_str(&text.text);
                assistant_contents.push(AssistantContent::Text(text.clone()));
            }
            // Kept in the conversation, to go back with the turn.
            AssistantContent::Reasoning(reasoning) => {
                assistant_contents.push(AssistantContent::Reasoning(reasoning.clone()));
            }
        }
    }
    if let Ok(contents) = OneOrMany::many(assistant_contents) {
        history.push(Message::Assistant { content: contents });
    }

    let chat_history = history
        .iter()
        .map(|m| serde_json::to_value(m).unwrap_or(Value::Null))
        .collect::<Vec<_>>();

    if tool_calls.is_empty() {
        // Complete: derive the response value. With a declared output schema the
        // final text must parse and validate against it — a non-conforming
        // response fails the turn instead of collapsing to a plain string.
        let text = final_text.unwrap_or_default();
        if return_invalid
            && let Some(schema) = output_schema
            && let (parsed, errors) = schema_errors(&text, schema)
            && !errors.is_empty()
        {
            // The loop decides: ask again (with `follow_up`), or give up.
            return Ok(ChatTurnOutput {
                action: "invalid".to_string(),
                chat_history,
                iterations,
                tool_call_log,
                tool_calls: Vec::new(),
                response: Some(parsed.unwrap_or(Value::String(text))),
                model,
                usage,
                stop_reason,
                validation_errors: errors,
            });
        }
        let response_value = match output_schema {
            Some(schema) => structured_response(&text, schema)?,
            None => Value::String(text),
        };
        Ok(ChatTurnOutput {
            action: "complete".to_string(),
            chat_history,
            iterations,
            tool_call_log,
            tool_calls: Vec::new(),
            response: Some(response_value),
            model,
            usage,
            stop_reason,
            validation_errors: Vec::new(),
        })
    } else {
        Ok(ChatTurnOutput {
            action: "tools".to_string(),
            chat_history,
            iterations,
            tool_call_log,
            tool_calls,
            response: None,
            model,
            usage,
            stop_reason,
            validation_errors: Vec::new(),
        })
    }
}

// ============================================================================
// Capability: Summarize Memory (compaction primitive)
// ============================================================================
//
// Summarize-strategy compaction for an agent loop's conversation memory. Given
// the loop state (`chat_history` + bookkeeping) and a `max_messages` threshold,
// it summarizes the oldest excess messages via one LLM call and replaces them
// with a single `[Previous conversation summary]: …` user message. The
// conditional ("only when over the threshold") lives here in Rust so a loop
// just invokes it unconditionally before saving.

#[derive(Debug, Default, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Summarize Memory Input")]
pub struct SummarizeMemoryInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(display_name = "Model", description = "Model identifier")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[field(
        display_name = "Max Messages",
        description = "Compaction threshold; messages beyond this are summarized"
    )]
    #[serde(default)]
    pub max_messages: u32,
    #[field(
        display_name = "State",
        summary = "The conversation to shorten, as the agent step keeps it.",
        description = "Agent loop state ({chat_history, iterations, tool_call_log})"
    )]
    #[serde(default)]
    pub state: Value,
}

#[derive(Debug, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Summarize Memory Output")]
pub struct SummarizeMemoryOutput {
    #[field(
        display_name = "State",
        description = "The loop state with the conversation compacted (unchanged below the threshold)"
    )]
    pub state: Value,
}

#[capability(
    module = "ai_tools",
    display_name = "Summarize Memory",
    summary = "Shorten a long conversation by summarizing its oldest messages.",
    description = "Summarize-strategy memory compaction: replace the oldest messages beyond max_messages with a single LLM-generated summary.",
    side_effects = true,
    idempotent = false,
    rate_limited = true,
    tags = "ai,llm,internal"
)]
pub async fn summarize_memory(
    input: SummarizeMemoryInput,
) -> Result<SummarizeMemoryOutput, AgentError> {
    use runtara_ai::message::Message;

    let connection = require_connection(input._connection.as_ref())?;
    require_feature(connection, Feature::Chat, input.model.as_deref())?;
    // The connection must be one an AI provider serves; the completion
    // takes the connection's own integration, which says how to speak to it.
    require_provider_for_connection(connection)?;

    let mut state = input.state.clone();
    let history = state
        .get("chat_history")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let max = input.max_messages as usize;
    // Below the threshold: nothing to compact (and no LLM call), exactly as the
    // generated path skips the summarization branch.
    if history.len() <= max {
        return Ok(SummarizeMemoryOutput { state });
    }

    // Cut only right before an assistant message: every tool result kept
    // keeps the call it answers, and the summary (a user message) is
    // followed by the model's turn. With no such place, nothing is cut.
    let Some(excess) = compaction_cut(&history, history.len() - max) else {
        return Ok(SummarizeMemoryOutput { state });
    };
    let summary_prompt = memory_summary_prompt(&history[..excess]);

    let req = runtara_ai::CompletionInvokeRequest {
        integration_id: connection.integration_id.clone(),
        conn_params: connection.parameters.clone(),
        connection_id: connection.connection_id.clone(),
        model_id: input.model.clone(),
        system_prompt: "You are a conversation summarizer. Produce a concise \
                        summary preserving key facts."
            .to_string(),
        user_prompt: summary_prompt,
        documents: Vec::new(),
        chat_history: Vec::new(),
        tools: Vec::new(),
        temperature: None,
        max_tokens: None,
        output_schema_json: None,
        // See note in chat_completion — None resolves to the shared default.
        timeout_ms: None,
        settings: Default::default(),
    };

    // A summarization failure degrades like the generated path: keep the most
    // recent messages (sliding window) without an inserted summary.
    let summary_text = match runtara_ai::run_completion_async(req).await {
        Ok(response) => runtara_ai::message::assistant_text(response.choice.iter())
            .unwrap_or_else(|| "[Summary unavailable]".to_string()),
        Err(_) => "[Summary unavailable]".to_string(),
    };

    // Drop the summarized messages and prepend the summary as a user message,
    // serialized in the same rig Message form chat-turn uses for chat_history.
    let summary_message = serde_json::to_value(Message::user(format!(
        "[Previous conversation summary]: {summary_text}"
    )))
    .unwrap_or(Value::Null);
    let mut compacted: Vec<Value> = Vec::with_capacity(max + 1);
    compacted.push(summary_message);
    compacted.extend_from_slice(&history[excess..]);
    if let Some(obj) = state.as_object_mut() {
        obj.insert("chat_history".to_string(), Value::Array(compacted));
    }

    Ok(SummarizeMemoryOutput { state })
}

/// Where a conversation may be cut to drop at least `at_least` messages:
/// the first assistant message from there on.
fn compaction_cut(history: &[Value], at_least: usize) -> Option<usize> {
    (at_least.max(1)..history.len()).find(|&at| history[at]["role"] == "assistant")
}

/// The prompt asking for a summary of `messages`. Text and tool-call signatures
/// are opaque provider data, so they stay out of it.
fn memory_summary_prompt(messages: &[Value]) -> String {
    let mut messages = messages.to_vec();
    for message in &mut messages {
        match message.get_mut("content") {
            Some(Value::Array(items)) => {
                // The model's thinking (and what the provider redacted of it)
                // is its own, not the conversation's.
                items.retain(|item| item.get("reasoning").is_none());
                for item in items.iter_mut().filter_map(Value::as_object_mut) {
                    item.remove("signature");
                }
            }
            Some(Value::Object(item)) => {
                item.remove("signature");
            }
            _ => {}
        }
    }
    let old_json = serde_json::to_string(&messages).unwrap_or_default();
    format!(
        "Summarize the following conversation history concisely, preserving key \
         facts, decisions, and context:\n{old_json}"
    )
}

// ============================================================================
// Capability 2: Image Generation
// ============================================================================

#[derive(Debug, Default, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "AI Image Generation Input")]
pub struct ImageGenerationInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Provider",
        description = "Optional: the connection decides it. If given, it must be the connection's provider: \"openai\" (OpenAI, Mistral and OpenAI-compatible connections), \"anthropic\", \"bedrock\" or \"gemini\""
    )]
    #[serde(default)]
    pub provider: String,

    #[field(
        display_name = "Prompt",
        description = "Text description of the image to generate",
        example = "A serene landscape with mountains at sunset"
    )]
    #[serde(default)]
    pub prompt: String,

    #[field(
        display_name = "Negative Prompt",
        description = "Elements to exclude from the generated image",
        example = "blurry, low quality, distorted"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub negative_prompt: Option<String>,

    #[field(
        display_name = "Model",
        description = "Image generation model to use. Defaults: OpenAI = gpt-image-2, Gemini = its image model",
        example = "gpt-image-2"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,

    #[field(
        display_name = "Width",
        description = "Desired image width in pixels",
        example = "1024"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<i32>,

    #[field(
        display_name = "Height",
        description = "Desired image height in pixels",
        example = "1024"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<i32>,

    #[field(
        display_name = "Quality",
        description = "Image quality setting: OpenAI gpt-image 'low', 'medium', 'high' or 'auto' (DALL·E 'standard' or 'hd')",
        example = "hd"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,

    #[field(
        display_name = "Style",
        description = "Image style preset (DALL·E 3 only: 'vivid' or 'natural')",
        example = "vivid"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "AI Image Generation Output")]
pub struct ImageGenerationOutput {
    #[field(
        display_name = "Image",
        description = "The image, stored as a blob of the run (a BlobRef): pass it on, or read it with analyze-document"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<Value>,

    #[field(display_name = "Image Data", description = "Base64-encoded image data")]
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub image_data: String,

    #[field(
        display_name = "MIME Type",
        description = "Image format (e.g., 'image/png')"
    )]
    pub mime_type: String,

    #[field(display_name = "Width", description = "Actual image width in pixels")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<i32>,

    #[field(display_name = "Height", description = "Actual image height in pixels")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<i32>,

    #[field(display_name = "Model", description = "Model used for generation")]
    pub model: String,

    #[field(
        display_name = "Revised Prompt",
        description = "AI-revised prompt if the model modified it"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revised_prompt: Option<String>,
}

#[capability(
    module = "ai_tools",
    display_name = "Image Generation",
    summary = "Create images from a description.",
    description = "Generate images using AI image generation models",
    side_effects = true,
    idempotent = false,
    rate_limited = true,
    tags = "ai,llm"
)]
pub async fn image_generation(
    input: ImageGenerationInput,
) -> Result<ImageGenerationOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    require_feature(connection, Feature::ImageGeneration, input.model.as_deref())?;
    let mut out = match provider_for_call(&input.provider, connection)? {
        PROVIDER_OPENAI => image_generation_openai(&input, connection).await,
        PROVIDER_GEMINI => image_generation_gemini(&input, connection).await,
        other => Err(unsupported_provider(other)),
    }?;
    if let Some(image) = image_as_blob(&out.image_data, &out.mime_type, "generated").await? {
        out.image = Some(image);
        out.image_data.clear();
    }
    Ok(out)
}

/// Whether storing a blob failed for good: refused as asked (invalid,
/// denied, too large, over quota, not found), not for the moment.
#[cfg(target_arch = "wasm32")]
fn blob_error_is_permanent(error: &runtara_workflow_sdk::Error) -> bool {
    use runtara_workflow_api::ErrorCode;
    fn permanent(code: &ErrorCode) -> bool {
        match code {
            ErrorCode::Invalid
            | ErrorCode::Denied
            | ErrorCode::NotFound
            | ErrorCode::TooLarge
            | ErrorCode::Unsupported => true,
            ErrorCode::Domain { like, .. } => permanent(like),
            _ => false,
        }
    }
    error.code().is_some_and(permanent)
}

/// An image a model made, stored as a blob of the run: a step's output and
/// its checkpoint then carry a reference, not the image. `None` where the
/// host keeps no blobs (the image stays inline); a failure to store it is
/// the step's.
async fn image_as_blob(
    base64_data: &str,
    mime_type: &str,
    stem: &str,
) -> Result<Option<Value>, AgentError> {
    #[cfg(target_arch = "wasm32")]
    {
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(base64_data.as_bytes())
            .map_err(|e| {
                AgentError::permanent("AI_INVALID_IMAGE", format!("the image is not base64: {e}"))
            })?;
        let media = mime_type.split(';').next().unwrap_or(mime_type).trim();
        let extension = media.rsplit('/').next().unwrap_or("png");
        let filename = format!("{stem}.{extension}");
        match runtara_workflow_sdk::blob_put(bytes, media, Some(&filename)).await {
            Ok(blob) => {
                Ok(Some(serde_json::to_value(blob).map_err(|e| {
                    AgentError::permanent("AI_IMAGE_BLOB", e.to_string())
                })?))
            }
            Err(error)
                if matches!(
                    error.code(),
                    Some(runtara_workflow_api::ErrorCode::Unsupported)
                ) =>
            {
                Ok(None)
            }
            // A store that refuses the image refuses it again: the step
            // fails without asking the provider for (and paying for) another.
            Err(error) if blob_error_is_permanent(&error) => {
                Err(AgentError::permanent("AI_IMAGE_BLOB", error.to_string()))
            }
            Err(error) => Err(AgentError::transient("AI_IMAGE_BLOB", error.to_string())),
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (base64_data, mime_type, stem);
        Ok(None)
    }
}

/// The image model a call uses when it names none.
const DEFAULT_OPENAI_IMAGE_MODEL: &str = "gpt-image-2";

/// DALL·E's parameters are its own: the gpt-image models refuse
/// `response_format` (they answer in base64) and have no `style`.
fn is_dall_e(model: &str) -> bool {
    model.starts_with("dall-e")
}

/// The size an OpenAI image call asks for: the one named, else a square.
fn openai_image_size(width: Option<i32>, height: Option<i32>) -> String {
    match (width, height) {
        (Some(w), Some(h)) => format!("{w}x{h}"),
        _ => "1024x1024".to_string(),
    }
}

/// The first image of an OpenAI images answer, as base64.
fn openai_image(resp: &Value) -> Result<String, AgentError> {
    resp["data"][0]["b64_json"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| {
            AgentError::permanent(
                "OPENAI_INVALID_RESPONSE",
                format!(
                    "no image in the response: {}",
                    truncate(&resp.to_string(), 512)
                ),
            )
        })
}

async fn image_generation_openai(
    input: &ImageGenerationInput,
    connection: &RawConnection,
) -> Result<ImageGenerationOutput, AgentError> {
    let model = input
        .model
        .clone()
        .unwrap_or_else(|| DEFAULT_OPENAI_IMAGE_MODEL.to_string());
    let mut prompt = input.prompt.clone();
    if let Some(ref neg) = input.negative_prompt {
        prompt = format!("{prompt}. Avoid: {neg}");
    }
    let mut body = json!({
        "model": model,
        "prompt": prompt,
        "n": 1,
        "size": openai_image_size(input.width, input.height),
    });
    if let Some(ref quality) = input.quality {
        body["quality"] = json!(quality);
    }
    if is_dall_e(&model) {
        body["response_format"] = json!("b64_json");
        if let Some(ref style) = input.style {
            body["style"] = json!(style);
        }
    }

    let resp = openai_post(
        connection,
        "/v1/images/generations",
        body,
        runtara_dsl::DEFAULT_STEP_TIMEOUT_MS,
    )
    .await?;
    let image_data = openai_image(&resp)?;
    let revised_prompt = resp["data"][0]["revised_prompt"]
        .as_str()
        .map(|s| s.to_string());

    Ok(ImageGenerationOutput {
        image: None,
        mime_type: gemini_image_mime(&image_data).to_string(),
        image_data,
        width: input.width.or(Some(1024)),
        height: input.height.or(Some(1024)),
        model,
        revised_prompt,
    })
}

// ============================================================================
// Capability 3: Vision to Text
// ============================================================================

#[derive(Debug, Default, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "AI Vision to Text Input")]
pub struct VisionToTextInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Provider",
        description = "Optional: the connection decides it. If given, it must be the connection's provider: \"openai\" (OpenAI, Mistral and OpenAI-compatible connections), \"anthropic\", \"bedrock\" or \"gemini\""
    )]
    #[serde(default)]
    pub provider: String,

    #[field(
        display_name = "Prompt",
        description = "Question or instruction about the image",
        example = "Describe what you see in this image"
    )]
    #[serde(default)]
    pub prompt: String,

    #[field(
        display_name = "Image Data",
        summary = "The image itself, if you do not give its web address.",
        description = "Base64-encoded image data (provide either image_data or image_url)",
        example = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk..."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_data: Option<String>,

    #[field(
        display_name = "Image URL",
        description = "URL of the image to analyze (provide either image_data or image_url)",
        example = "https://example.com/image.png"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,

    #[field(
        display_name = "Model",
        description = "Vision model to use",
        example = "gpt-5.5"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,

    #[field(
        display_name = "Max Tokens",
        description = "Maximum number of tokens to generate",
        example = "1024"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i32>,

    #[field(
        display_name = "Temperature",
        description = "Sampling temperature",
        example = "0.7"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,

    #[field(
        display_name = "Output Schema",
        summary = "The shape the answer must have, if it must have one.",
        description = "Optional JSON schema for structured output. When provided, the model returns JSON conforming to this schema.",
        example = "{\"type\": \"object\", \"properties\": {\"objects\": {\"type\": \"array\"}}}"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "AI Vision to Text Output")]
pub struct VisionToTextOutput {
    #[field(
        display_name = "Text",
        description = "The generated text description or analysis"
    )]
    pub text: String,

    #[field(display_name = "Model", description = "Model used for analysis")]
    pub model: String,

    #[field(display_name = "Usage", description = "Token usage statistics")]
    pub usage: LlmUsage,

    #[field(
        display_name = "Structured Output",
        description = "Parsed JSON output when output_schema was provided"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_output: Option<Value>,
}

#[capability(
    module = "ai_tools",
    display_name = "Vision to Text",
    summary = "Describe an image, or pull details out of it.",
    description = "Analyze images and generate text descriptions. Supports optional structured output via output_schema.",
    side_effects = true,
    idempotent = false,
    rate_limited = true,
    tags = "ai,llm"
)]
pub async fn vision_to_text(input: VisionToTextInput) -> Result<VisionToTextOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    require_feature(connection, Feature::VisionToText, input.model.as_deref())?;
    match provider_for_call(&input.provider, connection)? {
        PROVIDER_OPENAI => vision_to_text_openai(&input, connection).await,
        PROVIDER_BEDROCK => vision_to_text_bedrock(&input, connection).await,
        PROVIDER_GEMINI => vision_to_text_gemini(&input, connection).await,
        PROVIDER_ANTHROPIC => vision_to_text_anthropic(&input, connection).await,
        other => Err(unsupported_provider(other)),
    }
}

async fn vision_to_text_openai(
    input: &VisionToTextInput,
    connection: &RawConnection,
) -> Result<VisionToTextOutput, AgentError> {
    if input.image_data.is_none() && input.image_url.is_none() {
        return Err(AgentError::permanent(
            "AI_TOOLS_INVALID_INPUT",
            "Either image_data or image_url is required",
        ));
    }

    let mut content = vec![json!({"type": "text", "text": input.prompt})];
    if let Some(ref url) = input.image_url {
        content.push(json!({"type": "image_url", "image_url": {"url": url}}));
    } else if let Some(ref data) = input.image_data {
        content.push(json!({
            "type": "image_url",
            "image_url": {"url": format!("data:image/png;base64,{data}")}
        }));
    }

    let model = openai_family_model(input.model.as_ref(), connection, DEFAULT_OPENAI_MODEL)?;

    let mut body = json!({
        "model": model,
        "messages": [{"role": "user", "content": content}],
    });
    if let Some(max_tokens) = input.max_tokens {
        body[openai_max_tokens_field(connection)] = json!(max_tokens);
    }
    if let Some(temperature) = input.temperature {
        body["temperature"] = json!(temperature);
    }

    let resp = openai_post(connection, "/v1/chat/completions", body, 120_000).await?;
    let text = openai_extract_content(&resp)?;
    let model_used = resp["model"].as_str().unwrap_or("unknown").to_string();
    let usage = extract_openai_usage(&resp);
    let structured_output = input
        .output_schema
        .as_ref()
        .map(|schema| structured_response(&text, schema))
        .transpose()?;

    Ok(VisionToTextOutput {
        text,
        model: model_used,
        usage,
        structured_output,
    })
}

async fn vision_to_text_bedrock(
    input: &VisionToTextInput,
    connection: &RawConnection,
) -> Result<VisionToTextOutput, AgentError> {
    if input.image_data.is_none() && input.image_url.is_none() {
        return Err(AgentError::permanent(
            "AI_TOOLS_INVALID_INPUT",
            "Either image_data or image_url is required",
        ));
    }

    // Bedrock vision only supports base64 image data, not URLs.
    if input.image_url.is_some() && input.image_data.is_none() {
        return Err(AgentError::permanent(
            "AI_TOOLS_INVALID_INPUT",
            "Bedrock vision requires base64-encoded image_data, not URLs",
        ));
    }

    let model = input
        .model
        .clone()
        .unwrap_or_else(|| DEFAULT_BEDROCK_MODEL.to_string());

    // Only Anthropic Claude models support vision in Bedrock.
    require_feature(connection, Feature::VisionToText, Some(&model))?;

    let image = input.image_data.as_deref().unwrap_or_default();
    let body = bedrock_converse_body(
        json!([bedrock_image_block(image), {"text": input.prompt}]),
        None,
        BedrockInference {
            max_tokens: input.max_tokens,
            temperature: input.temperature,
            top_p: None,
            stop_sequences: None,
        },
        input.output_schema.as_ref(),
    );
    let resp = bedrock_post(connection, &bedrock_converse_path(&model), body, 120_000).await?;
    let text = bedrock_converse_text(&resp)?;
    let usage = bedrock_converse_usage(&resp);
    let structured_output = input
        .output_schema
        .as_ref()
        .map(|schema| structured_response(&text, schema))
        .transpose()?;

    Ok(VisionToTextOutput {
        text,
        model,
        usage,
        structured_output,
    })
}

// ============================================================================
// Capability 4: Vision to Image
// ============================================================================

#[derive(Debug, Default, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "AI Vision to Image Input")]
pub struct VisionToImageInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Provider",
        description = "Optional: the connection decides it. If given, it must be the connection's provider: \"openai\" (OpenAI, Mistral and OpenAI-compatible connections), \"anthropic\", \"bedrock\" or \"gemini\""
    )]
    #[serde(default)]
    pub provider: String,

    #[field(
        display_name = "Prompt",
        description = "Instructions for how to modify the image",
        example = "Add dramatic lighting to the scene"
    )]
    #[serde(default)]
    pub prompt: String,

    #[field(
        display_name = "Image Data",
        summary = "The image to edit.",
        description = "Base64-encoded source image to edit",
        example = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk..."
    )]
    #[serde(default)]
    pub image_data: String,

    #[field(
        display_name = "Mask Data",
        summary = "The part of the image to change, if not all of it.",
        description = "Optional base64-encoded mask for selective editing",
        example = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk..."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask_data: Option<String>,

    #[field(
        display_name = "Model",
        description = "Image editing model to use. Defaults: OpenAI = gpt-image-2, Gemini = its image model",
        example = "gpt-image-2"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,

    #[field(
        display_name = "Width",
        description = "Desired output width in pixels",
        example = "1024"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<i32>,

    #[field(
        display_name = "Height",
        description = "Desired output height in pixels",
        example = "1024"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<i32>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "AI Vision to Image Output")]
pub struct VisionToImageOutput {
    #[field(
        display_name = "Image",
        description = "The image, stored as a blob of the run (a BlobRef): pass it on, or read it with analyze-document"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<Value>,

    #[field(
        display_name = "Image Data",
        description = "Base64-encoded modified image"
    )]
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub image_data: String,

    #[field(
        display_name = "MIME Type",
        description = "Image format (e.g., 'image/png')"
    )]
    pub mime_type: String,

    #[field(display_name = "Width", description = "Actual output width in pixels")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<i32>,

    #[field(
        display_name = "Height",
        description = "Actual output height in pixels"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<i32>,

    #[field(display_name = "Model", description = "Model used for editing")]
    pub model: String,
}

#[capability(
    module = "ai_tools",
    display_name = "Vision to Image",
    summary = "Edit an image with an AI model.",
    description = "Edit and manipulate images using AI models",
    side_effects = true,
    idempotent = false,
    rate_limited = true,
    tags = "ai,llm"
)]
pub async fn vision_to_image(input: VisionToImageInput) -> Result<VisionToImageOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    require_feature(connection, Feature::ImageEditing, input.model.as_deref())?;
    let mut out = match provider_for_call(&input.provider, connection)? {
        PROVIDER_OPENAI => vision_to_image_openai(&input, connection).await,
        PROVIDER_GEMINI => vision_to_image_gemini(&input, connection).await,
        other => Err(unsupported_provider(other)),
    }?;
    if let Some(image) = image_as_blob(&out.image_data, &out.mime_type, "edited").await? {
        out.image = Some(image);
        out.image_data.clear();
    }
    Ok(out)
}

/// A multipart/form-data body: text fields, then files. The boundary is
/// one no field's bytes contain.
fn multipart_body(fields: &[(&str, &str)], files: &[(&str, &str, &[u8])]) -> (String, Vec<u8>) {
    let mut boundary = "runtara-boundary-7f3a9c".to_string();
    while fields.iter().any(|(_, value)| value.contains(&boundary))
        || files.iter().any(|(_, _, bytes)| {
            bytes
                .windows(boundary.len())
                .any(|w| w == boundary.as_bytes())
        })
    {
        boundary.push('x');
    }
    let mut body = Vec::new();
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    for (name, filename, bytes) in files {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\nContent-Type: image/png\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (boundary, body)
}

fn decode_image(name: &str, data: &str) -> Result<Vec<u8>, AgentError> {
    use base64::Engine as _;
    let data = data.split_once(";base64,").map_or(data, |(_, data)| data);
    base64::engine::general_purpose::STANDARD
        .decode(data.trim())
        .map_err(|e| {
            AgentError::permanent(
                "AI_TOOLS_INVALID_INPUT",
                format!("{name} is not base64-encoded image data: {e}"),
            )
        })
}

/// An image edit: the image (and the mask, if any) sent as files of a
/// multipart request to `/v1/images/edits`, the one edit endpoint current
/// image models have.
async fn vision_to_image_openai(
    input: &VisionToImageInput,
    connection: &RawConnection,
) -> Result<VisionToImageOutput, AgentError> {
    let model = input
        .model
        .clone()
        .unwrap_or_else(|| DEFAULT_OPENAI_IMAGE_MODEL.to_string());
    let image = decode_image("image_data", &input.image_data)?;
    let mask = input
        .mask_data
        .as_deref()
        .map(|mask| decode_image("mask_data", mask))
        .transpose()?;
    let size = openai_image_size(input.width, input.height);
    let mut fields = vec![
        ("model", model.as_str()),
        ("prompt", input.prompt.as_str()),
        ("n", "1"),
        ("size", size.as_str()),
    ];
    if is_dall_e(&model) {
        fields.push(("response_format", "b64_json"));
    }
    let mut files: Vec<(&str, &str, &[u8])> = vec![("image", "image.png", &image)];
    if let Some(mask) = &mask {
        files.push(("mask", "mask.png", mask));
    }
    let (boundary, body) = multipart_body(&fields, &files);

    let client = runtara_http::HttpClient::with_timeout(Duration::from_millis(
        runtara_dsl::DEFAULT_STEP_TIMEOUT_MS,
    ));
    let response = client
        .request("POST", "/v1/images/edits")
        .header(
            "Content-Type",
            &format!("multipart/form-data; boundary={boundary}"),
        )
        .connection_id(&connection.connection_id)
        .ai_provider(PROVIDER_OPENAI)
        .body_bytes(&body)
        .call_agent_async()
        .await
        .map_err(|e| {
            AgentError::transient(
                "NETWORK_ERROR",
                format!("OpenAI request to /v1/images/edits failed: {e}"),
            )
        })?;
    if !(200..300).contains(&response.status) {
        let status = response.status;
        let body_text = String::from_utf8_lossy(&response.body).to_string();
        let (category, code) = classify_http_status(status);
        let message = format!("OpenAI HTTP {status}: {}", truncate(&body_text, 512));
        let err = if category == "transient" {
            AgentError::transient(code, message)
        } else {
            AgentError::permanent(code, message)
        };
        return Err(err
            .with_attr("status_code", status.to_string())
            .with_attr("path", "/v1/images/edits"));
    }
    let resp: Value = serde_json::from_slice(&response.body).map_err(|e| {
        AgentError::permanent(
            "RESPONSE_PARSE_ERROR",
            format!("OpenAI response parse error: {e}"),
        )
    })?;
    let image_data = openai_image(&resp)?;

    Ok(VisionToImageOutput {
        image: None,
        mime_type: gemini_image_mime(&image_data).to_string(),
        image_data,
        width: input.width.or(Some(1024)),
        height: input.height.or(Some(1024)),
        model,
    })
}

// ============================================================================
// Capability 5: Embed Text
// ============================================================================

const AI_EMBED_TEXT_BATCH_CAP: usize = 2048;
const AI_EMBED_TEXT_MAX_DIM: u32 = 4096;

#[derive(Debug, Default, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "AI Embed Text Input")]
pub struct EmbedTextInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Provider",
        description = "Optional: the connection decides it. If given, it must be the connection's provider: \"openai\" (OpenAI, Mistral and OpenAI-compatible connections), \"anthropic\", \"bedrock\" or \"gemini\""
    )]
    #[serde(default)]
    pub provider: String,

    #[field(
        display_name = "Texts",
        description = "Batch of input strings to embed. Provider-specific batch limits apply (OpenAI ≤2048; Bedrock Titan loops sequentially; Gemini is sent in batches of 100).",
        example = "[\"hello\", \"world\"]"
    )]
    #[serde(default)]
    pub texts: Vec<String>,

    #[field(
        display_name = "Model",
        description = "Embedding model override. Defaults: OpenAI = text-embedding-3-small, Bedrock = amazon.titan-embed-text-v2:0, Gemini = gemini-embedding-2",
        example = "text-embedding-3-small"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,

    #[field(
        display_name = "Dimension",
        description = "Optional output dimension. Must match the target Vector column. Workflow author is responsible for alignment.",
        example = "1536"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimension: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "AI Embed Text Output")]
pub struct EmbedTextOutput {
    #[field(
        display_name = "Embeddings",
        description = "One f32 vector per input string, in the same order as the input. Cast to f32 to match pgvector storage."
    )]
    pub embeddings: Vec<Vec<f32>>,

    #[field(
        display_name = "Model",
        description = "The model that produced the embeddings"
    )]
    pub model: String,

    #[field(
        display_name = "Dimension",
        description = "Dimensionality of each returned vector"
    )]
    pub dimension: u32,

    #[field(display_name = "Usage", description = "Token usage statistics")]
    pub usage: LlmUsage,
}

#[capability(
    module = "ai_tools",
    display_name = "Embed Text",
    summary = "Turn text into numbers that let you find similar text.",
    description = "Generate vector embeddings for one or more strings. Use the result to populate a Vector column for similarity search.",
    side_effects = true,
    idempotent = false,
    rate_limited = true,
    tags = "ai,llm"
)]
pub async fn embed_text(input: EmbedTextInput) -> Result<EmbedTextOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    require_feature(connection, Feature::Embeddings, input.model.as_deref())?;
    let provider = provider_for_call(&input.provider, connection)?;

    // Validation (mirrors legacy ai_embed_text)
    if input.texts.is_empty() {
        return Err(AgentError::permanent(
            "AI_TOOLS_INVALID_INPUT",
            "`texts` must contain at least one entry",
        ));
    }
    if input.texts.iter().any(|t| t.is_empty()) {
        return Err(AgentError::permanent(
            "AI_TOOLS_INVALID_INPUT",
            "`texts` entries must be non-empty",
        ));
    }
    if input.texts.len() > AI_EMBED_TEXT_BATCH_CAP {
        return Err(AgentError::permanent(
            "AI_TOOLS_BATCH_TOO_LARGE",
            format!(
                "`texts` batch size {} exceeds cap {}",
                input.texts.len(),
                AI_EMBED_TEXT_BATCH_CAP
            ),
        )
        .with_attr_value("batch", json!(input.texts.len()))
        .with_attr_value("cap", json!(AI_EMBED_TEXT_BATCH_CAP)));
    }
    if let Some(d) = input.dimension
        && (d == 0 || d > AI_EMBED_TEXT_MAX_DIM)
    {
        return Err(AgentError::permanent(
            "AI_TOOLS_INVALID_INPUT",
            format!("`dimension` must be in 1..={}", AI_EMBED_TEXT_MAX_DIM),
        ));
    }

    match provider {
        PROVIDER_OPENAI => embed_text_openai(&input, connection).await,
        PROVIDER_BEDROCK => embed_text_bedrock(&input, connection).await,
        PROVIDER_GEMINI => embed_text_gemini(&input, connection).await,
        other => Err(unsupported_provider(other)),
    }
}

async fn embed_text_openai(
    input: &EmbedTextInput,
    connection: &RawConnection,
) -> Result<EmbedTextOutput, AgentError> {
    let model = embedding_model(input.model.as_ref(), connection)?;

    let mut body = json!({
        "model": model,
        "input": input.texts,
    });
    if let Some(dim) = input.dimension {
        body["dimensions"] = json!(dim);
    }

    let resp = openai_post(connection, "/v1/embeddings", body, 60_000).await?;

    let data = resp["data"].as_array().ok_or_else(|| {
        AgentError::permanent(
            "OPENAI_INVALID_RESPONSE",
            "Missing data array in OpenAI embeddings response",
        )
    })?;

    let mut embeddings: Vec<Vec<f32>> = Vec::with_capacity(data.len());
    for item in data {
        let arr = item["embedding"].as_array().ok_or_else(|| {
            AgentError::permanent(
                "OPENAI_INVALID_RESPONSE",
                "Missing embedding array in OpenAI response item",
            )
        })?;
        let vec: Vec<f32> = arr
            .iter()
            .map(|v| v.as_f64().unwrap_or(0.0) as f32)
            .collect();
        embeddings.push(vec);
    }

    let dimension = embeddings.first().map(|v| v.len() as u32).unwrap_or(0);
    let prompt_tokens = resp["usage"]["prompt_tokens"].as_i64().unwrap_or(0) as i32;
    let total_tokens = resp["usage"]["total_tokens"].as_i64().unwrap_or(0) as i32;
    let model_used = resp["model"].as_str().unwrap_or(&model).to_string();

    Ok(EmbedTextOutput {
        embeddings,
        model: model_used,
        dimension,
        usage: LlmUsage {
            prompt_tokens,
            completion_tokens: 0,
            total_tokens,
        },
    })
}

async fn embed_text_bedrock(
    input: &EmbedTextInput,
    connection: &RawConnection,
) -> Result<EmbedTextOutput, AgentError> {
    let model = embedding_model(input.model.as_ref(), connection)?;

    // Anthropic models do not support embeddings in Bedrock.
    require_feature(connection, Feature::Embeddings, Some(&model))?;

    // Titan has no batch endpoint — issue one call per input and accumulate.
    let mut embeddings: Vec<Vec<f32>> = Vec::with_capacity(input.texts.len());
    let mut prompt_tokens = 0i32;

    for text in &input.texts {
        let mut body = json!({"inputText": text});
        if let Some(dim) = input.dimension {
            body["dimensions"] = json!(dim);
        }

        let path = format!("/model/{}/invoke", model);
        let resp = bedrock_post(connection, &path, body, 60_000).await?;

        let arr = resp["embedding"].as_array().ok_or_else(|| {
            AgentError::permanent(
                "BEDROCK_INVALID_RESPONSE",
                "Bedrock embedding response missing `embedding` array",
            )
        })?;
        let vec: Vec<f32> = arr
            .iter()
            .map(|v| v.as_f64().unwrap_or(0.0) as f32)
            .collect();
        embeddings.push(vec);

        prompt_tokens += resp["inputTextTokenCount"].as_i64().unwrap_or(0) as i32;
    }

    let dimension = embeddings.first().map(|v| v.len() as u32).unwrap_or(0);

    // Verify dimension matches caller's requested dimension.
    if let Some(req_dim) = input.dimension
        && dimension != req_dim
    {
        return Err(AgentError::permanent(
            "BEDROCK_DIMENSION_MISMATCH",
            format!(
                "Requested dimension {} but Bedrock returned {}",
                req_dim, dimension
            ),
        ));
    }

    Ok(EmbedTextOutput {
        embeddings,
        model,
        dimension,
        usage: LlmUsage {
            prompt_tokens,
            completion_tokens: 0,
            total_tokens: prompt_tokens,
        },
    })
}

// ============================================================================
// Bedrock request builders
// ============================================================================

/// What a Bedrock Converse call is asked to generate within.
struct BedrockInference<'a> {
    max_tokens: Option<i32>,
    temperature: Option<f64>,
    top_p: Option<f64>,
    stop_sequences: Option<&'a [String]>,
}

/// A Bedrock Converse request: one shape for every model and inference
/// profile Bedrock serves, as `runtara-ai`'s Bedrock provider sends.
fn bedrock_converse_body(
    content: Value,
    system: Option<&str>,
    inference: BedrockInference<'_>,
    output_schema: Option<&Value>,
) -> Value {
    let mut config = json!({"maxTokens": inference.max_tokens.unwrap_or(4096)});
    if let Some(temperature) = inference.temperature {
        config["temperature"] = json!(temperature);
    }
    if let Some(top_p) = inference.top_p {
        config["topP"] = json!(top_p);
    }
    if let Some(stop) = inference.stop_sequences {
        config["stopSequences"] = json!(stop);
    }
    let mut body = json!({
        "messages": [{"role": "user", "content": content}],
        "inferenceConfig": config,
    });
    if let Some(system) = system {
        body["system"] = json!([{"text": system}]);
    }
    if let Some(schema) = output_schema
        && let Some(Value::Object(params)) = runtara_ai::provider::structured_output_params(
            runtara_ai::provider::PROVIDER_BEDROCK,
            schema.clone(),
        )
    {
        for (key, value) in params {
            body[key] = value;
        }
    }
    body
}

fn bedrock_converse_path(model: &str) -> String {
    format!("/model/{model}/converse")
}

/// An image for Converse, in the format its data says it is.
fn bedrock_image_block(image_data: &str) -> Value {
    let format = gemini_image_mime(image_data).trim_start_matches("image/");
    json!({"image": {"format": format, "source": {"bytes": image_data}}})
}

/// The answer's text: its text blocks, in order. Reasoning blocks are not
/// the answer.
fn bedrock_converse_text(resp: &Value) -> Result<String, AgentError> {
    let text: String = resp["output"]["message"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| block["text"].as_str())
        .collect();
    if text.is_empty() {
        return Err(AgentError::permanent(
            "BEDROCK_INVALID_RESPONSE",
            format!(
                "no text in the response (stopReason {}): {}",
                resp["stopReason"].as_str().unwrap_or("none"),
                truncate(&resp.to_string(), 512)
            ),
        ));
    }
    Ok(text)
}

fn bedrock_converse_usage(resp: &Value) -> LlmUsage {
    let count = |key: &str| resp["usage"][key].as_i64().unwrap_or(0) as i32;
    LlmUsage {
        prompt_tokens: count("inputTokens"),
        completion_tokens: count("outputTokens"),
        total_tokens: count("totalTokens"),
    }
}

// ============================================================================
// Shared utilities
// ============================================================================

fn extract_openai_usage(resp: &Value) -> LlmUsage {
    LlmUsage {
        prompt_tokens: resp["usage"]["prompt_tokens"].as_i64().unwrap_or(0) as i32,
        completion_tokens: resp["usage"]["completion_tokens"].as_i64().unwrap_or(0) as i32,
        total_tokens: resp["usage"]["total_tokens"].as_i64().unwrap_or(0) as i32,
    }
}

/// The answer's text. OpenAI sends a string; Mistral, and other
/// OpenAI-compatible APIs, may send a list of content chunks, whose text
/// chunks are the answer. With no text, the error says what came instead.
fn openai_extract_content(resp: &Value) -> Result<String, AgentError> {
    let message = &resp["choices"][0]["message"];
    match &message["content"] {
        Value::String(text) => return Ok(text.clone()),
        Value::Array(chunks) => {
            let text: Vec<&str> = chunks
                .iter()
                .filter(|chunk| chunk["type"] == "text")
                .filter_map(|chunk| chunk["text"].as_str())
                .collect();
            if !text.is_empty() {
                return Ok(text.concat());
            }
        }
        _ => {}
    }
    let finish_reason = resp["choices"][0]["finish_reason"]
        .as_str()
        .unwrap_or("none");
    let detail = message["refusal"]
        .as_str()
        .map(|refusal| format!("refusal: {refusal}"))
        .unwrap_or_else(|| truncate(&resp.to_string(), 512));
    Err(AgentError::permanent(
        "OPENAI_INVALID_RESPONSE",
        format!("no text in the response (finish_reason {finish_reason}): {detail}"),
    )
    .with_attr("finish_reason", finish_reason))
}

/// The field a token limit goes in: OpenAI's own API takes
/// `max_completion_tokens` of every model (its newer ones refuse
/// `max_tokens`); the other APIs of its protocol take `max_tokens`.
fn openai_max_tokens_field(connection: &RawConnection) -> &'static str {
    if connection.integration_id == "openai_api_key" {
        "max_completion_tokens"
    } else {
        "max_tokens"
    }
}

/// Try to parse text as JSON when output_schema was provided. Returns None if
/// no schema was provided or if parsing fails.
/// Serialize a declared output schema for `runtara_ai::CompletionInvokeRequest`.
///
/// A schema that can't be serialized would otherwise degrade to an empty string
/// and silently disable structured output for the whole call.
fn serialize_output_schema(schema: Option<&Value>) -> Result<Option<String>, AgentError> {
    schema
        .map(|schema| {
            serde_json::to_string(schema).map_err(|e| {
                AgentError::permanent(
                    "AI_STRUCTURED_OUTPUT_BAD_SCHEMA",
                    format!("output schema could not be serialized: {e}"),
                )
            })
        })
        .transpose()
}

/// Turn a model's final text into the structured response promised by a
/// declared `output_schema`.
///
/// Both failure modes are hard errors: a response that isn't JSON, or one that
/// doesn't match the declared schema, means the step's output contract was
/// violated and downstream mappings would silently read the wrong shape.
/// Mirrors how the `text-completion` structured paths propagate parse failures.
fn structured_response(text: &str, schema: &Value) -> Result<Value, AgentError> {
    let value: Value = serde_json::from_str(text).map_err(|e| {
        AgentError::permanent(
            "AI_STRUCTURED_OUTPUT_INVALID",
            format!(
                "an output schema was declared but the response is not valid JSON: {e}; response: {}",
                truncate(text, 500)
            ),
        )
    })?;

    runtara_dsl::schema_validate::validate_against_json_schema(&value, schema).map_err(
        |errors| {
            AgentError::permanent(
                "AI_STRUCTURED_OUTPUT_SCHEMA_MISMATCH",
                format!(
                    "the response does not match the declared output schema: {}",
                    errors.join("; ")
                ),
            )
        },
    )?;

    Ok(value)
}

/// How an answer fails its schema: why it is not JSON, or where it does not
/// match. Empty when it matches.
fn schema_errors(text: &str, schema: &Value) -> (Option<Value>, Vec<String>) {
    match serde_json::from_str::<Value>(text) {
        Err(e) => (None, vec![format!("the answer is not valid JSON: {e}")]),
        Ok(value) => {
            match runtara_dsl::schema_validate::validate_against_json_schema(&value, schema) {
                Ok(()) => (Some(value), Vec::new()),
                Err(errors) => (Some(value), errors),
            }
        }
    }
}

/// What the model is told when its answer does not match the schema.
fn repair_prompt(errors: &[String]) -> String {
    format!(
        "Your answer does not match the required JSON schema: {}. \
         Answer again with JSON that matches it, and nothing else.",
        errors.join("; ")
    )
}

/// Tool choice, stop sequences, caching and reasoning, from a capability's
/// inputs.
fn request_settings(
    tool_choice: Option<&Value>,
    stop: &[String],
    cache: bool,
    reasoning: Option<&Value>,
) -> Result<runtara_ai::RequestSettings, AgentError> {
    let invalid = |message: String| AgentError::permanent("AI_TOOLS_INVALID_INPUT", message);
    let tool_choice = match tool_choice {
        None | Some(Value::Null) => None,
        Some(Value::String(choice)) => Some(match choice.as_str() {
            "auto" => runtara_ai::ToolChoice::Auto,
            "required" => runtara_ai::ToolChoice::Required,
            "none" => runtara_ai::ToolChoice::None,
            other => {
                return Err(invalid(format!(
                    "tool_choice is \"auto\", \"required\", \"none\" or {{\"tool\": name}}, not {other:?}"
                )));
            }
        }),
        Some(Value::Object(map)) => match map.get("tool").and_then(Value::as_str) {
            Some(name) if !name.is_empty() => Some(runtara_ai::ToolChoice::Tool(name.to_owned())),
            _ => return Err(invalid("tool_choice {\"tool\": name} names no tool".into())),
        },
        Some(other) => return Err(invalid(format!("tool_choice cannot be {other}"))),
    };
    let reasoning = match reasoning {
        None | Some(Value::Null) => None,
        Some(Value::String(effort)) => Some(runtara_ai::Reasoning {
            effort: Some(
                serde_json::from_value(Value::String(effort.clone())).map_err(|_| {
                    invalid(format!(
                        "reasoning effort {effort:?} is not low, medium or high"
                    ))
                })?,
            ),
            budget_tokens: None,
        }),
        Some(value) => Some(
            serde_json::from_value(value.clone())
                .map_err(|e| invalid(format!("reasoning: {e}")))?,
        ),
    };
    Ok(runtara_ai::RequestSettings {
        tool_choice,
        stop: stop.to_vec(),
        cache,
        reasoning,
    })
}

/// A tool's result as the model reads it: text, and any documents (BlobRefs)
/// it returned, alone or in a list.
fn tool_result_content(
    content: Option<&Value>,
) -> Result<Vec<runtara_ai::message::ToolResultContent>, AgentError> {
    use runtara_ai::message::ToolResultContent;
    let is_blob = |value: &Value| runtara_dsl::blob_ref::is_blob_ref_value(value);
    Ok(match content {
        None | Some(Value::Null) => vec![ToolResultContent::text("")],
        Some(Value::String(text)) => vec![ToolResultContent::text(text.clone())],
        Some(value) if is_blob(value) => vec![ToolResultContent::Document(document_ref(value)?)],
        Some(Value::Array(items)) if items.iter().any(is_blob) => {
            let mut parts = Vec::new();
            let rest: Vec<&Value> = items.iter().filter(|item| !is_blob(item)).collect();
            if !rest.is_empty() {
                parts.push(ToolResultContent::text(
                    Value::from(rest.into_iter().cloned().collect::<Vec<_>>()).to_string(),
                ));
            }
            for item in items.iter().filter(|item| is_blob(item)) {
                parts.push(ToolResultContent::Document(document_ref(item)?));
            }
            parts
        }
        Some(other) => vec![ToolResultContent::text(other.to_string())],
    })
}

/// A failed LLM call as an agent error. A provider throttle becomes
/// `AI_RATE_LIMITED`, which the workflow runtime retries within the
/// workflow's rate-limit budget; a request the provider refused (bad
/// credentials, an unknown model) is permanent; any other failure is
/// transient. Both keep `code`.
fn completion_error(code: &str, failure: runtara_ai::CompletionFailure) -> AgentError {
    let code = failure.code.unwrap_or(code);
    if failure.permanent {
        return AgentError::permanent(code, failure.message);
    }
    let Some(status) = failure.rate_limited_status else {
        return AgentError::transient(code, failure.message);
    };
    let error = AgentError::transient("AI_RATE_LIMITED", failure.message)
        .with_attr("status_code", status.to_string());
    match failure.retry_after_ms {
        Some(ms) => error.with_retry_after_ms(ms),
        None => error,
    }
}

/// Whether a provider's HTTP error may pass on a retry, as `runtara-ai`
/// decides it (`CompletionError::from_http_status`): a throttle, a timeout,
/// a conflict and an outage may; any other 4xx, and a 501 (the server cannot
/// do it at all), will not.
fn classify_http_status(status: u16) -> (&'static str, &'static str) {
    match status {
        429 => ("transient", "HTTP_429"),
        408 | 409 => ("transient", "HTTP_4XX"),
        501 => ("permanent", "HTTP_5XX"),
        500..=599 => ("transient", "HTTP_5XX"),
        _ => ("permanent", "HTTP_4XX"),
    }
}

fn parse_retry_after(headers: &HashMap<String, String>) -> Option<u64> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("retry-after-ms"))
        .and_then(|(_, v)| v.parse::<u64>().ok())
        .or_else(|| {
            headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("retry-after"))
                .and_then(|(_, v)| v.parse::<u64>().ok())
                .map(|s| s * 1000)
        })
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        // Provider error bodies can hold non-ASCII text: cut on a char boundary.
        let end = (0..=max)
            .rev()
            .find(|&i| s.is_char_boundary(i))
            .unwrap_or(0);
        let mut t = s[..end].to_string();
        t.push('\u{2026}');
        t
    }
}

// ============================================================================
// Gemini
// ============================================================================
//
// `temperature` and `top_p` inputs are not sent: Gemini ignores them from 3.6
// on, and Google has announced an error for them in later model generations.

const DEFAULT_GEMINI_IMAGE_MODEL: &str = "gemini-nano-banana-2.1";
const DEFAULT_GEMINI_EMBEDDING_MODEL: &str = "gemini-embedding-2";
/// Requests per `batchEmbedContents` call; larger inputs are sent in several.
const GEMINI_EMBED_BATCH_SIZE: usize = 100;
/// Aspect ratios every Gemini image model accepts.
const GEMINI_ASPECT_RATIOS: &[(i32, i32)] = &[
    (1, 1),
    (2, 3),
    (3, 2),
    (3, 4),
    (4, 3),
    (4, 5),
    (5, 4),
    (9, 16),
    (16, 9),
    (21, 9),
];

/// POST `body` to `{path}` under the Gemini connection's base URL via the
/// outbound host service, which adds the API key.
async fn gemini_post(
    connection: &RawConnection,
    path: &str,
    body: Value,
    timeout_ms: u64,
) -> Result<Value, AgentError> {
    let body_bytes = serde_json::to_vec(&body)
        .map_err(|e| AgentError::permanent("SERIALIZATION_ERROR", e.to_string()))?;

    let client = runtara_http::HttpClient::with_timeout(Duration::from_millis(timeout_ms));
    let response = client
        .request("POST", path)
        .header("Content-Type", "application/json")
        .connection_id(&connection.connection_id)
        .ai_provider(PROVIDER_GEMINI)
        .body_bytes(&body_bytes)
        .call_agent_async()
        .await
        .map_err(|e| {
            AgentError::transient(
                "NETWORK_ERROR",
                format!("Gemini request to {path} failed: {e}"),
            )
        })?;

    let status = response.status;
    if !(200..300).contains(&status) {
        let body_text = String::from_utf8_lossy(&response.body).to_string();
        let (category, code) = classify_http_status(status);
        let message = format!("Gemini HTTP {status}: {}", truncate(&body_text, 512));
        let mut err = if category == "transient" {
            AgentError::transient(code, message)
        } else {
            AgentError::permanent(code, message)
        };
        err = err
            .with_attr("status_code", status.to_string())
            .with_attr("path", path)
            .with_attr("body", truncate(&body_text, 512));
        if let Some(ms) = parse_retry_after(&response.headers) {
            err = err.with_retry_after_ms(ms);
        }
        return Err(err);
    }

    serde_json::from_slice(&response.body).map_err(|e| {
        AgentError::permanent(
            "RESPONSE_PARSE_ERROR",
            format!("Gemini response parse error: {e}"),
        )
    })
}

fn gemini_model_id(model: Option<&str>, default: &str) -> String {
    let model = model.unwrap_or(default);
    model.strip_prefix("models/").unwrap_or(model).to_string()
}

fn gemini_generate_path(model: &str) -> String {
    format!("/models/{model}:generateContent")
}

/// A single-turn `generateContent` body.
fn gemini_body(parts: Value, system: Option<&str>, generation_config: Value) -> Value {
    let mut body = json!({ "contents": [{ "role": "user", "parts": parts }] });
    if let Some(system) = system.filter(|s| !s.trim().is_empty()) {
        body["systemInstruction"] = json!({ "parts": [{ "text": system }] });
    }
    if generation_config.as_object().is_some_and(|c| !c.is_empty()) {
        body["generationConfig"] = generation_config;
    }
    body
}

fn gemini_text_config(
    max_tokens: Option<i32>,
    stop_sequences: Option<&Vec<String>>,
    output_schema: Option<&Value>,
) -> Value {
    let mut config = json!({});
    if let Some(max_tokens) = max_tokens {
        config["maxOutputTokens"] = json!(max_tokens);
    }
    if let Some(stop_sequences) = stop_sequences {
        config["stopSequences"] = json!(stop_sequences);
    }
    if let Some(schema) = output_schema {
        config["responseMimeType"] = json!("application/json");
        config["responseJsonSchema"] = schema.clone();
    }
    config
}

fn gemini_image_config(width: Option<i32>, height: Option<i32>) -> Value {
    let mut config = json!({ "responseModalities": ["IMAGE"] });
    if let Some(ratio) = gemini_aspect_ratio(width, height) {
        config["imageConfig"] = json!({ "aspectRatio": ratio });
    }
    config
}

/// Gemini takes one of a fixed set of aspect ratios rather than a pixel size,
/// so a requested size maps to the closest of them.
fn gemini_aspect_ratio(width: Option<i32>, height: Option<i32>) -> Option<String> {
    let (width, height) = (width?, height?);
    if width <= 0 || height <= 0 {
        return None;
    }
    let wanted = f64::from(width) / f64::from(height);
    let distance = |&(w, h): &(i32, i32)| (f64::from(w) / f64::from(h) / wanted).ln().abs();
    GEMINI_ASPECT_RATIOS
        .iter()
        .min_by(|a, b| distance(a).total_cmp(&distance(b)))
        .map(|(w, h)| format!("{w}:{h}"))
}

fn gemini_image_part(image_data: &str) -> Value {
    json!({
        "inlineData": {
            "mimeType": gemini_image_mime(image_data),
            "data": image_data
        }
    })
}

/// The media type of a base64 image, from its first bytes. Callers only give
/// us the data, and Gemini needs the type alongside it.
fn gemini_image_mime(image_data: &str) -> &'static str {
    if image_data.starts_with("/9j/") {
        "image/jpeg"
    } else if image_data.starts_with("R0lGOD") {
        "image/gif"
    } else if image_data.starts_with("UklGR") {
        "image/webp"
    } else {
        "image/png"
    }
}

fn gemini_answer(resp: &Value) -> Result<Vec<&Value>, AgentError> {
    runtara_ai::providers::gemini::answer_parts(resp)
        .map_err(|message| AgentError::permanent("GEMINI_INVALID_RESPONSE", message))
}

fn gemini_text(resp: &Value) -> Result<String, AgentError> {
    let text: String = gemini_answer(resp)?
        .iter()
        .filter_map(|part| part["text"].as_str())
        .collect();
    if text.is_empty() {
        return Err(AgentError::permanent(
            "GEMINI_INVALID_RESPONSE",
            "Missing text in Gemini response",
        ));
    }
    Ok(text)
}

/// The first image in the answer, as base64 data and its media type.
fn gemini_image(resp: &Value) -> Result<(String, String), AgentError> {
    let parts = gemini_answer(resp)?;
    parts
        .iter()
        .find_map(|part| {
            let image = part.get("inlineData")?;
            Some((
                image["data"].as_str()?.to_string(),
                image["mimeType"]
                    .as_str()
                    .unwrap_or("image/png")
                    .to_string(),
            ))
        })
        .ok_or_else(|| {
            let text: String = parts.iter().filter_map(|p| p["text"].as_str()).collect();
            AgentError::permanent(
                "GEMINI_INVALID_RESPONSE",
                format!("Gemini returned no image: {}", truncate(&text, 256)),
            )
        })
}

fn gemini_usage(resp: &Value) -> LlmUsage {
    let usage = &resp["usageMetadata"];
    let count = |key: &str| usage[key].as_i64().unwrap_or(0) as i32;
    let prompt_tokens = count("promptTokenCount");
    let completion_tokens = count("candidatesTokenCount") + count("thoughtsTokenCount");
    LlmUsage {
        prompt_tokens,
        completion_tokens,
        // Embedding responses report no total.
        total_tokens: usage["totalTokenCount"]
            .as_i64()
            .map_or(prompt_tokens + completion_tokens, |total| total as i32),
    }
}

fn gemini_model_used(resp: &Value, model: &str) -> String {
    resp["modelVersion"].as_str().unwrap_or(model).to_string()
}

async fn text_completion_gemini(
    input: &TextCompletionInput,
    connection: &RawConnection,
) -> Result<TextCompletionOutput, AgentError> {
    let model = gemini_model_id(input.model.as_deref(), DEFAULT_GEMINI_MODEL);
    let body = gemini_body(
        json!([{ "text": input.prompt }]),
        input.system_prompt.as_deref(),
        gemini_text_config(
            input.max_tokens,
            input.stop_sequences.as_ref(),
            input.output_schema.as_ref(),
        ),
    );

    let resp = gemini_post(connection, &gemini_generate_path(&model), body, 120_000).await?;
    let text = gemini_text(&resp)?;
    let structured_output = input
        .output_schema
        .as_ref()
        .map(|schema| structured_response(&text, schema))
        .transpose()?;

    Ok(TextCompletionOutput {
        text,
        model: gemini_model_used(&resp, &model),
        usage: gemini_usage(&resp),
        finish_reason: resp["candidates"][0]["finishReason"]
            .as_str()
            .unwrap_or("stop")
            .to_lowercase(),
        structured_output,
    })
}

async fn image_generation_gemini(
    input: &ImageGenerationInput,
    connection: &RawConnection,
) -> Result<ImageGenerationOutput, AgentError> {
    let model = gemini_model_id(input.model.as_deref(), DEFAULT_GEMINI_IMAGE_MODEL);
    let prompt = match &input.negative_prompt {
        Some(negative) => format!("{}. Avoid: {negative}", input.prompt),
        None => input.prompt.clone(),
    };
    let body = gemini_body(
        json!([{ "text": prompt }]),
        None,
        gemini_image_config(input.width, input.height),
    );

    let resp = gemini_post(
        connection,
        &gemini_generate_path(&model),
        body,
        runtara_dsl::DEFAULT_STEP_TIMEOUT_MS,
    )
    .await?;
    let (image_data, mime_type) = gemini_image(&resp)?;

    Ok(ImageGenerationOutput {
        image: None,
        image_data,
        mime_type,
        width: None,
        height: None,
        model,
        revised_prompt: None,
    })
}

async fn vision_to_text_gemini(
    input: &VisionToTextInput,
    connection: &RawConnection,
) -> Result<VisionToTextOutput, AgentError> {
    let Some(image_data) = input.image_data.as_deref() else {
        return Err(AgentError::permanent(
            "AI_TOOLS_INVALID_INPUT",
            "Gemini vision requires base64-encoded image_data, not URLs",
        ));
    };

    let model = gemini_model_id(input.model.as_deref(), DEFAULT_GEMINI_MODEL);
    let body = gemini_body(
        json!([{ "text": input.prompt }, gemini_image_part(image_data)]),
        None,
        gemini_text_config(input.max_tokens, None, input.output_schema.as_ref()),
    );

    let resp = gemini_post(connection, &gemini_generate_path(&model), body, 120_000).await?;
    let text = gemini_text(&resp)?;
    let structured_output = input
        .output_schema
        .as_ref()
        .map(|schema| structured_response(&text, schema))
        .transpose()?;

    Ok(VisionToTextOutput {
        text,
        model: gemini_model_used(&resp, &model),
        usage: gemini_usage(&resp),
        structured_output,
    })
}

async fn vision_to_image_gemini(
    input: &VisionToImageInput,
    connection: &RawConnection,
) -> Result<VisionToImageOutput, AgentError> {
    if input.mask_data.is_some() {
        return Err(AgentError::permanent(
            "AI_TOOLS_INVALID_INPUT",
            "Gemini image editing does not support mask_data; describe the change in the prompt",
        ));
    }

    let model = gemini_model_id(input.model.as_deref(), DEFAULT_GEMINI_IMAGE_MODEL);
    let body = gemini_body(
        json!([{ "text": input.prompt }, gemini_image_part(&input.image_data)]),
        None,
        gemini_image_config(input.width, input.height),
    );

    let resp = gemini_post(
        connection,
        &gemini_generate_path(&model),
        body,
        runtara_dsl::DEFAULT_STEP_TIMEOUT_MS,
    )
    .await?;
    let (image_data, mime_type) = gemini_image(&resp)?;

    Ok(VisionToImageOutput {
        image: None,
        image_data,
        mime_type,
        width: None,
        height: None,
        model,
    })
}

fn gemini_embed_body(model: &str, texts: &[String], dimension: Option<u32>) -> Value {
    let requests: Vec<Value> = texts
        .iter()
        .map(|text| {
            let mut request = json!({
                "model": format!("models/{model}"),
                "content": { "parts": [{ "text": text }] }
            });
            if let Some(dimension) = dimension {
                request["outputDimensionality"] = json!(dimension);
            }
            request
        })
        .collect();
    json!({ "requests": requests })
}

/// `gemini-embedding-001` leaves shortened vectors unnormalized, which distorts
/// similarity search. For a vector that is already normalized this changes nothing.
fn gemini_normalize(vector: &mut [f32]) {
    let norm = vector.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > 0.0 {
        vector.iter_mut().for_each(|v| *v /= norm);
    }
}

fn gemini_embeddings(resp: &Value) -> Result<Vec<Vec<f32>>, AgentError> {
    let invalid = |message: &str| AgentError::permanent("GEMINI_INVALID_RESPONSE", message);
    resp["embeddings"]
        .as_array()
        .ok_or_else(|| invalid("Missing embeddings array in Gemini response"))?
        .iter()
        .map(|item| {
            let values = item["values"]
                .as_array()
                .ok_or_else(|| invalid("Missing values array in Gemini embedding"))?;
            Ok(values
                .iter()
                .map(|v| v.as_f64().unwrap_or(0.0) as f32)
                .collect())
        })
        .collect()
}

async fn embed_text_gemini(
    input: &EmbedTextInput,
    connection: &RawConnection,
) -> Result<EmbedTextOutput, AgentError> {
    let model = gemini_model_id(input.model.as_deref(), DEFAULT_GEMINI_EMBEDDING_MODEL);
    let path = format!("/models/{model}:batchEmbedContents");

    let mut embeddings: Vec<Vec<f32>> = Vec::with_capacity(input.texts.len());
    let mut usage = LlmUsage::default();
    for texts in input.texts.chunks(GEMINI_EMBED_BATCH_SIZE) {
        let body = gemini_embed_body(&model, texts, input.dimension);
        let resp = gemini_post(connection, &path, body, 60_000).await?;
        let batch = gemini_embeddings(&resp)?;
        if batch.len() != texts.len() {
            return Err(AgentError::permanent(
                "GEMINI_INVALID_RESPONSE",
                format!(
                    "Gemini returned {} embeddings for {} texts",
                    batch.len(),
                    texts.len()
                ),
            ));
        }
        embeddings.extend(batch);
        let batch_usage = gemini_usage(&resp);
        usage.prompt_tokens += batch_usage.prompt_tokens;
        usage.total_tokens += batch_usage.total_tokens;
    }

    let dimension = embeddings.first().map(|v| v.len() as u32).unwrap_or(0);
    if let Some(requested) = input.dimension {
        if dimension != requested {
            return Err(AgentError::permanent(
                "GEMINI_DIMENSION_MISMATCH",
                format!("Requested dimension {requested} but Gemini returned {dimension}"),
            ));
        }
        embeddings.iter_mut().for_each(|v| gemini_normalize(v));
    }

    Ok(EmbedTextOutput {
        embeddings,
        model,
        dimension,
        usage,
    })
}

// ============================================================================
// AgentInfo assembler (host-only; the wasm binary doesn't need it)
// ============================================================================

/// Build the canonical `AgentInfo` for this agent by walking the macro-emitted
/// `&'static` statics. The workspace `runtara-agent-bundle-emit` binary calls
/// this on the host architecture and writes the JSON to disk; the wasm binary
/// itself never executes this code, so we cfg-gate it out to keep the
/// component small.
#[cfg(not(target_arch = "wasm32"))]
pub fn agent_info() -> runtara_dsl::agent_meta::AgentInfo {
    use runtara_dsl::agent_meta::{
        AgentInfo, CapabilityMeta, InputTypeMeta, OutputTypeMeta, capability_to_api_with_types,
    };
    use std::collections::HashMap;

    let caps: &[&'static CapabilityMeta] = &[
        &__CAPABILITY_META_TEXT_COMPLETION,
        &__CAPABILITY_META_CHAT_COMPLETION,
        &__CAPABILITY_META_CHAT_TURN,
        &__CAPABILITY_META_SUMMARIZE_MEMORY,
        &__CAPABILITY_META_IMAGE_GENERATION,
        &__CAPABILITY_META_VISION_TO_TEXT,
        &__CAPABILITY_META_VISION_TO_IMAGE,
        &__CAPABILITY_META_EMBED_TEXT,
        &__CAPABILITY_META_ANALYZE_DOCUMENT,
    ];
    let input_types: HashMap<&'static str, &'static InputTypeMeta> = [
        (
            "TextCompletionInput",
            &__INPUT_META_TextCompletionInput as &InputTypeMeta,
        ),
        ("ChatCompletionInput", &__INPUT_META_ChatCompletionInput),
        ("ChatTurnInput", &__INPUT_META_ChatTurnInput),
        ("SummarizeMemoryInput", &__INPUT_META_SummarizeMemoryInput),
        ("ImageGenerationInput", &__INPUT_META_ImageGenerationInput),
        ("VisionToTextInput", &__INPUT_META_VisionToTextInput),
        ("VisionToImageInput", &__INPUT_META_VisionToImageInput),
        ("EmbedTextInput", &__INPUT_META_EmbedTextInput),
        ("AnalyzeDocumentInput", &__INPUT_META_AnalyzeDocumentInput),
    ]
    .into_iter()
    .collect();
    let output_types: HashMap<&'static str, &'static OutputTypeMeta> = [
        (
            "TextCompletionOutput",
            &__OUTPUT_META_TextCompletionOutput as &OutputTypeMeta,
        ),
        ("ChatCompletionOutput", &__OUTPUT_META_ChatCompletionOutput),
        ("ChatTurnOutput", &__OUTPUT_META_ChatTurnOutput),
        (
            "SummarizeMemoryOutput",
            &__OUTPUT_META_SummarizeMemoryOutput,
        ),
        (
            "ImageGenerationOutput",
            &__OUTPUT_META_ImageGenerationOutput,
        ),
        ("VisionToTextOutput", &__OUTPUT_META_VisionToTextOutput),
        ("VisionToImageOutput", &__OUTPUT_META_VisionToImageOutput),
        ("EmbedTextOutput", &__OUTPUT_META_EmbedTextOutput),
        (
            "AnalyzeDocumentOutput",
            &__OUTPUT_META_AnalyzeDocumentOutput,
        ),
    ]
    .into_iter()
    .collect();

    let capabilities = caps
        .iter()
        .map(|cap| {
            let mut info = capability_to_api_with_types(
                cap,
                input_types.get(cap.input_type).copied(),
                output_types.get(cap.output_type).copied(),
                &output_types,
            );
            with_connections(&mut info);
            info
        })
        .collect();

    AgentInfo {
        id: "ai-tools".into(),
        name: "AI Tools".into(),
        description: "AI tools — deterministic AI capabilities for text completion, image \
                      generation, structured output, and vision across multiple LLM providers."
            .into(),
        has_side_effects: true,
        supports_connections: true,
        integration_ids: vec![
            INTEGRATION_OPENAI_API_KEY.to_string(),
            INTEGRATION_AWS_CREDENTIALS.to_string(),
            INTEGRATION_BEDROCK_API_KEY.to_string(),
            INTEGRATION_GEMINI_API_KEY.to_string(),
            INTEGRATION_ANTHROPIC_API_KEY.to_string(),
            INTEGRATION_MISTRAL_API_KEY.to_string(),
            INTEGRATION_OPENAI_COMPATIBLE.to_string(),
        ],
        capabilities,
    }
}

/// The feature a capability asks of its connection.
#[cfg(not(target_arch = "wasm32"))]
fn capability_feature(capability_id: &str) -> Feature {
    match capability_id {
        "image-generation" => Feature::ImageGeneration,
        "vision-to-text" => Feature::VisionToText,
        "vision-to-image" => Feature::ImageEditing,
        "embed-text" => Feature::Embeddings,
        "analyze-document" => Feature::Document,
        _ => Feature::Chat,
    }
}

/// A capability's catalog entry says which connections it takes (a
/// `connection:<integration>` tag each, from `runtara_ai::features`), and
/// that it refuses what its connection cannot do.
#[cfg(not(target_arch = "wasm32"))]
fn with_connections(info: &mut runtara_dsl::agent_meta::CapabilityInfo) {
    let feature = capability_feature(&info.id);
    for integration in runtara_ai::features::integrations_supporting(feature) {
        info.tags.push(format!("connection:{integration}"));
    }
    info.known_errors
        .push(runtara_dsl::agent_meta::KnownErrorInfo {
            code: "AI_TOOLS_UNSUPPORTED_FEATURE".into(),
            description: "The connection (or its model) cannot do what this capability asks".into(),
            kind: "permanent".into(),
            attributes: vec![
                "provider".into(),
                "integration_id".into(),
                "feature".into(),
                "model".into(),
            ],
        });
}

// ============================================================================
// Capability 9: Analyze Document (documents read by the provider itself)
// ============================================================================
//
// One completion through `runtara-ai`, whose provider writes each document as
// its own native block; the host fills the blob's bytes into the request as
// it is sent (`docs/ai-documents.md`). Runtara does not parse, split or OCR a
// document: what the provider cannot take fails before it is sent.

#[derive(Debug, Default, Clone, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Analyze Document Input")]
pub struct AnalyzeDocumentInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Document",
        summary = "A PDF or an image to read.",
        description = "A document to read: a BlobRef ({\"$runtaraBlob\": \"blob_...\", \"contentType\": ..., \"sizeBytes\": ...}), a PDF or an image"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<Value>,

    #[field(
        display_name = "Documents",
        summary = "Several PDFs or images to read together.",
        description = "Documents to read together: BlobRefs, PDFs or images"
    )]
    #[serde(default)]
    pub documents: Vec<Value>,

    #[field(
        display_name = "Prompt",
        description = "Question or extraction instructions to run against the document(s)",
        example = "Extract invoice number, vendor name, line items, and total amount."
    )]
    pub prompt: String,

    #[field(
        display_name = "System Prompt",
        description = "Optional system instruction guiding extraction format or domain rules"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,

    #[field(
        display_name = "Model",
        description = "Model identifier (defaults to the connection's default model)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,

    #[field(
        display_name = "Output Schema",
        summary = "The shape the answer must have, if it must have one.",
        description = "Optional JSON Schema the answer must follow; the answer is validated against it"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,

    #[field(
        display_name = "Max Tokens",
        description = "Maximum response tokens to generate"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i64>,

    #[field(
        display_name = "Temperature",
        description = "Sampling temperature (0.0 for deterministic extraction)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,

    #[field(
        display_name = "Stop Sequences",
        description = "Sequences that end the answer when the model writes one"
    )]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stop: Vec<String>,
    #[field(
        display_name = "Cache",
        description = "Ask the provider to cache the request's stable start (system prompt, tools, conversation so far): cheaper repeated calls on Anthropic and Bedrock; OpenAI and Gemini cache on their own"
    )]
    #[serde(default)]
    pub cache: bool,
    #[field(
        display_name = "Reasoning",
        summary = "How much the model thinks before it answers.",
        description = "How much the model thinks before answering: \"low\", \"medium\", \"high\", or {\"effort\": ..., \"budget_tokens\": n}"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Value>,
    #[field(
        display_name = "Repair Attempts",
        summary = "How many times to ask again when an answer has the wrong shape.",
        description = "With an output schema, how many times an answer that does not match it is sent back with its errors to be answered again (default 1; 0 fails at once)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair_attempts: Option<u32>,
    #[field(
        display_name = "Timeout (ms)",
        description = "Per-attempt timeout of the provider call, in milliseconds",
        example = "180000"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Analyze Document Output")]
pub struct AnalyzeDocumentOutput {
    #[field(display_name = "Text", description = "The model's answer")]
    pub text: String,

    #[field(
        display_name = "Structured Output",
        description = "The answer as JSON, validated against output_schema, when one was given"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_output: Option<Value>,

    #[field(
        display_name = "Model",
        description = "Model identifier reported by the provider (or the requested model)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,

    #[field(display_name = "Usage", description = "Token usage, when reported")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
    #[field(
        display_name = "Stop Reason",
        description = "Why the model stopped: end, max_tokens (the answer is cut off), tool_use, stop_sequence, refusal or other"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    #[field(
        display_name = "Repairs",
        description = "How many times the answer was sent back with its errors before it matched the output schema"
    )]
    #[serde(default)]
    pub repairs: u32,
}

/// A document part from a BlobRef. Its type and size come with the
/// reference: they are what the provider's limits are checked against.
fn document_ref(value: &Value) -> Result<runtara_ai::message::DocumentRef, AgentError> {
    match runtara_dsl::blob_ref::BlobRef::from_value(value) {
        Some(Ok(blob)) => Ok(runtara_ai::message::DocumentRef {
            blob_id: blob.blob_id,
            filename: blob.filename,
            content_type: blob.content_type,
            size_bytes: Some(blob.size_bytes),
        }),
        Some(Err(message)) => Err(AgentError::permanent("INVALID_BLOB_REF", message)),
        None => Err(AgentError::permanent(
            "INVALID_BLOB_REF",
            "a document is a BlobRef object {\"$runtaraBlob\": \"blob_...\", \"contentType\": ..., \"sizeBytes\": ...}",
        )),
    }
}

/// The document parts of `document` and `documents`, in that order.
fn document_refs(
    one: Option<&Value>,
    many: &[Value],
) -> Result<Vec<runtara_ai::message::DocumentRef>, AgentError> {
    one.into_iter().chain(many).map(document_ref).collect()
}

#[capability(
    id = "analyze-document",
    module = "ai_tools",
    display_name = "Analyze Document",
    summary = "Ask an AI model about PDFs or images and get its answer.",
    description = "Ask a model about one or more documents (PDFs or images, as BlobRefs), read by the provider itself. With an output schema, the answer is validated against it.",
    side_effects = true,
    idempotent = false,
    rate_limited = true,
    tags = "ai,llm,document,pdf"
)]
pub async fn analyze_document(
    input: AnalyzeDocumentInput,
) -> Result<AnalyzeDocumentOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    require_feature(connection, Feature::Document, input.model.as_deref())?;
    require_provider_for_connection(connection)?;

    let documents = document_refs(input.document.as_ref(), &input.documents)?;
    if documents.is_empty() {
        return Err(AgentError::permanent(
            "MISSING_DOCUMENT",
            "provide at least one BlobRef in `document` or `documents`",
        ));
    }
    if input.prompt.trim().is_empty() {
        return Err(AgentError::permanent(
            "AI_TOOLS_INVALID_INPUT",
            "a prompt is required",
        ));
    }

    // No tools to choose from: a document is read, not acted on.
    let settings = request_settings(None, &input.stop, input.cache, input.reasoning.as_ref())?;
    let repair_attempts = match input.output_schema {
        Some(_) => input.repair_attempts.unwrap_or(1),
        None => 0,
    };

    // The documents and the prompt, then each answer that did not match the
    // schema with what was wrong with it, until one matches.
    let mut history: Vec<runtara_ai::Message> = Vec::new();
    let mut follow_up = input.prompt.clone();
    let mut usage: Option<runtara_ai::Usage> = None;
    let mut repairs = 0;
    loop {
        let req = runtara_ai::CompletionInvokeRequest {
            integration_id: connection.integration_id.clone(),
            conn_params: connection.parameters.clone(),
            connection_id: connection.connection_id.clone(),
            model_id: input.model.clone(),
            system_prompt: input.system_prompt.clone().unwrap_or_default(),
            user_prompt: follow_up.clone(),
            documents: if history.is_empty() {
                documents.clone()
            } else {
                Vec::new()
            },
            chat_history: history.clone(),
            tools: Vec::new(),
            temperature: input.temperature,
            max_tokens: input.max_tokens.map(|v| v.max(0) as u64),
            output_schema_json: serialize_output_schema(input.output_schema.as_ref())?,
            timeout_ms: input.timeout_ms,
            settings: settings.clone(),
        };
        let response = runtara_ai::run_completion_async(req)
            .await
            .map_err(|e| completion_error("AI_DOCUMENT_FAILED", e))?;
        if let Some(more) = response.usage.as_ref() {
            add_usage(usage.get_or_insert_with(Default::default), Some(more));
        }
        let text = runtara_ai::message::assistant_text(response.choice.iter()).unwrap_or_default();
        let errors = match input.output_schema.as_ref() {
            Some(schema) => schema_errors(&text, schema).1,
            None => Vec::new(),
        };
        if errors.is_empty() || repairs >= repair_attempts {
            let mut out = analyze_document_output(response, input.output_schema.as_ref())?;
            // What every attempt spent; none when the provider said nothing.
            out.usage = usage.as_ref().and_then(|u| serde_json::to_value(u).ok());
            out.repairs = repairs;
            return Ok(out);
        }
        // This turn's prompt (with the documents, the first time), the
        // answer, and next what to fix.
        if history.is_empty() {
            let mut content: Vec<runtara_ai::UserContent> = documents
                .iter()
                .cloned()
                .map(runtara_ai::UserContent::Document)
                .collect();
            content.push(runtara_ai::UserContent::text(&follow_up));
            history.push(runtara_ai::Message::User {
                content: runtara_ai::OneOrMany::many(content).expect("documents are not empty"),
            });
        } else {
            history.push(runtara_ai::Message::user(&follow_up));
        }
        history.push(runtara_ai::Message::Assistant {
            content: response.choice,
        });
        follow_up = repair_prompt(&errors);
        repairs += 1;
    }
}

/// `total` plus `more`, field by field.
fn add_usage(total: &mut runtara_ai::Usage, more: Option<&runtara_ai::Usage>) {
    if let Some(more) = more {
        total.prompt_tokens += more.prompt_tokens;
        total.completion_tokens += more.completion_tokens;
        total.total_tokens += more.total_tokens;
        total.cache_read_tokens += more.cache_read_tokens;
        total.cache_write_tokens += more.cache_write_tokens;
    }
}

fn analyze_document_output(
    response: runtara_ai::CompletionResponse,
    output_schema: Option<&Value>,
) -> Result<AnalyzeDocumentOutput, AgentError> {
    let text = runtara_ai::message::assistant_text(response.choice.iter()).unwrap_or_default();
    let structured_output = output_schema
        .map(|schema| structured_response(&text, schema))
        .transpose()?;
    Ok(AnalyzeDocumentOutput {
        text,
        structured_output,
        model: response.model,
        usage: response
            .usage
            .as_ref()
            .and_then(|u| serde_json::to_value(u).ok()),
        stop_reason: response.stop_reason.map(|r| r.as_str().to_owned()),
        repairs: 0,
    })
}

// ============================================================================
// Wasm component plumbing
// ============================================================================

runtara_agent_macro::agent_component!(
    agent = "ai-tools",
    capabilities = [
        text_completion,
        chat_completion,
        chat_turn,
        summarize_memory,
        image_generation,
        vision_to_text,
        vision_to_image,
        embed_text,
        analyze_document,
    ],
);

// ============================================================================
// Anthropic (Messages API)
// ============================================================================

/// Anthropic requires `max_tokens`; sent when a call gives none.
const ANTHROPIC_DEFAULT_MAX_TOKENS: i32 = 4096;

/// POST a Messages request through the connection's proxy.
async fn anthropic_post(
    connection: &RawConnection,
    body: Value,
    timeout_ms: u64,
) -> Result<Value, AgentError> {
    let body_bytes = serde_json::to_vec(&body)
        .map_err(|e| AgentError::permanent("SERIALIZATION_ERROR", e.to_string()))?;
    let client = runtara_http::HttpClient::with_timeout(Duration::from_millis(timeout_ms));
    let response = client
        .request("POST", "/v1/messages")
        .header("Content-Type", "application/json")
        .connection_id(&connection.connection_id)
        .ai_provider(PROVIDER_ANTHROPIC)
        .body_bytes(&body_bytes)
        .call_agent_async()
        .await
        .map_err(|e| {
            AgentError::transient(
                "NETWORK_ERROR",
                format!("Anthropic request to /v1/messages failed: {e}"),
            )
        })?;

    let status = response.status;
    if !(200..300).contains(&status) {
        let body_text = String::from_utf8_lossy(&response.body).to_string();
        let (category, code) = classify_http_status(status);
        let message = format!("Anthropic HTTP {status}: {}", truncate(&body_text, 512));
        let mut err = if category == "transient" {
            AgentError::transient(code, message)
        } else {
            AgentError::permanent(code, message)
        };
        err = err
            .with_attr("status_code", status.to_string())
            .with_attr("path", "/v1/messages")
            .with_attr("body", truncate(&body_text, 512));
        if let Some(ms) = parse_retry_after(&response.headers) {
            err = err.with_retry_after_ms(ms);
        }
        return Err(err);
    }

    serde_json::from_slice(&response.body).map_err(|e| {
        AgentError::permanent(
            "RESPONSE_PARSE_ERROR",
            format!("Anthropic response parse error: {e}"),
        )
    })
}

/// A Messages body for one user turn of `content` blocks.
fn anthropic_body(
    model: &str,
    content: Value,
    system_prompt: Option<&str>,
    max_tokens: Option<i32>,
    output_schema: Option<&Value>,
) -> Value {
    let mut body = json!({
        "model": model,
        "max_tokens": max_tokens.unwrap_or(ANTHROPIC_DEFAULT_MAX_TOKENS),
        "messages": [{"role": "user", "content": content}],
    });
    if let Some(system) = system_prompt.filter(|system| !system.trim().is_empty()) {
        body["system"] = json!(system);
    }
    // Structured output is asked for natively: current Claude models refuse
    // a forced tool.
    if let Some(schema) = output_schema {
        body["output_config"] = json!({"format": {"type": "json_schema", "schema": schema}});
    }
    body
}

/// The answer's text: its text blocks joined (a structured answer's is its
/// JSON).
fn anthropic_text(resp: &Value) -> Result<String, AgentError> {
    let blocks = resp["content"].as_array().ok_or_else(|| {
        AgentError::permanent(
            "ANTHROPIC_INVALID_RESPONSE",
            "Anthropic response contained no content",
        )
    })?;
    let text: String = blocks
        .iter()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect();
    if text.is_empty() {
        return Err(AgentError::permanent(
            "ANTHROPIC_INVALID_RESPONSE",
            format!(
                "Anthropic response contained no text (stop_reason: {})",
                resp["stop_reason"]
            ),
        ));
    }
    Ok(text)
}

fn anthropic_usage(resp: &Value) -> LlmUsage {
    let count = |key: &str| resp["usage"][key].as_i64().unwrap_or(0) as i32;
    let prompt_tokens = count("input_tokens")
        + count("cache_creation_input_tokens")
        + count("cache_read_input_tokens");
    let completion_tokens = count("output_tokens");
    LlmUsage {
        prompt_tokens,
        completion_tokens,
        total_tokens: prompt_tokens + completion_tokens,
    }
}

/// Anthropic's stop reason in the words the other providers' answers use.
fn anthropic_finish_reason(resp: &Value) -> String {
    match resp["stop_reason"].as_str() {
        Some("max_tokens") => "length".to_string(),
        Some("tool_use") | Some("end_turn") | Some("stop_sequence") | None => "stop".to_string(),
        Some(other) => other.to_string(),
    }
}

/// A base64 image as a Messages image block, or a URL as one.
fn anthropic_image_block(input: &VisionToTextInput) -> Result<Value, AgentError> {
    match (input.image_data.as_deref(), input.image_url.as_deref()) {
        (Some(data), _) => Ok(json!({
            "type": "image",
            "source": {"type": "base64", "media_type": gemini_image_mime(data), "data": data}
        })),
        (None, Some(url)) => Ok(json!({
            "type": "image",
            "source": {"type": "url", "url": url}
        })),
        (None, None) => Err(AgentError::permanent(
            "AI_TOOLS_INVALID_INPUT",
            "vision-to-text needs image_data or image_url",
        )),
    }
}

async fn text_completion_anthropic(
    input: &TextCompletionInput,
    connection: &RawConnection,
) -> Result<TextCompletionOutput, AgentError> {
    let model = input
        .model
        .clone()
        .unwrap_or_else(|| runtara_ai::defaults::DEFAULT_ANTHROPIC_MODEL.to_string());
    let mut body = anthropic_body(
        &model,
        json!([{"type": "text", "text": input.prompt}]),
        input.system_prompt.as_deref(),
        input.max_tokens,
        input.output_schema.as_ref(),
    );
    if let Some(temperature) = input.temperature {
        body["temperature"] = json!(temperature);
    }
    if let Some(top_p) = input.top_p {
        body["top_p"] = json!(top_p);
    }
    if let Some(stop) = &input.stop_sequences {
        body["stop_sequences"] = json!(stop);
    }

    let resp = anthropic_post(connection, body, 120_000).await?;
    let text = anthropic_text(&resp)?;
    let structured_output = input
        .output_schema
        .as_ref()
        .map(|schema| structured_response(&text, schema))
        .transpose()?;
    Ok(TextCompletionOutput {
        text,
        model: resp["model"].as_str().unwrap_or(&model).to_string(),
        usage: anthropic_usage(&resp),
        finish_reason: anthropic_finish_reason(&resp),
        structured_output,
    })
}

async fn vision_to_text_anthropic(
    input: &VisionToTextInput,
    connection: &RawConnection,
) -> Result<VisionToTextOutput, AgentError> {
    let model = input
        .model
        .clone()
        .unwrap_or_else(|| runtara_ai::defaults::DEFAULT_ANTHROPIC_MODEL.to_string());
    let body = anthropic_body(
        &model,
        json!([anthropic_image_block(input)?, {"type": "text", "text": input.prompt}]),
        None,
        input.max_tokens,
        input.output_schema.as_ref(),
    );
    let resp = anthropic_post(connection, body, 120_000).await?;
    let text = anthropic_text(&resp)?;
    let structured_output = input
        .output_schema
        .as_ref()
        .map(|schema| structured_response(&text, schema))
        .transpose()?;
    Ok(VisionToTextOutput {
        text,
        model: resp["model"].as_str().unwrap_or(&model).to_string(),
        usage: anthropic_usage(&resp),
        structured_output,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anthropic_bodies_ask_for_structured_output_natively() {
        let schema = json!({"type": "object", "properties": {"ok": {"type": "boolean"}}});
        let body = anthropic_body(
            "claude-sonnet-4-6",
            json!([{"type": "text", "text": "hi"}]),
            Some("Be brief."),
            None,
            Some(&schema),
        );
        assert_eq!(body["max_tokens"], ANTHROPIC_DEFAULT_MAX_TOKENS);
        assert_eq!(body["system"], "Be brief.");
        assert_eq!(
            body["output_config"],
            json!({"format": {"type": "json_schema", "schema": schema}})
        );
        assert!(body.get("tools").is_none() && body.get("tool_choice").is_none());
        let answered = json!({"content": [{"type": "text", "text": "{\"ok\":true}"}],
                              "stop_reason": "end_turn", "usage": {"input_tokens": 2, "output_tokens": 1}});
        assert_eq!(anthropic_text(&answered).unwrap(), r#"{"ok":true}"#);
        assert_eq!(anthropic_finish_reason(&answered), "stop");
        assert_eq!(anthropic_usage(&answered).total_tokens, 3);
    }

    #[test]
    fn an_openai_family_connection_names_its_own_default_model() {
        let openai = fake_connection("openai_api_key");
        let mistral = fake_connection("mistral_api_key");
        let generic = fake_connection("openai_compatible");
        assert_eq!(
            openai_family_model(None, &openai, DEFAULT_OPENAI_MODEL).unwrap(),
            DEFAULT_OPENAI_MODEL
        );
        assert_eq!(
            openai_family_model(None, &mistral, DEFAULT_OPENAI_MODEL).unwrap(),
            runtara_ai::defaults::DEFAULT_MISTRAL_MODEL
        );
        assert_eq!(
            openai_family_model(None, &generic, DEFAULT_OPENAI_MODEL)
                .unwrap_err()
                .code,
            "AI_TOOLS_MISSING_MODEL"
        );
        let named = "llama-3.3-70b".to_string();
        assert_eq!(
            openai_family_model(Some(&named), &generic, DEFAULT_OPENAI_MODEL).unwrap(),
            named
        );
        assert_eq!(
            require_provider_for_connection(&mistral).unwrap(),
            PROVIDER_OPENAI
        );
        assert_eq!(
            require_provider_for_connection(&generic).unwrap(),
            PROVIDER_OPENAI
        );
    }

    #[test]
    fn what_anthropic_cannot_do_fails_the_same_way_as_any_provider() {
        let connection = fake_connection("anthropic_api_key");
        let error = require_feature(&connection, Feature::Embeddings, None).unwrap_err();
        assert_eq!(error.code, "AI_TOOLS_UNSUPPORTED_FEATURE");
        assert_eq!(error.category, "permanent");
        assert_eq!(error.attributes["provider"], "anthropic");
        assert_eq!(error.attributes["integration_id"], "anthropic_api_key");
        assert_eq!(error.attributes["feature"], "embed-text");
        assert!(require_feature(&connection, Feature::Chat, None).is_ok());
        let mistral = fake_connection("mistral_api_key");
        assert_eq!(
            require_feature(&mistral, Feature::ImageGeneration, None)
                .unwrap_err()
                .attributes["provider"],
            "openai"
        );
    }

    #[test]
    fn the_catalog_says_which_connections_each_capability_takes() {
        let info = agent_info();
        let tags = |id: &str| {
            info.capabilities
                .iter()
                .find(|capability| capability.id == id)
                .unwrap_or_else(|| panic!("{id}"))
                .tags
                .clone()
        };
        assert!(tags("chat-turn").contains(&"connection:anthropic_api_key".to_string()));
        assert!(!tags("embed-text").contains(&"connection:anthropic_api_key".to_string()));
        assert!(!tags("image-generation").contains(&"connection:mistral_api_key".to_string()));
        assert!(tags("embed-text").contains(&"connection:mistral_api_key".to_string()));
        assert!(info.capabilities.iter().all(|capability| {
            capability
                .known_errors
                .iter()
                .any(|error| error.code == "AI_TOOLS_UNSUPPORTED_FEATURE")
        }));
    }

    #[test]
    fn provider_throttles_become_rate_limited_agent_errors() {
        let throttled = completion_error(
            "AI_TURN_COMPLETION_FAILED",
            runtara_ai::CompletionFailure {
                message: "LLM call failed: RateLimited: slow down".into(),
                rate_limited_status: Some(429),
                retry_after_ms: Some(1500),
                permanent: false,
                code: None,
            },
        );
        assert_eq!(throttled.code, "AI_RATE_LIMITED");
        assert_eq!(throttled.category, "transient");
        assert_eq!(throttled.retry_after_ms, Some(1500));
        assert_eq!(throttled.attributes["status_code"], "429");

        let failed = completion_error(
            "AI_TURN_COMPLETION_FAILED",
            runtara_ai::CompletionFailure::from("LLM call failed: boom".to_string()),
        );
        assert_eq!(failed.code, "AI_TURN_COMPLETION_FAILED");
        assert_eq!(failed.category, "transient");
        assert_eq!(failed.retry_after_ms, None);

        let refused = completion_error(
            "AI_TURN_COMPLETION_FAILED",
            runtara_ai::CompletionFailure::from(runtara_ai::CompletionError::Rejected {
                message: "OpenAI API returned 401: bad key".into(),
                status: 401,
            }),
        );
        assert_eq!(refused.code, "AI_TURN_COMPLETION_FAILED");
        assert_eq!(refused.category, "permanent");
    }

    fn fake_connection(integration_id: &str) -> RawConnection {
        RawConnection {
            connection_id: "test-conn".into(),
            connection_subtype: None,
            integration_id: integration_id.into(),
            parameters: serde_json::Value::Null,
            metadata: None,
            rate_limit_config: None,
        }
    }

    #[test]
    fn a_call_need_not_name_its_connection_s_provider() {
        let mistral = fake_connection("mistral_api_key");
        assert_eq!(provider_for_call("", &mistral).unwrap(), PROVIDER_OPENAI);
        assert_eq!(
            provider_for_call(" openai ", &mistral).unwrap(),
            PROVIDER_OPENAI
        );
        assert_eq!(
            provider_for_call("", &fake_connection("anthropic_api_key")).unwrap(),
            PROVIDER_ANTHROPIC
        );
        for named in ["mistral", "bedrock"] {
            let refused = provider_for_call(named, &mistral).unwrap_err();
            assert_eq!(refused.code, "AI_TOOLS_PROVIDER_MISMATCH");
            assert_eq!(refused.attributes["connection_provider"], PROVIDER_OPENAI);
            assert!(
                refused.message.contains("leave `provider` out"),
                "{}",
                refused.message
            );
        }
        let refused = provider_for_call("", &fake_connection("sqs_credentials")).unwrap_err();
        assert_eq!(refused.code, "AI_TOOLS_UNSUPPORTED_CONNECTION");
    }

    #[test]
    fn an_answer_s_text_may_come_in_chunks() {
        let chunked = json!({"choices": [{"message": {"content": [
            {"type": "thinking", "thinking": []},
            {"type": "text", "text": "Wawel "},
            {"type": "text", "text": "order desk"}
        ]}}]});
        assert_eq!(
            openai_extract_content(&chunked).unwrap(),
            "Wawel order desk"
        );
        let empty = json!({"choices": [{"message": {"content": null}, "finish_reason": "length"}]});
        let refused = openai_extract_content(&empty).unwrap_err();
        assert_eq!(refused.code, "OPENAI_INVALID_RESPONSE");
        assert!(
            refused.message.contains("finish_reason length"),
            "{}",
            refused.message
        );
    }

    #[test]
    fn an_http_error_is_retried_only_when_a_retry_may_pass() {
        for status in [429, 408, 409, 500, 502, 503, 529] {
            assert_eq!(classify_http_status(status).0, "transient", "{status}");
        }
        for status in [400, 401, 403, 404, 422, 501] {
            assert_eq!(classify_http_status(status).0, "permanent", "{status}");
        }
    }

    #[test]
    fn a_bedrock_call_is_one_converse_request_whatever_the_model() {
        let stop = vec!["END".to_string()];
        let schema = json!({"type": "object", "properties": {"city": {"type": "string"}}});
        let body = bedrock_converse_body(
            json!([bedrock_image_block("/9j/4AAQ"), {"text": "What is this?"}]),
            Some("Be brief."),
            BedrockInference {
                max_tokens: Some(100),
                temperature: Some(0.2),
                top_p: None,
                stop_sequences: Some(&stop),
            },
            Some(&schema),
        );
        assert_eq!(body["system"], json!([{"text": "Be brief."}]));
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"][0]["image"]["format"], "jpeg");
        assert_eq!(
            body["messages"][0]["content"][0]["image"]["source"]["bytes"],
            "/9j/4AAQ"
        );
        assert_eq!(
            body["inferenceConfig"],
            json!({"maxTokens": 100, "temperature": 0.2, "stopSequences": ["END"]})
        );
        assert_eq!(body["outputConfig"]["textFormat"]["type"], "json_schema");
        // An inference profile is a model id like any other.
        assert_eq!(
            bedrock_converse_path("global.anthropic.claude-sonnet-4-6"),
            "/model/global.anthropic.claude-sonnet-4-6/converse"
        );
    }

    #[test]
    fn a_bedrock_answer_is_its_text_blocks() {
        let resp = json!({
            "output": {"message": {"role": "assistant", "content": [
                {"reasoningContent": {"reasoningText": {"text": "hmm"}}},
                {"text": "Hi "}, {"text": "there."}
            ]}},
            "stopReason": "end_turn",
            "usage": {"inputTokens": 5, "outputTokens": 3, "totalTokens": 8}
        });
        assert_eq!(bedrock_converse_text(&resp).unwrap(), "Hi there.");
        assert_eq!(bedrock_converse_usage(&resp).total_tokens, 8);
        let refused = bedrock_converse_text(&json!({"stopReason": "max_tokens"})).unwrap_err();
        assert!(
            refused.message.contains("max_tokens"),
            "{}",
            refused.message
        );
    }

    #[test]
    fn an_image_edit_is_a_multipart_request_with_the_image_as_a_file() {
        let png = [0x89, b'P', b'N', b'G', 0, 1, 2];
        let (boundary, body) = multipart_body(
            &[("model", "gpt-image-2"), ("prompt", "Make it blue")],
            &[("image", "image.png", &png)],
        );
        let text = String::from_utf8_lossy(&body);
        assert!(text.starts_with(&format!("--{boundary}\r\n")), "{text}");
        assert!(
            text.contains("name=\"model\"\r\n\r\ngpt-image-2\r\n"),
            "{text}"
        );
        assert!(
            text.contains(
                "name=\"image\"; filename=\"image.png\"\r\nContent-Type: image/png\r\n\r\n"
            )
        );
        assert!(
            body.windows(png.len()).any(|w| w == png),
            "the bytes go as they are"
        );
        assert!(text.ends_with(&format!("--{boundary}--\r\n")));

        // A field holding the boundary gets another.
        let (other, _) = multipart_body(&[("prompt", "runtara-boundary-7f3a9c")], &[]);
        assert_ne!(other, "runtara-boundary-7f3a9c");

        assert_eq!(
            decode_image("image_data", "data:image/png;base64,iVBORw==").unwrap()[..2],
            [0x89, b'P']
        );
        assert_eq!(
            decode_image("image_data", "not base64!").unwrap_err().code,
            "AI_TOOLS_INVALID_INPUT"
        );
        assert!(is_dall_e("dall-e-3") && !is_dall_e("gpt-image-2"));
        assert_eq!(openai_image_size(Some(1536), Some(1024)), "1536x1024");
        assert_eq!(openai_image_size(None, Some(1024)), "1024x1024");
    }

    #[test]
    fn truncate_cuts_on_a_char_boundary() {
        assert_eq!(truncate("héllo", 2), "h\u{2026}");
        assert_eq!(truncate("héllo", 3), "hé\u{2026}");
        assert_eq!(truncate("héllo", 10), "héllo");
    }

    #[test]
    fn gemini_integration_routes_to_the_gemini_provider() {
        let connection = fake_connection("gemini_api_key");
        assert_eq!(
            require_provider_for_connection(&connection).unwrap(),
            PROVIDER_GEMINI
        );
        assert_eq!(require_provider("gemini").unwrap(), PROVIDER_GEMINI);
    }

    #[test]
    fn gemini_text_body_maps_config_and_leaves_sampling_out() {
        let schema = json!({"type": "object"});
        let stop = vec!["END".to_string()];
        let body = gemini_body(
            json!([{ "text": "hi" }]),
            Some("be brief"),
            gemini_text_config(Some(64), Some(&stop), Some(&schema)),
        );

        assert_eq!(
            body,
            json!({
                "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
                "systemInstruction": {"parts": [{"text": "be brief"}]},
                "generationConfig": {
                    "maxOutputTokens": 64,
                    "stopSequences": ["END"],
                    "responseMimeType": "application/json",
                    "responseJsonSchema": {"type": "object"}
                }
            })
        );
    }

    #[test]
    fn gemini_body_omits_a_blank_system_prompt_and_an_empty_config() {
        let body = gemini_body(
            json!([{ "text": "hi" }]),
            Some(" "),
            gemini_text_config(None, None, None),
        );

        assert!(body.get("systemInstruction").is_none());
        assert!(body.get("generationConfig").is_none());
    }

    #[test]
    fn gemini_model_ids_accept_the_api_resource_form() {
        assert_eq!(gemini_model_id(None, "fallback"), "fallback");
        assert_eq!(gemini_model_id(Some("a"), "fallback"), "a");
        assert_eq!(gemini_model_id(Some("models/a"), "fallback"), "a");
        assert_eq!(gemini_generate_path("a"), "/models/a:generateContent");
    }

    #[test]
    fn gemini_image_config_maps_a_size_to_the_closest_supported_ratio() {
        assert_eq!(
            gemini_image_config(Some(1920), Some(1080)),
            json!({"responseModalities": ["IMAGE"], "imageConfig": {"aspectRatio": "16:9"}})
        );
        for (width, height, ratio) in [
            (1024, 1024, "1:1"),
            (1792, 1024, "16:9"),
            (1024, 1792, "9:16"),
            (1000, 700, "3:2"),
            (3000, 1000, "21:9"),
        ] {
            assert_eq!(
                gemini_aspect_ratio(Some(width), Some(height)).as_deref(),
                Some(ratio),
                "{width}x{height}"
            );
        }
        assert_eq!(
            gemini_image_config(Some(1024), None),
            json!({"responseModalities": ["IMAGE"]})
        );
        assert_eq!(gemini_aspect_ratio(Some(0), Some(10)), None);
    }

    #[test]
    fn gemini_image_parts_name_the_media_type_of_the_data() {
        for (data, mime) in [
            ("/9j/4AAQ", "image/jpeg"),
            ("iVBORw0K", "image/png"),
            ("R0lGODlh", "image/gif"),
            ("UklGRiQ", "image/webp"),
        ] {
            assert_eq!(
                gemini_image_part(data),
                json!({"inlineData": {"mimeType": mime, "data": data}})
            );
        }
    }

    #[test]
    fn gemini_text_joins_parts_and_skips_thoughts() {
        let resp = json!({"candidates": [{"content": {"parts": [
            {"text": "thinking", "thought": true},
            {"text": "{\"a\":"},
            {"text": "1}"}
        ]}}]});

        assert_eq!(gemini_text(&resp).unwrap(), "{\"a\":1}");
    }

    #[test]
    fn gemini_refusals_are_permanent_errors() {
        let blocked = json!({"promptFeedback": {"blockReason": "SAFETY"}});

        let error = gemini_text(&blocked).unwrap_err();

        assert_eq!(error.code, "GEMINI_INVALID_RESPONSE");
        assert_eq!(error.category, "permanent");
        assert!(error.message.contains("SAFETY"), "{}", error.message);
    }

    #[test]
    fn gemini_image_returns_the_data_and_its_real_media_type() {
        let resp = json!({"candidates": [{"content": {"parts": [
            {"text": "here you go"},
            {"inlineData": {"mimeType": "image/jpeg", "data": "abc"}}
        ]}}]});

        assert_eq!(
            gemini_image(&resp).unwrap(),
            ("abc".to_string(), "image/jpeg".to_string())
        );
    }

    #[test]
    fn gemini_text_instead_of_an_image_is_an_error_that_quotes_it() {
        let resp = json!({"candidates": [{"content": {"parts": [{"text": "I can't draw that"}]}}]});

        let error = gemini_image(&resp).unwrap_err();

        assert_eq!(error.code, "GEMINI_INVALID_RESPONSE");
        assert!(
            error.message.contains("I can't draw that"),
            "{}",
            error.message
        );
    }

    #[test]
    fn gemini_usage_counts_thinking_as_output() {
        let usage = gemini_usage(&json!({"usageMetadata": {
            "promptTokenCount": 10,
            "candidatesTokenCount": 5,
            "thoughtsTokenCount": 7,
            "totalTokenCount": 22
        }}));

        assert_eq!(usage.prompt_tokens, 10);
        assert_eq!(usage.completion_tokens, 12);
        assert_eq!(usage.total_tokens, 22);
    }

    #[test]
    fn gemini_usage_without_a_reported_total_adds_up_the_parts() {
        let usage = gemini_usage(&json!({"usageMetadata": {"promptTokenCount": 2}}));

        assert_eq!(usage.prompt_tokens, 2);
        assert_eq!(usage.total_tokens, 2);
    }

    #[test]
    fn gemini_embed_body_sends_one_request_per_text() {
        let texts = vec!["a".to_string(), "b".to_string()];

        assert_eq!(
            gemini_embed_body("m", &texts, Some(256)),
            json!({"requests": [
                {
                    "model": "models/m",
                    "content": {"parts": [{"text": "a"}]},
                    "outputDimensionality": 256
                },
                {
                    "model": "models/m",
                    "content": {"parts": [{"text": "b"}]},
                    "outputDimensionality": 256
                }
            ]})
        );
    }

    #[test]
    fn memory_summaries_leave_tool_call_signatures_out() {
        let messages = [json!({
            "role": "assistant",
            "content": [
                {"text": "checking", "signature": "opaque-provider-data"},
                {
                    "id": "a",
                    "function": {"name": "lookup", "arguments": {}},
                    "signature": "opaque-provider-data"
                }
            ]
        })];

        let prompt = memory_summary_prompt(&messages);

        assert!(prompt.contains("checking"), "{prompt}");
        assert!(prompt.contains("lookup"), "{prompt}");
        assert!(!prompt.contains("opaque-provider-data"), "{prompt}");
    }

    #[test]
    fn gemini_normalize_scales_to_unit_length() {
        let mut vector = vec![3.0, 4.0];
        gemini_normalize(&mut vector);
        assert_eq!(vector, vec![0.6, 0.8]);

        let mut zero = vec![0.0, 0.0];
        gemini_normalize(&mut zero);
        assert_eq!(zero, vec![0.0, 0.0]);
    }

    #[test]
    fn gemini_embeddings_read_each_vector() {
        let resp = json!({"embeddings": [{"values": [0.5, 1.0]}, {"values": [0.25, 0.0]}]});

        assert_eq!(
            gemini_embeddings(&resp).unwrap(),
            vec![vec![0.5, 1.0], vec![0.25, 0.0]]
        );
        assert_eq!(
            gemini_embeddings(&json!({})).unwrap_err().code,
            "GEMINI_INVALID_RESPONSE"
        );
    }

    #[tokio::test]
    async fn gemini_vision_refuses_inputs_it_cannot_send() {
        let connection = fake_connection("gemini_api_key");

        let url_only = VisionToTextInput {
            image_url: Some("https://example.com/a.png".into()),
            ..Default::default()
        };
        let error = vision_to_text_gemini(&url_only, &connection)
            .await
            .unwrap_err();
        assert_eq!(error.code, "AI_TOOLS_INVALID_INPUT");

        let masked = VisionToImageInput {
            image_data: "abc".into(),
            mask_data: Some("def".into()),
            ..Default::default()
        };
        let error = vision_to_image_gemini(&masked, &connection)
            .await
            .unwrap_err();
        assert_eq!(error.code, "AI_TOOLS_INVALID_INPUT");
    }

    /// The JSON Schema a structured-output request sends, as produced by
    /// `dsl_schema_to_json_schema` from the DSL flat-map `output_schema`.
    fn sentiment_schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "sentiment": {"type": "string", "enum": ["positive", "negative"]},
                "confidence": {"type": "number"},
            },
            "required": ["confidence", "sentiment"],
            "additionalProperties": false,
        })
    }

    #[test]
    fn structured_response_returns_the_parsed_object() {
        let value = structured_response(
            r#"{"sentiment": "positive", "confidence": 0.9}"#,
            &sentiment_schema(),
        )
        .expect("conforming response");
        assert_eq!(value["sentiment"], "positive");
    }

    #[test]
    fn structured_response_rejects_non_json_text() {
        // Previously this collapsed to `Value::String(text)` (chat-turn) or
        // `structured_output: None` (chat-completion), and the step "succeeded"
        // with the wrong shape.
        let err = structured_response("Sure! The sentiment is positive.", &sentiment_schema())
            .expect_err("non-JSON response must fail the step");
        assert_eq!(err.code, "AI_STRUCTURED_OUTPUT_INVALID");
        assert_eq!(err.category, "permanent");
        assert!(err.message.contains("not valid JSON"), "{}", err.message);
    }

    #[test]
    fn structured_response_rejects_schema_violations() {
        let err = structured_response(r#"{"sentiment": "positive"}"#, &sentiment_schema())
            .expect_err("missing required property must fail the step");
        assert_eq!(err.code, "AI_STRUCTURED_OUTPUT_SCHEMA_MISMATCH");
        assert_eq!(err.category, "permanent");
        assert!(err.message.contains("`confidence`"), "{}", err.message);
    }

    #[test]
    fn structured_response_accepts_nullable_required_fields() {
        let schema = json!({
            "type": "object",
            "properties": {
                "sentiment": {"type": "string", "enum": ["positive", "negative"]},
                "confidence": {"type": ["number", "null"]},
                "note": {"type": "string", "nullable": true},
                "tag": {"anyOf": [{"type": "string"}, {"type": "null"}]}
            },
            "required": ["sentiment", "confidence", "note", "tag"],
            "additionalProperties": false
        });

        let value = structured_response(
            r#"{"sentiment": "positive", "confidence": null, "note": null, "tag": null}"#,
            &schema,
        )
        .expect("nullable required fields should accept null");
        assert!(value["confidence"].is_null());
        assert!(value["note"].is_null());
        assert!(value["tag"].is_null());

        let err = structured_response(
            r#"{"sentiment": "positive", "confidence": "high", "note": null, "tag": null}"#,
            &schema,
        )
        .expect_err("non-matching union type should fail validation");
        assert_eq!(err.code, "AI_STRUCTURED_OUTPUT_SCHEMA_MISMATCH");
        assert!(
            err.message.contains("expected number | null, got string"),
            "{}",
            err.message
        );
    }

    #[test]
    fn openai_structured_output_uses_shared_schema_validation() {
        let schema = json!({
            "type": "object",
            "properties": {
                "sentiment": {"type": "string", "enum": ["positive", "negative"]},
                "confidence": {"type": ["number", "null"]}
            },
            "required": ["sentiment", "confidence"],
            "additionalProperties": false
        });

        let ok_resp = json!({
            "model": "gpt-4o-mini",
            "choices": [{
                "message": {"content": r#"{"sentiment": "positive", "confidence": null}"#},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
        });
        let output = parse_openai_structured_output(&ok_resp, &schema)
            .expect("nullable required field should pass OpenAI structured output");
        assert_eq!(output.model, "gpt-4o-mini");
        assert_eq!(output.usage.total_tokens, 15);
        assert_eq!(
            output.structured_output,
            Some(json!({"sentiment": "positive", "confidence": null}))
        );

        let bad_json_resp = json!({
            "model": "gpt-4o-mini",
            "choices": [{
                "message": {"content": "not json"},
                "finish_reason": "stop"
            }]
        });
        let err = parse_openai_structured_output(&bad_json_resp, &schema)
            .expect_err("invalid JSON should use AI_STRUCTURED_OUTPUT_INVALID");
        assert_eq!(err.code, "AI_STRUCTURED_OUTPUT_INVALID");

        let mismatch_resp = json!({
            "model": "gpt-4o-mini",
            "choices": [{
                "message": {"content": r#"{"sentiment": "positive", "confidence": "nope"}"#},
                "finish_reason": "stop"
            }]
        });
        let err = parse_openai_structured_output(&mismatch_resp, &schema)
            .expect_err("schema mismatch should use AI_STRUCTURED_OUTPUT_SCHEMA_MISMATCH");
        assert_eq!(err.code, "AI_STRUCTURED_OUTPUT_SCHEMA_MISMATCH");
    }

    #[test]
    fn structured_response_error_bounds_the_echoed_text() {
        let err = structured_response(&"x".repeat(5_000), &sentiment_schema())
            .expect_err("non-JSON response");
        assert!(err.message.len() < 1_000, "{}", err.message.len());
    }

    /// `vision-to-text` shares `structured_response` with the Ai Agent
    /// capabilities: declaring an `output_schema` and getting back prose (a
    /// common vision-model behaviour) used to yield `structured_output: None`
    /// with no error at all.
    #[test]
    fn vision_structured_output_follows_the_same_contract() {
        let schema = sentiment_schema();

        let value = structured_response(r#"{"sentiment": "negative", "confidence": 0.4}"#, &schema)
            .expect("conforming response");
        assert_eq!(value["sentiment"], "negative");

        let err = structured_response("The image shows a negative sentiment.", &schema)
            .expect_err("prose must fail rather than silently vanish");
        assert_eq!(err.code, "AI_STRUCTURED_OUTPUT_INVALID");
    }

    #[test]
    fn output_schema_serialization_is_optional_but_not_silent() {
        assert_eq!(serialize_output_schema(None).expect("no schema"), None);
        let schema = sentiment_schema();
        let serialized = serialize_output_schema(Some(&schema))
            .expect("serializable schema")
            .expect("some");
        assert_eq!(
            serde_json::from_str::<Value>(&serialized).expect("round-trips"),
            schema
        );
    }

    // `#[field(example = ...)]` values are attribute literals and cannot
    // reference consts, so pin the model examples to the shared defaults here
    // (the runtime fallbacks already reference the consts directly).
    #[test]
    fn model_field_examples_match_shared_defaults() {
        use runtara_dsl::agent_meta::InputTypeMeta;

        fn model_example(meta: &'static InputTypeMeta) -> Option<&'static str> {
            meta.fields
                .iter()
                .find(|f| f.name == "model")
                .and_then(|f| f.example)
        }

        assert_eq!(
            model_example(&__INPUT_META_TextCompletionInput),
            Some(DEFAULT_OPENAI_MODEL)
        );
        assert_eq!(
            model_example(&__INPUT_META_VisionToTextInput),
            Some(DEFAULT_OPENAI_MODEL)
        );
    }

    #[tokio::test]
    async fn embed_text_rejects_missing_connection() {
        let input = EmbedTextInput {
            _connection: None,
            provider: PROVIDER_OPENAI.into(),
            texts: vec!["hi".into()],
            model: None,
            dimension: None,
        };
        let err = embed_text(input).await.unwrap_err();
        assert_eq!(err.code, "AI_TOOLS_MISSING_CONNECTION");
    }

    #[test]
    fn provider_is_inferred_from_connection_integration() {
        assert_eq!(
            require_provider_for_connection(&fake_connection("openai_api_key")).unwrap(),
            PROVIDER_OPENAI
        );
        assert_eq!(
            require_provider_for_connection(&fake_connection("aws_credentials")).unwrap(),
            PROVIDER_BEDROCK
        );
    }

    #[test]
    fn connection_without_registered_ai_integration_is_rejected() {
        let err = require_provider_for_connection(&fake_connection("sqs_credentials")).unwrap_err();
        assert_eq!(err.code, "AI_TOOLS_UNSUPPORTED_CONNECTION");
    }

    #[tokio::test]
    async fn embed_text_rejects_empty_batch() {
        let input = EmbedTextInput {
            _connection: Some(fake_connection("openai_api_key")),
            provider: PROVIDER_OPENAI.into(),
            texts: vec![],
            model: None,
            dimension: None,
        };
        let err = embed_text(input).await.unwrap_err();
        assert_eq!(err.code, "AI_TOOLS_INVALID_INPUT");
        assert!(err.message.contains("at least one"), "{}", err.message);
    }

    #[tokio::test]
    async fn embed_text_rejects_empty_text_entry() {
        let input = EmbedTextInput {
            _connection: Some(fake_connection("openai_api_key")),
            provider: PROVIDER_OPENAI.into(),
            texts: vec!["ok".into(), String::new()],
            model: None,
            dimension: None,
        };
        let err = embed_text(input).await.unwrap_err();
        assert_eq!(err.code, "AI_TOOLS_INVALID_INPUT");
        assert!(err.message.contains("non-empty"), "{}", err.message);
    }

    #[tokio::test]
    async fn embed_text_rejects_oversize_dimension() {
        let input = EmbedTextInput {
            _connection: Some(fake_connection("openai_api_key")),
            provider: PROVIDER_OPENAI.into(),
            texts: vec!["x".into()],
            model: None,
            dimension: Some(99_999),
        };
        let err = embed_text(input).await.unwrap_err();
        assert_eq!(err.code, "AI_TOOLS_INVALID_INPUT");
        assert!(err.message.contains("dimension"), "{}", err.message);
    }

    #[tokio::test]
    async fn embed_text_rejects_zero_dimension() {
        let input = EmbedTextInput {
            _connection: Some(fake_connection("openai_api_key")),
            provider: PROVIDER_OPENAI.into(),
            texts: vec!["x".into()],
            model: None,
            dimension: Some(0),
        };
        let err = embed_text(input).await.unwrap_err();
        assert_eq!(err.code, "AI_TOOLS_INVALID_INPUT");
    }

    #[tokio::test]
    async fn embed_text_rejects_oversize_batch() {
        let texts = (0..AI_EMBED_TEXT_BATCH_CAP + 1)
            .map(|i| format!("t-{}", i))
            .collect();
        let input = EmbedTextInput {
            _connection: Some(fake_connection("openai_api_key")),
            provider: PROVIDER_OPENAI.into(),
            texts,
            model: None,
            dimension: None,
        };
        let err = embed_text(input).await.unwrap_err();
        assert_eq!(err.code, "AI_TOOLS_BATCH_TOO_LARGE");
    }

    fn vision_input(model: Option<String>) -> VisionToTextInput {
        VisionToTextInput {
            _connection: Some(fake_connection("aws_credentials")),
            provider: PROVIDER_BEDROCK.into(),
            prompt: "describe this".into(),
            image_data: Some("aGVsbG8=".into()),
            image_url: None,
            model,
            max_tokens: None,
            temperature: None,
            output_schema: None,
        }
    }

    #[tokio::test]
    async fn vision_to_text_bedrock_rejects_non_anthropic_model() {
        let err = vision_to_text(vision_input(Some("qwen.qwen3-32b-v1:0".into())))
            .await
            .unwrap_err();
        assert_eq!(err.code, "AI_TOOLS_UNSUPPORTED_FEATURE");
        assert_eq!(err.attributes["model"], "qwen.qwen3-32b-v1:0");
    }

    fn bedrock_vision(model: &str) -> bool {
        runtara_ai::features::supports("aws_credentials", Feature::VisionToText, Some(model))
    }

    #[test]
    fn bedrock_vision_model_supported_accepts_catalog_claude_4_ids() {
        // Every Anthropic id actually shipped in bedrock_models.generated.json.
        assert!(bedrock_vision("anthropic.claude-sonnet-4-6"));
        assert!(bedrock_vision("anthropic.claude-opus-4-6-v1"));
        assert!(bedrock_vision("anthropic.claude-opus-4-5-20251101-v1:0"));
        assert!(bedrock_vision("anthropic.claude-sonnet-4-5-20250929-v1:0"));
        assert!(bedrock_vision("anthropic.claude-haiku-4-5-20251001-v1:0"));
        // Old Claude 3.x ids remain supported too.
        assert!(bedrock_vision("anthropic.claude-3-5-sonnet-20240620-v1:0"));
    }

    #[test]
    fn bedrock_vision_model_supported_rejects_non_anthropic_ids() {
        assert!(!bedrock_vision("qwen.qwen3-32b-v1:0"));
        assert!(!bedrock_vision("amazon.titan-embed-text-v2:0"));
    }

    #[test]
    fn vision_to_text_bedrock_default_model_clears_gate() {
        // The fallback default itself must be a catalog-present, gate-passing id.
        assert!(bedrock_vision(DEFAULT_BEDROCK_MODEL));
    }

    #[test]
    fn chat_completion_output_forwards_model_and_usage() {
        use runtara_ai::completion::Usage;
        use runtara_ai::{AssistantContent, CompletionResponse, OneOrMany};

        let response = CompletionResponse {
            stop_reason: None,
            choice: OneOrMany::one(AssistantContent::text("Hello")),
            model: Some("gpt-4o-2024-08-06".to_string()),
            usage: Some(Usage {
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                prompt_tokens: 12,
                completion_tokens: 4,
                total_tokens: 16,
            }),
        };

        let out = build_chat_completion_output(response, None).unwrap();
        assert_eq!(out.model.as_deref(), Some("gpt-4o-2024-08-06"));
        assert_eq!(
            out.usage,
            Some(json!({
                "prompt_tokens": 12,
                "completion_tokens": 4,
                "total_tokens": 16
            }))
        );
    }

    #[test]
    fn analyze_document_validates_its_structured_answer() {
        use runtara_ai::{AssistantContent, CompletionResponse, OneOrMany};
        let answer = |text: &str| CompletionResponse {
            stop_reason: None,
            choice: OneOrMany::one(AssistantContent::text(text)),
            model: Some("m".into()),
            usage: None,
        };
        let schema = json!({
            "type": "object",
            "properties": {"total": {"type": "number"}},
            "required": ["total"]
        });

        let out = analyze_document_output(answer(r#"{"total": 42}"#), Some(&schema)).unwrap();
        assert_eq!(out.structured_output, Some(json!({"total": 42})));

        let not_json =
            analyze_document_output(answer("The total is 42."), Some(&schema)).unwrap_err();
        assert_eq!(not_json.code, "AI_STRUCTURED_OUTPUT_INVALID");
        assert_eq!(not_json.category, "permanent");

        let mismatch =
            analyze_document_output(answer(r#"{"sum": 42}"#), Some(&schema)).unwrap_err();
        assert_eq!(mismatch.code, "AI_STRUCTURED_OUTPUT_SCHEMA_MISMATCH");

        let plain = analyze_document_output(answer("A receipt."), None).unwrap();
        assert_eq!(plain.text, "A receipt.");
        assert_eq!(plain.structured_output, None);
    }

    #[test]
    fn the_summarizer_sees_no_thinking_and_no_signatures() {
        let prompt = memory_summary_prompt(&[json!({"role": "assistant", "content": [
            {"reasoning": "secret plan", "signature": "s1"},
            {"reasoning": "", "redacted": "opaque-bytes"},
            {"text": "The answer.", "signature": "s2"}
        ]})]);
        assert!(prompt.contains("The answer."));
        for hidden in ["secret plan", "opaque-bytes", "s1", "s2"] {
            assert!(!prompt.contains(hidden), "{hidden} in {prompt}");
        }
    }

    #[test]
    fn compaction_never_parts_a_tool_result_from_its_call() {
        let history = vec![
            json!({"role": "user", "content": [{"type": "text", "text": "q"}]}),
            json!({"role": "assistant", "content": [{"id": "c1", "function": {"name": "t", "arguments": {}}}]}),
            json!({"role": "user", "content": [{"type": "tool_result", "id": "c1", "content": [{"type": "text", "text": "r"}]}]}),
            json!({"role": "assistant", "content": [{"text": "a"}]}),
        ];
        // Dropping two would leave c1's result without its call: cut at the
        // next assistant message instead.
        assert_eq!(compaction_cut(&history, 2), Some(3));
        assert_eq!(compaction_cut(&history, 1), Some(1));
        assert_eq!(compaction_cut(&history[..3], 2), None);
    }

    #[test]
    fn an_invalid_answer_is_returned_for_the_loop_to_repair() {
        use runtara_ai::{AssistantContent, CompletionResponse, OneOrMany, StopReason};
        let schema = json!({
            "type": "object",
            "properties": {"total": {"type": "number"}},
            "required": ["total"]
        });
        let answer = || CompletionResponse {
            choice: OneOrMany::one(AssistantContent::text(r#"{"sum": 1}"#)),
            model: None,
            usage: None,
            stop_reason: Some(StopReason::End),
        };
        let out = build_chat_turn_output(
            answer(),
            Vec::new(),
            1,
            Vec::new(),
            &[],
            Some(&schema),
            true,
        )
        .unwrap();
        assert_eq!(out.action, "invalid");
        assert_eq!(out.stop_reason.as_deref(), Some("end"));
        assert!(!out.validation_errors.is_empty());
        // The answer stays in the conversation, for the follow-up to fix.
        assert_eq!(out.chat_history.len(), 1);

        // Without `on_invalid: return`, it fails the turn as before.
        let failed = build_chat_turn_output(
            answer(),
            Vec::new(),
            1,
            Vec::new(),
            &[],
            Some(&schema),
            false,
        )
        .unwrap_err();
        assert_eq!(failed.code, "AI_STRUCTURED_OUTPUT_SCHEMA_MISMATCH");
    }

    #[test]
    fn the_request_settings_are_read_from_their_inputs() {
        let settings = request_settings(
            Some(&json!({"tool": "lookup"})),
            &["END".to_string()],
            true,
            Some(&json!({"effort": "low", "budget_tokens": 1000})),
        )
        .unwrap();
        assert_eq!(
            settings.tool_choice,
            Some(runtara_ai::ToolChoice::Tool("lookup".into()))
        );
        assert!(settings.cache);
        assert_eq!(settings.reasoning.unwrap().budget_tokens, Some(1000));
        let short =
            request_settings(Some(&json!("required")), &[], false, Some(&json!("high"))).unwrap();
        assert_eq!(short.tool_choice, Some(runtara_ai::ToolChoice::Required));
        assert_eq!(
            short.reasoning.unwrap().effort,
            Some(runtara_ai::ReasoningEffort::High)
        );
        let bad = request_settings(Some(&json!("always")), &[], false, None).unwrap_err();
        assert_eq!(bad.code, "AI_TOOLS_INVALID_INPUT");
    }

    #[test]
    fn a_tool_result_carries_the_documents_it_returned() {
        use runtara_ai::message::ToolResultContent;
        let blob = json!({
            "$runtaraBlob": "blob_01937c5a12347abc8000abcdef012345",
            "contentType": "image/png",
            "sizeBytes": 10
        });
        let parts = tool_result_content(Some(&json!([{"page": 1}, blob]))).unwrap();
        assert!(matches!(&parts[0], ToolResultContent::Text(t) if t.text.contains("page")));
        assert!(
            matches!(&parts[1], ToolResultContent::Document(d) if d.content_type == "image/png")
        );
        let text = tool_result_content(Some(&json!({"ok": true}))).unwrap();
        assert!(matches!(&text[0], ToolResultContent::Text(t) if t.text == r#"{"ok":true}"#));
    }

    #[test]
    fn a_document_is_a_blob_ref_with_its_type_and_size() {
        let doc = document_ref(&json!({
            "$runtaraBlob": "blob_01937c5a12347abc8000abcdef012345",
            "filename": "invoice.pdf",
            "contentType": "application/pdf",
            "sizeBytes": 1200
        }))
        .unwrap();
        assert_eq!(doc.content_type, "application/pdf");
        assert_eq!(doc.size_bytes, Some(1200));

        let bare_id = document_ref(&json!("blob_01937c5a12347abc8000abcdef012345")).unwrap_err();
        assert_eq!(bare_id.code, "INVALID_BLOB_REF");
        assert_eq!(bare_id.category, "permanent");
    }

    #[test]
    fn a_document_the_provider_cannot_take_fails_permanently_with_its_code() {
        let failure =
            runtara_ai::CompletionFailure::from(runtara_ai::CompletionError::Unsupported(
                "Anthropic does not read documents of type text/csv".into(),
            ));
        let error = completion_error("AI_DOCUMENT_FAILED", failure);
        assert_eq!(error.code, "AI_TOOLS_UNSUPPORTED_FEATURE");
        assert_eq!(error.category, "permanent");

        let failure = runtara_ai::CompletionFailure::from(
            runtara_ai::CompletionError::DocumentTooLarge("too large".into()),
        );
        let error = completion_error("AI_DOCUMENT_FAILED", failure);
        assert_eq!(error.code, "AI_DOCUMENT_TOO_LARGE");
        assert_eq!(error.category, "permanent");
    }

    #[test]
    fn chat_turn_output_forwards_model_and_usage_for_complete_and_tools() {
        use runtara_ai::completion::Usage;
        use runtara_ai::{AssistantContent, CompletionResponse, OneOrMany};

        let usage = Usage {
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
        };
        let expected_usage = json!({
            "prompt_tokens": 10,
            "completion_tokens": 5,
            "total_tokens": 15
        });

        let complete_resp = CompletionResponse {
            stop_reason: None,
            choice: OneOrMany::one(AssistantContent::text("Done")),
            model: Some("claude-sonnet-4-6-20260217".to_string()),
            usage: Some(usage.clone()),
        };
        let complete_out =
            build_chat_turn_output(complete_resp, Vec::new(), 1, Vec::new(), &[], None, false)
                .unwrap();
        assert_eq!(complete_out.action, "complete");
        assert_eq!(
            complete_out.model.as_deref(),
            Some("claude-sonnet-4-6-20260217")
        );
        assert_eq!(complete_out.usage, Some(expected_usage.clone()));

        let tools_resp = CompletionResponse {
            stop_reason: None,
            choice: OneOrMany::one(AssistantContent::tool_call(
                "call_1",
                "lookup",
                json!({"sku": "A1"}),
            )),
            model: Some("gemini-2.5-pro-002".to_string()),
            usage: Some(usage),
        };
        let tools_out = build_chat_turn_output(
            tools_resp,
            Vec::new(),
            1,
            Vec::new(),
            &["lookup".to_string()],
            None,
            false,
        )
        .unwrap();
        assert_eq!(tools_out.action, "tools");
        assert_eq!(tools_out.model.as_deref(), Some("gemini-2.5-pro-002"));
        assert_eq!(tools_out.usage, Some(expected_usage));
    }
}

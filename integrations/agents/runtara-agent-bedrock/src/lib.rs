//! AWS Bedrock integration agent — WebAssembly component.
//!
//! Capability metadata travels through `#[capability_input]` / `#[capability]` /
//! `#[capability_output]` annotations on the same Rust types and functions that
//! the wasm cdylib's `invoke` dispatcher calls into. The workspace binary
//! `runtara-agent-bundle-emit` reads these macro-emitted `&'static` statics on
//! the host architecture and writes `runtara_agent_bedrock.meta.json` next to
//! the `.wasm` — the JSON is a build artifact, never hand-edited.
//!
//! Routing model: `runtara-http` invokes the typed outbound host service.
//! The explicit connection ID selects host-side credentials, signing, and
//! destination resolution. Ordinary component instances never receive secrets.
//!
//! For the control-plane `list-foundation-models` capability we pass a
//! `bedrock.amazonaws.com` host placeholder; the outbound host service rewrites the service
//! subdomain from `bedrock-runtime` to `bedrock` when the connection service
//! parameter routes it that way.
#![allow(clippy::result_large_err)]

pub use runtara_agent_kit::{AgentError, RawConnection};
use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

// ============================================================================
// Shared helpers
// ============================================================================

/// Resolve the connection or return the legacy `BEDROCK_MISSING_CONNECTION`
/// error code (preserved for wire compatibility).
fn require_connection(connection: Option<&RawConnection>) -> Result<&RawConnection, AgentError> {
    connection.ok_or_else(|| {
        AgentError::permanent(
            "BEDROCK_MISSING_CONNECTION",
            "Bedrock connection is required",
        )
        .with_attr("integration", "BEDROCK")
    })
}

/// GET a Bedrock control-plane path (`bedrock.amazonaws.com`, distinct from
/// the runtime endpoint). Same host routing as `bedrock_post` — the outbound host service
/// resolves region/credentials from the connection.
async fn bedrock_get(
    connection: &RawConnection,
    path: &str,
    timeout_ms: u64,
) -> Result<Value, AgentError> {
    let url = format!("https://bedrock.amazonaws.com{path}");

    let client = runtara_http::HttpClient::with_timeout(Duration::from_millis(timeout_ms));
    let response = client
        .request("GET", &url)
        .header("Accept", "application/json")
        .connection_id(&connection.connection_id)
        .call_agent_async()
        .await
        .map_err(|e| {
            AgentError::transient(
                "NETWORK_ERROR",
                format!("Bedrock GET request to {path} failed: {e}"),
            )
            .with_attr("integration", "BEDROCK")
        })?;

    let status = response.status;
    if !(200..300).contains(&status) {
        let body_text = String::from_utf8_lossy(&response.body).to_string();
        let (category, code) = if status == 429 {
            ("transient", "HTTP_429")
        } else if (500..600).contains(&status) {
            ("transient", "HTTP_5XX")
        } else {
            ("permanent", "HTTP_4XX")
        };
        let err = if category == "transient" {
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
        return Err(err
            .with_attr("integration", "BEDROCK")
            .with_attr("status_code", status.to_string())
            .with_attr("path", path.to_string())
            .with_attr("body", truncate(&body_text, 512)));
    }

    serde_json::from_slice(&response.body).map_err(|e| {
        AgentError::permanent(
            "RESPONSE_PARSE_ERROR",
            format!("Bedrock response parse error: {e}"),
        )
        .with_attr("integration", "BEDROCK")
    })
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        let mut t = s[..max].to_string();
        t.push('…');
        t
    }
}

// ============================================================================
// Invoke Model (raw passthrough)
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Bedrock Invoke Model Input")]
pub struct BedrockInvokeModelInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Model ID",
        description = "The Bedrock model ID to invoke",
        example = "anthropic.claude-sonnet-4-6"
    )]
    pub model_id: String,

    #[field(
        display_name = "Body",
        description = "The request body to send to the model (format depends on model)",
        example = "{\"messages\": [{\"role\": \"user\", \"content\": \"Hello\"}], \"max_tokens\": 1024}"
    )]
    pub body: Value,

    #[field(
        display_name = "Accept",
        description = "The MIME type for the response",
        example = "application/json",
        default = "application/json"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accept: Option<String>,

    #[field(
        display_name = "Content Type",
        description = "The MIME type of the request body",
        example = "application/json",
        default = "application/json"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Bedrock Invoke Model Output")]
pub struct BedrockInvokeModelOutput {
    #[field(
        display_name = "Body",
        description = "The response body from the model"
    )]
    pub body: Value,

    #[field(
        display_name = "Content Type",
        description = "The MIME type of the response"
    )]
    pub content_type: String,
}

#[capability(
    module = "bedrock",
    display_name = "Invoke Model",
    summary = "Run any AWS Bedrock model with your own instructions and settings.",
    description = "Directly invoke any AWS Bedrock model with custom request body"
)]
pub async fn bedrock_invoke_model(
    input: BedrockInvokeModelInput,
) -> Result<BedrockInvokeModelOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;

    let content_type = input
        .content_type
        .unwrap_or_else(|| "application/json".to_string());
    let accept = input
        .accept
        .unwrap_or_else(|| "application/json".to_string());

    let body_bytes = serde_json::to_vec(&input.body).map_err(|e| {
        AgentError::permanent("SERIALIZATION_ERROR", e.to_string())
            .with_attr("integration", "BEDROCK")
    })?;

    let client = runtara_http::HttpClient::with_timeout(Duration::from_millis(
        runtara_dsl::DEFAULT_STEP_TIMEOUT_MS,
    ));
    let url = format!(
        "https://bedrock-runtime.amazonaws.com/model/{}/invoke",
        input.model_id
    );
    let response = client
        .request("POST", &url)
        .header("Content-Type", &content_type)
        .header("Accept", &accept)
        .connection_id(&connection.connection_id)
        .body_bytes(&body_bytes)
        .call_agent_async()
        .await
        .map_err(|e| {
            AgentError::transient(
                "NETWORK_ERROR",
                format!("Bedrock invoke-model request failed: {e}"),
            )
            .with_attr("integration", "BEDROCK")
        })?;

    let status = response.status;
    if !(200..300).contains(&status) {
        let body_text = String::from_utf8_lossy(&response.body).to_string();
        let (category, code) = if status == 429 {
            ("transient", "HTTP_429")
        } else if (500..600).contains(&status) {
            ("transient", "HTTP_5XX")
        } else {
            ("permanent", "HTTP_4XX")
        };
        let err = if category == "transient" {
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
        let mut err = err
            .with_attr("integration", "BEDROCK")
            .with_attr("status_code", status.to_string())
            .with_attr("body", truncate(&body_text, 512));
        // A throttle says how long to wait, when Bedrock says.
        if status == 429 {
            let header = |name: &str| {
                response
                    .headers
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(name))
                    .and_then(|(_, value)| value.trim().parse::<u64>().ok())
            };
            if let Some(ms) = header("retry-after-ms")
                .or_else(|| header("retry-after").map(|seconds| seconds.saturating_mul(1000)))
            {
                err = err.with_retry_after_ms(ms);
            }
        }
        return Err(err);
    }

    let response_content_type = response
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| "application/json".to_string());

    let body: Value = serde_json::from_slice(&response.body).map_err(|e| {
        AgentError::permanent(
            "BEDROCK_INVALID_RESPONSE",
            format!("Expected JSON response from Bedrock: {e}"),
        )
        .with_attr("integration", "BEDROCK")
    })?;

    Ok(BedrockInvokeModelOutput {
        body,
        content_type: response_content_type,
    })
}

// ============================================================================
// List Models
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Bedrock List Models Input")]
pub struct BedrockListModelsInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Bedrock List Models Output")]
pub struct BedrockListModelsOutput {
    #[field(
        display_name = "Model Summaries",
        description = "Array of available foundation models with their details"
    )]
    pub model_summaries: Vec<Value>,
}

#[capability(
    module = "bedrock",
    display_name = "List Models",
    description = "List available foundation models in AWS Bedrock"
)]
pub async fn bedrock_list_models(
    input: BedrockListModelsInput,
) -> Result<BedrockListModelsOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;

    // list-foundation-models is on the control-plane endpoint
    // (bedrock.region.amazonaws.com), not the runtime endpoint. The outbound host service
    // resolves the region from the connection.
    let resp = bedrock_get(connection, "/foundation-models", 30_000).await?;

    let model_summaries = resp["modelSummaries"]
        .as_array()
        .ok_or_else(|| {
            AgentError::permanent(
                "BEDROCK_INVALID_RESPONSE",
                "Missing modelSummaries in Bedrock response",
            )
            .with_attr("integration", "BEDROCK")
        })?
        .clone();

    Ok(BedrockListModelsOutput { model_summaries })
}

// ============================================================================
// AgentInfo assembler (host-only; the wasm binary doesn't need it)
// ============================================================================

/// Build the canonical `AgentInfo` for this agent by walking the macro-emitted
/// `&'static` statics. The workspace `runtara-agent-bundle-emit` binary calls
/// this on the host architecture and writes the JSON to disk; the wasm binary
/// itself never executes this code, so we cfg-gate it out to keep the
/// component small.
///
/// Completion, images, vision and structured output are `ai-tools`', for
/// every provider: this agent keeps only what Bedrock alone offers.
#[cfg(not(target_arch = "wasm32"))]
pub fn agent_info() -> runtara_dsl::agent_meta::AgentInfo {
    use runtara_dsl::agent_meta::{
        AgentInfo, CapabilityMeta, InputTypeMeta, OutputTypeMeta, capability_to_api_with_types,
    };
    use std::collections::HashMap;

    let caps: &[&'static CapabilityMeta] = &[
        &__CAPABILITY_META_BEDROCK_INVOKE_MODEL,
        &__CAPABILITY_META_BEDROCK_LIST_MODELS,
    ];
    let input_types: HashMap<&'static str, &'static InputTypeMeta> = [
        (
            "BedrockInvokeModelInput",
            &__INPUT_META_BedrockInvokeModelInput as &InputTypeMeta,
        ),
        (
            "BedrockListModelsInput",
            &__INPUT_META_BedrockListModelsInput as &InputTypeMeta,
        ),
    ]
    .into_iter()
    .collect();
    let output_types: HashMap<&'static str, &'static OutputTypeMeta> = [
        (
            "BedrockInvokeModelOutput",
            &__OUTPUT_META_BedrockInvokeModelOutput as &OutputTypeMeta,
        ),
        (
            "BedrockListModelsOutput",
            &__OUTPUT_META_BedrockListModelsOutput as &OutputTypeMeta,
        ),
    ]
    .into_iter()
    .collect();

    let capabilities = caps
        .iter()
        .map(|cap| {
            capability_to_api_with_types(
                cap,
                input_types.get(cap.input_type).copied(),
                output_types.get(cap.output_type).copied(),
                &output_types,
            )
        })
        .collect();

    AgentInfo {
        id: "bedrock".into(),
        name: "AWS Bedrock".into(),
        description: "What only Bedrock offers: a raw model invocation and the list of \
                      foundation models. Completion, images and vision for every provider \
                      are ai-tools'."
            .into(),
        has_side_effects: true,
        supports_connections: true,
        integration_ids: vec!["aws_credentials".to_string()],
        capabilities,
    }
}

// ============================================================================
// Wasm component plumbing
// ============================================================================

runtara_agent_macro::agent_component!(
    agent = "bedrock",
    capabilities = [bedrock_invoke_model, bedrock_list_models],
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_bedrock_alone_offers_is_here() {
        let ids: Vec<String> = agent_info()
            .capabilities
            .into_iter()
            .map(|capability| capability.id)
            .collect();
        assert_eq!(ids, ["bedrock-invoke-model", "bedrock-list-models"]);
    }
}

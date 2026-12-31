//! OpenAI integration agent — WebAssembly component.
//!
//! Capability metadata travels through `#[capability_input]` / `#[capability]` /
//! `#[capability_output]` annotations on the same Rust types and functions that
//! the wasm cdylib's `invoke` dispatcher calls into. The workspace binary
//! `runtara-agent-bundle-emit` reads these macro-emitted `&'static` statics on
//! the host architecture and writes `runtara_agent_openai.meta.json` next to
//! the `.wasm` — the JSON is a build artifact, never hand-edited.
//!
//! Routing model: `runtara-http` invokes the typed outbound host service.
//! The explicit connection ID selects host-side credentials, signing, and
//! destination resolution. Ordinary component instances never receive secrets.
#![allow(clippy::result_large_err)]

pub use runtara_agent_kit::{AgentError, RawConnection};
use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

// ============================================================================
// Shared helpers
// ============================================================================

/// Resolve the connection or return the legacy `OPENAI_MISSING_CONNECTION`
/// error code for wire compatibility.
fn require_connection(connection: Option<&RawConnection>) -> Result<&RawConnection, AgentError> {
    connection.ok_or_else(|| {
        AgentError::permanent("OPENAI_MISSING_CONNECTION", "OpenAI connection is required")
            .with_attr("integration", "OPENAI")
    })
}

/// POST `body` to `{path}` under the connection's base URL via the outbound host
/// service, so any OpenAI-compatible endpoint the connection names is honored. The
/// proxy attaches `Authorization: Bearer <api_key>` based on the connection
/// id header so the component never sees the secret.
async fn openai_post_json(
    connection: &RawConnection,
    path: &str,
    body: Value,
    timeout_ms: u64,
) -> Result<Value, AgentError> {
    let body_bytes = serde_json::to_vec(&body).map_err(|e| {
        AgentError::permanent("SERIALIZATION_ERROR", e.to_string())
            .with_attr("integration", "OPENAI")
    })?;

    let client = runtara_http::HttpClient::with_timeout(Duration::from_millis(timeout_ms));
    let response = client
        .request("POST", path)
        .header("Content-Type", "application/json")
        .connection_id(&connection.connection_id)
        .body_bytes(&body_bytes)
        .call_agent_async()
        .await
        .map_err(|e| {
            AgentError::transient(
                "NETWORK_ERROR",
                format!("OpenAI request to {path} failed: {e}"),
            )
            .with_attr("integration", "OPENAI")
        })?;

    let status = response.status;
    if !(200..300).contains(&status) {
        let body_text = String::from_utf8_lossy(&response.body).to_string();
        let mut err = if status == 429 {
            AgentError::transient(
                "HTTP_429",
                format!("OpenAI HTTP {status}: {}", truncate(&body_text, 512)),
            )
        } else if (500..600).contains(&status) {
            AgentError::transient(
                "HTTP_5XX",
                format!("OpenAI HTTP {status}: {}", truncate(&body_text, 512)),
            )
        } else {
            AgentError::permanent(
                "HTTP_4XX",
                format!("OpenAI HTTP {status}: {}", truncate(&body_text, 512)),
            )
        };
        err = err
            .with_attr("integration", "OPENAI")
            .with_attr("status_code", status.to_string())
            .with_attr("path", path.to_string())
            .with_attr("body", truncate(&body_text, 512));
        if status == 429 {
            let retry_after_ms = response
                .headers
                .get("retry-after-ms")
                .and_then(|v| v.parse::<u64>().ok())
                .or_else(|| {
                    response
                        .headers
                        .get("retry-after")
                        .and_then(|v| v.parse::<u64>().ok())
                        .map(|s| s * 1000)
                });
            if let Some(ms) = retry_after_ms {
                err = err.with_retry_after_ms(ms);
            }
        }
        return Err(err);
    }

    serde_json::from_slice(&response.body).map_err(|e| {
        AgentError::permanent(
            "RESPONSE_PARSE_ERROR",
            format!("OpenAI response parse error: {e}"),
        )
        .with_attr("integration", "OPENAI")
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
// Moderate Content
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "OpenAI Moderate Content Input")]
pub struct OpenaiModerateContentInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Input",
        description = "Text content to check for policy violations",
        example = "Hello, how are you today?"
    )]
    pub input: String,

    #[field(
        display_name = "Model",
        description = "The moderation model to use",
        example = "text-moderation-latest",
        default = "text-moderation-latest"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "OpenAI Moderate Content Output")]
pub struct OpenaiModerateContentOutput {
    #[field(
        display_name = "Results",
        description = "Array of moderation results with category flags and scores"
    )]
    pub results: Vec<Value>,

    #[field(display_name = "Model", description = "The moderation model used")]
    pub model: String,
}

#[capability(
    module = "openai",
    display_name = "Moderate Content",
    summary = "Check text for harmful or rule-breaking content with OpenAI.",
    description = "Check content for policy violations using OpenAI moderation API"
)]
pub async fn openai_moderate_content(
    input: OpenaiModerateContentInput,
) -> Result<OpenaiModerateContentOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;

    let body = json!({
        "input": input.input,
        "model": input.model.unwrap_or_else(|| "text-moderation-latest".to_string()),
    });

    let resp = openai_post_json(connection, "/v1/moderations", body, 30_000).await?;

    let results = resp["results"]
        .as_array()
        .ok_or_else(|| {
            AgentError::permanent(
                "OPENAI_INVALID_RESPONSE",
                "Missing results in OpenAI response",
            )
            .with_attr("integration", "OPENAI")
        })?
        .clone();
    let model = resp["model"].as_str().unwrap_or("unknown").to_string();

    Ok(OpenaiModerateContentOutput { results, model })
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
/// Completion, images, vision, structured output and embeddings are
/// `ai-tools`', for every provider: this agent keeps only what OpenAI alone
/// offers.
#[cfg(not(target_arch = "wasm32"))]
pub fn agent_info() -> runtara_dsl::agent_meta::AgentInfo {
    use runtara_dsl::agent_meta::{
        AgentInfo, CapabilityMeta, InputTypeMeta, OutputTypeMeta, capability_to_api_with_types,
    };
    use std::collections::HashMap;

    let caps: &[&'static CapabilityMeta] = &[&__CAPABILITY_META_OPENAI_MODERATE_CONTENT];
    let input_types: HashMap<&'static str, &'static InputTypeMeta> = [(
        "OpenaiModerateContentInput",
        &__INPUT_META_OpenaiModerateContentInput as &InputTypeMeta,
    )]
    .into_iter()
    .collect();
    let output_types: HashMap<&'static str, &'static OutputTypeMeta> = [(
        "OpenaiModerateContentOutput",
        &__OUTPUT_META_OpenaiModerateContentOutput as &OutputTypeMeta,
    )]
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
        id: "openai".into(),
        name: "OpenAI".into(),
        description: "What only OpenAI offers: content moderation. Completion, images, vision \
                      and embeddings for every provider are ai-tools'."
            .into(),
        has_side_effects: true,
        supports_connections: true,
        integration_ids: vec!["openai_api_key".to_string()],
        capabilities,
    }
}

// ============================================================================
// Wasm component plumbing
// ============================================================================

runtara_agent_macro::agent_component!(agent = "openai", capabilities = [openai_moderate_content],);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_openai_alone_offers_is_here() {
        let ids: Vec<String> = agent_info()
            .capabilities
            .into_iter()
            .map(|capability| capability.id)
            .collect();
        assert_eq!(ids, ["openai-moderate-content"]);
    }
}

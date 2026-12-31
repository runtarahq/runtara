//! Mailgun email agent — WebAssembly component.
//!
//! Capability metadata travels through `#[capability_input]` / `#[capability]` /
//! `#[capability_output]` annotations on the same Rust types and functions that
//! the wasm cdylib's `invoke` dispatcher calls into. The workspace binary
//! `runtara-agent-bundle-emit` reads these macro-emitted `&'static` statics on
//! the host architecture and writes `runtara_agent_mailgun.meta.json` next to
//! the `.wasm` — the JSON is a build artifact, never hand-edited.
//!
//! Routing model: `runtara-http` invokes the typed outbound host service.
//! The explicit connection ID selects host-side credentials, signing, and
//! destination resolution. Ordinary component instances never receive secrets.
//!
//! The `domain` connection parameter is a non-credential config value exposed
//! in `connection.parameters` (JSON object); the capability reads it to build
//! the request path and the default sender address.
#![allow(clippy::result_large_err)]

mod downloads;
pub use downloads::*;

pub use runtara_agent_kit::{AgentError, RawConnection};
use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

// ============================================================================
// Send Email
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Send Email Input")]
pub struct SendEmailInput {
    /// Connection data injected by the wasm Guest::invoke wrapper before
    /// dispatching to the capability executor. `#[field(skip)]` keeps this
    /// out of the capability metadata (the UI/runtime fills it from the
    /// configured connection, not from user input).
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "To",
        description = "Recipient email address(es), comma-separated for multiple",
        example = "user@example.com"
    )]
    pub to: String,

    #[field(
        display_name = "Subject",
        description = "Email subject line",
        example = "Order Confirmation"
    )]
    pub subject: String,

    #[field(display_name = "Text Body", description = "Plain text email body")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,

    #[field(
        display_name = "HTML Body",
        description = "HTML email body (takes precedence over text when both provided)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,

    #[field(
        display_name = "From",
        description = "Sender email address (defaults to noreply@{domain})"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,

    #[field(display_name = "CC", description = "CC recipients, comma-separated")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cc: Option<String>,

    #[field(display_name = "BCC", description = "BCC recipients, comma-separated")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bcc: Option<String>,

    #[field(display_name = "Reply-To", description = "Reply-To email address")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,

    #[field(
        display_name = "Tags",
        description = "Comma-separated tags for tracking"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Send Email Output")]
pub struct SendEmailOutput {
    #[field(
        display_name = "Message ID",
        description = "Mailgun message ID for tracking",
        example = "<20210101.0123456789.ABCD@mailgun.org>"
    )]
    pub id: String,

    #[field(
        display_name = "Message",
        description = "Mailgun response message",
        example = "Queued. Thank you."
    )]
    pub message: String,
}

#[capability(
    module = "mailgun",
    display_name = "Send Email (Mailgun)",
    summary = "Send an email through your Mailgun account.",
    description = "Send an email via Mailgun REST API. Credentials are injected server-side by the runtara HTTP proxy."
)]
pub async fn send_email(input: SendEmailInput) -> Result<SendEmailOutput, AgentError> {
    let connection = input._connection.as_ref().ok_or_else(|| {
        AgentError::permanent(
            "MAILGUN_MISSING_CONNECTION",
            "MAILGUN capability invoked without a connection — add one in the step configuration",
        )
        .with_attr("integration", "MAILGUN")
    })?;

    // `domain` is a non-credential config param needed for path building and
    // the default sender address.
    let domain = connection.parameters["domain"].as_str().ok_or_else(|| {
        AgentError::permanent(
            "MAILGUN_MISSING_FIELD",
            "MAILGUN connection parameters missing required field: domain",
        )
        .with_attr("integration", "MAILGUN")
        .with_attr("field", "domain")
    })?;

    let from = input
        .from
        .clone()
        .unwrap_or_else(|| format!("noreply@{}", domain));

    // Build form-urlencoded body identical to the legacy implementation.
    let mut form_parts: Vec<(&str, String)> =
        vec![("from", from), ("to", input.to), ("subject", input.subject)];

    if let Some(text) = input.text {
        form_parts.push(("text", text));
    }
    if let Some(html) = input.html {
        form_parts.push(("html", html));
    }
    if let Some(cc) = input.cc {
        form_parts.push(("cc", cc));
    }
    if let Some(bcc) = input.bcc {
        form_parts.push(("bcc", bcc));
    }
    if let Some(reply_to) = input.reply_to {
        form_parts.push(("h:Reply-To", reply_to));
    }

    // Collect tag strings as owned values so their lifetimes outlive form_parts.
    let tag_strings: Vec<String> = input
        .tags
        .as_deref()
        .unwrap_or("")
        .split(',')
        .filter(|t| !t.trim().is_empty())
        .map(|t| t.trim().to_string())
        .collect();
    for tag in &tag_strings {
        form_parts.push(("o:tag", tag.clone()));
    }

    let encoded_body = url_encode_form(&form_parts);

    // Route through the outbound host service with the connection id so the outbound host service injects
    // Authorization: Basic <base64(api:<key>)> and resolves the base URL.
    let url = format!("/v3/{}/messages", domain);
    let client = runtara_http::HttpClient::with_timeout(Duration::from_millis(30_000));
    let response = client
        .request("POST", &url)
        .connection_id(&connection.connection_id)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body_bytes(encoded_body.as_bytes())
        .call_agent_async()
        .await
        .map_err(|e| {
            AgentError::transient(
                "MAILGUN_NETWORK_ERROR",
                format!("request to Mailgun failed: {e}"),
            )
            .with_attr("integration", "MAILGUN")
        })?;

    let status = response.status;
    if !(200..300).contains(&status) {
        let body_text = String::from_utf8_lossy(&response.body).to_string();
        let mut err = if status == 429 || (500..600).contains(&status) {
            AgentError::transient(
                "MAILGUN_UPSTREAM_ERROR",
                format!("Mailgun HTTP {status}: {}", truncate(&body_text, 512)),
            )
        } else if status == 401 || status == 403 {
            AgentError::permanent(
                "MAILGUN_UNAUTHORIZED",
                format!("Mailgun HTTP {status}: {}", truncate(&body_text, 512)),
            )
        } else {
            AgentError::permanent(
                "MAILGUN_REQUEST_FAILED",
                format!("Mailgun HTTP {status}: {}", truncate(&body_text, 512)),
            )
        };
        err = err
            .with_attr("integration", "MAILGUN")
            .with_attr("status_code", status.to_string())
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

    let resp_json: Value = serde_json::from_slice(&response.body).map_err(|e| {
        AgentError::permanent(
            "MAILGUN_RESPONSE_PARSE_ERROR",
            format!("failed to parse Mailgun response: {e}"),
        )
        .with_attr("integration", "MAILGUN")
    })?;

    Ok(SendEmailOutput {
        id: resp_json["id"].as_str().unwrap_or("").to_string(),
        message: resp_json["message"]
            .as_str()
            .unwrap_or("Queued")
            .to_string(),
    })
}

// ============================================================================
// Send Email With Blob Attachment
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Send Email With Blob Input")]
pub struct SendEmailWithBlobInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "To",
        description = "Recipient email address(es), comma-separated for multiple",
        example = "user@example.com"
    )]
    pub to: String,

    #[field(
        display_name = "Subject",
        description = "Email subject line",
        example = "Invoice Attached"
    )]
    pub subject: String,

    #[field(
        display_name = "Attachment Blob",
        description = "Canonical BlobRef object ({ \"$runtaraBlob\": \"blob_...\" }) or blob ID string to attach via multipart streaming"
    )]
    pub blob: Value,

    #[field(
        display_name = "Attachment Filename",
        description = "Optional filename override for the attached file (defaults to the blob's filename)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,

    #[field(display_name = "Text Body", description = "Plain text email body")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,

    #[field(
        display_name = "HTML Body",
        description = "HTML email body (takes precedence over text when both provided)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,

    #[field(
        display_name = "From",
        description = "Sender email address (defaults to noreply@{domain})"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,

    #[field(display_name = "CC", description = "CC recipients, comma-separated")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cc: Option<String>,

    #[field(display_name = "BCC", description = "BCC recipients, comma-separated")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bcc: Option<String>,

    #[field(display_name = "Reply-To", description = "Reply-To email address")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,

    #[field(
        display_name = "Tags",
        description = "Comma-separated tags for tracking"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<String>,
}

fn parse_blob_id(val: &Value) -> Result<String, AgentError> {
    let id = val.as_str().or_else(|| {
        val.as_object()
            .and_then(|o| o.get(runtara_dsl::blob_ref::BLOB_REF_SENTINEL_KEY))
            .and_then(Value::as_str)
    });
    match id {
        Some(id) if runtara_dsl::blob_ref::validate_blob_id(id).is_ok() => Ok(id.to_owned()),
        _ => Err(AgentError::permanent(
            "INVALID_BLOB_REF",
            "expected a canonical BlobRef object {\"$runtaraBlob\": \"blob_...\"} or valid blob ID string",
        )),
    }
}

#[capability(
    id = "send-email-with-blob",
    summary = "Send an email through Mailgun with a saved file attached.",
    module = "mailgun",
    display_name = "Send Email With Blob Attachment (Mailgun)",
    description = "Send an email via Mailgun streaming a stored BlobRef directly as a multipart attachment on the host without buffering file bytes in WASM memory.",
    side_effects = true,
    rate_limited = true
)]
pub async fn send_email_with_blob(
    input: SendEmailWithBlobInput,
) -> Result<SendEmailOutput, AgentError> {
    let connection = input._connection.as_ref().ok_or_else(|| {
        AgentError::permanent(
            "MAILGUN_MISSING_CONNECTION",
            "MAILGUN capability invoked without a connection — add one in the step configuration",
        )
        .with_attr("integration", "MAILGUN")
    })?;
    let domain = connection.parameters["domain"].as_str().ok_or_else(|| {
        AgentError::permanent(
            "MAILGUN_MISSING_FIELD",
            "MAILGUN connection parameters missing required field: domain",
        )
        .with_attr("integration", "MAILGUN")
        .with_attr("field", "domain")
    })?;
    let blob_id = parse_blob_id(&input.blob)?;
    let from = input
        .from
        .clone()
        .unwrap_or_else(|| format!("noreply@{}", domain));

    let mut extra_fields: Vec<(String, String)> = vec![
        ("from".to_string(), from),
        ("to".to_string(), input.to),
        ("subject".to_string(), input.subject),
    ];
    if let Some(text) = input.text {
        extra_fields.push(("text".to_string(), text));
    }
    if let Some(html) = input.html {
        extra_fields.push(("html".to_string(), html));
    }
    if let Some(cc) = input.cc {
        extra_fields.push(("cc".to_string(), cc));
    }
    if let Some(bcc) = input.bcc {
        extra_fields.push(("bcc".to_string(), bcc));
    }
    if let Some(reply_to) = input.reply_to {
        extra_fields.push(("h:Reply-To".to_string(), reply_to));
    }
    for tag in input
        .tags
        .as_deref()
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        extra_fields.push(("o:tag".to_string(), tag.to_string()));
    }

    let req = runtara_workflow_api::BlobToHttpRequest {
        destination: runtara_workflow_api::OutboundDestination::Connection(
            runtara_workflow_api::ConnectionTarget {
                connection_id: connection.connection_id.clone(),
                url: format!("/v3/{domain}/messages"),
                endpoint: None,
                ai_provider: None,
                aws_service: None,
            },
        ),
        method: "POST".to_string(),
        headers: Vec::new(),
        body_mode: runtara_workflow_api::BlobUploadBodyMode::Multipart {
            field_name: "attachment".to_string(),
            filename: input.filename,
            extra_fields,
        },
        timeout_ms: Some(120_000),
        max_response_bytes: None,
    };

    #[cfg(target_arch = "wasm32")]
    {
        let resp = runtara_workflow_sdk::blob_to_http(&blob_id, &req)
            .await
            .map_err(|e| {
                AgentError::transient("MAILGUN_BLOB_SEND_FAILED", e.to_string())
                    .with_attr("integration", "MAILGUN")
            })?;
        let status = resp.status;
        let body_text = resp.body_text.unwrap_or_default();
        if !(200..300).contains(&status) {
            let err = if status == 429 || (500..600).contains(&status) {
                AgentError::transient(
                    "MAILGUN_UPSTREAM_ERROR",
                    format!("Mailgun HTTP {status}: {}", truncate(&body_text, 512)),
                )
            } else if status == 401 || status == 403 {
                AgentError::permanent(
                    "MAILGUN_UNAUTHORIZED",
                    format!("Mailgun HTTP {status}: {}", truncate(&body_text, 512)),
                )
            } else {
                AgentError::permanent(
                    "MAILGUN_REQUEST_FAILED",
                    format!("Mailgun HTTP {status}: {}", truncate(&body_text, 512)),
                )
            };
            return Err(err.with_attr("integration", "MAILGUN"));
        }
        let resp_json: Value = serde_json::from_str(&body_text).map_err(|e| {
            AgentError::permanent(
                "MAILGUN_RESPONSE_PARSE_ERROR",
                format!("failed to parse Mailgun response: {e}"),
            )
            .with_attr("integration", "MAILGUN")
        })?;
        Ok(SendEmailOutput {
            id: resp_json["id"].as_str().unwrap_or("").to_string(),
            message: resp_json["message"]
                .as_str()
                .unwrap_or("Queued")
                .to_string(),
        })
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (blob_id, req);
        Err(AgentError::permanent(
            "HOST_REQUIRED",
            "send-email-with-blob requires a component host",
        ))
    }
}

// ============================================================================
// Helpers
// ============================================================================

/// Percent-encode a string for use in application/x-www-form-urlencoded bodies.
/// Space → `+`, everything else that isn't unreserved → `%XX`.
fn url_encode_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' | '~' => out.push(c),
            ' ' => out.push('+'),
            _ => {
                for byte in c.to_string().as_bytes() {
                    out.push_str(&format!("%{byte:02X}"));
                }
            }
        }
    }
    out
}

fn url_encode_form(parts: &[(&str, String)]) -> String {
    parts
        .iter()
        .map(|(k, v)| format!("{}={}", url_encode_value(k), url_encode_value(v)))
        .collect::<Vec<_>>()
        .join("&")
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
        &__CAPABILITY_META_SEND_EMAIL,
        &__CAPABILITY_META_SEND_EMAIL_WITH_BLOB,
        &__CAPABILITY_META_GET_MESSAGE,
        &__CAPABILITY_META_DOWNLOAD_ATTACHMENT,
        &__CAPABILITY_META_DOWNLOAD_ATTACHMENT_TO_BLOB,
    ];
    let input_types: HashMap<&'static str, &'static InputTypeMeta> = [
        (
            "SendEmailInput",
            &__INPUT_META_SendEmailInput as &InputTypeMeta,
        ),
        (
            "SendEmailWithBlobInput",
            &__INPUT_META_SendEmailWithBlobInput,
        ),
        ("GetMessageInput", &__INPUT_META_GetMessageInput),
        (
            "DownloadAttachmentInput",
            &__INPUT_META_DownloadAttachmentInput,
        ),
        (
            "DownloadAttachmentToBlobInput",
            &__INPUT_META_DownloadAttachmentToBlobInput,
        ),
    ]
    .into_iter()
    .collect();
    let output_types: HashMap<&'static str, &'static OutputTypeMeta> = [
        (
            "SendEmailOutput",
            &__OUTPUT_META_SendEmailOutput as &OutputTypeMeta,
        ),
        ("GetMessageOutput", &__OUTPUT_META_GetMessageOutput),
        (
            "DownloadAttachmentOutput",
            &__OUTPUT_META_DownloadAttachmentOutput,
        ),
        (
            "DownloadAttachmentToBlobOutput",
            &__OUTPUT_META_DownloadAttachmentToBlobOutput,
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
        id: "mailgun".into(),
        name: "Mailgun".into(),
        description: "Mailgun email service for sending transactional and marketing emails.".into(),
        has_side_effects: true,
        supports_connections: true,
        integration_ids: vec!["mailgun".to_string()],
        capabilities,
    }
}

// ============================================================================
// Wasm component plumbing
// ============================================================================

runtara_agent_macro::agent_component!(
    agent = "mailgun",
    capabilities = [
        send_email,
        send_email_with_blob,
        downloads::get_message,
        downloads::download_attachment,
        downloads::download_attachment_to_blob,
    ],
);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn agent_info_registers_blob_capabilities() {
        let info = agent_info();
        let ids: Vec<&str> = info.capabilities.iter().map(|c| c.id.as_str()).collect();
        assert!(ids.contains(&"download-attachment-to-blob"));
        assert!(ids.contains(&"send-email-with-blob"));
    }

    #[test]
    fn parse_blob_id_accepts_canonical_handle_and_rejects_invalid() {
        let valid = json!({
            "$runtaraBlob": "blob_0123456789abcdef0123456789abcdef",
            "contentType": "application/pdf",
            "sizeBytes": 42
        });
        assert_eq!(
            parse_blob_id(&valid).unwrap(),
            "blob_0123456789abcdef0123456789abcdef"
        );
        assert!(parse_blob_id(&json!({"$runtaraBlob": "bad"})).is_err());
        assert!(parse_blob_id(&json!({})).is_err());
    }
}

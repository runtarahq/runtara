//! Slack Bot agent — WebAssembly component.
//!
//! Capability metadata travels through `#[capability_input]` / `#[capability]` /
//! `#[capability_output]` annotations on the same Rust types and functions that
//! the wasm cdylib's `invoke` dispatcher calls into. The workspace binary
//! `runtara-agent-bundle-emit` reads these macro-emitted `&'static` statics on
//! the host architecture and writes `runtara_agent_slack.meta.json` next to
//! the `.wasm` — the JSON is a build artifact, never hand-edited.
//!
//! Routing model: `runtara-http` invokes the typed outbound host service.
//! The explicit connection ID selects host-side credentials, signing, and
//! destination resolution. Ordinary component instances never receive secrets.
//!
//! The `upload-file` capability follows Slack's V2 upload flow:
//!   1. `files.getUploadURLExternal` — obtain a presigned upload URL (via proxy + auth).
//!   2. POST raw bytes to the presigned URL — no connection header; URL is pre-signed.
//!   3. `files.completeUploadExternal` — finalize and share to channel (via proxy + auth).
#![allow(clippy::result_large_err)]

mod downloads;
pub use downloads::*;

pub use runtara_agent_kit::{AgentError, RawConnection};
use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

// ============================================================================
// Constants
// ============================================================================

const SLACK_API_BASE: &str = "https://slack.com/api";
const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const UPLOAD_TIMEOUT_MS: u64 = 120_000;

// ============================================================================
// Shared Slack API helper
// ============================================================================

/// POST a JSON body to `https://slack.com/api/{slack_method}` through the
/// proxy (which injects the Bot token for the connection). Handles Slack's
/// "200 OK with ok:false" error pattern and maps well-known error codes to
/// structured `AgentError` values.
async fn slack_api_call(
    slack_method: &str,
    connection: &RawConnection,
    body: &Value,
) -> Result<Value, AgentError> {
    let url = format!("{}/{}", SLACK_API_BASE, slack_method);
    let body_bytes = serde_json::to_vec(body).map_err(|e| {
        AgentError::permanent(
            "SLACK_SERIALIZATION_ERROR",
            format!("Failed to serialize request body: {e}"),
        )
        .with_attr("integration", "SLACK")
    })?;

    let client = runtara_http::HttpClient::with_timeout(Duration::from_millis(DEFAULT_TIMEOUT_MS));
    let response = client
        .request("POST", &url)
        .header("Content-Type", "application/json; charset=utf-8")
        .connection_id(&connection.connection_id)
        .body_bytes(&body_bytes)
        .call_agent_async()
        .await
        .map_err(|e| {
            AgentError::transient(
                "SLACK_NETWORK_ERROR",
                format!("Network error calling Slack {slack_method}: {e}"),
            )
            .with_attr("integration", "SLACK")
            .with_attr("method", slack_method)
        })?;

    let status = response.status;

    // Try parsing the response body as JSON regardless of status; Slack returns
    // JSON for both success and error responses on the Web API.
    let parse_result: Result<Value, _> = serde_json::from_slice(&response.body);

    // Non-2xx HTTP errors
    if !(200..300).contains(&status) {
        let body_str = match &parse_result {
            Ok(v) => serde_json::to_string(v).unwrap_or_default(),
            Err(_) => String::from_utf8_lossy(&response.body).to_string(),
        };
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

        let mut err = if status == 429 {
            AgentError::transient(
                "SLACK_RATE_LIMITED",
                format!("HTTP {status}: {}", truncate(&body_str, 512)),
            )
        } else if (500..600).contains(&status) {
            AgentError::transient(
                "SLACK_SERVER_ERROR",
                format!("HTTP {status}: {}", truncate(&body_str, 512)),
            )
        } else {
            AgentError::permanent(
                format!("SLACK_HTTP_{status}"),
                format!("HTTP {status}: {}", truncate(&body_str, 512)),
            )
        };
        err = err
            .with_attr("integration", "SLACK")
            .with_attr("method", slack_method)
            .with_attr("status_code", status.to_string())
            .with_attr("body", truncate(&body_str, 512));
        if let Some(ms) = retry_after_ms {
            err = err.with_retry_after_ms(ms);
        }
        return Err(err);
    }

    let response_json = parse_result.map_err(|e| {
        let body_str = String::from_utf8_lossy(&response.body).to_string();
        AgentError::permanent(
            "SLACK_RESPONSE_PARSE_ERROR",
            format!("Failed to parse Slack response: {e}"),
        )
        .with_attr("integration", "SLACK")
        .with_attr("method", slack_method)
        .with_attr("body", truncate(&body_str, 512))
    })?;

    // Slack API errors — "200 OK" with ok: false
    if response_json["ok"].as_bool() != Some(true) {
        let slack_code = response_json["error"]
            .as_str()
            .unwrap_or("unknown_error")
            .to_string();
        let msg = format!("Slack API error ({slack_method}): {slack_code}");

        // (code, retryable) — `retryable` decides whether the error envelope is
        // built via `transient()` (warning severity, category=transient) or
        // `permanent()` (error severity, category=permanent), preserving the
        // legacy host classifier's per-Slack-error mapping.
        let (code, retryable) = match slack_code.as_str() {
            "ratelimited" => ("SLACK_RATE_LIMITED", true),
            "channel_not_found" => ("SLACK_CHANNEL_NOT_FOUND", false),
            "not_in_channel" => ("SLACK_NOT_IN_CHANNEL", false),
            "is_archived" => ("SLACK_CHANNEL_ARCHIVED", false),
            "already_reacted" => ("SLACK_ALREADY_REACTED", false),
            "invalid_name" => ("SLACK_INVALID_REACTION", false),
            "bad_timestamp" | "message_not_found" => ("SLACK_MESSAGE_NOT_FOUND", false),
            "missing_scope" | "no_permission" => ("SLACK_PERMISSION_ERROR", false),
            "invalid_auth" | "account_inactive" | "token_revoked" => ("SLACK_AUTH_ERROR", false),
            _ => ("SLACK_API_ERROR", false),
        };

        let err = if retryable {
            AgentError::transient(code, msg)
        } else {
            AgentError::permanent(code, msg)
        };

        return Err(err
            .with_attr("integration", "SLACK")
            .with_attr("method", slack_method)
            .with_attr("error", slack_code)
            .with_attr_value("response", response_json));
    }

    Ok(response_json)
}

// ============================================================================
// Send Message
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Send Message Input")]
pub struct SendMessageInput {
    /// Connection data injected by the wasm Guest::invoke wrapper before
    /// dispatching to the capability executor. `#[field(skip)]` keeps this
    /// out of the capability metadata (the UI/runtime fills it from the
    /// configured connection, not from user input).
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Channel",
        description = "Slack channel ID (e.g. C01234ABCDE) or user ID for direct messages",
        example = "C01234ABCDE"
    )]
    pub channel: String,

    #[field(
        display_name = "Text",
        description = "Message text (supports Slack mrkdwn formatting). Used as fallback when blocks are provided.",
        example = "Hello, world!"
    )]
    pub text: String,

    #[field(
        display_name = "Blocks",
        description = "Block Kit blocks as JSON array for rich message formatting. When provided, text becomes the fallback for notifications."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocks: Option<Value>,

    #[field(
        display_name = "Thread Timestamp",
        description = "Timestamp of the parent message to reply in a thread (e.g. 1234567890.123456)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ts: Option<String>,

    #[field(
        display_name = "Unfurl Links",
        description = "Whether to enable link unfurling (default: true)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unfurl_links: Option<bool>,

    #[field(
        display_name = "Unfurl Media",
        description = "Whether to enable media unfurling (default: true)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unfurl_media: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Send Message Output")]
pub struct SendMessageOutput {
    #[field(
        display_name = "OK",
        description = "Whether the API call was successful"
    )]
    pub ok: bool,

    #[field(
        display_name = "Channel",
        description = "Channel ID where the message was posted"
    )]
    pub channel: String,

    #[field(
        display_name = "Timestamp",
        description = "Message timestamp (unique message identifier within the channel)"
    )]
    pub ts: String,
}

#[capability(
    module = "slack",
    display_name = "Send Message",
    summary = "Send a message to a Slack channel or user.",
    description = "Send a message to a Slack channel or user. Supports plain text with mrkdwn formatting and Block Kit for rich layouts."
)]
pub async fn send_message(input: SendMessageInput) -> Result<SendMessageOutput, AgentError> {
    let connection = input._connection.as_ref().ok_or_else(|| {
        AgentError::permanent(
            "SLACK_MISSING_CONNECTION",
            "SLACK capability invoked without a connection — add one in the step configuration",
        )
        .with_attr("integration", "SLACK")
    })?;

    let mut body = json!({
        "channel": input.channel,
        "text": input.text,
    });

    if let Some(blocks) = &input.blocks {
        body["blocks"] = blocks.clone();
    }
    if let Some(thread_ts) = &input.thread_ts {
        body["thread_ts"] = json!(thread_ts);
    }
    if let Some(unfurl_links) = input.unfurl_links {
        body["unfurl_links"] = json!(unfurl_links);
    }
    if let Some(unfurl_media) = input.unfurl_media {
        body["unfurl_media"] = json!(unfurl_media);
    }

    let resp = slack_api_call("chat.postMessage", connection, &body).await?;

    Ok(SendMessageOutput {
        ok: true,
        channel: resp["channel"].as_str().unwrap_or("").to_string(),
        ts: resp["ts"].as_str().unwrap_or("").to_string(),
    })
}

// ============================================================================
// Add Reaction
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Add Reaction Input")]
pub struct AddReactionInput {
    /// Connection data injected by the wasm Guest::invoke wrapper before
    /// dispatching to the capability executor.
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Channel",
        description = "Slack channel ID containing the message",
        example = "C01234ABCDE"
    )]
    pub channel: String,

    #[field(
        display_name = "Message Timestamp",
        description = "Timestamp of the message to react to (e.g. 1234567890.123456)",
        example = "1234567890.123456"
    )]
    pub timestamp: String,

    #[field(
        display_name = "Reaction",
        description = "Emoji name without surrounding colons (e.g. thumbsup)",
        example = "thumbsup"
    )]
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Add Reaction Output")]
pub struct AddReactionOutput {
    #[field(
        display_name = "OK",
        description = "Whether the reaction was added successfully"
    )]
    pub ok: bool,

    #[field(
        display_name = "Channel",
        description = "Channel containing the reacted message"
    )]
    pub channel: String,

    #[field(
        display_name = "Message Timestamp",
        description = "Timestamp of the reacted message"
    )]
    pub timestamp: String,

    #[field(display_name = "Reaction", description = "Emoji reaction name")]
    pub name: String,
}

#[capability(
    module = "slack",
    display_name = "Add Reaction",
    description = "Add an emoji reaction to a Slack message. Requires the reactions:write scope.",
    side_effects = true,
    idempotent = false,
    rate_limited = true
)]
pub async fn add_reaction(input: AddReactionInput) -> Result<AddReactionOutput, AgentError> {
    let connection = input._connection.as_ref().ok_or_else(|| {
        AgentError::permanent(
            "SLACK_MISSING_CONNECTION",
            "SLACK capability invoked without a connection — add one in the step configuration",
        )
        .with_attr("integration", "SLACK")
    })?;

    slack_api_call(
        "reactions.add",
        connection,
        &json!({
            "channel": input.channel,
            "timestamp": input.timestamp,
            "name": input.name,
        }),
    )
    .await?;

    Ok(AddReactionOutput {
        ok: true,
        channel: input.channel,
        timestamp: input.timestamp,
        name: input.name,
    })
}

// ============================================================================
// Upload File
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Upload File Input")]
pub struct UploadFileInput {
    /// Connection data injected by the wasm Guest::invoke wrapper before
    /// dispatching to the capability executor. `#[field(skip)]` keeps this
    /// out of the capability metadata (the UI/runtime fills it from the
    /// configured connection, not from user input).
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Channel",
        description = "Slack channel ID to share the file in",
        example = "C01234ABCDE"
    )]
    pub channel: String,

    #[field(
        display_name = "Content",
        description = "Base64-encoded file content",
        example = "SGVsbG8gV29ybGQ="
    )]
    pub content: String,

    #[field(
        display_name = "Filename",
        description = "Filename with extension (e.g. report.pdf, data.csv)",
        example = "report.pdf"
    )]
    pub filename: String,

    #[field(
        display_name = "Title",
        description = "Display title for the file in Slack (defaults to filename)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,

    #[field(
        display_name = "Initial Comment",
        description = "Message text to post alongside the file"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_comment: Option<String>,

    #[field(
        display_name = "Thread Timestamp",
        description = "Timestamp of the parent message to upload the file in a thread"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ts: Option<String>,

    #[field(
        display_name = "Content Type",
        description = "MIME type of the file (e.g. application/pdf, text/csv). Auto-detected by Slack if omitted."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Upload File Output")]
pub struct UploadFileOutput {
    #[field(display_name = "OK", description = "Whether the upload was successful")]
    pub ok: bool,

    #[field(display_name = "File ID", description = "Slack file ID")]
    pub file_id: String,

    #[field(
        display_name = "Title",
        description = "File title as displayed in Slack"
    )]
    pub title: String,
}

#[capability(
    module = "slack",
    display_name = "Upload File",
    summary = "Upload a file to a Slack channel.",
    description = "Upload a file to a Slack channel. Accepts base64-encoded content. Uses the Slack V2 upload API (files.getUploadURLExternal → raw POST → files.completeUploadExternal)."
)]
pub async fn upload_file(input: UploadFileInput) -> Result<UploadFileOutput, AgentError> {
    use base64::Engine as _;

    let connection = input._connection.as_ref().ok_or_else(|| {
        AgentError::permanent(
            "SLACK_MISSING_CONNECTION",
            "SLACK capability invoked without a connection — add one in the step configuration",
        )
        .with_attr("integration", "SLACK")
    })?;

    // Decode base64 file content
    let file_bytes = base64::engine::general_purpose::STANDARD
        .decode(&input.content)
        .map_err(|e| {
            AgentError::permanent(
                "SLACK_INVALID_CONTENT",
                format!("Invalid base64 file content: {e}"),
            )
            .with_attr("integration", "SLACK")
        })?;

    let file_length = file_bytes.len();

    // Step 1: Get a presigned upload URL from Slack
    let mut get_url_body = json!({
        "filename": input.filename,
        "length": file_length,
    });
    if let Some(ref snippet_type) = input.content_type {
        get_url_body["snippet_type"] = json!(snippet_type);
    }

    let url_resp = slack_api_call("files.getUploadURLExternal", connection, &get_url_body).await?;

    let upload_url = url_resp["upload_url"].as_str().ok_or_else(|| {
        AgentError::permanent(
            "SLACK_MISSING_UPLOAD_URL",
            "Slack did not return an upload_url",
        )
        .with_attr("integration", "SLACK")
        .with_attr_value("response", url_resp.clone())
    })?;

    let file_id = url_resp["file_id"].as_str().ok_or_else(|| {
        AgentError::permanent("SLACK_MISSING_FILE_ID", "Slack did not return a file_id")
            .with_attr("integration", "SLACK")
            .with_attr_value("response", url_resp.clone())
    })?;

    // Step 2: Upload raw bytes to the presigned URL — no connection header,
    // no auth injection; the URL is already authenticated by Slack.
    let content_type = input
        .content_type
        .as_deref()
        .unwrap_or("application/octet-stream");

    let upload_client =
        runtara_http::HttpClient::with_timeout(Duration::from_millis(UPLOAD_TIMEOUT_MS));
    let upload_response = upload_client
        .request("POST", upload_url)
        .header("Content-Type", content_type)
        .body_bytes(&file_bytes)
        .call_agent_async()
        .await
        .map_err(|e| {
            AgentError::transient(
                "SLACK_UPLOAD_NETWORK_ERROR",
                format!("Network error uploading file bytes: {e}"),
            )
            .with_attr("integration", "SLACK")
        })?;

    let upload_status = upload_response.status;
    if !(200..300).contains(&upload_status) {
        let body_str = String::from_utf8_lossy(&upload_response.body).to_string();
        let retry_after_ms = upload_response
            .headers
            .get("retry-after-ms")
            .and_then(|v| v.parse::<u64>().ok())
            .or_else(|| {
                upload_response
                    .headers
                    .get("retry-after")
                    .and_then(|v| v.parse::<u64>().ok())
                    .map(|s| s * 1000)
            });

        let mut err = if upload_status == 429 {
            AgentError::transient(
                "SLACK_UPLOAD_RATE_LIMITED",
                format!("HTTP {upload_status}: {}", truncate(&body_str, 512)),
            )
        } else if (500..600).contains(&upload_status) {
            AgentError::transient(
                "SLACK_UPLOAD_SERVER_ERROR",
                format!("HTTP {upload_status}: {}", truncate(&body_str, 512)),
            )
        } else {
            AgentError::permanent(
                format!("SLACK_UPLOAD_HTTP_{upload_status}"),
                format!("HTTP {upload_status}: {}", truncate(&body_str, 512)),
            )
        };
        err = err
            .with_attr("integration", "SLACK")
            .with_attr("status_code", upload_status.to_string())
            .with_attr("body", truncate(&body_str, 512));
        if let Some(ms) = retry_after_ms {
            err = err.with_retry_after_ms(ms);
        }
        return Err(err);
    }

    // Step 3: Complete the upload and share to channel
    let title = input
        .title
        .clone()
        .unwrap_or_else(|| input.filename.clone());

    let mut complete_body = json!({
        "files": [{"id": file_id, "title": title}],
        "channel_id": input.channel,
    });
    if let Some(ref comment) = input.initial_comment {
        complete_body["initial_comment"] = json!(comment);
    }
    if let Some(ref thread_ts) = input.thread_ts {
        complete_body["thread_ts"] = json!(thread_ts);
    }

    let complete_resp =
        slack_api_call("files.completeUploadExternal", connection, &complete_body).await?;

    // Extract file info from the completed upload response
    let files = complete_resp["files"].as_array();
    let returned_id = files
        .and_then(|f| f.first())
        .and_then(|f| f["id"].as_str())
        .unwrap_or(file_id)
        .to_string();
    let returned_title = files
        .and_then(|f| f.first())
        .and_then(|f| f["title"].as_str())
        .unwrap_or(&title)
        .to_string();

    Ok(UploadFileOutput {
        ok: true,
        file_id: returned_id,
        title: returned_title,
    })
}

// ============================================================================
// Upload File From BlobRef
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Upload File From Blob Input")]
pub struct UploadFileFromBlobInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Channel",
        description = "Channel ID (e.g. C0123456789) to share the file in",
        example = "C0123456789"
    )]
    pub channel: String,

    #[field(
        display_name = "Blob",
        description = "Canonical BlobRef object ({ \"$runtaraBlob\": \"blob_...\" }) or blob ID string"
    )]
    pub blob: Value,

    #[field(
        display_name = "Filename",
        description = "Optional filename override (defaults to the blob's filename)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,

    #[field(
        display_name = "Title",
        description = "Display title for the file in Slack (defaults to filename)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,

    #[field(
        display_name = "Initial Comment",
        description = "Optional message posted alongside the file"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_comment: Option<String>,

    #[field(
        display_name = "Content Type",
        description = "Optional MIME type override (defaults to the blob's contentType)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,

    #[field(
        display_name = "Thread Timestamp",
        description = "Thread timestamp to upload the file as a threaded reply"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ts: Option<String>,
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
    id = "upload-file-from-blob",
    summary = "Upload a saved file to a Slack channel.",
    module = "slack",
    display_name = "Upload File From BlobRef",
    description = "Upload a stored BlobRef to a Slack channel using Slack V2 upload API, streaming file bytes directly from Runtara BlobStore on the host without loading bytes into WASM memory.",
    side_effects = true,
    rate_limited = true
)]
pub async fn upload_file_from_blob(
    input: UploadFileFromBlobInput,
) -> Result<UploadFileOutput, AgentError> {
    let connection = input._connection.as_ref().ok_or_else(|| {
        AgentError::permanent(
            "SLACK_MISSING_CONNECTION",
            "SLACK capability invoked without a connection — add one in the step configuration",
        )
        .with_attr("integration", "SLACK")
    })?;
    let blob_id = parse_blob_id(&input.blob)?;

    #[cfg(target_arch = "wasm32")]
    {
        let meta = runtara_workflow_sdk::blob_meta(&blob_id)
            .await
            .map_err(|e| {
                AgentError::transient("SLACK_BLOB_META_FAILED", e.to_string())
                    .with_attr("integration", "SLACK")
            })?;
        let filename = input
            .filename
            .clone()
            .or(meta.filename)
            .unwrap_or_else(|| format!("{blob_id}.bin"));
        let content_type = input.content_type.clone().unwrap_or(meta.content_type);

        // Step 1: Request presigned upload URL from Slack using exact byte length from blob_meta.
        let get_url_body = json!({
            "filename": filename,
            "length": meta.size_bytes,
        });
        let url_resp =
            slack_api_call("files.getUploadURLExternal", connection, &get_url_body).await?;
        let upload_url = url_resp["upload_url"].as_str().ok_or_else(|| {
            AgentError::permanent(
                "SLACK_MISSING_UPLOAD_URL",
                "Slack did not return an upload_url",
            )
            .with_attr("integration", "SLACK")
        })?;
        let file_id = url_resp["file_id"].as_str().ok_or_else(|| {
            AgentError::permanent("SLACK_MISSING_FILE_ID", "Slack did not return a file_id")
                .with_attr("integration", "SLACK")
        })?;

        // Step 2: Stream blob bytes directly from host BlobStore to Slack's presigned URL.
        let req = runtara_workflow_api::BlobToHttpRequest {
            destination: runtara_workflow_api::OutboundDestination::Public(upload_url.to_owned()),
            method: "POST".to_string(),
            headers: vec![("Content-Type".to_string(), content_type)],
            body_mode: runtara_workflow_api::BlobUploadBodyMode::Raw,
            timeout_ms: Some(UPLOAD_TIMEOUT_MS),
            max_response_bytes: None,
        };
        let upload_resp = runtara_workflow_sdk::blob_to_http(&blob_id, &req)
            .await
            .map_err(|e| {
                AgentError::transient("SLACK_BLOB_UPLOAD_FAILED", e.to_string())
                    .with_attr("integration", "SLACK")
            })?;
        if !(200..300).contains(&upload_resp.status) {
            let body_str = upload_resp.body_text.unwrap_or_default();
            let err = if upload_resp.status == 429 || (500..600).contains(&upload_resp.status) {
                AgentError::transient(
                    "SLACK_UPLOAD_SERVER_ERROR",
                    format!("HTTP {}: {}", upload_resp.status, truncate(&body_str, 512)),
                )
            } else {
                AgentError::permanent(
                    format!("SLACK_UPLOAD_HTTP_{}", upload_resp.status),
                    format!("HTTP {}: {}", upload_resp.status, truncate(&body_str, 512)),
                )
            };
            return Err(err.with_attr("integration", "SLACK"));
        }

        // Step 3: Complete the upload and share to channel.
        let title = input.title.clone().unwrap_or_else(|| filename.clone());
        let mut complete_body = json!({
            "files": [{"id": file_id, "title": title}],
            "channel_id": input.channel,
        });
        if let Some(ref comment) = input.initial_comment {
            complete_body["initial_comment"] = json!(comment);
        }
        if let Some(ref thread_ts) = input.thread_ts {
            complete_body["thread_ts"] = json!(thread_ts);
        }
        let complete_resp =
            slack_api_call("files.completeUploadExternal", connection, &complete_body).await?;
        let files = complete_resp["files"].as_array();
        let returned_id = files
            .and_then(|f| f.first())
            .and_then(|f| f["id"].as_str())
            .unwrap_or(file_id)
            .to_string();
        let returned_title = files
            .and_then(|f| f.first())
            .and_then(|f| f["title"].as_str())
            .unwrap_or(&title)
            .to_string();

        Ok(UploadFileOutput {
            ok: true,
            file_id: returned_id,
            title: returned_title,
        })
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (connection, blob_id);
        Err(AgentError::permanent(
            "HOST_REQUIRED",
            "upload-file-from-blob requires a component host",
        ))
    }
}

// ============================================================================
// Helpers
// ============================================================================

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
        &__CAPABILITY_META_SEND_MESSAGE,
        &__CAPABILITY_META_ADD_REACTION,
        &__CAPABILITY_META_UPLOAD_FILE,
        &__CAPABILITY_META_UPLOAD_FILE_FROM_BLOB,
        &__CAPABILITY_META_GET_FILE_INFO,
        &__CAPABILITY_META_DOWNLOAD_FILE,
        &__CAPABILITY_META_DOWNLOAD_FILE_TO_BLOB,
    ];
    let input_types: HashMap<&'static str, &'static InputTypeMeta> = [
        (
            "SendMessageInput",
            &__INPUT_META_SendMessageInput as &InputTypeMeta,
        ),
        ("AddReactionInput", &__INPUT_META_AddReactionInput),
        ("UploadFileInput", &__INPUT_META_UploadFileInput),
        (
            "UploadFileFromBlobInput",
            &__INPUT_META_UploadFileFromBlobInput,
        ),
        ("GetFileInfoInput", &__INPUT_META_GetFileInfoInput),
        ("DownloadFileInput", &__INPUT_META_DownloadFileInput),
        (
            "DownloadFileToBlobInput",
            &__INPUT_META_DownloadFileToBlobInput,
        ),
    ]
    .into_iter()
    .collect();
    let output_types: HashMap<&'static str, &'static OutputTypeMeta> = [
        (
            "SendMessageOutput",
            &__OUTPUT_META_SendMessageOutput as &OutputTypeMeta,
        ),
        ("AddReactionOutput", &__OUTPUT_META_AddReactionOutput),
        ("UploadFileOutput", &__OUTPUT_META_UploadFileOutput),
        ("GetFileInfoOutput", &__OUTPUT_META_GetFileInfoOutput),
        ("DownloadFileOutput", &__OUTPUT_META_DownloadFileOutput),
        (
            "DownloadFileToBlobOutput",
            &__OUTPUT_META_DownloadFileToBlobOutput,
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
        id: "slack".into(),
        name: "Slack".into(),
        description: "Slack messaging for sending messages, files, and reactions".into(),
        has_side_effects: true,
        supports_connections: true,
        integration_ids: vec!["slack_bot".to_string()],
        capabilities,
    }
}

// ============================================================================
// Wasm component plumbing
// ============================================================================

runtara_agent_macro::agent_component!(
    agent = "slack",
    capabilities = [
        send_message,
        add_reaction,
        upload_file,
        upload_file_from_blob,
        downloads::get_file_info,
        downloads::download_file,
        downloads::download_file_to_blob,
    ],
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_info_exposes_add_reaction() {
        let info = agent_info();
        let capability = info
            .capabilities
            .iter()
            .find(|capability| capability.id == "add-reaction")
            .expect("add-reaction capability should be registered");

        assert_eq!(info.capabilities.len(), 7);
        assert!(
            info.capabilities
                .iter()
                .any(|c| c.id == "download-file-to-blob")
        );
        assert!(
            info.capabilities
                .iter()
                .any(|c| c.id == "upload-file-from-blob")
        );
        assert_eq!(
            capability
                .inputs
                .iter()
                .map(|field| field.name.as_str())
                .collect::<Vec<_>>(),
            vec!["channel", "timestamp", "name"]
        );
        assert!(capability.has_side_effects);
    }

    #[tokio::test]
    async fn add_reaction_requires_connection() {
        let error = add_reaction(AddReactionInput {
            _connection: None,
            channel: "C123".into(),
            timestamp: "1712345678.000100".into(),
            name: "thumbsup".into(),
        })
        .await
        .expect_err("connection is required");

        assert_eq!(error.code, "SLACK_MISSING_CONNECTION");
    }
}

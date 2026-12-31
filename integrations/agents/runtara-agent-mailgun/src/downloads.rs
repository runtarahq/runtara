use super::*;
use base64::Engine as _;

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Get Message Input")]
pub struct GetMessageInput {
    #[field(skip)]
    #[serde(default)]
    pub _connection: Option<RawConnection>,
    #[field(
        display_name = "Message URL",
        description = "Mailgun message-url or storage.url from the incoming event"
    )]
    pub url: String,
    #[field(
        display_name = "Maximum Bytes",
        description = "Maximum response size, from 1 to 5242880 bytes (default 5 MiB)"
    )]
    #[serde(default)]
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Get Message Output")]
pub struct GetMessageOutput {
    #[field(
        display_name = "Message",
        description = "Complete Mailgun stored-message JSON, including text and HTML bodies"
    )]
    pub message: Value,
    #[field(
        display_name = "Attachments",
        description = "Attachment metadata and URLs; content is only fetched by Download Attachment"
    )]
    pub attachments: Vec<Value>,
}

#[capability(
    module = "mailgun",
    display_name = "Get Message",
    summary = "Get an email Mailgun has stored for you.",
    description = "Retrieve a stored Mailgun email. Returns email fields and attachment references without downloading attachments.",
    side_effects = false,
    rate_limited = true
)]
pub async fn get_message(input: GetMessageInput) -> Result<GetMessageOutput, AgentError> {
    let response = fetch(
        input._connection.as_ref(),
        &input.url,
        "application/json",
        input.max_bytes,
    )
    .await?;
    parse_message(&response.body)
}

fn parse_message(body: &[u8]) -> Result<GetMessageOutput, AgentError> {
    let message: Value = serde_json::from_slice(body).map_err(|_| invalid_message())?;
    if !message.is_object() {
        return Err(invalid_message());
    }
    let attachments = match message.get("attachments") {
        Some(Value::Array(values)) => values.clone(),
        Some(Value::String(value)) => {
            serde_json::from_str::<Vec<Value>>(value).map_err(|_| invalid_message())?
        }
        None | Some(Value::Null) => vec![],
        _ => return Err(invalid_message()),
    };
    Ok(GetMessageOutput {
        message,
        attachments,
    })
}

fn invalid_message() -> AgentError {
    AgentError::permanent(
        "MAILGUN_INVALID_MESSAGE",
        "Mailgun returned an invalid stored-message JSON response",
    )
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Download Attachment Input")]
pub struct DownloadAttachmentInput {
    #[field(skip)]
    #[serde(default)]
    pub _connection: Option<RawConnection>,
    #[field(
        display_name = "Attachment URL",
        description = "Attachment URL from the webhook or Get Message result"
    )]
    pub url: String,
    #[field(
        display_name = "Filename",
        description = "Original filename from attachment metadata"
    )]
    #[serde(default)]
    pub filename: Option<String>,
    #[field(
        display_name = "Maximum Bytes",
        description = "Maximum download size, from 1 to 5242880 bytes (default 5 MiB)"
    )]
    #[serde(default)]
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Download Attachment Output")]
pub struct DownloadAttachmentOutput {
    #[field(
        display_name = "Content",
        description = "Base64-encoded attachment content"
    )]
    pub content: String,
    #[field(display_name = "Filename")]
    pub filename: String,
    #[field(display_name = "Content Type")]
    pub content_type: String,
    #[field(display_name = "Size", description = "Actual size in bytes")]
    pub size: u64,
}

#[capability(
    module = "mailgun",
    display_name = "Download Attachment",
    summary = "Download one Mailgun attachment using the selected connection.",
    description = "Download one Mailgun attachment using the selected connection. Returns base64 content; never stores it automatically.",
    side_effects = false,
    rate_limited = true
)]
pub async fn download_attachment(
    input: DownloadAttachmentInput,
) -> Result<DownloadAttachmentOutput, AgentError> {
    let response = fetch(
        input._connection.as_ref(),
        &input.url,
        "application/octet-stream",
        input.max_bytes,
    )
    .await?;
    Ok(DownloadAttachmentOutput {
        filename: input.filename.unwrap_or_else(|| "attachment".into()),
        content_type: response
            .header("content-type")
            .unwrap_or("application/octet-stream")
            .into(),
        content: base64::engine::general_purpose::STANDARD.encode(&response.body),
        size: response.body.len() as u64,
    })
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Download Attachment to Blob Input")]
pub struct DownloadAttachmentToBlobInput {
    #[field(skip)]
    #[serde(default)]
    pub _connection: Option<RawConnection>,
    #[field(
        display_name = "Attachment URL",
        description = "Attachment URL from the webhook or Get Message result"
    )]
    pub url: String,
    #[field(
        display_name = "Filename",
        description = "Optional original filename from attachment metadata"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[field(
        display_name = "Content Type",
        description = "Optional MIME type override"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[field(
        display_name = "Maximum Bytes",
        description = "Optional maximum download size in bytes"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    #[field(
        display_name = "Idempotency Key",
        description = "Optional idempotency key for retry deduplication"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Download Attachment to Blob Output")]
pub struct DownloadAttachmentToBlobOutput {
    #[field(
        display_name = "Blob",
        description = "Canonical opaque BlobRef JSON object ({ \"$runtaraBlob\", \"filename\", \"contentType\", \"sizeBytes\", \"sha256\" })"
    )]
    pub blob: Value,
    #[field(
        display_name = "Status Code",
        description = "Upstream HTTP status code"
    )]
    pub status_code: u16,
}

#[capability(
    id = "download-attachment-to-blob",
    summary = "Save an email attachment from Mailgun so later steps can use it.",
    module = "mailgun",
    display_name = "Download Attachment to BlobRef",
    description = "Stream a Mailgun attachment directly into Runtara BlobStore on the host without loading file bytes into WASM memory, returning an opaque BlobRef.",
    side_effects = false,
    rate_limited = true
)]
pub async fn download_attachment_to_blob(
    input: DownloadAttachmentToBlobInput,
) -> Result<DownloadAttachmentToBlobOutput, AgentError> {
    let connection = input._connection.as_ref().ok_or_else(|| {
        AgentError::permanent("MAILGUN_MISSING_CONNECTION", "Select a Mailgun connection")
    })?;
    let endpoint = storage_endpoint(&input.url)?;
    let req = runtara_workflow_api::BlobFromHttpRequest {
        destination: runtara_workflow_api::OutboundDestination::Connection(
            runtara_workflow_api::ConnectionTarget {
                connection_id: connection.connection_id.clone(),
                url: input.url,
                endpoint: Some(endpoint.to_string()),
                ai_provider: None,
                aws_service: None,
            },
        ),
        method: "GET".to_string(),
        headers: vec![("Accept".to_string(), "application/octet-stream".to_string())],
        body_base64: None,
        timeout_ms: Some(120_000),
        max_bytes: input.max_bytes,
        filename: input.filename,
        content_type: input.content_type,
        idempotency_key: input.idempotency_key,
    };

    #[cfg(target_arch = "wasm32")]
    {
        let resp = runtara_workflow_sdk::blob_from_http(&req)
            .await
            .map_err(|e| {
                AgentError::transient("MAILGUN_BLOB_DOWNLOAD_FAILED", e.to_string())
                    .with_attr("integration", "MAILGUN")
            })?;
        let blob = serde_json::to_value(&resp.blob)
            .map_err(|e| AgentError::permanent("MAILGUN_BLOB_ENCODE", e.to_string()))?;
        Ok(DownloadAttachmentToBlobOutput {
            blob,
            status_code: resp.status,
        })
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = req;
        Err(AgentError::permanent(
            "HOST_REQUIRED",
            "download-attachment-to-blob requires a component host",
        ))
    }
}

async fn fetch(
    connection: Option<&RawConnection>,
    url: &str,
    accept: &str,
    max_bytes: Option<usize>,
) -> Result<runtara_http::HttpResponse, AgentError> {
    let limit = runtara_http::download::byte_limit(max_bytes).map_err(download_error)?;
    let connection = connection.ok_or_else(|| {
        AgentError::permanent("MAILGUN_MISSING_CONNECTION", "Select a Mailgun connection")
    })?;
    let endpoint = storage_endpoint(url)?;
    runtara_http::download::get(
        &connection.connection_id,
        url,
        Some(endpoint),
        accept,
        limit,
    )
    .await
    .map_err(download_error)
}

fn storage_endpoint(url: &str) -> Result<&'static str, AgentError> {
    let host = url
        .strip_prefix("https://")
        .and_then(|rest| rest.split_once('/'))
        .map(|(host, _)| host);
    match host {
        Some("api.mailgun.net") => Ok("messages-us"),
        Some("api.eu.mailgun.net") => Ok("messages-eu"),
        Some("storage-us-west1.api.mailgun.net") => Ok("storage-us-west1"),
        Some("storage-us-east4.api.mailgun.net") => Ok("storage-us-east4"),
        Some("storage-europe-west1.api.mailgun.net") => Ok("storage-europe-west1"),
        Some("storage.api.mailgun.net") => Ok("storage-us"),
        Some("storage.eu.mailgun.net") => Ok("storage-eu"),
        _ => Err(AgentError::permanent(
            "MAILGUN_INVALID_STORAGE_URL",
            "Expected an approved Mailgun HTTPS storage URL",
        )),
    }
}

fn download_error(error: runtara_http::download::DownloadError) -> AgentError {
    let mut result = if error.transient {
        AgentError::transient(error.code, error.message)
    } else {
        AgentError::permanent(error.code, error.message)
    };
    result.retry_after_ms = error.retry_after_ms;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_preserves_bodies_and_normalizes_attachment_metadata() {
        for attachments in [
            serde_json::json!([{"name": "invoice.pdf", "url": "https://storage-us-west1.api.mailgun.net/attachment"}]),
            serde_json::json!("[{\"name\":\"invoice.pdf\"}]"),
        ] {
            let result = parse_message(&serde_json::to_vec(&serde_json::json!({"body-plain": "hello", "body-html": "<p>hello</p>", "attachments": attachments})).unwrap()).unwrap();
            assert_eq!(result.message["body-html"], "<p>hello</p>");
            assert_eq!(result.attachments[0]["name"], "invoice.pdf");
        }
        assert!(parse_message(b"not JSON").is_err());
        assert!(parse_message(br#"{"attachments":"broken"}"#).is_err());
    }

    #[test]
    fn storage_urls_select_only_declared_hosts() {
        assert_eq!(
            storage_endpoint(
                "https://storage-us-east4.api.mailgun.net/v3/domains/example/messages/key"
            )
            .unwrap(),
            "storage-us-east4"
        );
        for url in [
            "http://api.mailgun.net/a",
            "https://api.mailgun.net.evil.test/a",
            "https://api.mailgun.net@evil.test/a",
            "https://localhost/a",
            "https://api.mailgun.net:444/a",
        ] {
            assert!(storage_endpoint(url).is_err());
        }
    }
}

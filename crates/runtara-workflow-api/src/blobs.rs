// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Host-mediated `BlobRef` operations behind `/v1/blobs/*`.
//!
//! These wire shapes are shared by the host router (`runtara-workflow-api` with
//! feature `server`) and `wasm32-wasip2` agent components (`runtara-workflow-sdk`).
//! Raw file bytes never cross `/v1/blobs/*` into WASM linear memory.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::OutboundDestination;

/// Canonical opaque `BlobRef` JSON handle (mirrors `runtara_dsl::BlobRef`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WireBlobRef {
    #[serde(rename = "$runtaraBlob")]
    pub blob_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    pub content_type: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// Request body for `POST /v1/blobs/from-http`: stream an outbound HTTP response
/// directly into the tenant's `BlobStore` on the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobFromHttpRequest {
    pub destination: OutboundDestination,
    #[serde(default = "default_get")]
    pub method: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

fn default_get() -> String {
    "GET".to_owned()
}

fn default_post() -> String {
    "POST".to_owned()
}

/// Response body for `POST /v1/blobs/from-http`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobFromHttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub blob: WireBlobRef,
}

/// How the host frames the blob bytes when streaming to an outbound HTTP destination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum BlobUploadBodyMode {
    /// Send the raw blob bytes directly as the HTTP request body.
    #[default]
    Raw,
    /// Wrap the blob inside a `multipart/form-data` part with optional extra text fields.
    Multipart {
        field_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filename: Option<String>,
        #[serde(default)]
        extra_fields: Vec<(String, String)>,
    },
}

/// Request body for `POST /v1/blobs/{blob_id}/to-http`: stream a stored blob to
/// an outbound HTTP destination via `seal` without loading it into WASM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobToHttpRequest {
    pub destination: OutboundDestination,
    #[serde(default = "default_post")]
    pub method: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub body_mode: BlobUploadBodyMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_response_bytes: Option<u64>,
}

/// Response body for `POST /v1/blobs/{blob_id}/to-http`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobToHttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_base64: Option<String>,
}

/// Request body for `POST /v1/blobs/from-s3`: stream an S3 object via a tenant's
/// sealed S3 connection directly into the workspace `BlobStore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobFromS3Request {
    pub connection_id: String,
    pub bucket: String,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// Request body for `POST /v1/blobs/{blob_id}/to-s3`: stream a stored blob to a
/// tenant's sealed S3 connection via single PUT or 5 MiB multipart upload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobToS3Request {
    pub connection_id: String,
    pub bucket: String,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
}

/// Response body for `POST /v1/blobs/{blob_id}/to-s3`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobToS3Response {
    pub bucket: String,
    pub key: String,
    pub size_bytes: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
}

/// Document input for host-side AI document hydration (`POST /v1/blobs/ai-document`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobAiDocumentInput {
    pub blob_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
}

/// Request body for `POST /v1/blobs/ai-document`: resolve one or more `BlobRef`s on the
/// host and send a native document completion request to Anthropic/Gemini/OpenAI/Bedrock
/// through `seal` without buffering PDF bytes inside WASM.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobAiDocumentRequest {
    pub connection_id: String,
    pub provider: String,
    pub model: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    pub documents: Vec<BlobAiDocumentInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_schema: Option<Value>,
}

/// Response body for `POST /v1/blobs/ai-document`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobAiDocumentResponse {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured: Option<Value>,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
}

/// Bounded host-side PDF operations (`POST /v1/blobs/pdf`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum BlobPdfOperation {
    /// Inspect page count, PDF version, encryption flag, and byte size.
    Inspect,
    /// Extract embedded text per page (bounded).
    ExtractText {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_page: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end_page: Option<u32>,
    },
    /// Split a multi-page PDF into chunk `BlobRef`s of `pages_per_chunk` pages each.
    SplitPages {
        pages_per_chunk: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_output_blobs: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idempotency_prefix: Option<String>,
    },
}

/// Request body for `POST /v1/blobs/pdf`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobPdfRequest {
    pub blob_id: String,
    #[serde(flatten)]
    pub operation: BlobPdfOperation,
}

/// Response body for `POST /v1/blobs/pdf`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobPdfResponse {
    pub page_count: u32,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_version: Option<String>,
    pub encrypted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pages_text: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chunks: Vec<WireBlobRef>,
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native SFTP host boundary (`SftpHost`) + Option B host-side streaming
//! storage transfer backend (`StorageTransferBackend`) over `seal`.
//!
//! Tenant identity is always supplied by `runtara-component-host` from the
//! run's launch binding, never from guest JSON. Connection credentials stay
//! sealed inside `seal` at all times.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::HttpBody;
use bytes::{Buf, Bytes};
use runtara_component_host::SftpHost;
use runtara_component_host::outbound_http::{
    ConnectionDestination, Destination, OutboundContext, OutboundError, OutboundHttpHost,
    RequestOptions,
};
use runtara_connections::ConnectionsFacade;
use runtara_connections::sealed::policy::{
    SFTP_PASSWORD_FIELD, SFTP_PRIVATE_KEY_FIELD, SshAuthKind, sftp_target,
};
use runtara_connections::sealed::{SealError, SealErrorCode, SshChannel, is_sealed};
use runtara_sftp::{
    BlobTransferBackend, SftpLimits, StorageDownloadStream, StorageTransferBackend,
    StorageUploadSink, StoredBlobInfo, execute_sftp_op, transfer_from_blob, transfer_from_storage,
    transfer_to_blob, transfer_to_storage,
};
use runtara_sftp_contract::{SftpError, SftpErrorCode, SftpRequest, SftpResponse};
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::Semaphore;

/// Maximum concurrent SFTP sessions per tenant in one engine process.
const MAX_CONCURRENT_SFTP_PER_TENANT: usize = 8;
/// Maximum time to wait for a per-tenant SFTP concurrency slot.
const PERMIT_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum number of tenants tracked in the permit table before evicting idle entries.
const MAX_TRACKED_TENANTS: usize = 4096;
/// Minimum S3 multipart upload part size (5 MiB). Objects at or below this size
/// are uploaded in a single PUT; larger objects stream as 5 MiB multipart parts.
const S3_MULTIPART_PART_SIZE: usize = 5 * 1024 * 1024;
/// Per-HTTP-request timeout for S3 part upload / initiation / completion.
const S3_PART_TIMEOUT_MS: u64 = 120_000;

pub struct NativeSftp {
    pub connections: Arc<ConnectionsFacade>,
    pub outbound_http: Arc<dyn OutboundHttpHost>,
    blobs: Option<Arc<crate::api::services::blob_host::NativeBlobService>>,
    permits: Mutex<HashMap<String, Arc<Semaphore>>>,
}

impl NativeSftp {
    pub fn new(
        connections: Arc<ConnectionsFacade>,
        outbound_http: Arc<dyn OutboundHttpHost>,
    ) -> Self {
        Self {
            connections,
            outbound_http,
            blobs: None,
            permits: Mutex::default(),
        }
    }

    pub fn with_blobs(
        mut self,
        blobs: Arc<crate::api::services::blob_host::NativeBlobService>,
    ) -> Self {
        self.blobs = Some(blobs);
        self
    }

    fn tenant_semaphore(&self, tenant: &str) -> Arc<Semaphore> {
        let mut map = self
            .permits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if map.len() >= MAX_TRACKED_TENANTS && !map.contains_key(tenant) {
            map.retain(|_, sem| sem.available_permits() < MAX_CONCURRENT_SFTP_PER_TENANT);
        }
        Arc::clone(
            map.entry(tenant.to_string())
                .or_insert_with(|| Arc::new(Semaphore::new(MAX_CONCURRENT_SFTP_PER_TENANT))),
        )
    }
}

#[async_trait]
impl SftpHost for NativeSftp {
    async fn call(
        &self,
        tenant: &str,
        connection_id: &str,
        request: SftpRequest,
    ) -> Result<SftpResponse, SftpError> {
        if tenant.trim().is_empty() || connection_id.trim().is_empty() {
            return Err(SftpError::invalid("Tenant and connection are required"));
        }

        let semaphore = self.tenant_semaphore(tenant);
        let _permit = tokio::time::timeout(PERMIT_WAIT_TIMEOUT, semaphore.acquire_owned())
            .await
            .map_err(|_| {
                SftpError::new(
                    SftpErrorCode::Timeout,
                    "timed out waiting for an SFTP session slot for this tenant",
                )
            })?
            .map_err(|_| {
                SftpError::new(SftpErrorCode::IoError, "SFTP concurrency limiter is closed")
            })?;

        let conn = self
            .connections
            .get_with_parameters(connection_id, tenant)
            .await
            .map_err(|_| {
                SftpError::new(
                    SftpErrorCode::ConnectionDenied,
                    "SFTP connection is unavailable",
                )
            })?
            .ok_or_else(|| {
                SftpError::new(
                    SftpErrorCode::ConnectionDenied,
                    "SFTP connection not found in this tenant",
                )
            })?;

        if conn.integration_id.as_deref() != Some("sftp") {
            return Err(SftpError::invalid(format!(
                "connection '{connection_id}' is not an sftp connection"
            )));
        }

        let params = conn.connection_parameters.as_ref().ok_or_else(|| {
            SftpError::new(
                SftpErrorCode::ConnectionDenied,
                "SFTP connection has no parameters",
            )
        })?;

        let target = sftp_target(params).map_err(SftpError::invalid)?;
        let secret_field = match target.auth_method {
            SshAuthKind::PrivateKey => SFTP_PRIVATE_KEY_FIELD,
            SshAuthKind::Password => SFTP_PASSWORD_FIELD,
        };
        if !is_sealed(&params[secret_field]) {
            return Err(SftpError::new(
                SftpErrorCode::AuthFailed,
                format!("SFTP connection is missing sealed '{secret_field}' credential"),
            ));
        }

        let stream = self
            .connections
            .sealed()
            .connect_ssh(tenant, &conn.id, params, SshChannel::Sftp)
            .await
            .map_err(map_seal_error)?;

        let base_path = target.base_path.as_deref();
        match request {
            SftpRequest::TransferToStorage(req) => {
                let storage = ServerStorageTransferBackend {
                    connections: Arc::clone(&self.connections),
                    outbound_http: Arc::clone(&self.outbound_http),
                };
                transfer_to_storage(stream, tenant, base_path, req, &storage)
                    .await
                    .map(SftpResponse::TransferToStorage)
            }
            SftpRequest::TransferFromStorage(req) => {
                let storage = ServerStorageTransferBackend {
                    connections: Arc::clone(&self.connections),
                    outbound_http: Arc::clone(&self.outbound_http),
                };
                transfer_from_storage(stream, tenant, base_path, req, &storage)
                    .await
                    .map(SftpResponse::TransferFromStorage)
            }
            SftpRequest::TransferToBlob(req) => {
                let Some(blobs) = &self.blobs else {
                    return Err(SftpError::storage("BlobRef service is not configured"));
                };
                let bridge = ServerBlobTransferBackend {
                    blobs: Arc::clone(blobs),
                };
                transfer_to_blob(stream, tenant, base_path, req, &bridge)
                    .await
                    .map(SftpResponse::TransferToBlob)
            }
            SftpRequest::TransferFromBlob(req) => {
                let Some(blobs) = &self.blobs else {
                    return Err(SftpError::storage("BlobRef service is not configured"));
                };
                let bridge = ServerBlobTransferBackend {
                    blobs: Arc::clone(blobs),
                };
                transfer_from_blob(stream, tenant, base_path, req, &bridge)
                    .await
                    .map(SftpResponse::TransferFromBlob)
            }
            other => execute_sftp_op(stream, base_path, other, SftpLimits::default()).await,
        }
    }
}

fn map_seal_error(err: SealError) -> SftpError {
    let msg = err.detail.clone();
    match err.code {
        SealErrorCode::SshHostKey => SftpError::new(SftpErrorCode::HostKeyMismatch, msg),
        SealErrorCode::SshAuthFailed => SftpError::new(SftpErrorCode::AuthFailed, msg),
        SealErrorCode::PolicyDenied
        | SealErrorCode::DestinationRefused
        | SealErrorCode::CallerDenied => SftpError::new(SftpErrorCode::ConnectionDenied, msg),
        SealErrorCode::UpstreamTimeout => SftpError::new(SftpErrorCode::Timeout, msg),
        SealErrorCode::BadRequest | SealErrorCode::IntakeInvalid => SftpError::invalid(msg),
        _ => SftpError::new(SftpErrorCode::IoError, msg),
    }
}

// ---------------------------------------------------------------------------
// Option B: Host-side streaming S3 storage transfer backend over OutboundHttp
// ---------------------------------------------------------------------------

struct ServerStorageTransferBackend {
    connections: Arc<ConnectionsFacade>,
    outbound_http: Arc<dyn OutboundHttpHost>,
}

#[derive(Clone)]
struct ResolvedStorageTarget {
    connection_id: String,
    object_url: String,
    aws_service: Option<String>,
}

impl ServerStorageTransferBackend {
    async fn resolve_target(
        &self,
        tenant_id: &str,
        storage_connection_id: &str,
        bucket: &str,
        key: &str,
    ) -> Result<ResolvedStorageTarget, SftpError> {
        let conn = self
            .connections
            .get_with_parameters(storage_connection_id, tenant_id)
            .await
            .map_err(|_| {
                SftpError::new(
                    SftpErrorCode::StorageError,
                    "storage connection is unavailable",
                )
            })?
            .ok_or_else(|| {
                SftpError::new(
                    SftpErrorCode::ConnectionDenied,
                    format!(
                        "storage connection '{storage_connection_id}' not found in this tenant"
                    ),
                )
            })?;

        let integration_id = conn.integration_id.as_deref().unwrap_or("");
        let encoded_path = s3_object_path(bucket, key);
        match integration_id {
            "s3_compatible" => Ok(ResolvedStorageTarget {
                connection_id: conn.id,
                object_url: encoded_path,
                aws_service: None,
            }),
            "aws_credentials" => {
                let region = conn
                    .connection_parameters
                    .as_ref()
                    .and_then(|p| {
                        p.get("region")
                            .or_else(|| p.get("aws_region"))
                            .and_then(serde_json::Value::as_str)
                    })
                    .unwrap_or("us-east-1");
                Ok(ResolvedStorageTarget {
                    connection_id: conn.id,
                    object_url: format!("https://s3.{region}.amazonaws.com{encoded_path}"),
                    aws_service: Some("s3".to_string()),
                })
            }
            "azure_blob_storage" | "gcs" => Ok(ResolvedStorageTarget {
                connection_id: conn.id,
                object_url: encoded_path,
                aws_service: None,
            }),
            other => Err(SftpError::invalid(format!(
                "storage connection '{storage_connection_id}' has unsupported type '{other}'; \
                 expected 's3_compatible', 'aws_credentials', 'azure_blob_storage', or 'gcs'"
            ))),
        }
    }
}

#[async_trait]
impl StorageTransferBackend for ServerStorageTransferBackend {
    async fn begin_upload(
        &self,
        tenant_id: &str,
        storage_connection_id: &str,
        bucket: &str,
        key: &str,
        content_type: Option<&str>,
    ) -> Result<Box<dyn StorageUploadSink>, SftpError> {
        let target = self
            .resolve_target(tenant_id, storage_connection_id, bucket, key)
            .await?;
        Ok(Box::new(S3UploadSink {
            outbound_http: Arc::clone(&self.outbound_http),
            context: OutboundContext {
                tenant_id: tenant_id.to_string(),
                instance_id: None,
            },
            target,
            content_type: content_type
                .unwrap_or("application/octet-stream")
                .to_string(),
            part_size: S3_MULTIPART_PART_SIZE,
            buffer: Vec::new(),
            upload_id: None,
            parts: Vec::new(),
        }))
    }

    async fn open_download(
        &self,
        tenant_id: &str,
        storage_connection_id: &str,
        bucket: &str,
        key: &str,
    ) -> Result<StorageDownloadStream, SftpError> {
        let target = self
            .resolve_target(tenant_id, storage_connection_id, bucket, key)
            .await?;
        let context = OutboundContext {
            tenant_id: tenant_id.to_string(),
            instance_id: None,
        };
        let streamed = self
            .outbound_http
            .request_streamed(
                &context,
                RequestOptions {
                    destination: Destination::Connection(ConnectionDestination {
                        connection_id: target.connection_id,
                        url: target.object_url,
                        endpoint: None,
                        ai_provider: None,
                        aws_service: target.aws_service,
                    }),
                    method: "GET".to_string(),
                    headers: vec![],
                    body: None,
                    timeout_ms: Some(S3_PART_TIMEOUT_MS),
                    max_response_bytes: None,
                },
            )
            .await
            .map_err(map_outbound_storage_error)?;

        if !(200..300).contains(&streamed.status) {
            let code = match streamed.status {
                404 => SftpErrorCode::NotFound,
                401 | 403 => SftpErrorCode::PermissionDenied,
                _ => SftpErrorCode::StorageError,
            };
            return Err(SftpError::new(
                code,
                format!("storage download failed with HTTP {}", streamed.status),
            ));
        }

        Ok(Box::pin(BodyAsyncRead::new(streamed.body)))
    }
}

struct S3UploadSink {
    outbound_http: Arc<dyn OutboundHttpHost>,
    context: OutboundContext,
    target: ResolvedStorageTarget,
    content_type: String,
    part_size: usize,
    buffer: Vec<u8>,
    upload_id: Option<String>,
    parts: Vec<(u32, String)>,
}

impl S3UploadSink {
    fn destination(&self, url: String) -> Destination {
        Destination::Connection(ConnectionDestination {
            connection_id: self.target.connection_id.clone(),
            url,
            endpoint: None,
            ai_provider: None,
            aws_service: self.target.aws_service.clone(),
        })
    }

    async fn ensure_multipart_started(&mut self) -> Result<String, SftpError> {
        if let Some(id) = &self.upload_id {
            return Ok(id.clone());
        }
        let resp = self
            .outbound_http
            .request(
                &self.context,
                RequestOptions {
                    destination: self.destination(format!("{}?uploads", self.target.object_url)),
                    method: "POST".to_string(),
                    headers: vec![("content-type".to_string(), self.content_type.clone())],
                    body: Some(Vec::new()),
                    timeout_ms: Some(S3_PART_TIMEOUT_MS),
                    max_response_bytes: Some(256 * 1024),
                },
            )
            .await
            .map_err(map_outbound_storage_error)?;

        if !(200..300).contains(&resp.status) {
            return Err(SftpError::new(
                SftpErrorCode::StorageError,
                format!(
                    "S3 CreateMultipartUpload failed (HTTP {}): {}",
                    resp.status,
                    String::from_utf8_lossy(&resp.body)
                ),
            ));
        }
        let xml = String::from_utf8_lossy(&resp.body);
        let upload_id = extract_xml_tag(&xml, "UploadId").ok_or_else(|| {
            SftpError::new(
                SftpErrorCode::StorageError,
                "S3 CreateMultipartUpload response missing <UploadId>",
            )
        })?;
        self.upload_id = Some(upload_id.clone());
        Ok(upload_id)
    }

    async fn upload_part(&mut self, data: Vec<u8>) -> Result<(), SftpError> {
        let upload_id = self.ensure_multipart_started().await?;
        let part_number = u32::try_from(self.parts.len() + 1).map_err(|_| {
            SftpError::new(
                SftpErrorCode::StorageError,
                "S3 multipart part count overflow",
            )
        })?;
        if part_number > 10_000 {
            return Err(SftpError::new(
                SftpErrorCode::FileTooLarge,
                "S3 multipart upload exceeded the 10,000-part limit",
            ));
        }
        let encoded_id = urlencoding::encode(&upload_id);
        let url = format!(
            "{}?partNumber={part_number}&uploadId={encoded_id}",
            self.target.object_url
        );
        let resp = self
            .outbound_http
            .request(
                &self.context,
                RequestOptions {
                    destination: self.destination(url),
                    method: "PUT".to_string(),
                    headers: vec![],
                    body: Some(data),
                    timeout_ms: Some(S3_PART_TIMEOUT_MS),
                    max_response_bytes: Some(64 * 1024),
                },
            )
            .await
            .map_err(map_outbound_storage_error)?;

        if !(200..300).contains(&resp.status) {
            return Err(SftpError::new(
                SftpErrorCode::StorageError,
                format!(
                    "S3 UploadPart {part_number} failed (HTTP {}): {}",
                    resp.status,
                    String::from_utf8_lossy(&resp.body)
                ),
            ));
        }
        let etag = find_header(&resp.headers, "etag")
            .ok_or_else(|| {
                SftpError::new(
                    SftpErrorCode::StorageError,
                    format!("S3 UploadPart {part_number} response missing ETag header"),
                )
            })?
            .to_string();
        self.parts.push((part_number, etag));
        Ok(())
    }
}

#[async_trait]
impl StorageUploadSink for S3UploadSink {
    async fn write_chunk(&mut self, chunk: &[u8]) -> Result<(), SftpError> {
        self.buffer.extend_from_slice(chunk);
        while self.buffer.len() >= self.part_size {
            let part: Vec<u8> = self.buffer.drain(..self.part_size).collect();
            self.upload_part(part).await?;
        }
        Ok(())
    }

    async fn finish(mut self: Box<Self>) -> Result<Option<String>, SftpError> {
        if self.upload_id.is_none() {
            // Entire object fit in a single PUT (<= 5 MiB).
            let body = std::mem::take(&mut self.buffer);
            let resp = self
                .outbound_http
                .request(
                    &self.context,
                    RequestOptions {
                        destination: self.destination(self.target.object_url.clone()),
                        method: "PUT".to_string(),
                        headers: vec![("content-type".to_string(), self.content_type.clone())],
                        body: Some(body),
                        timeout_ms: Some(S3_PART_TIMEOUT_MS),
                        max_response_bytes: Some(64 * 1024),
                    },
                )
                .await
                .map_err(map_outbound_storage_error)?;
            if !(200..300).contains(&resp.status) {
                return Err(SftpError::new(
                    SftpErrorCode::StorageError,
                    format!(
                        "S3 PutObject failed (HTTP {}): {}",
                        resp.status,
                        String::from_utf8_lossy(&resp.body)
                    ),
                ));
            }
            return Ok(find_header(&resp.headers, "etag").map(ToOwned::to_owned));
        }

        if !self.buffer.is_empty() {
            let tail = std::mem::take(&mut self.buffer);
            self.upload_part(tail).await?;
        }
        let upload_id = self
            .upload_id
            .as_deref()
            .expect("upload_id checked above")
            .to_string();
        let encoded_id = urlencoding::encode(&upload_id);
        let url = format!("{}?uploadId={encoded_id}", self.target.object_url);
        let xml = build_complete_multipart_xml(&self.parts);
        let resp = self
            .outbound_http
            .request(
                &self.context,
                RequestOptions {
                    destination: self.destination(url),
                    method: "POST".to_string(),
                    headers: vec![("content-type".to_string(), "application/xml".to_string())],
                    body: Some(xml.into_bytes()),
                    timeout_ms: Some(S3_PART_TIMEOUT_MS),
                    max_response_bytes: Some(256 * 1024),
                },
            )
            .await
            .map_err(map_outbound_storage_error)?;
        if !(200..300).contains(&resp.status) {
            return Err(SftpError::new(
                SftpErrorCode::StorageError,
                format!(
                    "S3 CompleteMultipartUpload failed (HTTP {}): {}",
                    resp.status,
                    String::from_utf8_lossy(&resp.body)
                ),
            ));
        }
        let body_xml = String::from_utf8_lossy(&resp.body);
        Ok(extract_xml_tag(&body_xml, "ETag")
            .or_else(|| find_header(&resp.headers, "etag").map(ToOwned::to_owned)))
    }

    async fn abort(self: Box<Self>) {
        let Some(upload_id) = self.upload_id.as_deref() else {
            return;
        };
        let encoded_id = urlencoding::encode(upload_id);
        let url = format!("{}?uploadId={encoded_id}", self.target.object_url);
        let _ = self
            .outbound_http
            .request(
                &self.context,
                RequestOptions {
                    destination: self.destination(url),
                    method: "DELETE".to_string(),
                    headers: vec![],
                    body: None,
                    timeout_ms: Some(30_000),
                    max_response_bytes: Some(64 * 1024),
                },
            )
            .await;
    }
}

fn map_outbound_storage_error(err: OutboundError) -> SftpError {
    if err.code == "CONNECTION_DENIED" {
        return SftpError::new(SftpErrorCode::ConnectionDenied, err.message);
    }
    if err.status == Some(404) {
        return SftpError::new(SftpErrorCode::NotFound, err.message);
    }
    if matches!(err.status, Some(401 | 403)) {
        return SftpError::new(SftpErrorCode::PermissionDenied, err.message);
    }
    SftpError::new(
        SftpErrorCode::StorageError,
        format!("storage request failed ({}): {}", err.code, err.message),
    )
}

fn s3_object_path(bucket: &str, key: &str) -> String {
    let bucket = bucket.trim_matches('/');
    let key = key.trim_start_matches('/');
    format!(
        "/{}/{}",
        urlencoding::encode(bucket),
        url_encode_s3_key(key)
    )
}

fn url_encode_s3_key(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                String::from(b as char)
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn find_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(xml[start..end].to_string())
}

fn build_complete_multipart_xml(parts: &[(u32, String)]) -> String {
    let mut xml = String::from("<CompleteMultipartUpload>");
    for (num, etag) in parts {
        let escaped = etag
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        xml.push_str(&format!(
            "<Part><PartNumber>{num}</PartNumber><ETag>{escaped}</ETag></Part>"
        ));
    }
    xml.push_str("</CompleteMultipartUpload>");
    xml
}

/// Streams frames from an `axum::body::Body` directly into `AsyncRead` with no
/// full-object buffering.
struct BodyAsyncRead {
    body: axum::body::Body,
    pending: Bytes,
}

impl BodyAsyncRead {
    fn new(body: axum::body::Body) -> Self {
        Self {
            body,
            pending: Bytes::new(),
        }
    }
}

impl AsyncRead for BodyAsyncRead {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        loop {
            if self.pending.has_remaining() {
                let to_copy = self.pending.remaining().min(buf.remaining());
                buf.put_slice(&self.pending.split_to(to_copy));
                return Poll::Ready(Ok(()));
            }
            match Pin::new(&mut self.body).poll_frame(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Ready(Some(Ok(frame))) => {
                    if let Ok(data) = frame.into_data()
                        && !data.is_empty()
                    {
                        self.pending = data;
                    }
                }
                Poll::Ready(Some(Err(err))) => {
                    return Poll::Ready(Err(std::io::Error::other(err.to_string())));
                }
            }
        }
    }
}

struct ServerBlobTransferBackend {
    blobs: Arc<crate::api::services::blob_host::NativeBlobService>,
}

#[async_trait]
impl BlobTransferBackend for ServerBlobTransferBackend {
    async fn store_from_reader(
        &self,
        tenant_id: &str,
        filename: Option<String>,
        content_type: String,
        max_bytes: Option<u64>,
        idempotency_key: Option<String>,
        reader: StorageDownloadStream,
    ) -> Result<StoredBlobInfo, SftpError> {
        use futures::StreamExt;
        use tokio_util::io::ReaderStream;

        let stream = ReaderStream::with_capacity(reader, 64 * 1024).boxed();
        let rec = self
            .blobs
            .store_stream_for_run(
                tenant_id,
                None,
                runtara_core::persistence::blobs::BlobSourceKind::Sftp,
                filename,
                content_type,
                max_bytes,
                idempotency_key,
                stream,
            )
            .await
            .map_err(|e| match e {
                crate::api::services::blob_host::BlobServiceError::QuotaExceeded { message } => {
                    SftpError::too_large(message)
                }
                other => SftpError::storage(other.to_string()),
            })?;
        Ok(StoredBlobInfo {
            blob_id: rec.blob_id,
            filename: rec.filename,
            content_type: rec.content_type,
            size_bytes: rec.size_bytes,
            sha256: rec.sha256.unwrap_or_default(),
        })
    }

    async fn open_blob_download(
        &self,
        tenant_id: &str,
        blob_id: &str,
    ) -> Result<StorageDownloadStream, SftpError> {
        use futures::TryStreamExt;
        use tokio_util::io::StreamReader;

        let (_rec, stream) = self
            .blobs
            .open_stream_for_run(tenant_id, blob_id)
            .await
            .map_err(|e| match e {
                crate::api::services::blob_host::BlobServiceError::NotFound { message } => {
                    SftpError::new(SftpErrorCode::NotFound, message)
                }
                other => SftpError::storage(other.to_string()),
            })?;
        let io_stream = stream.map_err(|e| std::io::Error::other(e.to_string()));
        Ok(Box::pin(StreamReader::new(io_stream)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_component_host::outbound_http::{Response, StreamedResponse};
    use tokio::io::AsyncReadExt;

    #[derive(Default)]
    struct MockS3Http {
        requests: Mutex<Vec<(String, String, usize)>>,
    }

    #[async_trait]
    impl OutboundHttpHost for MockS3Http {
        async fn request(
            &self,
            _context: &OutboundContext,
            request: RequestOptions,
        ) -> Result<Response, OutboundError> {
            let Destination::Connection(dest) = request.destination else {
                panic!("expected connection destination");
            };
            let body_len = request.body.as_ref().map_or(0, Vec::len);
            self.requests.lock().unwrap().push((
                request.method.clone(),
                dest.url.clone(),
                body_len,
            ));
            if request.method == "POST" && dest.url.ends_with("?uploads") {
                return Ok(Response {
                    status: 200,
                    headers: vec![],
                    body: b"<InitiateMultipartUploadResult><UploadId>up-123</UploadId></InitiateMultipartUploadResult>".to_vec(),
                });
            }
            if request.method == "PUT" && dest.url.contains("partNumber=") {
                return Ok(Response {
                    status: 200,
                    headers: vec![("ETag".into(), "\"part-etag\"".into())],
                    body: vec![],
                });
            }
            if request.method == "POST" && dest.url.contains("uploadId=") {
                return Ok(Response {
                    status: 200,
                    headers: vec![],
                    body: b"<CompleteMultipartUploadResult><ETag>\"final-mp-etag\"</ETag></CompleteMultipartUploadResult>".to_vec(),
                });
            }
            Ok(Response {
                status: 200,
                headers: vec![("ETag".into(), "\"single-etag\"".into())],
                body: vec![],
            })
        }

        async fn request_streamed(
            &self,
            _context: &OutboundContext,
            _request: RequestOptions,
        ) -> Result<StreamedResponse, OutboundError> {
            Ok(StreamedResponse {
                status: 200,
                headers: vec![],
                body: axum::body::Body::from("streamed-payload"),
            })
        }
    }

    #[tokio::test]
    async fn s3_upload_sink_uses_single_put_below_part_size_and_multipart_above() {
        let mock = Arc::new(MockS3Http::default());
        let target = ResolvedStorageTarget {
            connection_id: "s3-1".into(),
            object_url: "/exports/small.csv".into(),
            aws_service: None,
        };
        let mut small = Box::new(S3UploadSink {
            outbound_http: mock.clone(),
            context: OutboundContext {
                tenant_id: "t1".into(),
                instance_id: None,
            },
            target: target.clone(),
            content_type: "text/csv".into(),
            part_size: 8,
            buffer: Vec::new(),
            upload_id: None,
            parts: Vec::new(),
        });
        small.write_chunk(b"hello").await.unwrap();
        let etag = small.finish().await.unwrap();
        assert_eq!(etag.as_deref(), Some("\"single-etag\""));
        assert_eq!(
            *mock.requests.lock().unwrap(),
            vec![("PUT".into(), "/exports/small.csv".into(), 5)]
        );

        mock.requests.lock().unwrap().clear();
        let mut large = Box::new(S3UploadSink {
            outbound_http: mock.clone(),
            context: OutboundContext {
                tenant_id: "t1".into(),
                instance_id: None,
            },
            target: ResolvedStorageTarget {
                object_url: "/exports/large.bin".into(),
                ..target
            },
            content_type: "application/octet-stream".into(),
            part_size: 4,
            buffer: Vec::new(),
            upload_id: None,
            parts: Vec::new(),
        });
        large.write_chunk(b"0123456789").await.unwrap();
        let etag = large.finish().await.unwrap();
        assert_eq!(etag.as_deref(), Some("\"final-mp-etag\""));
        let reqs = mock.requests.lock().unwrap();
        assert_eq!(reqs.len(), 5); // init + 3 parts (4+4+2) + complete
        assert_eq!(reqs[0].0, "POST");
        assert!(reqs[0].1.ends_with("?uploads"));
        assert_eq!(
            reqs[1],
            (
                "PUT".into(),
                "/exports/large.bin?partNumber=1&uploadId=up-123".into(),
                4
            )
        );
        assert_eq!(
            reqs[2],
            (
                "PUT".into(),
                "/exports/large.bin?partNumber=2&uploadId=up-123".into(),
                4
            )
        );
        assert_eq!(
            reqs[3],
            (
                "PUT".into(),
                "/exports/large.bin?partNumber=3&uploadId=up-123".into(),
                2
            )
        );
        assert_eq!(reqs[4].0, "POST");
        assert!(reqs[4].1.ends_with("?uploadId=up-123"));
    }

    #[tokio::test]
    async fn body_async_read_streams_full_payload() {
        let mut reader = BodyAsyncRead::new(axum::body::Body::from("hello streamed world"));
        let mut out = String::new();
        reader.read_to_string(&mut out).await.unwrap();
        assert_eq!(out, "hello streamed world");
    }
}

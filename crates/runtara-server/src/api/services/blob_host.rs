// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Engine-side `BlobRef` service (`NativeBlobService`):
//! - Implements [`BlobHost`] behind `/v1/blobs/*` for workflow runs
//! - Implements direct upload (`upload-init`, streaming `content`, `commit`),
//!   intake attachment offload, workspace `tenant_blob_config` (Tier 1 scratch vs
//!   Tier 2 BYO sealed storage), and safe HMAC-signed preview capability tokens
//!   for `RUNTARA_BLOB_PREVIEW_ORIGIN`.
//!
//! All ledger operations run under `runtara_store_postgres::tenant_scope::scoped`,
//! and all external storage/HTTP/AI calls keep credentials inside `seal`.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use base64::Engine as _;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt};
use hmac::{Hmac, Mac};
use runtara_blobs::{BlobStore, BlobStoreError, ObjectBlobStore, blob_object_key};
use runtara_component_host::outbound_http::{
    ConnectionDestination, Destination, OutboundContext, OutboundError, OutboundHttpHost,
    RequestOptions,
};
use runtara_component_host::{BlobContext, BlobHost};
use runtara_connections::ConnectionsFacade;
use runtara_core::error::CoreError;
use runtara_core::persistence::blobs::{
    BlobCommitRequest, BlobLedger, BlobQuotaConfig, BlobRecord, BlobReserveOutcome,
    BlobReserveRequest, BlobSourceKind, BlobState, BlobStorageKind, DEFAULT_BLOB_TTL_HOURS,
    DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_RUN_BLOBS, DEFAULT_MAX_RUN_BYTES,
    DEFAULT_TENANT_QUOTA_BYTES, new_blob_id,
};
use runtara_dsl::blob_ref::{BlobRef, validate_blob_id, validate_content_type};
use runtara_store_postgres::tenant_scope::scoped;
use runtara_workflow_api::{
    ApiError, BlobFromHttpRequest, BlobFromHttpResponse, BlobFromS3Request, BlobToHttpRequest,
    BlobToHttpResponse, BlobToS3Request, BlobToS3Response, BlobUploadBodyMode, ErrorCode,
    OutboundDestination, WireBlobRef,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use sqlx::PgPool;

type HmacSha256 = Hmac<Sha256>;

/// S3 multipart threshold & part size (5 MiB, matching `sftp_host.rs`).
const S3_MULTIPART_PART_SIZE: usize = 5 * 1024 * 1024;
/// Timeout for per-part storage HTTP calls.
const STORAGE_PART_TIMEOUT_MS: u64 = 120_000;
/// Maximum response bytes read back from `to-http` calls (4 MiB).
const MAX_TO_HTTP_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;
/// Default short TTL for presigned GET and preview capability tokens (60 s).
const PREVIEW_TOKEN_TTL_SECS: i64 = 60;

/// Active/executable MIME types that MUST NEVER be rendered inline on a raw
/// presigned GET URL and MUST carry `Content-Disposition: attachment` on
/// `RUNTARA_BLOB_PREVIEW_ORIGIN`.
pub fn is_active_mime_type(content_type: &str) -> bool {
    let media = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        media.as_str(),
        "text/html"
            | "image/svg+xml"
            | "application/xhtml+xml"
            | "application/javascript"
            | "text/javascript"
            | "application/x-javascript"
            | "text/xml"
            | "application/xml"
    )
}

/// Safe inline MIME types eligible for direct short-lived presigned GET when the
/// underlying store supports signing.
fn is_safe_inline_preview_mime(content_type: &str) -> bool {
    let media = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        media.as_str(),
        "application/pdf" | "image/png" | "image/jpeg" | "image/webp" | "image/gif" | "text/plain"
    )
}

/// Workspace-level Tier 1 / Tier 2 blob storage configuration (`tenant_blob_config`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TenantBlobConfigDto {
    pub storage_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    pub ttl_policy: String,
}

impl Default for TenantBlobConfigDto {
    fn default() -> Self {
        Self {
            storage_mode: "platform_scratch".into(),
            connection_id: None,
            bucket: None,
            prefix: None,
            ttl_policy: "retain".into(),
        }
    }
}

/// Request payload for `POST /api/runtime/blobs/upload-init`.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BlobUploadInitRequest {
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default = "default_octet_stream")]
    pub content_type: String,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

fn default_octet_stream() -> String {
    "application/octet-stream".into()
}

/// Response payload for `POST /api/runtime/blobs/upload-init`.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BlobUploadInitResponse {
    pub blob_id: String,
    /// `"presigned_put"`, `"engine_proxy"`, or `"already_ready"`.
    pub upload_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_url: Option<String>,
    pub max_bytes: u64,
    pub expires_at: DateTime<Utc>,
    #[serde(default)]
    pub already_ready: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_ref: Option<BlobRef>,
}

/// Response payload for `GET /api/runtime/blobs/{blobId}/preview-url`.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BlobPreviewUrlResponse {
    pub url: String,
    pub mode: String,
    pub expires_at: DateTime<Utc>,
    pub content_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    pub active_mime: bool,
}

/// Request payload for `wire::OffloadIntakeBlob` (`ASKED_BY_INTAKE`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OffloadIntakeBlobRequest {
    pub tenant_id: String,
    pub filename: Option<String>,
    pub content_type: String,
    /// Base64-encoded bytes (bounded chunks or body <= 96 MiB).
    pub bytes_base64: String,
}

/// Error returned by [`NativeBlobService`] operations over the `Engine` boundary.
#[derive(Debug, Clone, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BlobServiceError {
    #[error("{message}")]
    Invalid { code: String, message: String },
    #[error("{message}")]
    NotFound { message: String },
    #[error("{message}")]
    QuotaExceeded { message: String },
    #[error("{message}")]
    Corrupt { message: String },
    #[error("{message}")]
    Forbidden { message: String },
    #[error("{message}")]
    Unavailable { message: String },
}

impl From<crate::engine::remote::Away> for BlobServiceError {
    fn from(away: crate::engine::remote::Away) -> Self {
        Self::Unavailable {
            message: away.to_string(),
        }
    }
}

impl From<CoreError> for BlobServiceError {
    fn from(err: CoreError) -> Self {
        let msg = err.to_string();
        if msg.contains("BLOB_QUOTA_EXCEEDED") {
            Self::QuotaExceeded { message: msg }
        } else if msg.contains("BLOB_NOT_FOUND") || msg.contains("BLOB_EXPIRED") {
            Self::NotFound { message: msg }
        } else {
            match err {
                CoreError::ValidationError { message, .. } => Self::Invalid {
                    code: "BLOB_INVALID".into(),
                    message,
                },
                other => Self::Unavailable {
                    message: other.to_string(),
                },
            }
        }
    }
}

impl From<BlobStoreError> for BlobServiceError {
    fn from(err: BlobStoreError) -> Self {
        match err {
            BlobStoreError::NotFound(m) => Self::NotFound { message: m },
            BlobStoreError::Corrupt { expected, actual } => Self::Corrupt {
                message: format!(
                    "BLOB_CORRUPT: digest mismatch (expected {expected}, got {actual})"
                ),
            },
            BlobStoreError::TooLarge { limit } => Self::QuotaExceeded {
                message: format!("BLOB_QUOTA_EXCEEDED: payload exceeds {limit}-byte limit"),
            },
            BlobStoreError::InvalidKey(m) => Self::Invalid {
                code: "BLOB_INVALID_KEY".into(),
                message: m,
            },
            BlobStoreError::Store(m) => Self::Unavailable { message: m },
            BlobStoreError::Io(e) => Self::Unavailable {
                message: e.to_string(),
            },
        }
    }
}

impl From<BlobServiceError> for ApiError {
    fn from(err: BlobServiceError) -> Self {
        match err {
            BlobServiceError::Invalid { code, message } => {
                ApiError::domain(&code, ErrorCode::Invalid, message)
            }
            BlobServiceError::NotFound { message } => {
                ApiError::domain("BLOB_NOT_FOUND", ErrorCode::NotFound, message)
            }
            BlobServiceError::QuotaExceeded { message } => {
                ApiError::domain("BLOB_QUOTA_EXCEEDED", ErrorCode::TooLarge, message)
            }
            BlobServiceError::Corrupt { message } => {
                ApiError::domain("BLOB_CORRUPT", ErrorCode::Unavailable, message)
            }
            BlobServiceError::Forbidden { message } => {
                ApiError::domain("BLOB_FORBIDDEN", ErrorCode::Denied, message)
            }
            BlobServiceError::Unavailable { message } => {
                ApiError::new(ErrorCode::Unavailable, message)
            }
        }
    }
}

/// Signed payload carried inside a preview capability token.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PreviewTokenClaims {
    t: String,
    b: String,
    exp: i64,
    n: String,
}

/// Streamed preview handle returned by [`NativeBlobService::open_preview_stream`].
pub struct OpenedBlobPreview {
    pub record: BlobRecord,
    pub stream: BoxStream<'static, Result<Bytes, BlobStoreError>>,
    pub active_mime: bool,
}

/// Parse [`BlobQuotaConfig`] from environment variables (engine role only).
pub fn quota_config_from_env() -> BlobQuotaConfig {
    let parse_u64 = |var: &str, default: u64| -> u64 {
        std::env::var(var)
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(default)
    };
    BlobQuotaConfig {
        max_file_bytes: parse_u64("RUNTARA_BLOB_MAX_FILE_BYTES", DEFAULT_MAX_FILE_BYTES),
        max_run_bytes: parse_u64("RUNTARA_BLOB_MAX_RUN_BYTES", DEFAULT_MAX_RUN_BYTES),
        max_run_blobs: parse_u64("RUNTARA_BLOB_MAX_RUN_BLOBS", DEFAULT_MAX_RUN_BLOBS),
        tenant_quota_bytes: parse_u64(
            "RUNTARA_BLOB_TENANT_QUOTA_BYTES",
            DEFAULT_TENANT_QUOTA_BYTES,
        ),
        default_ttl_hours: parse_u64("RUNTARA_BLOB_DEFAULT_TTL_HOURS", DEFAULT_BLOB_TTL_HOURS),
        ..BlobQuotaConfig::default()
    }
}

/// Open the Tier 1 platform scratch [`ObjectBlobStore`] from `RUNTARA_BLOB_STORE_URL`,
/// falling back to `file://<data_dir>/run-blobs` in single-node dev.
pub fn open_scratch_blob_store(data_dir: &std::path::Path) -> Result<Arc<dyn BlobStore>, String> {
    if let Ok(url) = std::env::var("RUNTARA_BLOB_STORE_URL") {
        let trimmed = url.trim();
        if !trimmed.is_empty() {
            let store = ObjectBlobStore::from_url(trimmed).map_err(|e| e.to_string())?;
            return Ok(Arc::new(store));
        }
    }
    let dir = data_dir.join("run-blobs");
    let store = ObjectBlobStore::local_fs(&dir).map_err(|e| e.to_string())?;
    Ok(Arc::new(store))
}

fn preview_secret_from_env() -> Vec<u8> {
    if let Ok(secret) = std::env::var("RUNTARA_BLOB_PREVIEW_SECRET") {
        let trimmed = secret.trim();
        if !trimmed.is_empty() {
            return trimmed.as_bytes().to_vec();
        }
    }
    // Ephemeral CSPRNG key for single-node / dev deployments (32 random bytes).
    let mut bytes = Vec::with_capacity(32);
    bytes.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    bytes.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    bytes
}

fn preview_origin_from_env() -> Option<String> {
    std::env::var("RUNTARA_BLOB_PREVIEW_ORIGIN")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_owned())
        .filter(|s| !s.is_empty())
}

fn wire_blob_ref(r: &BlobRecord) -> WireBlobRef {
    WireBlobRef {
        blob_id: r.blob_id.clone(),
        filename: r.filename.clone(),
        content_type: r.content_type.clone(),
        size_bytes: r.size_bytes,
        sha256: r.sha256.clone(),
    }
}

fn s3_object_path(bucket: &str, key: &str) -> String {
    let encoded_key: String = key
        .trim_start_matches('/')
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                String::from(b as char)
            }
            _ => format!("%{:02X}", b),
        })
        .collect();
    format!("/{}/{}", bucket.trim_matches('/'), encoded_key)
}

struct ResolvedByoTarget {
    connection_id: String,
    integration_id: String,
    object_url: String,
    aws_service: Option<String>,
}

/// Engine-side native `BlobRef` service.
pub struct NativeBlobService {
    scratch_store: Arc<dyn BlobStore>,
    server_pool: Option<PgPool>,
    ledger: OnceLock<Arc<dyn BlobLedger>>,
    connections: Arc<ConnectionsFacade>,
    outbound_http: Arc<dyn OutboundHttpHost>,
    quota: BlobQuotaConfig,
    preview_secret: Vec<u8>,
    preview_origin: Option<String>,
}

impl NativeBlobService {
    pub fn new(
        scratch_store: Arc<dyn BlobStore>,
        server_pool: Option<PgPool>,
        connections: Arc<ConnectionsFacade>,
        outbound_http: Arc<dyn OutboundHttpHost>,
        quota: BlobQuotaConfig,
    ) -> Self {
        Self {
            scratch_store,
            server_pool,
            ledger: OnceLock::new(),
            connections,
            outbound_http,
            quota,
            preview_secret: preview_secret_from_env(),
            preview_origin: preview_origin_from_env(),
        }
    }

    /// Override preview signing secret and origin (for deterministic tests).
    pub fn with_preview_settings(mut self, secret: Vec<u8>, origin: Option<String>) -> Self {
        self.preview_secret = secret;
        self.preview_origin = origin.map(|s| s.trim_end_matches('/').to_owned());
        self
    }

    /// Bind the runtime [`BlobLedger`] once the embedded runtime database is started.
    pub fn bind_ledger(&self, ledger: Arc<dyn BlobLedger>) {
        let _ = self.ledger.set(ledger);
    }

    /// Attached runtime [`BlobLedger`], if initialized.
    pub fn ledger_arc(&self) -> Option<Arc<dyn BlobLedger>> {
        self.ledger.get().cloned()
    }

    /// Verify that every `blob_id` referenced in an instance's inputs is still
    /// present and readable for `tenant_id` before starting a replay.
    pub async fn verify_blobs_available_for_replay(
        &self,
        tenant_id: &str,
        blob_ids: &[String],
    ) -> Result<(), BlobServiceError> {
        if blob_ids.is_empty() {
            return Ok(());
        }
        let ledger = self.ledger()?;
        for blob_id in blob_ids {
            let record = scoped(tenant_id, ledger.get_blob(tenant_id, blob_id)).await?;
            match record {
                Some(r) if matches!(r.state, BlobState::Ready | BlobState::Pinned) => {}
                Some(r) => {
                    return Err(BlobServiceError::Invalid {
                        code: "BLOB_EXPIRED".into(),
                        message: format!(
                            "BLOB_EXPIRED: referenced blob '{blob_id}' is in state '{}' and cannot be replayed",
                            r.state.as_str()
                        ),
                    });
                }
                None => {
                    return Err(BlobServiceError::Invalid {
                        code: "BLOB_EXPIRED".into(),
                        message: format!(
                            "BLOB_EXPIRED: referenced blob '{blob_id}' is expired or missing and cannot be replayed"
                        ),
                    });
                }
            }
        }
        Ok(())
    }

    pub fn scratch_store(&self) -> &Arc<dyn BlobStore> {
        &self.scratch_store
    }

    pub fn quota(&self) -> BlobQuotaConfig {
        self.quota
    }

    pub fn ledger(&self) -> Result<&Arc<dyn BlobLedger>, BlobServiceError> {
        self.ledger
            .get()
            .ok_or_else(|| BlobServiceError::Unavailable {
                message: "blob ledger is not bound (runtime database unavailable)".into(),
            })
    }

    // ------------------------------------------------------------------
    // Workspace Tier 1 / Tier 2 configuration (`tenant_blob_config`)
    // ------------------------------------------------------------------

    pub async fn get_tenant_blob_config(
        &self,
        tenant_id: &str,
    ) -> Result<TenantBlobConfigDto, BlobServiceError> {
        let Some(pool) = &self.server_pool else {
            return Ok(TenantBlobConfigDto::default());
        };
        type TenantBlobConfigRow = (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
        );
        let row: Option<TenantBlobConfigRow> = scoped(tenant_id, async {
            sqlx::query_as(
                "SELECT storage_mode, connection_id, bucket, prefix, ttl_policy \
                     FROM tenant_blob_config WHERE tenant_id = $1",
            )
            .bind(tenant_id)
            .fetch_optional(pool)
            .await
        })
        .await
        .map_err(|e| BlobServiceError::Unavailable {
            message: format!("failed to read tenant_blob_config: {e}"),
        })?;
        Ok(match row {
            Some((storage_mode, connection_id, bucket, prefix, ttl_policy)) => {
                TenantBlobConfigDto {
                    storage_mode,
                    connection_id,
                    bucket,
                    prefix,
                    ttl_policy,
                }
            }
            None => TenantBlobConfigDto::default(),
        })
    }

    pub async fn put_tenant_blob_config(
        &self,
        tenant_id: &str,
        config: TenantBlobConfigDto,
    ) -> Result<TenantBlobConfigDto, BlobServiceError> {
        let pool = self
            .server_pool
            .as_ref()
            .ok_or_else(|| BlobServiceError::Unavailable {
                message: "server database unavailable for tenant_blob_config".into(),
            })?;

        if !matches!(
            config.storage_mode.as_str(),
            "platform_scratch" | "byo_connection"
        ) {
            return Err(BlobServiceError::Invalid {
                code: "BLOB_CONFIG_INVALID".into(),
                message: "storageMode must be 'platform_scratch' or 'byo_connection'".into(),
            });
        }
        if !matches!(config.ttl_policy.as_str(), "ephemeral" | "retain") {
            return Err(BlobServiceError::Invalid {
                code: "BLOB_CONFIG_INVALID".into(),
                message: "ttlPolicy must be 'ephemeral' or 'retain'".into(),
            });
        }
        if config.storage_mode == "byo_connection" {
            let conn_id = config
                .connection_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| BlobServiceError::Invalid {
                    code: "BLOB_CONFIG_INVALID".into(),
                    message: "byo_connection requires connectionId".into(),
                })?;
            let bucket = config
                .bucket
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| BlobServiceError::Invalid {
                    code: "BLOB_CONFIG_INVALID".into(),
                    message: "byo_connection requires bucket/container name".into(),
                })?;
            // Validate connection exists in tenant and is a supported storage integration.
            let _ = self
                .resolve_storage_connection(tenant_id, conn_id, bucket, "probe")
                .await?;
        }

        scoped(tenant_id, async {
            sqlx::query(
                "INSERT INTO tenant_blob_config \
                     (tenant_id, storage_mode, connection_id, bucket, prefix, ttl_policy, updated_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, NOW()) \
                 ON CONFLICT (tenant_id) DO UPDATE SET \
                     storage_mode = EXCLUDED.storage_mode, \
                     connection_id = EXCLUDED.connection_id, \
                     bucket = EXCLUDED.bucket, \
                     prefix = EXCLUDED.prefix, \
                     ttl_policy = EXCLUDED.ttl_policy, \
                     updated_at = NOW()",
            )
            .bind(tenant_id)
            .bind(&config.storage_mode)
            .bind(&config.connection_id)
            .bind(&config.bucket)
            .bind(&config.prefix)
            .bind(&config.ttl_policy)
            .execute(pool)
            .await
        })
        .await
        .map_err(|e| BlobServiceError::Unavailable {
            message: format!("failed to save tenant_blob_config: {e}"),
        })?;

        Ok(config)
    }

    /// Resolve a tenant's sealed storage connection (`s3_compatible`, `aws_credentials`,
    /// `azure_blob_storage`, or `gcs`) to its outbound HTTP target.
    async fn resolve_storage_connection(
        &self,
        tenant_id: &str,
        connection_id: &str,
        bucket: &str,
        key: &str,
    ) -> Result<ResolvedByoTarget, BlobServiceError> {
        let conn = self
            .connections
            .get_with_parameters(connection_id, tenant_id)
            .await
            .map_err(|e| BlobServiceError::Unavailable {
                message: format!("storage connection lookup failed: {e}"),
            })?
            .ok_or_else(|| BlobServiceError::Forbidden {
                message: format!("storage connection '{connection_id}' not found in tenant"),
            })?;

        let integration_id = conn.integration_id.as_deref().unwrap_or("").to_owned();
        let encoded_path = s3_object_path(bucket, key);
        match integration_id.as_str() {
            "s3_compatible" => Ok(ResolvedByoTarget {
                connection_id: conn.id,
                integration_id,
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
                            .and_then(Value::as_str)
                    })
                    .unwrap_or("us-east-1");
                Ok(ResolvedByoTarget {
                    connection_id: conn.id,
                    integration_id,
                    object_url: format!("https://s3.{region}.amazonaws.com{encoded_path}"),
                    aws_service: Some("s3".into()),
                })
            }
            "azure_blob_storage" => Ok(ResolvedByoTarget {
                connection_id: conn.id,
                integration_id,
                object_url: encoded_path,
                aws_service: None,
            }),
            "gcs" => Ok(ResolvedByoTarget {
                connection_id: conn.id,
                integration_id,
                object_url: encoded_path,
                aws_service: None,
            }),
            other => Err(BlobServiceError::Invalid {
                code: "BLOB_UNSUPPORTED_STORAGE".into(),
                message: format!(
                    "connection '{connection_id}' has unsupported storage type '{other}'; \
                     expected 's3_compatible', 'aws_credentials', 'azure_blob_storage', or 'gcs'"
                ),
            }),
        }
    }

    async fn resolve_target_for_new_blob(
        &self,
        tenant_id: &str,
        blob_id: &str,
    ) -> Result<(BlobStorageKind, Option<String>, Option<String>, String), BlobServiceError> {
        let cfg = self.get_tenant_blob_config(tenant_id).await?;
        if cfg.storage_mode == "byo_connection"
            && let (Some(conn_id), Some(bucket)) = (cfg.connection_id, cfg.bucket)
        {
            let prefix = cfg
                .prefix
                .as_deref()
                .map(|p| p.trim_matches('/'))
                .filter(|p| !p.is_empty());
            let key = match prefix {
                Some(p) => format!("{p}/{blob_id}"),
                None => format!("runtara-blobs/{blob_id}"),
            };
            return Ok((
                BlobStorageKind::ByoConnection,
                Some(conn_id),
                Some(bucket),
                key,
            ));
        }
        let key = blob_object_key(tenant_id, blob_id)?;
        Ok((BlobStorageKind::PlatformScratch, None, None, key))
    }

    // ------------------------------------------------------------------
    // Internal storage read/write dispatch (Tier 1 scratch & Tier 2 BYO)
    // ------------------------------------------------------------------

    async fn write_stream_for_record(
        &self,
        record: &BlobRecord,
        stream: BoxStream<'static, Result<Bytes, std::io::Error>>,
        max_bytes: u64,
    ) -> Result<runtara_blobs::BlobWriteResult, BlobServiceError> {
        match record.storage_kind {
            BlobStorageKind::PlatformScratch => Ok(self
                .scratch_store
                .put_stream(&record.object_key, stream, max_bytes)
                .await?),
            BlobStorageKind::ByoConnection => {
                let conn_id = record.connection_id.as_deref().ok_or_else(|| {
                    BlobServiceError::Unavailable {
                        message: "byo_connection blob missing connection_id".into(),
                    }
                })?;
                let bucket =
                    record
                        .bucket
                        .as_deref()
                        .ok_or_else(|| BlobServiceError::Unavailable {
                            message: "byo_connection blob missing bucket".into(),
                        })?;
                let target = self
                    .resolve_storage_connection(
                        &record.tenant_id,
                        conn_id,
                        bucket,
                        &record.object_key,
                    )
                    .await?;
                let (size_bytes, sha256, _etag) = self
                    .upload_stream_to_byo(
                        &record.tenant_id,
                        record.instance_id.as_deref(),
                        &target,
                        &record.content_type,
                        stream,
                        max_bytes,
                    )
                    .await?;
                Ok(runtara_blobs::BlobWriteResult { size_bytes, sha256 })
            }
        }
    }

    async fn read_stream_for_record(
        &self,
        record: &BlobRecord,
    ) -> Result<BoxStream<'static, Result<Bytes, BlobStoreError>>, BlobServiceError> {
        match record.storage_kind {
            BlobStorageKind::PlatformScratch => Ok(self
                .scratch_store
                .get_stream(&record.object_key, record.sha256.clone())
                .await?),
            BlobStorageKind::ByoConnection => {
                let conn_id = record.connection_id.as_deref().ok_or_else(|| {
                    BlobServiceError::Unavailable {
                        message: "byo_connection blob missing connection_id".into(),
                    }
                })?;
                let bucket =
                    record
                        .bucket
                        .as_deref()
                        .ok_or_else(|| BlobServiceError::Unavailable {
                            message: "byo_connection blob missing bucket".into(),
                        })?;
                let target = self
                    .resolve_storage_connection(
                        &record.tenant_id,
                        conn_id,
                        bucket,
                        &record.object_key,
                    )
                    .await?;
                let streamed = self
                    .outbound_http
                    .request_streamed(
                        &OutboundContext {
                            tenant_id: record.tenant_id.clone(),
                            instance_id: record.instance_id.clone(),
                        },
                        RequestOptions {
                            destination: Destination::Connection(ConnectionDestination {
                                connection_id: target.connection_id,
                                url: target.object_url,
                                endpoint: None,
                                ai_provider: None,
                                aws_service: target.aws_service,
                            }),
                            method: "GET".into(),
                            headers: vec![],
                            body: None,
                            timeout_ms: Some(STORAGE_PART_TIMEOUT_MS),
                            max_response_bytes: None,
                        },
                    )
                    .await
                    .map_err(|e| BlobServiceError::Unavailable {
                        message: format!("BYO storage download failed: {}", e.message),
                    })?;
                if !(200..300).contains(&streamed.status) {
                    return Err(BlobServiceError::NotFound {
                        message: format!("BYO storage returned HTTP {}", streamed.status),
                    });
                }
                let raw = streamed
                    .body
                    .into_data_stream()
                    .map_err(|e| BlobStoreError::Store(format!("BYO storage stream error: {e}")));
                let expected = record.sha256.clone();
                let verified = futures::stream::try_unfold(
                    (raw, Sha256::new(), expected),
                    |(mut inner, mut hasher, expected)| async move {
                        match inner.next().await {
                            Some(Ok(chunk)) => {
                                hasher.update(&chunk);
                                Ok(Some((chunk, (inner, hasher, expected))))
                            }
                            Some(Err(err)) => Err(err),
                            None => {
                                if let Some(exp) = expected {
                                    let actual = format!("{:x}", hasher.finalize());
                                    if actual != exp {
                                        return Err(BlobStoreError::Corrupt {
                                            expected: exp,
                                            actual,
                                        });
                                    }
                                }
                                Ok(None)
                            }
                        }
                    },
                );
                Ok(verified.boxed())
            }
        }
    }

    async fn read_bytes_for_record(
        &self,
        record: &BlobRecord,
        max_bytes: u64,
    ) -> Result<Bytes, BlobServiceError> {
        let mut stream = self.read_stream_for_record(record).await?;
        let mut buf = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            if (buf.len() as u64).saturating_add(chunk.len() as u64) > max_bytes {
                return Err(BlobServiceError::QuotaExceeded {
                    message: format!("blob exceeds {max_bytes}-byte read limit"),
                });
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(Bytes::from(buf))
    }

    async fn delete_object_for_record(&self, record: &BlobRecord) -> Result<(), BlobServiceError> {
        match record.storage_kind {
            BlobStorageKind::PlatformScratch => {
                self.scratch_store.delete(&record.object_key).await?;
                Ok(())
            }
            BlobStorageKind::ByoConnection => {
                let (Some(conn_id), Some(bucket)) =
                    (record.connection_id.as_deref(), record.bucket.as_deref())
                else {
                    return Ok(());
                };
                let target = self
                    .resolve_storage_connection(
                        &record.tenant_id,
                        conn_id,
                        bucket,
                        &record.object_key,
                    )
                    .await?;
                let _ = self
                    .outbound_http
                    .request(
                        &OutboundContext {
                            tenant_id: record.tenant_id.clone(),
                            instance_id: None,
                        },
                        RequestOptions {
                            destination: Destination::Connection(ConnectionDestination {
                                connection_id: target.connection_id,
                                url: target.object_url,
                                endpoint: None,
                                ai_provider: None,
                                aws_service: target.aws_service,
                            }),
                            method: "DELETE".into(),
                            headers: vec![],
                            body: None,
                            timeout_ms: Some(STORAGE_PART_TIMEOUT_MS),
                            max_response_bytes: Some(64 * 1024),
                        },
                    )
                    .await;
                Ok(())
            }
        }
    }

    /// Stream bytes to an S3-compatible / AWS / Azure / GCS target using single PUT
    /// for ≤ 5 MiB or S3 multipart upload (5 MiB parts) for larger S3 objects.
    async fn upload_stream_to_byo(
        &self,
        tenant_id: &str,
        instance_id: Option<&str>,
        target: &ResolvedByoTarget,
        content_type: &str,
        mut stream: BoxStream<'static, Result<Bytes, std::io::Error>>,
        max_bytes: u64,
    ) -> Result<(u64, String, Option<String>), BlobServiceError> {
        let ctx = OutboundContext {
            tenant_id: tenant_id.to_owned(),
            instance_id: instance_id.map(str::to_owned),
        };
        let mut hasher = Sha256::new();
        let mut total: u64 = 0;
        let mut buffer = Vec::new();
        let mut upload_id: Option<String> = None;
        let mut parts: Vec<(u32, String)> = Vec::new();
        let supports_s3_multipart = matches!(
            target.integration_id.as_str(),
            "s3_compatible" | "aws_credentials"
        );

        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res.map_err(|e| BlobServiceError::Unavailable {
                message: format!("stream read failed: {e}"),
            })?;
            if chunk.is_empty() {
                continue;
            }
            total = total.saturating_add(chunk.len() as u64);
            if total > max_bytes {
                if let Some(uid) = upload_id.take() {
                    self.abort_s3_multipart(&ctx, target, &uid).await;
                }
                return Err(BlobServiceError::QuotaExceeded {
                    message: format!("BLOB_QUOTA_EXCEEDED: stream exceeds {max_bytes} bytes"),
                });
            }
            hasher.update(&chunk);
            buffer.extend_from_slice(&chunk);

            if supports_s3_multipart && buffer.len() >= S3_MULTIPART_PART_SIZE {
                if upload_id.is_none() {
                    upload_id = Some(
                        self.initiate_s3_multipart(&ctx, target, content_type)
                            .await?,
                    );
                }
                let uid = upload_id.as_deref().unwrap();
                while buffer.len() >= S3_MULTIPART_PART_SIZE {
                    let part_data: Vec<u8> = buffer.drain(..S3_MULTIPART_PART_SIZE).collect();
                    let part_num = (parts.len() + 1) as u32;
                    match self
                        .upload_s3_part(&ctx, target, uid, part_num, part_data)
                        .await
                    {
                        Ok(etag) => parts.push((part_num, etag)),
                        Err(err) => {
                            self.abort_s3_multipart(&ctx, target, uid).await;
                            return Err(err);
                        }
                    }
                }
            }
        }

        let sha256 = format!("{:x}", hasher.finalize());
        if let Some(uid) = upload_id {
            if !buffer.is_empty() {
                let part_num = (parts.len() + 1) as u32;
                let part_data = std::mem::take(&mut buffer);
                match self
                    .upload_s3_part(&ctx, target, &uid, part_num, part_data)
                    .await
                {
                    Ok(etag) => parts.push((part_num, etag)),
                    Err(err) => {
                        self.abort_s3_multipart(&ctx, target, &uid).await;
                        return Err(err);
                    }
                }
            }
            let etag = self
                .complete_s3_multipart(&ctx, target, &uid, &parts)
                .await?;
            return Ok((total, sha256, etag));
        }

        // Single-shot PUT
        let mut headers = vec![("Content-Type".into(), content_type.to_owned())];
        if target.integration_id == "azure_blob_storage" {
            headers.push(("x-ms-blob-type".into(), "BlockBlob".into()));
        }
        let resp = self
            .outbound_http
            .request(
                &ctx,
                RequestOptions {
                    destination: Destination::Connection(ConnectionDestination {
                        connection_id: target.connection_id.clone(),
                        url: target.object_url.clone(),
                        endpoint: None,
                        ai_provider: None,
                        aws_service: target.aws_service.clone(),
                    }),
                    method: "PUT".into(),
                    headers,
                    body: Some(buffer),
                    timeout_ms: Some(STORAGE_PART_TIMEOUT_MS),
                    max_response_bytes: Some(256 * 1024),
                },
            )
            .await
            .map_err(|e| BlobServiceError::Unavailable {
                message: format!("storage PUT failed: {}", e.message),
            })?;
        if !(200..300).contains(&resp.status) {
            return Err(BlobServiceError::Unavailable {
                message: format!("storage PUT returned HTTP {}", resp.status),
            });
        }
        let etag = resp
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("etag"))
            .map(|(_, v)| v.trim_matches('"').to_owned());
        Ok((total, sha256, etag))
    }

    async fn initiate_s3_multipart(
        &self,
        ctx: &OutboundContext,
        target: &ResolvedByoTarget,
        content_type: &str,
    ) -> Result<String, BlobServiceError> {
        let resp = self
            .outbound_http
            .request(
                ctx,
                RequestOptions {
                    destination: Destination::Connection(ConnectionDestination {
                        connection_id: target.connection_id.clone(),
                        url: format!("{}?uploads=", target.object_url),
                        endpoint: None,
                        ai_provider: None,
                        aws_service: target.aws_service.clone(),
                    }),
                    method: "POST".into(),
                    headers: vec![("Content-Type".into(), content_type.to_owned())],
                    body: None,
                    timeout_ms: Some(STORAGE_PART_TIMEOUT_MS),
                    max_response_bytes: Some(256 * 1024),
                },
            )
            .await
            .map_err(|e| BlobServiceError::Unavailable {
                message: format!("S3 CreateMultipartUpload failed: {}", e.message),
            })?;
        if !(200..300).contains(&resp.status) {
            return Err(BlobServiceError::Unavailable {
                message: format!("S3 CreateMultipartUpload returned HTTP {}", resp.status),
            });
        }
        let xml = String::from_utf8_lossy(&resp.body);
        extract_xml_tag(&xml, "UploadId").ok_or_else(|| BlobServiceError::Unavailable {
            message: "S3 CreateMultipartUpload response missing <UploadId>".into(),
        })
    }

    async fn upload_s3_part(
        &self,
        ctx: &OutboundContext,
        target: &ResolvedByoTarget,
        upload_id: &str,
        part_number: u32,
        part_data: Vec<u8>,
    ) -> Result<String, BlobServiceError> {
        let resp = self
            .outbound_http
            .request(
                ctx,
                RequestOptions {
                    destination: Destination::Connection(ConnectionDestination {
                        connection_id: target.connection_id.clone(),
                        url: format!(
                            "{}?partNumber={part_number}&uploadId={}",
                            target.object_url,
                            urlencoding::encode(upload_id)
                        ),
                        endpoint: None,
                        ai_provider: None,
                        aws_service: target.aws_service.clone(),
                    }),
                    method: "PUT".into(),
                    headers: vec![],
                    body: Some(part_data),
                    timeout_ms: Some(STORAGE_PART_TIMEOUT_MS),
                    max_response_bytes: Some(64 * 1024),
                },
            )
            .await
            .map_err(|e| BlobServiceError::Unavailable {
                message: format!("S3 UploadPart {part_number} failed: {}", e.message),
            })?;
        if !(200..300).contains(&resp.status) {
            return Err(BlobServiceError::Unavailable {
                message: format!("S3 UploadPart {part_number} returned HTTP {}", resp.status),
            });
        }
        resp.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("etag"))
            .map(|(_, v)| v.trim_matches('"').to_owned())
            .ok_or_else(|| BlobServiceError::Unavailable {
                message: format!("S3 UploadPart {part_number} response missing ETag"),
            })
    }

    async fn complete_s3_multipart(
        &self,
        ctx: &OutboundContext,
        target: &ResolvedByoTarget,
        upload_id: &str,
        parts: &[(u32, String)],
    ) -> Result<Option<String>, BlobServiceError> {
        let mut xml = String::from("<CompleteMultipartUpload>");
        for (num, etag) in parts {
            xml.push_str(&format!(
                "<Part><PartNumber>{num}</PartNumber><ETag>\"{etag}\"</ETag></Part>"
            ));
        }
        xml.push_str("</CompleteMultipartUpload>");
        let resp = self
            .outbound_http
            .request(
                ctx,
                RequestOptions {
                    destination: Destination::Connection(ConnectionDestination {
                        connection_id: target.connection_id.clone(),
                        url: format!(
                            "{}?uploadId={}",
                            target.object_url,
                            urlencoding::encode(upload_id)
                        ),
                        endpoint: None,
                        ai_provider: None,
                        aws_service: target.aws_service.clone(),
                    }),
                    method: "POST".into(),
                    headers: vec![("Content-Type".into(), "application/xml".into())],
                    body: Some(xml.into_bytes()),
                    timeout_ms: Some(STORAGE_PART_TIMEOUT_MS),
                    max_response_bytes: Some(256 * 1024),
                },
            )
            .await
            .map_err(|e| BlobServiceError::Unavailable {
                message: format!("S3 CompleteMultipartUpload failed: {}", e.message),
            })?;
        if !(200..300).contains(&resp.status) {
            return Err(BlobServiceError::Unavailable {
                message: format!("S3 CompleteMultipartUpload returned HTTP {}", resp.status),
            });
        }
        let body = String::from_utf8_lossy(&resp.body);
        Ok(extract_xml_tag(&body, "ETag").map(|s| s.trim_matches('"').to_owned()))
    }

    async fn abort_s3_multipart(
        &self,
        ctx: &OutboundContext,
        target: &ResolvedByoTarget,
        upload_id: &str,
    ) {
        let _ = self
            .outbound_http
            .request(
                ctx,
                RequestOptions {
                    destination: Destination::Connection(ConnectionDestination {
                        connection_id: target.connection_id.clone(),
                        url: format!(
                            "{}?uploadId={}",
                            target.object_url,
                            urlencoding::encode(upload_id)
                        ),
                        endpoint: None,
                        ai_provider: None,
                        aws_service: target.aws_service.clone(),
                    }),
                    method: "DELETE".into(),
                    headers: vec![],
                    body: None,
                    timeout_ms: Some(30_000),
                    max_response_bytes: Some(64 * 1024),
                },
            )
            .await;
    }

    // ------------------------------------------------------------------
    // Public API / Engine methods (Direct Upload, Intake Offload, Previews)
    // ------------------------------------------------------------------

    pub async fn init_blob_upload(
        &self,
        tenant_id: &str,
        req: BlobUploadInitRequest,
    ) -> Result<BlobUploadInitResponse, BlobServiceError> {
        let ledger = self.ledger()?;
        let declared = req.size_bytes.unwrap_or(0);
        if declared > self.quota.max_file_bytes {
            return Err(BlobServiceError::QuotaExceeded {
                message: format!(
                    "BLOB_QUOTA_EXCEEDED: sizeBytes {declared} exceeds max_file_bytes ({})",
                    self.quota.max_file_bytes
                ),
            });
        }

        let blob_id = new_blob_id();
        let (storage_kind, connection_id, bucket, object_key) = self
            .resolve_target_for_new_blob(tenant_id, &blob_id)
            .await?;
        let expires_at =
            Utc::now() + chrono::Duration::seconds(self.quota.uploading_ttl_seconds as i64);

        let reserve_req = BlobReserveRequest {
            blob_id: blob_id.clone(),
            tenant_id: tenant_id.to_owned(),
            instance_id: None,
            storage_kind,
            connection_id,
            bucket,
            object_key,
            filename: req.filename,
            content_type: req.content_type,
            reserved_bytes: declared,
            source_kind: BlobSourceKind::DirectUpload,
            idempotency_key: req.idempotency_key,
            expires_at,
        };

        let reserved = scoped(tenant_id, ledger.reserve_blob(&reserve_req, &self.quota)).await?;
        match reserved {
            BlobReserveOutcome::Reserved(r) => {
                // Direct presigned PUT requires exact Content-Length bound on the signature;
                // object_store::Signer does not emit Content-Length-bound S3 PUT URLs, so we
                // safely route uploads through `PUT /api/runtime/blobs/{blobId}/content`
                // (streaming mTLS `api` -> `engine` with DefaultBodyLimit::disable()).
                Ok(BlobUploadInitResponse {
                    blob_id: r.blob_id.clone(),
                    upload_mode: "engine_proxy".into(),
                    upload_url: Some(format!("/api/runtime/blobs/{}/content", r.blob_id)),
                    max_bytes: self.quota.max_file_bytes,
                    expires_at: r.expires_at,
                    already_ready: false,
                    blob_ref: None,
                })
            }
            BlobReserveOutcome::ExistingReady(r) => Ok(BlobUploadInitResponse {
                blob_id: r.blob_id.clone(),
                upload_mode: "already_ready".into(),
                upload_url: None,
                max_bytes: self.quota.max_file_bytes,
                expires_at: r.expires_at,
                already_ready: true,
                blob_ref: Some(r.to_blob_ref()),
            }),
        }
    }

    pub async fn stream_blob_upload(
        &self,
        tenant_id: &str,
        blob_id: &str,
        body: Body,
    ) -> Result<runtara_blobs::BlobWriteResult, BlobServiceError> {
        validate_blob_id(blob_id).map_err(|m| BlobServiceError::Invalid {
            code: "BLOB_INVALID_ID".into(),
            message: m,
        })?;
        let ledger = self.ledger()?;
        let record = scoped(tenant_id, ledger.get_blob(tenant_id, blob_id))
            .await?
            .ok_or_else(|| BlobServiceError::NotFound {
                message: format!("blob {blob_id} not found"),
            })?;
        if record.state != BlobState::Uploading {
            return Err(BlobServiceError::Invalid {
                code: "BLOB_INVALID_STATE".into(),
                message: format!("blob {blob_id} is in state {}", record.state.as_str()),
            });
        }

        let effective_max = if record.size_bytes > 0 {
            record.size_bytes.min(self.quota.max_file_bytes)
        } else {
            self.quota.max_file_bytes
        };
        let stream = body
            .into_data_stream()
            .map_err(|e| std::io::Error::other(e.to_string()))
            .boxed();

        match self
            .write_stream_for_record(&record, stream, effective_max)
            .await
        {
            Ok(write) => Ok(write),
            Err(err) => {
                let _ = self.delete_object_for_record(&record).await;
                let _ = scoped(tenant_id, ledger.abort_blob(tenant_id, blob_id)).await;
                Err(err)
            }
        }
    }

    pub async fn commit_blob_upload(
        &self,
        tenant_id: &str,
        blob_id: &str,
    ) -> Result<BlobRef, BlobServiceError> {
        validate_blob_id(blob_id).map_err(|m| BlobServiceError::Invalid {
            code: "BLOB_INVALID_ID".into(),
            message: m,
        })?;
        let ledger = self.ledger()?;
        let record = scoped(tenant_id, ledger.get_blob(tenant_id, blob_id))
            .await?
            .ok_or_else(|| BlobServiceError::NotFound {
                message: format!("blob {blob_id} not found"),
            })?;
        if record.state == BlobState::Ready || record.state == BlobState::Pinned {
            return Ok(record.to_blob_ref());
        }
        if record.state != BlobState::Uploading {
            return Err(BlobServiceError::Invalid {
                code: "BLOB_INVALID_STATE".into(),
                message: format!(
                    "blob {blob_id} cannot commit from {}",
                    record.state.as_str()
                ),
            });
        }

        // Verify HEAD + streaming SHA-256 and defend against client size under-declaration.
        let write_info = match record.storage_kind {
            BlobStorageKind::PlatformScratch => {
                let head = self
                    .scratch_store
                    .head(&record.object_key)
                    .await?
                    .ok_or_else(|| BlobServiceError::NotFound {
                        message: format!("blob {blob_id} object has not been uploaded"),
                    })?;
                if head.size_bytes > self.quota.max_file_bytes
                    || (record.size_bytes > 0 && head.size_bytes != record.size_bytes)
                {
                    let _ = self.delete_object_for_record(&record).await;
                    let _ = scoped(tenant_id, ledger.abort_blob(tenant_id, blob_id)).await;
                    return Err(BlobServiceError::QuotaExceeded {
                        message: format!(
                            "BLOB_QUOTA_EXCEEDED: uploaded size {} mismatches declared {} or exceeds limit {}",
                            head.size_bytes, record.size_bytes, self.quota.max_file_bytes
                        ),
                    });
                }
                self.scratch_store
                    .hash_object(&record.object_key, self.quota.max_file_bytes)
                    .await?
            }
            BlobStorageKind::ByoConnection => {
                let mut stream = self.read_stream_for_record(&record).await?;
                let mut hasher = Sha256::new();
                let mut total = 0u64;
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk?;
                    total = total.saturating_add(chunk.len() as u64);
                    if total > self.quota.max_file_bytes {
                        let _ = self.delete_object_for_record(&record).await;
                        let _ = scoped(tenant_id, ledger.abort_blob(tenant_id, blob_id)).await;
                        return Err(BlobServiceError::QuotaExceeded {
                            message: format!(
                                "BLOB_QUOTA_EXCEEDED: uploaded size exceeds {}",
                                self.quota.max_file_bytes
                            ),
                        });
                    }
                    hasher.update(&chunk);
                }
                if record.size_bytes > 0 && total != record.size_bytes {
                    let _ = self.delete_object_for_record(&record).await;
                    let _ = scoped(tenant_id, ledger.abort_blob(tenant_id, blob_id)).await;
                    return Err(BlobServiceError::QuotaExceeded {
                        message: format!(
                            "BLOB_QUOTA_EXCEEDED: uploaded size {total} mismatches declared {}",
                            record.size_bytes
                        ),
                    });
                }
                runtara_blobs::BlobWriteResult {
                    size_bytes: total,
                    sha256: format!("{:x}", hasher.finalize()),
                }
            }
        };

        let expires_at =
            Utc::now() + chrono::Duration::seconds(self.quota.pre_launch_ttl_seconds as i64);
        let committed = scoped(
            tenant_id,
            ledger.commit_blob(
                &BlobCommitRequest {
                    tenant_id: tenant_id.to_owned(),
                    blob_id: blob_id.to_owned(),
                    actual_size_bytes: write_info.size_bytes,
                    sha256: write_info.sha256,
                    expires_at,
                    object_key: None,
                },
                &self.quota,
            ),
        )
        .await;

        match committed {
            Ok(rec) => Ok(rec.to_blob_ref()),
            Err(err) => {
                let _ = self.delete_object_for_record(&record).await;
                let _ = scoped(tenant_id, ledger.abort_blob(tenant_id, blob_id)).await;
                Err(err.into())
            }
        }
    }

    pub async fn get_blob_meta(
        &self,
        tenant_id: &str,
        blob_id: &str,
    ) -> Result<BlobRef, BlobServiceError> {
        validate_blob_id(blob_id).map_err(|m| BlobServiceError::Invalid {
            code: "BLOB_INVALID_ID".into(),
            message: m,
        })?;
        let ledger = self.ledger()?;
        let record = scoped(tenant_id, ledger.get_blob(tenant_id, blob_id))
            .await?
            .filter(|r| r.state.is_readable())
            .ok_or_else(|| BlobServiceError::NotFound {
                message: format!("blob {blob_id} not found or expired"),
            })?;
        Ok(record.to_blob_ref())
    }

    /// Offload a webhook/intake payload or attachment into `BlobStore` with
    /// `instance_id = NULL` and short pre-launch TTL (bound to `instance_id` at launch).
    pub async fn offload_intake_bytes(
        &self,
        tenant_id: &str,
        filename: Option<String>,
        content_type: String,
        bytes: Bytes,
    ) -> Result<BlobRef, BlobServiceError> {
        let stream =
            futures::stream::once(async move { Ok::<Bytes, std::io::Error>(bytes) }).boxed();
        self.offload_intake_stream(tenant_id, filename, content_type, stream)
            .await
    }

    pub async fn offload_intake_stream(
        &self,
        tenant_id: &str,
        filename: Option<String>,
        content_type: String,
        stream: BoxStream<'static, Result<Bytes, std::io::Error>>,
    ) -> Result<BlobRef, BlobServiceError> {
        let ledger = self.ledger()?;
        let blob_id = new_blob_id();
        let (storage_kind, connection_id, bucket, object_key) = self
            .resolve_target_for_new_blob(tenant_id, &blob_id)
            .await?;
        let now = Utc::now();
        let reserve_req = BlobReserveRequest {
            blob_id: blob_id.clone(),
            tenant_id: tenant_id.to_owned(),
            instance_id: None,
            storage_kind,
            connection_id,
            bucket,
            object_key,
            filename,
            content_type,
            reserved_bytes: 0,
            source_kind: BlobSourceKind::WebhookIntake,
            idempotency_key: None,
            expires_at: now + chrono::Duration::seconds(self.quota.uploading_ttl_seconds as i64),
        };
        let BlobReserveOutcome::Reserved(record) =
            scoped(tenant_id, ledger.reserve_blob(&reserve_req, &self.quota)).await?
        else {
            unreachable!("intake reserve has no idempotency key");
        };

        let write = match self
            .write_stream_for_record(&record, stream, self.quota.max_file_bytes)
            .await
        {
            Ok(w) => w,
            Err(err) => {
                let _ = self.delete_object_for_record(&record).await;
                let _ = scoped(tenant_id, ledger.abort_blob(tenant_id, &blob_id)).await;
                return Err(err);
            }
        };

        let committed = scoped(
            tenant_id,
            ledger.commit_blob(
                &BlobCommitRequest {
                    tenant_id: tenant_id.to_owned(),
                    blob_id: blob_id.clone(),
                    actual_size_bytes: write.size_bytes,
                    sha256: write.sha256,
                    expires_at: now
                        + chrono::Duration::seconds(self.quota.pre_launch_ttl_seconds as i64),
                    object_key: None,
                },
                &self.quota,
            ),
        )
        .await;
        match committed {
            Ok(rec) => Ok(rec.to_blob_ref()),
            Err(err) => {
                let _ = self.delete_object_for_record(&record).await;
                let _ = scoped(tenant_id, ledger.abort_blob(tenant_id, &blob_id)).await;
                Err(err.into())
            }
        }
    }

    // ------------------------------------------------------------------
    // Safe Preview Tokens & Separate-Origin Preview Stream
    // ------------------------------------------------------------------

    fn sign_preview_token(&self, claims: &PreviewTokenClaims) -> Result<String, BlobServiceError> {
        let payload = serde_json::to_vec(claims).map_err(|e| BlobServiceError::Unavailable {
            message: format!("preview token encode failed: {e}"),
        })?;
        let mut mac = HmacSha256::new_from_slice(&self.preview_secret).map_err(|e| {
            BlobServiceError::Unavailable {
                message: format!("preview token hmac init failed: {e}"),
            }
        })?;
        mac.update(&payload);
        let sig = mac.finalize().into_bytes();
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        Ok(format!("{}.{}", b64.encode(&payload), b64.encode(sig)))
    }

    fn verify_preview_token(&self, token: &str) -> Result<PreviewTokenClaims, BlobServiceError> {
        let (payload_b64, sig_b64) =
            token
                .split_once('.')
                .ok_or_else(|| BlobServiceError::Forbidden {
                    message: "invalid preview token format".into(),
                })?;
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let payload =
            b64.decode(payload_b64.as_bytes())
                .map_err(|_| BlobServiceError::Forbidden {
                    message: "invalid preview token payload".into(),
                })?;
        let sig = b64
            .decode(sig_b64.as_bytes())
            .map_err(|_| BlobServiceError::Forbidden {
                message: "invalid preview token signature".into(),
            })?;
        let mut mac = HmacSha256::new_from_slice(&self.preview_secret).map_err(|e| {
            BlobServiceError::Unavailable {
                message: format!("preview token hmac init failed: {e}"),
            }
        })?;
        mac.update(&payload);
        mac.verify_slice(&sig)
            .map_err(|_| BlobServiceError::Forbidden {
                message: "preview token signature mismatch".into(),
            })?;
        let claims: PreviewTokenClaims =
            serde_json::from_slice(&payload).map_err(|_| BlobServiceError::Forbidden {
                message: "invalid preview token claims".into(),
            })?;
        if claims.exp < Utc::now().timestamp() {
            return Err(BlobServiceError::Forbidden {
                message: "preview token expired".into(),
            });
        }
        validate_blob_id(&claims.b).map_err(|m| BlobServiceError::Invalid {
            code: "BLOB_INVALID_ID".into(),
            message: m,
        })?;
        Ok(claims)
    }

    pub async fn create_blob_preview_token(
        &self,
        tenant_id: &str,
        blob_id: &str,
    ) -> Result<BlobPreviewUrlResponse, BlobServiceError> {
        validate_blob_id(blob_id).map_err(|m| BlobServiceError::Invalid {
            code: "BLOB_INVALID_ID".into(),
            message: m,
        })?;
        let ledger = self.ledger()?;
        let record = scoped(tenant_id, ledger.get_blob(tenant_id, blob_id))
            .await?
            .filter(|r| r.state.is_readable())
            .ok_or_else(|| BlobServiceError::NotFound {
                message: format!("blob {blob_id} not found or expired"),
            })?;

        let active_mime = is_active_mime_type(&record.content_type);
        let expires_at = Utc::now() + chrono::Duration::seconds(PREVIEW_TOKEN_TTL_SECS);

        // Path 1: Safe non-active MIME on a signer-capable platform scratch store.
        if !active_mime
            && is_safe_inline_preview_mime(&record.content_type)
            && record.storage_kind == BlobStorageKind::PlatformScratch
            && self.scratch_store.supports_presign()
            && let Some(url) = self
                .scratch_store
                .presign_get(
                    &record.object_key,
                    Duration::from_secs(PREVIEW_TOKEN_TTL_SECS as u64),
                )
                .await?
        {
            return Ok(BlobPreviewUrlResponse {
                url,
                mode: "presigned_get".into(),
                expires_at,
                content_type: record.content_type,
                filename: record.filename,
                active_mime: false,
            });
        }

        // Path 2: Safe separate-origin proxy via HMAC capability token.
        let claims = PreviewTokenClaims {
            t: tenant_id.to_owned(),
            b: record.blob_id.clone(),
            exp: expires_at.timestamp(),
            n: uuid::Uuid::new_v4().to_string(),
        };
        let token = self.sign_preview_token(&claims)?;
        let url = match &self.preview_origin {
            Some(origin) => format!("{origin}/blobs/preview/{token}"),
            None => format!("/blobs/preview/{token}"),
        };
        Ok(BlobPreviewUrlResponse {
            url,
            mode: "preview_origin".into(),
            expires_at,
            content_type: record.content_type,
            filename: record.filename,
            active_mime,
        })
    }

    pub async fn open_preview_stream(
        &self,
        token: &str,
    ) -> Result<OpenedBlobPreview, BlobServiceError> {
        let claims = self.verify_preview_token(token)?;
        let ledger = self.ledger()?;
        let record = scoped(&claims.t, ledger.get_blob(&claims.t, &claims.b))
            .await?
            .filter(|r| r.state.is_readable())
            .ok_or_else(|| BlobServiceError::NotFound {
                message: format!("blob {} not found or expired", claims.b),
            })?;
        let active_mime = is_active_mime_type(&record.content_type);
        let stream = self.read_stream_for_record(&record).await?;
        Ok(OpenedBlobPreview {
            record,
            stream,
            active_mime,
        })
    }

    // ------------------------------------------------------------------
    // Helpers for SFTP Option B -> Blob bridges (`sftp_host.rs`)
    // ------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub async fn store_stream_for_run(
        &self,
        tenant_id: &str,
        instance_id: Option<&str>,
        source_kind: BlobSourceKind,
        filename: Option<String>,
        content_type: String,
        max_bytes: Option<u64>,
        idempotency_key: Option<String>,
        stream: BoxStream<'static, Result<Bytes, std::io::Error>>,
    ) -> Result<BlobRecord, BlobServiceError> {
        let ledger = self.ledger()?;
        let blob_id = new_blob_id();
        let (storage_kind, connection_id, bucket, object_key) = self
            .resolve_target_for_new_blob(tenant_id, &blob_id)
            .await?;
        let now = Utc::now();
        let reserve_req = BlobReserveRequest {
            blob_id: blob_id.clone(),
            tenant_id: tenant_id.to_owned(),
            instance_id: instance_id.map(str::to_owned),
            storage_kind,
            connection_id,
            bucket,
            object_key,
            filename,
            content_type,
            reserved_bytes: 0,
            source_kind,
            idempotency_key,
            expires_at: now + chrono::Duration::seconds(self.quota.uploading_ttl_seconds as i64),
        };
        let record = match scoped(tenant_id, ledger.reserve_blob(&reserve_req, &self.quota)).await?
        {
            BlobReserveOutcome::ExistingReady(existing) => return Ok(existing),
            BlobReserveOutcome::Reserved(r) => r,
        };

        let limit = max_bytes
            .unwrap_or(self.quota.max_file_bytes)
            .min(self.quota.max_file_bytes);
        let write = match self.write_stream_for_record(&record, stream, limit).await {
            Ok(w) => w,
            Err(err) => {
                let _ = self.delete_object_for_record(&record).await;
                let _ = scoped(tenant_id, ledger.abort_blob(tenant_id, &blob_id)).await;
                return Err(err);
            }
        };

        let expires_at = now + chrono::Duration::hours(self.quota.default_ttl_hours as i64);
        let committed = scoped(
            tenant_id,
            ledger.commit_blob(
                &BlobCommitRequest {
                    tenant_id: tenant_id.to_owned(),
                    blob_id: blob_id.clone(),
                    actual_size_bytes: write.size_bytes,
                    sha256: write.sha256,
                    expires_at,
                    object_key: None,
                },
                &self.quota,
            ),
        )
        .await;
        match committed {
            Ok(rec) => Ok(rec),
            Err(err) => {
                let _ = self.delete_object_for_record(&record).await;
                let _ = scoped(tenant_id, ledger.abort_blob(tenant_id, &blob_id)).await;
                Err(err.into())
            }
        }
    }

    pub async fn open_stream_for_run(
        &self,
        tenant_id: &str,
        blob_id: &str,
    ) -> Result<
        (
            BlobRecord,
            BoxStream<'static, Result<Bytes, BlobStoreError>>,
        ),
        BlobServiceError,
    > {
        validate_blob_id(blob_id).map_err(|m| BlobServiceError::Invalid {
            code: "BLOB_INVALID_ID".into(),
            message: m,
        })?;
        let ledger = self.ledger()?;
        let record = scoped(tenant_id, ledger.get_blob(tenant_id, blob_id))
            .await?
            .filter(|r| r.state.is_readable())
            .ok_or_else(|| BlobServiceError::NotFound {
                message: format!("blob {blob_id} not found or expired"),
            })?;
        let stream = self.read_stream_for_record(&record).await?;
        Ok((record, stream))
    }
}

fn map_destination(dest: OutboundDestination) -> Destination {
    match dest {
        OutboundDestination::Connection(c) => Destination::Connection(ConnectionDestination {
            connection_id: c.connection_id,
            url: c.url,
            endpoint: c.endpoint,
            ai_provider: c.ai_provider,
            aws_service: c.aws_service,
        }),
        OutboundDestination::Public(url) => Destination::Public(url),
    }
}

fn map_outbound_err(err: OutboundError) -> ApiError {
    ApiError::domain(&err.code, ErrorCode::Unavailable, err.message)
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(xml[start..end].to_owned())
}

#[async_trait]
impl BlobHost for NativeBlobService {
    async fn meta(&self, ctx: &BlobContext, blob_id: &str) -> Result<WireBlobRef, ApiError> {
        let blob = self.get_blob_meta(&ctx.tenant_id, blob_id).await?;
        Ok(WireBlobRef {
            blob_id: blob.blob_id,
            filename: blob.filename,
            content_type: blob.content_type,
            size_bytes: blob.size_bytes,
            sha256: blob.sha256,
        })
    }

    async fn from_http(
        &self,
        ctx: &BlobContext,
        request: BlobFromHttpRequest,
    ) -> Result<BlobFromHttpResponse, ApiError> {
        let req_body = match request.body_base64 {
            Some(b64) => Some(
                base64::engine::general_purpose::STANDARD
                    .decode(b64.as_bytes())
                    .map_err(|e| {
                        ApiError::new(ErrorCode::Invalid, format!("invalid body_base64: {e}"))
                    })?,
            ),
            None => None,
        };
        let streamed = self
            .outbound_http
            .request_streamed(
                &OutboundContext {
                    tenant_id: ctx.tenant_id.clone(),
                    instance_id: ctx.instance_id.clone(),
                },
                RequestOptions {
                    destination: map_destination(request.destination),
                    method: request.method,
                    headers: request.headers,
                    body: req_body,
                    timeout_ms: request.timeout_ms,
                    max_response_bytes: None,
                },
            )
            .await
            .map_err(map_outbound_err)?;

        let resp_ct = request
            .content_type
            .or_else(|| {
                streamed
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                    .map(|(_, v)| v.clone())
            })
            .unwrap_or_else(|| "application/octet-stream".into());

        let byte_stream = streamed
            .body
            .into_data_stream()
            .map_err(|e| std::io::Error::other(e.to_string()))
            .boxed();

        let rec = self
            .store_stream_for_run(
                &ctx.tenant_id,
                ctx.instance_id.as_deref(),
                BlobSourceKind::HttpDownload,
                request.filename,
                resp_ct,
                request.max_bytes,
                request.idempotency_key,
                byte_stream,
            )
            .await?;

        Ok(BlobFromHttpResponse {
            status: streamed.status,
            headers: streamed.headers,
            blob: wire_blob_ref(&rec),
        })
    }

    async fn to_http(
        &self,
        ctx: &BlobContext,
        blob_id: &str,
        request: BlobToHttpRequest,
    ) -> Result<BlobToHttpResponse, ApiError> {
        validate_blob_id(blob_id)
            .map_err(|m| ApiError::domain("BLOB_INVALID_ID", ErrorCode::Invalid, m))?;
        let ledger = self.ledger()?;
        let record = scoped(&ctx.tenant_id, ledger.get_blob(&ctx.tenant_id, blob_id))
            .await
            .map_err(BlobServiceError::from)?
            .filter(|r| r.state.is_readable())
            .ok_or_else(|| {
                ApiError::domain(
                    "BLOB_NOT_FOUND",
                    ErrorCode::NotFound,
                    format!("blob {blob_id} not found or expired"),
                )
            })?;

        let raw_bytes = self
            .read_bytes_for_record(
                &record,
                runtara_component_host::outbound_http::MAX_REQUEST_BYTES as u64,
            )
            .await?;

        let mut headers = request.headers;
        let body = match request.body_mode {
            BlobUploadBodyMode::Raw => {
                if !headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                {
                    headers.push(("Content-Type".into(), record.content_type.clone()));
                }
                raw_bytes.to_vec()
            }
            BlobUploadBodyMode::Multipart {
                field_name,
                filename,
                extra_fields,
            } => {
                let boundary = format!("----RuntaraBlob{}", uuid::Uuid::new_v4().simple());
                let file_label = filename
                    .or_else(|| record.filename.clone())
                    .unwrap_or_else(|| "file.bin".into())
                    .replace(['"', '\r', '\n'], "_");
                let mut payload = Vec::with_capacity(raw_bytes.len() + 512);
                for (k, v) in extra_fields {
                    let safe_k = k.replace(['"', '\r', '\n'], "_");
                    payload.extend_from_slice(
                        format!(
                            "--{boundary}\r\nContent-Disposition: form-data; name=\"{safe_k}\"\r\n\r\n{v}\r\n"
                        )
                        .as_bytes(),
                    );
                }
                let safe_field = field_name.replace(['"', '\r', '\n'], "_");
                payload.extend_from_slice(
                    format!(
                        "--{boundary}\r\nContent-Disposition: form-data; name=\"{safe_field}\"; filename=\"{file_label}\"\r\nContent-Type: {}\r\n\r\n",
                        record.content_type
                    )
                    .as_bytes(),
                );
                payload.extend_from_slice(&raw_bytes);
                payload.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
                headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
                headers.push((
                    "Content-Type".into(),
                    format!("multipart/form-data; boundary={boundary}"),
                ));
                payload
            }
        };

        let resp = self
            .outbound_http
            .request(
                &OutboundContext {
                    tenant_id: ctx.tenant_id.clone(),
                    instance_id: ctx.instance_id.clone(),
                },
                RequestOptions {
                    destination: map_destination(request.destination),
                    method: request.method,
                    headers,
                    body: Some(body),
                    timeout_ms: request.timeout_ms,
                    max_response_bytes: Some(
                        request
                            .max_response_bytes
                            .unwrap_or(MAX_TO_HTTP_RESPONSE_BYTES)
                            .min(MAX_TO_HTTP_RESPONSE_BYTES),
                    ),
                },
            )
            .await
            .map_err(map_outbound_err)?;

        let (body_text, body_base64) = match String::from_utf8(resp.body) {
            Ok(text) => (Some(text), None),
            Err(err) => (
                None,
                Some(base64::engine::general_purpose::STANDARD.encode(err.into_bytes())),
            ),
        };

        Ok(BlobToHttpResponse {
            status: resp.status,
            headers: resp.headers,
            body_text,
            body_base64,
        })
    }

    async fn from_s3(
        &self,
        ctx: &BlobContext,
        request: BlobFromS3Request,
    ) -> Result<WireBlobRef, ApiError> {
        let target = self
            .resolve_storage_connection(
                &ctx.tenant_id,
                &request.connection_id,
                &request.bucket,
                &request.key,
            )
            .await?;
        let streamed = self
            .outbound_http
            .request_streamed(
                &OutboundContext {
                    tenant_id: ctx.tenant_id.clone(),
                    instance_id: ctx.instance_id.clone(),
                },
                RequestOptions {
                    destination: Destination::Connection(ConnectionDestination {
                        connection_id: target.connection_id,
                        url: target.object_url,
                        endpoint: None,
                        ai_provider: None,
                        aws_service: target.aws_service,
                    }),
                    method: "GET".into(),
                    headers: vec![],
                    body: None,
                    timeout_ms: Some(STORAGE_PART_TIMEOUT_MS),
                    max_response_bytes: None,
                },
            )
            .await
            .map_err(map_outbound_err)?;

        if !(200..300).contains(&streamed.status) {
            return Err(ApiError::domain(
                "S3_DOWNLOAD_FAILED",
                if streamed.status == 404 {
                    ErrorCode::NotFound
                } else {
                    ErrorCode::Unavailable
                },
                format!("S3 GET returned HTTP {}", streamed.status),
            ));
        }

        let content_type = request
            .content_type
            .or_else(|| {
                streamed
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                    .map(|(_, v)| v.clone())
            })
            .unwrap_or_else(|| "application/octet-stream".into());
        let filename = request.filename.or_else(|| {
            request
                .key
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });
        let byte_stream = streamed
            .body
            .into_data_stream()
            .map_err(|e| std::io::Error::other(e.to_string()))
            .boxed();

        let rec = self
            .store_stream_for_run(
                &ctx.tenant_id,
                ctx.instance_id.as_deref(),
                BlobSourceKind::S3,
                filename,
                content_type,
                request.max_bytes,
                request.idempotency_key,
                byte_stream,
            )
            .await?;
        Ok(wire_blob_ref(&rec))
    }

    async fn to_s3(
        &self,
        ctx: &BlobContext,
        blob_id: &str,
        request: BlobToS3Request,
    ) -> Result<BlobToS3Response, ApiError> {
        let (record, stream) = self.open_stream_for_run(&ctx.tenant_id, blob_id).await?;
        let target = self
            .resolve_storage_connection(
                &ctx.tenant_id,
                &request.connection_id,
                &request.bucket,
                &request.key,
            )
            .await?;
        let ct = request
            .content_type
            .as_deref()
            .unwrap_or(record.content_type.as_str());
        let io_stream = stream
            .map_err(|e| std::io::Error::other(e.to_string()))
            .boxed();
        let (size_bytes, sha256, etag) = self
            .upload_stream_to_byo(
                &ctx.tenant_id,
                ctx.instance_id.as_deref(),
                &target,
                ct,
                io_stream,
                self.quota.max_file_bytes,
            )
            .await?;
        Ok(BlobToS3Response {
            bucket: request.bucket,
            key: request.key,
            size_bytes,
            sha256,
            etag,
        })
    }

    async fn put(
        &self,
        ctx: &BlobContext,
        content_type: String,
        filename: Option<String>,
        bytes: Bytes,
    ) -> Result<WireBlobRef, ApiError> {
        validate_content_type(&content_type)
            .map_err(|m| ApiError::domain("BLOB_INVALID_CONTENT_TYPE", ErrorCode::Invalid, m))?;
        let stream =
            futures::stream::once(async move { Ok::<Bytes, std::io::Error>(bytes) }).boxed();
        let record = self
            .store_stream_for_run(
                &ctx.tenant_id,
                ctx.instance_id.as_deref(),
                BlobSourceKind::AgentOutput,
                filename,
                content_type,
                None,
                None,
                stream,
            )
            .await?;
        Ok(wire_blob_ref(&record))
    }

    async fn read(
        &self,
        ctx: &BlobContext,
        blob_id: &str,
        max_bytes: u64,
    ) -> Result<Bytes, ApiError> {
        validate_blob_id(blob_id)
            .map_err(|m| ApiError::domain("BLOB_INVALID_ID", ErrorCode::Invalid, m))?;
        let ledger = self.ledger()?;
        let record = scoped(&ctx.tenant_id, ledger.get_blob(&ctx.tenant_id, blob_id))
            .await
            .map_err(BlobServiceError::from)?
            .filter(|r| r.state.is_readable())
            .ok_or_else(|| {
                ApiError::domain(
                    "BLOB_NOT_FOUND",
                    ErrorCode::NotFound,
                    format!("blob {blob_id} not found or expired"),
                )
            })?;
        if record.size_bytes > max_bytes {
            return Err(ApiError::domain(
                "BLOB_TOO_LARGE",
                ErrorCode::TooLarge,
                format!(
                    "blob {blob_id} is {} bytes, over the {max_bytes} bytes a request may carry",
                    record.size_bytes
                ),
            ));
        }
        Ok(self.read_bytes_for_record(&record, max_bytes).await?)
    }
}

#[async_trait]
impl runtara_environment::blob_gc_worker::ByoObjectDeleter for NativeBlobService {
    async fn delete_byo_if_ephemeral(
        &self,
        tenant_id: &str,
        record: &BlobRecord,
    ) -> Result<bool, String> {
        let cfg = self
            .get_tenant_blob_config(tenant_id)
            .await
            .map_err(|e| format!("read tenant blob config: {e:?}"))?;
        if cfg.ttl_policy != "ephemeral" {
            return Ok(false);
        }
        self.delete_object_for_record(record)
            .await
            .map_err(|e| format!("delete ephemeral BYO blob object: {e:?}"))?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_component_host::outbound_http::{Response, StreamedResponse};
    use runtara_core::persistence::blobs::TenantBlobUsage;
    use std::sync::Mutex;

    struct NoopOutboundHttp;

    #[async_trait]
    impl OutboundHttpHost for NoopOutboundHttp {
        async fn request(
            &self,
            _context: &OutboundContext,
            _request: RequestOptions,
        ) -> Result<Response, OutboundError> {
            unreachable!("not used in upload-init unit tests")
        }

        async fn request_streamed(
            &self,
            _context: &OutboundContext,
            _request: RequestOptions,
        ) -> Result<StreamedResponse, OutboundError> {
            unreachable!("not used in upload-init unit tests")
        }
    }

    struct MockReserveLedger {
        existing_ready: Mutex<Option<BlobRecord>>,
    }

    #[async_trait]
    impl BlobLedger for MockReserveLedger {
        async fn reserve_blob(
            &self,
            req: &BlobReserveRequest,
            _quota: &BlobQuotaConfig,
        ) -> Result<BlobReserveOutcome, CoreError> {
            if let Some(existing) = self.existing_ready.lock().unwrap().clone()
                && req.idempotency_key.as_deref() == existing.idempotency_key.as_deref()
            {
                return Ok(BlobReserveOutcome::ExistingReady(existing));
            }
            let now = Utc::now();
            Ok(BlobReserveOutcome::Reserved(BlobRecord {
                blob_id: req.blob_id.clone(),
                tenant_id: req.tenant_id.clone(),
                instance_id: req.instance_id.clone(),
                storage_kind: req.storage_kind,
                connection_id: req.connection_id.clone(),
                bucket: req.bucket.clone(),
                object_key: req.object_key.clone(),
                filename: req.filename.clone(),
                content_type: req.content_type.clone(),
                size_bytes: req.reserved_bytes,
                sha256: None,
                state: BlobState::Uploading,
                source_kind: req.source_kind,
                idempotency_key: req.idempotency_key.clone(),
                pinned_until: None,
                expires_at: req.expires_at,
                created_at: now,
                updated_at: now,
            }))
        }

        async fn commit_blob(
            &self,
            _req: &BlobCommitRequest,
            _quota: &BlobQuotaConfig,
        ) -> Result<BlobRecord, CoreError> {
            unreachable!()
        }

        async fn abort_blob(
            &self,
            _tenant_id: &str,
            _blob_id: &str,
        ) -> Result<Option<BlobRecord>, CoreError> {
            unreachable!()
        }

        async fn get_blob(
            &self,
            _tenant_id: &str,
            _blob_id: &str,
        ) -> Result<Option<BlobRecord>, CoreError> {
            unreachable!()
        }

        async fn find_ready_by_sha256(
            &self,
            _tenant_id: &str,
            _sha256: &str,
        ) -> Result<Option<BlobRecord>, CoreError> {
            unreachable!()
        }

        async fn bind_or_pin_blobs_for_instance(
            &self,
            _tenant_id: &str,
            _instance_id: &str,
            _blob_ids: &[String],
            _expires_at: DateTime<Utc>,
        ) -> Result<(), CoreError> {
            unreachable!()
        }

        async fn unpin_instance_blobs(
            &self,
            _tenant_id: &str,
            _instance_id: &str,
            _post_completion_expires_at: DateTime<Utc>,
        ) -> Result<u64, CoreError> {
            unreachable!()
        }

        async fn expire_instance_blobs_now(
            &self,
            _tenant_id: &str,
            _instance_id: &str,
            _now: DateTime<Utc>,
        ) -> Result<u64, CoreError> {
            unreachable!()
        }

        async fn get_tenant_usage(&self, _tenant_id: &str) -> Result<TenantBlobUsage, CoreError> {
            unreachable!()
        }

        async fn list_gc_candidates(
            &self,
            _tenant_id: &str,
            _now: DateTime<Utc>,
            _limit: i64,
        ) -> Result<Vec<BlobRecord>, CoreError> {
            unreachable!()
        }

        async fn has_other_active_object_ref(
            &self,
            _tenant_id: &str,
            _record: &BlobRecord,
        ) -> Result<bool, CoreError> {
            unreachable!()
        }

        async fn mark_blob_deleted(
            &self,
            _tenant_id: &str,
            _blob_id: &str,
        ) -> Result<bool, CoreError> {
            unreachable!()
        }

        async fn list_blob_tenants(&self, _limit: i64) -> Result<Vec<String>, CoreError> {
            unreachable!()
        }
    }

    fn test_blob_service(
        temp_dir: &std::path::Path,
        existing_ready: Option<BlobRecord>,
    ) -> NativeBlobService {
        let scratch = Arc::new(ObjectBlobStore::local_fs(temp_dir).unwrap());
        let catalog = Arc::new(runtara_dsl::agent_meta::AgentCatalog::from_agents(vec![]));
        let connections = Arc::new(ConnectionsFacade::new(
            runtara_connections::ConnectionsState {
                db_pool: sqlx::PgPool::connect_lazy("postgres://unused@127.0.0.1:1/unused")
                    .unwrap(),
                redis_manager: None,
                public_base_url: String::new(),
                oauth_complete_url: None,
                http_client: reqwest::Client::new(),
                compatibility: Arc::new(
                    runtara_connections::integration_compatibility::IntegrationCompatibility::from_catalog(&catalog),
                ),
                agent_catalog: catalog,
                connection_events: None,
                oauth: Default::default(),
                sealed: runtara_connections::sealed::SealedCredentials::for_tests(),
                host_hooks: Arc::new(runtara_connections::config::NoOpConnectionHostHooks),
            },
        ));
        let svc = NativeBlobService::new(
            scratch,
            None,
            connections,
            Arc::new(NoopOutboundHttp),
            BlobQuotaConfig::default(),
        );
        svc.bind_ledger(Arc::new(MockReserveLedger {
            existing_ready: Mutex::new(existing_ready),
        }));
        svc
    }

    #[tokio::test]
    async fn init_blob_upload_reserved_returns_engine_proxy_shape() {
        let dir = tempfile::tempdir().unwrap();
        let svc = test_blob_service(dir.path(), None);

        let resp = svc
            .init_blob_upload(
                "acme",
                BlobUploadInitRequest {
                    filename: Some("report.pdf".into()),
                    content_type: "application/pdf".into(),
                    size_bytes: Some(128),
                    idempotency_key: None,
                },
            )
            .await
            .unwrap();

        assert_eq!(resp.upload_mode, "engine_proxy");
        assert_eq!(
            resp.upload_url.as_deref(),
            Some(format!("/api/runtime/blobs/{}/content", resp.blob_id).as_str())
        );
        assert!(!resp.already_ready);
        assert!(resp.blob_ref.is_none());

        let json = serde_json::to_value(&resp).unwrap();
        assert_eq!(json["uploadMode"], "engine_proxy");
        assert_eq!(json["alreadyReady"], false);
        assert!(json["uploadUrl"].is_string());
        assert!(json.get("blobRef").is_none());
    }

    #[tokio::test]
    async fn init_blob_upload_existing_ready_returns_already_ready_and_blob_ref() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let existing_id = new_blob_id();
        let existing = BlobRecord {
            blob_id: existing_id.clone(),
            tenant_id: "acme".into(),
            instance_id: None,
            storage_kind: BlobStorageKind::PlatformScratch,
            connection_id: None,
            bucket: None,
            object_key: format!("acme/{existing_id}"),
            filename: Some("invoice.pdf".into()),
            content_type: "application/pdf".into(),
            size_bytes: 2048,
            sha256: Some("a".repeat(64)),
            state: BlobState::Ready,
            source_kind: BlobSourceKind::DirectUpload,
            idempotency_key: Some("idem-upload-1".into()),
            pinned_until: None,
            expires_at: now + chrono::Duration::hours(1),
            created_at: now,
            updated_at: now,
        };
        let svc = test_blob_service(dir.path(), Some(existing.clone()));

        let resp = svc
            .init_blob_upload(
                "acme",
                BlobUploadInitRequest {
                    filename: Some("invoice.pdf".into()),
                    content_type: "application/pdf".into(),
                    size_bytes: Some(2048),
                    idempotency_key: Some("idem-upload-1".into()),
                },
            )
            .await
            .unwrap();

        assert_eq!(resp.blob_id, existing_id);
        assert_eq!(resp.upload_mode, "already_ready");
        assert!(resp.upload_url.is_none());
        assert!(resp.already_ready);
        let blob_ref = resp.blob_ref.as_ref().expect("expected blobRef");
        assert_eq!(blob_ref, &existing.to_blob_ref());

        let json = serde_json::to_value(&resp).unwrap();
        assert_eq!(json["uploadMode"], "already_ready");
        assert!(json.get("uploadUrl").is_none());
        assert_eq!(json["alreadyReady"], true);
        assert_eq!(json["blobRef"]["$runtaraBlob"], existing_id);
        assert_eq!(json["blobRef"]["sizeBytes"], 2048);

        let round_trip: BlobUploadInitResponse = serde_json::from_value(json).unwrap();
        assert!(round_trip.already_ready);
        assert!(round_trip.upload_url.is_none());
        assert_eq!(round_trip.upload_mode, "already_ready");
        assert_eq!(round_trip.blob_ref, Some(existing.to_blob_ref()));
    }

    #[tokio::test]
    async fn init_blob_upload_with_in_memory_ledger_deduplicates_idempotency_key() {
        let dir = tempfile::tempdir().unwrap();
        let scratch = Arc::new(ObjectBlobStore::local_fs(dir.path()).unwrap());
        let catalog = Arc::new(runtara_dsl::agent_meta::AgentCatalog::from_agents(vec![]));
        let connections = Arc::new(ConnectionsFacade::new(
            runtara_connections::ConnectionsState {
                db_pool: sqlx::PgPool::connect_lazy("postgres://unused@127.0.0.1:1/unused")
                    .unwrap(),
                redis_manager: None,
                public_base_url: String::new(),
                oauth_complete_url: None,
                http_client: reqwest::Client::new(),
                compatibility: Arc::new(
                    runtara_connections::integration_compatibility::IntegrationCompatibility::from_catalog(&catalog),
                ),
                agent_catalog: catalog,
                connection_events: None,
                oauth: Default::default(),
                sealed: runtara_connections::sealed::SealedCredentials::for_tests(),
                host_hooks: Arc::new(runtara_connections::config::NoOpConnectionHostHooks),
            },
        ));
        let svc = NativeBlobService::new(
            scratch,
            None,
            connections,
            Arc::new(NoopOutboundHttp),
            BlobQuotaConfig::default(),
        );
        let ledger = Arc::new(runtara_core::persistence::memory::InMemoryPersistence::new());
        svc.bind_ledger(ledger.clone());

        let payload = b"hello idempotent upload";

        // 1. First upload-init with an idempotencyKey while uncommitted reserves a fresh blob.
        let init1 = svc
            .init_blob_upload(
                "acme",
                BlobUploadInitRequest {
                    filename: Some("hello.txt".into()),
                    content_type: "text/plain".into(),
                    size_bytes: Some(payload.len() as u64),
                    idempotency_key: Some("idem-direct-1".into()),
                },
            )
            .await
            .unwrap();
        assert_eq!(init1.upload_mode, "engine_proxy");
        assert!(!init1.already_ready);
        assert!(init1.blob_ref.is_none());

        // 2. Retrying upload-init before upload/commit replaces the stale uploading row.
        let init2 = svc
            .init_blob_upload(
                "acme",
                BlobUploadInitRequest {
                    filename: Some("hello.txt".into()),
                    content_type: "text/plain".into(),
                    size_bytes: Some(payload.len() as u64),
                    idempotency_key: Some("idem-direct-1".into()),
                },
            )
            .await
            .unwrap();
        assert_ne!(init2.blob_id, init1.blob_id);
        assert_eq!(init2.upload_mode, "engine_proxy");
        assert!(!init2.already_ready);
        assert_eq!(
            ledger.get_tenant_usage("acme").await.unwrap().active_count,
            1
        );

        // 3. Stream content and commit blob 2 -> Ready.
        svc.stream_blob_upload(
            "acme",
            &init2.blob_id,
            Body::from(Bytes::from_static(payload)),
        )
        .await
        .unwrap();
        let committed_ref = svc
            .commit_blob_upload("acme", &init2.blob_id)
            .await
            .unwrap();
        assert_eq!(committed_ref.blob_id, init2.blob_id);

        // 4. Re-calling upload-init with the same idempotencyKey now hits ExistingReady!
        let init3 = svc
            .init_blob_upload(
                "acme",
                BlobUploadInitRequest {
                    filename: Some("hello.txt".into()),
                    content_type: "text/plain".into(),
                    size_bytes: Some(payload.len() as u64),
                    idempotency_key: Some("idem-direct-1".into()),
                },
            )
            .await
            .unwrap();
        assert_eq!(init3.blob_id, init2.blob_id);
        assert_eq!(init3.upload_mode, "already_ready");
        assert_eq!(init3.upload_url, None);
        assert!(init3.already_ready);
        assert_eq!(init3.blob_ref, Some(committed_ref));
        assert_eq!(
            ledger.get_tenant_usage("acme").await.unwrap().active_count,
            1
        );
    }
}

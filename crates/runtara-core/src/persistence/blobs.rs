// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Durable metadata ledger, quota accounting, and run pinning for `BlobRef` objects.
//!
//! Blobs live in an external object store (Tier 1 platform scratch or Tier 2
//! workspace BYO storage), while the runtime database owns the authoritative
//! metadata, tenant isolation, atomic quota reservations, retry idempotency,
//! and run-lifecycle pins (`run_blobs`, `run_blob_pins`, `tenant_blob_usage`).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use runtara_dsl::blob_ref::{
    BlobRef, is_valid_sha256_hex, validate_blob_id, validate_content_type, validate_filename,
};
use serde::{Deserialize, Serialize};

use crate::error::CoreError;

/// Default maximum size of a single Tier 1 scratch blob (256 MiB).
pub const DEFAULT_MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// Default maximum aggregate bytes created/pinned by one workflow run (1 GiB).
pub const DEFAULT_MAX_RUN_BYTES: u64 = 1024 * 1024 * 1024;

/// Default maximum blob count per workflow run.
pub const DEFAULT_MAX_RUN_BLOBS: u64 = 500;

/// Default active storage quota per tenant (10 GiB).
pub const DEFAULT_TENANT_QUOTA_BYTES: u64 = 10 * 1024 * 1024 * 1024;

/// Default post-completion scratch retention in hours (72 h, aligned with 3-day cleanup).
pub const DEFAULT_BLOB_TTL_HOURS: u64 = 72;

/// Default staging TTL for uncommitted `uploading` rows (30 min).
pub const DEFAULT_UPLOADING_TTL_SECONDS: u64 = 30 * 60;

/// Default pre-launch TTL for committed blobs not yet bound to an instance (2 hours).
pub const DEFAULT_PRE_LAUNCH_TTL_SECONDS: u64 = 2 * 60 * 60;

/// Generate a fresh canonical `blob_<uuidv7>` identifier.
pub fn new_blob_id() -> String {
    format!("blob_{}", uuid::Uuid::now_v7())
}

/// Which storage tier backs a blob record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlobStorageKind {
    /// Platform-managed ephemeral scratch store (`RUNTARA_BLOB_STORE_URL`).
    PlatformScratch,
    /// Tenant-owned sealed storage connection configured on the workspace.
    ByoConnection,
}

impl BlobStorageKind {
    /// Stable SQL/wire string representation.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PlatformScratch => "platform_scratch",
            Self::ByoConnection => "byo_connection",
        }
    }

    /// Parse from SQL/wire string.
    pub fn parse(s: &str) -> Result<Self, CoreError> {
        match s {
            "platform_scratch" => Ok(Self::PlatformScratch),
            "byo_connection" => Ok(Self::ByoConnection),
            other => Err(CoreError::ValidationError {
                field: "storage_kind".into(),
                message: format!("unknown blob storage_kind: {other:?}"),
            }),
        }
    }
}

/// Lifecycle state of a `run_blobs` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlobState {
    /// Space reserved in `tenant_blob_usage`; upload in progress.
    Uploading,
    /// Committed with verified `size_bytes` and `sha256`; eligible for expiry once unpinned.
    Ready,
    /// Explicitly pinned against expiry until `pinned_until` or active runs finish.
    Pinned,
    /// Marked expired; awaiting physical object removal by `BlobGcWorker`.
    Expired,
    /// Object removed (or detached under BYO `retain` policy) and quota released.
    Deleted,
}

impl BlobState {
    /// Stable SQL/wire string representation.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Uploading => "uploading",
            Self::Ready => "ready",
            Self::Pinned => "pinned",
            Self::Expired => "expired",
            Self::Deleted => "deleted",
        }
    }

    /// Parse from SQL/wire string.
    pub fn parse(s: &str) -> Result<Self, CoreError> {
        match s {
            "uploading" => Ok(Self::Uploading),
            "ready" => Ok(Self::Ready),
            "pinned" => Ok(Self::Pinned),
            "expired" => Ok(Self::Expired),
            "deleted" => Ok(Self::Deleted),
            other => Err(CoreError::ValidationError {
                field: "state".into(),
                message: format!("unknown blob state: {other:?}"),
            }),
        }
    }

    /// Whether the blob is readable by workflows, previews, and replays.
    pub fn is_readable(self) -> bool {
        matches!(self, Self::Ready | Self::Pinned)
    }

    /// Whether the blob currently counts against `tenant_blob_usage`.
    pub fn counts_against_quota(self) -> bool {
        matches!(self, Self::Uploading | Self::Ready | Self::Pinned)
    }
}

/// Where a blob originated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlobSourceKind {
    /// Authenticated direct upload (`upload-init` / `content` / `commit`).
    DirectUpload,
    /// Webhook / intake attachment or large body offload.
    WebhookIntake,
    /// Host-streamed HTTP download (`POST /v1/blobs/from-http`).
    HttpDownload,
    /// Host-streamed SFTP transfer (`sftp/transfer-to-blob`).
    Sftp,
    /// Host-streamed S3 transfer (`s3/get-blob`).
    S3,
    /// Derived output created by a host-side agent or utility.
    AgentOutput,
    /// Ephemeral dry-run fixture.
    DryRunFixture,
}

impl BlobSourceKind {
    /// Stable SQL/wire string representation.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DirectUpload => "direct_upload",
            Self::WebhookIntake => "webhook_intake",
            Self::HttpDownload => "http_download",
            Self::Sftp => "sftp",
            Self::S3 => "s3",
            Self::AgentOutput => "agent_output",
            Self::DryRunFixture => "dry_run_fixture",
        }
    }

    /// Parse from SQL/wire string.
    pub fn parse(s: &str) -> Result<Self, CoreError> {
        match s {
            "direct_upload" => Ok(Self::DirectUpload),
            "webhook_intake" => Ok(Self::WebhookIntake),
            "http_download" => Ok(Self::HttpDownload),
            "sftp" => Ok(Self::Sftp),
            "s3" => Ok(Self::S3),
            "agent_output" => Ok(Self::AgentOutput),
            "dry_run_fixture" => Ok(Self::DryRunFixture),
            other => Err(CoreError::ValidationError {
                field: "source_kind".into(),
                message: format!("unknown blob source_kind: {other:?}"),
            }),
        }
    }
}

/// Quota and retention limits enforced by [`BlobLedger`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlobQuotaConfig {
    /// Maximum single blob byte size.
    pub max_file_bytes: u64,
    /// Maximum total bytes across blobs owned by a single workflow run.
    pub max_run_bytes: u64,
    /// Maximum count of blobs owned by a single workflow run.
    pub max_run_blobs: u64,
    /// Maximum total active bytes across a tenant.
    pub tenant_quota_bytes: u64,
    /// Default post-completion retention window in hours.
    pub default_ttl_hours: u64,
    /// Staging expiry for uncommitted `uploading` blobs.
    pub uploading_ttl_seconds: u64,
    /// Pre-launch expiry for committed blobs not yet bound to an instance.
    pub pre_launch_ttl_seconds: u64,
}

impl Default for BlobQuotaConfig {
    fn default() -> Self {
        Self {
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_run_bytes: DEFAULT_MAX_RUN_BYTES,
            max_run_blobs: DEFAULT_MAX_RUN_BLOBS,
            tenant_quota_bytes: DEFAULT_TENANT_QUOTA_BYTES,
            default_ttl_hours: DEFAULT_BLOB_TTL_HOURS,
            uploading_ttl_seconds: DEFAULT_UPLOADING_TTL_SECONDS,
            pre_launch_ttl_seconds: DEFAULT_PRE_LAUNCH_TTL_SECONDS,
        }
    }
}

/// Authoritative ledger record for a stored blob (`run_blobs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobRecord {
    /// Canonical `blob_<uuidv7>` identifier.
    pub blob_id: String,
    /// Owning tenant ID (enforced by RLS).
    pub tenant_id: String,
    /// Owning workflow instance ID (`None` for pre-launch staging / unattached uploads).
    pub instance_id: Option<String>,
    /// Storage tier that holds the underlying bytes.
    pub storage_kind: BlobStorageKind,
    /// Sealed storage connection ID when `storage_kind == ByoConnection`.
    pub connection_id: Option<String>,
    /// Bucket or container override when applicable.
    pub bucket: Option<String>,
    /// Internal storage object key (never exposed in `BlobRef`).
    pub object_key: String,
    /// Optional informational filename.
    pub filename: Option<String>,
    /// MIME content type.
    pub content_type: String,
    /// Reserved (while `Uploading`) or committed byte length.
    pub size_bytes: u64,
    /// Verified 64-char lowercase hex SHA-256 once committed.
    pub sha256: Option<String>,
    /// Current lifecycle state.
    pub state: BlobState,
    /// Origin of the blob.
    pub source_kind: BlobSourceKind,
    /// Optional deterministic idempotency key within `(tenant_id, instance_id)`.
    pub idempotency_key: Option<String>,
    /// Optional explicit pin deadline.
    pub pinned_until: Option<DateTime<Utc>>,
    /// Expiry timestamp (honored only once all pinning runs are terminal).
    pub expires_at: DateTime<Utc>,
    /// Creation timestamp.
    pub created_at: DateTime<Utc>,
    /// Last modification timestamp.
    pub updated_at: DateTime<Utc>,
}

impl BlobRecord {
    /// Project this ledger record into the public, opaque [`BlobRef`] handle.
    pub fn to_blob_ref(&self) -> BlobRef {
        BlobRef {
            blob_id: self.blob_id.clone(),
            filename: self.filename.clone(),
            content_type: self.content_type.clone(),
            size_bytes: self.size_bytes,
            sha256: self.sha256.clone(),
        }
    }
}

/// Active quota usage for one tenant (`tenant_blob_usage`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TenantBlobUsage {
    /// Tenant identifier.
    pub tenant_id: String,
    /// Total active/reserved bytes (`uploading`, `ready`, `pinned`).
    pub active_bytes: u64,
    /// Total active/reserved blob count.
    pub active_count: u64,
    /// Last update timestamp.
    pub updated_at: DateTime<Utc>,
}

/// Parameters for atomically reserving a new `uploading` blob row.
#[derive(Debug, Clone)]
pub struct BlobReserveRequest {
    /// Canonical `blob_<uuidv7>` ID for the new blob.
    pub blob_id: String,
    /// Owning tenant ID.
    pub tenant_id: String,
    /// Owning instance ID, if created inside a run.
    pub instance_id: Option<String>,
    /// Backing storage tier.
    pub storage_kind: BlobStorageKind,
    /// Sealed storage connection ID for BYO storage.
    pub connection_id: Option<String>,
    /// Optional bucket/container name for BYO storage.
    pub bucket: Option<String>,
    /// Internal object key under the chosen backend.
    pub object_key: String,
    /// Optional informational filename.
    pub filename: Option<String>,
    /// MIME media type.
    pub content_type: String,
    /// Declared or upper-bound byte reservation (0 allowed for unknown-size streams,
    /// reconciled on commit).
    pub reserved_bytes: u64,
    /// Origin of the blob.
    pub source_kind: BlobSourceKind,
    /// Optional idempotency key for step retry deduplication.
    pub idempotency_key: Option<String>,
    /// Staging expiry timestamp for the `uploading` row.
    pub expires_at: DateTime<Utc>,
}

impl BlobReserveRequest {
    /// Validate invariants common across all ledger backends.
    pub fn validate(&self, quota: &BlobQuotaConfig) -> Result<(), CoreError> {
        validate_blob_id(&self.blob_id).map_err(|msg| CoreError::ValidationError {
            field: "blob_id".into(),
            message: msg,
        })?;
        if self.tenant_id.is_empty() || self.tenant_id.contains('\0') {
            return Err(CoreError::ValidationError {
                field: "tenant_id".into(),
                message: "invalid blob tenant_id".into(),
            });
        }
        if self.object_key.is_empty() || self.object_key.contains('\0') {
            return Err(CoreError::ValidationError {
                field: "object_key".into(),
                message: "object_key must not be empty".into(),
            });
        }
        validate_content_type(&self.content_type).map_err(|msg| CoreError::ValidationError {
            field: "content_type".into(),
            message: msg,
        })?;
        if let Some(ref name) = self.filename {
            validate_filename(name).map_err(|msg| CoreError::ValidationError {
                field: "filename".into(),
                message: msg,
            })?;
        }
        if self.reserved_bytes > quota.max_file_bytes {
            return Err(CoreError::ValidationError {
                field: "size_bytes".into(),
                message: format!(
                    "BLOB_QUOTA_EXCEEDED: file size {} exceeds max_file_bytes ({})",
                    self.reserved_bytes, quota.max_file_bytes
                ),
            });
        }
        if self.storage_kind == BlobStorageKind::ByoConnection && self.connection_id.is_none() {
            return Err(CoreError::ValidationError {
                field: "connection_id".into(),
                message: "byo_connection blobs require connection_id".into(),
            });
        }
        Ok(())
    }
}

/// Outcome of [`BlobLedger::reserve_blob`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlobReserveOutcome {
    /// A new `uploading` reservation was created and quota reserved.
    Reserved(BlobRecord),
    /// An already-committed (`ready` or `pinned`) blob matched `(tenant_id, instance_id, idempotency_key)`
    /// (including `instance_id = None` for pre-launch direct uploads).
    ExistingReady(BlobRecord),
}

/// Parameters for committing an `uploading` blob after bytes are written and verified.
#[derive(Debug, Clone)]
pub struct BlobCommitRequest {
    /// Owning tenant ID.
    pub tenant_id: String,
    /// Blob ID to commit.
    pub blob_id: String,
    /// Actual verified byte length of the stored object.
    pub actual_size_bytes: u64,
    /// Verified 64-character lowercase hex SHA-256 digest.
    pub sha256: String,
    /// Post-commit expiry timestamp.
    pub expires_at: DateTime<Utc>,
    /// Optional updated `object_key` (e.g. if within-tenant content-addressed dedup rewrites key).
    pub object_key: Option<String>,
}

impl BlobCommitRequest {
    /// Validate commit inputs before mutating persistence.
    pub fn validate(&self, quota: &BlobQuotaConfig) -> Result<(), CoreError> {
        validate_blob_id(&self.blob_id).map_err(|msg| CoreError::ValidationError {
            field: "blob_id".into(),
            message: msg,
        })?;
        if !is_valid_sha256_hex(&self.sha256) {
            return Err(CoreError::ValidationError {
                field: "sha256".into(),
                message: "sha256 must be 64 lowercase hex characters".into(),
            });
        }
        if self.actual_size_bytes > quota.max_file_bytes {
            return Err(CoreError::ValidationError {
                field: "size_bytes".into(),
                message: format!(
                    "BLOB_QUOTA_EXCEEDED: committed size {} exceeds max_file_bytes ({})",
                    self.actual_size_bytes, quota.max_file_bytes
                ),
            });
        }
        Ok(())
    }
}

/// Durable metadata, quota, and lifecycle ledger for `BlobRef` objects.
#[async_trait]
pub trait BlobLedger: Send + Sync {
    /// Atomically reserve quota and insert an `uploading` row in `run_blobs`.
    ///
    /// When `req.idempotency_key` is `Some`:
    /// - If a `ready` or `pinned` row already exists for `(tenant_id, instance_id, idempotency_key)`
    ///   (including `instance_id = None` for pre-launch direct uploads), returns
    ///   [`BlobReserveOutcome::ExistingReady`] without reserving additional quota.
    /// - If a stale `uploading` row exists from a crashed attempt, replaces it cleanly after
    ///   reconciling its reserved bytes.
    async fn reserve_blob(
        &self,
        req: &BlobReserveRequest,
        quota: &BlobQuotaConfig,
    ) -> Result<BlobReserveOutcome, CoreError>;

    /// Atomically transition an `uploading` blob to `ready`, reconciling `tenant_blob_usage`
    /// with `actual_size_bytes` and checking per-tenant and per-run quotas.
    async fn commit_blob(
        &self,
        req: &BlobCommitRequest,
        quota: &BlobQuotaConfig,
    ) -> Result<BlobRecord, CoreError>;

    /// Abort an uncommitted `uploading` blob, releasing its reserved `tenant_blob_usage`
    /// bytes and marking the row `deleted`. Returns `Ok(Some(record))` if aborted, or
    /// `Ok(None)` if not found / not `uploading`.
    async fn abort_blob(
        &self,
        tenant_id: &str,
        blob_id: &str,
    ) -> Result<Option<BlobRecord>, CoreError>;

    /// Fetch one blob row scoped to `tenant_id`.
    async fn get_blob(
        &self,
        tenant_id: &str,
        blob_id: &str,
    ) -> Result<Option<BlobRecord>, CoreError>;

    /// Look up the most recent readable (`ready`/`pinned`) blob matching `(tenant_id, sha256)`.
    async fn find_ready_by_sha256(
        &self,
        tenant_id: &str,
        sha256: &str,
    ) -> Result<Option<BlobRecord>, CoreError>;

    /// Bind pre-launch (`instance_id IS NULL`) blobs and/or pin existing readable blobs
    /// to `instance_id` when a workflow run is launched or replayed.
    ///
    /// Fails with [`CoreError::ValidationError`] (`BLOB_EXPIRED` / `BLOB_NOT_FOUND`) if any
    /// referenced blob does not belong to `tenant_id` or is not in `ready`/`pinned` state.
    async fn bind_or_pin_blobs_for_instance(
        &self,
        tenant_id: &str,
        instance_id: &str,
        blob_ids: &[String],
        expires_at: DateTime<Utc>,
    ) -> Result<(), CoreError>;

    /// Release pins held by `instance_id` upon terminal completion and set post-completion
    /// `expires_at = GREATEST(expires_at, post_completion_expires_at)` on blobs owned solely
    /// by `instance_id`.
    async fn unpin_instance_blobs(
        &self,
        tenant_id: &str,
        instance_id: &str,
        post_completion_expires_at: DateTime<Utc>,
    ) -> Result<u64, CoreError>;

    /// Mark blobs owned solely by `instance_id` as `expired` immediately (`expires_at = now`)
    /// and remove `run_blob_pins` for `instance_id`. Called by `db_cleanup_worker` when
    /// deleting terminal instances or purged generations so `ON DELETE SET NULL` never leaves
    /// immortal orphaned rows.
    async fn expire_instance_blobs_now(
        &self,
        tenant_id: &str,
        instance_id: &str,
        now: DateTime<Utc>,
    ) -> Result<u64, CoreError>;

    /// Read current active quota usage for `tenant_id`.
    async fn get_tenant_usage(&self, tenant_id: &str) -> Result<TenantBlobUsage, CoreError>;

    /// List blobs belonging to `tenant_id` that are safe to garbage collect as of `now`:
    /// - Expired `uploading` rows (`expires_at <= now`), OR
    /// - Expired `ready` / `expired` rows (`expires_at <= now`) whose owning `instance_id`
    ///   (if any) is terminal and which have zero `run_blob_pins` from non-terminal instances.
    ///
    /// Never returns `pinned` rows with `pinned_until > now` or blobs referenced by any
    /// `pending`, `running`, or `suspended` instance.
    async fn list_gc_candidates(
        &self,
        tenant_id: &str,
        now: DateTime<Utc>,
        limit: i64,
    ) -> Result<Vec<BlobRecord>, CoreError>;

    /// Check whether any active (`uploading`, `ready`, `pinned`) row in `tenant_id` still
    /// references the same `(storage_kind, connection_id, bucket, object_key)` other than
    /// `excluding_blob_id`.
    async fn has_other_active_object_ref(
        &self,
        tenant_id: &str,
        record: &BlobRecord,
    ) -> Result<bool, CoreError>;

    /// Transition a GC candidate row to `deleted` and decrement `tenant_blob_usage` if it
    /// still counted against quota.
    async fn mark_blob_deleted(&self, tenant_id: &str, blob_id: &str) -> Result<bool, CoreError>;

    /// List distinct tenant IDs that have at least one non-deleted blob row (called under
    /// `tenant_scope::system` by `BlobGcWorker`).
    async fn list_blob_tenants(&self, limit: i64) -> Result<Vec<String>, CoreError>;
}

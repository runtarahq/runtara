// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Versioned SFTP contract shared by the host executor (`runtara-sftp`),
//! workflow API (`runtara-workflow-api` / `runtara-component-host`), and
//! guest agent (`runtara-agent-sftp`).

use serde::{Deserialize, Serialize};

/// Default raw byte ceiling for Option A inline SFTP read/write operations (16 MiB).
pub const DEFAULT_MAX_INLINE_BYTES: usize = 16 * 1024 * 1024;

/// Maximum serialized HTTP request body accepted on `/v1/sftp/*` (covers base64
/// expansion on a 16 MiB write plus JSON metadata).
pub const MAX_REQUEST_BYTES: usize = 32 * 1024 * 1024;

/// Maximum serialized HTTP response body returned by `/v1/sftp/*`.
pub const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// Default maximum directory entries returned by `list`.
pub const DEFAULT_LIST_ENTRIES: usize = 1_000;

/// Hard upper bound on `max_entries` for `list`.
pub const MAX_LIST_ENTRIES: usize = 10_000;

/// Default ceiling for Option B host-side streaming SFTP ↔ Storage transfers (5 GiB).
pub const DEFAULT_MAX_TRANSFER_BYTES: u64 = 5 * 1024 * 1024 * 1024;

/// How `write` / `transfer_from_storage` behaves when the target path already exists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteMode {
    /// Create or truncate and overwrite the destination file.
    #[default]
    Overwrite,
    /// Append to an existing file (or create it if absent).
    Append,
    /// Fail with `AlreadyExists` if the destination file already exists.
    CreateNew,
}

/// Kind of remote SFTP directory entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SftpEntryKind {
    File,
    Directory,
    Symlink,
    Other,
}

/// Metadata for a single remote file or directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SftpEntry {
    pub name: String,
    pub path: String,
    pub kind: SftpEntryKind,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListRequest {
    pub path: String,
    #[serde(default)]
    pub max_entries: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListResponse {
    pub path: String,
    pub entries: Vec<SftpEntry>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StatRequest {
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatResponse {
    pub entry: SftpEntry,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadRequest {
    pub path: String,
    #[serde(default)]
    pub offset: Option<u64>,
    #[serde(default)]
    pub max_bytes: Option<u64>,
    #[serde(default)]
    pub as_text: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadResponse {
    pub path: String,
    /// Base64-encoded bytes when `as_text` is false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_base64: Option<String>,
    /// UTF-8 text when `as_text` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_text: Option<String>,
    pub size_bytes: u64,
    pub total_size_bytes: u64,
    pub offset: u64,
    pub eof: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WriteRequest {
    pub path: String,
    #[serde(default)]
    pub content_base64: Option<String>,
    #[serde(default)]
    pub content_text: Option<String>,
    #[serde(default)]
    pub mode: WriteMode,
    #[serde(default)]
    pub create_parents: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteResponse {
    pub path: String,
    pub bytes_written: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MkdirRequest {
    pub path: String,
    #[serde(default)]
    pub recursive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MkdirResponse {
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RenameRequest {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameResponse {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeleteRequest {
    pub path: String,
    #[serde(default)]
    pub recursive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteResponse {
    pub path: String,
    pub deleted: bool,
}

/// Option B: host-side streaming transfer from SFTP to a tenant storage connection
/// (`s3_compatible` or `aws_credentials`). Zero file bytes enter WASM memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TransferToStorageRequest {
    pub source_path: String,
    pub storage_connection_id: String,
    pub bucket: String,
    pub key: String,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub max_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferToStorageResponse {
    pub source_path: String,
    pub bucket: String,
    pub key: String,
    pub bytes_transferred: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
}

/// Option B: host-side streaming transfer from a tenant storage connection
/// (`s3_compatible` or `aws_credentials`) to SFTP. Zero file bytes enter WASM memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TransferFromStorageRequest {
    pub storage_connection_id: String,
    pub bucket: String,
    pub key: String,
    pub destination_path: String,
    #[serde(default)]
    pub mode: WriteMode,
    #[serde(default)]
    pub create_parents: bool,
    /// When true (default), stream into a temporary sibling file and atomically
    /// rename into `destination_path` on completion.
    #[serde(default = "default_true")]
    pub atomic: bool,
    #[serde(default)]
    pub max_bytes: Option<u64>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferFromStorageResponse {
    pub bucket: String,
    pub key: String,
    pub destination_path: String,
    pub bytes_transferred: u64,
    pub sha256: String,
}

/// Host-side streaming transfer from SFTP directly into Runtara's workspace
/// `BlobStore` (Tier 1 scratch or Tier 2 BYO), returning canonical `BlobRef` metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TransferToBlobRequest {
    pub source_path: String,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub max_bytes: Option<u64>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferToBlobResponse {
    pub source_path: String,
    pub blob_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    pub content_type: String,
    pub size_bytes: u64,
    pub sha256: String,
}

/// Host-side streaming transfer from a stored `BlobRef` directly into a remote SFTP path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TransferFromBlobRequest {
    pub blob_id: String,
    pub destination_path: String,
    #[serde(default)]
    pub mode: WriteMode,
    #[serde(default)]
    pub create_parents: bool,
    #[serde(default = "default_true")]
    pub atomic: bool,
    #[serde(default)]
    pub max_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferFromBlobResponse {
    pub blob_id: String,
    pub destination_path: String,
    pub bytes_transferred: u64,
    pub sha256: String,
}

/// Tagged SFTP operation dispatched over `POST /v1/sftp/call`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SftpRequest {
    List(ListRequest),
    Stat(StatRequest),
    Read(ReadRequest),
    Write(WriteRequest),
    Mkdir(MkdirRequest),
    Rename(RenameRequest),
    Delete(DeleteRequest),
    TransferToStorage(TransferToStorageRequest),
    TransferFromStorage(TransferFromStorageRequest),
    TransferToBlob(TransferToBlobRequest),
    TransferFromBlob(TransferFromBlobRequest),
}

impl SftpRequest {
    /// Stable operation name for logging and metrics.
    pub const fn op_name(&self) -> &'static str {
        match self {
            Self::List(_) => "list",
            Self::Stat(_) => "stat",
            Self::Read(_) => "read",
            Self::Write(_) => "write",
            Self::Mkdir(_) => "mkdir",
            Self::Rename(_) => "rename",
            Self::Delete(_) => "delete",
            Self::TransferToStorage(_) => "transfer_to_storage",
            Self::TransferFromStorage(_) => "transfer_from_storage",
            Self::TransferToBlob(_) => "transfer_to_blob",
            Self::TransferFromBlob(_) => "transfer_from_blob",
        }
    }

    /// Secondary connection ID accessed by Option B streaming transfers, so the
    /// host `LaunchSlot` guard enforces `RunPermissions.connections` on BOTH
    /// the SFTP connection and the storage connection.
    pub fn secondary_connection_id(&self) -> Option<&str> {
        match self {
            Self::TransferToStorage(req) => Some(req.storage_connection_id.as_str()),
            Self::TransferFromStorage(req) => Some(req.storage_connection_id.as_str()),
            _ => None,
        }
    }
}

/// Tagged SFTP result returned by `POST /v1/sftp/call`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SftpResponse {
    List(ListResponse),
    Stat(StatResponse),
    Read(ReadResponse),
    Write(WriteResponse),
    Mkdir(MkdirResponse),
    Rename(RenameResponse),
    Delete(DeleteResponse),
    TransferToStorage(TransferToStorageResponse),
    TransferFromStorage(TransferFromStorageResponse),
    TransferToBlob(TransferToBlobResponse),
    TransferFromBlob(TransferFromBlobResponse),
}

/// Stable error classification shared across host, workflow API, and WASM agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SftpErrorCode {
    NotFound,
    PermissionDenied,
    AlreadyExists,
    PathOutsideBase,
    FileTooLarge,
    ConnectionDenied,
    HostKeyMismatch,
    AuthFailed,
    Timeout,
    InvalidRequest,
    Unsupported,
    IoError,
    StorageError,
}

impl SftpErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "NOT_FOUND",
            Self::PermissionDenied => "PERMISSION_DENIED",
            Self::AlreadyExists => "ALREADY_EXISTS",
            Self::PathOutsideBase => "PATH_OUTSIDE_BASE",
            Self::FileTooLarge => "FILE_TOO_LARGE",
            Self::ConnectionDenied => "CONNECTION_DENIED",
            Self::HostKeyMismatch => "HOST_KEY_MISMATCH",
            Self::AuthFailed => "AUTH_FAILED",
            Self::Timeout => "TIMEOUT",
            Self::InvalidRequest => "INVALID_REQUEST",
            Self::Unsupported => "UNSUPPORTED",
            Self::IoError => "IO_ERROR",
            Self::StorageError => "STORAGE_ERROR",
        }
    }

    pub const fn is_retryable(self) -> bool {
        matches!(self, Self::Timeout | Self::IoError)
    }

    pub const fn http_status(self) -> u16 {
        match self {
            Self::InvalidRequest | Self::FileTooLarge => 400,
            Self::ConnectionDenied | Self::PermissionDenied | Self::PathOutsideBase => 403,
            Self::NotFound => 404,
            Self::AlreadyExists => 409,
            Self::Timeout => 504,
            Self::Unsupported => 501,
            Self::HostKeyMismatch | Self::AuthFailed | Self::IoError | Self::StorageError => 502,
        }
    }
}

/// Structured SFTP error returned across the workflow API boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SftpError {
    pub code: SftpErrorCode,
    pub message: String,
    pub retryable: bool,
}

impl SftpError {
    pub fn new(code: SftpErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: code.is_retryable(),
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(SftpErrorCode::InvalidRequest, message)
    }

    pub fn outside_base(message: impl Into<String>) -> Self {
        Self::new(SftpErrorCode::PathOutsideBase, message)
    }

    pub fn too_large(message: impl Into<String>) -> Self {
        Self::new(SftpErrorCode::FileTooLarge, message)
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self::new(SftpErrorCode::Timeout, message)
    }

    pub fn io(message: impl Into<String>) -> Self {
        Self::new(SftpErrorCode::IoError, message)
    }

    pub fn storage(message: impl Into<String>) -> Self {
        Self::new(SftpErrorCode::StorageError, message)
    }
}

impl std::fmt::Display for SftpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for SftpError {}

/// One SSH host public key returned by `POST /api/runtime/connections/ssh-keyscan`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshKeyscanKey {
    pub algorithm: String,
    pub fingerprint: String,
    pub public_key: String,
}

/// Response from `POST /api/runtime/connections/ssh-keyscan`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshKeyscanResult {
    pub host: String,
    pub port: u16,
    pub keys: Vec<SshKeyscanKey>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_round_trips_and_reports_secondary_connection_for_option_b() {
        let req = SftpRequest::TransferToStorage(TransferToStorageRequest {
            source_path: "/incoming/orders.csv".into(),
            storage_connection_id: "conn-s3-1".into(),
            bucket: "imports".into(),
            key: "2026/orders.csv".into(),
            content_type: Some("text/csv".into()),
            max_bytes: Some(1024 * 1024),
        });
        assert_eq!(req.op_name(), "transfer_to_storage");
        assert_eq!(req.secondary_connection_id(), Some("conn-s3-1"));

        let wire = serde_json::to_string(&req).unwrap();
        let back: SftpRequest = serde_json::from_str(&wire).unwrap();
        assert_eq!(back, req);

        let read = SftpRequest::Read(ReadRequest {
            path: "/incoming/small.txt".into(),
            offset: Some(0),
            max_bytes: Some(4096),
            as_text: true,
        });
        assert_eq!(read.secondary_connection_id(), None);
    }
}

#![allow(clippy::result_large_err)]
// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! SFTP file operations and host-streamed storage transfers — WebAssembly Component.
//!
//! All SFTP sessions are authenticated and opened on the host through `seal`
//! over `/v1/connections/{id}/sftp`. The component never sees SSH credentials,
//! private keys, passwords, or raw network sockets.

pub mod sftp_client;

use runtara_agent_kit::{AgentError, RawConnection, require_connection};
use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use runtara_sftp_contract::{
    DeleteRequest, ListRequest, MkdirRequest, ReadRequest, RenameRequest, SftpEntry, SftpEntryKind,
    SftpError, SftpErrorCode, SftpRequest, SftpResponse, StatRequest, TransferFromStorageRequest,
    TransferToStorageRequest, WriteMode, WriteRequest,
};
use serde::{Deserialize, Serialize};
use sftp_client::{HostSftpClient, SftpClient};

fn require_connection_id(connection: &Option<RawConnection>) -> Result<&str, AgentError> {
    let conn = require_connection(connection, "SFTP")?;
    let id = conn.connection_id.trim();
    if id.is_empty() {
        return Err(AgentError::permanent(
            "SFTP_MISSING_CONNECTION",
            "SFTP step requires a connection with a non-empty connection_id",
        ));
    }
    Ok(id)
}

fn map_sftp_error(err: SftpError) -> AgentError {
    let code = match err.code {
        SftpErrorCode::ConnectionDenied => "SFTP_CONNECTION_DENIED",
        SftpErrorCode::HostKeyMismatch => "SFTP_HOST_KEY_MISMATCH",
        SftpErrorCode::AuthFailed => "SFTP_AUTH_FAILED",
        SftpErrorCode::PathOutsideBase => "SFTP_PATH_OUTSIDE_BASE",
        SftpErrorCode::NotFound => "SFTP_NOT_FOUND",
        SftpErrorCode::AlreadyExists => "SFTP_ALREADY_EXISTS",
        SftpErrorCode::PermissionDenied => "SFTP_PERMISSION_DENIED",
        SftpErrorCode::FileTooLarge => "SFTP_FILE_TOO_LARGE",
        SftpErrorCode::InvalidRequest => "SFTP_INVALID_REQUEST",
        SftpErrorCode::Unsupported => "SFTP_UNSUPPORTED",
        SftpErrorCode::Timeout => "SFTP_TIMEOUT",
        SftpErrorCode::IoError => "SFTP_IO_ERROR",
        SftpErrorCode::StorageError => "SFTP_STORAGE_ERROR",
    };
    if err.retryable {
        AgentError::transient(code, err.message)
    } else {
        AgentError::permanent(code, err.message)
    }
}

fn parse_write_mode(mode: Option<&str>) -> Result<WriteMode, AgentError> {
    match mode.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("overwrite") => Ok(WriteMode::Overwrite),
        Some("create_new") | Some("create-new") => Ok(WriteMode::CreateNew),
        Some("append") => Ok(WriteMode::Append),
        Some(other) => Err(AgentError::permanent(
            "SFTP_INVALID_REQUEST",
            format!(
                "Unsupported write mode '{other}'; expected 'overwrite', 'create_new', or 'append'"
            ),
        )),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "SFTP Entry")]
pub struct SftpEntryOutput {
    #[field(display_name = "Name")]
    pub name: String,
    #[field(display_name = "Path")]
    pub path: String,
    #[field(
        display_name = "Kind",
        description = "file, directory, symlink, or other"
    )]
    pub kind: String,
    #[field(display_name = "Size Bytes", description = "Size in bytes")]
    pub size_bytes: u64,
    #[field(
        display_name = "Modified At",
        description = "RFC-3339 last-modified timestamp"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_at: Option<String>,
    #[field(display_name = "Permissions", description = "POSIX mode bits")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<u32>,
}

impl From<SftpEntry> for SftpEntryOutput {
    fn from(entry: SftpEntry) -> Self {
        let kind = match entry.kind {
            SftpEntryKind::File => "file",
            SftpEntryKind::Directory => "directory",
            SftpEntryKind::Symlink => "symlink",
            SftpEntryKind::Other => "other",
        };
        Self {
            name: entry.name,
            path: entry.path,
            kind: kind.to_string(),
            size_bytes: entry.size_bytes,
            modified_at: entry.modified_at,
            permissions: entry.permissions,
        }
    }
}

// ============================================================================
// 1. list
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "SFTP List Input")]
pub struct ListInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Path",
        description = "Remote directory path (relative to connection base_path if configured)",
        example = "/incoming"
    )]
    pub path: String,

    #[field(
        display_name = "Max Entries",
        description = "Maximum number of entries to return (default 1000, cap 10000)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_entries: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "SFTP List Output")]
pub struct ListOutput {
    #[field(display_name = "Path")]
    pub path: String,
    #[field(display_name = "Entries")]
    pub entries: Vec<SftpEntryOutput>,
    #[field(display_name = "Truncated")]
    pub truncated: bool,
}

pub async fn run_list<C: SftpClient>(
    client: &C,
    input: ListInput,
) -> Result<ListOutput, AgentError> {
    let connection_id = require_connection_id(&input._connection)?;
    let resp = client
        .call(
            connection_id,
            SftpRequest::List(ListRequest {
                path: input.path,
                max_entries: input.max_entries.map(|n| n as usize),
            }),
        )
        .await
        .map_err(map_sftp_error)?;
    match resp {
        SftpResponse::List(r) => Ok(ListOutput {
            path: r.path,
            entries: r.entries.into_iter().map(Into::into).collect(),
            truncated: r.truncated,
        }),
        _ => Err(AgentError::permanent(
            "SFTP_INVALID_RESPONSE",
            "Unexpected response variant for sftp/list",
        )),
    }
}

#[capability(
    id = "list",
    module = "sftp",
    display_name = "List Directory",
    summary = "List the files in a folder on your SFTP server.",
    description = "List files and subdirectories in a remote SFTP directory.",
    side_effects = false,
    idempotent = true,
    errors(
        permanent(
            "SFTP_CONNECTION_DENIED",
            "SFTP connection is not permitted for this run"
        ),
        permanent(
            "SFTP_HOST_KEY_MISMATCH",
            "Remote SSH host key did not match pinned host_keys"
        ),
        permanent("SFTP_AUTH_FAILED", "SSH authentication failed"),
        permanent(
            "SFTP_PATH_OUTSIDE_BASE",
            "Path escapes the connection's configured base_path"
        ),
        permanent("SFTP_NOT_FOUND", "Remote directory was not found"),
        transient("SFTP_TIMEOUT", "SFTP operation timed out"),
        transient("SFTP_IO_ERROR", "Transient SFTP transport or protocol error")
    )
)]
pub async fn list(input: ListInput) -> Result<ListOutput, AgentError> {
    run_list(&HostSftpClient, input).await
}

// ============================================================================
// 2. stat
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "SFTP Stat Input")]
pub struct StatInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Path",
        description = "Remote file or directory path to inspect",
        example = "/incoming/orders.csv"
    )]
    pub path: String,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "SFTP Stat Output")]
pub struct StatOutput {
    #[field(display_name = "Entry")]
    pub entry: SftpEntryOutput,
}

pub async fn run_stat<C: SftpClient>(
    client: &C,
    input: StatInput,
) -> Result<StatOutput, AgentError> {
    let connection_id = require_connection_id(&input._connection)?;
    let resp = client
        .call(
            connection_id,
            SftpRequest::Stat(StatRequest { path: input.path }),
        )
        .await
        .map_err(map_sftp_error)?;
    match resp {
        SftpResponse::Stat(r) => Ok(StatOutput {
            entry: r.entry.into(),
        }),
        _ => Err(AgentError::permanent(
            "SFTP_INVALID_RESPONSE",
            "Unexpected response variant for sftp/stat",
        )),
    }
}

#[capability(
    id = "stat",
    module = "sftp",
    display_name = "Stat Path",
    summary = "Check the size, kind and last change of a file or folder.",
    description = "Inspect metadata (size, kind, permissions, modified time) for a remote SFTP path.",
    side_effects = false,
    idempotent = true
)]
pub async fn stat(input: StatInput) -> Result<StatOutput, AgentError> {
    run_stat(&HostSftpClient, input).await
}

// ============================================================================
// 3. read
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "SFTP Read File Input")]
pub struct ReadInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Path",
        description = "Remote file path to download",
        example = "/incoming/orders.csv"
    )]
    pub path: String,

    #[field(
        display_name = "As Text",
        summary = "Get the file as text.",
        description = "Return UTF-8 text in content_text instead of base64 in content_base64 (default false)",
        default = "false"
    )]
    #[serde(default)]
    pub as_text: bool,

    #[field(
        display_name = "Offset",
        description = "Optional byte offset to start reading from (for chunked reads)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,

    #[field(
        display_name = "Max Bytes",
        description = "Maximum bytes to read (default / hard cap 16 MiB; use transfer-to-storage for larger files)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "SFTP Read File Output")]
pub struct ReadOutput {
    #[field(display_name = "Path")]
    pub path: String,
    #[field(display_name = "Content Base64")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_base64: Option<String>,
    #[field(display_name = "Content Text")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_text: Option<String>,
    #[field(display_name = "Size Bytes")]
    pub size_bytes: u64,
    #[field(display_name = "Total Size Bytes")]
    pub total_size_bytes: u64,
    #[field(display_name = "Offset")]
    pub offset: u64,
    #[field(
        display_name = "EOF",
        description = "True if the read reached end-of-file"
    )]
    pub eof: bool,
}

pub async fn run_read<C: SftpClient>(
    client: &C,
    input: ReadInput,
) -> Result<ReadOutput, AgentError> {
    let connection_id = require_connection_id(&input._connection)?;
    let resp = client
        .call(
            connection_id,
            SftpRequest::Read(ReadRequest {
                path: input.path,
                offset: input.offset,
                max_bytes: input.max_bytes,
                as_text: input.as_text,
            }),
        )
        .await
        .map_err(map_sftp_error)?;
    match resp {
        SftpResponse::Read(r) => Ok(ReadOutput {
            path: r.path,
            content_base64: r.content_base64,
            content_text: r.content_text,
            size_bytes: r.size_bytes,
            total_size_bytes: r.total_size_bytes,
            offset: r.offset,
            eof: r.eof,
        }),
        _ => Err(AgentError::permanent(
            "SFTP_INVALID_RESPONSE",
            "Unexpected response variant for sftp/read",
        )),
    }
}

#[capability(
    id = "read",
    module = "sftp",
    display_name = "Read File",
    summary = "Get a file from your SFTP server.",
    description = "Download a bounded file (or byte range via offset/max_bytes) from an SFTP server. For files over 16 MiB, use transfer-to-storage.",
    side_effects = false,
    idempotent = true
)]
pub async fn read(input: ReadInput) -> Result<ReadOutput, AgentError> {
    run_read(&HostSftpClient, input).await
}

// ============================================================================
// 4. write
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "SFTP Write File Input")]
pub struct WriteInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Path",
        description = "Remote destination file path",
        example = "/outgoing/report.csv"
    )]
    pub path: String,

    #[field(
        display_name = "Content Text",
        summary = "The file's contents, as text.",
        description = "UTF-8 file contents (provide either content_text or content_base64)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_text: Option<String>,

    #[field(
        display_name = "Content Base64",
        summary = "The file's contents, as encoded binary data.",
        description = "Base64-encoded binary file contents (provide either content_text or content_base64)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_base64: Option<String>,

    #[field(
        display_name = "Mode",
        description = "Write mode: 'overwrite' (default), 'create_new', or 'append'",
        default = "overwrite"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,

    #[field(
        display_name = "Create Parents",
        description = "Create missing parent directories before writing (default false)",
        default = "false"
    )]
    #[serde(default)]
    pub create_parents: bool,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "SFTP Write File Output")]
pub struct WriteOutput {
    #[field(display_name = "Path")]
    pub path: String,
    #[field(display_name = "Bytes Written")]
    pub bytes_written: u64,
}

pub async fn run_write<C: SftpClient>(
    client: &C,
    input: WriteInput,
) -> Result<WriteOutput, AgentError> {
    let connection_id = require_connection_id(&input._connection)?;
    let mode = parse_write_mode(input.mode.as_deref())?;
    let resp = client
        .call(
            connection_id,
            SftpRequest::Write(WriteRequest {
                path: input.path,
                content_base64: input.content_base64,
                content_text: input.content_text,
                mode,
                create_parents: input.create_parents,
            }),
        )
        .await
        .map_err(map_sftp_error)?;
    match resp {
        SftpResponse::Write(r) => Ok(WriteOutput {
            path: r.path,
            bytes_written: r.bytes_written,
        }),
        _ => Err(AgentError::permanent(
            "SFTP_INVALID_RESPONSE",
            "Unexpected response variant for sftp/write",
        )),
    }
}

#[capability(
    id = "write",
    module = "sftp",
    display_name = "Write File",
    summary = "Save a file to your SFTP server.",
    description = "Upload a bounded file to an SFTP server. For large files, use transfer-from-storage.",
    side_effects = true,
    idempotent = false
)]
pub async fn write(input: WriteInput) -> Result<WriteOutput, AgentError> {
    run_write(&HostSftpClient, input).await
}

// ============================================================================
// 5. mkdir
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "SFTP Create Directory Input")]
pub struct MkdirInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Path",
        description = "Remote directory path to create",
        example = "/outgoing/2026-12"
    )]
    pub path: String,

    #[field(
        display_name = "Recursive",
        description = "Create missing parent directories as needed (default false)",
        default = "false"
    )]
    #[serde(default)]
    pub recursive: bool,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "SFTP Create Directory Output")]
pub struct MkdirOutput {
    #[field(display_name = "Path")]
    pub path: String,
}

pub async fn run_mkdir<C: SftpClient>(
    client: &C,
    input: MkdirInput,
) -> Result<MkdirOutput, AgentError> {
    let connection_id = require_connection_id(&input._connection)?;
    let resp = client
        .call(
            connection_id,
            SftpRequest::Mkdir(MkdirRequest {
                path: input.path,
                recursive: input.recursive,
            }),
        )
        .await
        .map_err(map_sftp_error)?;
    match resp {
        SftpResponse::Mkdir(r) => Ok(MkdirOutput { path: r.path }),
        _ => Err(AgentError::permanent(
            "SFTP_INVALID_RESPONSE",
            "Unexpected response variant for sftp/mkdir",
        )),
    }
}

#[capability(
    id = "mkdir",
    module = "sftp",
    display_name = "Create Directory",
    summary = "Create a folder on your SFTP server.",
    description = "Create a remote directory on an SFTP server.",
    side_effects = true,
    idempotent = true
)]
pub async fn mkdir(input: MkdirInput) -> Result<MkdirOutput, AgentError> {
    run_mkdir(&HostSftpClient, input).await
}

// ============================================================================
// 6. rename
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "SFTP Rename Input")]
pub struct RenameInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "From",
        description = "Existing remote path to move or rename",
        example = "/incoming/orders.csv"
    )]
    pub from: String,

    #[field(
        display_name = "To",
        description = "New remote path",
        example = "/processed/orders.csv"
    )]
    pub to: String,

    #[field(
        display_name = "Overwrite",
        description = "Replace destination if it already exists (default false)",
        default = "false"
    )]
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "SFTP Rename Output")]
pub struct RenameOutput {
    #[field(display_name = "From")]
    pub from: String,
    #[field(display_name = "To")]
    pub to: String,
}

pub async fn run_rename<C: SftpClient>(
    client: &C,
    input: RenameInput,
) -> Result<RenameOutput, AgentError> {
    let connection_id = require_connection_id(&input._connection)?;
    let resp = client
        .call(
            connection_id,
            SftpRequest::Rename(RenameRequest {
                from: input.from,
                to: input.to,
                overwrite: input.overwrite,
            }),
        )
        .await
        .map_err(map_sftp_error)?;
    match resp {
        SftpResponse::Rename(r) => Ok(RenameOutput {
            from: r.from,
            to: r.to,
        }),
        _ => Err(AgentError::permanent(
            "SFTP_INVALID_RESPONSE",
            "Unexpected response variant for sftp/rename",
        )),
    }
}

#[capability(
    id = "rename",
    module = "sftp",
    display_name = "Rename / Move",
    summary = "Rename or move a file or folder on your SFTP server.",
    description = "Rename or move a file or directory on an SFTP server.",
    side_effects = true,
    idempotent = false
)]
pub async fn rename(input: RenameInput) -> Result<RenameOutput, AgentError> {
    run_rename(&HostSftpClient, input).await
}

// ============================================================================
// 7. delete
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "SFTP Delete Input")]
pub struct DeleteInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Path",
        description = "Remote file or directory path to delete",
        example = "/incoming/orders.csv"
    )]
    pub path: String,

    #[field(
        display_name = "Recursive",
        description = "Delete a directory and all its contents recursively (default false)",
        default = "false"
    )]
    #[serde(default)]
    pub recursive: bool,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "SFTP Delete Output")]
pub struct DeleteOutput {
    #[field(display_name = "Path")]
    pub path: String,
    #[field(display_name = "Deleted")]
    pub deleted: bool,
}

pub async fn run_delete<C: SftpClient>(
    client: &C,
    input: DeleteInput,
) -> Result<DeleteOutput, AgentError> {
    let connection_id = require_connection_id(&input._connection)?;
    let resp = client
        .call(
            connection_id,
            SftpRequest::Delete(DeleteRequest {
                path: input.path,
                recursive: input.recursive,
            }),
        )
        .await
        .map_err(map_sftp_error)?;
    match resp {
        SftpResponse::Delete(r) => Ok(DeleteOutput {
            path: r.path,
            deleted: r.deleted,
        }),
        _ => Err(AgentError::permanent(
            "SFTP_INVALID_RESPONSE",
            "Unexpected response variant for sftp/delete",
        )),
    }
}

#[capability(
    id = "delete",
    module = "sftp",
    display_name = "Delete Path",
    summary = "Delete a file or folder on your SFTP server.",
    description = "Delete a remote file or directory on an SFTP server.",
    side_effects = true,
    idempotent = true
)]
pub async fn delete(input: DeleteInput) -> Result<DeleteOutput, AgentError> {
    run_delete(&HostSftpClient, input).await
}

// ============================================================================
// 8. transfer-to-storage (Option B: host-streamed SFTP -> S3/object storage)
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "SFTP Transfer To Storage Input")]
pub struct TransferToStorageInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Source Path",
        description = "Remote SFTP file path to stream",
        example = "/exports/2026-12-15.parquet"
    )]
    pub source_path: String,

    #[field(
        display_name = "Storage Connection ID",
        description = "Tenant object-storage connection ID (s3_compatible or aws_credentials)",
        example = "conn_storage_exports"
    )]
    pub storage_connection_id: String,

    #[field(
        display_name = "Bucket",
        description = "Destination storage bucket",
        example = "etl-staging"
    )]
    pub bucket: String,

    #[field(
        display_name = "Key",
        description = "Destination object key",
        example = "sftp/2026-12-15.parquet"
    )]
    pub key: String,

    #[field(
        display_name = "Content Type",
        description = "Optional Content-Type header for the stored object"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,

    #[field(
        display_name = "Max Bytes",
        description = "Maximum bytes allowed for this transfer (default 5 GiB)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "SFTP Transfer To Storage Output")]
pub struct TransferToStorageOutput {
    #[field(display_name = "Source Path")]
    pub source_path: String,
    #[field(display_name = "Bucket")]
    pub bucket: String,
    #[field(display_name = "Key")]
    pub key: String,
    #[field(display_name = "Bytes Transferred")]
    pub bytes_transferred: u64,
    #[field(display_name = "SHA-256")]
    pub sha256: String,
    #[field(display_name = "ETag")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
}

pub async fn run_transfer_to_storage<C: SftpClient>(
    client: &C,
    input: TransferToStorageInput,
) -> Result<TransferToStorageOutput, AgentError> {
    let connection_id = require_connection_id(&input._connection)?;
    let resp = client
        .call(
            connection_id,
            SftpRequest::TransferToStorage(TransferToStorageRequest {
                source_path: input.source_path,
                storage_connection_id: input.storage_connection_id,
                bucket: input.bucket,
                key: input.key,
                content_type: input.content_type,
                max_bytes: input.max_bytes,
            }),
        )
        .await
        .map_err(map_sftp_error)?;
    match resp {
        SftpResponse::TransferToStorage(r) => Ok(TransferToStorageOutput {
            source_path: r.source_path,
            bucket: r.bucket,
            key: r.key,
            bytes_transferred: r.bytes_transferred,
            sha256: r.sha256,
            etag: r.etag,
        }),
        _ => Err(AgentError::permanent(
            "SFTP_INVALID_RESPONSE",
            "Unexpected response variant for sftp/transfer-to-storage",
        )),
    }
}

#[capability(
    id = "transfer-to-storage",
    module = "sftp",
    display_name = "Transfer File to Storage",
    summary = "Copy a file of any size from your SFTP server to cloud storage.",
    description = "Stream a file of arbitrary size directly from an SFTP server into a tenant object-storage connection without loading file bytes into workflow memory or checkpoints.",
    side_effects = true,
    idempotent = true
)]
pub async fn transfer_to_storage(
    input: TransferToStorageInput,
) -> Result<TransferToStorageOutput, AgentError> {
    run_transfer_to_storage(&HostSftpClient, input).await
}

// ============================================================================
// 9. transfer-from-storage (Option B: host-streamed S3/object storage -> SFTP)
// ============================================================================

fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "SFTP Transfer From Storage Input")]
pub struct TransferFromStorageInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Storage Connection ID",
        description = "Tenant object-storage connection ID (s3_compatible or aws_credentials)",
        example = "conn_storage_exports"
    )]
    pub storage_connection_id: String,

    #[field(
        display_name = "Bucket",
        description = "Source storage bucket",
        example = "etl-staging"
    )]
    pub bucket: String,

    #[field(
        display_name = "Key",
        description = "Source object key",
        example = "outgoing/2026-12-15.parquet"
    )]
    pub key: String,

    #[field(
        display_name = "Destination Path",
        description = "Destination remote SFTP file path",
        example = "/uploads/2026-12-15.parquet"
    )]
    pub destination_path: String,

    #[field(
        display_name = "Mode",
        description = "Write mode: 'overwrite' (default), 'create_new', or 'append'",
        default = "overwrite"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,

    #[field(
        display_name = "Create Parents",
        description = "Create missing parent directories before writing (default false)",
        default = "false"
    )]
    #[serde(default)]
    pub create_parents: bool,

    #[field(
        display_name = "Atomic",
        description = "Stream to a sibling temporary file and rename into place (default true for overwrite)",
        default = "true"
    )]
    #[serde(default = "default_true")]
    pub atomic: bool,

    #[field(
        display_name = "Max Bytes",
        description = "Maximum bytes allowed for this transfer (default 5 GiB)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "SFTP Transfer From Storage Output")]
pub struct TransferFromStorageOutput {
    #[field(display_name = "Destination Path")]
    pub destination_path: String,
    #[field(display_name = "Bucket")]
    pub bucket: String,
    #[field(display_name = "Key")]
    pub key: String,
    #[field(display_name = "Bytes Transferred")]
    pub bytes_transferred: u64,
    #[field(display_name = "SHA-256")]
    pub sha256: String,
}

pub async fn run_transfer_from_storage<C: SftpClient>(
    client: &C,
    input: TransferFromStorageInput,
) -> Result<TransferFromStorageOutput, AgentError> {
    let connection_id = require_connection_id(&input._connection)?;
    let mode = parse_write_mode(input.mode.as_deref())?;
    let resp = client
        .call(
            connection_id,
            SftpRequest::TransferFromStorage(TransferFromStorageRequest {
                storage_connection_id: input.storage_connection_id,
                bucket: input.bucket,
                key: input.key,
                destination_path: input.destination_path,
                mode,
                create_parents: input.create_parents,
                atomic: input.atomic,
                max_bytes: input.max_bytes,
            }),
        )
        .await
        .map_err(map_sftp_error)?;
    match resp {
        SftpResponse::TransferFromStorage(r) => Ok(TransferFromStorageOutput {
            destination_path: r.destination_path,
            bucket: r.bucket,
            key: r.key,
            bytes_transferred: r.bytes_transferred,
            sha256: r.sha256,
        }),
        _ => Err(AgentError::permanent(
            "SFTP_INVALID_RESPONSE",
            "Unexpected response variant for sftp/transfer-from-storage",
        )),
    }
}

#[capability(
    id = "transfer-from-storage",
    module = "sftp",
    display_name = "Transfer File from Storage",
    summary = "Copy a file of any size from cloud storage to your SFTP server.",
    description = "Stream an object of arbitrary size directly from a tenant object-storage connection onto an SFTP server without loading file bytes into workflow memory or checkpoints.",
    side_effects = true,
    idempotent = false
)]
pub async fn transfer_from_storage(
    input: TransferFromStorageInput,
) -> Result<TransferFromStorageOutput, AgentError> {
    run_transfer_from_storage(&HostSftpClient, input).await
}

// ============================================================================
// BlobRef Streaming Capabilities (`transfer-to-blob`, `transfer-from-blob`)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, CapabilityInput)]
pub struct TransferToBlobInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(
        display_name = "Source Path",
        description = "Remote SFTP file path to stream"
    )]
    pub source_path: String,
    #[serde(default)]
    #[field(
        display_name = "Filename",
        summary = "A name for the kept file, if not the file's own.",
        description = "Optional filename override for the BlobRef"
    )]
    pub filename: Option<String>,
    #[serde(default)]
    #[field(
        display_name = "Content Type",
        description = "Optional MIME media type"
    )]
    pub content_type: Option<String>,
    #[serde(default)]
    #[field(
        display_name = "Max Bytes",
        description = "Optional maximum transfer size in bytes"
    )]
    pub max_bytes: Option<u64>,
    #[serde(default)]
    #[field(
        display_name = "Idempotency Key",
        description = "Optional idempotency key for retry deduplication"
    )]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, CapabilityOutput)]
pub struct TransferToBlobOutput {
    #[field(
        display_name = "Source Path",
        description = "Canonical remote SFTP path transferred"
    )]
    pub source_path: String,
    #[field(
        display_name = "Blob",
        description = "Canonical opaque BlobRef JSON object ({ \"$runtaraBlob\", \"filename\", \"contentType\", \"sizeBytes\", \"sha256\" })"
    )]
    pub blob: serde_json::Value,
}

async fn run_transfer_to_blob<C: SftpClient>(
    client: &C,
    input: TransferToBlobInput,
) -> Result<TransferToBlobOutput, AgentError> {
    let connection_id = require_connection_id(&input._connection)?;
    let resp = client
        .call(
            connection_id,
            SftpRequest::TransferToBlob(runtara_sftp_contract::TransferToBlobRequest {
                source_path: input.source_path,
                filename: input.filename,
                content_type: input.content_type,
                max_bytes: input.max_bytes,
                idempotency_key: input.idempotency_key,
            }),
        )
        .await
        .map_err(map_sftp_error)?;
    match resp {
        SftpResponse::TransferToBlob(r) => {
            let blob = runtara_dsl::BlobRef {
                blob_id: r.blob_id,
                filename: r.filename,
                content_type: r.content_type,
                size_bytes: r.size_bytes,
                sha256: Some(r.sha256),
            }
            .to_value();
            Ok(TransferToBlobOutput {
                source_path: r.source_path,
                blob,
            })
        }
        _ => Err(AgentError::permanent(
            "SFTP_PROTOCOL_ERROR",
            "unexpected SFTP response variant for transfer-to-blob",
        )),
    }
}

#[capability(
    id = "transfer-to-blob",
    module = "sftp",
    display_name = "Transfer File to BlobRef",
    summary = "Get a file from your SFTP server and keep it for later steps.",
    description = "Stream a remote SFTP file directly into Runtara BlobStore on the host without loading file bytes into WASM memory, returning an opaque BlobRef.",
    side_effects = false,
    idempotent = true
)]
pub async fn transfer_to_blob(
    input: TransferToBlobInput,
) -> Result<TransferToBlobOutput, AgentError> {
    run_transfer_to_blob(&HostSftpClient, input).await
}

#[derive(Debug, Clone, Serialize, Deserialize, CapabilityInput)]
pub struct TransferFromBlobInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,
    #[field(
        display_name = "Blob",
        summary = "The file an earlier step kept.",
        description = "Canonical BlobRef object ({ \"$runtaraBlob\": \"blob_...\" }) or blob ID string"
    )]
    pub blob: serde_json::Value,
    #[field(
        display_name = "Destination Path",
        description = "Remote SFTP destination file path"
    )]
    pub destination_path: String,
    #[serde(default)]
    #[field(
        display_name = "Mode",
        description = "Write mode: overwrite (default), create_new, or append"
    )]
    pub mode: Option<String>,
    #[serde(default)]
    #[field(
        display_name = "Create Parents",
        description = "Create missing parent directories"
    )]
    pub create_parents: bool,
    #[serde(default = "default_true_flag")]
    #[field(
        display_name = "Atomic",
        description = "Stream to temp sibling and atomically rename (default: true)"
    )]
    pub atomic: bool,
    #[serde(default)]
    #[field(
        display_name = "Max Bytes",
        description = "Optional maximum transfer size in bytes"
    )]
    pub max_bytes: Option<u64>,
}

fn default_true_flag() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, CapabilityOutput)]
pub struct TransferFromBlobOutput {
    #[field(display_name = "Blob ID", description = "Source blob identifier")]
    pub blob_id: String,
    #[field(
        display_name = "Destination Path",
        description = "Canonical remote SFTP path written"
    )]
    pub destination_path: String,
    #[field(
        display_name = "Bytes Transferred",
        description = "Exact bytes written"
    )]
    pub bytes_transferred: u64,
    #[field(
        display_name = "SHA-256",
        description = "SHA-256 hex digest of transferred bytes"
    )]
    pub sha256: String,
}

fn extract_sftp_blob_id(val: &serde_json::Value) -> Result<String, AgentError> {
    if let Some(s) = val.as_str() {
        return Ok(s.to_owned());
    }
    if let Some(id) = val
        .as_object()
        .and_then(|o| o.get(runtara_dsl::blob_ref::BLOB_REF_SENTINEL_KEY))
        .and_then(serde_json::Value::as_str)
    {
        return Ok(id.to_owned());
    }
    Err(AgentError::permanent(
        "INVALID_BLOB_REF",
        "expected a canonical BlobRef object {\"$runtaraBlob\": \"blob_...\"} or blob ID string",
    ))
}

async fn run_transfer_from_blob<C: SftpClient>(
    client: &C,
    input: TransferFromBlobInput,
) -> Result<TransferFromBlobOutput, AgentError> {
    let connection_id = require_connection_id(&input._connection)?;
    let blob_id = extract_sftp_blob_id(&input.blob)?;
    let mode = parse_write_mode(input.mode.as_deref())?;
    let resp = client
        .call(
            connection_id,
            SftpRequest::TransferFromBlob(runtara_sftp_contract::TransferFromBlobRequest {
                blob_id,
                destination_path: input.destination_path,
                mode,
                create_parents: input.create_parents,
                atomic: input.atomic,
                max_bytes: input.max_bytes,
            }),
        )
        .await
        .map_err(map_sftp_error)?;
    match resp {
        SftpResponse::TransferFromBlob(r) => Ok(TransferFromBlobOutput {
            blob_id: r.blob_id,
            destination_path: r.destination_path,
            bytes_transferred: r.bytes_transferred,
            sha256: r.sha256,
        }),
        _ => Err(AgentError::permanent(
            "SFTP_PROTOCOL_ERROR",
            "unexpected SFTP response variant for transfer-from-blob",
        )),
    }
}

#[capability(
    id = "transfer-from-blob",
    module = "sftp",
    display_name = "Transfer File from BlobRef",
    summary = "Save a file kept by an earlier step to your SFTP server.",
    description = "Stream a stored BlobRef directly onto an SFTP server on the host without loading file bytes into WASM memory.",
    side_effects = true,
    idempotent = false
)]
pub async fn transfer_from_blob(
    input: TransferFromBlobInput,
) -> Result<TransferFromBlobOutput, AgentError> {
    run_transfer_from_blob(&HostSftpClient, input).await
}

// ============================================================================
// AgentInfo assembler (host-only)
// ============================================================================

#[cfg(not(target_arch = "wasm32"))]
pub fn agent_info() -> runtara_dsl::agent_meta::AgentInfo {
    use runtara_dsl::agent_meta::{
        AgentInfo, CapabilityMeta, InputTypeMeta, OutputTypeMeta, capability_to_api_with_types,
    };
    use std::collections::HashMap;

    let caps: &[&'static CapabilityMeta] = &[
        &__CAPABILITY_META_LIST,
        &__CAPABILITY_META_STAT,
        &__CAPABILITY_META_READ,
        &__CAPABILITY_META_WRITE,
        &__CAPABILITY_META_MKDIR,
        &__CAPABILITY_META_RENAME,
        &__CAPABILITY_META_DELETE,
        &__CAPABILITY_META_TRANSFER_TO_STORAGE,
        &__CAPABILITY_META_TRANSFER_FROM_STORAGE,
        &__CAPABILITY_META_TRANSFER_TO_BLOB,
        &__CAPABILITY_META_TRANSFER_FROM_BLOB,
    ];

    let input_types: HashMap<&'static str, &'static InputTypeMeta> = [
        ("ListInput", &__INPUT_META_ListInput),
        ("StatInput", &__INPUT_META_StatInput),
        ("ReadInput", &__INPUT_META_ReadInput),
        ("WriteInput", &__INPUT_META_WriteInput),
        ("MkdirInput", &__INPUT_META_MkdirInput),
        ("RenameInput", &__INPUT_META_RenameInput),
        ("DeleteInput", &__INPUT_META_DeleteInput),
        (
            "TransferToStorageInput",
            &__INPUT_META_TransferToStorageInput,
        ),
        (
            "TransferFromStorageInput",
            &__INPUT_META_TransferFromStorageInput,
        ),
        ("TransferToBlobInput", &__INPUT_META_TransferToBlobInput),
        ("TransferFromBlobInput", &__INPUT_META_TransferFromBlobInput),
    ]
    .into_iter()
    .collect();

    let output_types: HashMap<&'static str, &'static OutputTypeMeta> = [
        ("SftpEntryOutput", &__OUTPUT_META_SftpEntryOutput),
        ("ListOutput", &__OUTPUT_META_ListOutput),
        ("StatOutput", &__OUTPUT_META_StatOutput),
        ("ReadOutput", &__OUTPUT_META_ReadOutput),
        ("WriteOutput", &__OUTPUT_META_WriteOutput),
        ("MkdirOutput", &__OUTPUT_META_MkdirOutput),
        ("RenameOutput", &__OUTPUT_META_RenameOutput),
        ("DeleteOutput", &__OUTPUT_META_DeleteOutput),
        (
            "TransferToStorageOutput",
            &__OUTPUT_META_TransferToStorageOutput,
        ),
        (
            "TransferFromStorageOutput",
            &__OUTPUT_META_TransferFromStorageOutput,
        ),
        ("TransferToBlobOutput", &__OUTPUT_META_TransferToBlobOutput),
        (
            "TransferFromBlobOutput",
            &__OUTPUT_META_TransferFromBlobOutput,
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
        id: "sftp".into(),
        name: "SFTP".into(),
        description: "List, read, write, manage files, and stream large transfers between \
                      sealed SFTP servers and tenant object storage."
            .into(),
        has_side_effects: true,
        supports_connections: true,
        integration_ids: vec!["sftp".to_string()],
        capabilities,
    }
}

// ============================================================================
// Wasm component plumbing
// ============================================================================

runtara_agent_macro::agent_component!(
    agent = "sftp",
    capabilities = [
        list,
        stat,
        read,
        write,
        mkdir,
        rename,
        delete,
        transfer_to_storage,
        transfer_from_storage,
        transfer_to_blob,
        transfer_from_blob
    ]
);

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_sftp_contract::{
        ListResponse, ReadResponse, TransferToStorageResponse, WriteResponse,
    };
    use serde_json::json;

    struct FakeSftpClient {
        response: Option<SftpResponse>,
        error: Option<SftpError>,
    }

    impl SftpClient for FakeSftpClient {
        async fn call(
            &self,
            _connection_id: &str,
            _request: SftpRequest,
        ) -> Result<SftpResponse, SftpError> {
            if let Some(err) = &self.error {
                return Err(err.clone());
            }
            Ok(self.response.clone().expect("mock response"))
        }
    }

    fn conn() -> Option<RawConnection> {
        Some(RawConnection {
            connection_id: "conn-sftp-1".into(),
            connection_subtype: None,
            integration_id: "sftp".into(),
            parameters: json!({}),
            rate_limit_config: None,
            metadata: None,
        })
    }

    #[test]
    fn agent_info_declares_all_nine_sftp_capabilities() {
        let info = agent_info();
        assert_eq!(info.id, "sftp");
        assert_eq!(info.integration_ids, vec!["sftp"]);
        let ids: Vec<&str> = info.capabilities.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "list",
                "stat",
                "read",
                "write",
                "mkdir",
                "rename",
                "delete",
                "transfer-to-storage",
                "transfer-from-storage",
                "transfer-to-blob",
                "transfer-from-blob",
            ]
        );
    }

    #[tokio::test]
    async fn list_read_write_and_transfer_map_responses_and_errors() {
        let list_client = FakeSftpClient {
            response: Some(SftpResponse::List(ListResponse {
                path: "/incoming".into(),
                entries: vec![SftpEntry {
                    name: "a.csv".into(),
                    path: "/incoming/a.csv".into(),
                    kind: SftpEntryKind::File,
                    size_bytes: 42,
                    modified_at: Some("2026-12-15T12:00:00Z".into()),
                    permissions: Some(0o644),
                }],
                truncated: false,
            })),
            error: None,
        };
        let listed = run_list(
            &list_client,
            ListInput {
                _connection: conn(),
                path: "/incoming".into(),
                max_entries: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(listed.entries.len(), 1);
        assert_eq!(listed.entries[0].kind, "file");
        assert_eq!(listed.entries[0].size_bytes, 42);

        let read_client = FakeSftpClient {
            response: Some(SftpResponse::Read(ReadResponse {
                path: "/incoming/a.csv".into(),
                content_base64: None,
                content_text: Some("hello".into()),
                size_bytes: 5,
                total_size_bytes: 5,
                offset: 0,
                eof: true,
            })),
            error: None,
        };
        let read_out = run_read(
            &read_client,
            ReadInput {
                _connection: conn(),
                path: "/incoming/a.csv".into(),
                as_text: true,
                offset: None,
                max_bytes: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(read_out.content_text.as_deref(), Some("hello"));
        assert!(read_out.eof);

        let write_client = FakeSftpClient {
            response: Some(SftpResponse::Write(WriteResponse {
                path: "/outgoing/b.csv".into(),
                bytes_written: 3,
            })),
            error: None,
        };
        let write_out = run_write(
            &write_client,
            WriteInput {
                _connection: conn(),
                path: "/outgoing/b.csv".into(),
                content_text: Some("1,2".into()),
                content_base64: None,
                mode: Some("overwrite".into()),
                create_parents: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(write_out.bytes_written, 3);

        let transfer_client = FakeSftpClient {
            response: Some(SftpResponse::TransferToStorage(TransferToStorageResponse {
                source_path: "/exports/big.parquet".into(),
                bucket: "etl".into(),
                key: "big.parquet".into(),
                bytes_transferred: 100_000_000,
                sha256: "deadbeef".into(),
                etag: Some("\"etag\"".into()),
            })),
            error: None,
        };
        let transfer_out = run_transfer_to_storage(
            &transfer_client,
            TransferToStorageInput {
                _connection: conn(),
                source_path: "/exports/big.parquet".into(),
                storage_connection_id: "s3-1".into(),
                bucket: "etl".into(),
                key: "big.parquet".into(),
                content_type: None,
                max_bytes: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(transfer_out.bytes_transferred, 100_000_000);

        let err_client = FakeSftpClient {
            response: None,
            error: Some(SftpError::new(
                SftpErrorCode::HostKeyMismatch,
                "host key mismatch",
            )),
        };
        let err = run_list(
            &err_client,
            ListInput {
                _connection: conn(),
                path: "/".into(),
                max_entries: None,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, "SFTP_HOST_KEY_MISMATCH");
        assert_eq!(err.category, "permanent");
    }
}

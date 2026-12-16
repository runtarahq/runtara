// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Option A bounded SFTP operations executed over a `russh_sftp::client::SftpSession`.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{DateTime, Utc};
use runtara_sftp_contract::{
    DEFAULT_LIST_ENTRIES, DEFAULT_MAX_INLINE_BYTES, DeleteRequest, DeleteResponse, ListRequest,
    ListResponse, MAX_LIST_ENTRIES, MkdirRequest, MkdirResponse, ReadRequest, ReadResponse,
    RenameRequest, RenameResponse, SftpEntry, SftpEntryKind, SftpError, SftpErrorCode, SftpRequest,
    SftpResponse, StatRequest, StatResponse, WriteMode, WriteRequest, WriteResponse,
};
use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as RusshSftpError;
use russh_sftp::protocol::{FileAttributes, OpenFlags, StatusCode};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt, SeekFrom};

use crate::path::{file_name, parent_dir, resolve_remote_path, verify_canonical_within_base};

const CHUNK_SIZE: usize = 64 * 1024;
const MAX_DELETE_DEPTH: usize = 32;

/// Operational limits applied to Option A SFTP operations.
#[derive(Debug, Clone, Copy)]
pub struct SftpLimits {
    /// Hard cap on inline read/write raw bytes (default 16 MiB).
    pub max_inline_bytes: usize,
    /// Hard timeout per SFTP operation (default 30s).
    pub operation_timeout: Duration,
}

impl Default for SftpLimits {
    fn default() -> Self {
        Self {
            max_inline_bytes: DEFAULT_MAX_INLINE_BYTES,
            operation_timeout: Duration::from_secs(30),
        }
    }
}

/// Convert a `russh-sftp` error into our structured [`SftpError`].
pub fn map_sftp_error(err: RusshSftpError, context: &str) -> SftpError {
    match err {
        RusshSftpError::Status(status) => match status.status_code {
            StatusCode::NoSuchFile => SftpError::new(
                SftpErrorCode::NotFound,
                format!("{context}: {}", status.error_message),
            ),
            StatusCode::PermissionDenied => SftpError::new(
                SftpErrorCode::PermissionDenied,
                format!("{context}: {}", status.error_message),
            ),
            StatusCode::OpUnsupported => SftpError::new(
                SftpErrorCode::Unsupported,
                format!("{context}: {}", status.error_message),
            ),
            other => SftpError::io(format!(
                "{context}: SFTP status {other:?} ({})",
                status.error_message
            )),
        },
        RusshSftpError::Timeout => {
            SftpError::timeout(format!("{context}: SFTP operation timed out"))
        }
        other => SftpError::io(format!("{context}: {other}")),
    }
}

fn entry_from_attrs(path: String, name: String, attrs: &FileAttributes) -> SftpEntry {
    let kind = if attrs.is_dir() {
        SftpEntryKind::Directory
    } else if attrs.is_symlink() {
        SftpEntryKind::Symlink
    } else if attrs.is_regular() {
        SftpEntryKind::File
    } else {
        SftpEntryKind::Other
    };
    let modified_at = attrs
        .mtime
        .and_then(|secs| DateTime::<Utc>::from_timestamp(i64::from(secs), 0))
        .map(|dt| dt.to_rfc3339());
    SftpEntry {
        name,
        path,
        kind,
        size_bytes: attrs.size.unwrap_or(0),
        modified_at,
        permissions: attrs.permissions,
    }
}

/// Verify an existing remote path's canonical target lies within `base_path` (if set).
pub(crate) async fn check_existing_canonical(
    session: &SftpSession,
    base_path: Option<&str>,
    path: &str,
) -> Result<(), SftpError> {
    if base_path.is_none() {
        return Ok(());
    }
    let canonical = session
        .canonicalize(path)
        .await
        .map_err(|e| map_sftp_error(e, &format!("canonicalize `{path}`")))?;
    verify_canonical_within_base(base_path, &canonical)
}

/// Verify the nearest existing ancestor of `path` stays inside `base_path` (blocks
/// creating files through a symlink pointing outside `base_path`).
pub(crate) async fn check_ancestor_canonical(
    session: &SftpSession,
    base_path: Option<&str>,
    path: &str,
) -> Result<(), SftpError> {
    if base_path.is_none() {
        return Ok(());
    }
    let mut cursor = parent_dir(path);
    while let Some(dir) = cursor {
        match session.canonicalize(&dir).await {
            Ok(canonical) => return verify_canonical_within_base(base_path, &canonical),
            Err(RusshSftpError::Status(s)) if s.status_code == StatusCode::NoSuchFile => {
                let next = parent_dir(&dir);
                if next.as_deref() == Some(dir.as_str()) {
                    break;
                }
                cursor = next;
            }
            Err(other) => return Err(map_sftp_error(other, &format!("canonicalize `{dir}`"))),
        }
    }
    Ok(())
}

/// Ensure all parent directories of `path` exist (staying strictly inside `base_path`).
pub(crate) async fn ensure_parents(
    session: &SftpSession,
    base_path: Option<&str>,
    dir: &str,
) -> Result<(), SftpError> {
    if dir.is_empty() || dir == "." || dir == "/" {
        return Ok(());
    }
    if let Some(base) = base_path
        && dir == base
    {
        return Ok(());
    }
    if session.try_exists(dir).await.unwrap_or(false) {
        return check_existing_canonical(session, base_path, dir).await;
    }
    if let Some(parent) = parent_dir(dir)
        && parent != dir
    {
        Box::pin(ensure_parents(session, base_path, &parent)).await?;
    }
    match session.create_dir(dir).await {
        Ok(()) => Ok(()),
        // Race-safe: another concurrent writer may have created the directory.
        Err(_) if session.try_exists(dir).await.unwrap_or(false) => Ok(()),
        Err(e) => Err(map_sftp_error(e, &format!("mkdir `{dir}`"))),
    }
}

/// Probe an SFTP session (used by connection test hooks) by initializing SFTP
/// and statting `base_path` (or `.`).
pub async fn probe_sftp_session<S>(
    stream: S,
    base_path: Option<&str>,
    timeout: Duration,
) -> Result<SftpEntry, SftpError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    tokio::time::timeout(timeout, async {
        let session = SftpSession::new(stream)
            .await
            .map_err(|e| map_sftp_error(e, "initialize SFTP session"))?;
        let target = resolve_remote_path(base_path, ".")?;
        let attrs = session
            .metadata(&target)
            .await
            .map_err(|e| map_sftp_error(e, &format!("stat `{target}`")))?;
        let _ = session.close().await;
        Ok(entry_from_attrs(target.clone(), file_name(&target), &attrs))
    })
    .await
    .map_err(|_| SftpError::timeout("SFTP connection probe timed out"))?
}

/// Execute one Option A SFTP operation over an authenticated SSH/SFTP byte stream.
pub async fn execute_sftp_op<S>(
    stream: S,
    base_path: Option<&str>,
    request: SftpRequest,
    limits: SftpLimits,
) -> Result<SftpResponse, SftpError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    tokio::time::timeout(limits.operation_timeout, async {
        let session = SftpSession::new(stream)
            .await
            .map_err(|e| map_sftp_error(e, "initialize SFTP session"))?;
        let result = dispatch_op(&session, base_path, request, limits).await;
        let _ = session.close().await;
        result
    })
    .await
    .map_err(|_| SftpError::timeout("SFTP operation timed out"))?
}

async fn dispatch_op(
    session: &SftpSession,
    base_path: Option<&str>,
    request: SftpRequest,
    limits: SftpLimits,
) -> Result<SftpResponse, SftpError> {
    match request {
        SftpRequest::List(req) => Ok(SftpResponse::List(op_list(session, base_path, req).await?)),
        SftpRequest::Stat(req) => Ok(SftpResponse::Stat(op_stat(session, base_path, req).await?)),
        SftpRequest::Read(req) => Ok(SftpResponse::Read(
            op_read(session, base_path, req, limits.max_inline_bytes).await?,
        )),
        SftpRequest::Write(req) => Ok(SftpResponse::Write(
            op_write(session, base_path, req, limits.max_inline_bytes).await?,
        )),
        SftpRequest::Mkdir(req) => Ok(SftpResponse::Mkdir(
            op_mkdir(session, base_path, req).await?,
        )),
        SftpRequest::Rename(req) => Ok(SftpResponse::Rename(
            op_rename(session, base_path, req).await?,
        )),
        SftpRequest::Delete(req) => Ok(SftpResponse::Delete(
            op_delete(session, base_path, req).await?,
        )),
        SftpRequest::TransferToStorage(_) | SftpRequest::TransferFromStorage(_) => {
            Err(SftpError::new(
                SftpErrorCode::Unsupported,
                "streaming storage transfers require a StorageTransferBackend",
            ))
        }
        SftpRequest::TransferToBlob(_) | SftpRequest::TransferFromBlob(_) => Err(SftpError::new(
            SftpErrorCode::Unsupported,
            "streaming blob transfers require a BlobTransferBackend",
        )),
    }
}

async fn op_list(
    session: &SftpSession,
    base_path: Option<&str>,
    req: ListRequest,
) -> Result<ListResponse, SftpError> {
    let dir = resolve_remote_path(base_path, &req.path)?;
    check_existing_canonical(session, base_path, &dir).await?;
    let max_entries = req
        .max_entries
        .unwrap_or(DEFAULT_LIST_ENTRIES)
        .clamp(1, MAX_LIST_ENTRIES);

    let read_dir = session
        .read_dir(&dir)
        .await
        .map_err(|e| map_sftp_error(e, &format!("list `{dir}`")))?;

    let mut entries: Vec<SftpEntry> = Vec::new();
    for item in read_dir {
        let name = item.file_name();
        if name == "." || name == ".." {
            continue;
        }
        let child_path = if dir == "/" {
            format!("/{name}")
        } else if dir == "." {
            name.clone()
        } else {
            format!("{dir}/{name}")
        };
        entries.push(entry_from_attrs(child_path, name, &item.metadata()));
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let truncated = entries.len() > max_entries;
    if truncated {
        entries.truncate(max_entries);
    }
    Ok(ListResponse {
        path: dir,
        entries,
        truncated,
    })
}

async fn op_stat(
    session: &SftpSession,
    base_path: Option<&str>,
    req: StatRequest,
) -> Result<StatResponse, SftpError> {
    let path = resolve_remote_path(base_path, &req.path)?;
    check_existing_canonical(session, base_path, &path).await?;
    let attrs = session
        .metadata(&path)
        .await
        .map_err(|e| map_sftp_error(e, &format!("stat `{path}`")))?;
    Ok(StatResponse {
        entry: entry_from_attrs(path.clone(), file_name(&path), &attrs),
    })
}

async fn op_read(
    session: &SftpSession,
    base_path: Option<&str>,
    req: ReadRequest,
    max_inline_bytes: usize,
) -> Result<ReadResponse, SftpError> {
    let path = resolve_remote_path(base_path, &req.path)?;
    check_existing_canonical(session, base_path, &path).await?;

    let attrs = session
        .metadata(&path)
        .await
        .map_err(|e| map_sftp_error(e, &format!("stat `{path}`")))?;
    let total_size_bytes = attrs.size.unwrap_or(0);
    let offset = req.offset.unwrap_or(0);

    if let Some(requested_max) = req.max_bytes
        && requested_max > max_inline_bytes as u64
    {
        return Err(SftpError::too_large(format!(
            "`maxBytes` ({requested_max}) exceeds the inline limit ({max_inline_bytes} bytes); use smaller range reads or transfer-to-storage"
        )));
    }
    if req.offset.is_none() && req.max_bytes.is_none() && total_size_bytes > max_inline_bytes as u64
    {
        return Err(SftpError::too_large(format!(
            "file `{path}` is {total_size_bytes} bytes, exceeding the inline read limit ({max_inline_bytes} bytes); use offset/maxBytes or sftp/transfer-to-storage"
        )));
    }

    let limit = req
        .max_bytes
        .map(|n| n.min(max_inline_bytes as u64) as usize)
        .unwrap_or(max_inline_bytes);

    let mut file = session
        .open_with_flags(&path, OpenFlags::READ)
        .await
        .map_err(|e| map_sftp_error(e, &format!("open `{path}` for reading")))?;

    if offset > 0 {
        file.seek(SeekFrom::Start(offset))
            .await
            .map_err(|e| SftpError::io(format!("seek `{path}` to {offset}: {e}")))?;
    }

    let mut data = Vec::with_capacity(limit.min(total_size_bytes.saturating_sub(offset) as usize));
    let mut chunk = vec![0u8; CHUNK_SIZE];
    while data.len() < limit {
        let to_read = (limit - data.len()).min(chunk.len());
        let n = file
            .read(&mut chunk[..to_read])
            .await
            .map_err(|e| SftpError::io(format!("read `{path}`: {e}")))?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..n]);
    }
    let size_bytes = data.len() as u64;
    let eof = offset.saturating_add(size_bytes) >= total_size_bytes || (size_bytes < limit as u64);

    let (content_base64, content_text) = if req.as_text {
        let text = String::from_utf8(data)
            .map_err(|e| SftpError::invalid(format!("file `{path}` is not valid UTF-8: {e}")))?;
        (None, Some(text))
    } else {
        (Some(BASE64.encode(&data)), None)
    };

    Ok(ReadResponse {
        path,
        content_base64,
        content_text,
        size_bytes,
        total_size_bytes,
        offset,
        eof,
    })
}

async fn op_write(
    session: &SftpSession,
    base_path: Option<&str>,
    req: WriteRequest,
    max_inline_bytes: usize,
) -> Result<WriteResponse, SftpError> {
    let bytes = match (req.content_base64, req.content_text) {
        (Some(_), Some(_)) => {
            return Err(SftpError::invalid(
                "provide either `contentBase64` or `contentText`, not both",
            ));
        }
        (None, None) => {
            return Err(SftpError::invalid(
                "either `contentBase64` or `contentText` is required",
            ));
        }
        (Some(b64), None) => BASE64
            .decode(b64.as_bytes())
            .map_err(|e| SftpError::invalid(format!("invalid base64 in `contentBase64`: {e}")))?,
        (None, Some(text)) => text.into_bytes(),
    };

    if bytes.len() > max_inline_bytes {
        return Err(SftpError::too_large(format!(
            "write payload is {} bytes, exceeding the inline limit ({max_inline_bytes} bytes); use sftp/transfer-from-storage for large files",
            bytes.len()
        )));
    }

    let path = resolve_remote_path(base_path, &req.path)?;
    check_ancestor_canonical(session, base_path, &path).await?;
    if req.create_parents
        && let Some(parent) = parent_dir(&path)
    {
        ensure_parents(session, base_path, &parent).await?;
    }

    if req.mode == WriteMode::CreateNew && session.try_exists(&path).await.unwrap_or(false) {
        return Err(SftpError::new(
            SftpErrorCode::AlreadyExists,
            format!("remote file `{path}` already exists"),
        ));
    }

    let flags = match req.mode {
        WriteMode::Overwrite => OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE,
        WriteMode::Append => OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::APPEND,
        WriteMode::CreateNew => OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
    };

    let mut file = session
        .open_with_flags(&path, flags)
        .await
        .map_err(|e| map_sftp_error(e, &format!("open `{path}` for writing")))?;
    file.write_all(&bytes)
        .await
        .map_err(|e| SftpError::io(format!("write `{path}`: {e}")))?;
    file.shutdown()
        .await
        .map_err(|e| SftpError::io(format!("close `{path}`: {e}")))?;

    Ok(WriteResponse {
        path,
        bytes_written: bytes.len() as u64,
    })
}

async fn op_mkdir(
    session: &SftpSession,
    base_path: Option<&str>,
    req: MkdirRequest,
) -> Result<MkdirResponse, SftpError> {
    let path = resolve_remote_path(base_path, &req.path)?;
    check_ancestor_canonical(session, base_path, &path).await?;
    if req.recursive {
        ensure_parents(session, base_path, &path).await?;
    } else {
        session
            .create_dir(&path)
            .await
            .map_err(|e| map_sftp_error(e, &format!("mkdir `{path}`")))?;
    }
    Ok(MkdirResponse { path })
}

async fn op_rename(
    session: &SftpSession,
    base_path: Option<&str>,
    req: RenameRequest,
) -> Result<RenameResponse, SftpError> {
    let from = resolve_remote_path(base_path, &req.from)?;
    let to = resolve_remote_path(base_path, &req.to)?;
    check_existing_canonical(session, base_path, &from).await?;
    check_ancestor_canonical(session, base_path, &to).await?;

    if req.overwrite && session.try_exists(&to).await.unwrap_or(false) {
        let _ = session.remove_file(&to).await;
    }
    session
        .rename(&from, &to)
        .await
        .map_err(|e| map_sftp_error(e, &format!("rename `{from}` -> `{to}`")))?;
    Ok(RenameResponse { from, to })
}

async fn op_delete(
    session: &SftpSession,
    base_path: Option<&str>,
    req: DeleteRequest,
) -> Result<DeleteResponse, SftpError> {
    let path = resolve_remote_path(base_path, &req.path)?;
    if let Some(base) = base_path
        && path == base
    {
        return Err(SftpError::outside_base(
            "cannot delete the connection's base_path root directory",
        ));
    }
    check_existing_canonical(session, base_path, &path).await?;

    let attrs = match session.metadata(&path).await {
        Ok(attrs) => attrs,
        Err(RusshSftpError::Status(s)) if s.status_code == StatusCode::NoSuchFile => {
            return Ok(DeleteResponse {
                path,
                deleted: false,
            });
        }
        Err(e) => return Err(map_sftp_error(e, &format!("stat `{path}`"))),
    };

    if attrs.is_dir() {
        if req.recursive {
            remove_dir_recursive(session, base_path, &path, 0).await?;
        } else {
            session
                .remove_dir(&path)
                .await
                .map_err(|e| map_sftp_error(e, &format!("remove directory `{path}`")))?;
        }
    } else {
        session
            .remove_file(&path)
            .await
            .map_err(|e| map_sftp_error(e, &format!("remove file `{path}`")))?;
    }

    Ok(DeleteResponse {
        path,
        deleted: true,
    })
}

async fn remove_dir_recursive(
    session: &SftpSession,
    base_path: Option<&str>,
    dir: &str,
    depth: usize,
) -> Result<(), SftpError> {
    if depth >= MAX_DELETE_DEPTH {
        return Err(SftpError::invalid(
            "recursive delete exceeded maximum directory depth (32)",
        ));
    }
    let entries = session
        .read_dir(dir)
        .await
        .map_err(|e| map_sftp_error(e, &format!("list `{dir}` for delete")))?;
    for entry in entries {
        let name = entry.file_name();
        if name == "." || name == ".." {
            continue;
        }
        let child = if dir == "/" {
            format!("/{name}")
        } else {
            format!("{dir}/{name}")
        };
        if entry.metadata().is_dir() && !entry.metadata().is_symlink() {
            Box::pin(remove_dir_recursive(session, base_path, &child, depth + 1)).await?;
        } else {
            session
                .remove_file(&child)
                .await
                .map_err(|e| map_sftp_error(e, &format!("remove `{child}`")))?;
        }
    }
    session
        .remove_dir(dir)
        .await
        .map_err(|e| map_sftp_error(e, &format!("remove directory `{dir}`")))?;
    Ok(())
}

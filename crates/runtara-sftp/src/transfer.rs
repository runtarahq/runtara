// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Option B: host-side streaming transfers directly between an SFTP session
//! and a tenant object-storage connection (S3-compatible / AWS S3 / Azure Blob)
//! using bounded host buffers — zero file bytes enter WASM guest memory or
//! workflow checkpoints.

use std::pin::Pin;
use std::time::Duration;

use async_trait::async_trait;
use runtara_sftp_contract::{
    DEFAULT_MAX_TRANSFER_BYTES, SftpError, SftpErrorCode, TransferFromBlobRequest,
    TransferFromBlobResponse, TransferFromStorageRequest, TransferFromStorageResponse,
    TransferToBlobRequest, TransferToBlobResponse, TransferToStorageRequest,
    TransferToStorageResponse, WriteMode,
};
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::OpenFlags;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::path::{parent_dir, resolve_remote_path};
use crate::session::{
    check_ancestor_canonical, check_existing_canonical, ensure_parents, map_sftp_error,
};

const STREAM_BUFFER_BYTES: usize = 64 * 1024;
const DEFAULT_TRANSFER_TIMEOUT: Duration = Duration::from_secs(600);

/// A chunked download stream opened from a tenant's storage connection.
pub type StorageDownloadStream = Pin<Box<dyn AsyncRead + Send>>;

/// Incremental upload sink backed by a tenant's storage connection (single PUT
/// for small objects, or S3 multipart / Azure Put Block for large objects).
#[async_trait]
pub trait StorageUploadSink: Send {
    /// Feed the next chunk of bytes from the SFTP read stream.
    async fn write_chunk(&mut self, chunk: &[u8]) -> Result<(), SftpError>;

    /// Finalize the upload and return an optional storage ETag.
    async fn finish(self: Box<Self>) -> Result<Option<String>, SftpError>;

    /// Best-effort cleanup if the SFTP read or upload fails midway.
    async fn abort(self: Box<Self>);
}

/// Host-provided bridge to tenant storage connections (implemented in
/// `runtara-server` over `seal` / `OutboundHttp`, keeping `runtara-sftp`
/// decoupled from server/connection repositories).
#[async_trait]
pub trait StorageTransferBackend: Send + Sync {
    /// Start a streaming upload into `(bucket, key)` on `storage_connection_id`.
    async fn begin_upload(
        &self,
        tenant_id: &str,
        storage_connection_id: &str,
        bucket: &str,
        key: &str,
        content_type: Option<&str>,
    ) -> Result<Box<dyn StorageUploadSink>, SftpError>;

    /// Open a streaming download of `(bucket, key)` from `storage_connection_id`.
    async fn open_download(
        &self,
        tenant_id: &str,
        storage_connection_id: &str,
        bucket: &str,
        key: &str,
    ) -> Result<StorageDownloadStream, SftpError>;
}

/// Host-provided bridge to the workspace `BlobStore` (`NativeBlobService`),
/// allowing SFTP transfers to stream directly into/out of opaque `BlobRef`s
/// with zero bytes entering WASM memory.
#[async_trait]
pub trait BlobTransferBackend: Send + Sync {
    /// Stream bytes from an `AsyncRead` into a new committed `BlobRef` for `tenant_id`.
    async fn store_from_reader(
        &self,
        tenant_id: &str,
        filename: Option<String>,
        content_type: String,
        max_bytes: Option<u64>,
        idempotency_key: Option<String>,
        reader: StorageDownloadStream,
    ) -> Result<StoredBlobInfo, SftpError>;

    /// Open a streaming download of `blob_id` scoped to `tenant_id`.
    async fn open_blob_download(
        &self,
        tenant_id: &str,
        blob_id: &str,
    ) -> Result<StorageDownloadStream, SftpError>;
}

/// Committed blob metadata returned by [`BlobTransferBackend::store_from_reader`].
#[derive(Debug, Clone)]
pub struct StoredBlobInfo {
    pub blob_id: String,
    pub filename: Option<String>,
    pub content_type: String,
    pub size_bytes: u64,
    pub sha256: String,
}

/// Stream a remote SFTP file directly into Runtara's workspace `BlobStore`.
pub async fn transfer_to_blob<S>(
    stream: S,
    tenant_id: &str,
    base_path: Option<&str>,
    req: TransferToBlobRequest,
    blobs: &dyn BlobTransferBackend,
) -> Result<TransferToBlobResponse, SftpError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let max_bytes = req
        .max_bytes
        .unwrap_or(DEFAULT_MAX_TRANSFER_BYTES)
        .min(DEFAULT_MAX_TRANSFER_BYTES);

    tokio::time::timeout(DEFAULT_TRANSFER_TIMEOUT, async {
        let session = SftpSession::new(stream)
            .await
            .map_err(|e| map_sftp_error(e, "initialize SFTP session"))?;
        let source_path = resolve_remote_path(base_path, &req.source_path)?;
        check_existing_canonical(&session, base_path, &source_path).await?;

        let attrs = session
            .metadata(&source_path)
            .await
            .map_err(|e| map_sftp_error(e, &format!("stat `{source_path}`")))?;
        if let Some(size) = attrs.size
            && size > max_bytes
        {
            let _ = session.close().await;
            return Err(SftpError::too_large(format!(
                "file `{source_path}` ({size} bytes) exceeds transfer limit ({max_bytes} bytes)"
            )));
        }

        let file = session
            .open_with_flags(&source_path, OpenFlags::READ)
            .await
            .map_err(|e| map_sftp_error(e, &format!("open `{source_path}` for transfer")))?;

        let filename = req.filename.or_else(|| {
            source_path
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });
        let content_type = req
            .content_type
            .unwrap_or_else(|| "application/octet-stream".into());

        let stored = blobs
            .store_from_reader(
                tenant_id,
                filename,
                content_type,
                Some(max_bytes),
                req.idempotency_key,
                Box::pin(file),
            )
            .await?;

        let _ = session.close().await;
        Ok(TransferToBlobResponse {
            source_path,
            blob_id: stored.blob_id,
            filename: stored.filename,
            content_type: stored.content_type,
            size_bytes: stored.size_bytes,
            sha256: stored.sha256,
        })
    })
    .await
    .map_err(|_| SftpError::timeout("SFTP-to-blob transfer timed out"))?
}

/// Stream a stored `BlobRef` directly into a remote SFTP file (optionally atomic temp+rename).
pub async fn transfer_from_blob<S>(
    stream: S,
    tenant_id: &str,
    base_path: Option<&str>,
    req: TransferFromBlobRequest,
    blobs: &dyn BlobTransferBackend,
) -> Result<TransferFromBlobResponse, SftpError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    if req.blob_id.trim().is_empty() {
        return Err(SftpError::invalid("`blob_id` is required"));
    }
    let max_bytes = req
        .max_bytes
        .unwrap_or(DEFAULT_MAX_TRANSFER_BYTES)
        .min(DEFAULT_MAX_TRANSFER_BYTES);

    tokio::time::timeout(DEFAULT_TRANSFER_TIMEOUT, async {
        let session = SftpSession::new(stream)
            .await
            .map_err(|e| map_sftp_error(e, "initialize SFTP session"))?;
        let destination_path = resolve_remote_path(base_path, &req.destination_path)?;
        check_ancestor_canonical(&session, base_path, &destination_path).await?;
        if req.create_parents
            && let Some(parent) = parent_dir(&destination_path)
        {
            ensure_parents(&session, base_path, &parent).await?;
        }
        if req.mode == WriteMode::CreateNew
            && session.try_exists(&destination_path).await.unwrap_or(false)
        {
            let _ = session.close().await;
            return Err(SftpError::new(
                SftpErrorCode::AlreadyExists,
                format!("remote file `{destination_path}` already exists"),
            ));
        }

        let mut source = blobs.open_blob_download(tenant_id, &req.blob_id).await?;

        let use_atomic_temp = req.atomic && req.mode != WriteMode::Append;
        let write_path = if use_atomic_temp {
            format!(
                "{destination_path}.runtara.tmp.{}",
                uuid::Uuid::new_v4().simple()
            )
        } else {
            destination_path.clone()
        };

        let flags = if use_atomic_temp {
            OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE
        } else {
            match req.mode {
                WriteMode::Overwrite => OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE,
                WriteMode::Append => OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::APPEND,
                WriteMode::CreateNew => OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
            }
        };

        let mut file = session
            .open_with_flags(&write_path, flags)
            .await
            .map_err(|e| map_sftp_error(e, &format!("open `{write_path}` for writing")))?;

        let mut hasher = Sha256::new();
        let mut total: u64 = 0;
        let mut buf = vec![0u8; STREAM_BUFFER_BYTES];

        loop {
            match source.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    total = total.saturating_add(n as u64);
                    if total > max_bytes {
                        drop(file);
                        if use_atomic_temp {
                            let _ = session.remove_file(&write_path).await;
                        }
                        let _ = session.close().await;
                        return Err(SftpError::too_large(format!(
                            "transfer to `{destination_path}` exceeded limit ({max_bytes} bytes)"
                        )));
                    }
                    hasher.update(&buf[..n]);
                    if let Err(e) = file.write_all(&buf[..n]).await {
                        drop(file);
                        if use_atomic_temp {
                            let _ = session.remove_file(&write_path).await;
                        }
                        let _ = session.close().await;
                        return Err(SftpError::io(format!("write `{write_path}`: {e}")));
                    }
                }
                Err(e) => {
                    drop(file);
                    if use_atomic_temp {
                        let _ = session.remove_file(&write_path).await;
                    }
                    let _ = session.close().await;
                    return Err(SftpError::storage(format!(
                        "read from blob `{}`: {e}",
                        req.blob_id
                    )));
                }
            }
        }

        if let Err(e) = file.shutdown().await {
            if use_atomic_temp {
                let _ = session.remove_file(&write_path).await;
            }
            let _ = session.close().await;
            return Err(SftpError::io(format!("close `{write_path}`: {e}")));
        }

        if use_atomic_temp {
            if req.mode == WriteMode::Overwrite
                && session.try_exists(&destination_path).await.unwrap_or(false)
            {
                let _ = session.remove_file(&destination_path).await;
            }
            if let Err(e) = session.rename(&write_path, &destination_path).await {
                let _ = session.remove_file(&write_path).await;
                let _ = session.close().await;
                return Err(map_sftp_error(
                    e,
                    &format!("atomic rename `{write_path}` -> `{destination_path}`"),
                ));
            }
        }

        let _ = session.close().await;
        Ok(TransferFromBlobResponse {
            blob_id: req.blob_id,
            destination_path,
            bytes_transferred: total,
            sha256: hex_lower(&hasher.finalize()),
        })
    })
    .await
    .map_err(|_| SftpError::timeout("blob-to-SFTP transfer timed out"))?
}

/// Stream a remote SFTP file directly into a tenant storage object without
/// buffering the file in WASM guest memory or workflow checkpoints.
pub async fn transfer_to_storage<S>(
    stream: S,
    tenant_id: &str,
    base_path: Option<&str>,
    req: TransferToStorageRequest,
    storage: &dyn StorageTransferBackend,
) -> Result<TransferToStorageResponse, SftpError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    if req.bucket.trim().is_empty() || req.key.trim().is_empty() {
        return Err(SftpError::invalid("`bucket` and `key` are required"));
    }
    let max_bytes = req
        .max_bytes
        .unwrap_or(DEFAULT_MAX_TRANSFER_BYTES)
        .min(DEFAULT_MAX_TRANSFER_BYTES);

    tokio::time::timeout(DEFAULT_TRANSFER_TIMEOUT, async {
        let session = SftpSession::new(stream)
            .await
            .map_err(|e| map_sftp_error(e, "initialize SFTP session"))?;
        let source_path = resolve_remote_path(base_path, &req.source_path)?;
        check_existing_canonical(&session, base_path, &source_path).await?;

        let attrs = session
            .metadata(&source_path)
            .await
            .map_err(|e| map_sftp_error(e, &format!("stat `{source_path}`")))?;
        if let Some(size) = attrs.size
            && size > max_bytes
        {
            let _ = session.close().await;
            return Err(SftpError::too_large(format!(
                "file `{source_path}` ({size} bytes) exceeds transfer limit ({max_bytes} bytes)"
            )));
        }

        let mut file = session
            .open_with_flags(&source_path, OpenFlags::READ)
            .await
            .map_err(|e| map_sftp_error(e, &format!("open `{source_path}` for transfer")))?;

        let mut sink = storage
            .begin_upload(
                tenant_id,
                &req.storage_connection_id,
                &req.bucket,
                &req.key,
                req.content_type.as_deref(),
            )
            .await?;

        let mut hasher = Sha256::new();
        let mut total: u64 = 0;
        let mut buf = vec![0u8; STREAM_BUFFER_BYTES];

        loop {
            match file.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    total = total.saturating_add(n as u64);
                    if total > max_bytes {
                        sink.abort().await;
                        let _ = session.close().await;
                        return Err(SftpError::too_large(format!(
                            "transfer from `{source_path}` exceeded limit ({max_bytes} bytes)"
                        )));
                    }
                    hasher.update(&buf[..n]);
                    if let Err(err) = sink.write_chunk(&buf[..n]).await {
                        sink.abort().await;
                        let _ = session.close().await;
                        return Err(err);
                    }
                }
                Err(e) => {
                    sink.abort().await;
                    let _ = session.close().await;
                    return Err(SftpError::io(format!("read `{source_path}`: {e}")));
                }
            }
        }

        let etag = sink.finish().await?;
        let _ = session.close().await;

        Ok(TransferToStorageResponse {
            source_path,
            bucket: req.bucket,
            key: req.key,
            bytes_transferred: total,
            sha256: hex_lower(&hasher.finalize()),
            etag,
        })
    })
    .await
    .map_err(|_| SftpError::timeout("SFTP-to-storage transfer timed out"))?
}

/// Stream a tenant storage object directly into a remote SFTP file without
/// buffering the file in WASM guest memory or workflow checkpoints.
pub async fn transfer_from_storage<S>(
    stream: S,
    tenant_id: &str,
    base_path: Option<&str>,
    req: TransferFromStorageRequest,
    storage: &dyn StorageTransferBackend,
) -> Result<TransferFromStorageResponse, SftpError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    if req.bucket.trim().is_empty() || req.key.trim().is_empty() {
        return Err(SftpError::invalid("`bucket` and `key` are required"));
    }
    let max_bytes = req
        .max_bytes
        .unwrap_or(DEFAULT_MAX_TRANSFER_BYTES)
        .min(DEFAULT_MAX_TRANSFER_BYTES);

    tokio::time::timeout(DEFAULT_TRANSFER_TIMEOUT, async {
        let session = SftpSession::new(stream)
            .await
            .map_err(|e| map_sftp_error(e, "initialize SFTP session"))?;
        let destination_path = resolve_remote_path(base_path, &req.destination_path)?;
        check_ancestor_canonical(&session, base_path, &destination_path).await?;
        if req.create_parents
            && let Some(parent) = parent_dir(&destination_path)
        {
            ensure_parents(&session, base_path, &parent).await?;
        }

        if req.mode == WriteMode::CreateNew
            && session.try_exists(&destination_path).await.unwrap_or(false)
        {
            let _ = session.close().await;
            return Err(SftpError::new(
                SftpErrorCode::AlreadyExists,
                format!("remote file `{destination_path}` already exists"),
            ));
        }

        let mut source = storage
            .open_download(tenant_id, &req.storage_connection_id, &req.bucket, &req.key)
            .await?;

        let use_atomic_temp = req.atomic && req.mode != WriteMode::Append;
        let write_path = if use_atomic_temp {
            format!(
                "{destination_path}.runtara.tmp.{}",
                uuid::Uuid::new_v4().simple()
            )
        } else {
            destination_path.clone()
        };

        let flags = if use_atomic_temp {
            OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE
        } else {
            match req.mode {
                WriteMode::Overwrite => OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE,
                WriteMode::Append => OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::APPEND,
                WriteMode::CreateNew => OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
            }
        };

        let mut file = session
            .open_with_flags(&write_path, flags)
            .await
            .map_err(|e| map_sftp_error(e, &format!("open `{write_path}` for writing")))?;

        let mut hasher = Sha256::new();
        let mut total: u64 = 0;
        let mut buf = vec![0u8; STREAM_BUFFER_BYTES];

        loop {
            match source.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    total = total.saturating_add(n as u64);
                    if total > max_bytes {
                        drop(file);
                        if use_atomic_temp {
                            let _ = session.remove_file(&write_path).await;
                        }
                        let _ = session.close().await;
                        return Err(SftpError::too_large(format!(
                            "transfer to `{destination_path}` exceeded limit ({max_bytes} bytes)"
                        )));
                    }
                    hasher.update(&buf[..n]);
                    if let Err(e) = file.write_all(&buf[..n]).await {
                        drop(file);
                        if use_atomic_temp {
                            let _ = session.remove_file(&write_path).await;
                        }
                        let _ = session.close().await;
                        return Err(SftpError::io(format!("write `{write_path}`: {e}")));
                    }
                }
                Err(e) => {
                    drop(file);
                    if use_atomic_temp {
                        let _ = session.remove_file(&write_path).await;
                    }
                    let _ = session.close().await;
                    return Err(SftpError::storage(format!(
                        "read from storage `{}/{}`: {e}",
                        req.bucket, req.key
                    )));
                }
            }
        }

        if let Err(e) = file.shutdown().await {
            if use_atomic_temp {
                let _ = session.remove_file(&write_path).await;
            }
            let _ = session.close().await;
            return Err(SftpError::io(format!("close `{write_path}`: {e}")));
        }

        if use_atomic_temp {
            if req.mode == WriteMode::Overwrite
                && session.try_exists(&destination_path).await.unwrap_or(false)
            {
                let _ = session.remove_file(&destination_path).await;
            }
            if let Err(e) = session.rename(&write_path, &destination_path).await {
                let _ = session.remove_file(&write_path).await;
                let _ = session.close().await;
                return Err(map_sftp_error(
                    e,
                    &format!("atomic rename `{write_path}` -> `{destination_path}`"),
                ));
            }
        }

        let _ = session.close().await;
        Ok(TransferFromStorageResponse {
            bucket: req.bucket,
            key: req.key,
            destination_path,
            bytes_transferred: total,
            sha256: hex_lower(&hasher.finalize()),
        })
    })
    .await
    .map_err(|_| SftpError::timeout("storage-to-SFTP transfer timed out"))?
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

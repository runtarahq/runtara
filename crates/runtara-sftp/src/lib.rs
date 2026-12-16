// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Host-mediated SFTP operations, SSH host-key scanning, and streaming
//! SFTP ↔ Storage transfers over `seal`-authenticated SSH streams.

pub mod keyscan;
pub mod path;
pub mod session;
pub mod transfer;

pub use keyscan::{KeyscanOptions, scan_host_keys};
pub use path::{resolve_remote_path, verify_canonical_within_base};
pub use session::{SftpLimits, execute_sftp_op, probe_sftp_session};
pub use transfer::{
    BlobTransferBackend, StorageDownloadStream, StorageTransferBackend, StorageUploadSink,
    StoredBlobInfo, transfer_from_blob, transfer_from_storage, transfer_to_blob,
    transfer_to_storage,
};

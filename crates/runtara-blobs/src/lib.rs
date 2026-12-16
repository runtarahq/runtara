// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tenant-isolated binary blob storage over [`object_store`] for `BlobRef` objects.
//!
//! Unlike `runtara-artifact-store` (which stores immutable, platform-global
//! compiled workflow/agent WASM artifacts under `RUNTARA_ARTIFACT_STORE_URL`),
//! `runtara-blobs` manages ephemeral, tenant-isolated run blobs under
//! `RUNTARA_BLOB_STORE_URL` with:
//! - Collision-free hashed tenant key prefixes (`t-<sha256(tenant_id)>/blobs/<blob_id>`)
//! - Constant-memory streaming writes with incremental SHA-256 and mid-stream byte caps
//! - Streaming reads with end-to-end SHA-256 integrity verification (`BlobStoreError::Corrupt`)
//! - Optional `Signer` presigned GET/PUT URL generation for cloud object stores

use std::path::Path as FsPath;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt};
use object_store::path::Path;
use object_store::signer::{Method, Signer};
use object_store::{ObjectStore, ObjectStoreExt, ObjectStoreScheme, PutPayload};
use runtara_dsl::blob_ref::{is_valid_sha256_hex, validate_blob_id};
use sha2::{Digest as _, Sha256};

/// Default chunk size for streaming reads and writes (64 KiB).
pub const STREAM_CHUNK_BYTES: usize = 64 * 1024;

/// Environment variable prefixes forwarded into `object_store` provider builders.
const OPTION_PREFIXES: [&str; 3] = ["AWS_", "AZURE_", "GOOGLE_"];

/// Errors returned by [`BlobStore`] operations.
#[derive(Debug, thiserror::Error)]
pub enum BlobStoreError {
    /// Requested object does not exist in the underlying store.
    #[error("blob object not found: {0}")]
    NotFound(String),
    /// Stored bytes did not match the expected SHA-256 digest (`BLOB_CORRUPT`).
    #[error("BLOB_CORRUPT: digest mismatch (expected {expected}, got {actual})")]
    Corrupt { expected: String, actual: String },
    /// Streamed or buffered payload exceeded the configured byte limit.
    #[error("BLOB_TOO_LARGE: payload exceeds {limit}-byte limit")]
    TooLarge { limit: u64 },
    /// Invalid object key or blob ID.
    #[error("invalid blob key: {0}")]
    InvalidKey(String),
    /// Underlying object store error.
    #[error("blob store error: {0}")]
    Store(String),
    /// Local I/O error.
    #[error("blob store I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Verified outcome of writing a blob object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobWriteResult {
    /// Exact byte length written.
    pub size_bytes: u64,
    /// Lowercase 64-char hex SHA-256 digest computed over the written bytes.
    pub sha256: String,
}

/// Metadata returned by [`BlobStore::head`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobHeadInfo {
    /// Exact object byte size reported by the backing store.
    pub size_bytes: u64,
    /// Optional store ETag.
    pub etag: Option<String>,
}

/// Deterministic, path-safe tenant prefix segment (`t-<sha256(tenant_id)>`).
pub fn tenant_key_segment(tenant_id: &str) -> String {
    let digest = Sha256::digest(tenant_id.as_bytes());
    format!("t-{digest:x}")
}

/// Default unique-per-blob object key: `<tenant_segment>/blobs/<blob_id>`.
pub fn blob_object_key(tenant_id: &str, blob_id: &str) -> Result<String, BlobStoreError> {
    if tenant_id.is_empty() || tenant_id.contains('\0') {
        return Err(BlobStoreError::InvalidKey(
            "tenant_id must not be empty".into(),
        ));
    }
    validate_blob_id(blob_id).map_err(BlobStoreError::InvalidKey)?;
    Ok(format!("{}/blobs/{blob_id}", tenant_key_segment(tenant_id)))
}

/// Optional within-tenant content-addressed key: `<tenant_segment>/sha256/<sha256>`.
pub fn content_addressed_object_key(
    tenant_id: &str,
    sha256: &str,
) -> Result<String, BlobStoreError> {
    if tenant_id.is_empty() || tenant_id.contains('\0') {
        return Err(BlobStoreError::InvalidKey(
            "tenant_id must not be empty".into(),
        ));
    }
    if !is_valid_sha256_hex(sha256) {
        return Err(BlobStoreError::InvalidKey(format!(
            "invalid sha256 digest: {sha256:?}"
        )));
    }
    Ok(format!("{}/sha256/{sha256}", tenant_key_segment(tenant_id)))
}

/// Validate that an object key contains no traversal segments or control bytes.
pub fn validate_object_key(key: &str) -> Result<Path, BlobStoreError> {
    if key.is_empty() || key.starts_with('/') || key.ends_with('/') {
        return Err(BlobStoreError::InvalidKey(format!(
            "object key must be relative and non-empty: {key:?}"
        )));
    }
    for segment in key.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(BlobStoreError::InvalidKey(format!(
                "invalid path segment in object key: {key:?}"
            )));
        }
        if segment.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(BlobStoreError::InvalidKey(format!(
                "control character in object key: {key:?}"
            )));
        }
    }
    Path::parse(key).map_err(|e| BlobStoreError::InvalidKey(e.to_string()))
}

/// Abstract streaming blob storage backend.
#[async_trait]
pub trait BlobStore: Send + Sync {
    /// Write an in-memory buffer, enforcing `max_bytes` and returning verified size + SHA-256.
    async fn put_bytes(
        &self,
        key: &str,
        bytes: Bytes,
        max_bytes: u64,
    ) -> Result<BlobWriteResult, BlobStoreError>;

    /// Stream chunks directly into the backing store (using multipart upload when supported),
    /// computing SHA-256 on the fly and aborting immediately if bytes exceed `max_bytes`.
    async fn put_stream(
        &self,
        key: &str,
        stream: BoxStream<'static, Result<Bytes, std::io::Error>>,
        max_bytes: u64,
    ) -> Result<BlobWriteResult, BlobStoreError>;

    /// Stream object bytes out of the backing store. When `expected_sha256` is `Some`,
    /// the final stream item verifies the running SHA-256 and yields
    /// [`BlobStoreError::Corrupt`] on mismatch.
    async fn get_stream(
        &self,
        key: &str,
        expected_sha256: Option<String>,
    ) -> Result<BoxStream<'static, Result<Bytes, BlobStoreError>>, BlobStoreError>;

    /// Read a bounded object into memory (for small reads or SHA-256 commit verification).
    async fn get_bytes(
        &self,
        key: &str,
        expected_sha256: Option<&str>,
        max_bytes: u64,
    ) -> Result<Bytes, BlobStoreError>;

    /// Stream an existing object to compute its exact size and SHA-256 without buffering it
    /// in memory (used during presigned-PUT `commit` verification).
    async fn hash_object(
        &self,
        key: &str,
        max_bytes: u64,
    ) -> Result<BlobWriteResult, BlobStoreError>;

    /// Check object existence and exact byte size via `HEAD`.
    async fn head(&self, key: &str) -> Result<Option<BlobHeadInfo>, BlobStoreError>;

    /// Delete an object idempotently (`NotFound` succeeds).
    async fn delete(&self, key: &str) -> Result<(), BlobStoreError>;

    /// Mint a time-limited presigned GET URL when the backing store supports signing.
    /// Returns `Ok(None)` for `file:///` and in-memory stores.
    async fn presign_get(&self, key: &str, ttl: Duration)
    -> Result<Option<String>, BlobStoreError>;

    /// Whether this store supports presigned URLs.
    fn supports_presign(&self) -> bool;
}

/// [`BlobStore`] backed by Rust's [`object_store`] (`s3://`, `gs://`, `az://`, `file:///`, or in-memory).
#[derive(Debug)]
pub struct ObjectBlobStore {
    store: Arc<dyn ObjectStore>,
    signer: Option<Arc<dyn Signer>>,
    prefix: Path,
}

fn map_store_error(err: object_store::Error) -> BlobStoreError {
    match err {
        object_store::Error::NotFound { path, .. } => BlobStoreError::NotFound(path),
        other => BlobStoreError::Store(other.to_string()),
    }
}

impl ObjectBlobStore {
    /// Wrap an existing `object_store::ObjectStore` with optional signer and prefix.
    pub fn new(store: Arc<dyn ObjectStore>, signer: Option<Arc<dyn Signer>>, prefix: Path) -> Self {
        Self {
            store,
            signer,
            prefix,
        }
    }

    /// Ephemeral in-memory store for unit and integration tests.
    pub fn in_memory() -> Self {
        Self {
            store: Arc::new(object_store::memory::InMemory::new()),
            signer: None,
            prefix: Path::default(),
        }
    }

    /// Local filesystem store rooted at `dir`, creating it if absent.
    pub fn local_fs(dir: &FsPath) -> Result<Self, BlobStoreError> {
        std::fs::create_dir_all(dir)?;
        let store =
            object_store::local::LocalFileSystem::new_with_prefix(dir).map_err(map_store_error)?;
        Ok(Self {
            store: Arc::new(store),
            signer: None,
            prefix: Path::default(),
        })
    }

    /// Build a store from `url` (`s3://bucket/prefix`, `gs://...`, `az://...`, `file:///...`),
    /// reading provider options from standard environment variables (`AWS_*`, `AZURE_*`, `GOOGLE_*`)
    /// plus optional `RUNTARA_BLOB_STORE_SSE_KMS_KEY_ID` for AWS SSE-KMS.
    pub fn from_url(url: &str) -> Result<Self, BlobStoreError> {
        let mut options: Vec<(String, String)> = std::env::vars()
            .filter_map(|(name, value)| {
                OPTION_PREFIXES
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
                    .then(|| (name.to_ascii_lowercase(), value))
            })
            .collect();
        if let Ok(kms_key) = std::env::var("RUNTARA_BLOB_STORE_SSE_KMS_KEY_ID") {
            let trimmed = kms_key.trim();
            if !trimmed.is_empty() {
                options.push(("aws_server_side_encryption".into(), "aws:kms".into()));
                options.push(("aws_sse_kms_key_id".into(), trimmed.to_owned()));
            }
        }
        Self::from_url_with_options(url, options)
    }

    /// Build a store from `url` with explicit provider options.
    pub fn from_url_with_options(
        url: &str,
        options: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Self, BlobStoreError> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let parsed = url::Url::parse(url)
            .map_err(|e| BlobStoreError::Store(format!("blob store URL {url:?}: {e}")))?;
        let options: Vec<(String, String)> = options.into_iter().collect();
        let (scheme, prefix) =
            ObjectStoreScheme::parse(&parsed).map_err(|e| BlobStoreError::Store(e.to_string()))?;

        // Ensure local file:// directories exist before LocalFileSystem validates them.
        if matches!(scheme, ObjectStoreScheme::Local)
            && let Ok(fs_path) = parsed.to_file_path()
        {
            std::fs::create_dir_all(&fs_path)?;
        }

        let (store, signer): (Arc<dyn ObjectStore>, Option<Arc<dyn Signer>>) = match scheme {
            ObjectStoreScheme::AmazonS3 => {
                let mut builder = object_store::aws::AmazonS3Builder::new().with_url(url);
                for (key, value) in &options {
                    if let Ok(key) = key.parse() {
                        builder = builder.with_config(key, value);
                    }
                }
                let store = Arc::new(builder.build().map_err(map_store_error)?);
                (store.clone(), Some(store))
            }
            ObjectStoreScheme::GoogleCloudStorage => {
                let mut builder = object_store::gcp::GoogleCloudStorageBuilder::new().with_url(url);
                for (key, value) in &options {
                    if let Ok(key) = key.parse() {
                        builder = builder.with_config(key, value);
                    }
                }
                let store = Arc::new(builder.build().map_err(map_store_error)?);
                (store.clone(), Some(store))
            }
            ObjectStoreScheme::MicrosoftAzure => {
                let mut builder = object_store::azure::MicrosoftAzureBuilder::new().with_url(url);
                for (key, value) in &options {
                    if let Ok(key) = key.parse() {
                        builder = builder.with_config(key, value);
                    }
                }
                let store = Arc::new(builder.build().map_err(map_store_error)?);
                (store.clone(), Some(store))
            }
            _ => {
                let (store, _) =
                    object_store::parse_url_opts(&parsed, options).map_err(map_store_error)?;
                (Arc::from(store), None)
            }
        };

        let prefix = Path::parse(prefix).map_err(|e| BlobStoreError::Store(e.to_string()))?;
        let store: Arc<dyn ObjectStore> = if prefix.as_ref().is_empty() {
            store
        } else {
            Arc::new(object_store::prefix::PrefixStore::new(
                store,
                prefix.clone(),
            ))
        };

        Ok(Self {
            store,
            signer,
            prefix,
        })
    }

    fn full_sign_path(&self, path: &Path) -> Path {
        if self.prefix.as_ref().is_empty() {
            path.clone()
        } else {
            Path::from(format!("{}/{path}", self.prefix))
        }
    }
}

#[async_trait]
impl BlobStore for ObjectBlobStore {
    async fn put_bytes(
        &self,
        key: &str,
        bytes: Bytes,
        max_bytes: u64,
    ) -> Result<BlobWriteResult, BlobStoreError> {
        let size_bytes = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if size_bytes > max_bytes {
            return Err(BlobStoreError::TooLarge { limit: max_bytes });
        }
        let path = validate_object_key(key)?;
        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        self.store
            .put(&path, PutPayload::from_bytes(bytes))
            .await
            .map_err(map_store_error)?;
        Ok(BlobWriteResult { size_bytes, sha256 })
    }

    async fn put_stream(
        &self,
        key: &str,
        mut stream: BoxStream<'static, Result<Bytes, std::io::Error>>,
        max_bytes: u64,
    ) -> Result<BlobWriteResult, BlobStoreError> {
        let path = validate_object_key(key)?;
        let mut upload = self
            .store
            .put_multipart(&path)
            .await
            .map_err(map_store_error)?;

        let mut hasher = Sha256::new();
        let mut total: u64 = 0;

        while let Some(chunk_res) = stream.next().await {
            let chunk = match chunk_res {
                Ok(c) => c,
                Err(io_err) => {
                    let _ = upload.abort().await;
                    return Err(BlobStoreError::Io(io_err));
                }
            };
            if chunk.is_empty() {
                continue;
            }
            let chunk_len = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
            total = total.saturating_add(chunk_len);
            if total > max_bytes {
                let _ = upload.abort().await;
                return Err(BlobStoreError::TooLarge { limit: max_bytes });
            }
            hasher.update(&chunk);
            if let Err(err) = upload.put_part(PutPayload::from_bytes(chunk)).await {
                let _ = upload.abort().await;
                return Err(map_store_error(err));
            }
        }

        upload.complete().await.map_err(map_store_error)?;
        let sha256 = format!("{:x}", hasher.finalize());
        Ok(BlobWriteResult {
            size_bytes: total,
            sha256,
        })
    }

    async fn get_stream(
        &self,
        key: &str,
        expected_sha256: Option<String>,
    ) -> Result<BoxStream<'static, Result<Bytes, BlobStoreError>>, BlobStoreError> {
        let path = validate_object_key(key)?;
        let result = self.store.get(&path).await.map_err(map_store_error)?;
        let raw_stream = result.into_stream().map_err(map_store_error);

        let Some(expected) = expected_sha256 else {
            return Ok(raw_stream.boxed());
        };

        // Wrap stream to verify SHA-256 incrementally and emit Corrupt on EOF mismatch.
        let verified = futures::stream::try_unfold(
            (raw_stream, Sha256::new(), Some(expected)),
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

    async fn get_bytes(
        &self,
        key: &str,
        expected_sha256: Option<&str>,
        max_bytes: u64,
    ) -> Result<Bytes, BlobStoreError> {
        let mut stream = self
            .get_stream(key, expected_sha256.map(str::to_owned))
            .await?;
        let mut buf = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            let next_len = u64::try_from(buf.len().saturating_add(chunk.len())).unwrap_or(u64::MAX);
            if next_len > max_bytes {
                return Err(BlobStoreError::TooLarge { limit: max_bytes });
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(Bytes::from(buf))
    }

    async fn hash_object(
        &self,
        key: &str,
        max_bytes: u64,
    ) -> Result<BlobWriteResult, BlobStoreError> {
        let mut stream = self.get_stream(key, None).await?;
        let mut hasher = Sha256::new();
        let mut total: u64 = 0;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            total = total.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
            if total > max_bytes {
                return Err(BlobStoreError::TooLarge { limit: max_bytes });
            }
            hasher.update(&chunk);
        }
        Ok(BlobWriteResult {
            size_bytes: total,
            sha256: format!("{:x}", hasher.finalize()),
        })
    }

    async fn head(&self, key: &str) -> Result<Option<BlobHeadInfo>, BlobStoreError> {
        let path = validate_object_key(key)?;
        match self.store.head(&path).await {
            Ok(meta) => Ok(Some(BlobHeadInfo {
                size_bytes: meta.size,
                etag: meta.e_tag,
            })),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(other) => Err(map_store_error(other)),
        }
    }

    async fn delete(&self, key: &str) -> Result<(), BlobStoreError> {
        let path = validate_object_key(key)?;
        match self.store.delete(&path).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(other) => Err(map_store_error(other)),
        }
    }

    async fn presign_get(
        &self,
        key: &str,
        ttl: Duration,
    ) -> Result<Option<String>, BlobStoreError> {
        let Some(signer) = &self.signer else {
            return Ok(None);
        };
        let path = validate_object_key(key)?;
        let full_path = self.full_sign_path(&path);
        let url = signer
            .signed_url(Method::GET, &full_path, ttl)
            .await
            .map_err(map_store_error)?;
        Ok(Some(url.to_string()))
    }

    fn supports_presign(&self) -> bool {
        self.signer.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tenant_keys_are_isolated_and_path_safe() {
        let k1 = blob_object_key("tenant-a", "blob_019504a2-7c1e-7000-8000-abcdef123456").unwrap();
        let k2 = blob_object_key("tenant-b", "blob_019504a2-7c1e-7000-8000-abcdef123456").unwrap();
        assert_ne!(k1, k2);
        assert!(k1.starts_with("t-"));
        assert!(!k1.contains(".."));
        assert!(blob_object_key("../evil", "blob_abc").is_ok()); // hashed safely
        assert!(blob_object_key("t", "bad_id").is_err());
        assert!(validate_object_key("a/../b").is_err());
    }

    #[tokio::test]
    async fn streaming_write_and_verified_read_on_local_fs() {
        let tmp = tempfile::tempdir().unwrap();
        let url = format!("file://{}", tmp.path().display());
        let store = ObjectBlobStore::from_url(&url).unwrap();
        assert!(!store.supports_presign());

        let key = blob_object_key("tenant-1", "blob_test_1").unwrap();
        let chunks = vec![
            Ok(Bytes::from_static(b"hello ")),
            Ok(Bytes::from_static(b"streaming ")),
            Ok(Bytes::from_static(b"pdf world")),
        ];
        let write = store
            .put_stream(&key, futures::stream::iter(chunks).boxed(), 1024)
            .await
            .unwrap();
        assert_eq!(write.size_bytes, 25);

        let head = store.head(&key).await.unwrap().unwrap();
        assert_eq!(head.size_bytes, 25);

        let read = store
            .get_bytes(&key, Some(&write.sha256), 1024)
            .await
            .unwrap();
        assert_eq!(&read[..], b"hello streaming pdf world");

        // Corrupt digest check must fail with BlobStoreError::Corrupt.
        let bad_sha = "0".repeat(64);
        let err = store
            .get_bytes(&key, Some(&bad_sha), 1024)
            .await
            .unwrap_err();
        assert!(matches!(err, BlobStoreError::Corrupt { .. }), "got {err:?}");

        // Delete is idempotent.
        store.delete(&key).await.unwrap();
        store.delete(&key).await.unwrap();
        assert!(store.head(&key).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn put_stream_aborts_on_max_bytes_overflow() {
        let store = ObjectBlobStore::in_memory();
        let key = blob_object_key("tenant-1", "blob_overflow").unwrap();
        let chunks = vec![
            Ok(Bytes::from(vec![b'a'; 60])),
            Ok(Bytes::from(vec![b'b'; 60])),
        ];
        let err = store
            .put_stream(&key, futures::stream::iter(chunks).boxed(), 100)
            .await
            .unwrap_err();
        assert!(matches!(err, BlobStoreError::TooLarge { limit: 100 }));
        assert!(store.head(&key).await.unwrap().is_none());
    }
}

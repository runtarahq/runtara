// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Image Registry
//!
//! Manages "images" - runnable units that can be launched as instances.
//! An image represents a compiled workflow or other executable that can be run.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use runtara_artifact_store::{ArtifactStore, Digest, FilesystemArtifactStore};

use crate::error::Result;
use runtara_core::persistence::checkpoint_scope::SharedChildSteps;

/// An image that can be launched as an instance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Image {
    /// Unique image ID (any non-empty string)
    pub image_id: String,
    /// Tenant that owns this image
    pub tenant_id: String,
    /// Human-readable name
    pub name: String,
    /// Optional description
    pub description: Option<String>,
    /// Digest of the workflow artifact in the artifact store. `None` for a
    /// name claimed by an upload that has not registered yet, or an image
    /// whose artifact was lost before it reached the store.
    pub binary_digest: Option<String>,
    /// When the image was created
    pub created_at: DateTime<Utc>,
    /// When the image was last updated
    pub updated_at: DateTime<Utc>,
    /// Optional metadata (JSON)
    pub metadata: Option<serde_json::Value>,
}

impl Image {
    /// The digest that addresses this image's workflow artifact.
    pub fn artifact_digest(&self) -> std::result::Result<Digest, String> {
        let digest = self
            .binary_digest
            .as_deref()
            .ok_or_else(|| "workflow image has no artifact in the store".to_string())?;
        Digest::parse(digest).map_err(|error| error.to_string())
    }

    /// Immutable SHA-256 identity of the image's binary, which durable
    /// preparation compares to the bytes it reads.
    ///
    /// Every image carries it in its `workflow` metadata envelope; an image
    /// without one is refused, so no bytes run unverified.
    pub fn workflow_binary_checksum(&self) -> std::result::Result<&str, String> {
        self.metadata
            .as_ref()
            .and_then(|metadata| metadata.get("workflow"))
            .and_then(|workflow| workflow.get("binaryChecksum"))
            .and_then(serde_json::Value::as_str)
            .filter(|checksum| !checksum.is_empty())
            .ok_or_else(|| "workflow image is missing its immutable binary checksum".to_string())
    }

    /// The workflow's memory setting compiled into the image's `workflow`
    /// metadata envelope, in bytes; `None` for an image without one.
    pub fn workflow_memory_limit_bytes(&self) -> Option<u64> {
        self.metadata
            .as_ref()
            .and_then(|metadata| metadata.pointer("/workflow/memoryLimitBytes"))
            .and_then(serde_json::Value::as_u64)
    }
}

/// The artifact store a deployment uses when it configures none: files under
/// `<data_dir>/artifacts`.
pub fn default_artifact_store(data_dir: &std::path::Path) -> FilesystemArtifactStore {
    FilesystemArtifactStore::new(data_dir.join("artifacts"))
}

/// Reject an image that does not export the workflow entry
/// (`runtara:agent-workflow-agent/capabilities`), and read from the manifests
/// compiled into it which steps may share a child checkpoint namespace (see
/// [`SharedChildSteps`]). This is called before the launch, so an artifact
/// without the entry cannot take a runner permit or receive a container
/// registry entry.
pub async fn inspect_current_workflow_image(
    image: &Image,
    artifacts: &dyn ArtifactStore,
) -> Result<SharedChildSteps> {
    let digest = image
        .artifact_digest()
        .map_err(crate::error::Error::Other)?;
    // Artifacts are addressed by their content, so an inspection that passed
    // holds for every later launch of the same digest: it is not read and
    // parsed again (several MiB per launch).
    if let Some(steps) = inspected_cache()
        .lock()
        .ok()
        .and_then(|cache| cache.get(&digest.to_string()).cloned())
    {
        return Ok(steps);
    }
    let bytes = artifacts
        .get(&digest)
        .await
        .map_err(|error| match error {
            runtara_artifact_store::ArtifactError::Io(io_err) => crate::error::Error::Io(io_err),
            other => crate::error::Error::Io(std::io::Error::other(format!(
                "read workflow artifact: {other}"
            ))),
        })?
        .ok_or_else(|| {
            crate::error::Error::ImageNotFound(format!(
                "workflow artifact {digest} is not in the store"
            ))
        })?;
    let inspected = tokio::task::spawn_blocking(move || {
        runtara_component_host::lifecycle::require_workflow_entry(&bytes)?;
        Ok::<_, anyhow::Error>(
            match runtara_component_host::workflow_manifest::shared_child_steps(&bytes) {
                Some(steps) => SharedChildSteps::known(steps),
                None => SharedChildSteps::unknown(),
            },
        )
    })
    .await
    .map_err(|error| {
        crate::error::Error::Other(format!("workflow ABI inspection task panicked: {error}"))
    })?
    .map_err(|error| {
        crate::error::Error::Other(format!("unsupported workflow image: {error:#}"))
    })?;
    if let Ok(mut cache) = inspected_cache().lock() {
        if cache.len() >= INSPECTED_CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(digest.to_string(), inspected.clone());
    }
    Ok(inspected)
}

/// Most workflow inspections kept ([`inspect_current_workflow_image`]).
const INSPECTED_CACHE_LIMIT: usize = 1024;

fn inspected_cache() -> &'static std::sync::Mutex<HashMap<String, SharedChildSteps>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<String, SharedChildSteps>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// How long a read of the `images` row is reused.
///
/// A launch reads its image on the way in, and the same image backs every
/// launch of that workflow version, so this is one read per burst instead of
/// one per instance. Short rather than permanent because the row is not truly
/// immutable: `register` upserts on `(tenant_id, name)`, so re-registering a
/// workflow rewrites the row a live id already points at.
const IMAGE_CACHE_TTL: Duration = Duration::from_secs(5);

type ImageCache = std::sync::Mutex<HashMap<String, (Instant, Image)>>;

fn image_cache() -> &'static ImageCache {
    static CACHE: std::sync::OnceLock<ImageCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn cached_image(image_id: &str) -> Option<Image> {
    let cache = image_cache().lock().ok()?;
    cache
        .get(image_id)
        .filter(|(at, _)| at.elapsed() < IMAGE_CACHE_TTL)
        .map(|(_, image)| image.clone())
}

fn cache_image(image_id: &str, image: &Image) {
    if let Ok(mut cache) = image_cache().lock() {
        cache.insert(image_id.to_string(), (Instant::now(), image.clone()));
    }
}

/// Drop every cached row.
///
/// Called on any write to `images`. Registration upserts by name, so the id
/// whose row it rewrote is not known here — and registration is rare next to
/// launching, so clearing everything is both correct and cheap.
fn invalidate_image_cache() {
    if let Ok(mut cache) = image_cache().lock() {
        cache.clear();
    }
}

/// Which images [`ImageRegistry::list_filtered`] should return.
#[derive(Debug, Default)]
pub struct ImageFilter {
    /// Restrict to one tenant.
    pub tenant_id: Option<String>,
    /// Exact name match; only meaningful together with `tenant_id`.
    pub name: Option<String>,
    /// Page size.
    pub limit: i64,
    /// Page offset.
    pub offset: i64,
}

/// Image registry - manages available images in the database.
#[derive(Clone)]
pub struct ImageRegistry {
    pool: PgPool,
}

/// Serializes, per digest, storing an artifact for a registration with
/// releasing it after a delete, so a release never removes bytes a
/// registration racing it has just pointed a row at.
async fn lock_artifact(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    digest: &Digest,
) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('runtara-artifact:' || $1, 0))")
        .bind(digest.as_str())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The stable image ID claimed for a tenant-scoped name.
///
/// `images` preserves its original primary key when a name is re-registered,
/// because `instance_images` refers to that ID.  Callers which need to create
/// the directory before registering the final metadata must therefore claim
/// the name first rather than speculating that a fresh UUID will win the
/// unique `(tenant_id, name)` race.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageNameClaim {
    /// The canonical image ID for this name.
    pub image_id: String,
    /// Whether this caller inserted the row which established the name.
    pub created: bool,
}

impl ImageRegistry {
    /// Create a new image registry
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Atomically claim the stable ID for an image name.
    ///
    /// The first writer inserts a minimal row using `candidate_image_id`; all
    /// subsequent writers read that exact ID.  Keeping this as an insert plus
    /// a new-statement read (rather than a read followed by an insert) is
    /// important: PostgreSQL's uniqueness check observes concurrent inserts
    /// which the earlier statement snapshot cannot yet see.
    ///
    /// The placeholder is deliberately retained if filesystem work later
    /// fails.  Removing it from a failed request could race another uploader
    /// which has already resolved the same canonical ID.  It is harmless to
    /// normal callers because no workflow stores the ID until registration
    /// succeeds, and the regular stale-image cleanup eventually reclaims an
    /// abandoned placeholder.
    pub async fn claim_name(
        &self,
        tenant_id: &str,
        name: &str,
        candidate_image_id: &str,
    ) -> Result<ImageNameClaim> {
        // A concurrent delete after a losing insert is extraordinarily rare,
        // but retrying makes the read-after-conflict path robust without ever
        // returning a speculative ID.
        for _ in 0..3 {
            let inserted: Option<String> = sqlx::query_scalar(
                r#"
                INSERT INTO images (
                    image_id, tenant_id, name, created_at, updated_at
                ) VALUES ($1, $2, $3, NOW(), NOW())
                ON CONFLICT (tenant_id, name) DO NOTHING
                RETURNING image_id
                "#,
            )
            .bind(candidate_image_id)
            .bind(tenant_id)
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;

            if let Some(image_id) = inserted {
                invalidate_image_cache();
                return Ok(ImageNameClaim {
                    image_id,
                    created: true,
                });
            }

            let existing: Option<String> = sqlx::query_scalar(
                "SELECT image_id FROM images WHERE tenant_id = $1 AND name = $2",
            )
            .bind(tenant_id)
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;

            if let Some(image_id) = existing {
                return Ok(ImageNameClaim {
                    image_id,
                    created: false,
                });
            }
        }

        Err(crate::error::Error::Other(format!(
            "image name '{name}' for tenant '{tenant_id}' was repeatedly removed while being claimed"
        )))
    }

    /// Register (or replace, by name) an image whose workflow artifact is
    /// `binary`: the bytes go to the artifact store and the row records
    /// their digest. Returns the digest.
    pub async fn register(
        &self,
        image: &Image,
        binary: &[u8],
        artifacts: &dyn ArtifactStore,
    ) -> Result<Digest> {
        self.register_digested(image, binary, Digest::of(binary), artifacts)
            .await
    }

    /// [`register`](Self::register) of `binary` whose digest the caller
    /// computed (`digest` must be [`Digest::of`] it): an image is hashed
    /// once on its way in, not by each layer it passes.
    pub async fn register_digested(
        &self,
        image: &Image,
        binary: &[u8],
        digest: Digest,
        artifacts: &dyn ArtifactStore,
    ) -> Result<Digest> {
        invalidate_image_cache();
        let mut tx = self.pool.begin().await?;
        lock_artifact(&mut tx, &digest).await?;
        artifacts
            .put_digested(binary, &digest)
            .await
            .map_err(|error| {
                crate::error::Error::Other(format!("store image artifact: {error}"))
            })?;
        sqlx::query(
            r#"
            INSERT INTO images (
                image_id, tenant_id, name, description, binary_digest,
                created_at, updated_at, metadata
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            ON CONFLICT (tenant_id, name) DO UPDATE SET
                description = EXCLUDED.description,
                binary_digest = EXCLUDED.binary_digest,
                binary_path = NULL,
                updated_at = EXCLUDED.updated_at,
                metadata = EXCLUDED.metadata
            "#,
        )
        .bind(&image.image_id)
        .bind(&image.tenant_id)
        .bind(&image.name)
        .bind(&image.description)
        .bind(digest.as_str())
        .bind(image.created_at)
        .bind(image.updated_at)
        .bind(&image.metadata)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        invalidate_image_cache();

        tracing::info!(
            image_id = %image.image_id,
            name = %image.name,
            digest = %digest,
            "Registered image"
        );

        Ok(digest)
    }

    /// Get an image by ID
    pub async fn get(&self, image_id: &str) -> Result<Option<Image>> {
        if let Some(hit) = cached_image(image_id) {
            return Ok(Some(hit));
        }

        let row: Option<ImageRow> = sqlx::query_as(
            r#"
            SELECT image_id, tenant_id, name, description, binary_digest,
                   created_at, updated_at, metadata
            FROM images
            WHERE image_id = $1
            "#,
        )
        .bind(image_id)
        .fetch_optional(&self.pool)
        .await?;

        let image: Option<Image> = row.map(|r| r.into());
        if let Some(image) = &image {
            cache_image(image_id, image);
        }
        Ok(image)
    }

    /// Move the artifacts of images registered before the artifact store
    /// (a `binary_path` on disk) into the store, recording their digest, and
    /// remove the old files. Returns how many were moved.
    ///
    /// An image's digest was backfilled from the checksum it recorded when it
    /// was stored; a file whose bytes no longer match it is left where it is
    /// and its image stays unrunnable, as it already was. A file that is gone
    /// leaves the image without an artifact.
    pub async fn import_legacy_artifacts(&self, artifacts: &dyn ArtifactStore) -> Result<u64> {
        let legacy: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT image_id, binary_path, binary_digest FROM images WHERE binary_path IS NOT NULL",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut imported = 0;
        for (image_id, path, recorded) in legacy {
            let bytes = match tokio::fs::read(&path).await {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    tracing::warn!(image_id = %image_id, path = %path, "Legacy image artifact is gone; the image has no artifact");
                    sqlx::query("UPDATE images SET binary_path = NULL WHERE image_id = $1 AND binary_path = $2")
                        .bind(&image_id)
                        .bind(&path)
                        .execute(&self.pool)
                        .await?;
                    continue;
                }
                Err(error) => {
                    tracing::warn!(image_id = %image_id, path = %path, error = %error, "Could not read legacy image artifact; left in place");
                    continue;
                }
            };
            let digest = Digest::of(&bytes);
            if recorded
                .as_deref()
                .is_some_and(|recorded| recorded != digest.as_str())
            {
                tracing::error!(image_id = %image_id, path = %path, recorded = ?recorded, actual = %digest, "Legacy image artifact does not match its recorded checksum; left in place");
                continue;
            }
            let mut tx = self.pool.begin().await?;
            lock_artifact(&mut tx, &digest).await?;
            artifacts.put(&bytes).await.map_err(|error| {
                crate::error::Error::Other(format!("store legacy image artifact: {error}"))
            })?;
            sqlx::query(
                "UPDATE images SET binary_digest = $3, binary_path = NULL \
                 WHERE image_id = $1 AND binary_path = $2",
            )
            .bind(&image_id)
            .bind(&path)
            .bind(digest.as_str())
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            let path = std::path::Path::new(&path);
            let _ = tokio::fs::remove_file(path).await;
            if let Some(dir) = path.parent() {
                // Only empty: the directory was the image's own.
                let _ = tokio::fs::remove_dir(dir).await;
            }
            imported += 1;
        }
        if imported > 0 {
            invalidate_image_cache();
            tracing::info!(
                imported,
                "Moved legacy image artifacts into the artifact store"
            );
        }
        Ok(imported)
    }

    /// Whether an image's registered artifact is still in the store.
    ///
    /// The row and the store can disagree. The row is immutable once written;
    /// the artifact can go missing — a wiped data dir, a half-restored backup,
    /// an operator clearing space. A caller about to reuse an artifact on the
    /// strength of its row is exactly the caller that needs to know which it
    /// has, because reusing a row whose file is gone produces an image that
    /// registers fine and refuses to start.
    ///
    /// `false` for an image that does not exist at all: a caller asking whether
    /// it can reuse this artifact gets the same answer either way.
    pub async fn artifact_present(
        &self,
        image_id: &str,
        artifacts: &dyn ArtifactStore,
    ) -> Result<bool> {
        let Some(image) = self.get(image_id).await? else {
            return Ok(false);
        };
        let Ok(digest) = image.artifact_digest() else {
            return Ok(false);
        };
        Ok(artifacts.exists(&digest).await.unwrap_or(false))
    }

    /// Get an image by ID, refusing one that belongs to another tenant.
    ///
    /// A hit owned by a different tenant reads as `None`, not as a rejection:
    /// telling a caller "this exists but is not yours" would leak the existence
    /// of another tenant's image. `None` for `tenant_id` skips the check, for
    /// callers that are not acting on behalf of a tenant.
    pub async fn get_scoped(
        &self,
        image_id: &str,
        tenant_id: Option<&str>,
    ) -> Result<Option<Image>> {
        if image_id.is_empty() {
            return Err(crate::error::Error::InvalidRequest(
                "image_id is required".to_string(),
            ));
        }

        let Some(image) = self.get(image_id).await? else {
            return Ok(None);
        };
        if let Some(tenant_id) = tenant_id
            && image.tenant_id != tenant_id
        {
            return Ok(None);
        }
        Ok(Some(image))
    }

    /// List images, narrowing as far as the caller's filters allow.
    ///
    /// An exact name is only meaningful within a tenant, so it selects the
    /// single-row lookup; a tenant alone pages that tenant's images; neither
    /// pages every image. Naming the three cases here keeps the choice with the
    /// table rather than with whoever is asking.
    pub async fn list_filtered(&self, filter: &ImageFilter) -> Result<Vec<Image>> {
        Ok(match (&filter.tenant_id, &filter.name) {
            (Some(tenant_id), Some(name)) => self
                .get_by_name(tenant_id, name)
                .await?
                .into_iter()
                .collect(),
            (Some(tenant_id), None) => {
                self.list_by_tenant(tenant_id, filter.limit, filter.offset)
                    .await?
            }
            (None, _) => self.list_all(filter.limit, filter.offset).await?,
        })
    }

    /// Get an image by name for a tenant
    pub async fn get_by_name(&self, tenant_id: &str, name: &str) -> Result<Option<Image>> {
        let row: Option<ImageRow> = sqlx::query_as(
            r#"
            SELECT image_id, tenant_id, name, description, binary_digest,
                   created_at, updated_at, metadata
            FROM images
            WHERE tenant_id = $1 AND name = $2
            "#,
        )
        .bind(tenant_id)
        .bind(name)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.map(|r| r.into()))
    }

    /// List images for a tenant
    pub async fn list(&self, tenant_id: &str) -> Result<Vec<Image>> {
        let rows: Vec<ImageRow> = sqlx::query_as(
            r#"
            SELECT image_id, tenant_id, name, description, binary_digest,
                   created_at, updated_at, metadata
            FROM images
            WHERE tenant_id = $1
            ORDER BY name
            "#,
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows.into_iter().map(|r| r.into()).collect())
    }

    /// List images for a tenant with pagination
    pub async fn list_by_tenant(
        &self,
        tenant_id: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Image>> {
        let rows: Vec<ImageRow> = sqlx::query_as(
            r#"
            SELECT image_id, tenant_id, name, description, binary_digest,
                   created_at, updated_at, metadata
            FROM images
            WHERE tenant_id = $1
            ORDER BY created_at DESC
            LIMIT $2 OFFSET $3
            "#,
        )
        .bind(tenant_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows.into_iter().map(|r| r.into()).collect())
    }

    /// List all images with pagination
    pub async fn list_all(&self, limit: i64, offset: i64) -> Result<Vec<Image>> {
        let rows: Vec<ImageRow> = sqlx::query_as(
            r#"
            SELECT image_id, tenant_id, name, description, binary_digest,
                   created_at, updated_at, metadata
            FROM images
            ORDER BY created_at DESC
            LIMIT $1 OFFSET $2
            "#,
        )
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows.into_iter().map(|r| r.into()).collect())
    }

    /// Delete an image, and its artifact once no other image names it.
    pub async fn delete(&self, image_id: &str, artifacts: &dyn ArtifactStore) -> Result<bool> {
        invalidate_image_cache();
        let mut tx = self.pool.begin().await?;
        let deleted: Option<Option<String>> =
            sqlx::query_scalar("DELETE FROM images WHERE image_id = $1 RETURNING binary_digest")
                .bind(image_id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(digest) = deleted else {
            return Ok(false);
        };
        let digest = digest
            .as_deref()
            .and_then(|digest| Digest::parse(digest).ok());
        if let Some(digest) = digest {
            lock_artifact(&mut tx, &digest).await?;
            let referenced: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM images WHERE binary_digest = $1)")
                    .bind(digest.as_str())
                    .fetch_one(&mut *tx)
                    .await?;
            if !referenced {
                // Released before the row's delete commits: a failure here
                // leaves the row, not a row whose artifact is gone.
                artifacts.delete(&digest).await.map_err(|error| {
                    crate::error::Error::Other(format!("release image artifact: {error}"))
                })?;
            }
        }
        tx.commit().await?;
        invalidate_image_cache();
        Ok(true)
    }
}

/// What [`ImageRegistry::collect_artifacts`] removed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CollectedArtifacts {
    /// Release records removed.
    pub records: usize,
    /// Artifacts removed.
    pub blobs: usize,
}

/// How old something unreferenced in the artifact store must be before it is
/// collected, so a publish in flight is never swept.
pub const ARTIFACT_GRACE: Duration = Duration::from_secs(24 * 3600);

impl ImageRegistry {
    /// Removes what nothing references any more, older than `grace` (see
    /// [`runtara_artifact_store::gc`]): release records no retained index
    /// names, then each blob no retained manifest names, unless an image
    /// names it. A blob is judged and deleted under the lock registration
    /// takes before it stores one, so an image being registered keeps its
    /// blob (SYN-777). Also answers the index digests of the releases the
    /// store holds.
    pub async fn collect_artifacts(
        &self,
        artifacts: &dyn ArtifactStore,
        grace: Duration,
    ) -> Result<(CollectedArtifacts, Vec<Digest>)> {
        self.collect_artifacts_preserving(artifacts, grace, &HashSet::new())
            .await
    }

    /// Like [`Self::collect_artifacts`], while also preserving every digest in
    /// `pinned` (such as this engine's active placed platform guests, so an
    /// engine never collects a guest it is actively placing even if another
    /// replica updates the shared manifest during a rolling upgrade).
    pub async fn collect_artifacts_preserving(
        &self,
        artifacts: &dyn ArtifactStore,
        grace: Duration,
        pinned: &HashSet<Digest>,
    ) -> Result<(CollectedArtifacts, Vec<Digest>)> {
        let other = |error: runtara_artifact_store::ArtifactError| {
            crate::error::Error::Other(format!("collect artifacts: {error}"))
        };
        let plan = runtara_artifact_store::gc::plan(artifacts, grace, std::time::SystemTime::now())
            .await
            .map_err(other)?;
        let mut collected = CollectedArtifacts::default();
        for key in &plan.records {
            if artifacts.delete_manifest(key).await.map_err(other)? {
                collected.records += 1;
            }
        }
        for digest in &plan.blobs {
            if pinned.contains(digest) {
                continue;
            }
            let mut tx = self.pool.begin().await?;
            lock_artifact(&mut tx, digest).await?;
            let named: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM images WHERE binary_digest = $1)")
                    .bind(digest.as_str())
                    .fetch_one(&mut *tx)
                    .await?;
            if !named && artifacts.delete(digest).await.map_err(other)? {
                collected.blobs += 1;
            }
            tx.commit().await?;
        }
        Ok((collected, plan.releases))
    }
}

/// Internal row type for database queries
#[derive(sqlx::FromRow)]
struct ImageRow {
    image_id: String,
    tenant_id: String,
    name: String,
    description: Option<String>,
    binary_digest: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    metadata: Option<serde_json::Value>,
}

impl From<ImageRow> for Image {
    fn from(row: ImageRow) -> Self {
        Image {
            image_id: row.image_id,
            tenant_id: row.tenant_id,
            name: row.name,
            description: row.description,
            binary_digest: row.binary_digest,
            created_at: row.created_at,
            updated_at: row.updated_at,
            metadata: row.metadata,
        }
    }
}

/// Builder for creating images
pub struct ImageBuilder {
    image_id: Option<String>,
    tenant_id: String,
    name: String,
    description: Option<String>,
    metadata: Option<serde_json::Value>,
}

impl ImageBuilder {
    /// Create a new image builder
    pub fn new(tenant_id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            image_id: None,
            tenant_id: tenant_id.into(),
            name: name.into(),
            description: None,
            metadata: None,
        }
    }

    /// Set custom image ID (defaults to UUID if not set)
    pub fn image_id(mut self, image_id: impl Into<String>) -> Self {
        self.image_id = Some(image_id.into());
        self
    }

    /// Set description
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Set metadata
    pub fn metadata(mut self, metadata: serde_json::Value) -> Self {
        self.metadata = Some(metadata);
        self
    }

    /// Build the image
    pub fn build(self) -> Image {
        let now = Utc::now();
        Image {
            image_id: self
                .image_id
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            tenant_id: self.tenant_id,
            name: self.name,
            description: self.description,
            binary_digest: None,
            created_at: now,
            updated_at: now,
            metadata: self.metadata,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_image_must_record_its_binary_checksum() {
        let workflow = |envelope: serde_json::Value| {
            ImageBuilder::new("tenant", "workflow")
                .metadata(serde_json::json!({ "workflow": envelope }))
                .build()
        };
        assert_eq!(
            workflow(serde_json::json!({ "binaryChecksum": "abc" })).workflow_binary_checksum(),
            Ok("abc")
        );
        assert!(
            workflow(serde_json::json!({ "compilerMode": "direct-wasm" }))
                .workflow_binary_checksum()
                .is_err()
        );
        assert!(
            workflow(serde_json::json!({ "binaryChecksum": "" }))
                .workflow_binary_checksum()
                .is_err()
        );

        let without_envelope = ImageBuilder::new("tenant", "image").build();
        assert!(
            without_envelope.workflow_binary_checksum().is_err(),
            "every image records its checksum"
        );
    }

    #[tokio::test]
    async fn inspect_distinguishes_store_io_errors_from_missing_artifacts() {
        use std::path::PathBuf;

        struct StubStore {
            fail_with_io: bool,
        }

        #[async_trait::async_trait]
        impl ArtifactStore for StubStore {
            async fn put(
                &self,
                _bytes: &[u8],
            ) -> std::result::Result<
                runtara_artifact_store::Digest,
                runtara_artifact_store::ArtifactError,
            > {
                unimplemented!()
            }
            async fn exists(
                &self,
                _digest: &runtara_artifact_store::Digest,
            ) -> std::result::Result<bool, runtara_artifact_store::ArtifactError> {
                unimplemented!()
            }
            async fn get(
                &self,
                _digest: &runtara_artifact_store::Digest,
            ) -> std::result::Result<Option<Vec<u8>>, runtara_artifact_store::ArtifactError>
            {
                if self.fail_with_io {
                    Err(runtara_artifact_store::ArtifactError::Io(
                        std::io::Error::other("Too many open files (os error 24)"),
                    ))
                } else {
                    Ok(None)
                }
            }
            async fn local_path(
                &self,
                _digest: &runtara_artifact_store::Digest,
            ) -> std::result::Result<Option<PathBuf>, runtara_artifact_store::ArtifactError>
            {
                unimplemented!()
            }
            async fn delete(
                &self,
                _digest: &runtara_artifact_store::Digest,
            ) -> std::result::Result<bool, runtara_artifact_store::ArtifactError> {
                unimplemented!()
            }
            async fn put_manifest(
                &self,
                _key: &str,
                _manifest: &runtara_artifact_store::Manifest,
            ) -> std::result::Result<(), runtara_artifact_store::ArtifactError> {
                unimplemented!()
            }
            async fn get_manifest(
                &self,
                _key: &str,
            ) -> std::result::Result<
                Option<runtara_artifact_store::Manifest>,
                runtara_artifact_store::ArtifactError,
            > {
                unimplemented!()
            }
            async fn list_manifests(
                &self,
                _prefix: &str,
            ) -> std::result::Result<Vec<String>, runtara_artifact_store::ArtifactError>
            {
                unimplemented!()
            }
            async fn delete_manifest(
                &self,
                _key: &str,
            ) -> std::result::Result<bool, runtara_artifact_store::ArtifactError> {
                unimplemented!()
            }
        }

        let mut image = ImageBuilder::new("tenant", "workflow").build();
        image.binary_digest =
            Some(runtara_artifact_store::Digest::of(b"unique-io-test-blob").to_string());

        let io_err = inspect_current_workflow_image(&image, &StubStore { fail_with_io: true })
            .await
            .expect_err("store I/O failure must error");
        assert!(
            matches!(io_err, crate::error::Error::Io(_)),
            "transient store read failure must surface as Error::Io, got {io_err:?}"
        );

        let missing_err = inspect_current_workflow_image(
            &image,
            &StubStore {
                fail_with_io: false,
            },
        )
        .await
        .expect_err("missing blob must error");
        assert!(
            matches!(missing_err, crate::error::Error::ImageNotFound(_)),
            "missing blob must surface as Error::ImageNotFound, got {missing_err:?}"
        );
    }
}

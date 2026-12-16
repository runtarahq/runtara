// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Background garbage collector for expired `BlobRef` objects (`run_blobs`).
//!
//! Safety invariants (`docs/blobref.md` §4.1(4), §4.4):
//! 1. **Tenant-scoped RLS**: discovers tenants under `tenant_scope::system`, then
//!    sweeps each tenant inside `tenant_scope::scoped(tenant_id, ...)`.
//! 2. **HITL protection**: `BlobLedger::list_gc_candidates` excludes any blob whose
//!    owning instance OR any `run_blob_pins` instance is `pending`/`running`/`suspended`,
//!    so a workflow parked for weeks waiting on human approval never loses its documents.
//! 3. **Shared-key safety**: before deleting a physical object, checks
//!    `has_other_active_object_ref` so deduplicated or copied references never delete
//!    a key another active blob still points to.
//! 4. **BYO retention**: `BlobStorageKind::ByoConnection` objects are NEVER deleted
//!    unless the tenant explicitly configured `ttl_policy = "ephemeral"` (enforced
//!    inside the optional [`ByoObjectDeleter`]).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use runtara_blobs::{BlobStore, BlobStoreError};
use runtara_core::persistence::blobs::{BlobLedger, BlobRecord, BlobStorageKind};
use runtara_store_postgres::tenant_scope::{scoped, system};
use tokio::sync::watch;
use tracing::{debug, info, warn};

/// Configuration for [`BlobGcWorker`].
#[derive(Debug, Clone)]
pub struct BlobGcWorkerConfig {
    /// Whether the worker runs.
    pub enabled: bool,
    /// Interval between GC sweeps.
    pub poll_interval: Duration,
    /// Maximum expired blobs processed per tenant per sweep.
    pub batch_size: i64,
}

impl Default for BlobGcWorkerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            poll_interval: Duration::from_secs(300),
            batch_size: 100,
        }
    }
}

impl BlobGcWorkerConfig {
    /// Read settings from process environment (`RUNTARA_BLOB_GC_*`).
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        if let Ok(raw) = std::env::var("RUNTARA_BLOB_GC_ENABLED") {
            cfg.enabled = !matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "false" | "0" | "no" | "off" | "disabled"
            );
        }
        if let Ok(raw) = std::env::var("RUNTARA_BLOB_GC_POLL_INTERVAL_SECS")
            && let Ok(secs) = raw.trim().parse::<u64>()
            && secs > 0
        {
            cfg.poll_interval = Duration::from_secs(secs);
        }
        if let Ok(raw) = std::env::var("RUNTARA_BLOB_GC_BATCH_SIZE")
            && let Ok(batch) = raw.trim().parse::<i64>()
            && batch > 0
        {
            cfg.batch_size = batch;
        }
        cfg
    }
}

/// Optional host callback for deleting Tier 2 BYO objects ONLY when the tenant's
/// `tenant_blob_config.ttl_policy` is `"ephemeral"`.
#[async_trait]
pub trait ByoObjectDeleter: Send + Sync {
    /// Delete the physical BYO object for `record` if and only if the tenant's
    /// configured `ttl_policy == "ephemeral"`. Returns `Ok(true)` if deleted,
    /// `Ok(false)` if retained (default `retain` policy).
    async fn delete_byo_if_ephemeral(
        &self,
        tenant_id: &str,
        record: &BlobRecord,
    ) -> Result<bool, String>;
}

/// Statistics from one GC sweep across all tenants.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BlobGcStats {
    /// Number of tenants scanned.
    pub tenants_scanned: u64,
    /// Number of expired blob rows marked `deleted`.
    pub blobs_deleted: u64,
    /// Number of physical objects removed from storage.
    pub objects_deleted: u64,
    /// Number of physical object deletes skipped because another active blob still references the key.
    pub shared_objects_preserved: u64,
    /// Number of blobs skipped due to transient errors (retried next cycle).
    pub errors: u64,
}

/// Periodic garbage collector for expired `run_blobs` rows and their physical objects.
pub struct BlobGcWorker {
    ledger: Arc<dyn BlobLedger>,
    scratch_store: Arc<dyn BlobStore>,
    byo_deleter: Option<Arc<dyn ByoObjectDeleter>>,
    config: BlobGcWorkerConfig,
}

impl BlobGcWorker {
    /// Create a new [`BlobGcWorker`].
    pub fn new(
        ledger: Arc<dyn BlobLedger>,
        scratch_store: Arc<dyn BlobStore>,
        byo_deleter: Option<Arc<dyn ByoObjectDeleter>>,
        config: BlobGcWorkerConfig,
    ) -> Self {
        Self {
            ledger,
            scratch_store,
            byo_deleter,
            config,
        }
    }

    /// Execute one GC sweep across all tenants that have active blobs.
    pub async fn sweep_once(&self) -> Result<BlobGcStats, String> {
        let mut stats = BlobGcStats::default();
        let tenants = system(self.ledger.list_blob_tenants(1_000))
            .await
            .map_err(|e| format!("list blob tenants: {e}"))?;
        let now = Utc::now();

        for tenant_id in tenants {
            stats.tenants_scanned += 1;
            let candidates = match scoped(
                &tenant_id,
                self.ledger
                    .list_gc_candidates(&tenant_id, now, self.config.batch_size),
            )
            .await
            {
                Ok(c) => c,
                Err(e) => {
                    warn!(tenant_id = %tenant_id, error = %e, "blob GC failed listing candidates");
                    stats.errors += 1;
                    continue;
                }
            };

            for record in candidates {
                match self.gc_one_blob(&tenant_id, &record).await {
                    Ok(GcBlobOutcome::WithObject) => {
                        stats.blobs_deleted += 1;
                        stats.objects_deleted += 1;
                    }
                    Ok(GcBlobOutcome::SharedKeyPreserved) => {
                        stats.blobs_deleted += 1;
                        stats.shared_objects_preserved += 1;
                    }
                    Ok(GcBlobOutcome::RetainedByo) => {
                        stats.blobs_deleted += 1;
                    }
                    Err(e) => {
                        warn!(
                            tenant_id = %tenant_id,
                            blob_id = %record.blob_id,
                            error = %e,
                            "blob GC failed deleting candidate; will retry on next sweep"
                        );
                        stats.errors += 1;
                    }
                }
            }
        }

        if stats.blobs_deleted > 0 || stats.errors > 0 {
            info!(
                tenants = stats.tenants_scanned,
                blobs_deleted = stats.blobs_deleted,
                objects_deleted = stats.objects_deleted,
                shared_preserved = stats.shared_objects_preserved,
                errors = stats.errors,
                "Blob GC sweep completed"
            );
        } else {
            debug!(
                tenants = stats.tenants_scanned,
                "Blob GC sweep found no expired blobs"
            );
        }

        Ok(stats)
    }

    async fn gc_one_blob(
        &self,
        tenant_id: &str,
        record: &BlobRecord,
    ) -> Result<GcBlobOutcome, String> {
        let shared = scoped(
            tenant_id,
            self.ledger.has_other_active_object_ref(tenant_id, record),
        )
        .await
        .map_err(|e| format!("check shared object ref: {e}"))?;

        let outcome = if shared {
            GcBlobOutcome::SharedKeyPreserved
        } else {
            match record.storage_kind {
                BlobStorageKind::PlatformScratch => {
                    match self.scratch_store.delete(&record.object_key).await {
                        Ok(()) | Err(BlobStoreError::NotFound(_)) => GcBlobOutcome::WithObject,
                        Err(e) => return Err(format!("delete scratch object: {e}")),
                    }
                }
                BlobStorageKind::ByoConnection => {
                    if let Some(deleter) = &self.byo_deleter {
                        if deleter.delete_byo_if_ephemeral(tenant_id, record).await? {
                            GcBlobOutcome::WithObject
                        } else {
                            GcBlobOutcome::RetainedByo
                        }
                    } else {
                        GcBlobOutcome::RetainedByo
                    }
                }
            }
        };

        scoped(
            tenant_id,
            self.ledger.mark_blob_deleted(tenant_id, &record.blob_id),
        )
        .await
        .map_err(|e| format!("mark blob deleted: {e}"))?;

        Ok(outcome)
    }

    /// Run the periodic GC loop until `shutdown` signals `true`.
    pub async fn run(self: Arc<Self>, mut shutdown: watch::Receiver<bool>) {
        if !self.config.enabled {
            info!("BlobGcWorker disabled by configuration");
            return;
        }
        info!(
            poll_interval_secs = self.config.poll_interval.as_secs(),
            batch_size = self.config.batch_size,
            "BlobGcWorker started"
        );
        let mut interval = tokio::time::interval(self.config.poll_interval);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = interval.tick() => {
                    if *shutdown.borrow() {
                        break;
                    }
                    if let Err(e) = self.sweep_once().await {
                        warn!(error = %e, "BlobGcWorker sweep failed");
                    }
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
            }
        }
        info!("BlobGcWorker stopped");
    }
}

enum GcBlobOutcome {
    WithObject,
    SharedKeyPreserved,
    RetainedByo,
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use chrono::Duration as ChronoDuration;
    use futures_util::StreamExt;
    use runtara_blobs::ObjectBlobStore;
    use runtara_core::domain::InstanceStatus;
    use runtara_core::persistence::Persistence;
    use runtara_core::persistence::blobs::{
        BlobCommitRequest, BlobQuotaConfig, BlobReserveOutcome, BlobReserveRequest, BlobSourceKind,
        BlobState, new_blob_id,
    };
    use runtara_core::persistence::memory::InMemoryPersistence;

    #[tokio::test]
    async fn hitl_suspended_instance_protects_blob_and_terminal_completion_allows_gc() {
        let persistence = Arc::new(InMemoryPersistence::new());
        let store: Arc<dyn BlobStore> = Arc::new(ObjectBlobStore::in_memory());
        let quota = BlobQuotaConfig::default();

        // Create a workflow instance and suspend it (simulating a long-running HITL wait).
        persistence
            .register_instance("inst-hitl", "tenant-a")
            .await
            .unwrap();
        persistence
            .update_instance_status("inst-hitl", InstanceStatus::Suspended, None)
            .await
            .unwrap();

        let blob_id = new_blob_id();
        let object_key = runtara_blobs::blob_object_key("tenant-a", &blob_id).unwrap();
        let payload = b"sensitive scanned invoice pdf";
        let stream = futures_util::stream::once(async {
            Ok::<Bytes, std::io::Error>(Bytes::from_static(payload))
        })
        .boxed();
        let written = store.put_stream(&object_key, stream, 1024).await.unwrap();

        // Reserve & commit with an already-past expires_at to prove active/suspended status pins it!
        let past = Utc::now() - ChronoDuration::hours(2);
        let reserved = persistence
            .reserve_blob(
                &BlobReserveRequest {
                    blob_id: blob_id.clone(),
                    tenant_id: "tenant-a".into(),
                    instance_id: Some("inst-hitl".into()),
                    storage_kind: BlobStorageKind::PlatformScratch,
                    connection_id: None,
                    bucket: None,
                    object_key: object_key.clone(),
                    filename: Some("invoice.pdf".into()),
                    content_type: "application/pdf".into(),
                    reserved_bytes: payload.len() as u64,
                    source_kind: BlobSourceKind::DirectUpload,
                    idempotency_key: None,
                    expires_at: past,
                },
                &quota,
            )
            .await
            .unwrap();
        assert!(matches!(reserved, BlobReserveOutcome::Reserved(_)));

        persistence
            .commit_blob(
                &BlobCommitRequest {
                    tenant_id: "tenant-a".into(),
                    blob_id: blob_id.clone(),
                    actual_size_bytes: written.size_bytes,
                    sha256: written.sha256.clone(),
                    object_key: None,
                    expires_at: past,
                },
                &quota,
            )
            .await
            .unwrap();

        let worker = BlobGcWorker::new(
            persistence.clone(),
            store.clone(),
            None,
            BlobGcWorkerConfig::default(),
        );

        // Sweep 1: instance is SUSPENDED (HITL) -> blob MUST survive!
        let stats1 = worker.sweep_once().await.unwrap();
        assert_eq!(stats1.blobs_deleted, 0);
        assert!(store.head(&object_key).await.unwrap().is_some());
        let usage = persistence.get_tenant_usage("tenant-a").await.unwrap();
        assert_eq!(usage.active_bytes, payload.len() as u64);

        // Complete the instance -> now expired blob MUST be deleted and quota freed!
        persistence
            .update_instance_status("inst-hitl", InstanceStatus::Completed, None)
            .await
            .unwrap();

        let stats2 = worker.sweep_once().await.unwrap();
        assert_eq!(stats2.blobs_deleted, 1);
        assert_eq!(stats2.objects_deleted, 1);
        assert!(store.head(&object_key).await.unwrap().is_none());

        let rec = persistence
            .get_blob("tenant-a", &blob_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rec.state, BlobState::Deleted);
        let usage_after = persistence.get_tenant_usage("tenant-a").await.unwrap();
        assert_eq!(usage_after.active_bytes, 0);
        assert_eq!(usage_after.active_count, 0);
    }

    #[tokio::test]
    async fn shared_object_key_is_preserved_when_another_active_blob_references_it() {
        let persistence = Arc::new(InMemoryPersistence::new());
        let store: Arc<dyn BlobStore> = Arc::new(ObjectBlobStore::in_memory());
        let quota = BlobQuotaConfig::default();

        let shared_key = runtara_blobs::blob_object_key("tenant-a", "blob_shared").unwrap();
        let stream = futures_util::stream::once(async {
            Ok::<Bytes, std::io::Error>(Bytes::from_static(b"hello"))
        })
        .boxed();
        let written = store.put_stream(&shared_key, stream, 1024).await.unwrap();

        let expired_id = new_blob_id();
        let live_id = new_blob_id();
        let past = Utc::now() - ChronoDuration::hours(1);
        let future = Utc::now() + ChronoDuration::hours(24);

        for (id, exp) in [(&expired_id, past), (&live_id, future)] {
            persistence
                .reserve_blob(
                    &BlobReserveRequest {
                        blob_id: id.clone(),
                        tenant_id: "tenant-a".into(),
                        instance_id: None,
                        storage_kind: BlobStorageKind::PlatformScratch,
                        connection_id: None,
                        bucket: None,
                        object_key: shared_key.clone(),
                        filename: None,
                        content_type: "text/plain".into(),
                        reserved_bytes: 5,
                        source_kind: BlobSourceKind::DirectUpload,
                        idempotency_key: None,
                        expires_at: exp,
                    },
                    &quota,
                )
                .await
                .unwrap();
            persistence
                .commit_blob(
                    &BlobCommitRequest {
                        tenant_id: "tenant-a".into(),
                        blob_id: id.clone(),
                        actual_size_bytes: written.size_bytes,
                        sha256: written.sha256.clone(),
                        object_key: None,
                        expires_at: exp,
                    },
                    &quota,
                )
                .await
                .unwrap();
        }

        let worker = BlobGcWorker::new(
            persistence.clone(),
            store.clone(),
            None,
            BlobGcWorkerConfig::default(),
        );
        let stats = worker.sweep_once().await.unwrap();
        assert_eq!(stats.blobs_deleted, 1);
        assert_eq!(stats.objects_deleted, 0);
        assert_eq!(stats.shared_objects_preserved, 1);
        // Physical object MUST still exist for `live_id`!
        assert!(store.head(&shared_key).await.unwrap().is_some());
    }
}

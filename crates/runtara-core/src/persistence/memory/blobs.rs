// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! In-memory [`BlobLedger`] implementation for [`InMemoryPersistence`].

use std::collections::BTreeSet;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::domain::InstanceStatus;
use crate::error::CoreError;
use crate::persistence::blobs::{
    BlobCommitRequest, BlobLedger, BlobQuotaConfig, BlobRecord, BlobReserveOutcome,
    BlobReserveRequest, BlobState, TenantBlobUsage,
};

use super::InMemoryPersistence;

fn is_live_status(status: InstanceStatus) -> bool {
    matches!(
        status,
        InstanceStatus::Pending | InstanceStatus::Running | InstanceStatus::Suspended
    )
}

#[async_trait]
impl BlobLedger for InMemoryPersistence {
    async fn reserve_blob(
        &self,
        req: &BlobReserveRequest,
        quota: &BlobQuotaConfig,
    ) -> Result<BlobReserveOutcome, CoreError> {
        req.validate(quota)?;
        let mut store = self.store.lock().unwrap();
        let now = Utc::now();

        // Check idempotency key within (tenant_id, instance_id) or pre-launch (tenant_id, None).
        if let Some(idem_key) = &req.idempotency_key {
            let existing_id = store
                .blobs
                .values()
                .filter(|b| {
                    b.tenant_id == req.tenant_id
                        && b.instance_id == req.instance_id
                        && b.idempotency_key.as_deref() == Some(idem_key.as_str())
                        && b.state != BlobState::Deleted
                })
                .max_by_key(|b| b.created_at)
                .map(|b| b.blob_id.clone());

            if let Some(existing_id) = existing_id {
                let existing = store.blobs.get(&existing_id).unwrap().clone();
                if existing.state.is_readable() {
                    return Ok(BlobReserveOutcome::ExistingReady(existing));
                }
                if existing.state == BlobState::Uploading {
                    // Replace stale uploading attempt and release its reservation.
                    if let Some(removed) = store.blobs.remove(&existing_id)
                        && let Some(usage) = store.tenant_blob_usage.get_mut(&req.tenant_id)
                    {
                        usage.active_bytes = usage.active_bytes.saturating_sub(removed.size_bytes);
                        usage.active_count = usage.active_count.saturating_sub(1);
                        usage.updated_at = now;
                    }
                }
            }
        }

        // Check per-run limits
        if let Some(ref inst_id) = req.instance_id {
            let mut run_bytes = 0u64;
            let mut run_count = 0u64;
            for b in store.blobs.values() {
                if b.tenant_id == req.tenant_id
                    && b.instance_id.as_deref() == Some(inst_id.as_str())
                    && b.state.counts_against_quota()
                {
                    run_bytes = run_bytes.saturating_add(b.size_bytes);
                    run_count += 1;
                }
            }
            if run_count >= quota.max_run_blobs {
                return Err(CoreError::ValidationError {
                    field: "instance_id".into(),
                    message: format!(
                        "BLOB_QUOTA_EXCEEDED: run blob count {} reached max_run_blobs ({})",
                        run_count, quota.max_run_blobs
                    ),
                });
            }
            if run_bytes.saturating_add(req.reserved_bytes) > quota.max_run_bytes {
                return Err(CoreError::ValidationError {
                    field: "size_bytes".into(),
                    message: format!(
                        "BLOB_QUOTA_EXCEEDED: run bytes would exceed max_run_bytes ({})",
                        quota.max_run_bytes
                    ),
                });
            }
        }

        // Check & reserve per-tenant quota
        let usage = store
            .tenant_blob_usage
            .entry(req.tenant_id.clone())
            .or_insert_with(|| TenantBlobUsage {
                tenant_id: req.tenant_id.clone(),
                active_bytes: 0,
                active_count: 0,
                updated_at: now,
            });
        if usage.active_bytes.saturating_add(req.reserved_bytes) > quota.tenant_quota_bytes {
            return Err(CoreError::ValidationError {
                field: "size_bytes".into(),
                message: format!(
                    "BLOB_QUOTA_EXCEEDED: tenant active bytes {} + {} exceeds quota {}",
                    usage.active_bytes, req.reserved_bytes, quota.tenant_quota_bytes
                ),
            });
        }
        usage.active_bytes = usage.active_bytes.saturating_add(req.reserved_bytes);
        usage.active_count += 1;
        usage.updated_at = now;

        let record = BlobRecord {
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
        };
        store.blobs.insert(record.blob_id.clone(), record.clone());
        Ok(BlobReserveOutcome::Reserved(record))
    }

    async fn commit_blob(
        &self,
        req: &BlobCommitRequest,
        quota: &BlobQuotaConfig,
    ) -> Result<BlobRecord, CoreError> {
        req.validate(quota)?;
        let mut store = self.store.lock().unwrap();
        let now = Utc::now();

        let existing = store
            .blobs
            .get(&req.blob_id)
            .filter(|b| b.tenant_id == req.tenant_id)
            .cloned()
            .ok_or_else(|| CoreError::ValidationError {
                field: "blob_id".into(),
                message: format!("BLOB_NOT_FOUND: {}", req.blob_id),
            })?;

        if existing.state != BlobState::Uploading {
            return Err(CoreError::ValidationError {
                field: "state".into(),
                message: format!(
                    "blob {} cannot commit from state {}",
                    req.blob_id,
                    existing.state.as_str()
                ),
            });
        }

        let delta_up = req.actual_size_bytes.saturating_sub(existing.size_bytes);
        let delta_down = existing.size_bytes.saturating_sub(req.actual_size_bytes);

        if let Some(ref inst_id) = existing.instance_id {
            let run_bytes: u64 = store
                .blobs
                .values()
                .filter(|b| {
                    b.tenant_id == req.tenant_id
                        && b.instance_id.as_deref() == Some(inst_id.as_str())
                        && b.state.counts_against_quota()
                })
                .map(|b| b.size_bytes)
                .sum();
            let projected = run_bytes
                .saturating_add(delta_up)
                .saturating_sub(delta_down);
            if projected > quota.max_run_bytes {
                return Err(CoreError::ValidationError {
                    field: "size_bytes".into(),
                    message: format!(
                        "BLOB_QUOTA_EXCEEDED: run bytes {} exceeds max_run_bytes ({})",
                        projected, quota.max_run_bytes
                    ),
                });
            }
        }

        let usage = store
            .tenant_blob_usage
            .entry(req.tenant_id.clone())
            .or_insert_with(|| TenantBlobUsage {
                tenant_id: req.tenant_id.clone(),
                active_bytes: 0,
                active_count: 0,
                updated_at: now,
            });
        let projected_tenant = usage
            .active_bytes
            .saturating_add(delta_up)
            .saturating_sub(delta_down);
        if projected_tenant > quota.tenant_quota_bytes {
            return Err(CoreError::ValidationError {
                field: "size_bytes".into(),
                message: format!(
                    "BLOB_QUOTA_EXCEEDED: tenant bytes {} exceeds quota {}",
                    projected_tenant, quota.tenant_quota_bytes
                ),
            });
        }
        usage.active_bytes = projected_tenant;
        usage.updated_at = now;

        let entry = store.blobs.get_mut(&req.blob_id).unwrap();
        entry.size_bytes = req.actual_size_bytes;
        entry.sha256 = Some(req.sha256.clone());
        entry.state = BlobState::Ready;
        entry.expires_at = req.expires_at;
        if let Some(ref key) = req.object_key {
            entry.object_key = key.clone();
        }
        entry.updated_at = now;
        Ok(entry.clone())
    }

    async fn abort_blob(
        &self,
        tenant_id: &str,
        blob_id: &str,
    ) -> Result<Option<BlobRecord>, CoreError> {
        let mut store = self.store.lock().unwrap();
        let now = Utc::now();
        let Some(entry) = store.blobs.get_mut(blob_id) else {
            return Ok(None);
        };
        if entry.tenant_id != tenant_id || entry.state != BlobState::Uploading {
            return Ok(None);
        }
        let reserved = entry.size_bytes;
        entry.state = BlobState::Deleted;
        entry.updated_at = now;
        let out = entry.clone();
        if let Some(usage) = store.tenant_blob_usage.get_mut(tenant_id) {
            usage.active_bytes = usage.active_bytes.saturating_sub(reserved);
            usage.active_count = usage.active_count.saturating_sub(1);
            usage.updated_at = now;
        }
        Ok(Some(out))
    }

    async fn get_blob(
        &self,
        tenant_id: &str,
        blob_id: &str,
    ) -> Result<Option<BlobRecord>, CoreError> {
        let store = self.store.lock().unwrap();
        Ok(store
            .blobs
            .get(blob_id)
            .filter(|b| b.tenant_id == tenant_id)
            .cloned())
    }

    async fn find_ready_by_sha256(
        &self,
        tenant_id: &str,
        sha256: &str,
    ) -> Result<Option<BlobRecord>, CoreError> {
        let store = self.store.lock().unwrap();
        Ok(store
            .blobs
            .values()
            .filter(|b| {
                b.tenant_id == tenant_id
                    && b.sha256.as_deref() == Some(sha256)
                    && b.state.is_readable()
            })
            .max_by_key(|b| b.created_at)
            .cloned())
    }

    async fn bind_or_pin_blobs_for_instance(
        &self,
        tenant_id: &str,
        instance_id: &str,
        blob_ids: &[String],
        expires_at: DateTime<Utc>,
    ) -> Result<(), CoreError> {
        if blob_ids.is_empty() {
            return Ok(());
        }
        let mut store = self.store.lock().unwrap();
        let now = Utc::now();

        for blob_id in blob_ids {
            let Some(blob) = store.blobs.get(blob_id) else {
                return Err(CoreError::ValidationError {
                    field: "blob_id".into(),
                    message: format!("BLOB_EXPIRED: blob {blob_id} does not exist"),
                });
            };
            if blob.tenant_id != tenant_id || !blob.state.is_readable() {
                return Err(CoreError::ValidationError {
                    field: "blob_id".into(),
                    message: format!("BLOB_EXPIRED: blob {blob_id} is not available"),
                });
            }
        }

        for blob_id in blob_ids {
            let blob = store.blobs.get_mut(blob_id).unwrap();
            if blob.instance_id.is_none() {
                blob.instance_id = Some(instance_id.to_owned());
            }
            if expires_at > blob.expires_at {
                blob.expires_at = expires_at;
            }
            blob.updated_at = now;
            store
                .blob_pins
                .insert((blob_id.clone(), instance_id.to_owned()));
        }
        Ok(())
    }

    async fn unpin_instance_blobs(
        &self,
        tenant_id: &str,
        instance_id: &str,
        post_completion_expires_at: DateTime<Utc>,
    ) -> Result<u64, CoreError> {
        let mut store = self.store.lock().unwrap();
        let now = Utc::now();
        store
            .blob_pins
            .retain(|(_, inst)| inst.as_str() != instance_id);

        let mut updated = 0u64;
        for blob in store.blobs.values_mut() {
            if blob.tenant_id == tenant_id
                && blob.instance_id.as_deref() == Some(instance_id)
                && blob.state.is_readable()
            {
                if post_completion_expires_at > blob.expires_at {
                    blob.expires_at = post_completion_expires_at;
                }
                if blob.state == BlobState::Pinned && blob.pinned_until.is_none_or(|t| t <= now) {
                    blob.state = BlobState::Ready;
                }
                blob.updated_at = now;
                updated += 1;
            }
        }
        Ok(updated)
    }

    async fn expire_instance_blobs_now(
        &self,
        tenant_id: &str,
        instance_id: &str,
        now: DateTime<Utc>,
    ) -> Result<u64, CoreError> {
        let mut store = self.store.lock().unwrap();
        store
            .blob_pins
            .retain(|(_, inst)| inst.as_str() != instance_id);

        let pinned_blob_ids: BTreeSet<String> = store
            .blob_pins
            .iter()
            .map(|(blob_id, _)| blob_id.clone())
            .collect();

        let mut updated = 0u64;
        for blob in store.blobs.values_mut() {
            if blob.tenant_id == tenant_id
                && blob.instance_id.as_deref() == Some(instance_id)
                && blob.state != BlobState::Deleted
                && !pinned_blob_ids.contains(&blob.blob_id)
            {
                blob.state = BlobState::Expired;
                blob.expires_at = now;
                blob.pinned_until = None;
                blob.updated_at = now;
                updated += 1;
            }
        }
        Ok(updated)
    }

    async fn get_tenant_usage(&self, tenant_id: &str) -> Result<TenantBlobUsage, CoreError> {
        let store = self.store.lock().unwrap();
        Ok(store
            .tenant_blob_usage
            .get(tenant_id)
            .cloned()
            .unwrap_or_else(|| TenantBlobUsage {
                tenant_id: tenant_id.to_owned(),
                active_bytes: 0,
                active_count: 0,
                updated_at: Utc::now(),
            }))
    }

    async fn list_gc_candidates(
        &self,
        tenant_id: &str,
        now: DateTime<Utc>,
        limit: i64,
    ) -> Result<Vec<BlobRecord>, CoreError> {
        let store = self.store.lock().unwrap();
        let max_items = usize::try_from(limit.max(0)).unwrap_or(0);
        let mut out = Vec::new();
        for blob in store.blobs.values() {
            if blob.tenant_id != tenant_id || blob.state == BlobState::Deleted {
                continue;
            }
            if blob.expires_at > now {
                continue;
            }
            if blob.state == BlobState::Pinned && blob.pinned_until.is_none_or(|until| until > now)
            {
                continue;
            }
            if blob.state != BlobState::Uploading {
                // Never delete if owning instance is live
                if let Some(ref owner) = blob.instance_id
                    && store
                        .instances
                        .get(owner)
                        .is_some_and(|inst| is_live_status(inst.status))
                {
                    continue;
                }
                // Never delete if any pinned instance is live
                let has_live_pin = store.blob_pins.iter().any(|(bid, inst_id)| {
                    bid == &blob.blob_id
                        && store
                            .instances
                            .get(inst_id)
                            .is_some_and(|inst| is_live_status(inst.status))
                });
                if has_live_pin {
                    continue;
                }
            }
            out.push(blob.clone());
            if out.len() >= max_items {
                break;
            }
        }
        Ok(out)
    }

    async fn has_other_active_object_ref(
        &self,
        tenant_id: &str,
        record: &BlobRecord,
    ) -> Result<bool, CoreError> {
        let store = self.store.lock().unwrap();
        Ok(store.blobs.values().any(|b| {
            b.tenant_id == tenant_id
                && b.blob_id != record.blob_id
                && b.state.counts_against_quota()
                && b.storage_kind == record.storage_kind
                && b.connection_id == record.connection_id
                && b.bucket == record.bucket
                && b.object_key == record.object_key
        }))
    }

    async fn mark_blob_deleted(&self, tenant_id: &str, blob_id: &str) -> Result<bool, CoreError> {
        let mut store = self.store.lock().unwrap();
        let now = Utc::now();
        let Some(entry) = store.blobs.get_mut(blob_id) else {
            return Ok(false);
        };
        if entry.tenant_id != tenant_id || entry.state == BlobState::Deleted {
            return Ok(false);
        }
        let decrement = entry.state.counts_against_quota() || entry.state == BlobState::Expired;
        let bytes = entry.size_bytes;
        entry.state = BlobState::Deleted;
        entry.updated_at = now;
        store.blob_pins.retain(|(bid, _)| bid != blob_id);
        if decrement && let Some(usage) = store.tenant_blob_usage.get_mut(tenant_id) {
            usage.active_bytes = usage.active_bytes.saturating_sub(bytes);
            usage.active_count = usage.active_count.saturating_sub(1);
            usage.updated_at = now;
        }
        Ok(true)
    }

    async fn list_blob_tenants(&self, limit: i64) -> Result<Vec<String>, CoreError> {
        let store = self.store.lock().unwrap();
        let max_items = usize::try_from(limit.max(0)).unwrap_or(0);
        let mut tenants = BTreeSet::new();
        for blob in store.blobs.values() {
            if blob.state != BlobState::Deleted {
                tenants.insert(blob.tenant_id.clone());
                if tenants.len() >= max_items {
                    break;
                }
            }
        }
        Ok(tenants.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use super::*;
    use crate::persistence::Persistence;
    use crate::persistence::blobs::{BlobSourceKind, BlobStorageKind, new_blob_id};

    fn test_quota() -> BlobQuotaConfig {
        BlobQuotaConfig {
            max_file_bytes: 1_000,
            max_run_bytes: 2_000,
            max_run_blobs: 5,
            tenant_quota_bytes: 3_000,
            ..BlobQuotaConfig::default()
        }
    }

    fn reserve_req(
        tenant_id: &str,
        instance_id: Option<&str>,
        size: u64,
        idem: Option<&str>,
    ) -> BlobReserveRequest {
        let blob_id = new_blob_id();
        BlobReserveRequest {
            object_key: format!("t/{blob_id}"),
            blob_id,
            tenant_id: tenant_id.to_owned(),
            instance_id: instance_id.map(str::to_owned),
            storage_kind: BlobStorageKind::PlatformScratch,
            connection_id: None,
            bucket: None,
            filename: Some("doc.pdf".into()),
            content_type: "application/pdf".into(),
            reserved_bytes: size,
            source_kind: BlobSourceKind::HttpDownload,
            idempotency_key: idem.map(str::to_owned),
            expires_at: Utc::now() + Duration::minutes(30),
        }
    }

    #[tokio::test]
    async fn reserve_commit_idempotency_quota_and_parked_gc_invariants() {
        let store = InMemoryPersistence::new();
        let quota = test_quota();
        let sha = "a".repeat(64);

        store.register_instance("inst-1", "t1").await.unwrap();
        // Mark inst-1 suspended (parked HITL)
        store
            .update_instance_status("inst-1", InstanceStatus::Suspended, None)
            .await
            .unwrap();

        let req = reserve_req("t1", Some("inst-1"), 800, Some("step:dl:1"));
        let BlobReserveOutcome::Reserved(rec) = store.reserve_blob(&req, &quota).await.unwrap()
        else {
            panic!("expected Reserved");
        };
        assert_eq!(
            store.get_tenant_usage("t1").await.unwrap().active_bytes,
            800
        );

        // Commit with actual size 600 reconciles usage down cleanly.
        let committed = store
            .commit_blob(
                &BlobCommitRequest {
                    tenant_id: "t1".into(),
                    blob_id: rec.blob_id.clone(),
                    actual_size_bytes: 600,
                    sha256: sha.clone(),
                    expires_at: Utc::now() - Duration::minutes(1), // already past expires_at
                    object_key: None,
                },
                &quota,
            )
            .await
            .unwrap();
        assert_eq!(committed.state, BlobState::Ready);
        assert_eq!(
            store.get_tenant_usage("t1").await.unwrap().active_bytes,
            600
        );

        // Retry with same idempotency key returns ExistingReady without touching quota.
        let retry_req = reserve_req("t1", Some("inst-1"), 800, Some("step:dl:1"));
        let BlobReserveOutcome::ExistingReady(reused) =
            store.reserve_blob(&retry_req, &quota).await.unwrap()
        else {
            panic!("expected ExistingReady");
        };
        assert_eq!(reused.blob_id, rec.blob_id);
        assert_eq!(
            store.get_tenant_usage("t1").await.unwrap().active_bytes,
            600
        );

        // Tenant isolation: t2 cannot see t1's blob.
        assert!(store.get_blob("t2", &rec.blob_id).await.unwrap().is_none());

        // Parked HITL instance protects blob from GC even when expires_at <= now.
        let gc = store
            .list_gc_candidates("t1", Utc::now(), 10)
            .await
            .unwrap();
        assert!(gc.is_empty(), "suspended instance must protect its blob");

        // Once instance completes, blob becomes GC eligible.
        store
            .update_instance_status("inst-1", InstanceStatus::Completed, None)
            .await
            .unwrap();
        let gc = store
            .list_gc_candidates("t1", Utc::now(), 10)
            .await
            .unwrap();
        assert_eq!(gc.len(), 1);
        assert_eq!(gc[0].blob_id, rec.blob_id);

        assert!(store.mark_blob_deleted("t1", &rec.blob_id).await.unwrap());
        assert_eq!(store.get_tenant_usage("t1").await.unwrap().active_bytes, 0);
    }

    #[tokio::test]
    async fn quota_overflow_fails_without_leaking_active_bytes() {
        let store = InMemoryPersistence::new();
        let quota = BlobQuotaConfig {
            max_file_bytes: 1_000,
            tenant_quota_bytes: 1_200,
            ..BlobQuotaConfig::default()
        };
        let r1 = reserve_req("t1", None, 900, None);
        store.reserve_blob(&r1, &quota).await.unwrap();
        assert_eq!(
            store.get_tenant_usage("t1").await.unwrap().active_bytes,
            900
        );

        let r2 = reserve_req("t1", None, 400, None);
        assert!(store.reserve_blob(&r2, &quota).await.is_err());
        assert_eq!(
            store.get_tenant_usage("t1").await.unwrap().active_bytes,
            900
        );
        assert_eq!(store.get_tenant_usage("t1").await.unwrap().active_count, 1);

        // Aborting r1 restores usage to 0.
        assert!(store.abort_blob("t1", &r1.blob_id).await.unwrap().is_some());
        assert_eq!(store.get_tenant_usage("t1").await.unwrap().active_bytes, 0);
        assert_eq!(store.get_tenant_usage("t1").await.unwrap().active_count, 0);
    }

    #[tokio::test]
    async fn direct_upload_idempotency_without_instance_id_replaces_uploading_and_reuses_ready() {
        let store = InMemoryPersistence::new();
        let quota = test_quota();
        let sha = "b".repeat(64);

        // 1. First pre-launch reservation (instance_id = None) with idempotency key.
        let req1 = reserve_req("t1", None, 400, Some("direct-upload-1"));
        let BlobReserveOutcome::Reserved(rec1) = store.reserve_blob(&req1, &quota).await.unwrap()
        else {
            panic!("expected Reserved");
        };
        assert_eq!(
            store.get_tenant_usage("t1").await.unwrap().active_bytes,
            400
        );
        assert_eq!(store.get_tenant_usage("t1").await.unwrap().active_count, 1);

        // 2. Retrying while still Uploading replaces the stale attempt without leaking quota.
        let req2 = reserve_req("t1", None, 500, Some("direct-upload-1"));
        let BlobReserveOutcome::Reserved(rec2) = store.reserve_blob(&req2, &quota).await.unwrap()
        else {
            panic!("expected Reserved replacement");
        };
        assert_ne!(rec2.blob_id, rec1.blob_id);
        assert!(store.get_blob("t1", &rec1.blob_id).await.unwrap().is_none());
        assert_eq!(
            store.get_tenant_usage("t1").await.unwrap().active_bytes,
            500
        );
        assert_eq!(store.get_tenant_usage("t1").await.unwrap().active_count, 1);

        // 3. Commit rec2 -> Ready.
        let committed = store
            .commit_blob(
                &BlobCommitRequest {
                    tenant_id: "t1".into(),
                    blob_id: rec2.blob_id.clone(),
                    actual_size_bytes: 350,
                    sha256: sha,
                    expires_at: Utc::now() + Duration::hours(1),
                    object_key: None,
                },
                &quota,
            )
            .await
            .unwrap();
        assert_eq!(committed.state, BlobState::Ready);

        // 4. Retrying after commit returns ExistingReady without reserving extra quota.
        let req3 = reserve_req("t1", None, 350, Some("direct-upload-1"));
        let BlobReserveOutcome::ExistingReady(reused) =
            store.reserve_blob(&req3, &quota).await.unwrap()
        else {
            panic!("expected ExistingReady");
        };
        assert_eq!(reused.blob_id, rec2.blob_id);
        assert_eq!(reused.size_bytes, 350);
        assert_eq!(
            store.get_tenant_usage("t1").await.unwrap().active_bytes,
            350
        );
        assert_eq!(store.get_tenant_usage("t1").await.unwrap().active_count, 1);

        // 5. Same idempotency key in a different tenant still reserves independently.
        let other_tenant = reserve_req("t2", None, 200, Some("direct-upload-1"));
        let BlobReserveOutcome::Reserved(t2_rec) =
            store.reserve_blob(&other_tenant, &quota).await.unwrap()
        else {
            panic!("expected Reserved for other tenant");
        };
        assert_ne!(t2_rec.blob_id, rec2.blob_id);
    }
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! PostgreSQL [`BlobLedger`] implementation over `run_blobs`, `run_blob_pins`,
//! and `tenant_blob_usage`.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use runtara_core::error::CoreError;
use runtara_core::persistence::blobs::{
    BlobCommitRequest, BlobLedger, BlobQuotaConfig, BlobRecord, BlobReserveOutcome,
    BlobReserveRequest, BlobSourceKind, BlobState, BlobStorageKind, TenantBlobUsage,
};
use sqlx::{FromRow, Postgres, Transaction};

use crate::PostgresPersistence;
use crate::rows::DbResult;

#[derive(FromRow)]
struct BlobRow {
    blob_id: String,
    tenant_id: String,
    instance_id: Option<String>,
    storage_kind: String,
    connection_id: Option<String>,
    bucket: Option<String>,
    object_key: String,
    filename: Option<String>,
    content_type: String,
    size_bytes: i64,
    sha256: Option<String>,
    state: String,
    source_kind: String,
    idempotency_key: Option<String>,
    pinned_until: Option<DateTime<Utc>>,
    expires_at: DateTime<Utc>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl BlobRow {
    fn into_record(self) -> Result<BlobRecord, CoreError> {
        Ok(BlobRecord {
            blob_id: self.blob_id,
            tenant_id: self.tenant_id,
            instance_id: self.instance_id,
            storage_kind: BlobStorageKind::parse(&self.storage_kind)?,
            connection_id: self.connection_id,
            bucket: self.bucket,
            object_key: self.object_key,
            filename: self.filename,
            content_type: self.content_type,
            size_bytes: u64::try_from(self.size_bytes).unwrap_or(0),
            sha256: self.sha256,
            state: BlobState::parse(&self.state)?,
            source_kind: BlobSourceKind::parse(&self.source_kind)?,
            idempotency_key: self.idempotency_key,
            pinned_until: self.pinned_until,
            expires_at: self.expires_at,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

const SELECT_BLOB_COLS: &str = "\
    blob_id, tenant_id, instance_id, storage_kind, connection_id, bucket, \
    object_key, filename, content_type, size_bytes, sha256, state, \
    source_kind, idempotency_key, pinned_until, expires_at, created_at, updated_at";

async fn ensure_and_lock_usage(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: &str,
) -> Result<(u64, u64), CoreError> {
    sqlx::query(
        "INSERT INTO tenant_blob_usage (tenant_id, active_bytes, active_count) \
         VALUES ($1, 0, 0) ON CONFLICT (tenant_id) DO NOTHING",
    )
    .bind(tenant_id)
    .execute(&mut **tx)
    .await
    .db()?;

    let (active_bytes, active_count): (i64, i64) = sqlx::query_as(
        "SELECT active_bytes, active_count FROM tenant_blob_usage \
         WHERE tenant_id = $1 FOR UPDATE",
    )
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await
    .db()?;

    Ok((
        u64::try_from(active_bytes).unwrap_or(0),
        u64::try_from(active_count).unwrap_or(0),
    ))
}

#[async_trait]
impl BlobLedger for PostgresPersistence {
    async fn reserve_blob(
        &self,
        req: &BlobReserveRequest,
        quota: &BlobQuotaConfig,
    ) -> Result<BlobReserveOutcome, CoreError> {
        req.validate(quota)?;
        let reserved_i64 =
            i64::try_from(req.reserved_bytes).map_err(|_| CoreError::ValidationError {
                field: "size_bytes".into(),
                message: "reserved_bytes overflows BIGINT".into(),
            })?;

        let mut tx = self.pool.begin().await.db()?;

        // Serialize per-tenant quota checks & reservations.
        let (mut active_bytes, mut active_count) =
            ensure_and_lock_usage(&mut tx, &req.tenant_id).await?;

        // Check idempotency key within (tenant_id, instance_id) or pre-launch (tenant_id, None).
        if let Some(idem_key) = &req.idempotency_key {
            let existing_row = match &req.instance_id {
                Some(inst_id) => {
                    let query = format!(
                        "SELECT {SELECT_BLOB_COLS} FROM run_blobs \
                         WHERE tenant_id = $1 AND instance_id = $2 AND idempotency_key = $3 \
                           AND state <> 'deleted' \
                         FOR UPDATE"
                    );
                    sqlx::query_as::<_, BlobRow>(&query)
                        .bind(&req.tenant_id)
                        .bind(inst_id)
                        .bind(idem_key)
                        .fetch_optional(&mut *tx)
                        .await
                        .db()?
                }
                None => {
                    let query = format!(
                        "SELECT {SELECT_BLOB_COLS} FROM run_blobs \
                         WHERE tenant_id = $1 AND instance_id IS NULL AND idempotency_key = $2 \
                           AND state <> 'deleted' \
                         ORDER BY created_at DESC LIMIT 1 \
                         FOR UPDATE"
                    );
                    sqlx::query_as::<_, BlobRow>(&query)
                        .bind(&req.tenant_id)
                        .bind(idem_key)
                        .fetch_optional(&mut *tx)
                        .await
                        .db()?
                }
            };
            if let Some(existing_row) = existing_row {
                let existing = existing_row.into_record()?;
                if existing.state.is_readable() {
                    tx.commit().await.db()?;
                    return Ok(BlobReserveOutcome::ExistingReady(existing));
                }
                if existing.state == BlobState::Uploading {
                    sqlx::query(
                        "UPDATE run_blobs SET state = 'deleted', updated_at = NOW() \
                         WHERE tenant_id = $1 AND blob_id = $2",
                    )
                    .bind(&req.tenant_id)
                    .bind(&existing.blob_id)
                    .execute(&mut *tx)
                    .await
                    .db()?;
                    active_bytes = active_bytes.saturating_sub(existing.size_bytes);
                    active_count = active_count.saturating_sub(1);
                }
            }
        }

        // Check per-run limits.
        if let Some(ref inst_id) = req.instance_id {
            let (run_bytes, run_count): (i64, i64) = sqlx::query_as(
                "SELECT COALESCE(SUM(size_bytes), 0)::BIGINT, COUNT(*)::BIGINT \
                 FROM run_blobs \
                 WHERE tenant_id = $1 AND instance_id = $2 \
                   AND state IN ('uploading', 'ready', 'pinned')",
            )
            .bind(&req.tenant_id)
            .bind(inst_id)
            .fetch_one(&mut *tx)
            .await
            .db()?;
            let run_bytes_u = u64::try_from(run_bytes).unwrap_or(0);
            let run_count_u = u64::try_from(run_count).unwrap_or(0);
            if run_count_u >= quota.max_run_blobs {
                return Err(CoreError::ValidationError {
                    field: "instance_id".into(),
                    message: format!(
                        "BLOB_QUOTA_EXCEEDED: run blob count {} reached max_run_blobs ({})",
                        run_count_u, quota.max_run_blobs
                    ),
                });
            }
            if run_bytes_u.saturating_add(req.reserved_bytes) > quota.max_run_bytes {
                return Err(CoreError::ValidationError {
                    field: "size_bytes".into(),
                    message: format!(
                        "BLOB_QUOTA_EXCEEDED: run bytes would exceed max_run_bytes ({})",
                        quota.max_run_bytes
                    ),
                });
            }
        }

        // Enforce per-tenant active quota.
        let next_bytes = active_bytes.saturating_add(req.reserved_bytes);
        if next_bytes > quota.tenant_quota_bytes {
            return Err(CoreError::ValidationError {
                field: "size_bytes".into(),
                message: format!(
                    "BLOB_QUOTA_EXCEEDED: tenant active bytes {} + {} exceeds quota {}",
                    active_bytes, req.reserved_bytes, quota.tenant_quota_bytes
                ),
            });
        }
        let next_count = active_count.saturating_add(1);

        sqlx::query(
            "UPDATE tenant_blob_usage \
             SET active_bytes = $2, active_count = $3, updated_at = NOW() \
             WHERE tenant_id = $1",
        )
        .bind(&req.tenant_id)
        .bind(i64::try_from(next_bytes).unwrap_or(i64::MAX))
        .bind(i64::try_from(next_count).unwrap_or(i64::MAX))
        .execute(&mut *tx)
        .await
        .db()?;

        let insert_sql = format!(
            "INSERT INTO run_blobs ( \
                 blob_id, tenant_id, instance_id, storage_kind, connection_id, bucket, \
                 object_key, filename, content_type, size_bytes, state, source_kind, \
                 idempotency_key, expires_at \
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'uploading', $11, $12, $13) \
             RETURNING {SELECT_BLOB_COLS}"
        );
        let row = sqlx::query_as::<_, BlobRow>(&insert_sql)
            .bind(&req.blob_id)
            .bind(&req.tenant_id)
            .bind(&req.instance_id)
            .bind(req.storage_kind.as_str())
            .bind(&req.connection_id)
            .bind(&req.bucket)
            .bind(&req.object_key)
            .bind(&req.filename)
            .bind(&req.content_type)
            .bind(reserved_i64)
            .bind(req.source_kind.as_str())
            .bind(&req.idempotency_key)
            .bind(req.expires_at)
            .fetch_one(&mut *tx)
            .await
            .db()?;

        tx.commit().await.db()?;
        Ok(BlobReserveOutcome::Reserved(row.into_record()?))
    }

    async fn commit_blob(
        &self,
        req: &BlobCommitRequest,
        quota: &BlobQuotaConfig,
    ) -> Result<BlobRecord, CoreError> {
        req.validate(quota)?;
        let actual_i64 =
            i64::try_from(req.actual_size_bytes).map_err(|_| CoreError::ValidationError {
                field: "size_bytes".into(),
                message: "actual_size_bytes overflows BIGINT".into(),
            })?;

        let mut tx = self.pool.begin().await.db()?;
        let (active_bytes, _active_count) = ensure_and_lock_usage(&mut tx, &req.tenant_id).await?;

        let select_sql = format!(
            "SELECT {SELECT_BLOB_COLS} FROM run_blobs \
             WHERE tenant_id = $1 AND blob_id = $2 FOR UPDATE"
        );
        let Some(existing_row) = sqlx::query_as::<_, BlobRow>(&select_sql)
            .bind(&req.tenant_id)
            .bind(&req.blob_id)
            .fetch_optional(&mut *tx)
            .await
            .db()?
        else {
            return Err(CoreError::ValidationError {
                field: "blob_id".into(),
                message: format!("BLOB_NOT_FOUND: {}", req.blob_id),
            });
        };
        let existing = existing_row.into_record()?;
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
            let run_bytes: i64 = sqlx::query_scalar(
                "SELECT COALESCE(SUM(size_bytes), 0)::BIGINT FROM run_blobs \
                 WHERE tenant_id = $1 AND instance_id = $2 \
                   AND state IN ('uploading', 'ready', 'pinned')",
            )
            .bind(&req.tenant_id)
            .bind(inst_id)
            .fetch_one(&mut *tx)
            .await
            .db()?;
            let projected = u64::try_from(run_bytes)
                .unwrap_or(0)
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

        let projected_tenant = active_bytes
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

        sqlx::query(
            "UPDATE tenant_blob_usage \
             SET active_bytes = $2, updated_at = NOW() \
             WHERE tenant_id = $1",
        )
        .bind(&req.tenant_id)
        .bind(i64::try_from(projected_tenant).unwrap_or(i64::MAX))
        .execute(&mut *tx)
        .await
        .db()?;

        let update_sql = format!(
            "UPDATE run_blobs \
             SET size_bytes = $3, sha256 = $4, state = 'ready', expires_at = $5, \
                 object_key = COALESCE($6, object_key), updated_at = NOW() \
             WHERE tenant_id = $1 AND blob_id = $2 \
             RETURNING {SELECT_BLOB_COLS}"
        );
        let row = sqlx::query_as::<_, BlobRow>(&update_sql)
            .bind(&req.tenant_id)
            .bind(&req.blob_id)
            .bind(actual_i64)
            .bind(&req.sha256)
            .bind(req.expires_at)
            .bind(&req.object_key)
            .fetch_one(&mut *tx)
            .await
            .db()?;

        tx.commit().await.db()?;
        row.into_record()
    }

    async fn abort_blob(
        &self,
        tenant_id: &str,
        blob_id: &str,
    ) -> Result<Option<BlobRecord>, CoreError> {
        let mut tx = self.pool.begin().await.db()?;
        let (active_bytes, active_count) = ensure_and_lock_usage(&mut tx, tenant_id).await?;

        let update_sql = format!(
            "UPDATE run_blobs \
             SET state = 'deleted', updated_at = NOW() \
             WHERE tenant_id = $1 AND blob_id = $2 AND state = 'uploading' \
             RETURNING {SELECT_BLOB_COLS}"
        );
        let Some(row) = sqlx::query_as::<_, BlobRow>(&update_sql)
            .bind(tenant_id)
            .bind(blob_id)
            .fetch_optional(&mut *tx)
            .await
            .db()?
        else {
            tx.commit().await.db()?;
            return Ok(None);
        };
        let record = row.into_record()?;

        let next_bytes = active_bytes.saturating_sub(record.size_bytes);
        let next_count = active_count.saturating_sub(1);
        sqlx::query(
            "UPDATE tenant_blob_usage \
             SET active_bytes = $2, active_count = $3, updated_at = NOW() \
             WHERE tenant_id = $1",
        )
        .bind(tenant_id)
        .bind(i64::try_from(next_bytes).unwrap_or(0))
        .bind(i64::try_from(next_count).unwrap_or(0))
        .execute(&mut *tx)
        .await
        .db()?;

        tx.commit().await.db()?;
        Ok(Some(record))
    }

    async fn get_blob(
        &self,
        tenant_id: &str,
        blob_id: &str,
    ) -> Result<Option<BlobRecord>, CoreError> {
        let sql = format!(
            "SELECT {SELECT_BLOB_COLS} FROM run_blobs WHERE tenant_id = $1 AND blob_id = $2"
        );
        let row = sqlx::query_as::<_, BlobRow>(&sql)
            .bind(tenant_id)
            .bind(blob_id)
            .fetch_optional(&self.pool)
            .await
            .db()?;
        row.map(BlobRow::into_record).transpose()
    }

    async fn find_ready_by_sha256(
        &self,
        tenant_id: &str,
        sha256: &str,
    ) -> Result<Option<BlobRecord>, CoreError> {
        let sql = format!(
            "SELECT {SELECT_BLOB_COLS} FROM run_blobs \
             WHERE tenant_id = $1 AND sha256 = $2 AND state IN ('ready', 'pinned') \
             ORDER BY created_at DESC LIMIT 1"
        );
        let row = sqlx::query_as::<_, BlobRow>(&sql)
            .bind(tenant_id)
            .bind(sha256)
            .fetch_optional(&self.pool)
            .await
            .db()?;
        row.map(BlobRow::into_record).transpose()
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
        let mut tx = self.pool.begin().await.db()?;

        for blob_id in blob_ids {
            let state: Option<String> = sqlx::query_scalar(
                "SELECT state FROM run_blobs WHERE tenant_id = $1 AND blob_id = $2 FOR UPDATE",
            )
            .bind(tenant_id)
            .bind(blob_id)
            .fetch_optional(&mut *tx)
            .await
            .db()?;

            match state.as_deref() {
                Some("ready") | Some("pinned") => {}
                _ => {
                    return Err(CoreError::ValidationError {
                        field: "blob_id".into(),
                        message: format!("BLOB_EXPIRED: blob {blob_id} is missing or expired"),
                    });
                }
            }

            sqlx::query(
                "UPDATE run_blobs \
                 SET instance_id = COALESCE(instance_id, $3), \
                     expires_at = GREATEST(expires_at, $4), \
                     updated_at = NOW() \
                 WHERE tenant_id = $1 AND blob_id = $2",
            )
            .bind(tenant_id)
            .bind(blob_id)
            .bind(instance_id)
            .bind(expires_at)
            .execute(&mut *tx)
            .await
            .db()?;

            sqlx::query(
                "INSERT INTO run_blob_pins (blob_id, tenant_id, instance_id) \
                 VALUES ($1, $2, $3) ON CONFLICT (blob_id, instance_id) DO NOTHING",
            )
            .bind(blob_id)
            .bind(tenant_id)
            .bind(instance_id)
            .execute(&mut *tx)
            .await
            .db()?;
        }

        tx.commit().await.db()?;
        Ok(())
    }

    async fn unpin_instance_blobs(
        &self,
        tenant_id: &str,
        instance_id: &str,
        post_completion_expires_at: DateTime<Utc>,
    ) -> Result<u64, CoreError> {
        let mut tx = self.pool.begin().await.db()?;

        sqlx::query("DELETE FROM run_blob_pins WHERE tenant_id = $1 AND instance_id = $2")
            .bind(tenant_id)
            .bind(instance_id)
            .execute(&mut *tx)
            .await
            .db()?;

        let updated = sqlx::query(
            "UPDATE run_blobs \
             SET expires_at = GREATEST(expires_at, $3), \
                 state = CASE \
                     WHEN state = 'pinned' AND (pinned_until IS NULL OR pinned_until <= NOW()) \
                     THEN 'ready' ELSE state END, \
                 updated_at = NOW() \
             WHERE tenant_id = $1 AND instance_id = $2 AND state IN ('ready', 'pinned')",
        )
        .bind(tenant_id)
        .bind(instance_id)
        .bind(post_completion_expires_at)
        .execute(&mut *tx)
        .await
        .db()?
        .rows_affected();

        tx.commit().await.db()?;
        Ok(updated)
    }

    async fn expire_instance_blobs_now(
        &self,
        tenant_id: &str,
        instance_id: &str,
        now: DateTime<Utc>,
    ) -> Result<u64, CoreError> {
        let mut tx = self.pool.begin().await.db()?;

        sqlx::query("DELETE FROM run_blob_pins WHERE tenant_id = $1 AND instance_id = $2")
            .bind(tenant_id)
            .bind(instance_id)
            .execute(&mut *tx)
            .await
            .db()?;

        let updated = sqlx::query(
            "UPDATE run_blobs b \
             SET state = 'expired', expires_at = $3, pinned_until = NULL, updated_at = NOW() \
             WHERE b.tenant_id = $1 AND b.instance_id = $2 AND b.state <> 'deleted' \
               AND NOT EXISTS ( \
                   SELECT 1 FROM run_blob_pins p \
                   WHERE p.blob_id = b.blob_id \
               )",
        )
        .bind(tenant_id)
        .bind(instance_id)
        .bind(now)
        .execute(&mut *tx)
        .await
        .db()?
        .rows_affected();

        tx.commit().await.db()?;
        Ok(updated)
    }

    async fn get_tenant_usage(&self, tenant_id: &str) -> Result<TenantBlobUsage, CoreError> {
        let row: Option<(i64, i64, DateTime<Utc>)> = sqlx::query_as(
            "SELECT active_bytes, active_count, updated_at \
             FROM tenant_blob_usage WHERE tenant_id = $1",
        )
        .bind(tenant_id)
        .fetch_optional(&self.pool)
        .await
        .db()?;

        Ok(match row {
            Some((bytes, count, updated_at)) => TenantBlobUsage {
                tenant_id: tenant_id.to_owned(),
                active_bytes: u64::try_from(bytes).unwrap_or(0),
                active_count: u64::try_from(count).unwrap_or(0),
                updated_at,
            },
            None => TenantBlobUsage {
                tenant_id: tenant_id.to_owned(),
                active_bytes: 0,
                active_count: 0,
                updated_at: Utc::now(),
            },
        })
    }

    async fn list_gc_candidates(
        &self,
        tenant_id: &str,
        now: DateTime<Utc>,
        limit: i64,
    ) -> Result<Vec<BlobRecord>, CoreError> {
        // Never select a blob owned by or pinned to any live instance
        // (pending / running / suspended), nor an actively pinned row.
        let sql = format!(
            "SELECT {SELECT_BLOB_COLS} FROM run_blobs b \
             WHERE b.tenant_id = $1 \
               AND b.state <> 'deleted' \
               AND b.expires_at <= $2 \
               AND NOT (b.state = 'pinned' AND (b.pinned_until IS NULL OR b.pinned_until > $2)) \
               AND ( \
                   b.state = 'uploading' \
                   OR ( \
                       (b.instance_id IS NULL OR NOT EXISTS ( \
                           SELECT 1 FROM instances i \
                           WHERE i.instance_id = b.instance_id \
                             AND i.status IN ('pending', 'running', 'suspended') \
                       )) \
                       AND NOT EXISTS ( \
                           SELECT 1 FROM run_blob_pins p \
                           JOIN instances i ON i.instance_id = p.instance_id \
                           WHERE p.blob_id = b.blob_id \
                             AND i.status IN ('pending', 'running', 'suspended') \
                       ) \
                   ) \
               ) \
             ORDER BY b.expires_at ASC \
             LIMIT $3"
        );
        let rows = sqlx::query_as::<_, BlobRow>(&sql)
            .bind(tenant_id)
            .bind(now)
            .bind(limit)
            .fetch_all(&self.pool)
            .await
            .db()?;
        rows.into_iter().map(BlobRow::into_record).collect()
    }

    async fn has_other_active_object_ref(
        &self,
        tenant_id: &str,
        record: &BlobRecord,
    ) -> Result<bool, CoreError> {
        let found: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM run_blobs \
             WHERE tenant_id = $1 \
               AND blob_id <> $2 \
               AND state IN ('uploading', 'ready', 'pinned') \
               AND storage_kind = $3 \
               AND COALESCE(connection_id, '') = COALESCE($4, '') \
               AND COALESCE(bucket, '') = COALESCE($5, '') \
               AND object_key = $6 \
             LIMIT 1",
        )
        .bind(tenant_id)
        .bind(&record.blob_id)
        .bind(record.storage_kind.as_str())
        .bind(&record.connection_id)
        .bind(&record.bucket)
        .bind(&record.object_key)
        .fetch_optional(&self.pool)
        .await
        .db()?;
        Ok(found.is_some())
    }

    async fn mark_blob_deleted(&self, tenant_id: &str, blob_id: &str) -> Result<bool, CoreError> {
        let mut tx = self.pool.begin().await.db()?;
        let (active_bytes, active_count) = ensure_and_lock_usage(&mut tx, tenant_id).await?;

        let prev: Option<(String, i64)> = sqlx::query_as(
            "UPDATE run_blobs \
             SET state = 'deleted', updated_at = NOW() \
             WHERE tenant_id = $1 AND blob_id = $2 AND state <> 'deleted' \
             RETURNING state, size_bytes",
        )
        .bind(tenant_id)
        .bind(blob_id)
        .fetch_optional(&mut *tx)
        .await
        .db()?;

        let Some((_new_state, size_bytes)) = prev else {
            tx.commit().await.db()?;
            return Ok(false);
        };

        sqlx::query("DELETE FROM run_blob_pins WHERE tenant_id = $1 AND blob_id = $2")
            .bind(tenant_id)
            .bind(blob_id)
            .execute(&mut *tx)
            .await
            .db()?;

        let bytes = u64::try_from(size_bytes).unwrap_or(0);
        let next_bytes = active_bytes.saturating_sub(bytes);
        let next_count = active_count.saturating_sub(1);
        sqlx::query(
            "UPDATE tenant_blob_usage \
             SET active_bytes = $2, active_count = $3, updated_at = NOW() \
             WHERE tenant_id = $1",
        )
        .bind(tenant_id)
        .bind(i64::try_from(next_bytes).unwrap_or(0))
        .bind(i64::try_from(next_count).unwrap_or(0))
        .execute(&mut *tx)
        .await
        .db()?;

        tx.commit().await.db()?;
        Ok(true)
    }

    async fn list_blob_tenants(&self, limit: i64) -> Result<Vec<String>, CoreError> {
        let tenants: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT tenant_id FROM run_blobs \
             WHERE state <> 'deleted' \
             ORDER BY tenant_id ASC \
             LIMIT $1",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .db()?;
        Ok(tenants)
    }
}

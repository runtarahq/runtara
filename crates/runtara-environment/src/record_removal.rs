// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Removing a workflow's records (`docs/workflow-records.md`, "Removing
//! records").
//!
//! A removal starts the label's next generation (`run_label_generations`).
//! It neither waits for nor is refused by the label's runs: those that were
//! started before it, running or waiting, go on to their end untouched, in
//! the generation they started in, whose record nobody else reads any more.
//! A run started after it begins a new record, with nothing carried. The
//! cleanup worker deletes a removed generation's `run_keys` row once its last
//! run has ended and, with `purge`, the removed generations' runs as they end.

use serde::{Deserialize, Serialize};

use crate::instance_repository::InstanceRepository;

/// Most labels one removal names.
pub const MAX_LABELS: usize = 1_000;

/// One record removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemovedRecord {
    /// The run label, as normalized.
    pub label: String,
    /// The label's generation now; runs started from here on begin a new
    /// record.
    pub generation: i32,
    /// Runs of the removed record still pending, running, suspended or
    /// waiting for the label. They run to their end.
    pub draining: i64,
}

/// What a removal did, a record a label.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveRecordsResult {
    /// Each label removed, in the order named, once each.
    pub removed: Vec<RemovedRecord>,
}

impl InstanceRepository {
    /// Remove the records `labels` of `workflow`. Each label is removed in a
    /// transaction of its own, under its label's lock, so a removal of many
    /// labels never holds one label while it waits for another. Removing a
    /// label that has no record, or none yet, still starts its next
    /// generation: whatever started before the removal stays out of what
    /// starts after it.
    pub async fn remove_records(
        &self,
        tenant: &str,
        workflow: &str,
        labels: &[String],
        purge: bool,
    ) -> crate::error::Result<RemoveRecordsResult> {
        if workflow.is_empty() || workflow.contains(':') {
            return Err(crate::error::Error::InvalidRequest(
                "a removal names one workflow".into(),
            ));
        }
        if labels.is_empty() {
            return Err(crate::error::Error::InvalidRequest(
                "a removal names at least one label".into(),
            ));
        }
        if labels.len() > MAX_LABELS {
            return Err(crate::error::Error::InvalidRequest(format!(
                "a removal names at most {MAX_LABELS} labels"
            )));
        }
        let mut normalized = Vec::with_capacity(labels.len());
        for label in labels {
            let label = runtara_dsl::run_label::normalize_run_label(Some(label))
                .map_err(crate::error::Error::InvalidRequest)?
                .ok_or_else(|| {
                    crate::error::Error::InvalidRequest("a label to remove is empty".into())
                })?;
            if !normalized.contains(&label) {
                normalized.push(label);
            }
        }

        let mut removed = Vec::with_capacity(normalized.len());
        for label in normalized {
            let mut tx = self.pool().begin().await?;
            let generation: i32 =
                sqlx::query_scalar("SELECT runtara_remove_run_label($1, $2, $3, $4)")
                    .bind(tenant)
                    .bind(workflow)
                    .bind(&label)
                    .bind(purge)
                    .fetch_one(&mut *tx)
                    .await?;
            let draining: i64 = sqlx::query_scalar(
                r#"
                SELECT count(*)
                  FROM instances i
                  JOIN instance_images ii ON ii.instance_id = i.instance_id
                  JOIN images img ON img.image_id = ii.image_id
                 WHERE i.tenant_id = $1 AND i.run_label = $3
                   AND split_part(img.name, ':', 1) = $2
                   AND ii.label_generation < $4
                   AND i.status IN ('pending', 'running', 'suspended')
                "#,
            )
            .bind(tenant)
            .bind(workflow)
            .bind(&label)
            .bind(generation)
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            tracing::info!(
                tenant = %tenant,
                workflow = %workflow,
                generation,
                draining,
                purge,
                "workflow record removed"
            );
            removed.push(RemovedRecord {
                label,
                generation,
                draining,
            });
        }
        Ok(RemoveRecordsResult { removed })
    }
}

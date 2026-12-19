// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The instance columns Environment owns, and the only place it writes them.
//!
//! `instances` is runtara-core's table and core's [`Persistence`] is the way to
//! change what core reasons about: status, termination, sleep. A handful of
//! columns on that row are Environment's alone, though — what a process did
//! (peak memory, CPU time, captured stderr) and whether a restart may relaunch
//! it (the crash-loop counters). Core never reads any of them.
//!
//! [`Persistence`]: runtara_core::persistence::Persistence
//!
//! Those writes used to be scattered across `metrics`, `recovery_marks` and
//! `runtime`, each reaching for the pool directly, which is how
//! `EnvironmentHandlerState` came to promise that "all instance write
//! operations are delegated to this shared persistence layer" while five
//! modules wrote the table behind it. Collecting them here does not make the
//! promise true — these writes are deliberately not core's — but it makes the
//! exception one module wide instead of five, and reviewable.
//!
//! Not here on purpose: the instance insert inside
//! [`crate::launch_queue::LaunchRepository::claim_initial`]. It shares a
//! transaction with the launch row so a database error between the two cannot
//! leave a pending instance that no generation owns, and splitting it across
//! repositories would cost exactly that atomicity.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use runtara_core::domain::InstanceStatus;
use runtara_core::persistence::InstanceCompletionMetrics;
use sqlx::PgPool;

use crate::error::{Error, Result};

/// Everything the server reports about one instance.
///
/// Was `handlers::InstanceStatusResponse`, which carried a `found` flag and a
/// `not_found()` constructor filling every other field with `None` — a shape
/// the HTTP layer needed so absence could be a 200. In-process the answer to
/// "is there such an instance" is `Option`, and the one caller was already
/// turning `found: false` back into an error.
#[derive(Debug)]
pub struct InstanceDetail {
    /// Optional immutable label supplied when the execution starts.
    pub run_label: Option<String>,
    /// The run that started this one through `control:start`.
    pub parent_instance_id: Option<String>,
    /// Instance id.
    pub instance_id: String,
    /// Lifecycle status.
    pub status: InstanceStatus,
    /// Owning tenant.
    pub tenant_id: String,
    /// Image the instance was launched from.
    pub image_id: Option<String>,
    /// Image name, resolved at read time.
    pub image_name: Option<String>,
    /// Most recent checkpoint.
    pub checkpoint_id: Option<String>,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// First-run start time.
    pub started_at: Option<DateTime<Utc>>,
    /// Terminal time.
    pub finished_at: Option<DateTime<Utc>>,
    /// Output bytes exactly as the guest wrote them.
    pub output: Option<Vec<u8>>,
    /// Input bytes exactly as they were stored.
    pub input: Option<Vec<u8>>,
    /// Failure message, when the instance failed.
    pub error: Option<String>,
    /// Captured guest stderr.
    pub stderr: Option<String>,
    /// Attempts used so far.
    pub retry_count: u32,
    /// Attempt ceiling.
    pub max_retries: u32,
    /// Peak guest linear memory.
    pub memory_peak_bytes: Option<u64>,
    /// CPU time consumed.
    pub cpu_usage_usec: Option<u64>,
    /// Why the instance stopped.
    pub termination_reason: Option<String>,
    /// Pending wake of a suspended instance.
    pub wake_reason: Option<String>,
    /// Guest exit code.
    pub exit_code: Option<i32>,
    /// When the most recent manual retry-from-step was requested.
    pub retried_at: Option<DateTime<Utc>>,
    /// 1-based step number requested on the most recent manual retry-from-step.
    pub retried_from_step: Option<i32>,
}

/// One instance as a list reports it.
#[derive(Debug)]
pub struct InstanceListItem {
    /// Optional immutable label supplied when the execution starts.
    pub run_label: Option<String>,
    /// The run that started this one through `control:start`.
    pub parent_instance_id: Option<String>,
    /// Instance id.
    pub instance_id: String,
    /// Owning tenant.
    pub tenant_id: String,
    /// Image the instance was launched from.
    pub image_id: Option<String>,
    /// Human-readable name of the image the instance was launched from.
    pub image_name: Option<String>,
    /// Lifecycle status.
    pub status: InstanceStatus,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// First-run start time.
    pub started_at: Option<DateTime<Utc>>,
    /// Terminal time.
    pub finished_at: Option<DateTime<Utc>>,
    /// Whether a failure message is recorded.
    pub has_error: bool,
    /// Why the instance stopped or parked.
    pub termination_reason: Option<String>,
    /// Pending wake of a suspended instance.
    pub wake_reason: Option<String>,
    /// When the most recent manual retry-from-step was requested.
    pub retried_at: Option<DateTime<Utc>>,
    /// 1-based step number requested on the most recent manual retry-from-step.
    pub retried_from_step: Option<i32>,
}

/// What an instance was launched from, as `instance_images` recorded it.
///
/// The three reads this replaces — image id, image id plus env, timeout —
/// were separate queries against a table whose primary key is `instance_id`,
/// so they could only ever return parts of one row. Callers that wanted two of
/// the three issued two queries for it.
#[derive(Debug, Clone)]
pub struct InstanceImageBinding {
    /// Image the instance is bound to.
    pub image_id: String,
    /// Custom environment variables recorded at launch.
    pub env: HashMap<String, String>,
    /// Effective execution timeout recorded at first launch; `None` for rows
    /// written before the column existed.
    pub timeout_seconds: Option<i64>,
    /// When the run must have finished by (its workflow's `:max-lifetime`); `None` without one.
    pub lifetime_deadline: Option<chrono::DateTime<chrono::Utc>>,
}

/// Options for listing instances.
#[derive(Debug, Clone, Default)]
pub struct ListInstancesOptions {
    /// Case-insensitive literal substring search across run metadata.
    pub search: Option<String>,
    /// Exact normalized execution label filter.
    pub run_label: Option<String>,
    /// Only the children of this run (`control:start`).
    pub parent_instance_id: Option<String>,
    /// Only the runs a space's workflows handed to another space.
    pub handoff: Option<crate::handoff::HandoffFilter>,
    /// Workflow IDs whose names match search, resolved in the server database.
    pub search_workflow_ids: Vec<String>,
    /// Filter by tenant ID.
    pub tenant_id: Option<String>,
    /// Filter by status — a row matches if it holds any one of these. `None`
    /// (or an empty list) leaves the status unfiltered.
    pub statuses: Option<Vec<String>>,
    /// Filter by 7-way runtime display status (`running`, `paused`, `suspended`,
    /// `failed`, `completed`, `cancelled`, `retrying`).
    pub display_statuses: Option<Vec<String>>,
    /// Filter to runs whose image workflow ID (`split_part(img.name, ':', 1)`)
    /// is in this set. `Some(vec![])` matches zero instances.
    pub workflow_ids: Option<Vec<String>>,
    /// Filter to one exact instance ID.
    pub exact_instance_id: Option<String>,
    /// Filter by image ID (exact match).
    pub image_id: Option<String>,
    /// Filter by image name prefix (e.g., `"workflow_id:"` matches every
    /// version and artifact of that workflow).
    pub image_name_prefix: Option<String>,
    /// Filter by created_at >= value.
    pub created_after: Option<DateTime<Utc>>,
    /// Filter by created_at < value.
    pub created_before: Option<DateTime<Utc>>,
    /// Filter by finished_at >= value.
    pub finished_after: Option<DateTime<Utc>>,
    /// Filter by finished_at < value.
    pub finished_before: Option<DateTime<Utc>>,
    /// Filter by published state, normalised
    /// ([`crate::state_filter::normalize_state_filters`]); AND-combined.
    pub state_filters: Vec<crate::state_filter::StateFilter>,
    /// Optional published-state sort.
    pub state_sort: Option<crate::operations::StateSort>,
    /// Order by field and direction.
    pub order_by: Option<String>,
    /// Maximum results to return.
    pub limit: i64,
    /// Pagination offset.
    pub offset: i64,
}

/// A page of instances plus the unpaged total.
#[derive(Debug)]
pub struct InstancePage {
    /// The page.
    pub instances: Vec<InstanceListItem>,
    /// Total matching the filter, ignoring limit/offset.
    pub total_count: i64,
}

/// Reads and writes the instance columns Environment owns.
#[derive(Debug, Clone)]
pub struct InstanceRepository {
    pool: PgPool,
}

impl InstanceRepository {
    /// Bind the repository to a pool.
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub(crate) fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// What the instance was launched from, or `None` if it has no binding.
    ///
    /// One row, one query: `instance_images.instance_id` is that table's
    /// primary key, so there is nothing to page and no join that could change
    /// the cardinality.
    pub async fn image_binding(&self, instance_id: &str) -> Result<Option<InstanceImageBinding>> {
        #[allow(clippy::type_complexity)]
        let row: Option<(
            String,
            Option<serde_json::Value>,
            Option<i64>,
            Option<chrono::DateTime<chrono::Utc>>,
        )> = sqlx::query_as(
            "SELECT image_id, env, timeout_seconds, lifetime_deadline FROM instance_images WHERE instance_id = $1",
        )
        .bind(instance_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| Error::Other(format!("image_binding: {e}")))?;

        Ok(row.map(
            |(image_id, env, timeout_seconds, lifetime_deadline)| InstanceImageBinding {
                image_id,
                env: env
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default(),
                timeout_seconds,
                lifetime_deadline,
            },
        ))
    }

    /// The immutable permission set stored on `instance_id`, if one was set
    /// at start (`None` = unrestricted tenant authority). Fails closed if the
    /// stored JSON cannot be parsed.
    pub async fn get_permissions(
        &self,
        instance_id: &str,
    ) -> Result<Option<runtara_dsl::run_permissions::RunPermissions>> {
        let raw: Option<Option<serde_json::Value>> =
            sqlx::query_scalar("SELECT permissions FROM instances WHERE instance_id = $1")
                .bind(instance_id)
                .fetch_optional(&self.pool)
                .await?;
        let Some(Some(value)) = raw else {
            return Ok(None);
        };
        let permissions: runtara_dsl::run_permissions::RunPermissions =
            serde_json::from_value(value).map_err(|error| {
                Error::Other(format!(
                    "instance {instance_id} has invalid persisted permissions: {error}"
                ))
            })?;
        Ok(Some(permissions))
    }

    /// Live tenant-owned instances of an exact workflow-name prefix that hold an
    /// open managed input. Terminal and input-free runs are excluded up front so
    /// discovery cost tracks open waits, not the workflow's whole history.
    /// Managed input discovery still applies the authoritative filter after this.
    pub async fn input_candidate_ids_for_image_name_prefix(
        &self,
        tenant: &str,
        prefix: &str,
    ) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT i.instance_id FROM instances i JOIN instance_images ii USING(instance_id) JOIN images img USING(image_id) WHERE i.tenant_id=$1 AND img.name LIKE $2 AND i.status NOT IN ('completed','failed','cancelled') AND EXISTS (SELECT 1 FROM instance_input_requests r WHERE r.instance_id=i.instance_id AND r.state='open') ORDER BY i.instance_id COLLATE \"C\"",
        ).bind(tenant).bind(format!("{}%", crate::db::escape_like_literal(prefix)))
            .fetch_all(&self.pool).await?)
    }

    /// Live children of `parent` in `tenant` that hold an open managed input,
    /// for `list-pending-signals` over the caller's children. Like
    /// [`Self::input_candidate_ids_for_image_name_prefix`], managed input
    /// discovery still applies the authoritative filter after this.
    pub async fn input_candidate_ids_for_parent(
        &self,
        tenant: &str,
        parent: &str,
    ) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT i.instance_id FROM instances i WHERE i.tenant_id=$1 AND i.parent_instance_id=$2 AND i.status NOT IN ('completed','failed','cancelled') AND EXISTS (SELECT 1 FROM instance_input_requests r WHERE r.instance_id=i.instance_id AND r.state='open') ORDER BY i.instance_id COLLATE \"C\"",
        )
        .bind(tenant)
        .bind(parent)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Everything the server reports about one instance. `None` if there is no
    /// such row.
    pub async fn detail(&self, instance_id: &str) -> Result<Option<InstanceDetail>> {
        let Some(inst) = crate::db::get_instance_full(&self.pool, instance_id).await? else {
            return Ok(None);
        };

        Ok(Some(InstanceDetail {
            status: runtara_store_postgres::encoding::status_from_str(&inst.status)?,
            instance_id: inst.instance_id,
            run_label: inst.run_label,
            parent_instance_id: inst.parent_instance_id,
            tenant_id: inst.tenant_id,
            image_id: inst.image_id,
            image_name: inst.image_name,
            checkpoint_id: inst.checkpoint_id,
            created_at: inst.created_at,
            started_at: inst.started_at,
            finished_at: inst.finished_at,
            output: inst.output,
            input: inst.input,
            error: inst.error,
            stderr: inst.stderr,
            retry_count: inst.attempt as u32,
            max_retries: inst.max_attempts as u32,
            memory_peak_bytes: inst.memory_peak_bytes.map(|v| v as u64),
            cpu_usage_usec: inst.cpu_usage_usec.map(|v| v as u64),
            termination_reason: inst.termination_reason,
            wake_reason: inst.wake_reason,
            exit_code: inst.exit_code,
            retried_at: inst.retried_at,
            retried_from_step: inst.retried_from_step,
        }))
    }

    /// List instances matching `options`.
    ///
    /// Count failures propagate: a successful page must have truthful totals.
    pub async fn list(&self, options: &ListInstancesOptions) -> Result<InstancePage> {
        let instances = crate::db::list_instances(&self.pool, options).await?;
        let total_count = crate::db::count_instances(&self.pool, options).await?;

        Ok(InstancePage {
            instances: instances
                .into_iter()
                .map(|inst| {
                    Ok(InstanceListItem {
                        status: runtara_store_postgres::encoding::status_from_str(&inst.status)?,
                        instance_id: inst.instance_id,
                        run_label: inst.run_label,
                        parent_instance_id: inst.parent_instance_id,
                        tenant_id: inst.tenant_id,
                        image_id: inst.image_id,
                        image_name: inst.image_name,
                        created_at: inst.created_at,
                        started_at: inst.started_at,
                        finished_at: inst.finished_at,
                        has_error: inst.error.is_some(),
                        termination_reason: inst.termination_reason,
                        wake_reason: inst.wake_reason,
                        retried_at: inst.retried_at,
                        retried_from_step: inst.retried_from_step,
                    })
                })
                .collect::<Result<Vec<_>>>()?,
            total_count,
        })
    }

    /// Latest open managed input request ID per instance ID for a tenant.
    pub async fn open_decision_ids_for_instances(
        &self,
        tenant_id: &str,
        instance_ids: &[String],
    ) -> Result<HashMap<String, String>> {
        if instance_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT DISTINCT ON (r.instance_id) r.instance_id, r.request_id \
             FROM instance_input_requests r \
             JOIN instances i ON i.instance_id = r.instance_id \
             WHERE r.tenant_id = $1 \
               AND r.instance_id = ANY($2) \
               AND r.state = 'open' \
               AND (r.deadline IS NULL OR r.deadline > NOW() OR r.on_timeout = 'remind') \
               AND i.status NOT IN ('completed', 'failed', 'cancelled') \
             ORDER BY r.instance_id, r.created_at DESC",
        )
        .bind(tenant_id)
        .bind(instance_ids)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// Count a tenant's instances in the given statuses.
    ///
    /// The admission gate needs a number, not rows. Routing it through the list
    /// ran the paginated query too and then discarded its rows, and that query
    /// was by far the more expensive of the two.
    pub async fn count_by_status(
        &self,
        tenant_id: Option<&str>,
        statuses: &[String],
        ceiling: i64,
    ) -> Result<i64> {
        Ok(crate::db::count_instances_by_status(&self.pool, tenant_id, statuses, ceiling).await?)
    }

    /// Record what the process used, and read back the status the guest
    /// reported, in one statement.
    ///
    /// The container monitor needs both and they are the same row, so
    /// `RETURNING` makes it one round trip. Called even when there is nothing
    /// to write, because the caller's crash check always needs a status to look
    /// at. `None` means no such instance.
    ///
    /// First writer wins: the columns are only filled while still null, so a
    /// re-reported exit cannot overwrite the original observation.
    pub async fn record_resources_returning_status(
        &self,
        instance_id: &str,
        memory_peak_bytes: Option<u64>,
        cpu_usage_usec: Option<u64>,
    ) -> Result<Option<(InstanceStatus, Option<String>)>> {
        let row: Option<(String, Option<String>)> = sqlx::query_as(
            "UPDATE instances \
             SET memory_peak_bytes = COALESCE(memory_peak_bytes, $2), \
                 cpu_usage_usec = COALESCE(cpu_usage_usec, $3) \
             WHERE instance_id = $1 \
             RETURNING status::TEXT, termination_reason::TEXT",
        )
        .bind(instance_id)
        .bind(memory_peak_bytes.map(|v| v as i64))
        .bind(cpu_usage_usec.map(|v| v as i64))
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| Error::Other(format!("record_resources_returning_status: {e}")))?;

        row.map(|(status, reason)| {
            Ok((
                runtara_store_postgres::encoding::status_from_str(&status)?,
                reason,
            ))
        })
        .transpose()
    }

    /// Store raw stderr captured from the runner, for debugging.
    ///
    /// First writer wins, so a later re-report cannot clobber the output that
    /// actually explained the failure.
    pub async fn record_stderr(&self, instance_id: &str, stderr: &str) -> Result<()> {
        sqlx::query("UPDATE instances SET stderr = COALESCE(stderr, $2) WHERE instance_id = $1")
            .bind(instance_id)
            .bind(stderr)
            .execute(&self.pool)
            .await
            .map_err(|e| Error::Other(format!("record_stderr: {e}")))?;
        Ok(())
    }

    /// Everything the OTLP sink reports about a finished run.
    ///
    /// Reads rather than writes, but reads the same Environment-owned columns,
    /// so it lives with them: the resource figures are only meaningful next to
    /// the status and timestamps they belong to.
    pub async fn completion_metrics(
        &self,
        instance_id: &str,
    ) -> Result<Option<InstanceCompletionMetrics>> {
        let row: Option<MetricRow> = sqlx::query_as(
            "SELECT tenant_id, status::text AS status, \
                    termination_reason::text AS termination_reason, \
                    started_at, finished_at, memory_peak_bytes, cpu_usage_usec \
             FROM instances WHERE instance_id = $1",
        )
        .bind(instance_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| Error::Other(format!("completion_metrics: {e}")))?;

        row.map(|row| {
            Ok(InstanceCompletionMetrics {
                tenant_id: row.tenant_id,
                status: runtara_store_postgres::encoding::status_from_str(&row.status)?,
                termination_reason: row.termination_reason,
                started_at: row.started_at,
                finished_at: row.finished_at,
                memory_peak_bytes: row.memory_peak_bytes.and_then(|v| u64::try_from(v).ok()),
                cpu_usage_usec: row.cpu_usage_usec.and_then(|v| u64::try_from(v).ok()),
            })
        })
        .transpose()
    }

    /// Suspend an instance and schedule an immediate wake so it is relaunched.
    ///
    /// Sets `status='suspended'`, `wake_reason='recovery'` (a wake launch is
    /// refused without one), the cause's `termination_reason`
    /// and `sleep_until=NOW()` so the wake scheduler picks it up, and stores the
    /// crash-loop counters in the same atomic UPDATE. The instance is then
    /// replayed from the start against the checkpoint cache, so completed
    /// durable steps are served from cache rather than re-run.
    /// Returns false if it is no longer running when the write executes. A
    /// stale recovery scan must not resurrect a cancelled/completed instance
    /// or replace a suspension's existing wake deadline.
    ///
    /// Restart policy is Environment's: the counters exist so
    /// [`crate::recovery`] can tell an instance that is making progress from
    /// one that is stuck, and core reads neither. `marker` is the instance's
    /// checkpoint progress (`Persistence::checkpoint_progress`) observed at
    /// recovery time, stored as `id:<n>`; comparing it to the current value
    /// on the next recovery is what distinguishes "made progress" from
    /// "stuck".
    pub async fn mark_for_recovery(
        &self,
        instance_id: &str,
        attempt: i32,
        marker: Option<&str>,
        cause: crate::recovery::RecoveryCause,
    ) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE instances \
             SET status = 'suspended'::instance_status, \
                 termination_reason = $4::termination_reason, \
                 sleep_until = NOW(), \
                 wake_reason = 'recovery', \
                 recovery_attempts = $2, \
                 recovery_marker = $3 \
             WHERE instance_id = $1 AND status = 'running'::instance_status",
        )
        .bind(instance_id)
        .bind(attempt)
        .bind(marker)
        .bind(cause.termination_reason())
        .execute(&self.pool)
        .await
        .map_err(|e| Error::Other(format!("mark_for_recovery: {e}")))?;

        Ok(result.rows_affected() == 1)
    }
}

#[derive(Debug, sqlx::FromRow)]
struct MetricRow {
    tenant_id: String,
    status: String,
    termination_reason: Option<String>,
    started_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
    memory_peak_bytes: Option<i64>,
    cpu_usage_usec: Option<i64>,
}

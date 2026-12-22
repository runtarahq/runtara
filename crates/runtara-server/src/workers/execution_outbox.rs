//! Durable admission and delivery for asynchronous workflow executions.
//!
//! A source request is accepted only after its idempotency record, source
//! admission reservation, and outbox record commit together.  The relay is
//! deliberately at-least-once: a process may die after `XADD` and before the
//! delivery mark, so consumers continue to deduplicate on `instance_id` while
//! the outbox retries the same request identity.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use futures::stream::StreamExt;
use runtara_store_postgres::tenant_scope::scoped;
use serde_json::Value;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use thiserror::Error;
use tokio::sync::Notify;
use tokio::time::MissedTickBehavior;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use crate::api::dto::trigger_event::TriggerEvent;
use crate::api::repositories::trigger_stream::TriggerStreamPublisher;
use crate::runtime_client::{InstanceStatus, RuntimeClient};
use crate::shutdown::ShutdownSignal;

const DEFAULT_OUTBOX_DEADLINE: Duration = Duration::from_secs(5 * 60);
const DEFAULT_OUTBOX_LEASE: Duration = Duration::from_secs(30);
const DEFAULT_OUTBOX_RETRY_DELAY: Duration = Duration::from_secs(1);
/// The relay's backstop poll. New requests wake the relay in-process as they
/// commit; the poll only finds what no wake announced: rows committed by
/// another process, retries after a failed publish, and leases or deadlines
/// that expired.
const DEFAULT_OUTBOX_POLL_INTERVAL: Duration = Duration::from_millis(250);
const DEFAULT_OUTBOX_BATCH_SIZE: usize = 50;
const DEFAULT_ADMISSION_RECONCILE_INTERVAL: Duration = Duration::from_secs(5);
const DEFAULT_ADMISSION_RECONCILE_BATCH_SIZE: usize = 64;

/// Policy shared by the durable writer and relay.
///
/// The deadline is intentionally absolute. Retrying a failed Valkey publish
/// does not extend it, which prevents a prolonged Valkey outage from turning
/// old intake into a later surprise launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionOutboxPolicy {
    pub request_deadline: Duration,
    pub lease_duration: Duration,
    pub retry_delay: Duration,
    /// How often the relay looks for claimable rows when nothing woke it
    /// (`EXECUTION_OUTBOX_POLL_MS`). Requests enqueued in the relay's own
    /// process do not wait for it.
    pub poll_interval: Duration,
    pub batch_size: usize,
}

/// Bounded recovery policy for source reservations whose lifecycle callback
/// was interrupted.  This never scans Environment's instance table: it reads
/// only the small set of locally unreleased source reservations and asks the
/// runtime about those exact instance IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionAdmissionReconcilerConfig {
    pub interval: Duration,
    pub batch_size: usize,
}

impl Default for ExecutionAdmissionReconcilerConfig {
    fn default() -> Self {
        Self {
            interval: duration_from_env(
                "EXECUTION_ADMISSION_RECONCILE_INTERVAL_SECS",
                DEFAULT_ADMISSION_RECONCILE_INTERVAL,
                Duration::from_secs(1),
                Duration::from_secs(5 * 60),
                1_000,
            ),
            batch_size: usize_from_env(
                "EXECUTION_ADMISSION_RECONCILE_BATCH_SIZE",
                DEFAULT_ADMISSION_RECONCILE_BATCH_SIZE,
                1,
                500,
            ),
        }
    }
}

impl Default for ExecutionOutboxPolicy {
    fn default() -> Self {
        Self {
            request_deadline: duration_from_env(
                "EXECUTION_OUTBOX_DEADLINE_SECS",
                DEFAULT_OUTBOX_DEADLINE,
                Duration::from_secs(1),
                Duration::from_secs(24 * 60 * 60),
                1_000,
            ),
            lease_duration: duration_from_env(
                "EXECUTION_OUTBOX_LEASE_SECS",
                DEFAULT_OUTBOX_LEASE,
                Duration::from_secs(1),
                Duration::from_secs(5 * 60),
                1_000,
            ),
            retry_delay: duration_from_env(
                "EXECUTION_OUTBOX_RETRY_MS",
                DEFAULT_OUTBOX_RETRY_DELAY,
                Duration::from_millis(50),
                Duration::from_secs(60),
                1,
            ),
            poll_interval: duration_from_env(
                "EXECUTION_OUTBOX_POLL_MS",
                DEFAULT_OUTBOX_POLL_INTERVAL,
                Duration::from_millis(25),
                Duration::from_secs(10),
                1,
            ),
            batch_size: usize_from_env(
                "EXECUTION_OUTBOX_BATCH_SIZE",
                DEFAULT_OUTBOX_BATCH_SIZE,
                1,
                500,
            ),
        }
    }
}

fn duration_from_env(
    name: &str,
    default: Duration,
    min: Duration,
    max: Duration,
    multiplier: u64,
) -> Duration {
    std::env::var(name)
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .and_then(|value| value.checked_mul(multiplier))
        .map(Duration::from_millis)
        .filter(|value| *value >= min && *value <= max)
        .unwrap_or(default)
}

fn usize_from_env(name: &str, default: usize, min: usize, max: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|raw| raw.parse::<usize>().ok())
        .filter(|value| *value >= min && *value <= max)
        .unwrap_or(default)
}

/// Stable key namespace for sources that have a naturally replayable event
/// identity (cron ticks, caller-provided idempotency keys, etc.).
pub fn source_idempotency_key(source: &str, identity: &str) -> String {
    format!("{source}:{identity}")
}

/// A result returned by the durable source transaction.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EnqueuedExecution {
    pub request_id: Uuid,
    pub instance_id: String,
    /// `true` when the request was already committed by an earlier delivery of
    /// the same source identity. No additional admission was consumed.
    pub duplicate: bool,
}

/// Result of atomically taking a stream-delivered source request into the
/// Environment-launch handoff.
///
/// The short lease protects the deadline fence from a trigger worker crash.
/// It is independent of Environment's longer-lived durable launch ownership:
/// once Environment accepts the launch, [`ExecutionOutbox::mark_launch_accepted`]
/// makes that ownership durable in the server-side source record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DurableLaunchClaim {
    /// This worker owns the bounded handoff and may call Environment.
    Claimed,
    /// Environment already accepted this request on an earlier delivery.
    AlreadyAccepted,
    /// Another relay/worker has an active handoff lease. Leave the Valkey
    /// entry pending; a lease expiry is recoverable.
    InProgress,
    /// The source deadline elapsed before an Environment handoff was accepted.
    Expired,
    /// The request is no longer eligible (cancelled, terminalized, or does
    /// not match the tenant/instance carried by the stream message).
    Rejected,
}

/// What became of a relay's attempt to record its own stream delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryMark {
    /// This relay recorded the delivery itself.
    Marked,
    /// A consumer claimed the launch handoff between this relay's XADD and
    /// its delivery commit. The publish still succeeded; the next durable
    /// stage simply got there first.
    AlreadyClaimed,
    /// The source record was expired or cancelled while the relay published,
    /// so this delivery no longer counts for anything.
    Lost,
}

#[derive(Debug, Error)]
pub enum ExecutionOutboxError {
    #[error("execution admission is full (limit {limit})")]
    AdmissionFull { limit: u64 },
    #[error("idempotency key is required and must not exceed 512 bytes")]
    InvalidIdempotencyKey,
    #[error("idempotent start conflicts with the original runLabel")]
    RunLabelConflict,
    #[error("invalid runLabel: {0}")]
    InvalidRunLabel(String),
    #[error("trigger event tenant does not match the enqueue tenant")]
    TenantMismatch,
    /// `control:start`: the parent already gave this run label to another
    /// child.
    #[error("the parent already started a child with this runLabel")]
    ParentRunLabelConflict,
    /// `control:start`: the operation already admitted a child with other
    /// arguments.
    #[error("the operation already started a child with different arguments")]
    StartReplayConflict,
    /// `control:start`: children of control already hold the control share
    /// of the concurrency limit.
    #[error("control-started children hold their whole share ({share}) of the concurrency limit")]
    ControlShareFull { share: u64 },
    #[error("failed to serialize trigger event: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("execution outbox database error: {0}")]
    Database(#[from] sqlx::Error),
}

#[derive(Debug, Clone, FromRow)]
struct ExistingRequest {
    request_id: Uuid,
    instance_id: String,
    run_label: Option<String>,
    start_fingerprint: Option<String>,
}

/// The parent-aware part of a `control:start` admission.
#[derive(Debug, Clone, Copy)]
pub struct ChildAdmission<'a> {
    /// The calling run, the child's parent.
    pub parent_instance_id: &'a str,
    /// `cancel` or `leave_running`.
    pub parent_close_policy: &'a str,
    /// The calling step's operation (`op_hash`).
    pub operation: &'a str,
    /// `v1:` fingerprint of the normalized start arguments.
    pub fingerprint: &'a str,
    /// Most reservations control-started children may hold at once
    /// (`max(1, floor(0.8 x limit))`, decision D5).
    pub control_share: u64,
}

/// A child `control:start` admitted, as its source request records it.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct ControlChildRequest {
    pub request_id: Uuid,
    pub instance_id: String,
    pub workflow_id: String,
    pub workflow_version: Option<i32>,
    pub run_label: Option<String>,
    pub parent_instance_id: Option<String>,
    pub parent_close_policy: Option<String>,
    pub start_fingerprint: Option<String>,
    /// `queued`, `delivered`, `launching`, `accepted`, `expired`,
    /// `cancelled` or `terminal`.
    pub state: String,
    pub terminal_reason: Option<String>,
    /// `not_started` or `cancelled` once the request ended without a launch
    /// (published to the runtime by the control-children publisher).
    pub outcome: Option<String>,
    pub outcome_reason: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl ControlChildRequest {
    /// Admitted and still on its way to a launch (or just launched).
    pub fn in_admission(&self) -> bool {
        matches!(
            self.state.as_str(),
            "queued" | "delivered" | "launching" | "accepted"
        )
    }

    /// The never-launched outcome this request of `tenant_id` ended with, if
    /// any.
    pub fn external_outcome(
        &self,
        tenant_id: &str,
    ) -> Option<runtara_core::persistence::ExternalOutcome> {
        let outcome =
            runtara_core::persistence::ExternalOutcomeKind::parse(self.outcome.as_deref()?)?;
        Some(runtara_core::persistence::ExternalOutcome {
            instance_id: self.instance_id.clone(),
            tenant_id: tenant_id.to_owned(),
            parent_instance_id: self.parent_instance_id.clone()?,
            outcome,
            reason: self.outcome_reason.clone().map(truncate_reason),
            admitted_at: self.created_at,
            workflow_id: Some(self.workflow_id.clone()),
            workflow_version: self.workflow_version,
            run_label: self.run_label.clone(),
        })
    }
}

/// Keep a reason within the runtime's outcome cap, on a char boundary.
fn truncate_reason(mut reason: String) -> String {
    let cap = runtara_core::persistence::MAX_EXTERNAL_OUTCOME_REASON_BYTES;
    if reason.len() > cap {
        let mut end = cap;
        while !reason.is_char_boundary(end) {
            end -= 1;
        }
        reason.truncate(end);
    }
    reason
}

const CONTROL_CHILD_COLUMNS: &str = "request_id, instance_id, workflow_id, workflow_version, \
     run_label, parent_instance_id, parent_close_policy, start_fingerprint, state, \
     terminal_reason, outcome, outcome_reason, created_at";

/// SET clause fragment recording a child request's never-launched outcome at
/// a terminal admission transition: `cancelled` when a cancel was requested
/// (with its reason), else `not_started` with the terminal reason bound at
/// `$reason`. A top-level request gets none.
fn child_outcome_set(reason: &str) -> String {
    format!(
        "outcome = CASE WHEN parent_instance_id IS NULL THEN NULL \
                        WHEN cancel_requested_at IS NOT NULL THEN 'cancelled' \
                        ELSE 'not_started' END, \
         outcome_reason = CASE WHEN parent_instance_id IS NULL THEN NULL \
                               WHEN cancel_requested_at IS NOT NULL THEN cancel_reason \
                               ELSE {reason} END"
    )
}

/// A durable execution request, as [`ExecutionOutbox::request_for_instance`]
/// reads it.
#[derive(Debug, Clone, FromRow)]
pub struct InstanceRequest {
    pub state: String,
    pub terminal_reason: Option<String>,
    pub last_error: Option<String>,
    pub workflow_id: String,
    pub workflow_version: Option<i32>,
    pub trigger_event: Value,
    pub run_label: Option<String>,
    pub parent_instance_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

fn escape_like_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn push_label_refused_filters(
    q: &mut sqlx::QueryBuilder<'_, Postgres>,
    workflow_id: Option<&str>,
    workflow_ids: Option<&[String]>,
    run_label: Option<&str>,
    parent_instance_id: Option<&str>,
    created_from: Option<DateTime<Utc>>,
    created_to: Option<DateTime<Utc>>,
    search: Option<&str>,
    search_workflow_ids: &[String],
) {
    if let Some(wf_id) = workflow_id {
        q.push(" AND request.workflow_id = ")
            .push_bind(wf_id.to_owned());
    }
    if let Some(wf_ids) = workflow_ids {
        q.push(" AND request.workflow_id = ANY(")
            .push_bind(wf_ids.to_vec())
            .push(")");
    }
    if let Some(label) = run_label {
        q.push(" AND request.run_label = ")
            .push_bind(label.to_owned());
    }
    if let Some(parent) = parent_instance_id {
        q.push(" AND request.parent_instance_id = ")
            .push_bind(parent.to_owned());
    }
    if let Some(from) = created_from {
        q.push(" AND request.created_at >= ").push_bind(from);
    }
    if let Some(to) = created_to {
        q.push(" AND request.created_at < ").push_bind(to);
    }
    if let Some(term) = search.map(str::trim).filter(|s| !s.is_empty()) {
        let pattern = format!("%{}%", escape_like_literal(term));
        q.push(" AND (request.run_label ILIKE ")
            .push_bind(pattern.clone())
            .push(" OR request.instance_id ILIKE ")
            .push_bind(pattern.clone())
            .push(" OR request.workflow_id ILIKE ")
            .push_bind(pattern)
            .push(" OR request.workflow_id = ANY(")
            .push_bind(search_workflow_ids.to_vec())
            .push("))");
    }
}

/// What [`ExecutionOutbox::cancel_request`] did to a child's admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdmissionCancel {
    /// The child was `queued` or `delivered`: it is cancelled and will never
    /// launch; its reservation (and control share) is released and its
    /// `cancelled` outcome is due for publication.
    Cancelled,
    /// The child is `launching`: the cancel is stored as an intent, applied
    /// in Environment once the launch is accepted, or here if it returns to
    /// admission.
    IntentStored,
    /// Environment accepted the launch: stop it there.
    Accepted,
    /// The admission already ended (`expired`, `cancelled` or `terminal`).
    AlreadyEnded { state: String },
    /// No child request with this id in the tenant.
    NotFound,
}

/// A child request whose never-launched outcome awaits publication, or whose
/// cancel intent awaits application.
#[derive(Debug, Clone, FromRow)]
pub struct ControlChildPending {
    pub tenant_id: String,
    pub cancel_requested_at: Option<DateTime<Utc>>,
    pub cancel_reason: Option<String>,
    pub cancel_grace_ms: Option<i64>,
    #[sqlx(flatten)]
    pub child: ControlChildRequest,
}

/// The unique index that keeps a run label to one child per parent.
const PARENT_RUN_LABEL_KEY: &str = "execution_requests_parent_run_label_key";

fn is_parent_label_violation(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|error| error.constraint())
        .is_some_and(|constraint| constraint == PARENT_RUN_LABEL_KEY)
}

/// The process's relay wake-up: every [`ExecutionOutbox`] made in this
/// process shares it, so a request committed through any of them (HTTP,
/// webhook, cron, chat, a `control:start` child) wakes the relay running in
/// the same process at once instead of at its next poll.
///
/// It is a hint, not the delivery: a wake that finds nothing claimable costs
/// one empty pass, and a row committed by another process, or left pending by
/// a crash or a failed publish, is still found by the relay's poll
/// ([`ExecutionOutboxPolicy::poll_interval`]). That keeps the run path free of
/// any database-side notification (no `LISTEN`/`NOTIFY`, whose commit-time
/// queue lock would serialize every enqueue in the cluster).
fn process_relay_wake() -> Arc<Notify> {
    static WAKE: OnceLock<Arc<Notify>> = OnceLock::new();
    WAKE.get_or_init(|| Arc::new(Notify::new())).clone()
}

/// Server-owned database boundary for accepted asynchronous executions.
#[derive(Clone)]
pub struct ExecutionOutbox {
    pool: PgPool,
    policy: ExecutionOutboxPolicy,
    /// Signalled after each new request commits; see [`process_relay_wake`].
    relay_wake: Arc<Notify>,
    live_bus: Option<Arc<crate::valkey::live_bus::LiveEventBus>>,
}

impl ExecutionOutbox {
    pub fn new(pool: PgPool) -> Self {
        Self::with_policy(pool, ExecutionOutboxPolicy::default())
    }

    pub fn with_policy(pool: PgPool, policy: ExecutionOutboxPolicy) -> Self {
        Self {
            pool,
            policy,
            relay_wake: process_relay_wake(),
            live_bus: None,
        }
    }

    pub fn with_live_bus(mut self, bus: Arc<crate::valkey::live_bus::LiveEventBus>) -> Self {
        self.live_bus = Some(bus);
        self
    }

    /// This outbox with its own relay wake-up instead of the process's, so
    /// enqueues through it wake only relays built on it (tests isolate
    /// relays this way).
    pub fn with_relay_wake(mut self, wake: Arc<Notify>) -> Self {
        self.relay_wake = wake;
        self
    }

    /// The wake-up a relay on this outbox waits on beside its poll.
    pub fn relay_wake(&self) -> Arc<Notify> {
        self.relay_wake.clone()
    }

    pub fn policy(&self) -> ExecutionOutboxPolicy {
        self.policy
    }

    /// Read an existing request before a caller performs non-durable admission
    /// work. This makes client retries a no-op even when the original request
    /// has already reached the worker stream.
    /// The durable request behind `instance_id`, for lookups of a run the
    /// runtime has not (or never) created. `None` when the tenant has no such
    /// request.
    pub async fn request_for_instance(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<Option<InstanceRequest>, ExecutionOutboxError> {
        Ok(sqlx::query_as::<_, InstanceRequest>(
            r#"
            SELECT request.state, request.terminal_reason, outbox.last_error,
                   request.workflow_id, request.workflow_version, request.trigger_event,
                   request.run_label, request.parent_instance_id,
                   request.created_at, request.updated_at
            FROM execution_requests AS request
            LEFT JOIN execution_outbox AS outbox ON outbox.request_id = request.request_id
            WHERE request.tenant_id = $1 AND request.instance_id = $2
            "#,
        )
        .bind(tenant_id)
        .bind(instance_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Count admission requests refused for their run label (`terminal_reason = 'label_refused'`)
    /// matching the same listing predicates as activity views.
    #[allow(clippy::too_many_arguments)]
    pub async fn count_label_refused_requests(
        &self,
        tenant_id: &str,
        workflow_id: Option<&str>,
        workflow_ids: Option<&[String]>,
        run_label: Option<&str>,
        parent_instance_id: Option<&str>,
        created_from: Option<DateTime<Utc>>,
        created_to: Option<DateTime<Utc>>,
        search: Option<&str>,
        search_workflow_ids: &[String],
    ) -> Result<i64, ExecutionOutboxError> {
        if let Some(wfs) = workflow_ids
            && wfs.is_empty()
        {
            return Ok(0);
        }
        let mut q: sqlx::QueryBuilder<'_, Postgres> = sqlx::QueryBuilder::new(
            "SELECT COUNT(*) FROM execution_requests AS request \
             LEFT JOIN execution_outbox AS outbox ON outbox.request_id = request.request_id \
             WHERE request.tenant_id = ",
        );
        q.push_bind(tenant_id.to_owned())
            .push(" AND request.state = 'terminal' AND request.terminal_reason = 'label_refused'");
        push_label_refused_filters(
            &mut q,
            workflow_id,
            workflow_ids,
            run_label,
            parent_instance_id,
            created_from,
            created_to,
            search,
            search_workflow_ids,
        );
        let count: i64 = q.build_query_scalar().fetch_one(&self.pool).await?;
        Ok(count)
    }

    /// List admission requests refused for their run label (`terminal_reason = 'label_refused'`),
    /// newest first, paginated.
    #[allow(clippy::too_many_arguments)]
    pub async fn list_label_refused_requests(
        &self,
        tenant_id: &str,
        workflow_id: Option<&str>,
        workflow_ids: Option<&[String]>,
        run_label: Option<&str>,
        parent_instance_id: Option<&str>,
        created_from: Option<DateTime<Utc>>,
        created_to: Option<DateTime<Utc>>,
        search: Option<&str>,
        search_workflow_ids: &[String],
        limit: i64,
        offset: i64,
    ) -> Result<Vec<(String, InstanceRequest)>, ExecutionOutboxError> {
        if let Some(wfs) = workflow_ids
            && wfs.is_empty()
        {
            return Ok(Vec::new());
        }
        #[derive(FromRow)]
        struct RefusedRow {
            instance_id: String,
            state: String,
            terminal_reason: Option<String>,
            last_error: Option<String>,
            workflow_id: String,
            workflow_version: Option<i32>,
            trigger_event: Value,
            run_label: Option<String>,
            parent_instance_id: Option<String>,
            created_at: DateTime<Utc>,
            updated_at: DateTime<Utc>,
        }
        let mut q: sqlx::QueryBuilder<'_, Postgres> = sqlx::QueryBuilder::new(
            "SELECT request.instance_id, request.state, request.terminal_reason, outbox.last_error, \
                    request.workflow_id, request.workflow_version, request.trigger_event, \
                    request.run_label, request.parent_instance_id, \
                    request.created_at, request.updated_at \
             FROM execution_requests AS request \
             LEFT JOIN execution_outbox AS outbox ON outbox.request_id = request.request_id \
             WHERE request.tenant_id = ",
        );
        q.push_bind(tenant_id.to_owned())
            .push(" AND request.state = 'terminal' AND request.terminal_reason = 'label_refused'");
        push_label_refused_filters(
            &mut q,
            workflow_id,
            workflow_ids,
            run_label,
            parent_instance_id,
            created_from,
            created_to,
            search,
            search_workflow_ids,
        );
        q.push(" ORDER BY request.created_at DESC, request.instance_id DESC LIMIT ")
            .push_bind(limit.clamp(1, 200))
            .push(" OFFSET ")
            .push_bind(offset.max(0));
        let rows: Vec<RefusedRow> = q.build_query_as().fetch_all(&self.pool).await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                (
                    r.instance_id,
                    InstanceRequest {
                        state: r.state,
                        terminal_reason: r.terminal_reason,
                        last_error: r.last_error,
                        workflow_id: r.workflow_id,
                        workflow_version: r.workflow_version,
                        trigger_event: r.trigger_event,
                        run_label: r.run_label,
                        parent_instance_id: r.parent_instance_id,
                        created_at: r.created_at,
                        updated_at: r.updated_at,
                    },
                )
            })
            .collect())
    }

    /// Batch-fetch normalized `startedBy` labels, and the person who asked, from
    /// `execution_requests.trigger_event` for a set of instance IDs.
    pub async fn request_sources_for_instances(
        &self,
        tenant_id: &str,
        instance_ids: &[String],
    ) -> Result<std::collections::HashMap<String, (String, Option<String>)>, ExecutionOutboxError>
    {
        if instance_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let rows: Vec<(String, Value, Option<String>)> = sqlx::query_as(
            "SELECT instance_id, trigger_event, parent_instance_id \
             FROM execution_requests \
             WHERE tenant_id = $1 AND instance_id = ANY($2)",
        )
        .bind(tenant_id)
        .bind(instance_ids)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(iid, trigger_event, parent_id)| {
                let started_by = crate::workers::runtara_dto::started_by_from_trigger_event(
                    &trigger_event,
                    parent_id.as_deref(),
                );
                let user =
                    crate::workers::runtara_dto::started_by_user_from_trigger_event(&trigger_event);
                (iid, (started_by, user))
            })
            .collect())
    }

    pub async fn find_by_idempotency(
        &self,
        tenant_id: &str,
        idempotency_key: &str,
        run_label: Option<&str>,
    ) -> Result<Option<EnqueuedExecution>, ExecutionOutboxError> {
        let request = sqlx::query_as::<_, ExistingRequest>(
            r#"
            SELECT request_id, instance_id, trigger_event->>'runLabel' AS run_label,
                   start_fingerprint
            FROM execution_requests
            WHERE tenant_id = $1 AND idempotency_key = $2
            "#,
        )
        .bind(tenant_id)
        .bind(idempotency_key)
        .fetch_optional(&self.pool)
        .await?;

        if request
            .as_ref()
            .is_some_and(|request| request.run_label.as_deref() != run_label)
        {
            return Err(ExecutionOutboxError::RunLabelConflict);
        }
        Ok(request.map(|request| EnqueuedExecution {
            request_id: request.request_id,
            instance_id: request.instance_id,
            duplicate: true,
        }))
    }

    /// Atomically records a request, its source-admission reservation, and
    /// one pending outbox delivery.
    ///
    /// `admission_limit` is evaluated by the caller using the same configured
    /// cap as the runtime gate. The counter update itself is transactional and
    /// serializes concurrent HTTP/event/cron writers in PostgreSQL.
    pub async fn enqueue(
        &self,
        tenant_id: &str,
        event: &TriggerEvent,
        idempotency_key: &str,
        admission_limit: u64,
    ) -> Result<EnqueuedExecution, ExecutionOutboxError> {
        self.enqueue_inner(
            tenant_id,
            event,
            idempotency_key,
            admission_limit,
            None,
            false,
        )
        .await
    }

    /// Like [`Self::enqueue`], for a server-generated fresh random UUID
    /// idempotency key (no caller-provided `Idempotency-Key` / delivery ID).
    ///
    /// Skips the per-key `pg_advisory_xact_lock` and pre-insert idempotency
    /// lookup (the `UNIQUE (tenant_id, idempotency_key)` constraint still
    /// enforces uniqueness) and, when Valkey admission is active, rejects at
    /// cap without opening a Postgres transaction.
    pub async fn enqueue_fresh(
        &self,
        tenant_id: &str,
        event: &TriggerEvent,
        idempotency_key: &str,
        admission_limit: u64,
    ) -> Result<EnqueuedExecution, ExecutionOutboxError> {
        self.enqueue_inner(
            tenant_id,
            event,
            idempotency_key,
            admission_limit,
            None,
            true,
        )
        .await
    }

    /// [`Self::enqueue`] for a child admitted by `control:start`. On top of
    /// the ordinary admission it records the parent link, keeps the run
    /// label to one child per parent ([`ExecutionOutboxError::ParentRunLabelConflict`]),
    /// answers a replay of the operation with other arguments with
    /// [`ExecutionOutboxError::StartReplayConflict`], and holds control's
    /// children to their share of the limit
    /// ([`ExecutionOutboxError::ControlShareFull`]) under a per-tenant
    /// advisory lock, so concurrent starts cannot overshoot it.
    pub async fn enqueue_child(
        &self,
        tenant_id: &str,
        event: &TriggerEvent,
        idempotency_key: &str,
        admission_limit: u64,
        child: ChildAdmission<'_>,
    ) -> Result<EnqueuedExecution, ExecutionOutboxError> {
        self.enqueue_inner(
            tenant_id,
            event,
            idempotency_key,
            admission_limit,
            Some(child),
            false,
        )
        .await
    }

    async fn enqueue_inner(
        &self,
        tenant_id: &str,
        event: &TriggerEvent,
        idempotency_key: &str,
        admission_limit: u64,
        child: Option<ChildAdmission<'_>>,
        fresh_idempotency: bool,
    ) -> Result<EnqueuedExecution, ExecutionOutboxError> {
        runtara_dsl::run_label::normalize_run_label(event.run_label.as_deref())
            .map_err(ExecutionOutboxError::InvalidRunLabel)?;
        if tenant_id != event.tenant_id {
            return Err(ExecutionOutboxError::TenantMismatch);
        }
        if idempotency_key.trim().is_empty() || idempotency_key.len() > 512 {
            return Err(ExecutionOutboxError::InvalidIdempotencyKey);
        }

        let max_reservations =
            i64::try_from(admission_limit).map_err(|_| ExecutionOutboxError::AdmissionFull {
                limit: admission_limit,
            })?;
        if max_reservations <= 0 {
            return Err(ExecutionOutboxError::AdmissionFull {
                limit: admission_limit,
            });
        }

        let payload = serde_json::to_value(event)?;

        // When Valkey holds the admission counter and this is a top-level
        // (non-child) request, reserve the Valkey slot BEFORE opening a
        // Postgres transaction or taking any advisory lock (SYN-993).
        //
        // If the tenant is already at cap:
        // - Fresh server-generated UUIDs reject immediately with zero Postgres
        //   round-trips.
        // - Caller-provided keys fall back to a read-only idempotency lookup
        //   (no BEGIN, no advisory lock, no ROLLBACK) so replays of already-
        //   committed requests still succeed at cap.
        let valkey_admission = crate::workers::admission_counter::is_enabled();
        let mut holds_valkey_slot = false;
        if valkey_admission && child.is_none() {
            if !crate::workers::admission_counter::try_reserve(tenant_id, max_reservations)
                .await
                .map_err(|error| {
                    ExecutionOutboxError::Database(sqlx::Error::Protocol(format!(
                        "valkey admission reserve failed: {error}"
                    )))
                })?
            {
                if !fresh_idempotency
                    && let Some(existing) = self
                        .find_by_idempotency(tenant_id, idempotency_key, event.run_label.as_deref())
                        .await?
                {
                    return Ok(existing);
                }
                return Err(ExecutionOutboxError::AdmissionFull {
                    limit: admission_limit,
                });
            }
            holds_valkey_slot = true;
        }

        // Any failure after a Valkey reservation is held must release it so
        // rejected or aborted intakes never leak capacity.
        macro_rules! give_back {
            ($expr:expr) => {
                match $expr {
                    Ok(value) => value,
                    Err(error) => {
                        if holds_valkey_slot {
                            let _ = crate::workers::admission_counter::release(tenant_id).await;
                        }
                        return Err(error.into());
                    }
                }
            };
        }

        let mut tx = give_back!(self.pool.begin().await);

        if !fresh_idempotency || child.is_some() {
            // A lookup alone is not enough: two identical source deliveries can
            // both observe no row before either inserts. The transaction-scoped
            // advisory lock makes that idempotency race deterministic while
            // still allowing unrelated tenants/requests to enqueue concurrently.
            let lock_key = format!("{tenant_id}\u{1f}{idempotency_key}");
            give_back!(
                sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
                    .bind(lock_key)
                    .execute(&mut *tx)
                    .await
            );

            if let Some(existing) =
                give_back!(find_by_idempotency_in_tx(&mut tx, tenant_id, idempotency_key).await)
            {
                if holds_valkey_slot {
                    let _ = crate::workers::admission_counter::release(tenant_id).await;
                }
                match child {
                    Some(child)
                        if existing.start_fingerprint.as_deref() != Some(child.fingerprint) =>
                    {
                        return Err(ExecutionOutboxError::StartReplayConflict);
                    }
                    Some(_) => {}
                    None if existing.run_label != event.run_label => {
                        return Err(ExecutionOutboxError::RunLabelConflict);
                    }
                    None => {}
                }
                tx.commit().await?;
                return Ok(EnqueuedExecution {
                    request_id: existing.request_id,
                    instance_id: existing.instance_id,
                    duplicate: true,
                });
            }
        }

        if let Some(child) = child {
            if let Some(label) = event.run_label.as_deref() {
                let holder = sqlx::query_scalar::<_, String>(
                    r#"
                    SELECT instance_id FROM execution_requests
                    WHERE tenant_id = $1 AND parent_instance_id = $2 AND run_label = $3
                    "#,
                )
                .bind(tenant_id)
                .bind(child.parent_instance_id)
                .bind(label)
                .fetch_optional(&mut *tx)
                .await?;
                if holder.is_some() {
                    return Err(ExecutionOutboxError::ParentRunLabelConflict);
                }
            }
            // Every control start of the tenant takes this lock after its
            // idempotency lock, so the count below and the reservation this
            // transaction inserts are one decision across processes.
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
                .bind(format!("control-share\u{1f}{tenant_id}"))
                .execute(&mut *tx)
                .await?;
            let held = sqlx::query_scalar::<_, i64>(
                r#"
                SELECT count(*)
                FROM execution_admission_reservations AS reservation
                INNER JOIN execution_requests AS request
                    ON request.request_id = reservation.request_id
                WHERE reservation.tenant_id = $1
                  AND reservation.released_at IS NULL
                  AND request.parent_instance_id IS NOT NULL
                "#,
            )
            .bind(tenant_id)
            .fetch_one(&mut *tx)
            .await?;
            if u64::try_from(held).unwrap_or(0) >= child.control_share {
                return Err(ExecutionOutboxError::ControlShareFull {
                    share: child.control_share,
                });
            }
        }

        // Take the reservation before writing the durable rows if we did not
        // already reserve it in Valkey before opening the transaction (i.e.
        // child `control:start` or Postgres-fallback admission counter).
        if !holds_valkey_slot {
            if valkey_admission {
                if !crate::workers::admission_counter::try_reserve(tenant_id, max_reservations)
                    .await
                    .map_err(|error| {
                        ExecutionOutboxError::Database(sqlx::Error::Protocol(format!(
                            "valkey admission reserve failed: {error}"
                        )))
                    })?
                {
                    return Err(ExecutionOutboxError::AdmissionFull {
                        limit: admission_limit,
                    });
                }
                holds_valkey_slot = true;
            } else {
                sqlx::query(
                    r#"
                    INSERT INTO execution_admission_tenants (tenant_id)
                    VALUES ($1)
                    ON CONFLICT (tenant_id) DO NOTHING
                    "#,
                )
                .bind(tenant_id)
                .execute(&mut *tx)
                .await?;

                let reserved = sqlx::query_scalar::<_, i64>(
                    r#"
                    UPDATE execution_admission_tenants
                    SET reserved_count = reserved_count + 1, updated_at = NOW()
                    WHERE tenant_id = $1 AND reserved_count < $2
                    RETURNING reserved_count
                    "#,
                )
                .bind(tenant_id)
                .bind(max_reservations)
                .fetch_optional(&mut *tx)
                .await?;
                if reserved.is_none() {
                    // Dropping the transaction rolls back the tenant-row creation
                    // too when it was only created for this rejected request.
                    return Err(ExecutionOutboxError::AdmissionFull {
                        limit: admission_limit,
                    });
                }
            }
        }

        let request_id = Uuid::new_v4();
        let deadline_at = deadline_from(Utc::now(), self.policy.request_deadline);
        let inserted = sqlx::query(
            r#"
            INSERT INTO execution_requests (
                request_id, tenant_id, idempotency_key, instance_id, workflow_id,
                workflow_version, trigger_event, deadline_at,
                parent_instance_id, run_label, start_fingerprint, parent_close_policy,
                control_operation
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
            "#,
        )
        .bind(request_id)
        .bind(tenant_id)
        .bind(idempotency_key)
        .bind(&event.instance_id)
        .bind(&event.workflow_id)
        .bind(event.version)
        .bind(sqlx::types::Json(payload))
        .bind(deadline_at)
        .bind(child.map(|child| child.parent_instance_id))
        .bind(event.run_label.as_deref())
        .bind(child.map(|child| child.fingerprint))
        .bind(child.map(|child| child.parent_close_policy))
        .bind(child.map(|child| child.operation))
        .execute(&mut *tx)
        .await;
        // Another operation of the same parent can take the label between
        // the check above and this insert; the unique index decides.
        let inserted = match inserted {
            Err(error) if is_parent_label_violation(&error) => {
                Err(ExecutionOutboxError::ParentRunLabelConflict)
            }
            other => other.map_err(ExecutionOutboxError::from),
        };
        give_back!(inserted);

        give_back!(
            sqlx::query(
                r#"
            INSERT INTO execution_admission_reservations (request_id, tenant_id)
            VALUES ($1, $2)
            "#,
            )
            .bind(request_id)
            .bind(tenant_id)
            .execute(&mut *tx)
            .await
        );

        give_back!(
            sqlx::query("INSERT INTO execution_outbox (request_id, tenant_id) VALUES ($1, $2)")
                .bind(request_id)
                .bind(tenant_id)
                .execute(&mut *tx)
                .await
        );

        give_back!(tx.commit().await);
        // Only now is the row visible to a relay's claim. A permit is stored
        // when no relay is waiting, so a relay mid-pass runs once more.
        self.relay_wake.notify_one();

        Ok(EnqueuedExecution {
            request_id,
            instance_id: event.instance_id.clone(),
            duplicate: false,
        })
    }

    /// The child a `control:start` operation admitted, by its idempotency
    /// key.
    pub async fn control_start(
        &self,
        tenant_id: &str,
        idempotency_key: &str,
    ) -> Result<Option<ControlChildRequest>, ExecutionOutboxError> {
        Ok(sqlx::query_as::<_, ControlChildRequest>(&format!(
            "SELECT {CONTROL_CHILD_COLUMNS} FROM execution_requests \
             WHERE tenant_id = $1 AND idempotency_key = $2"
        ))
        .bind(tenant_id)
        .bind(idempotency_key)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// The child `parent` gave `run_label` to, if any.
    pub async fn parent_label_holder(
        &self,
        tenant_id: &str,
        parent_instance_id: &str,
        run_label: &str,
    ) -> Result<Option<String>, ExecutionOutboxError> {
        Ok(sqlx::query_scalar::<_, String>(
            r#"
            SELECT instance_id FROM execution_requests
            WHERE tenant_id = $1 AND parent_instance_id = $2 AND run_label = $3
            "#,
        )
        .bind(tenant_id)
        .bind(parent_instance_id)
        .bind(run_label)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// The source request of a `control:start` child, by instance id.
    pub async fn control_child(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<Option<ControlChildRequest>, ExecutionOutboxError> {
        Ok(sqlx::query_as::<_, ControlChildRequest>(&format!(
            "SELECT {CONTROL_CHILD_COLUMNS} FROM execution_requests \
             WHERE tenant_id = $1 AND instance_id = $2 AND parent_instance_id IS NOT NULL"
        ))
        .bind(tenant_id)
        .bind(instance_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// The children of `parent` still in admission (the server's in-flight
    /// half of `query(parent)`), in admission order. Children already
    /// launched may be among them; the runtime read dedups those.
    pub async fn admitted_children(
        &self,
        tenant_id: &str,
        parent_instance_id: &str,
    ) -> Result<Vec<ControlChildRequest>, ExecutionOutboxError> {
        Ok(sqlx::query_as::<_, ControlChildRequest>(&format!(
            "SELECT {CONTROL_CHILD_COLUMNS} FROM execution_requests \
             WHERE tenant_id = $1 AND parent_instance_id = $2 \
               AND state IN ('queued', 'delivered', 'launching', 'accepted') \
             ORDER BY created_at, instance_id"
        ))
        .bind(tenant_id)
        .bind(parent_instance_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Unreleased reservations held by `control:start` children of a tenant.
    pub async fn control_reservations(&self, tenant_id: &str) -> Result<i64, ExecutionOutboxError> {
        Ok(sqlx::query_scalar::<_, i64>(
            r#"
            SELECT count(*)
            FROM execution_admission_reservations AS reservation
            INNER JOIN execution_requests AS request
                ON request.request_id = reservation.request_id
            WHERE reservation.tenant_id = $1
              AND reservation.released_at IS NULL
              AND request.parent_instance_id IS NOT NULL
            "#,
        )
        .bind(tenant_id)
        .fetch_one(&self.pool)
        .await?)
    }

    /// Cancel a child `control:start` admitted, in whatever admission state
    /// it is (see [`AdmissionCancel`]). Idempotent: the first cancel's reason
    /// and grace stand.
    ///
    /// Locks the outbox row before the request row, like every other
    /// handoff transition, so it serializes with the relay and the launch
    /// claim instead of deadlocking with them.
    pub async fn cancel_request(
        &self,
        tenant_id: &str,
        instance_id: &str,
        reason: &str,
        grace_ms: u64,
    ) -> Result<AdmissionCancel, ExecutionOutboxError> {
        self.cancel_admitted(tenant_id, instance_id, reason, grace_ms, true)
            .await
    }

    /// Cancel a run of any kind still in admission, as [`cancel_request`]
    /// does a child: a top-level run the runtime does not hold yet is stopped
    /// here, and never launches. Only a child's outcome is published.
    ///
    /// [`cancel_request`]: Self::cancel_request
    pub async fn cancel_in_admission(
        &self,
        tenant_id: &str,
        instance_id: &str,
        reason: &str,
        grace_ms: u64,
    ) -> Result<AdmissionCancel, ExecutionOutboxError> {
        self.cancel_admitted(tenant_id, instance_id, reason, grace_ms, false)
            .await
    }

    async fn cancel_admitted(
        &self,
        tenant_id: &str,
        instance_id: &str,
        reason: &str,
        grace_ms: u64,
        children_only: bool,
    ) -> Result<AdmissionCancel, ExecutionOutboxError> {
        let reason = truncate_reason(reason.to_owned());
        let grace_ms = i64::try_from(grace_ms).unwrap_or(i64::MAX).min(3_600_000);
        let request_id = sqlx::query_scalar::<_, Uuid>(
            r#"
            SELECT request_id FROM execution_requests
            WHERE tenant_id = $1 AND instance_id = $2
              AND (parent_instance_id IS NOT NULL OR NOT $3)
            "#,
        )
        .bind(tenant_id)
        .bind(instance_id)
        .bind(children_only)
        .fetch_optional(&self.pool)
        .await?;
        let Some(request_id) = request_id else {
            return Ok(AdmissionCancel::NotFound);
        };
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT 1 FROM execution_outbox WHERE request_id = $1 FOR UPDATE")
            .bind(request_id)
            .execute(&mut *tx)
            .await?;
        let state = sqlx::query_scalar::<_, String>(
            "SELECT state FROM execution_requests WHERE request_id = $1 FOR UPDATE",
        )
        .bind(request_id)
        .fetch_one(&mut *tx)
        .await?;
        let outcome = match state.as_str() {
            "queued" | "delivered" => {
                record_cancel_intent(&mut tx, request_id, &reason, grace_ms).await?;
                sqlx::query(
                    r#"
                    UPDATE execution_requests
                    SET state = 'cancelled',
                        terminal_reason = cancel_reason,
                        -- A child's outcome is published to its parent; a
                        -- top-level run has none to publish.
                        outcome = CASE WHEN parent_instance_id IS NOT NULL
                            THEN 'cancelled' END,
                        outcome_reason = CASE WHEN parent_instance_id IS NOT NULL
                            THEN cancel_reason END,
                        updated_at = NOW()
                    WHERE request_id = $1
                    "#,
                )
                .bind(request_id)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    r#"
                    UPDATE execution_outbox
                    SET state = 'cancelled', lease_owner = NULL, lease_expires_at = NULL,
                        last_error = 'control_cancelled', updated_at = NOW()
                    WHERE request_id = $1 AND state IN ('pending', 'leased', 'delivered')
                    "#,
                )
                .bind(request_id)
                .execute(&mut *tx)
                .await?;
                let released =
                    release_admission_in_tx(&mut tx, request_id, "control_cancelled").await?;
                tx.commit().await?;
                release_valkey_admission(released).await;
                return Ok(AdmissionCancel::Cancelled);
            }
            "launching" => {
                record_cancel_intent(&mut tx, request_id, &reason, grace_ms).await?;
                AdmissionCancel::IntentStored
            }
            "accepted" => AdmissionCancel::Accepted,
            other => AdmissionCancel::AlreadyEnded {
                state: other.to_owned(),
            },
        };
        tx.commit().await?;
        Ok(outcome)
    }

    /// Child requests that ended without a launch and whose outcome is not
    /// published yet, oldest first.
    pub async fn unpublished_outcomes(
        &self,
        limit: usize,
    ) -> Result<Vec<ControlChildPending>, ExecutionOutboxError> {
        Ok(sqlx::query_as::<_, ControlChildPending>(&format!(
            "SELECT tenant_id, cancel_requested_at, cancel_reason, cancel_grace_ms, \
             {CONTROL_CHILD_COLUMNS} FROM execution_requests \
             WHERE outcome IS NOT NULL AND outcome_published_at IS NULL \
               AND state IN ('expired', 'cancelled', 'terminal') \
             ORDER BY updated_at LIMIT $1"
        ))
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(&self.pool)
        .await?)
    }

    /// The same for one parent's children (a `query(parent)` publishes them
    /// before it reads).
    pub async fn unpublished_outcomes_of(
        &self,
        tenant_id: &str,
        parent_instance_id: &str,
    ) -> Result<Vec<ControlChildPending>, ExecutionOutboxError> {
        Ok(sqlx::query_as::<_, ControlChildPending>(&format!(
            "SELECT tenant_id, cancel_requested_at, cancel_reason, cancel_grace_ms, \
             {CONTROL_CHILD_COLUMNS} FROM execution_requests \
             WHERE outcome IS NOT NULL AND outcome_published_at IS NULL \
               AND state IN ('expired', 'cancelled', 'terminal') \
               AND tenant_id = $1 AND parent_instance_id = $2 \
             ORDER BY created_at"
        ))
        .bind(tenant_id)
        .bind(parent_instance_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Record that a child's outcome is settled in the runtime: published
    /// (or already there), or `launched` when the runtime has an instance
    /// row, which wins, so the request carries no outcome after all.
    pub async fn mark_outcome_published(
        &self,
        request_id: Uuid,
        launched: bool,
    ) -> Result<bool, ExecutionOutboxError> {
        let marked = sqlx::query(
            r#"
            UPDATE execution_requests
            SET outcome_published_at = NOW(),
                outcome = CASE WHEN $2 THEN NULL ELSE outcome END,
                outcome_reason = CASE WHEN $2 THEN NULL ELSE outcome_reason END,
                updated_at = NOW()
            WHERE request_id = $1 AND outcome_published_at IS NULL
            "#,
        )
        .bind(request_id)
        .bind(launched)
        .execute(&self.pool)
        .await?;
        Ok(marked.rows_affected() > 0)
    }

    /// Cancel intents not applied yet whose child is back in admission or
    /// accepted by Environment (a `launching` one waits for its handoff).
    pub async fn pending_cancel_intents(
        &self,
        limit: usize,
    ) -> Result<Vec<ControlChildPending>, ExecutionOutboxError> {
        Ok(sqlx::query_as::<_, ControlChildPending>(&format!(
            "SELECT tenant_id, cancel_requested_at, cancel_reason, cancel_grace_ms, \
             {CONTROL_CHILD_COLUMNS} FROM execution_requests \
             WHERE cancel_requested_at IS NOT NULL AND outcome_published_at IS NULL \
               AND state IN ('queued', 'delivered', 'accepted') \
             ORDER BY cancel_requested_at LIMIT $1"
        ))
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(&self.pool)
        .await?)
    }

    /// Record that an accepted child's cancel intent reached Environment.
    pub async fn mark_intent_applied(
        &self,
        request_id: Uuid,
    ) -> Result<bool, ExecutionOutboxError> {
        let marked = sqlx::query(
            r#"
            UPDATE execution_requests
            SET outcome_published_at = NOW(), updated_at = NOW()
            WHERE request_id = $1 AND state = 'accepted'
              AND cancel_requested_at IS NOT NULL AND outcome_published_at IS NULL
            "#,
        )
        .bind(request_id)
        .execute(&self.pool)
        .await?;
        Ok(marked.rows_affected() > 0)
    }

    /// Parents with `cancel` children still in admission and not being
    /// cancelled: the candidates of the admission half of the parent-close
    /// cascade.
    pub async fn parents_with_cancel_children_in_admission(
        &self,
        limit: usize,
    ) -> Result<Vec<(String, String)>, ExecutionOutboxError> {
        Ok(sqlx::query_as::<_, (String, String)>(
            r#"
            SELECT DISTINCT tenant_id, parent_instance_id
            FROM execution_requests
            WHERE parent_close_policy = 'cancel'
              AND state IN ('queued', 'delivered', 'launching')
              AND cancel_requested_at IS NULL
            LIMIT $1
            "#,
        )
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(&self.pool)
        .await?)
    }

    /// A parent's `cancel` children still in admission without a cancel.
    pub async fn cancel_children_in_admission(
        &self,
        tenant_id: &str,
        parent_instance_id: &str,
    ) -> Result<Vec<String>, ExecutionOutboxError> {
        Ok(sqlx::query_scalar::<_, String>(
            r#"
            SELECT instance_id FROM execution_requests
            WHERE tenant_id = $1 AND parent_instance_id = $2
              AND parent_close_policy = 'cancel'
              AND state IN ('queued', 'delivered', 'launching')
              AND cancel_requested_at IS NULL
            ORDER BY created_at
            "#,
        )
        .bind(tenant_id)
        .bind(parent_instance_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Release a reservation exactly once. P0.1's durable launch handoff and
    /// lifecycle transitions can call this without knowing whether a prior
    /// relay, expiry reaper, or terminal path already released it.
    pub async fn release_admission(
        &self,
        request_id: Uuid,
        reason: &str,
    ) -> Result<bool, ExecutionOutboxError> {
        if crate::workers::admission_counter::is_enabled() {
            // With the counter in Valkey this release is a single atomic
            // statement, so wrapping it in an explicit transaction only buys
            // a BEGIN and a COMMIT round-trip. The Valkey decrement was never
            // inside the database's atomicity domain anyway -- it is reseeded
            // from these rows on restart -- so nothing is weakened by dropping
            // the transaction here.
            let tenant_id = sqlx::query_scalar::<_, String>(
                r#"
                UPDATE execution_admission_reservations
                SET released_at = NOW(), release_reason = $2
                WHERE request_id = $1 AND released_at IS NULL
                RETURNING tenant_id
                "#,
            )
            .bind(request_id)
            .bind(reason)
            .fetch_optional(&self.pool)
            .await?;

            let Some(tenant_id) = tenant_id else {
                return Ok(false);
            };
            if let Err(error) = crate::workers::admission_counter::release(&tenant_id).await {
                warn!(
                    tenant_id = %tenant_id,
                    error = %error,
                    "Failed to release Valkey admission reservation; counter reseeds on restart"
                );
            }
            return Ok(true);
        }

        let mut tx = self.pool.begin().await?;
        let released = release_admission_in_tx(&mut tx, request_id, reason).await?;
        tx.commit().await?;
        release_valkey_admission(released.clone()).await;
        Ok(released.is_some())
    }

    /// Release by the stable execution identity for runtime paths that have an
    /// instance ID but did not retain the request ID. This is intentionally
    /// tenant-scoped, so equal IDs from separate tenant environments cannot
    /// affect one another.
    pub async fn release_admission_for_instance(
        &self,
        tenant_id: &str,
        instance_id: &str,
        reason: &str,
    ) -> Result<bool, ExecutionOutboxError> {
        let request_id = sqlx::query_scalar::<_, Uuid>(
            r#"
            SELECT request_id
            FROM execution_requests
            WHERE tenant_id = $1 AND instance_id = $2
            "#,
        )
        .bind(tenant_id)
        .bind(instance_id)
        .fetch_optional(&self.pool)
        .await?;

        match request_id {
            Some(request_id) => self.release_admission(request_id, reason).await,
            None => Ok(false),
        }
    }

    /// Atomically fence a stream consumer before it asks Environment to create
    /// a durable launch. A stale stream entry cannot start a request after its
    /// source deadline: database time checks the deadline in the same update
    /// that records this worker's short handoff lease.
    ///
    /// The trigger worker rejects and ACKs legacy stream entries without a
    /// `request_id`; every launchable server source therefore reaches this
    /// durable fence.
    pub async fn claim_for_launch(
        &self,
        request_id: Uuid,
        tenant_id: &str,
        instance_id: &str,
        lease_owner: &str,
    ) -> Result<DurableLaunchClaim, ExecutionOutboxError> {
        let lease_ms = i64::try_from(self.policy.lease_duration.as_millis()).unwrap_or(i64::MAX);

        // A handoff lease can expire after a worker crashes between receiving
        // the stream entry and Environment's durable accept. Recover it once
        // in this caller rather than requiring an unrelated sweep before the
        // PEL retry can make progress.
        for _ in 0..2 {
            let mut tx = self.pool.begin().await?;
            // Take the outbox row before the request row. The relay's delivery
            // commit locks them in that order, and the claim below locks them
            // in the opposite one, so the two deadlock whenever they touch the
            // same request — which is the ordinary case now that a consumer
            // may claim inside the relay's delivery window. Ordering both
            // paths the same way turns that race into a short wait.
            sqlx::query("SELECT 1 FROM execution_outbox WHERE request_id = $1 FOR UPDATE")
                .bind(request_id)
                .execute(&mut *tx)
                .await?;
            let claimed = sqlx::query_scalar::<_, Uuid>(
                r#"
                WITH claimed AS (
                    UPDATE execution_requests AS request
                    SET state = 'launching', updated_at = NOW()
                    FROM execution_outbox AS outbox
                    WHERE request.request_id = $1
                      AND outbox.request_id = request.request_id
                      AND request.tenant_id = $2
                      AND request.instance_id = $3
                      -- Either the relay's delivery commit already landed, or
                      -- this caller is inside the window between the relay's
                      -- XADD and that commit. Holding the stream entry that
                      -- carries this request_id is itself proof the relay
                      -- published it, so the still-`leased` row is claimable:
                      -- waiting for the commit would strand the entry in the
                      -- PEL until an idle-based reclaim, adding that delay to
                      -- every launch.
                      AND (
                            (request.state = 'delivered' AND outbox.state = 'delivered')
                         OR (request.state = 'queued' AND outbox.state = 'leased')
                      )
                      AND request.deadline_at > NOW()
                    RETURNING request.request_id
                )
                UPDATE execution_outbox AS outbox
                SET state = 'leased',
                    lease_owner = $4,
                    lease_expires_at = NOW() + ($5 * INTERVAL '1 millisecond'),
                    attempt_count = outbox.attempt_count + 1,
                    updated_at = NOW()
                FROM claimed
                WHERE outbox.request_id = claimed.request_id
                RETURNING outbox.request_id
                "#,
            )
            .bind(request_id)
            .bind(tenant_id)
            .bind(instance_id)
            .bind(lease_owner)
            .bind(lease_ms)
            .fetch_optional(&mut *tx)
            .await?;
            if claimed.is_some() {
                tx.commit().await?;
                return Ok(DurableLaunchClaim::Claimed);
            }

            let row = sqlx::query_as::<_, LaunchHandoffRow>(
                r#"
                SELECT request.tenant_id,
                       request.instance_id,
                       request.state AS request_state,
                       outbox.state AS outbox_state,
                       request.deadline_at <= NOW() AS deadline_elapsed,
                       COALESCE(outbox.lease_expires_at <= NOW(), false) AS lease_expired
                FROM execution_requests AS request
                INNER JOIN execution_outbox AS outbox
                    ON outbox.request_id = request.request_id
                WHERE request.request_id = $1
                FOR UPDATE OF request, outbox
                "#,
            )
            .bind(request_id)
            .fetch_optional(&mut *tx)
            .await?;

            let Some(row) = row else {
                tx.commit().await?;
                return Ok(DurableLaunchClaim::Rejected);
            };
            if row.tenant_id != tenant_id || row.instance_id != instance_id {
                tx.commit().await?;
                return Ok(DurableLaunchClaim::Rejected);
            }
            if row.request_state == "accepted" {
                tx.commit().await?;
                return Ok(DurableLaunchClaim::AlreadyAccepted);
            }
            if matches!(
                row.request_state.as_str(),
                "expired" | "cancelled" | "terminal"
            ) {
                tx.commit().await?;
                return Ok(if row.request_state == "expired" {
                    DurableLaunchClaim::Expired
                } else {
                    DurableLaunchClaim::Rejected
                });
            }

            // A source request that reached its deadline before Environment
            // accepted it is terminalized and releases its counter right now.
            // A live launch handoff lease gets to finish: it had already
            // crossed the source fence before expiry, and Environment's own
            // queue deadline now owns the next bounded stage.
            let handoff_lease_is_live = row.request_state == "launching"
                && row.outbox_state == "leased"
                && !row.lease_expired;
            if row.deadline_elapsed && !handoff_lease_is_live {
                let released = expire_request_in_tx(&mut tx, request_id).await?;
                tx.commit().await?;
                release_valkey_admission(released).await;
                return Ok(DurableLaunchClaim::Expired);
            }

            if row.request_state == "launching" && row.outbox_state == "leased" && row.lease_expired
            {
                // The prior worker died before a durable Environment accept.
                // Reset to the stream-delivered state, then take it again in
                // the next loop iteration while the transaction lock is gone.
                reset_launch_handoff_in_tx(&mut tx, request_id).await?;
                tx.commit().await?;
                continue;
            }

            tx.commit().await?;
            return Ok(DurableLaunchClaim::InProgress);
        }

        // The loop can only exhaust after another worker repeatedly wins the
        // lease between recovery and this worker's retry. Keeping the stream
        // entry pending is safer than launching without a durable fence.
        Ok(DurableLaunchClaim::InProgress)
    }

    /// Commit that Environment durably accepted the source request. This does
    /// not release source admission: the lifecycle observer/reconciler does
    /// that only after the launch parks, terminalizes, expires, or cancels.
    pub async fn mark_launch_accepted(
        &self,
        request_id: Uuid,
        lease_owner: &str,
    ) -> Result<bool, ExecutionOutboxError> {
        let mut tx = self.pool.begin().await?;
        let accepted = sqlx::query_scalar::<_, Uuid>(
            r#"
            UPDATE execution_requests AS request
            SET state = 'accepted', updated_at = NOW()
            FROM execution_outbox AS outbox
            WHERE request.request_id = $1
              AND outbox.request_id = request.request_id
              AND request.state = 'launching'
              AND outbox.state = 'leased'
              AND outbox.lease_owner = $2
            RETURNING request.request_id
            "#,
        )
        .bind(request_id)
        .bind(lease_owner)
        .fetch_optional(&mut *tx)
        .await?;

        if accepted.is_some() {
            sqlx::query(
                r#"
                UPDATE execution_outbox
                SET state = 'delivered',
                    lease_owner = NULL,
                    lease_expires_at = NULL,
                    updated_at = NOW()
                WHERE request_id = $1 AND state = 'leased' AND lease_owner = $2
                "#,
            )
            .bind(request_id)
            .bind(lease_owner)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(true);
        }

        let already_accepted = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM execution_requests WHERE request_id = $1 AND state = 'accepted')",
        )
        .bind(request_id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(already_accepted)
    }

    /// Return a handoff owned by this worker to the stream-delivered state so
    /// the pending Valkey entry can retry (for example while compilation is
    /// still in progress). A cancellation or expiry that won the race cannot
    /// be resurrected by this transition.
    pub async fn release_launch_claim(
        &self,
        request_id: Uuid,
        lease_owner: &str,
        error_message: &str,
    ) -> Result<bool, ExecutionOutboxError> {
        let mut tx = self.pool.begin().await?;
        let released = sqlx::query_scalar::<_, Uuid>(
            r#"
            UPDATE execution_requests AS request
            SET state = 'delivered', updated_at = NOW()
            FROM execution_outbox AS outbox
            WHERE request.request_id = $1
              AND outbox.request_id = request.request_id
              AND request.state = 'launching'
              AND outbox.state = 'leased'
              AND outbox.lease_owner = $2
            RETURNING request.request_id
            "#,
        )
        .bind(request_id)
        .bind(lease_owner)
        .fetch_optional(&mut *tx)
        .await?;
        if released.is_some() {
            sqlx::query(
                r#"
                UPDATE execution_outbox
                SET state = 'delivered',
                    lease_owner = NULL,
                    lease_expires_at = NULL,
                    last_error = $3,
                    updated_at = NOW()
                WHERE request_id = $1 AND state = 'leased' AND lease_owner = $2
                "#,
            )
            .bind(request_id)
            .bind(lease_owner)
            .bind(error_message)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(released.is_some())
    }

    /// Terminalize a request that cannot reach Environment after a worker
    /// owns its handoff (invalid workflow, deliberate single-instance skip,
    /// etc.). This clears the source reservation in the same transaction.
    /// `detail` is the failure text kept with the request so an instance
    /// lookup can report why the run never started; `reason` stays the
    /// machine-readable code.
    pub async fn terminalize_launch_claim(
        &self,
        request_id: Uuid,
        lease_owner: &str,
        reason: &str,
        detail: Option<&str>,
    ) -> Result<bool, ExecutionOutboxError> {
        let mut tx = self.pool.begin().await?;
        let terminalized = sqlx::query_scalar::<_, Uuid>(&format!(
            "UPDATE execution_requests AS request \
             SET state = 'terminal', terminal_reason = $3, {}, updated_at = NOW() \
             FROM execution_outbox AS outbox \
             WHERE request.request_id = $1 \
               AND outbox.request_id = request.request_id \
               AND request.state = 'launching' \
               AND outbox.state = 'leased' \
               AND outbox.lease_owner = $2 \
             RETURNING request.request_id",
            child_outcome_set("$3")
        ))
        .bind(request_id)
        .bind(lease_owner)
        .bind(reason)
        .fetch_optional(&mut *tx)
        .await?;
        let mut released_tenant: Option<String> = None;
        if terminalized.is_some() {
            sqlx::query(
                r#"
                UPDATE execution_outbox
                SET state = 'cancelled',
                    lease_owner = NULL,
                    lease_expires_at = NULL,
                    last_error = COALESCE($4, $3),
                    updated_at = NOW()
                WHERE request_id = $1 AND state = 'leased' AND lease_owner = $2
                "#,
            )
            .bind(request_id)
            .bind(lease_owner)
            .bind(reason)
            .bind(detail)
            .execute(&mut *tx)
            .await?;
            released_tenant = release_admission_in_tx(&mut tx, request_id, reason).await?;
        }
        tx.commit().await?;
        release_valkey_admission(released_tenant).await;
        Ok(terminalized.is_some())
    }

    /// Return a bounded set of stream-delivered or Environment-accepted
    /// requests that still own source admission. Before relay delivery there
    /// is no Environment instance to inspect, and the absolute outbox
    /// deadline is responsible for release instead.
    async fn unreleased_delivered_reservations(
        &self,
        limit: usize,
    ) -> Result<Vec<ActiveAdmissionReservation>, ExecutionOutboxError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        Ok(sqlx::query_as::<_, ActiveAdmissionReservation>(
            r#"
            SELECT reservation.request_id, request.tenant_id, request.instance_id
            FROM execution_admission_reservations AS reservation
            INNER JOIN execution_requests AS request
                ON request.request_id = reservation.request_id
            WHERE reservation.released_at IS NULL
              AND request.state IN ('delivered', 'accepted')
            ORDER BY reservation.created_at
            LIMIT $1
            "#,
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    async fn claim_batch(
        &self,
        worker_id: &str,
    ) -> Result<Vec<ClaimedOutbox>, ExecutionOutboxError> {
        let lease_ms = i64::try_from(self.policy.lease_duration.as_millis()).unwrap_or(i64::MAX);
        let batch_size = i64::try_from(self.policy.batch_size).unwrap_or(i64::MAX);
        let rows = sqlx::query_as::<_, ClaimedOutbox>(
            r#"
            WITH candidates AS (
                SELECT o.request_id
                FROM execution_outbox AS o
                INNER JOIN execution_requests AS r ON r.request_id = o.request_id
                WHERE r.state = 'queued'
                  AND r.deadline_at > NOW()
                  AND (
                    (o.state = 'pending' AND o.available_at <= NOW())
                    OR (o.state = 'leased' AND o.lease_expires_at <= NOW())
                  )
                  -- Where processes serving other tenants share the store
                  -- (RUNTARA_CLAIM_ONLY_SERVED_TENANTS), only the served
                  -- tenants' requests: another's stream is not this
                  -- process's to publish to.
                  AND ($4::text[] IS NULL OR o.tenant_id = ANY($4))
                ORDER BY o.available_at, o.created_at
                FOR UPDATE OF o SKIP LOCKED
                LIMIT $2
            )
            UPDATE execution_outbox AS o
            SET state = 'leased',
                lease_owner = $1,
                lease_expires_at = NOW() + ($3 * INTERVAL '1 millisecond'),
                attempt_count = o.attempt_count + 1,
                updated_at = NOW()
            FROM candidates AS c
            INNER JOIN execution_requests AS r ON r.request_id = c.request_id
            WHERE o.request_id = c.request_id
            RETURNING o.request_id, r.tenant_id, r.trigger_event
            "#,
        )
        .bind(worker_id)
        .bind(batch_size)
        .bind(lease_ms)
        .bind(runtara_environment::claim_scope::claim_tenants().map(|tenants| tenants.to_vec()))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    async fn mark_delivered(
        &self,
        request_id: Uuid,
        worker_id: &str,
        stream_id: &str,
    ) -> Result<DeliveryMark, ExecutionOutboxError> {
        let mut tx = self.pool.begin().await?;
        let delivered = sqlx::query_scalar::<_, Uuid>(
            r#"
            UPDATE execution_outbox AS o
            SET state = 'delivered',
                stream_id = $3,
                delivered_at = NOW(),
                lease_owner = NULL,
                lease_expires_at = NULL,
                updated_at = NOW()
            FROM execution_requests AS r
            WHERE o.request_id = $1
              AND o.request_id = r.request_id
              AND o.state = 'leased'
              AND o.lease_owner = $2
              AND r.state = 'queued'
              AND r.deadline_at > NOW()
            RETURNING o.request_id
            "#,
        )
        .bind(request_id)
        .bind(worker_id)
        .bind(stream_id)
        .fetch_optional(&mut *tx)
        .await?;

        let Some(request_id) = delivered else {
            // A consumer can claim the launch handoff inside the window
            // between the XADD and this commit, which leaves nothing for the
            // update above to match. That is a completed delivery, not a lost
            // one: stamp the stream id for traceability and say so.
            let handed_off = sqlx::query_scalar::<_, Uuid>(
                r#"
                UPDATE execution_outbox AS o
                SET stream_id = COALESCE(o.stream_id, $2),
                    delivered_at = COALESCE(o.delivered_at, NOW()),
                    updated_at = NOW()
                FROM execution_requests AS r
                WHERE o.request_id = $1
                  AND o.request_id = r.request_id
                  AND r.state IN ('launching', 'accepted')
                RETURNING o.request_id
                "#,
            )
            .bind(request_id)
            .bind(stream_id)
            .fetch_optional(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(if handed_off.is_some() {
                DeliveryMark::AlreadyClaimed
            } else {
                DeliveryMark::Lost
            });
        };

        sqlx::query(
            r#"
            UPDATE execution_requests
            SET state = 'delivered', delivered_at = NOW(), updated_at = NOW()
            WHERE request_id = $1 AND state = 'queued'
            "#,
        )
        .bind(request_id)
        .execute(&mut *tx)
        .await?;
        // Do *not* release admission here. Stream delivery merely transfers a
        // request to the next durable stage; it is not proof that a launch
        // has parked or terminalized. P0.1 receives `request_id` in the event
        // and calls the explicit release hook only when its launch lifecycle
        // owns that transition.
        tx.commit().await?;
        Ok(DeliveryMark::Marked)
    }

    async fn release_claim(
        &self,
        request_id: Uuid,
        worker_id: &str,
        error_message: &str,
    ) -> Result<bool, ExecutionOutboxError> {
        let retry_ms = i64::try_from(self.policy.retry_delay.as_millis()).unwrap_or(i64::MAX);
        let released = sqlx::query_scalar::<_, Uuid>(
            r#"
            UPDATE execution_outbox AS o
            SET state = 'pending',
                available_at = NOW() + ($3 * INTERVAL '1 millisecond'),
                lease_owner = NULL,
                lease_expires_at = NULL,
                last_error = $4,
                updated_at = NOW()
            FROM execution_requests AS r
            WHERE o.request_id = $1
              AND o.request_id = r.request_id
              AND o.state = 'leased'
              AND o.lease_owner = $2
              AND r.state = 'queued'
              AND r.deadline_at > NOW()
            RETURNING o.request_id
            "#,
        )
        .bind(request_id)
        .bind(worker_id)
        .bind(retry_ms)
        .bind(error_message)
        .fetch_optional(&self.pool)
        .await?;
        Ok(released.is_some())
    }

    /// Terminalize source records whose absolute delivery deadline elapsed.
    /// The update wins over an expired relay or trigger-worker handoff lease
    /// and releases the durable counter in the same database transaction.
    /// `accepted` requests are intentionally excluded: Environment has already
    /// taken durable ownership, so its own bounded launch deadline applies.
    pub async fn expire_due(&self) -> Result<usize, ExecutionOutboxError> {
        let mut tx = self.pool.begin().await?;
        let request_ids = sqlx::query_as::<_, (Uuid, Option<String>)>(
            r#"
            -- Start from the in-flight requests past their deadline (an
            -- index range, normally empty), not from every outbox row: the
            -- outbox keeps delivered rows, so driving from it cost a lookup
            -- per request ever made on each sweep.
            WITH due AS MATERIALIZED (
                SELECT request_id, state
                FROM execution_requests
                WHERE state IN ('queued', 'delivered', 'launching')
                  AND deadline_at <= NOW()
            )
            UPDATE execution_outbox AS o
            SET state = 'expired',
                lease_owner = NULL,
                lease_expires_at = NULL,
                last_error = CASE WHEN o.last_error = 'workflow_not_compiled'
                                  THEN 'launch_deadline_not_compiled'
                                  ELSE 'execution_outbox_deadline_exceeded' END,
                updated_at = NOW()
            FROM due AS r
            WHERE o.request_id = r.request_id
              AND (
                    (r.state = 'queued' AND o.state IN ('pending', 'leased'))
                 OR (r.state = 'delivered' AND o.state = 'delivered')
                 OR (
                        r.state = 'launching'
                    AND o.state = 'leased'
                    AND o.lease_expires_at <= NOW()
                 )
              )
            RETURNING o.request_id, o.last_error
            "#,
        )
        .fetch_all(&mut *tx)
        .await?;

        struct ExpiredRunEvent {
            tenant_id: String,
            instance_id: String,
            workflow_id: String,
            reason: String,
            run_label: Option<String>,
            created_at: DateTime<Utc>,
        }

        type ExpiredRequestRow = (String, String, String, Option<String>, DateTime<Utc>);

        let mut expired_events: Vec<ExpiredRunEvent> = Vec::new();
        let mut released_tenants: Vec<String> = Vec::new();
        for (request_id, reason) in &request_ids {
            let reason = reason
                .as_deref()
                .unwrap_or("execution_outbox_deadline_exceeded");
            let updated_req: Option<ExpiredRequestRow> = sqlx::query_as(&format!(
                "UPDATE execution_requests \
                         SET state = 'expired', terminal_reason = $2, {}, updated_at = NOW() \
                         WHERE request_id = $1 AND state IN ('queued', 'delivered', 'launching') \
                         RETURNING tenant_id, instance_id, workflow_id, run_label, created_at",
                child_outcome_set("$2")
            ))
            .bind(request_id)
            .bind(reason)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some((tenant_id, instance_id, workflow_id, run_label, created_at)) = updated_req
            {
                expired_events.push(ExpiredRunEvent {
                    tenant_id,
                    instance_id,
                    workflow_id,
                    reason: reason.to_string(),
                    run_label,
                    created_at,
                });
            }
            released_tenants.extend(release_admission_in_tx(&mut tx, *request_id, reason).await?);
        }

        tx.commit().await?;
        release_valkey_admission(released_tenants).await;
        if let Some(bus) = &self.live_bus {
            for ev in expired_events {
                let pool = self.pool.clone();
                let bus = bus.clone();
                let tenant_for_scope = ev.tenant_id.clone();
                scoped(tenant_for_scope, async move {
                    crate::api::services::live_events::publish_outbox_run_expired(
                        &pool,
                        bus.as_ref(),
                        &ev.tenant_id,
                        &ev.instance_id,
                        &ev.workflow_id,
                        &ev.reason,
                        ev.run_label,
                        ev.created_at,
                    )
                    .await;
                })
                .await;
            }
        }
        Ok(request_ids.len())
    }

    /// Recover a source handoff whose trigger worker died before Environment
    /// accepted the launch. The row returns to the relay rather than assuming
    /// the old Valkey PEL survived a broker restart; duplicate stream entries
    /// are safe because `instance_id` remains the Environment idempotency key.
    async fn recover_expired_launch_claims(&self) -> Result<usize, ExecutionOutboxError> {
        let mut tx = self.pool.begin().await?;
        let request_ids = sqlx::query_scalar::<_, Uuid>(
            r#"
            UPDATE execution_outbox AS outbox
            SET state = 'pending',
                available_at = NOW(),
                lease_owner = NULL,
                lease_expires_at = NULL,
                last_error = 'execution_launch_handoff_lease_expired',
                updated_at = NOW()
            FROM execution_requests AS request
            WHERE outbox.request_id = request.request_id
              AND request.state = 'launching'
              AND outbox.state = 'leased'
              AND outbox.lease_expires_at <= NOW()
              AND request.deadline_at > NOW()
            RETURNING outbox.request_id
            "#,
        )
        .fetch_all(&mut *tx)
        .await?;

        if !request_ids.is_empty() {
            sqlx::query(
                r#"
                UPDATE execution_requests
                SET state = 'queued', updated_at = NOW()
                WHERE request_id = ANY($1) AND state = 'launching'
                "#,
            )
            .bind(&request_ids)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(request_ids.len())
    }
}

/// Store a cancel intent on a child request; the first one stands.
async fn record_cancel_intent(
    tx: &mut Transaction<'_, Postgres>,
    request_id: Uuid,
    reason: &str,
    grace_ms: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        UPDATE execution_requests
        SET cancel_requested_at = COALESCE(cancel_requested_at, NOW()),
            cancel_reason = COALESCE(cancel_reason, $2),
            cancel_grace_ms = COALESCE(cancel_grace_ms, $3),
            updated_at = NOW()
        WHERE request_id = $1
        "#,
    )
    .bind(request_id)
    .bind(reason)
    .bind(grace_ms)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn find_by_idempotency_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: &str,
    idempotency_key: &str,
) -> Result<Option<ExistingRequest>, sqlx::Error> {
    sqlx::query_as::<_, ExistingRequest>(
        r#"
        SELECT request_id, instance_id, trigger_event->>'runLabel' AS run_label,
               start_fingerprint
        FROM execution_requests
        WHERE tenant_id = $1 AND idempotency_key = $2
        "#,
    )
    .bind(tenant_id)
    .bind(idempotency_key)
    .fetch_optional(&mut **tx)
    .await
}

/// Result of relaying one outbox row.
enum DeliveryOutcome {
    Delivered,
    Failed,
    /// Published, but the source record was already expired or cancelled.
    Lost,
}

/// How many outbox rows the relay publishes at once, from
/// `RUNTARA_OUTBOX_RELAY_CONCURRENCY` (default 4).
///
/// Delivering a row is one Valkey round-trip plus one PostgreSQL transaction.
/// Done strictly one row at a time, that latency -- not any saturated
/// resource -- is what capped the pipeline: the relay fed only about eight
/// concurrent executions while the runners sat idle well under their limit.
///
/// More is not better, and the curve is sharp. On a 14-vCPU / 4 GB benchmark
/// VM running one hot workflow, end-to-end throughput measured 439/s at 1,
/// **575/s at 4**, 503/s at 8, 555/s at 16 and 329/s at 64 -- past a handful of
/// in-flight publishes the added database contention costs more than the
/// pipelining wins, and 64 lands well below plain sequential delivery. The
/// default is deliberately near the low end of that curve; treat these numbers
/// as one rig's shape rather than a tuning table, and re-measure before moving
/// it on different hardware.
fn relay_delivery_concurrency() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("RUNTARA_OUTBOX_RELAY_CONCURRENCY")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|n| *n >= 1)
            .unwrap_or(4)
    })
}

/// Mark one durable reservation released, reporting the tenant it belonged to.
///
/// Deliberately does **not** touch the Valkey counter. This runs inside the
/// caller's transaction, and a decrement here would already have happened if
/// that transaction then rolled back, leaving the counter below the durable
/// rows and silently admitting past the bound. The caller decrements after its
/// commit instead, via [`release_valkey_admission`].
async fn release_admission_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    request_id: Uuid,
    reason: &str,
) -> Result<Option<String>, sqlx::Error> {
    let tenant_id = sqlx::query_scalar::<_, String>(
        r#"
        UPDATE execution_admission_reservations
        SET released_at = NOW(), release_reason = $2
        WHERE request_id = $1 AND released_at IS NULL
        RETURNING tenant_id
        "#,
    )
    .bind(request_id)
    .bind(reason)
    .fetch_optional(&mut **tx)
    .await?;

    let Some(tenant_id) = tenant_id else {
        return Ok(None);
    };

    if !crate::workers::admission_counter::is_enabled() {
        sqlx::query(
            r#"
            UPDATE execution_admission_tenants
            SET reserved_count = GREATEST(reserved_count - 1, 0), updated_at = NOW()
            WHERE tenant_id = $1
            "#,
        )
        .bind(&tenant_id)
        .execute(&mut **tx)
        .await?;
    }
    Ok(Some(tenant_id))
}

/// Hand released reservations back to the Valkey counter, after the durable
/// rows recording those releases have committed.
///
/// The rows are authoritative; this counter is the cache in front of them. A
/// failed decrement therefore only holds a slot until the next start reseeds
/// from those rows, so it warns rather than failing the caller's work.
async fn release_valkey_admission<I>(tenants: I)
where
    I: IntoIterator<Item = String>,
{
    if !crate::workers::admission_counter::is_enabled() {
        return;
    }
    for tenant_id in tenants {
        if let Err(error) = crate::workers::admission_counter::release(&tenant_id).await {
            warn!(
                tenant_id = %tenant_id,
                error = %error,
                "Failed to release Valkey admission reservation; counter reseeds on restart"
            );
        }
    }
}

async fn expire_request_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    request_id: Uuid,
) -> Result<Option<String>, sqlx::Error> {
    // A request still waiting for its first compile when the deadline hits
    // says so, rather than looking like a lost delivery.
    let reason = sqlx::query_scalar::<_, String>(
        r#"
        UPDATE execution_outbox
        SET state = 'expired',
            lease_owner = NULL,
            lease_expires_at = NULL,
            last_error = CASE WHEN last_error = 'workflow_not_compiled'
                              THEN 'launch_deadline_not_compiled'
                              ELSE 'execution_outbox_deadline_exceeded' END,
            updated_at = NOW()
        WHERE request_id = $1
          AND state IN ('pending', 'leased', 'delivered')
        RETURNING last_error
        "#,
    )
    .bind(request_id)
    .fetch_optional(&mut **tx)
    .await?
    .unwrap_or_else(|| "execution_outbox_deadline_exceeded".to_owned());
    sqlx::query(&format!(
        "UPDATE execution_requests \
         SET state = 'expired', terminal_reason = $2, {}, updated_at = NOW() \
         WHERE request_id = $1 AND state IN ('queued', 'delivered', 'launching')",
        child_outcome_set("$2")
    ))
    .bind(request_id)
    .bind(&reason)
    .execute(&mut **tx)
    .await?;
    release_admission_in_tx(tx, request_id, &reason).await
}

async fn reset_launch_handoff_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    request_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        UPDATE execution_outbox
        SET state = 'delivered',
            lease_owner = NULL,
            lease_expires_at = NULL,
            last_error = 'execution_launch_handoff_lease_expired',
            updated_at = NOW()
        WHERE request_id = $1 AND state = 'leased'
        "#,
    )
    .bind(request_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        r#"
        UPDATE execution_requests
        SET state = 'delivered', updated_at = NOW()
        WHERE request_id = $1 AND state = 'launching'
        "#,
    )
    .bind(request_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn deadline_from(now: DateTime<Utc>, duration: Duration) -> DateTime<Utc> {
    now + ChronoDuration::from_std(duration).unwrap_or_else(|_| ChronoDuration::days(1))
}

#[derive(Debug, FromRow)]
struct ClaimedOutbox {
    request_id: Uuid,
    tenant_id: String,
    trigger_event: Value,
}

#[derive(Debug, FromRow)]
struct LaunchHandoffRow {
    tenant_id: String,
    instance_id: String,
    request_state: String,
    outbox_state: String,
    deadline_elapsed: bool,
    lease_expired: bool,
}

#[derive(Debug, Clone, FromRow)]
struct ActiveAdmissionReservation {
    request_id: Uuid,
    tenant_id: String,
    instance_id: String,
}

/// Summary of one bounded admission-reconciliation pass.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AdmissionReconcileStats {
    pub inspected: usize,
    pub released: usize,
    pub unresolved: usize,
}

/// Repairs a missed launch lifecycle callback after a process crash.
///
/// The normal P0.1 lifecycle observer releases an admission reservation in
/// the same post-commit path that parks, expires, cancels, or terminalizes a
/// durable launch.  That observer is intentionally best-effort with respect
/// to this separate server database, so this bounded reconciler is the retry
/// mechanism: it only releases when Environment has already made the
/// instance suspended or terminal, and doing so is idempotent.
#[derive(Clone)]
pub struct ExecutionAdmissionReconciler {
    outbox: ExecutionOutbox,
    runtime_client: Arc<RuntimeClient>,
    config: ExecutionAdmissionReconcilerConfig,
    live_bus: Option<Arc<crate::valkey::live_bus::LiveEventBus>>,
}

/// Environment-to-server bridge for the durable launch lifecycle.
///
/// Environment invokes this only after it commits a parked, terminal,
/// cancelled, or expired launch transition. The server database remains a
/// separate transactional boundary, so failures are surfaced to Environment's
/// observer holder and retried by [`ExecutionAdmissionReconciler`].
type ObserverLiveState = (
    std::sync::Weak<dyn crate::engine::Engine>,
    Arc<crate::valkey::live_bus::LiveEventBus>,
    Arc<RuntimeClient>,
);

#[derive(Clone)]
pub struct ExecutionAdmissionLifecycleObserver {
    outbox: ExecutionOutbox,
    live: Arc<std::sync::OnceLock<ObserverLiveState>>,
}

impl ExecutionAdmissionLifecycleObserver {
    pub fn new(outbox: ExecutionOutbox) -> Self {
        Self {
            outbox,
            live: Arc::new(std::sync::OnceLock::new()),
        }
    }

    pub fn install_live(
        &self,
        engine: std::sync::Weak<dyn crate::engine::Engine>,
        bus: Arc<crate::valkey::live_bus::LiveEventBus>,
        runtime_client: Arc<RuntimeClient>,
    ) {
        let _ = self.live.set((engine, bus, runtime_client));
    }
}

#[async_trait::async_trait]
impl runtara_environment::launch_dispatcher::LaunchLifecycleObserver
    for ExecutionAdmissionLifecycleObserver
{
    async fn release_admission(
        &self,
        tenant_id: &str,
        instance_id: &str,
        reason: &str,
    ) -> Result<(), String> {
        let result = match self
            .outbox
            .release_admission_for_instance(tenant_id, instance_id, reason)
            .await
        {
            Ok(true) => {
                info!(
                    tenant_id,
                    instance_id,
                    reason,
                    "Released durable execution admission after Environment lifecycle transition"
                );
                Ok(())
            }
            Ok(false) => {
                // The reservation may belong to a legacy instance or have
                // been released by the reconciler first. Both are expected
                // idempotent outcomes, not observer failures.
                debug!(
                    tenant_id,
                    instance_id,
                    reason,
                    "No active durable execution admission remained for lifecycle transition"
                );
                Ok(())
            }
            Err(error) => Err(error.to_string()),
        };

        if result.is_ok()
            && let Some((engine_weak, bus, runtime_client)) = self.live.get()
        {
            let pool = self.outbox.pool.clone();
            let tenant = tenant_id.to_string();
            let instance = instance_id.to_string();
            let reason_owned = reason.to_string();
            let engine_arc = engine_weak.upgrade();
            let bus = bus.clone();
            let client = runtime_client.clone();
            tokio::spawn(async move {
                runtara_store_postgres::tenant_scope::scoped(tenant.clone(), async move {
                    crate::api::services::live_events::publish_run_lifecycle(
                        &pool,
                        Some(&client),
                        engine_arc.as_deref(),
                        &bus,
                        &tenant,
                        &instance,
                        false,
                    )
                    .await;
                    if matches!(reason_owned.as_str(), "cancelled" | "failed" | "expired") {
                        crate::api::services::live_events::publish_terminated_decisions_for_instance(
                            &pool,
                            Some(&client),
                            &bus,
                            &tenant,
                            &instance,
                        )
                        .await;
                    }
                })
                .await;
            });
        }

        result
    }
}

impl ExecutionAdmissionReconciler {
    pub fn new(outbox: ExecutionOutbox, runtime_client: Arc<RuntimeClient>) -> Self {
        Self::with_config(
            outbox,
            runtime_client,
            ExecutionAdmissionReconcilerConfig::default(),
        )
    }

    pub fn with_config(
        outbox: ExecutionOutbox,
        runtime_client: Arc<RuntimeClient>,
        config: ExecutionAdmissionReconcilerConfig,
    ) -> Self {
        Self {
            outbox,
            runtime_client,
            config,
            live_bus: None,
        }
    }

    pub fn with_live_bus(mut self, bus: Arc<crate::valkey::live_bus::LiveEventBus>) -> Self {
        self.live_bus = Some(bus);
        self
    }

    /// Inspect only unreleased, stream-delivered or Environment-accepted
    /// source reservations. Missing or transiently unreadable instances
    /// remain reserved: an undelivered launch must never be mistaken for a
    /// suspended one.
    pub async fn run_once(&self) -> Result<AdmissionReconcileStats, ExecutionOutboxError> {
        let reservations = self
            .outbox
            .unreleased_delivered_reservations(self.config.batch_size)
            .await?;
        let mut stats = AdmissionReconcileStats {
            inspected: reservations.len(),
            ..AdmissionReconcileStats::default()
        };

        for reservation in reservations {
            match self
                .runtime_client
                .get_instance_info(&reservation.instance_id)
                .await
            {
                Ok(info) => {
                    let status = info.status;
                    let waiting_for_label = info.waiting_for.is_some();
                    let Some(reason) = release_reason_for_instance(status, waiting_for_label)
                    else {
                        stats.unresolved += 1;
                        continue;
                    };

                    match self
                        .outbox
                        .release_admission(reservation.request_id, reason)
                        .await
                    {
                        Ok(true) => {
                            stats.released += 1;
                            info!(
                                request_id = %reservation.request_id,
                                tenant_id = %reservation.tenant_id,
                                instance_id = %reservation.instance_id,
                                status = status.as_str(),
                                reason,
                                "Reconciled durable execution admission reservation"
                            );
                            if let Some(bus) = &self.live_bus {
                                let pool = self.outbox.pool.clone();
                                let runtime_client = self.runtime_client.clone();
                                let bus = bus.clone();
                                let tenant_id = reservation.tenant_id.clone();
                                let instance_id = reservation.instance_id.clone();
                                scoped(tenant_id.clone(), async move {
                                    crate::api::services::live_events::publish_run_lifecycle(
                                        &pool,
                                        Some(&runtime_client),
                                        None,
                                        bus.as_ref(),
                                        &tenant_id,
                                        &instance_id,
                                        false,
                                    )
                                    .await;
                                })
                                .await;
                            }
                        }
                        Ok(false) => {
                            // The normal observer won the race. Its release is
                            // authoritative and the counter was decremented
                            // exactly once.
                        }
                        Err(error) => {
                            stats.unresolved += 1;
                            warn!(
                                request_id = %reservation.request_id,
                                tenant_id = %reservation.tenant_id,
                                instance_id = %reservation.instance_id,
                                error = %error,
                                "Failed to reconcile durable execution admission reservation"
                            );
                        }
                    }
                }
                Err(error) => {
                    stats.unresolved += 1;
                    warn!(
                        request_id = %reservation.request_id,
                        tenant_id = %reservation.tenant_id,
                        instance_id = %reservation.instance_id,
                        error = %error,
                        "Unable to inspect execution admission reservation; retaining it"
                    );
                }
            }
        }

        Ok(stats)
    }

    pub async fn run(self, shutdown: ShutdownSignal) {
        info!("Execution admission reconciler started");
        let mut interval = tokio::time::interval(self.config.interval);
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                _ = interval.tick() => {}
                _ = wait_for_shutdown(&shutdown) => {
                    info!("Execution admission reconciler stopping on shutdown");
                    return;
                }
            }
            if shutdown.is_shutting_down() {
                info!("Execution admission reconciler stopping on shutdown");
                return;
            }
            match self.run_once().await {
                Ok(stats) if stats.inspected > 0 => {
                    debug!(?stats, "Execution admission reconciliation pass completed");
                }
                Ok(_) => {}
                Err(error) => {
                    error!(error = %error, "Execution admission reconciliation pass failed");
                }
            }
        }
    }
}

fn release_reason_for_instance(
    status: InstanceStatus,
    waiting_for_label: bool,
) -> Option<&'static str> {
    if status == InstanceStatus::Pending && waiting_for_label {
        return Some("runtime_waiting_for_label");
    }
    release_reason_for_status(status)
}

fn release_reason_for_status(status: InstanceStatus) -> Option<&'static str> {
    match status {
        InstanceStatus::Suspended => Some("runtime_suspended"),
        InstanceStatus::Completed => Some("runtime_completed"),
        InstanceStatus::Failed => Some("runtime_failed"),
        InstanceStatus::Cancelled => Some("runtime_cancelled"),
        InstanceStatus::Unknown | InstanceStatus::Pending | InstanceStatus::Running => None,
    }
}

/// One relay pass, useful for observability and focused integration tests.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RelayRunStats {
    pub expired: usize,
    pub recovered: usize,
    pub claimed: usize,
    pub delivered: usize,
    pub failed: usize,
}

/// Relays durable outbox records into the existing Valkey trigger stream.
#[derive(Clone)]
pub struct ExecutionOutboxRelay {
    outbox: ExecutionOutbox,
    publisher: Arc<TriggerStreamPublisher>,
    worker_id: String,
}

impl ExecutionOutboxRelay {
    pub fn new(outbox: ExecutionOutbox, publisher: Arc<TriggerStreamPublisher>) -> Self {
        Self {
            outbox,
            publisher,
            worker_id: format!("execution-outbox-{}", Uuid::new_v4()),
        }
    }

    /// One full pass: expire overdue requests, recover expired launch
    /// claims, then claim and deliver a batch.
    pub async fn run_once(&self) -> Result<RelayRunStats, ExecutionOutboxError> {
        let expired = self.outbox.expire_due().await?;
        let recovered = self.outbox.recover_expired_launch_claims().await?;
        let mut stats = self.deliver_once().await?;
        stats.expired = expired;
        stats.recovered = recovered;
        Ok(stats)
    }

    /// Claim and deliver one batch, without the expiry and recovery sweeps.
    /// A wake runs only this: those sweeps join the outbox with every
    /// request, and nothing a new request does makes them due sooner, so
    /// they stay on the backstop poll.
    pub async fn deliver_once(&self) -> Result<RelayRunStats, ExecutionOutboxError> {
        let claimed = self.outbox.claim_batch(&self.worker_id).await?;
        let mut stats = RelayRunStats {
            claimed: claimed.len(),
            ..RelayRunStats::default()
        };

        // Deliver the batch concurrently. Each row is an independent Valkey
        // publish followed by its own durable mark, so the sequential form
        // paid one stream round-trip plus one Postgres transaction of latency
        // per row. That set the whole pipeline's ceiling at roughly
        // 1/(per-row latency) -- about 400/s here -- while leaving both the
        // database and the runners mostly idle. Rows address different
        // requests and the stream is unordered across them, so overlapping
        // them changes no ordering the consumer relies on.
        // Each row is one tenant's: row level security keeps its delivery's
        // database work to that tenant's rows.
        let results = futures::stream::iter(claimed)
            .map(|claim| scoped(claim.tenant_id.clone(), self.deliver_one(claim)))
            .buffer_unordered(relay_delivery_concurrency())
            .collect::<Vec<_>>()
            .await;
        for outcome in results {
            match outcome? {
                DeliveryOutcome::Delivered => stats.delivered += 1,
                DeliveryOutcome::Failed => stats.failed += 1,
                DeliveryOutcome::Lost => {}
            }
        }
        Ok(stats)
    }

    /// Publish one claimed row and record its durable delivery.
    async fn deliver_one(
        &self,
        claim: ClaimedOutbox,
    ) -> Result<DeliveryOutcome, ExecutionOutboxError> {
        let mut event = match serde_json::from_value::<TriggerEvent>(claim.trigger_event) {
            Ok(event) => event,
            Err(error) => {
                // The writer serializes the same type, so this represents data
                // corruption rather than a user payload failure. Keep the row
                // durable/retryable and surface it loudly instead of silently
                // dropping accepted work.
                let message = format!("failed to decode stored trigger event: {error}");
                error!(request_id = %claim.request_id, error = %error, "Execution outbox payload is invalid");
                self.outbox
                    .release_claim(claim.request_id, &self.worker_id, &message)
                    .await?;
                return Ok(DeliveryOutcome::Failed);
            }
        };
        event.request_id = Some(claim.request_id);

        match self
            .publisher
            .publish_with_request_id(&claim.tenant_id, &event, claim.request_id)
            .await
        {
            Ok(stream_id) => {
                match self
                    .outbox
                    .mark_delivered(claim.request_id, &self.worker_id, &stream_id)
                    .await?
                {
                    mark @ (DeliveryMark::Marked | DeliveryMark::AlreadyClaimed) => {
                        debug!(
                            request_id = %claim.request_id,
                            stream_id = %stream_id,
                            instance_id = %event.instance_id,
                            already_claimed = mark == DeliveryMark::AlreadyClaimed,
                            "Delivered durable execution request to trigger stream"
                        );
                        Ok(DeliveryOutcome::Delivered)
                    }
                    DeliveryMark::Lost => {
                        // The request was expired/cancelled while this relay
                        // was publishing. The stream consumer still
                        // deduplicates by instance ID, but do not claim
                        // success for an obsolete source record.
                        warn!(
                            request_id = %claim.request_id,
                            "Execution outbox delivery lost its lease or deadline before it could be marked"
                        );
                        Ok(DeliveryOutcome::Lost)
                    }
                }
            }
            Err(error) => {
                let message = error.to_string();
                warn!(
                    request_id = %claim.request_id,
                    tenant_id = %claim.tenant_id,
                    error = %message,
                    "Failed to relay execution outbox record; keeping it durable for retry"
                );
                self.outbox
                    .release_claim(claim.request_id, &self.worker_id, &message)
                    .await?;
                Ok(DeliveryOutcome::Failed)
            }
        }
    }

    pub async fn run(self, shutdown: ShutdownSignal) {
        let policy = self.outbox.policy();
        info!(
            worker_id = %self.worker_id,
            backstop_ms = policy.poll_interval.as_millis() as u64,
            "Execution outbox relay started (woken on enqueue, polling as backstop)"
        );
        let wake = self.outbox.relay_wake();
        let mut interval = tokio::time::interval(policy.poll_interval);
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);

        loop {
            let swept = tokio::select! {
                _ = wake.notified() => false,
                _ = interval.tick() => true,
                _ = wait_for_shutdown(&shutdown) => {
                    info!(worker_id = %self.worker_id, "Execution outbox relay stopping on shutdown");
                    return;
                }
            };
            if shutdown.is_shutting_down() {
                info!(worker_id = %self.worker_id, "Execution outbox relay stopping on shutdown");
                return;
            }
            // A full batch may have left more rows claimable: pass again at
            // once rather than waiting for the next wake or tick. Only the
            // backstop tick sweeps expiries and recoveries.
            let mut sweep = swept;
            loop {
                let pass = if std::mem::take(&mut sweep) {
                    self.run_once().await
                } else {
                    self.deliver_once().await
                };
                match pass {
                    Ok(stats) => {
                        if stats.claimed > 0 || stats.expired > 0 || stats.recovered > 0 {
                            debug!(?stats, "Execution outbox relay pass completed");
                        }
                        if stats.claimed < policy.batch_size || shutdown.is_shutting_down() {
                            break;
                        }
                    }
                    Err(error) => {
                        error!(error = %error, "Execution outbox relay pass failed");
                        break;
                    }
                }
            }
        }
    }
}

async fn wait_for_shutdown(shutdown: &ShutdownSignal) {
    loop {
        if shutdown.is_shutting_down() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_key_is_stable_and_namespaced() {
        assert_eq!(
            source_idempotency_key("cron", "trigger-1:1710000000000"),
            "cron:trigger-1:1710000000000"
        );
        assert_ne!(
            source_idempotency_key("cron", "same"),
            source_idempotency_key("http-event", "same")
        );
    }

    #[test]
    fn policy_rejects_out_of_range_duration_values() {
        assert_eq!(
            duration_from_env(
                "unused",
                Duration::from_secs(30),
                Duration::from_secs(1),
                Duration::from_secs(60),
                1_000,
            ),
            Duration::from_secs(30)
        );
    }

    #[test]
    fn deadline_is_absolute_from_the_enqueue_instant() {
        let now = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        assert_eq!(
            deadline_from(now, Duration::from_secs(15)),
            DateTime::from_timestamp(1_700_000_015, 0).unwrap()
        );
    }

    #[test]
    fn reconciliation_releases_only_parked_or_terminal_instances() {
        assert_eq!(
            release_reason_for_status(InstanceStatus::Suspended),
            Some("runtime_suspended")
        );
        assert_eq!(
            release_reason_for_status(InstanceStatus::Completed),
            Some("runtime_completed")
        );
        assert_eq!(
            release_reason_for_status(InstanceStatus::Failed),
            Some("runtime_failed")
        );
        assert_eq!(
            release_reason_for_status(InstanceStatus::Cancelled),
            Some("runtime_cancelled")
        );
        for active in [
            InstanceStatus::Unknown,
            InstanceStatus::Pending,
            InstanceStatus::Running,
        ] {
            assert_eq!(release_reason_for_status(active), None);
            assert_eq!(release_reason_for_instance(active, false), None);
        }
        assert_eq!(
            release_reason_for_instance(InstanceStatus::Pending, true),
            Some("runtime_waiting_for_label")
        );
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn non_child_execution_request_persists_run_label() {
        let db = crate::test_db::server_db().await;
        let outbox = ExecutionOutbox::new(db.pool.clone());
        let tenant = format!("t-{}", Uuid::new_v4());
        let event = TriggerEvent::http_event(
            Uuid::new_v4().to_string(),
            tenant.clone(),
            "wf-1".to_string(),
            None,
            serde_json::json!({"data": {}, "variables": {}}),
            "trig-1".to_string(),
            "hook".to_string(),
            "POST".to_string(),
            vec![],
            false,
            Some("order-42".to_string()),
        );
        let idempotency_key = source_idempotency_key("http-event", &Uuid::new_v4().to_string());
        let enqueued = scoped(tenant.clone(), async {
            outbox.enqueue(&tenant, &event, &idempotency_key, 10).await
        })
        .await
        .expect("enqueue non-child event with run_label");

        let stored_label: Option<String> = scoped(tenant.clone(), async {
            sqlx::query_scalar("SELECT run_label FROM execution_requests WHERE request_id = $1")
                .bind(enqueued.request_id)
                .fetch_one(&db.pool)
                .await
        })
        .await
        .expect("read execution_requests.run_label");

        assert_eq!(stored_label.as_deref(), Some("order-42"));
    }
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Durable, generation-scoped launch scheduling.
//!
//! An [`Launch`] is deliberately separate from a Core instance: an instance
//! may survive many physical attempts as it parks and wakes, while a launch is
//! one bounded handoff to a runner.  The queue is the durable replacement for
//! waiting on a runner semaphore in a request, trigger, or wake task.

use std::{collections::HashMap, time::Duration};

use chrono::{DateTime, Utc};
use runtara_core::persistence::invocations::InvocationLease;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use thiserror::Error;

/// Stable failure detail written when a launch exceeds its queue deadline.
pub const LAUNCH_QUEUE_TIMEOUT: &str = "launch_queue_timeout";

/// Stable detail recorded when a dispatcher found the runner full.
pub const RUNNER_CAPACITY_UNAVAILABLE: &str = "runner_capacity_unavailable";

/// Stable detail recorded when no runner was here for the launch's tenant.
pub const NO_RUNNER_HERE: &str = "no_runner_here";

/// Stable detail recorded when a launch's workflow artifact is not in the
/// store: after a restore artifacts are rebuilt from their workflow versions
/// (the artifact store is not backed up), so the launch waits for that.
pub const WORKFLOW_ARTIFACT_MISSING: &str = "workflow_artifact_missing";

/// Stable detail recorded when bounded artifact/component preparation outlived
/// its dispatcher lease. The launch is retried from the durable queue rather
/// than leaving an unbounded compiler task associated with a runner permit.
pub const PREPARATION_TIMEOUT: &str = "preparation_timeout";

/// Stable detail recorded when every independent preparation worker is busy.
pub const PREPARATION_CAPACITY_UNAVAILABLE: &str = "preparation_capacity_unavailable";

/// Stable refusal detail for a trigger whose workflow already has active work.
pub const SINGLE_INSTANCE_ACTIVE: &str = "single_instance_active";

/// Reserved environment key used only while the embedded server hands a
/// single-instance trigger to Environment. The handler consumes it before the
/// environment is persisted for the guest.
pub const SINGLE_INSTANCE_LAUNCH_ENV: &str = "RUNTARA_SINGLE_INSTANCE_LAUNCH";

/// Reserved environment key carrying the workflow's `labelConcurrency`, set
/// by the engine from the definition it approved. Consumed like
/// [`SINGLE_INSTANCE_LAUNCH_ENV`].
pub const LABEL_CONCURRENCY_LAUNCH_ENV: &str = "RUNTARA_LABEL_CONCURRENCY_LAUNCH";

/// Reserved environment key carrying the workflow's `labelRequired`.
pub const LABEL_REQUIRED_LAUNCH_ENV: &str = "RUNTARA_LABEL_REQUIRED_LAUNCH";

/// Reserved environment key carrying the workflow's `carryStateForward`.
pub const CARRY_STATE_LAUNCH_ENV: &str = "RUNTARA_CARRY_STATE_LAUNCH";

/// Reserved environment key carrying the workflow's `keepLatestPerLabel`
/// (`true` or `false`); absent when the starter does not know it.
pub const KEEP_LATEST_LAUNCH_ENV: &str = "RUNTARA_KEEP_LATEST_LAUNCH";

const LAUNCH_COLUMNS: &str = "launch_id, instance_id, tenant_id, image_id, workflow_id, \
    single_instance, kind, state, \
    available_at, deadline_at, lease_owner, lease_expires_at, attempt_count, \
    last_error, created_at, updated_at";
const LAUNCH_RETURNING_COLUMNS: &str = "launch.launch_id, launch.instance_id, \
    launch.tenant_id, launch.image_id, launch.workflow_id, launch.single_instance, \
    launch.kind, launch.state, launch.available_at, \
    launch.deadline_at, launch.lease_owner, launch.lease_expires_at, launch.attempt_count, \
    launch.last_error, launch.created_at, launch.updated_at";

/// The source that requested a runner handoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchKind {
    /// A newly-created instance is starting for the first time.
    Start,
    /// A user explicitly resumed a parked instance.
    Resume,
    /// The durable wake scheduler resumed a due instance.
    Wake,
}

impl LaunchKind {
    /// Database spelling for this launch source.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Resume => "resume",
            Self::Wake => "wake",
        }
    }

    fn from_db(value: String) -> Result<Self, LaunchQueueError> {
        match value.as_str() {
            "start" => Ok(Self::Start),
            "resume" => Ok(Self::Resume),
            "wake" => Ok(Self::Wake),
            _ => Err(LaunchQueueError::UnknownStoredValue {
                field: "kind",
                value,
            }),
        }
    }
}

/// Durable state of one physical launch generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchState {
    /// A first launch waiting for its run label, which another run of the
    /// workflow holds (`labelConcurrency: queue`). It holds no launch slot
    /// and no deadline runs against it; it becomes [`Self::Queued`] when the
    /// label is free (migration `label_concurrency`).
    Waiting,
    /// The launch is durable and eligible for dispatcher claim at `available_at`.
    Queued,
    /// A dispatcher owns bounded artifact validation and component preparation.
    ///
    /// This state deliberately precedes a runner permit. A slow compiler or
    /// artifact read therefore consumes only the independent preparation pool,
    /// never a live guest slot.
    Preparing,
    /// One dispatcher owns a short, recoverable claim.
    Leased,
    /// The dispatcher has acquired capacity and is installing launch ownership.
    Starting,
    /// A runner has been handed the generation and the guest may execute.
    Running,
    /// The guest parked; this generation no longer prevents a future wake.
    Suspended,
    /// The guest completed successfully.
    Completed,
    /// The handoff or guest failed.
    Failed,
    /// Cancellation won before the guest began executing.
    Cancelled,
}

impl LaunchState {
    /// Database spelling for this state.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Queued => "queued",
            Self::Preparing => "preparing",
            Self::Leased => "leased",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Suspended => "suspended",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Every state a launch can be stored in.
    ///
    /// The database `CHECK` constraint lists the same set. They are checked
    /// against each other by a test rather than generated from one another,
    /// because a migration cannot be rewritten once committed: adding a state
    /// always needs a forward migration, and the test turns forgetting one into
    /// a failure here instead of a constraint violation on first insert.
    pub const ALL: &'static [Self] = &[
        Self::Waiting,
        Self::Queued,
        Self::Preparing,
        Self::Leased,
        Self::Starting,
        Self::Running,
        Self::Suspended,
        Self::Completed,
        Self::Failed,
        Self::Cancelled,
    ];

    /// States in which a generation still owns the instance's live launch slot.
    pub const ACTIVE: &'static [Self] = &[
        Self::Queued,
        Self::Preparing,
        Self::Leased,
        Self::Starting,
        Self::Running,
    ];

    /// States in which a durable queue row owns a non-terminal start,
    /// including `waiting` behind a held run label: startup pending-instance
    /// recovery and idempotent initial-claim replay must recognize all of them.
    pub const OWNED: &'static [Self] = &[
        Self::Waiting,
        Self::Queued,
        Self::Preparing,
        Self::Leased,
        Self::Starting,
        Self::Running,
    ];

    /// States a generation passes through before any runner has it, where
    /// cancelling is free: no guest exists, so the row terminalizes outright.
    pub const PRE_RUNNER: &'static [Self] = &[Self::Queued, Self::Preparing, Self::Leased];

    /// States in which a runner may already hold the generation, so
    /// cancellation goes through the start gate rather than the row.
    pub const LIVE: &'static [Self] = &[Self::Starting, Self::Running];

    /// States owned by a dispatcher's claim, and recoverable when it expires.
    pub const CLAIMED: &'static [Self] = &[Self::Preparing, Self::Leased, Self::Starting];

    /// A set rendered as a SQL literal list, for `state IN ({...})`.
    ///
    /// Deliberately interpolation rather than a bound `= ANY($n)`. These are
    /// compile-time constants, so there is nothing to inject, and the rendered
    /// text is byte-identical to the hand-written lists it replaces — which
    /// means the partial indexes these queries lean on keep the plans they had.
    /// Changing the shape to `ANY` would risk trading a duplicated list for a
    /// sequential scan on the claim path, the worse bargain of the two.
    pub fn sql_list(states: &[Self]) -> String {
        states
            .iter()
            .map(|state| format!("'{}'", state.as_str()))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Whether this generation still owns the instance's live launch slot.
    pub fn is_active(self) -> bool {
        Self::ACTIVE.contains(&self)
    }

    /// Whether this generation has stopped owning runner/start capacity.
    ///
    /// `Suspended` is terminal for the physical generation even though the
    /// durable instance is not terminal: a later wake creates a new launch.
    pub fn is_terminal(self) -> bool {
        !self.is_active()
    }

    fn from_db(value: String) -> Result<Self, LaunchQueueError> {
        match value.as_str() {
            "waiting" => Ok(Self::Waiting),
            "queued" => Ok(Self::Queued),
            "preparing" => Ok(Self::Preparing),
            "leased" => Ok(Self::Leased),
            "starting" => Ok(Self::Starting),
            "running" => Ok(Self::Running),
            "suspended" => Ok(Self::Suspended),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(LaunchQueueError::UnknownStoredValue {
                field: "state",
                value,
            }),
        }
    }
}

/// Workflow identity carried by a launch generation.
///
/// The scope is persisted for ordinary workflow starts too. That preserves the
/// existing workflow-wide behavior: a later `single_instance` trigger sees an
/// active launch created by another source, while parked history remains
/// lease-free.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowLaunchScope {
    /// Workflow whose active generations share this scope.
    pub workflow_id: String,
    /// Whether this logical execution must defer while the scope is active.
    pub single_instance: bool,
}

/// A generation promoted to `running`, with the root execution lease its
/// runner presents on every durable write.
#[derive(Debug, Clone)]
pub struct RunningLaunch {
    /// The promoted queue row.
    pub launch: Launch,
    /// Root lease claimed in the promotion transaction.
    pub root_lease: InvocationLease,
}

impl std::ops::Deref for RunningLaunch {
    type Target = Launch;

    fn deref(&self) -> &Launch {
        &self.launch
    }
}

/// One persisted launch generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    /// Stable idempotency key and generation identifier.
    pub launch_id: String,
    /// Durable Core instance being launched.
    pub instance_id: String,
    /// Tenant that owns the instance and its Environment.
    pub tenant_id: String,
    /// Immutable image selected for this generation.
    pub image_id: String,
    /// Optional durable workflow scope used for `single_instance` admission.
    pub workflow_scope: Option<WorkflowLaunchScope>,
    /// Source of the launch request.
    pub kind: LaunchKind,
    /// Current durable handoff state.
    pub state: LaunchState,
    /// Earliest database time at which a dispatcher may claim it.
    pub available_at: DateTime<Utc>,
    /// Absolute database-time queue deadline.
    pub deadline_at: DateTime<Utc>,
    /// Dispatcher that holds the short claim, if any.
    pub lease_owner: Option<String>,
    /// Time after which a dead dispatcher's claim is recoverable.
    pub lease_expires_at: Option<DateTime<Utc>>,
    /// Number of dispatcher claims made for this generation.
    pub attempt_count: i32,
    /// Most recent queue/launch error, if the generation failed.
    pub last_error: Option<String>,
    /// Time the durable generation was enqueued.
    pub created_at: DateTime<Utc>,
    /// Time this row last changed state or ownership.
    pub updated_at: DateTime<Utc>,
}

/// Data required to enqueue a physical launch.
#[derive(Debug, Clone)]
pub struct EnqueueRequest {
    /// Stable idempotency key for this attempt.
    pub launch_id: String,
    /// Existing durable Core instance to hand to a runner.
    pub instance_id: String,
    /// Tenant that owns the instance.
    pub tenant_id: String,
    /// The image the attempt runs: one the caller chose, or the one the run
    /// is bound to when the launch is queued.
    pub image: LaunchImage,
    /// Optional durable workflow scope for the generation.
    pub workflow_scope: Option<WorkflowLaunchScope>,
    /// Source of the request.
    pub kind: LaunchKind,
    /// Delay before the row becomes claimable, measured from database time.
    pub available_after: Duration,
    /// Maximum time the row may wait in the queue, measured from database time.
    pub queue_timeout: Duration,
    /// What a first start does when its run label is held by another run
    /// of the workflow. Only enforced with a workflow scope.
    pub label_concurrency: runtara_dsl::LabelConcurrency,
    /// Refuse a first start without a run label.
    pub label_required: bool,
    /// The workflow's `keepLatestPerLabel`, recorded for retention; `None`
    /// leaves what is recorded as it is.
    pub keep_latest: Option<bool>,
    /// The workflow's `carryStateForward`: the run starts with its label's
    /// latest state.
    pub carry_state: bool,
}

/// The image a launch runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchImage {
    /// This image, which must be the one the run is bound to. A first start
    /// binds the run to it.
    Exact(String),
    /// The image the run is bound to, read under the run's lock as the launch
    /// is queued. A wake or a resume takes this: a binding read before the
    /// lock may be gone by the time the launch is queued (a run moved to
    /// another version of its workflow), and launching it would fail the run.
    Bound,
}

impl From<String> for LaunchImage {
    fn from(image_id: String) -> Self {
        Self::Exact(image_id)
    }
}

impl From<&str> for LaunchImage {
    fn from(image_id: &str) -> Self {
        Self::Exact(image_id.to_owned())
    }
}

impl From<&String> for LaunchImage {
    fn from(image_id: &String) -> Self {
        Self::Exact(image_id.clone())
    }
}

/// Atomic initial-instance claim plus its first durable launch generation.
///
/// A first start must not insert an `instances` row in one transaction and a
/// queue row in another: a crash between those writes recreates the stranded
/// `pending` state this queue replaces.
#[derive(Debug, Clone)]
pub struct InitialLaunchRequest {
    /// Immutable optional execution reference, validated at start.
    pub run_label: Option<String>,
    /// The run that started this one through `control:start`. The parent
    /// must be a run of the same tenant, or the claim is refused.
    pub parent: Option<runtara_core::persistence::ParentLink>,

    /// The first physical launch generation. Its kind must be [`LaunchKind::Start`].
    pub launch: EnqueueRequest,
    /// Enriched input persisted on the durable Core instance.
    pub input: Option<Vec<u8>>,
    /// Optional custom environment persisted with the image binding.
    pub env: Option<HashMap<String, String>>,
    /// Bounded active-execution timeout persisted with the image binding.
    pub timeout_seconds: Option<i64>,
    /// The workflow's lifetime: the binding's `lifetime_deadline` is now plus this.
    pub lifetime_seconds: Option<i64>,
    /// The steps whose child checkpoint namespace another step of the run may
    /// share, read from the artifact's manifests; persisted on the instance so
    /// that collapsing a result keeps those namespaces. Unknown keeps them all.
    pub shared_child_steps: runtara_core::persistence::checkpoint_scope::SharedChildSteps,
    /// Optional within-tenant permission set persisted immutably on the
    /// instance (`None` = full tenant authority).
    pub permissions: Option<runtara_dsl::run_permissions::RunPermissions>,
}

/// What a run that waits for its run label waits for.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelWait {
    /// The label.
    pub label: String,
    /// The run holding it; `None` in the moment it is handed on.
    pub holder: Option<String>,
    /// Runs waiting for it that started before this one.
    pub ahead: u32,
}

/// Result of atomically claiming an initial instance and launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitialLaunchOutcome {
    /// A new Core instance, image binding, and queued launch were committed together.
    Enqueued(Launch),
    /// Another transaction already owns the instance's live launch generation.
    ExistingLaunch(Launch),
    /// A matching `single_instance` workflow already owns an active launch.
    ///
    /// No Core instance or image binding was committed for this refusal.
    SingleInstanceActive,
    /// The Core instance and image binding were committed, and its launch
    /// waits for the run label, which another run holds.
    Waiting(Launch),
    /// Refused: another run of the workflow holds the run label. Nothing
    /// was committed.
    LabelHeld {
        /// The label.
        label: String,
        /// The run holding it (or the oldest waiting for it).
        holder: String,
    },
    /// Refused: a run with this label has completed, and the workflow lets
    /// each label complete once. Nothing was committed.
    LabelUsed {
        /// The label.
        label: String,
    },
    /// Refused: the workflow requires a run label and the start has none.
    LabelRequired,
    /// The instance ID predates this request but has no live launch generation.
    ///
    /// Callers must inspect the existing durable instance rather than treating
    /// this as a successful start. This keeps an old malformed `pending` row
    /// visible instead of silently reporting it as queued.
    ExistingInstance,
}

impl EnqueueRequest {
    /// Build a launch that is claimable immediately.
    pub fn immediate(
        launch_id: impl Into<String>,
        instance_id: impl Into<String>,
        tenant_id: impl Into<String>,
        image: impl Into<LaunchImage>,
        kind: LaunchKind,
        queue_timeout: Duration,
    ) -> Self {
        Self {
            launch_id: launch_id.into(),
            instance_id: instance_id.into(),
            tenant_id: tenant_id.into(),
            image: image.into(),
            workflow_scope: None,
            kind,
            available_after: Duration::ZERO,
            queue_timeout,
            label_concurrency: runtara_dsl::LabelConcurrency::Allow,
            label_required: false,
            keep_latest: None,
            carry_state: false,
        }
    }

    /// Start the run with its label's latest state (`carryStateForward`).
    pub fn with_carry_state(mut self, carry_state: bool) -> Self {
        self.carry_state = carry_state;
        self
    }

    /// Record the workflow's `keepLatestPerLabel` with this first start.
    pub fn with_keep_latest(mut self, keep_latest: Option<bool>) -> Self {
        self.keep_latest = keep_latest;
        self
    }

    /// What a first start does with a run label another run holds, and
    /// whether it needs a label at all: the workflow's `labelConcurrency`
    /// and `labelRequired`.
    pub fn with_label_policy(
        mut self,
        label_concurrency: runtara_dsl::LabelConcurrency,
        label_required: bool,
    ) -> Self {
        self.label_concurrency = label_concurrency;
        self.label_required = label_required;
        self
    }

    /// Attach the workflow-wide scope for this logical execution.
    ///
    /// Empty identifiers are ignored so direct Environment callers without a
    /// workflow identity remain compatible rather than persisting a malformed
    /// scope. A single-instance flag therefore can never exist without a
    /// workflow key.
    pub fn with_workflow_scope(
        mut self,
        workflow_id: impl Into<String>,
        single_instance: bool,
    ) -> Self {
        let workflow_id = workflow_id.into();
        if !workflow_id.is_empty() {
            self.workflow_scope = Some(WorkflowLaunchScope {
                workflow_id,
                single_instance,
            });
        }
        self
    }
}

/// Result of an enqueue request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnqueueOutcome {
    /// This request inserted a new durable launch row.
    Enqueued(Launch),
    /// A row with this launch ID or another active generation already existed.
    Existing(Launch),
    /// A resume/wake inherited `single_instance` scope but another active
    /// generation became the workflow-wide winner first.
    SingleInstanceActive,
}

/// Result of a cancellation attempted before guest execution starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelOutcome {
    /// Cancellation transitioned a queued/leased generation and its instance,
    /// or returned an already-cancelled generation for an idempotent retry.
    Cancelled(Launch),
    /// A generation exists but has passed the cancellable queue states.
    TooLate(Launch),
    /// No launch with this generation ID exists.
    NotFound,
}

/// Failures while reading or transitioning durable launch state.
#[derive(Debug, Error)]
pub enum LaunchQueueError {
    /// The start reference failed exact-label validation.
    #[error("invalid run label: {0}")]
    InvalidRunLabel(String),
    /// A child's parent link is malformed or names no run of its tenant.
    #[error("invalid parent: {0}")]
    InvalidParent(String),
    /// A child whose never-launched outcome is already published: the
    /// published outcome stands and the child is never launched.
    #[error("child {instance_id} already has a published {outcome} outcome")]
    LaunchFenced {
        /// The fenced child.
        instance_id: String,
        /// The published outcome (`not_started` or `cancelled`).
        outcome: &'static str,
    },
    /// PostgreSQL rejected or could not complete a queue operation.
    #[error("launch queue database error: {0}")]
    Database(#[from] sqlx::Error),
    /// A duration cannot be represented by PostgreSQL's microsecond interval.
    #[error("{field} is too large for the launch queue")]
    DurationOutOfRange {
        /// Name of the invalid duration field.
        field: &'static str,
    },
    /// A caller tried to create a lease with no recovery interval.
    #[error("lease duration must be greater than zero")]
    ZeroLeaseDuration,
    /// A database row did not satisfy the queue's closed state machine.
    #[error("unknown stored {field} value {value:?}")]
    UnknownStoredValue {
        /// Column holding an unknown value.
        field: &'static str,
        /// Unexpected stored spelling.
        value: String,
    },
    /// An enqueue conflict vanished before it could be observed or retried.
    #[error("launch enqueue conflicted repeatedly without a durable winner")]
    EnqueueConflictRetryExhausted,
    /// The request does not match the instance's durable image binding or
    /// its permitted pre-launch lifecycle state.
    #[error("launch {launch_id} does not match a launchable instance/image binding")]
    InvalidLaunchTarget {
        /// Generation the caller attempted to enqueue.
        launch_id: String,
    },
    /// A pause or lifecycle transition invalidated an already claimed wake.
    /// This is a benign refusal, not a reason to fail the logical instance.
    #[error("launch {launch_id} no longer has an eligible wake")]
    ObsoleteWake {
        /// Generation whose wake was invalidated before enqueue.
        launch_id: String,
    },
    /// An atomic first-launch request used a resume/wake kind.
    #[error("an initial instance claim must use a start launch")]
    InitialLaunchRequiresStart,
    /// The instance still had an active root execution lease when this
    /// generation tried to claim it.
    #[error("launch {launch_id} found its instance still owned by another execution")]
    RootLeaseHeld {
        /// Generation that could not claim the root lease.
        launch_id: String,
    },
    /// A queue transition found an instance outside its matching pre-start state.
    #[error("launch {launch_id} no longer has a cancellable instance")]
    InstanceNoLongerPreStart {
        /// Generation whose paired instance state was inconsistent.
        launch_id: String,
    },
    /// A parking transition found an instance that was no longer running.
    #[error("launch {launch_id} no longer has a running instance")]
    InstanceNoLongerRunning {
        /// Generation whose paired instance state was inconsistent.
        launch_id: String,
    },
    /// A caller tried to bypass the atomic queue/instance parking transition.
    #[error("suspension must use the paired launch/instance parking transaction")]
    SuspensionRequiresParkingTransaction,
    /// A caller asked to terminalize a state that is not terminal.
    #[error("{state:?} is not a terminal launch state")]
    NonTerminalCompletion {
        /// Invalid requested state.
        state: LaunchState,
    },
    /// A stored launch claimed to be single-instance without a workflow key.
    #[error("single-instance launch {launch_id} has no workflow scope")]
    InvalidStoredWorkflowScope {
        /// Durable generation with the malformed scope.
        launch_id: String,
    },
}

/// PostgreSQL repository for [`Launch`] rows.
///
/// This type does not call a runner.  A future dispatcher owns that side
/// effect; keeping this layer transaction-only is what makes lease recovery,
/// expiry, and cancellation safe across process restarts.
#[derive(Clone)]
pub struct LaunchRepository {
    pool: PgPool,
    metrics: Option<crate::pipeline_metrics::PipelineMetrics>,
}

/// A resume is the latest request: a pause still pending, one that missed the
/// run's park (the run was still running, or locked by its park), is spent
/// with it. Left pending, the resumed launch would apply it through its own
/// lease at its first checkpoint, and pause the run again. A pause after the
/// resume still wins; a cancel is never touched. Called with the instance row
/// locked, as the pause's own delivery locks it before its command.
async fn spend_pending_pause(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    instance_id: &str,
) -> Result<(), LaunchQueueError> {
    sqlx::query(
        "UPDATE pending_signals SET acknowledged_at = NOW() \
         WHERE instance_id = $1 AND signal_type = 'pause' AND acknowledged_at IS NULL",
    )
    .bind(instance_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The caller owns the launch row. Lock the root before deciding whether a
/// pause invalidated this wake or resume; queue cleanup must not fail a paused
/// execution.
///
/// The latest request wins. Enqueuing a resume stamps `wake_reason =
/// manual_resume` and an applied pause clears it, so a paused root (suspended
/// with no wake reason) under a resume generation means the pause came after
/// the resume, and the resume is discarded. A resume after the pause restamps
/// the reason and launches.
async fn discard_paused_wake(
    db: &mut sqlx::PgConnection,
    launch: &LaunchRow,
) -> Result<bool, sqlx::Error> {
    if !matches!(launch.kind.as_str(), "wake" | "resume") {
        return Ok(false);
    }
    let target: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT status::text, wake_reason FROM instances WHERE instance_id=$1 FOR UPDATE",
    )
    .bind(&launch.instance_id)
    .fetch_optional(&mut *db)
    .await?;
    if !target.is_some_and(|(status, reason)| status == "suspended" && reason.is_none()) {
        return Ok(false);
    }
    sqlx::query("UPDATE instance_launches SET state='suspended', lease_owner=NULL, lease_expires_at=NULL, start_gate_deadline_at=NULL, last_error='wake_invalidated', updated_at=NOW() WHERE launch_id=$1")
        .bind(&launch.launch_id).execute(db).await?;
    Ok(true)
}

impl LaunchRepository {
    /// Create a repository backed by the Environment/Core shared database.
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            metrics: crate::pipeline_metrics::PipelineMetrics::global().cloned(),
        }
    }

    fn committed(
        &self,
        row: LaunchRow,
        reason: &'static str,
        queue_outcome: Option<&'static str>,
    ) -> Result<Launch, LaunchQueueError> {
        let was_waiting = row.was_waiting;
        let launch = Launch::try_from(row)?;
        if let Some(metrics) = &self.metrics {
            if reason != "gate_confirmed" {
                metrics.transition(launch.state, reason, &launch.tenant_id);
            }
            let queue_outcome =
                queue_outcome.or_else(|| was_waiting.then_some(launch.state.as_str()));
            if let Some(outcome) = queue_outcome {
                metrics.queue_duration(
                    (launch.updated_at - launch.created_at)
                        .num_microseconds()
                        .unwrap_or(i64::MAX) as f64
                        / 1_000_000.0,
                    outcome,
                    &launch.tenant_id,
                );
            }
        }
        Ok(launch)
    }

    fn committed_batch(
        &self,
        rows: Vec<LaunchRow>,
        reason: &'static str,
        queue_outcome: Option<&'static str>,
    ) -> Result<Vec<Launch>, LaunchQueueError> {
        rows.into_iter()
            .map(|row| self.committed(row, reason, queue_outcome))
            .collect()
    }

    /// Read one durable generation by its idempotency key.
    pub async fn get(&self, launch_id: &str) -> Result<Option<Launch>, LaunchQueueError> {
        let query = format!("SELECT {LAUNCH_COLUMNS} FROM instance_launches WHERE launch_id = $1");
        sqlx::query_as::<_, LaunchRow>(&query)
            .bind(launch_id)
            .fetch_optional(&self.pool)
            .await?
            .map(Launch::try_from)
            .transpose()
    }

    /// Atomically create a pending Core instance, bind its image, and enqueue
    /// its first generation.
    ///
    /// The transaction is deliberately owned here instead of composing
    /// `claim_instance_with_image` with [`Self::enqueue`]. A process loss
    /// between those two calls would leave an image-bound `pending` instance
    /// with no queue row or launcher, which is exactly the capacity leak this
    /// queue is meant to remove.
    pub async fn claim_initial(
        &self,
        request: InitialLaunchRequest,
    ) -> Result<InitialLaunchOutcome, LaunchQueueError> {
        let run_label = runtara_dsl::run_label::normalize_run_label(request.run_label.as_deref())
            .map_err(LaunchQueueError::InvalidRunLabel)?;
        if request.launch.kind != LaunchKind::Start {
            return Err(LaunchQueueError::InitialLaunchRequiresStart);
        }
        // A first start binds the run: it names the image, it has none to
        // follow.
        let LaunchImage::Exact(image_id) = request.launch.image.clone() else {
            return Err(LaunchQueueError::InvalidLaunchTarget {
                launch_id: request.launch.launch_id,
            });
        };
        if request.launch.label_required && run_label.is_none() {
            return Ok(InitialLaunchOutcome::LabelRequired);
        }
        let available_after_us =
            duration_to_micros(request.launch.available_after, "available_after")?;
        let queue_timeout_us = duration_to_micros(request.launch.queue_timeout, "queue_timeout")?;
        let workflow_scope = request.launch.workflow_scope.clone();
        let env = request
            .env
            .filter(|values| !values.is_empty())
            .map(|values| serde_json::to_value(values).unwrap_or_default());
        let owned_states = LaunchState::sql_list(LaunchState::OWNED);
        let active = format!(
            r#"
            SELECT {LAUNCH_COLUMNS}
            FROM instance_launches
            WHERE instance_id = $1
              AND state IN ({owned_states})
            LIMIT 1
            "#
        );
        let insert_launch = format!(
            r#"
            INSERT INTO instance_launches (
                launch_id, instance_id, tenant_id, image_id, workflow_id,
                single_instance, kind, state,
                available_at, deadline_at, run_label, carry_state
            )
            SELECT
                $1, $2, $3, image_id, $5, $6, 'start', $10,
                NOW() + ($7 * INTERVAL '1 microsecond'),
                NOW() + ($8 * INTERVAL '1 microsecond'),
                $9, $11
            FROM images
            WHERE image_id = $4 AND tenant_id = $3
            RETURNING {LAUNCH_COLUMNS}
            "#
        );

        if let Some(parent) = &request.parent {
            parent
                .validate(&request.launch.instance_id)
                .map_err(|error| LaunchQueueError::InvalidParent(error.to_string()))?;
        }
        let mut tx = self.pool.begin().await?;
        // A child's launch and its external outcome exclude each other: under
        // the per-instance launch fence, a child whose `not_started` or
        // `cancelled` outcome is already published is never written.
        if request.parent.is_some() {
            runtara_store_postgres::fence::take_launch_fence(&mut tx, &request.launch.instance_id)
                .await?;
            if let Some(outcome) = runtara_store_postgres::fence::published_outcome(
                &mut tx,
                &request.launch.instance_id,
            )
            .await?
            {
                return Err(LaunchQueueError::LaunchFenced {
                    instance_id: request.launch.instance_id.clone(),
                    outcome: outcome.as_str(),
                });
            }
        }
        // A child is written only while a run of its own tenant holds the
        // parent id; the check and the claim are one statement.
        let permissions_json: Option<serde_json::Value> = request
            .permissions
            .as_ref()
            .filter(|perms| !perms.is_unrestricted())
            .map(serde_json::to_value)
            .transpose()
            .map_err(|error| {
                LaunchQueueError::Database(sqlx::Error::Protocol(format!(
                    "serialize instance permissions: {error}"
                )))
            })?;
        let claimed: Option<String> = sqlx::query_scalar(
            r#"
            INSERT INTO instances
                (instance_id, tenant_id, definition_version, status, created_at, input, run_label,
                 parent_instance_id, parent_close_policy, admitted_at, shared_child_steps, permissions)
            SELECT $1, $2, 1, 'pending', NOW(), $3, $4, $5, $6, $7, $8, $9
            WHERE $5::TEXT IS NULL OR EXISTS (
                SELECT 1 FROM instances AS parent
                WHERE parent.instance_id = $5 AND parent.tenant_id = $2
            )
            ON CONFLICT (instance_id) DO NOTHING
            RETURNING instance_id
            "#,
        )
        .bind(&request.launch.instance_id)
        .bind(&request.launch.tenant_id)
        .bind(request.input.as_deref())
        .bind(run_label.as_deref())
        .bind(request.parent.as_ref().map(|p| &p.parent_instance_id))
        .bind(request.parent.as_ref().map(|p| &p.parent_close_policy))
        .bind(request.parent.as_ref().map(|p| p.admitted_at))
        .bind(
            request
                .shared_child_steps
                .steps()
                .map(|steps| steps.iter().cloned().collect::<Vec<_>>()),
        )
        .bind(permissions_json)
        .fetch_optional(&mut *tx)
        .await?;

        if claimed.is_none() {
            let existing = sqlx::query_as::<_, LaunchRow>(&active)
                .bind(&request.launch.instance_id)
                .fetch_optional(&mut *tx)
                .await?;
            if existing.is_none() && request.parent.is_some() {
                let taken: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM instances WHERE instance_id = $1)",
                )
                .bind(&request.launch.instance_id)
                .fetch_one(&mut *tx)
                .await?;
                if !taken {
                    return Err(LaunchQueueError::InvalidParent(
                        "the parent is not a run of this tenant".into(),
                    ));
                }
            }
            tx.commit().await?;
            return match existing {
                Some(launch) => Ok(InitialLaunchOutcome::ExistingLaunch(launch.try_into()?)),
                None => Ok(InitialLaunchOutcome::ExistingInstance),
            };
        }

        // Every workflow-scoped start takes the same transaction advisory
        // lock, even if this particular source did not opt into
        // single_instance: that is what lets a guarded trigger see regular
        // active workflow work too. Only the guarded start needs it
        // exclusively, so ordinary starts take it shared and stay concurrent.
        if let Some(scope) = workflow_scope.as_ref() {
            acquire_workflow_scope_lock(
                &mut tx,
                &request.launch.tenant_id,
                &scope.workflow_id,
                scope.single_instance,
            )
            .await?;
            if scope.single_instance
                && has_active_workflow_launch(
                    &mut tx,
                    &request.launch.tenant_id,
                    &scope.workflow_id,
                )
                .await?
            {
                // Dropping the transaction rolls back the instance claim,
                // preventing an unowned pending row from surviving a skipped
                // trigger delivery.
                return Ok(InitialLaunchOutcome::SingleInstanceActive);
            }
        }

        // Whether retention keeps each label's latest run of the workflow,
        // as the starter says: written only when it changes (steady-state
        // starts take no write lock on `workflow_retention`).
        if let (Some(keep), Some(scope)) = (request.launch.keep_latest, workflow_scope.as_ref()) {
            sqlx::query(
                r#"
                INSERT INTO workflow_retention (tenant_id, workflow_id, keep_latest_per_label)
                SELECT $1, $2, $3
                WHERE (
                    $3 AND NOT EXISTS (
                        SELECT 1 FROM workflow_retention
                        WHERE tenant_id = $1 AND workflow_id = $2 AND keep_latest_per_label
                    )
                ) OR (
                    NOT $3 AND EXISTS (
                        SELECT 1 FROM workflow_retention
                        WHERE tenant_id = $1 AND workflow_id = $2 AND keep_latest_per_label
                    )
                )
                ON CONFLICT (tenant_id, workflow_id) DO UPDATE
                   SET keep_latest_per_label = EXCLUDED.keep_latest_per_label,
                       updated_at = NOW()
                 WHERE workflow_retention.keep_latest_per_label
                       IS DISTINCT FROM EXCLUDED.keep_latest_per_label
                "#,
            )
            .bind(&request.launch.tenant_id)
            .bind(&scope.workflow_id)
            .bind(keep)
            .execute(&mut *tx)
            .await?;
        }

        // A label held by another run of the workflow, from its start until
        // it ends: decided under the label's lock, which the trigger that
        // lets the next run have the label takes too (`label_released`).
        let mut waiting = false;
        if let (Some(label), Some(scope)) = (run_label.as_deref(), workflow_scope.as_ref())
            && request.launch.label_concurrency != runtara_dsl::LabelConcurrency::Allow
        {
            let tenant = &request.launch.tenant_id;
            sqlx::query("SELECT runtara_label_lock($1, $2, $3)")
                .bind(tenant)
                .bind(&scope.workflow_id)
                .bind(label)
                .execute(&mut *tx)
                .await?;
            if request.launch.label_concurrency == runtara_dsl::LabelConcurrency::Once
                && label_completed(&mut tx, tenant, &scope.workflow_id, label).await?
            {
                return Ok(InitialLaunchOutcome::LabelUsed {
                    label: label.to_owned(),
                });
            }
            if let Some(holder) = label_holder(
                &mut tx,
                tenant,
                &scope.workflow_id,
                label,
                &request.launch.instance_id,
            )
            .await?
            {
                // A descendant waiting for an ancestor's label would wait
                // forever: it is refused instead.
                let ancestor_holder = match &request.parent {
                    Some(parent) => {
                        ancestor_label_holder(
                            &mut tx,
                            tenant,
                            &scope.workflow_id,
                            label,
                            &parent.parent_instance_id,
                        )
                        .await?
                    }
                    None => None,
                };
                if request.launch.label_concurrency == runtara_dsl::LabelConcurrency::Queue
                    && ancestor_holder.is_none()
                {
                    waiting = true;
                } else {
                    return Ok(InitialLaunchOutcome::LabelHeld {
                        label: label.to_owned(),
                        holder: ancestor_holder.unwrap_or(holder),
                    });
                }
            }
        }

        // Insert the launch row first (verifying the image belongs to the same
        // tenant) so that binding `instance_images` next sees `state = 'waiting'`
        // in `run_keys_on_image` and does not displace the active holder in
        // `run_keys` while this run is still waiting.
        let launch = sqlx::query_as::<_, LaunchRow>(&insert_launch)
            .bind(&request.launch.launch_id)
            .bind(&request.launch.instance_id)
            .bind(&request.launch.tenant_id)
            .bind(&image_id)
            .bind(workflow_scope.as_ref().map(|scope| &scope.workflow_id))
            .bind(
                workflow_scope
                    .as_ref()
                    .is_some_and(|scope| scope.single_instance),
            )
            .bind(available_after_us)
            .bind(queue_timeout_us)
            .bind(run_label.as_deref())
            .bind(if waiting { "waiting" } else { "queued" })
            .bind(request.launch.carry_state)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(launch) = launch else {
            return Err(LaunchQueueError::InvalidLaunchTarget {
                launch_id: request.launch.launch_id,
            });
        };

        sqlx::query(
            r#"
            INSERT INTO instance_images
                (instance_id, image_id, tenant_id, env, timeout_seconds, created_at,
                 lifetime_deadline)
            VALUES ($1, $2, $3, $4, $5, NOW(),
                    NOW() + make_interval(secs => $6::double precision))
            "#,
        )
        .bind(&request.launch.instance_id)
        .bind(&image_id)
        .bind(&request.launch.tenant_id)
        .bind(env)
        .bind(request.timeout_seconds)
        .bind(request.lifetime_seconds)
        .execute(&mut *tx)
        .await?;
        // A run that starts now starts with its label's latest state; one
        // that waits gets it when it is let in (`label_released`).
        if request.launch.carry_state
            && !waiting
            && let (Some(label), Some(scope)) = (run_label.as_deref(), workflow_scope.as_ref())
        {
            carry_state(
                &mut tx,
                &request.launch.tenant_id,
                &scope.workflow_id,
                label,
                &request.launch.instance_id,
            )
            .await?;
        }
        tx.commit().await?;
        let launch = self.committed(launch, "enqueue", None)?;
        Ok(if waiting {
            InitialLaunchOutcome::Waiting(launch)
        } else {
            InitialLaunchOutcome::Enqueued(launch)
        })
    }

    /// Insert a durable row or return its existing idempotent/active winner.
    ///
    /// The insert locks the durable instance long enough to verify its tenant,
    /// image binding, and lifecycle state.  It never makes a queue row for an
    /// image-less or cross-tenant instance.  The partial unique index then
    /// makes distinct starts for one instance converge on one active
    /// generation.  The short retry handles the narrow race where that active
    /// winner became terminal immediately after a conflicting insert was
    /// observed.
    pub async fn enqueue(
        &self,
        request: EnqueueRequest,
    ) -> Result<EnqueueOutcome, LaunchQueueError> {
        let available_after_us = duration_to_micros(request.available_after, "available_after")?;
        let queue_timeout_us = duration_to_micros(request.queue_timeout, "queue_timeout")?;
        let insert = format!(
            r#"
            INSERT INTO instance_launches (
                launch_id, instance_id, tenant_id, image_id, workflow_id,
                single_instance, kind, state,
                available_at, deadline_at, run_label
            )
            VALUES (
                $1, $2, $3, $4, $5, $6, $7, 'queued',
                NOW() + ($8 * INTERVAL '1 microsecond'),
                NOW() + ($9 * INTERVAL '1 microsecond'),
                (SELECT run_label FROM instances WHERE instance_id = $2)
            )
            ON CONFLICT DO NOTHING
            RETURNING {LAUNCH_COLUMNS}
            "#
        );

        let active_states = LaunchState::sql_list(LaunchState::ACTIVE);
        let active = format!(
            r#"
            SELECT {LAUNCH_COLUMNS}
            FROM instance_launches
            WHERE instance_id = $1
              AND state IN ({active_states})
            LIMIT 1
            "#
        );

        for _ in 0..3 {
            if let Some(existing) = self.get(&request.launch_id).await? {
                return Ok(EnqueueOutcome::Existing(existing));
            }

            let mut tx = self.pool.begin().await?;
            let target: Option<(String, String, Option<String>)> = sqlx::query_as(
                r#"
                SELECT tenant_id, status::TEXT, wake_reason
                FROM instances
                WHERE instance_id = $1
                FOR UPDATE
                "#,
            )
            .bind(&request.instance_id)
            .fetch_optional(&mut *tx)
            .await?;

            let Some((tenant_id, status, wake_reason)) = target else {
                return Err(LaunchQueueError::InvalidLaunchTarget {
                    launch_id: request.launch_id.clone(),
                });
            };

            if request.kind == LaunchKind::Wake && (status != "suspended" || wake_reason.is_none())
            {
                return Err(LaunchQueueError::ObsoleteWake {
                    launch_id: request.launch_id.clone(),
                });
            }

            // The image, under the run's lock. The binding changes only under
            // this lock (`instances` row first, then `instance_images`), so a
            // `Bound` launch runs the image the run is bound to now, and an
            // `Exact` one is checked against it below.
            let image_id = match &request.image {
                LaunchImage::Exact(image_id) => image_id.clone(),
                LaunchImage::Bound => {
                    let bound: Option<String> = sqlx::query_scalar(
                        "SELECT image_id FROM instance_images WHERE instance_id = $1",
                    )
                    .bind(&request.instance_id)
                    .fetch_optional(&mut *tx)
                    .await?;
                    let Some(bound) = bound else {
                        return Err(LaunchQueueError::InvalidLaunchTarget {
                            launch_id: request.launch_id.clone(),
                        });
                    };
                    bound
                }
            };

            if let Some(existing) = sqlx::query_as::<_, LaunchRow>(&active)
                .bind(&request.instance_id)
                .fetch_optional(&mut *tx)
                .await?
            {
                if request.kind == LaunchKind::Resume
                    && existing.kind == "wake"
                    && matches!(
                        existing.state.as_str(),
                        "queued" | "preparing" | "leased" | "starting"
                    )
                {
                    if tenant_id != request.tenant_id
                        || status != "suspended"
                        || existing.image_id != image_id
                    {
                        return Err(LaunchQueueError::InvalidLaunchTarget {
                            launch_id: request.launch_id.clone(),
                        });
                    }
                    // A paused queued wake may still own the launch slot. An
                    // explicit resume authorizes that handoff; merely returning
                    // Existing would lose the user's resume to the pause guard.
                    sqlx::query("UPDATE instances SET wake_reason='manual_resume', sleep_until=NULL WHERE instance_id=$1")
                        .bind(&request.instance_id).execute(&mut *tx).await?;
                    spend_pending_pause(&mut tx, &request.instance_id).await?;
                }
                tx.commit().await?;
                return Ok(EnqueueOutcome::Existing(existing.try_into()?));
            }

            let expected_status = match request.kind {
                LaunchKind::Start => "pending",
                LaunchKind::Resume | LaunchKind::Wake => "suspended",
            };
            let image_is_bound: bool = sqlx::query_scalar(
                r#"
                SELECT EXISTS(
                    SELECT 1
                    FROM instance_images AS binding
                    JOIN images ON images.image_id = binding.image_id
                    WHERE binding.instance_id = $1
                      AND binding.image_id = $2
                      AND binding.tenant_id = $3
                      AND images.tenant_id = $3
                )
                "#,
            )
            .bind(&request.instance_id)
            .bind(&image_id)
            .bind(&request.tenant_id)
            .fetch_one(&mut *tx)
            .await?;
            if tenant_id != request.tenant_id || status != expected_status || !image_is_bound {
                return Err(LaunchQueueError::InvalidLaunchTarget {
                    launch_id: request.launch_id.clone(),
                });
            }

            // Resume and wake generations inherit their scope from the
            // logical instance's earlier launches. A parked instance has no
            // active row/lease, but its next generation must still compete
            // with a concurrently arriving single-instance trigger.
            let historical_scope = sqlx::query_as::<_, WorkflowScopeRow>(
                r#"
                SELECT workflow_id, single_instance
                FROM instance_launches
                WHERE instance_id = $1
                  AND workflow_id IS NOT NULL
                ORDER BY created_at DESC, launch_id DESC
                LIMIT 1
                "#,
            )
            .bind(&request.instance_id)
            .fetch_optional(&mut *tx)
            .await?
            .map(WorkflowLaunchScope::try_from)
            .transpose()?;
            let workflow_scope = match request.kind {
                LaunchKind::Start => request.workflow_scope.clone().or(historical_scope),
                LaunchKind::Resume | LaunchKind::Wake => {
                    historical_scope.or(request.workflow_scope.clone())
                }
            };

            if let Some(scope) = workflow_scope.as_ref() {
                acquire_workflow_scope_lock(
                    &mut tx,
                    &request.tenant_id,
                    &scope.workflow_id,
                    scope.single_instance,
                )
                .await?;
                if scope.single_instance
                    && has_active_workflow_launch(&mut tx, &request.tenant_id, &scope.workflow_id)
                        .await?
                {
                    tx.commit().await?;
                    return Ok(EnqueueOutcome::SingleInstanceActive);
                }
            }

            if let Some(row) = sqlx::query_as::<_, LaunchRow>(&insert)
                .bind(&request.launch_id)
                .bind(&request.instance_id)
                .bind(&request.tenant_id)
                .bind(&image_id)
                .bind(workflow_scope.as_ref().map(|scope| &scope.workflow_id))
                .bind(
                    workflow_scope
                        .as_ref()
                        .is_some_and(|scope| scope.single_instance),
                )
                .bind(request.kind.as_str())
                .bind(available_after_us)
                .bind(queue_timeout_us)
                .fetch_optional(&mut *tx)
                .await?
            {
                if matches!(request.kind, LaunchKind::Resume | LaunchKind::Wake) {
                    let reason = (request.kind == LaunchKind::Resume).then_some(
                        runtara_store_postgres::encoding::wake_reason_to_str(
                            runtara_core::domain::WakeReason::ManualResume,
                        ),
                    );
                    sqlx::query("UPDATE instances SET wake_reason = COALESCE($2, wake_reason), sleep_until = NULL WHERE instance_id = $1")
                        .bind(&request.instance_id)
                        .bind(reason)
                        .execute(&mut *tx)
                        .await?;
                }
                if request.kind == LaunchKind::Resume {
                    spend_pending_pause(&mut tx, &request.instance_id).await?;
                }
                tx.commit().await?;
                return Ok(EnqueueOutcome::Enqueued(
                    self.committed(row, "enqueue", None)?,
                ));
            }

            if let Some(existing) = sqlx::query_as::<_, LaunchRow>(&active)
                .bind(&request.instance_id)
                .fetch_optional(&mut *tx)
                .await?
            {
                tx.commit().await?;
                return Ok(EnqueueOutcome::Existing(existing.try_into()?));
            }

            tx.commit().await?;
            tokio::task::yield_now().await;
        }

        Err(LaunchQueueError::EnqueueConflictRetryExhausted)
    }

    /// Read the one live launch generation for an instance, if it has one.
    ///
    /// This is used by cancellation paths that receive an instance ID rather
    /// than a generation ID. The partial unique index makes the result
    /// unambiguous.
    pub async fn get_active_for_instance(
        &self,
        instance_id: &str,
    ) -> Result<Option<Launch>, LaunchQueueError> {
        let active_states = LaunchState::sql_list(LaunchState::ACTIVE);
        let query = format!(
            r#"
            SELECT {LAUNCH_COLUMNS}
            FROM instance_launches
            WHERE instance_id = $1
              AND state IN ({active_states})
            LIMIT 1
            "#
        );
        sqlx::query_as::<_, LaunchRow>(&query)
            .bind(instance_id)
            .fetch_optional(&self.pool)
            .await?
            .map(Launch::try_from)
            .transpose()
    }

    /// Reconcile active launch rows after their Core instance already parked
    /// or terminalized.
    ///
    /// Normal monitor and cancellation paths transition the Core instance and
    /// launch generation together. If the host dies after Core records the
    /// outcome but before the generation is released, this bounded scan makes
    /// the durable Core state authoritative again. A `suspended` instance is
    /// reconciled only from `running`: a queued/preparing/leased/starting resume or wake
    /// legitimately remains `suspended` until the start gate opens.
    pub async fn reconcile_released_instances(
        &self,
        limit: usize,
    ) -> Result<Vec<Launch>, LaunchQueueError> {
        self.reconcile_released(limit, None).await
    }

    /// Release a finished generation before an explicit resume can mistake it
    /// for an already queued relaunch. Starting/queued generations stay active.
    pub async fn reconcile_released_instance(
        &self,
        instance_id: &str,
    ) -> Result<Vec<Launch>, LaunchQueueError> {
        self.reconcile_released(1, Some(instance_id)).await
    }

    async fn reconcile_released(
        &self,
        limit: usize,
        instance_id: Option<&str>,
    ) -> Result<Vec<Launch>, LaunchQueueError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let active_states = LaunchState::sql_list(LaunchState::ACTIVE);
        let query = format!(
            r#"
            WITH candidates AS (
                SELECT launch.launch_id, core_instance.status::TEXT AS instance_status,
                    (launch.state IN ('queued', 'preparing', 'leased', 'starting') OR launch.start_gate_deadline_at IS NOT NULL) AS was_waiting
                FROM instance_launches AS launch
                JOIN instances AS core_instance
                  ON core_instance.instance_id = launch.instance_id
                 AND core_instance.tenant_id = launch.tenant_id
                WHERE ($2::TEXT IS NULL OR launch.instance_id = $2)
                  AND launch.state IN ({active_states})
                  AND (
                        core_instance.status IN ('completed', 'failed', 'cancelled')
                        OR (
                            core_instance.status = 'suspended'
                            AND launch.state = 'running'
                        )
                  )
                ORDER BY launch.updated_at, launch.launch_id
                FOR UPDATE OF launch SKIP LOCKED
                LIMIT $1
            )
            UPDATE instance_launches AS launch
            SET state = CASE candidates.instance_status
                    WHEN 'suspended' THEN 'suspended'
                    WHEN 'completed' THEN 'completed'
                    WHEN 'failed' THEN 'failed'
                    WHEN 'cancelled' THEN 'cancelled'
                END,
                lease_owner = NULL,
                lease_expires_at = NULL,
                start_gate_deadline_at = NULL,
                updated_at = NOW()
            FROM candidates
            WHERE launch.launch_id = candidates.launch_id
            RETURNING {LAUNCH_RETURNING_COLUMNS}, candidates.was_waiting
            "#
        );
        self.committed_batch(
            sqlx::query_as::<_, LaunchRow>(&query)
                .bind(limit)
                .bind(instance_id)
                .fetch_all(&self.pool)
                .await?,
            "reconcile",
            None,
        )
    }

    /// Claim a bounded ready batch for one dispatcher.
    ///
    /// Claims use database time and `FOR UPDATE SKIP LOCKED`, so concurrent
    /// dispatchers never wait on each other and an arbitrary host clock cannot
    /// change which deadline has passed.
    pub async fn claim_ready(
        &self,
        lease_owner: &str,
        lease_for: Duration,
        limit: usize,
    ) -> Result<Vec<Launch>, LaunchQueueError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        if lease_for.is_zero() {
            return Err(LaunchQueueError::ZeroLeaseDuration);
        }
        let lease_us = duration_to_micros(lease_for, "lease_for")?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let query = format!(
            r#"
            WITH claimable AS (
                SELECT launch_id
                FROM instance_launches
                WHERE state = 'queued'
                  AND available_at <= NOW()
                  AND deadline_at > NOW()
                ORDER BY available_at, created_at, launch_id
                FOR UPDATE SKIP LOCKED
                LIMIT $3
            )
            UPDATE instance_launches AS launch
            SET state = 'leased',
                lease_owner = $1,
                lease_expires_at = NOW() + ($2 * INTERVAL '1 microsecond'),
                attempt_count = launch.attempt_count + 1,
                updated_at = NOW()
            FROM claimable
            WHERE launch.launch_id = claimable.launch_id
            RETURNING {LAUNCH_RETURNING_COLUMNS}
            "#
        );
        self.committed_batch(
            sqlx::query_as::<_, LaunchRow>(&query)
                .bind(lease_owner)
                .bind(lease_us)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?,
            "claim",
            None,
        )
    }

    /// Claim ready launches for bounded pre-run preparation.
    ///
    /// A preparation claim never holds a guest/run permit. It owns only a
    /// short durable lease and the runner's independently bounded preparation
    /// slot, so compiling a malformed or slow component cannot fill the live
    /// execution pool. Like ordinary claims, this is database-time based and
    /// uses `SKIP LOCKED` across dispatcher processes.
    pub async fn claim_ready_for_preparation(
        &self,
        lease_owner: &str,
        lease_for: Duration,
        limit: usize,
    ) -> Result<Vec<Launch>, LaunchQueueError> {
        self.claim_ready_for_preparation_of(lease_owner, lease_for, limit, None)
            .await
    }

    /// [`Self::claim_ready_for_preparation`], of `tenants`' launches only when
    /// given: a process serving some tenants of a store that others share
    /// never launches another's runs.
    pub async fn claim_ready_for_preparation_of(
        &self,
        lease_owner: &str,
        lease_for: Duration,
        limit: usize,
        tenants: Option<&[String]>,
    ) -> Result<Vec<Launch>, LaunchQueueError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        if lease_for.is_zero() {
            return Err(LaunchQueueError::ZeroLeaseDuration);
        }
        let lease_us = duration_to_micros(lease_for, "preparation_lease_for")?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let query = format!(
            r#"
            WITH claimable AS (
                SELECT launch_id
                FROM instance_launches
                WHERE state = 'queued'
                  AND available_at <= NOW()
                  AND deadline_at > NOW()
                  AND ($4::text[] IS NULL OR tenant_id = ANY($4))
                ORDER BY available_at, created_at, launch_id
                FOR UPDATE SKIP LOCKED
                LIMIT $3
            )
            UPDATE instance_launches AS launch
            SET state = 'preparing',
                lease_owner = $1,
                lease_expires_at = NOW() + ($2 * INTERVAL '1 microsecond'),
                attempt_count = launch.attempt_count + 1,
                updated_at = NOW()
            FROM claimable
            WHERE launch.launch_id = claimable.launch_id
            RETURNING {LAUNCH_RETURNING_COLUMNS}
            "#
        );
        self.committed_batch(
            sqlx::query_as::<_, LaunchRow>(&query)
                .bind(lease_owner)
                .bind(lease_us)
                .bind(limit)
                .bind(tenants.map(<[String]>::to_vec))
                .fetch_all(&self.pool)
                .await?,
            "prepare",
            None,
        )
    }

    /// Return expired preparation claims to the ready queue.
    ///
    /// The background compile/read task may still be unwinding when this
    /// transition commits. Its killable child is reaped outside the parent
    /// preparation token, and a late task cannot promote because
    /// [`Self::promote_prepared`] fences on the claim incarnation as well as
    /// this owner and lease.
    pub async fn recover_expired_preparations(
        &self,
        retry_after: Duration,
        limit: usize,
    ) -> Result<Vec<Launch>, LaunchQueueError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let retry_after_us = duration_to_micros(retry_after, "preparation_retry_after")?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut tx = self.pool.begin().await?;
        let select = format!(
            r#"
            SELECT {LAUNCH_COLUMNS}
            FROM instance_launches
            WHERE state = 'preparing'
              AND lease_expires_at <= clock_timestamp()
              AND deadline_at > clock_timestamp()
            ORDER BY lease_expires_at, created_at, launch_id
            FOR UPDATE SKIP LOCKED
            LIMIT $1
            "#
        );
        let expired = sqlx::query_as::<_, LaunchRow>(&select)
            .bind(limit)
            .fetch_all(&mut *tx)
            .await?;
        if expired.is_empty() {
            tx.commit().await?;
            return Ok(Vec::new());
        }

        let ids: Vec<String> = expired.iter().map(|row| row.launch_id.clone()).collect();
        let update = format!(
            r#"
            UPDATE instance_launches
            SET state = 'queued',
                available_at = NOW() + ($2 * INTERVAL '1 microsecond'),
                lease_owner = NULL,
                lease_expires_at = NULL,
                start_gate_deadline_at = NULL,
                last_error = $3,
                updated_at = NOW()
            WHERE launch_id = ANY($1)
              AND state = 'preparing'
            RETURNING {LAUNCH_COLUMNS}
            "#
        );
        let recovered = sqlx::query_as::<_, LaunchRow>(&update)
            .bind(&ids)
            .bind(retry_after_us)
            .bind(PREPARATION_TIMEOUT)
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        self.committed_batch(recovered, "preparation_timeout", None)
    }

    /// Promote a completed preparation back to a short handoff lease.
    ///
    /// The caller still owns the `preparing` lease while it has an opaque
    /// prepared artifact. This one conditional update proves cancellation,
    /// expiry, or another dispatcher's recovery did not win before the
    /// runner can be asked for a guest permit. `preparation_attempt` is the
    /// claim incarnation returned by [`Self::claim_ready_for_preparation`];
    /// it prevents a late compiler from promoting a newer same-owner claim.
    pub async fn promote_prepared(
        &self,
        launch_id: &str,
        lease_owner: &str,
        preparation_attempt: i32,
        handoff_lease_for: Duration,
    ) -> Result<Option<Launch>, LaunchQueueError> {
        if handoff_lease_for.is_zero() {
            return Err(LaunchQueueError::ZeroLeaseDuration);
        }
        let handoff_lease_us = duration_to_micros(handoff_lease_for, "handoff_lease_for")?;
        let query = format!(
            r#"
            UPDATE instance_launches
            SET state = 'leased',
                lease_expires_at = NOW() + ($4 * INTERVAL '1 microsecond'),
                last_error = NULL,
                updated_at = NOW()
            WHERE launch_id = $1
              AND state = 'preparing'
              AND lease_owner = $2
              AND attempt_count = $3
              AND lease_expires_at > clock_timestamp()
              AND deadline_at > clock_timestamp()
            RETURNING {LAUNCH_COLUMNS}
            "#
        );
        sqlx::query_as::<_, LaunchRow>(&query)
            .bind(launch_id)
            .bind(lease_owner)
            .bind(preparation_attempt)
            .bind(handoff_lease_us)
            .fetch_optional(&self.pool)
            .await?
            .map(|row| self.committed(row, "prepared", None))
            .transpose()
    }

    /// [`Self::promote_prepared`] and [`Self::begin_start`] in one update: a
    /// completed preparation goes straight to `starting` behind its start
    /// gate, with a fresh handoff lease. The dispatcher does nothing durable
    /// between the two, so one conditional update fences the same races.
    pub async fn promote_to_start(
        &self,
        launch_id: &str,
        lease_owner: &str,
        preparation_attempt: i32,
        handoff_lease_for: Duration,
    ) -> Result<Option<Launch>, LaunchQueueError> {
        if handoff_lease_for.is_zero() {
            return Err(LaunchQueueError::ZeroLeaseDuration);
        }
        let handoff_lease_us = duration_to_micros(handoff_lease_for, "handoff_lease_for")?;
        let query = format!(
            r#"
            UPDATE instance_launches
            SET state = 'starting',
                lease_expires_at = NOW() + ($4 * INTERVAL '1 microsecond'),
                -- The start gate's rollout fence, as begin_start sets it.
                start_gate_deadline_at = NOW() + ($4 * INTERVAL '1 microsecond'),
                last_error = NULL,
                updated_at = NOW()
            WHERE launch_id = $1
              AND state = 'preparing'
              AND lease_owner = $2
              AND attempt_count = $3
              AND lease_expires_at > clock_timestamp()
              AND deadline_at > clock_timestamp()
            RETURNING {LAUNCH_COLUMNS}
            "#
        );
        sqlx::query_as::<_, LaunchRow>(&query)
            .bind(launch_id)
            .bind(lease_owner)
            .bind(preparation_attempt)
            .bind(handoff_lease_us)
            .fetch_optional(&self.pool)
            .await?
            .map(|row| self.committed(row, "start", None))
            .transpose()
    }

    /// Requeue bounded handoffs whose dispatcher died before it opened the
    /// generation's start gate.
    ///
    /// `starting` is now recoverable as well as `leased`, but only when the
    /// durable start-gate marker says this version created it. That rollout
    /// fence prevents a new binary from reclaiming an older version's
    /// `starting` row, whose guest may already be executing.
    pub async fn recover_expired_leases(
        &self,
        limit: usize,
    ) -> Result<Vec<Launch>, LaunchQueueError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut tx = self.pool.begin().await?;
        let select = format!(
            r#"
            SELECT {LAUNCH_COLUMNS}
            FROM instance_launches
            WHERE (
                    state = 'leased'
                    OR (state = 'starting' AND start_gate_deadline_at IS NOT NULL)
                )
              AND lease_expires_at <= clock_timestamp()
              AND deadline_at > clock_timestamp()
            ORDER BY lease_expires_at, created_at, launch_id
            FOR UPDATE SKIP LOCKED
            LIMIT $1
            "#
        );
        let leased = sqlx::query_as::<_, LaunchRow>(&select)
            .bind(limit)
            .fetch_all(&mut *tx)
            .await?;
        if leased.is_empty() {
            tx.commit().await?;
            return Ok(Vec::new());
        }

        let ids: Vec<String> = leased.iter().map(|row| row.launch_id.clone()).collect();
        let update = format!(
            r#"
            UPDATE instance_launches
            SET state = 'queued',
                available_at = NOW(),
                lease_owner = NULL,
                lease_expires_at = NULL,
                start_gate_deadline_at = NULL,
                updated_at = NOW()
            WHERE launch_id = ANY($1)
              AND (
                    state = 'leased'
                    OR (state = 'starting' AND start_gate_deadline_at IS NOT NULL)
                )
            RETURNING {LAUNCH_COLUMNS}
            "#
        );
        let recovered = sqlx::query_as::<_, LaunchRow>(&update)
            .bind(&ids)
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        self.committed_batch(recovered, "lease_expired", None)
    }

    /// Move one still-owned lease into the runner-installation phase.
    ///
    /// A dispatcher calls this after nonblocking capacity acquisition.  A
    /// cancellation that won while it was acquiring capacity changes the row
    /// first, so this conditional update returns `None` and the dispatcher
    /// must release the permit without starting a guest. The claim incarnation
    /// is also required so a stale same-owner dispatcher cannot advance a
    /// re-claimed generation.
    pub async fn begin_start(
        &self,
        launch_id: &str,
        lease_owner: &str,
        attempt_count: i32,
    ) -> Result<Option<Launch>, LaunchQueueError> {
        let query = format!(
            r#"
            UPDATE instance_launches
            SET state = 'starting',
                -- This durable marker is the rollout fence for recovery:
                -- only a start that was created behind a gate can be safely
                -- reclaimed or terminalized while it remains unconfirmed.
                start_gate_deadline_at = lease_expires_at,
                updated_at = NOW()
            WHERE launch_id = $1
              AND state = 'leased'
              AND lease_owner = $2
              AND attempt_count = $3
              AND lease_expires_at > clock_timestamp()
              AND deadline_at > clock_timestamp()
            RETURNING {LAUNCH_COLUMNS}
            "#
        );
        sqlx::query_as::<_, LaunchRow>(&query)
            .bind(launch_id)
            .bind(lease_owner)
            .bind(attempt_count)
            .fetch_optional(&self.pool)
            .await?
            .map(|row| self.committed(row, "start", None))
            .transpose()
    }

    /// Atomically promote a generation and its Core instance through the
    /// closed start gate.
    ///
    /// The dispatcher calls this only after the runner has accepted a closed
    /// gate and after it has durably registered that generation. Updating the
    /// queue row and Core lifecycle row in one transaction means no guest can
    /// observe execution while either side still says `pending`/`suspended`.
    ///
    /// The same transaction claims the instance's root execution lease for
    /// `root_owner`, the runner registration that will execute this
    /// generation. A run is therefore either `running` and owned, or neither:
    /// every durable write it makes later presents the returned lease, and a
    /// replacement execution's claim (which follows the trigger revoking this
    /// one when the row leaves `running`) supersedes it.
    pub async fn mark_running(
        &self,
        launch_id: &str,
        lease_owner: &str,
        attempt_count: i32,
        root_owner: &str,
    ) -> Result<Option<RunningLaunch>, LaunchQueueError> {
        self.mark_running_registered(launch_id, lease_owner, attempt_count, root_owner, None)
            .await
    }

    /// [`Self::mark_running`], registering the generation's runner handle
    /// (`registration`) in the same transaction: it is registered if and
    /// only if it was promoted. Until then its start gate is closed, and
    /// expires with the handoff lease that recovery reclaims.
    pub async fn mark_running_registered(
        &self,
        launch_id: &str,
        lease_owner: &str,
        attempt_count: i32,
        root_owner: &str,
        registration: Option<&crate::container_registry::ContainerInfo>,
    ) -> Result<Option<RunningLaunch>, LaunchQueueError> {
        let mut tx = self.pool.begin().await?;
        let query = format!(
            r#"
            UPDATE instance_launches
            SET state = 'running',
                updated_at = NOW()
            WHERE launch_id = $1
              AND state = 'starting'
              AND lease_owner = $2
              AND attempt_count = $3
              AND lease_expires_at > clock_timestamp()
              AND deadline_at > clock_timestamp()
            RETURNING {LAUNCH_COLUMNS}
            "#
        );
        let running = sqlx::query_as::<_, LaunchRow>(&query)
            .bind(launch_id)
            .bind(lease_owner)
            .bind(attempt_count)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(running) = running else {
            tx.commit().await?;
            return Ok(None);
        };

        if discard_paused_wake(&mut tx, &running).await? {
            tx.commit().await?;
            return Ok(None);
        }

        let expected_status = match running.kind.as_str() {
            "start" => "pending",
            "resume" | "wake" => "suspended",
            // `LaunchRow` is decoded by `LaunchKind` below, but preserve a
            // closed error path if the database ever contains a new spelling.
            _ => {
                return Err(LaunchQueueError::UnknownStoredValue {
                    field: "kind",
                    value: running.kind,
                });
            }
        };
        let promoted = sqlx::query(
            r#"
            UPDATE instances
            SET status = 'running',
                started_at = COALESCE(started_at, NOW()),
                finished_at = NULL,
                sleep_until = NULL,
                termination_reason = NULL
            WHERE instance_id = $1
              AND tenant_id = $2
              AND status = $3::instance_status
            "#,
        )
        .bind(&running.instance_id)
        .bind(&running.tenant_id)
        .bind(expected_status)
        .execute(&mut *tx)
        .await?;
        if promoted.rows_affected() != 1 {
            return Err(LaunchQueueError::InstanceNoLongerPreStart {
                launch_id: running.launch_id,
            });
        }
        // Leaving `running` revokes the previous execution's lease (the
        // instance status trigger), and this row was not running, so an
        // active lease here is an invariant breach. Refuse rather than
        // silently displace it.
        let epoch: Option<i64> = sqlx::query_scalar(
            r#"
            INSERT INTO invocation_root_leases (instance_id, owner, epoch, active)
            VALUES ($1, $2, 1, TRUE)
            ON CONFLICT (instance_id) DO UPDATE
            SET owner = EXCLUDED.owner,
                epoch = invocation_root_leases.epoch + 1,
                active = TRUE,
                released_by = NULL
            WHERE NOT invocation_root_leases.active
            RETURNING epoch
            "#,
        )
        .bind(&running.instance_id)
        .bind(root_owner)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(epoch) = epoch else {
            return Err(LaunchQueueError::RootLeaseHeld {
                launch_id: running.launch_id,
            });
        };
        let root_lease = InvocationLease {
            tenant_id: running.tenant_id.clone(),
            instance_id: running.instance_id.clone(),
            owner: root_owner.to_string(),
            epoch,
        };

        if let Some(registration) = registration {
            crate::container_registry::insert_registration(&mut tx, registration).await?;
        }
        tx.commit().await?;
        Ok(Some(RunningLaunch {
            launch: self.committed(running, "runner_handoff", None)?,
            root_lease,
        }))
    }

    /// Renew a live execution's existing lease after checking its exact
    /// dispatcher claim and physical registry handle. An expired owner cannot
    /// revive its right to execute, even if this query waited on a row lock.
    pub async fn renew_running_lease(
        &self,
        launch_id: &str,
        owner: &str,
        attempt_count: i32,
        handle_id: &str,
        duration: Duration,
    ) -> Result<bool, LaunchQueueError> {
        let duration_us = i64::try_from(duration.as_micros()).unwrap_or(i64::MAX);
        let result = sqlx::query(
            r#"
            WITH locked(launch_id) AS MATERIALIZED (
                SELECT launch_id FROM instance_launches WHERE launch_id = $1 FOR UPDATE
            ), checked(launch_id, checked_at) AS MATERIALIZED (
                SELECT launch_id, clock_timestamp() FROM locked
            )
            UPDATE instance_launches AS launch
            SET lease_expires_at = checked.checked_at + ($5 * INTERVAL '1 microsecond'),
                updated_at = checked.checked_at
            FROM checked
            WHERE launch.launch_id = checked.launch_id
              AND launch.state = 'running'
              AND launch.lease_owner = $2
              AND launch.attempt_count = $3
              AND launch.lease_expires_at > checked.checked_at
              AND EXISTS (
                  SELECT 1 FROM container_registry cr
                  WHERE cr.instance_id = launch.instance_id
                    AND cr.launch_id = launch.launch_id AND cr.container_id = $4
              )
            "#,
        )
        .bind(launch_id)
        .bind(owner)
        .bind(attempt_count)
        .bind(handle_id)
        .bind(duration_us)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Confirm that a `running` generation may open its in-memory start gate.
    ///
    /// The generation remains marked with its durable gate deadline after
    /// [`Self::mark_running`] so a process loss before guest work begins is
    /// still distinguishable from normal execution. This conditional update
    /// removes that recovery marker only while the same running incarnation is
    /// still within its gate deadline; the runner calls it at the component
    /// host's immediate pre-instantiation boundary.
    pub async fn confirm_gate_open(
        &self,
        launch_id: &str,
        attempt_count: i32,
    ) -> Result<Option<Launch>, LaunchQueueError> {
        let query = format!(
            r#"
            -- Materialize the row lock before reading a real timestamp.
            -- A plain UPDATE may evaluate its WHERE predicate while scanning,
            -- then wait on a concurrent row lock; that would preserve an
            -- already-expired timestamp value despite using the volatile
            -- clock. The second materialized CTE evaluates the timestamp only
            -- after the lock CTE completes, so the outer UPDATE cannot inspect
            -- either deadline until the row lock has been acquired.
            WITH locked(locked_launch_id) AS MATERIALIZED (
                SELECT locked_source.launch_id
                FROM instance_launches AS locked_source
                WHERE locked_source.launch_id = $1
                FOR UPDATE
            ), checked(locked_launch_id, checked_at) AS MATERIALIZED (
                SELECT locked.locked_launch_id, clock_timestamp()
                FROM locked
            )
            UPDATE instance_launches AS launch
            SET start_gate_deadline_at = NULL,
                updated_at = NOW()
            FROM checked
            WHERE launch.launch_id = checked.locked_launch_id
              AND launch.state = 'running'
              AND launch.attempt_count = $2
              AND launch.start_gate_deadline_at > checked.checked_at
              AND launch.deadline_at > checked.checked_at
            RETURNING {LAUNCH_COLUMNS}
            "#
        );
        sqlx::query_as::<_, LaunchRow>(&query)
            .bind(launch_id)
            .bind(attempt_count)
            .fetch_optional(&self.pool)
            .await?
            .map(|row| self.committed(row, "gate_confirmed", Some("started")))
            .transpose()
    }

    /// Read back an ambiguous start-gate confirmation by its exact durable
    /// incarnation.
    ///
    /// PostgreSQL can commit an `UPDATE` even when the caller loses the
    /// response.  The runner must distinguish that harmless transport failure
    /// from a confirmation that did not commit: only the former may enter
    /// guest code with a cleared marker.
    pub async fn is_gate_confirmed(
        &self,
        launch_id: &str,
        attempt_count: i32,
    ) -> Result<bool, LaunchQueueError> {
        let confirmed: Option<bool> = sqlx::query_scalar(
            r#"
            SELECT state = 'running'
               AND attempt_count = $2
               AND start_gate_deadline_at IS NULL
            FROM instance_launches
            WHERE launch_id = $1
            "#,
        )
        .bind(launch_id)
        .bind(attempt_count)
        .fetch_optional(&self.pool)
        .await?;
        Ok(confirmed.unwrap_or(false))
    }

    /// Fail a `running` generation which never crossed its durable start
    /// gate.
    ///
    /// This is deliberately fenced by `attempt_count`: a previous monitor
    /// must never terminalize an instance after lease recovery gave the same
    /// launch id to a new runner attempt. The queue and Core updates commit
    /// together, so the admission release observer runs only after both are
    /// durable.
    pub async fn fail_unconfirmed_running(
        &self,
        launch_id: &str,
        attempt_count: i32,
        error: &str,
    ) -> Result<Option<Launch>, LaunchQueueError> {
        let mut tx = self.pool.begin().await?;
        let query = format!(
            r#"
            UPDATE instance_launches
            SET state = 'failed',
                lease_owner = NULL,
                lease_expires_at = NULL,
                start_gate_deadline_at = NULL,
                last_error = $3,
                updated_at = NOW()
            WHERE launch_id = $1
              AND state = 'running'
              AND attempt_count = $2
              AND start_gate_deadline_at IS NOT NULL
            RETURNING {LAUNCH_COLUMNS}
            "#
        );
        let failed = sqlx::query_as::<_, LaunchRow>(&query)
            .bind(launch_id)
            .bind(attempt_count)
            .bind(error)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(failed) = failed else {
            tx.commit().await?;
            return Ok(None);
        };

        if discard_paused_wake(&mut tx, &failed).await? {
            tx.commit().await?;
            return Ok(None);
        }

        let updated = sqlx::query(
            r#"
            UPDATE instances
            SET status = 'failed',
                finished_at = NOW(),
                sleep_until = NULL,
                termination_reason = 'start_gate_failed',
                error = $2
            WHERE instance_id = $1
              AND status = 'running'
            "#,
        )
        .bind(&failed.instance_id)
        .bind(error)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(LaunchQueueError::InstanceNoLongerRunning {
                launch_id: failed.launch_id,
            });
        }

        tx.commit().await?;
        Ok(Some(self.committed(
            failed,
            "gate_failed",
            Some("failed"),
        )?))
    }

    /// Return a dispatcher-owned pre-run launch to the ready queue.
    ///
    /// This is deliberately narrower than a generic retry transition: it only
    /// accepts a still-owned lease or start handoff with the exact claimed
    /// incarnation. In particular, it cannot resurrect a generation after
    /// cancellation, recovery by the same dispatcher owner, or a terminal
    /// monitor result has won the race.
    pub async fn requeue_owned(
        &self,
        launch_id: &str,
        lease_owner: &str,
        attempt_count: i32,
        retry_after: Duration,
        last_error: Option<&str>,
    ) -> Result<Option<Launch>, LaunchQueueError> {
        let retry_after_us = duration_to_micros(retry_after, "retry_after")?;
        let claimed_states = LaunchState::sql_list(LaunchState::CLAIMED);
        let query = format!(
            r#"
            UPDATE instance_launches
            SET state = 'queued',
                available_at = NOW() + ($4 * INTERVAL '1 microsecond'),
                lease_owner = NULL,
                lease_expires_at = NULL,
                start_gate_deadline_at = NULL,
                last_error = $5,
                updated_at = NOW()
            WHERE launch_id = $1
              AND lease_owner = $2
              AND attempt_count = $3
              AND state IN ({claimed_states})
              AND lease_expires_at > clock_timestamp()
              AND deadline_at > clock_timestamp()
            RETURNING {LAUNCH_COLUMNS}
            "#
        );
        sqlx::query_as::<_, LaunchRow>(&query)
            .bind(launch_id)
            .bind(lease_owner)
            .bind(attempt_count)
            .bind(retry_after_us)
            .bind(last_error)
            .fetch_optional(&self.pool)
            .await?
            .map(|row| self.committed(row, requeue_reason(last_error), None))
            .transpose()
    }

    /// Fail a dispatcher-owned launch before a runner has accepted it.
    ///
    /// The queue and Core updates commit together. This is the counterpart to
    /// [`Self::cancel_before_start`]: a missing artifact, unsupported ABI, or
    /// other pre-run error must not leave an admission-consuming `pending` or
    /// `suspended` instance behind once its launch has been terminalized.
    pub async fn fail_before_runner(
        &self,
        launch_id: &str,
        lease_owner: &str,
        attempt_count: i32,
        error: &str,
    ) -> Result<Option<Launch>, LaunchQueueError> {
        let mut tx = self.pool.begin().await?;
        let claimed_states = LaunchState::sql_list(LaunchState::CLAIMED);
        let update = format!(
            r#"
            UPDATE instance_launches
            SET state = 'failed',
                lease_owner = NULL,
                lease_expires_at = NULL,
                start_gate_deadline_at = NULL,
                last_error = $4,
                updated_at = NOW()
            WHERE launch_id = $1
              AND lease_owner = $2
              AND attempt_count = $3
              AND state IN ({claimed_states})
              AND lease_expires_at > clock_timestamp()
              AND deadline_at > clock_timestamp()
            RETURNING {LAUNCH_COLUMNS}
            "#
        );
        let failed = sqlx::query_as::<_, LaunchRow>(&update)
            .bind(launch_id)
            .bind(lease_owner)
            .bind(attempt_count)
            .bind(error)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(failed) = failed else {
            tx.commit().await?;
            return Ok(None);
        };

        if discard_paused_wake(&mut tx, &failed).await? {
            tx.commit().await?;
            return Ok(None);
        }

        let updated = sqlx::query(
            r#"
            UPDATE instances
            SET status = 'failed',
                finished_at = NOW(),
                sleep_until = NULL,
                termination_reason = 'crashed',
                error = $2
            WHERE instance_id = $1
              AND status IN ('pending', 'suspended')
            "#,
        )
        .bind(&failed.instance_id)
        .bind(error)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(LaunchQueueError::InstanceNoLongerPreStart {
                launch_id: failed.launch_id,
            });
        }

        tx.commit().await?;
        Ok(Some(self.committed(
            failed,
            "preparation_failed",
            Some("failed"),
        )?))
    }

    /// Atomically release a running generation after its durable instance parks.
    ///
    /// This is intentionally terminal for the launch but not the instance,
    /// allowing a subsequent manual resume or wake to enqueue a new generation.
    pub async fn mark_suspended(
        &self,
        launch_id: &str,
    ) -> Result<Option<Launch>, LaunchQueueError> {
        let mut tx = self.pool.begin().await?;
        let live_states = LaunchState::sql_list(LaunchState::LIVE);
        let query = format!(
            r#"
            UPDATE instance_launches
            SET state = 'suspended',
                lease_owner = NULL,
                lease_expires_at = NULL,
                start_gate_deadline_at = NULL,
                updated_at = NOW()
            WHERE launch_id = $1
              AND state IN ({live_states})
            RETURNING {LAUNCH_COLUMNS}
            "#
        );
        let suspended = sqlx::query_as::<_, LaunchRow>(&query)
            .bind(launch_id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(suspended) = suspended else {
            tx.commit().await?;
            return Ok(None);
        };

        let updated = sqlx::query(
            r#"
            UPDATE instances
            SET status = 'suspended',
                finished_at = NULL
            WHERE instance_id = $1
              AND status IN ('running', 'suspended')
            "#,
        )
        .bind(&suspended.instance_id)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(LaunchQueueError::InstanceNoLongerRunning {
                launch_id: suspended.launch_id,
            });
        }

        tx.commit().await?;
        Ok(Some(self.committed(suspended, "park", None)?))
    }

    /// Mark an active generation terminal after runner ownership has stopped.
    pub async fn mark_terminal(
        &self,
        launch_id: &str,
        state: LaunchState,
        last_error: Option<&str>,
    ) -> Result<Option<Launch>, LaunchQueueError> {
        if state == LaunchState::Suspended {
            return Err(LaunchQueueError::SuspensionRequiresParkingTransaction);
        }
        if !state.is_terminal() {
            return Err(LaunchQueueError::NonTerminalCompletion { state });
        }
        let active_states = LaunchState::sql_list(LaunchState::ACTIVE);
        let query = format!(
            r#"
            WITH previous AS MATERIALIZED (
                SELECT launch_id,
                    (state IN ('queued', 'preparing', 'leased', 'starting') OR start_gate_deadline_at IS NOT NULL) AS was_waiting
                FROM instance_launches WHERE launch_id = $1 FOR UPDATE
            )
            UPDATE instance_launches AS launch
            SET state = $2,
                lease_owner = NULL,
                lease_expires_at = NULL,
                start_gate_deadline_at = NULL,
                last_error = $3,
                updated_at = NOW()
            FROM previous
            WHERE launch.launch_id = previous.launch_id
              AND launch.state IN ({active_states})
            RETURNING {LAUNCH_RETURNING_COLUMNS}, previous.was_waiting
            "#
        );
        sqlx::query_as::<_, LaunchRow>(&query)
            .bind(launch_id)
            .bind(state.as_str())
            .bind(last_error)
            .fetch_optional(&self.pool)
            .await?
            .map(|row| self.committed(row, "terminal", None))
            .transpose()
    }

    /// [`Self::mark_terminal`] on `db`: inside the caller's transaction.
    pub(crate) async fn mark_terminal_in(
        &self,
        db: &mut sqlx::PgConnection,
        launch_id: &str,
        state: LaunchState,
        last_error: Option<&str>,
    ) -> Result<Option<Launch>, LaunchQueueError> {
        if !state.is_terminal() || state == LaunchState::Suspended {
            return Err(LaunchQueueError::NonTerminalCompletion { state });
        }
        let active_states = LaunchState::sql_list(LaunchState::ACTIVE);
        let query = format!(
            r#"
            WITH previous AS MATERIALIZED (
                SELECT launch_id,
                    (state IN ('queued', 'preparing', 'leased', 'starting') OR start_gate_deadline_at IS NOT NULL) AS was_waiting
                FROM instance_launches WHERE launch_id = $1 FOR UPDATE
            )
            UPDATE instance_launches AS launch
            SET state = $2,
                lease_owner = NULL,
                lease_expires_at = NULL,
                start_gate_deadline_at = NULL,
                last_error = $3,
                updated_at = NOW()
            FROM previous
            WHERE launch.launch_id = previous.launch_id
              AND launch.state IN ({active_states})
            RETURNING {LAUNCH_RETURNING_COLUMNS}, previous.was_waiting
            "#
        );
        sqlx::query_as::<_, LaunchRow>(&query)
            .bind(launch_id)
            .bind(state.as_str())
            .bind(last_error)
            .fetch_optional(db)
            .await?
            .map(|row| self.committed(row, "terminal", None))
            .transpose()
    }

    /// Fail a bounded batch whose queue deadline or unconfirmed start-gate
    /// deadline has elapsed.
    ///
    /// The matching Core instances are terminalized in the same transaction,
    /// immediately releasing their existing pending admission occupancy.  The
    /// later durable-admission layer may add its own reservation release to
    /// this transaction without changing the launch race semantics.
    pub async fn expire_due(&self, limit: usize) -> Result<Vec<Launch>, LaunchQueueError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut tx = self.pool.begin().await?;
        let pre_runner_states = LaunchState::sql_list(LaunchState::PRE_RUNNER);
        let select = format!(
            r#"
            SELECT {LAUNCH_COLUMNS}
            FROM instance_launches
            WHERE (
                    state IN ({pre_runner_states})
                    OR (state = 'starting' AND start_gate_deadline_at IS NOT NULL)
                )
              AND deadline_at <= clock_timestamp()
              OR (
                    state = 'running'
                    AND start_gate_deadline_at IS NOT NULL
                    AND (
                        start_gate_deadline_at <= clock_timestamp()
                        OR deadline_at <= clock_timestamp()
                    )
                )
            ORDER BY deadline_at, created_at, launch_id
            FOR UPDATE SKIP LOCKED
            LIMIT $1
            "#
        );
        let due = sqlx::query_as::<_, LaunchRow>(&select)
            .bind(limit)
            .fetch_all(&mut *tx)
            .await?;
        if due.is_empty() {
            tx.commit().await?;
            return Ok(Vec::new());
        }

        // Pause may win after the deadline scan selected a wake. Retire that
        // generation without terminalizing the root. Root locks are ordered to
        // agree with batched input discovery's root-before-request protocol.
        let roots: Vec<_> = due.iter().map(|row| &row.instance_id).collect();
        sqlx::query("SELECT instance_id FROM instances WHERE instance_id=ANY($1) ORDER BY instance_id FOR UPDATE")
            .bind(&roots).fetch_all(&mut *tx).await?;
        let mut actionable = Vec::with_capacity(due.len());
        for row in due {
            if !discard_paused_wake(&mut tx, &row).await? {
                actionable.push(row);
            }
        }
        let due = actionable;
        if due.is_empty() {
            tx.commit().await?;
            return Ok(Vec::new());
        }

        let launch_ids: Vec<String> = due.iter().map(|row| row.launch_id.clone()).collect();
        let instance_ids: Vec<String> = due.iter().map(|row| row.instance_id.clone()).collect();
        let pre_runner_states = LaunchState::sql_list(LaunchState::PRE_RUNNER);
        let update_launches = format!(
            r#"
            UPDATE instance_launches
            SET state = 'failed',
                lease_owner = NULL,
                lease_expires_at = NULL,
                start_gate_deadline_at = NULL,
                last_error = $2,
                updated_at = NOW()
            WHERE launch_id = ANY($1)
              AND (
                    (
                        state IN ({pre_runner_states})
                        OR (state = 'starting' AND start_gate_deadline_at IS NOT NULL)
                    )
                    AND deadline_at <= clock_timestamp()
                    OR (
                        state = 'running'
                        AND start_gate_deadline_at IS NOT NULL
                        AND (
                            start_gate_deadline_at <= clock_timestamp()
                            OR deadline_at <= clock_timestamp()
                        )
                    )
                )
            RETURNING {LAUNCH_COLUMNS}
            "#
        );
        let expired = sqlx::query_as::<_, LaunchRow>(&update_launches)
            .bind(&launch_ids)
            .bind(LAUNCH_QUEUE_TIMEOUT)
            .fetch_all(&mut *tx)
            .await?;
        if expired.len() != due.len() {
            return Err(LaunchQueueError::InstanceNoLongerPreStart {
                launch_id: due[0].launch_id.clone(),
            });
        }

        let terminalized: Vec<String> = sqlx::query_scalar(
            r#"
            UPDATE instances
            SET status = 'failed',
                finished_at = NOW(),
                sleep_until = NULL,
                termination_reason = 'launch_queue_timeout',
                error = $2
            WHERE instance_id = ANY($1)
              AND status IN ('pending', 'suspended', 'running')
            RETURNING instance_id
            "#,
        )
        .bind(&instance_ids)
        .bind(LAUNCH_QUEUE_TIMEOUT)
        .fetch_all(&mut *tx)
        .await?;
        if terminalized.len() != instance_ids.len() {
            return Err(LaunchQueueError::InstanceNoLongerPreStart {
                launch_id: due[0].launch_id.clone(),
            });
        }

        tx.commit().await?;
        self.committed_batch(expired, "queue_timeout", Some("expired"))
    }

    /// What each of `instance_ids` that waits for its run label waits for,
    /// by instance id; runs that do not wait are left out.
    pub async fn label_waits(
        &self,
        instance_ids: &[String],
    ) -> Result<HashMap<String, LabelWait>, LaunchQueueError> {
        if instance_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(String, String, Option<String>, i64)> = sqlx::query_as(
            r#"
            SELECT w.instance_id, w.run_label,
                   (SELECT i.instance_id
                      FROM instances i
                      JOIN instance_launches l ON l.instance_id = i.instance_id
                     WHERE i.tenant_id = w.tenant_id AND i.run_label = w.run_label
                       AND l.workflow_id = w.workflow_id
                       AND i.instance_id <> w.instance_id
                       AND i.status IN ('pending', 'running', 'suspended')
                       AND NOT EXISTS (
                           SELECT 1 FROM instance_launches x
                            WHERE x.instance_id = i.instance_id AND x.state = 'waiting')
                     ORDER BY i.created_at, i.instance_id
                     LIMIT 1) AS holder,
                   (SELECT count(*)
                      FROM instance_launches a
                      JOIN instances ai ON ai.instance_id = a.instance_id
                     WHERE a.tenant_id = w.tenant_id AND a.workflow_id = w.workflow_id
                       AND a.run_label = w.run_label AND a.state = 'waiting'
                       AND ai.status = 'pending'
                       AND (a.created_at, a.launch_id) < (w.created_at, w.launch_id)) AS ahead
            FROM instance_launches w
            WHERE w.instance_id = ANY($1) AND w.state = 'waiting' AND w.run_label IS NOT NULL
            "#,
        )
        .bind(instance_ids)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(instance_id, label, holder, ahead)| {
                (
                    instance_id,
                    LabelWait {
                        label,
                        holder,
                        ahead: u32::try_from(ahead).unwrap_or(u32::MAX),
                    },
                )
            })
            .collect())
    }

    /// Cancel a run whose first launch waits for its run label: the launch
    /// and the instance together. `None` if it was not waiting.
    ///
    /// Acquires `runtara_label_lock` before locking `instance_launches` so it
    /// agrees with `runtara_label_released`'s lock order and cannot AB-BA
    /// deadlock when cancelling a waiting run as its holder finishes.
    pub async fn cancel_waiting(
        &self,
        instance_id: &str,
    ) -> Result<Option<Launch>, LaunchQueueError> {
        let mut tx = self.pool.begin().await?;
        let waiting_meta: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(
            r#"
            SELECT tenant_id, workflow_id, run_label
            FROM instance_launches
            WHERE instance_id = $1 AND state = 'waiting'
            LIMIT 1
            "#,
        )
        .bind(instance_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((tenant_id, workflow_id, run_label)) = waiting_meta else {
            return Ok(None);
        };
        if let (Some(workflow_id), Some(run_label)) = (workflow_id.as_deref(), run_label.as_deref())
        {
            sqlx::query("SELECT runtara_label_lock($1, $2, $3)")
                .bind(&tenant_id)
                .bind(workflow_id)
                .bind(run_label)
                .execute(&mut *tx)
                .await?;
        }
        let cancelled = sqlx::query_as::<_, LaunchRow>(&format!(
            r#"
            UPDATE instance_launches
            SET state = 'cancelled', updated_at = NOW()
            WHERE instance_id = $1 AND state = 'waiting'
            RETURNING {LAUNCH_COLUMNS}
            "#
        ))
        .bind(instance_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(cancelled) = cancelled else {
            return Ok(None);
        };
        let updated = sqlx::query(
            r#"
            UPDATE instances
            SET status = 'cancelled', finished_at = NOW(), termination_reason = 'cancelled'
            WHERE instance_id = $1 AND status = 'pending'
            "#,
        )
        .bind(instance_id)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(LaunchQueueError::InstanceNoLongerPreStart {
                launch_id: cancelled.launch_id,
            });
        }
        tx.commit().await?;
        Ok(Some(self.committed(
            cancelled,
            "cancel",
            Some("cancelled"),
        )?))
    }

    /// Cancel a queued, leased, or still-unconfirmed gate generation and
    /// terminalize its Core instance.
    ///
    /// This conditional transaction is the pre-start cancellation fence: if a
    /// dispatcher has already opened the start gate (`running`), cancellation
    /// is deliberately reported as [`CancelOutcome::TooLate`] so normal
    /// generation-specific runner cancellation owns the outcome instead.
    pub async fn cancel_before_start(
        &self,
        launch_id: &str,
    ) -> Result<CancelOutcome, LaunchQueueError> {
        let mut tx = self.pool.begin().await?;
        let live_states = LaunchState::sql_list(LaunchState::LIVE);
        let pre_runner_states = LaunchState::sql_list(LaunchState::PRE_RUNNER);
        let update = format!(
            r#"
            UPDATE instance_launches
            SET state = 'cancelled',
                lease_owner = NULL,
                lease_expires_at = NULL,
                start_gate_deadline_at = NULL,
                updated_at = NOW()
            WHERE launch_id = $1
              AND (
                    state IN ({pre_runner_states})
                    OR (state IN ({live_states}) AND start_gate_deadline_at IS NOT NULL)
                )
            RETURNING {LAUNCH_COLUMNS}
            "#
        );
        let cancelled = sqlx::query_as::<_, LaunchRow>(&update)
            .bind(launch_id)
            .fetch_optional(&mut *tx)
            .await?;

        if let Some(cancelled) = cancelled {
            let updated = sqlx::query(
                r#"
                UPDATE instances
                SET status = 'cancelled',
                    finished_at = NOW(),
                    sleep_until = NULL,
                    termination_reason = 'cancelled'
                WHERE instance_id = $1
                  AND status IN ('pending', 'suspended', 'running')
                "#,
            )
            .bind(&cancelled.instance_id)
            .execute(&mut *tx)
            .await?;
            if updated.rows_affected() != 1 {
                return Err(LaunchQueueError::InstanceNoLongerPreStart {
                    launch_id: cancelled.launch_id,
                });
            }
            tx.commit().await?;
            return Ok(CancelOutcome::Cancelled(self.committed(
                cancelled,
                "cancel",
                Some("cancelled"),
            )?));
        }

        let query = format!("SELECT {LAUNCH_COLUMNS} FROM instance_launches WHERE launch_id = $1");
        let existing = sqlx::query_as::<_, LaunchRow>(&query)
            .bind(launch_id)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(match existing {
            Some(row) => {
                let launch: Launch = row.try_into()?;
                if launch.state == LaunchState::Cancelled {
                    CancelOutcome::Cancelled(launch)
                } else {
                    CancelOutcome::TooLate(launch)
                }
            }
            None => CancelOutcome::NotFound,
        })
    }
}

/// Map operational errors to a fixed telemetry vocabulary; never export raw text.
fn requeue_reason(error: Option<&str>) -> &'static str {
    match error {
        Some(RUNNER_CAPACITY_UNAVAILABLE) => "run_capacity",
        Some(NO_RUNNER_HERE) => "no_runner",
        Some(PREPARATION_CAPACITY_UNAVAILABLE) => "preparation_capacity",
        Some(PREPARATION_TIMEOUT) => "preparation_timeout",
        Some(WORKFLOW_ARTIFACT_MISSING) => "artifact_missing",
        _ => "retry",
    }
}

#[derive(Debug, FromRow)]
struct LaunchRow {
    #[sqlx(default)]
    was_waiting: bool,
    launch_id: String,
    instance_id: String,
    tenant_id: String,
    image_id: String,
    workflow_id: Option<String>,
    single_instance: bool,
    kind: String,
    state: String,
    available_at: DateTime<Utc>,
    deadline_at: DateTime<Utc>,
    lease_owner: Option<String>,
    lease_expires_at: Option<DateTime<Utc>>,
    attempt_count: i32,
    last_error: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, FromRow)]
struct WorkflowScopeRow {
    workflow_id: String,
    single_instance: bool,
}

impl TryFrom<WorkflowScopeRow> for WorkflowLaunchScope {
    type Error = LaunchQueueError;

    fn try_from(row: WorkflowScopeRow) -> Result<Self, Self::Error> {
        Ok(Self {
            workflow_id: row.workflow_id,
            single_instance: row.single_instance,
        })
    }
}

impl TryFrom<LaunchRow> for Launch {
    type Error = LaunchQueueError;

    fn try_from(row: LaunchRow) -> Result<Self, Self::Error> {
        let workflow_scope = match row.workflow_id {
            Some(workflow_id) => Some(WorkflowLaunchScope {
                workflow_id,
                single_instance: row.single_instance,
            }),
            None if row.single_instance => {
                return Err(LaunchQueueError::InvalidStoredWorkflowScope {
                    launch_id: row.launch_id,
                });
            }
            None => None,
        };
        Ok(Self {
            launch_id: row.launch_id,
            instance_id: row.instance_id,
            tenant_id: row.tenant_id,
            image_id: row.image_id,
            workflow_scope,
            kind: LaunchKind::from_db(row.kind)?,
            state: LaunchState::from_db(row.state)?,
            available_at: row.available_at,
            deadline_at: row.deadline_at,
            lease_owner: row.lease_owner,
            lease_expires_at: row.lease_expires_at,
            attempt_count: row.attempt_count,
            last_error: row.last_error,
            created_at: row.created_at,
            updated_at: row.updated_at,
        })
    }
}

/// The run holding `label` for the workflow, other than `instance`: one
/// that is pending, running or suspended, a run that holds it before one
/// that waits for it, the oldest first. The caller holds the label's lock.
async fn label_holder(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: &str,
    workflow_id: &str,
    label: &str,
    instance: &str,
) -> Result<Option<String>, LaunchQueueError> {
    Ok(sqlx::query_scalar(
        r#"
        SELECT i.instance_id
        FROM instances i
        JOIN instance_launches l ON l.instance_id = i.instance_id
        WHERE i.tenant_id = $1 AND i.run_label = $3 AND l.workflow_id = $2
          AND i.instance_id <> $4
          AND i.status IN ('pending', 'running', 'suspended')
        GROUP BY i.instance_id, i.created_at
        ORDER BY bool_or(l.state = 'waiting'), i.created_at, i.instance_id
        LIMIT 1
        "#,
    )
    .bind(tenant_id)
    .bind(workflow_id)
    .bind(label)
    .bind(instance)
    .fetch_optional(&mut **tx)
    .await?)
}

/// An ancestor of `parent_instance_id` (itself included) that currently holds
/// `label` for `workflow_id`: a descendant waiting on any ancestor would
/// deadlock its lineage. The caller holds the label's lock.
async fn ancestor_label_holder(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: &str,
    workflow_id: &str,
    label: &str,
    parent_instance_id: &str,
) -> Result<Option<String>, LaunchQueueError> {
    Ok(sqlx::query_scalar(
        r#"
        WITH RECURSIVE lineage(instance_id, parent_instance_id, depth) AS (
            SELECT i.instance_id, i.parent_instance_id, 1
            FROM instances i
            WHERE i.tenant_id = $1 AND i.instance_id = $4
            UNION ALL
            SELECT p.instance_id, p.parent_instance_id, l.depth + 1
            FROM lineage l
            JOIN instances p
              ON p.tenant_id = $1 AND p.instance_id = l.parent_instance_id
            WHERE l.parent_instance_id IS NOT NULL AND l.depth < 32
        )
        SELECT a.instance_id
        FROM lineage a
        JOIN instances i ON i.instance_id = a.instance_id
        JOIN instance_launches l ON l.instance_id = i.instance_id
        WHERE i.tenant_id = $1
          AND i.run_label = $3
          AND l.workflow_id = $2
          AND i.status IN ('pending', 'running', 'suspended')
          AND NOT EXISTS (
              SELECT 1 FROM instance_launches w
              WHERE w.instance_id = i.instance_id AND w.state = 'waiting'
          )
        ORDER BY a.depth ASC
        LIMIT 1
        "#,
    )
    .bind(tenant_id)
    .bind(workflow_id)
    .bind(label)
    .bind(parent_instance_id)
    .fetch_optional(&mut **tx)
    .await?)
}

/// Start `instance` with `label`'s latest state, if the label has one.
async fn carry_state(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: &str,
    workflow_id: &str,
    label: &str,
    instance: &str,
) -> Result<(), LaunchQueueError> {
    sqlx::query("SELECT runtara_carry_label_state($1, $2, $3, $4)")
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(label)
        .bind(instance)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Whether a run of the workflow with `label` has completed since its record
/// was last removed: one still stored, or, after runs are pruned, the label's
/// latest as `run_keys` keeps it. A removal frees the label: runs of a
/// removed generation do not count.
async fn label_completed(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: &str,
    workflow_id: &str,
    label: &str,
) -> Result<bool, LaunchQueueError> {
    Ok(sqlx::query_scalar(
        r#"
        SELECT EXISTS (
            SELECT 1 FROM instances i
            JOIN instance_launches l ON l.instance_id = i.instance_id
            JOIN instance_images ii ON ii.instance_id = i.instance_id
            WHERE i.tenant_id = $1 AND i.run_label = $3 AND l.workflow_id = $2
              AND i.status = 'completed'
              AND ii.label_generation = runtara_label_generation($1, $2, $3)
        ) OR EXISTS (
            SELECT 1 FROM run_keys k
            WHERE k.tenant_id = $1 AND k.workflow_id = $2 AND k.run_label = $3
              AND k.removed_at IS NULL AND k.status = 'completed'
        )
        "#,
    )
    .bind(tenant_id)
    .bind(workflow_id)
    .bind(label)
    .fetch_one(&mut **tx)
    .await?)
}

/// Take the workflow-scope launch admission lock on one PostgreSQL
/// transaction advisory lock, in the weakest mode that still holds the
/// single-instance invariant.
///
/// The durable active-row query below is the actual lease. The advisory lock
/// only makes its check-plus-insert atomic across server processes and is
/// released automatically with this transaction on commit, rollback, or a
/// process crash.
///
/// Mode matters for throughput. A `single_instance` start is the only caller
/// that reads the workflow's active set, so it takes the lock exclusively: it
/// then waits out every in-flight ordinary launch and blocks new ones, and so
/// observes their rows committed before deciding. Ordinary launches only need
/// to be *visible* to that check, never to exclude one another, so they take
/// the shared mode and proceed concurrently. Holding the exclusive mode for
/// every launch serialized a hot workflow's entire pipeline on one lock.
async fn acquire_workflow_scope_lock(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: &str,
    workflow_id: &str,
    single_instance: bool,
) -> Result<(), LaunchQueueError> {
    let scope_key = format!("{tenant_id}\u{1f}{workflow_id}");
    let sql = if single_instance {
        "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))"
    } else {
        "SELECT pg_advisory_xact_lock_shared(hashtextextended($1, 0))"
    };
    sqlx::query(sql).bind(scope_key).execute(&mut **tx).await?;
    Ok(())
}

/// Whether any active generation for a workflow currently owns its durable
/// lease. The caller must hold [`acquire_workflow_scope_lock`] for this key.
async fn has_active_workflow_launch(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: &str,
    workflow_id: &str,
) -> Result<bool, LaunchQueueError> {
    let active_states = LaunchState::sql_list(LaunchState::ACTIVE);
    Ok(sqlx::query_scalar(&format!(
        r#"
        SELECT EXISTS(
            SELECT 1
            FROM instance_launches
            WHERE tenant_id = $1
              AND workflow_id = $2
              AND state IN ({active_states})
        )
        "#
    ))
    .bind(tenant_id)
    .bind(workflow_id)
    .fetch_one(&mut **tx)
    .await?)
}

fn duration_to_micros(duration: Duration, field: &'static str) -> Result<i64, LaunchQueueError> {
    i64::try_from(duration.as_micros()).map_err(|_| LaunchQueueError::DurationOutOfRange { field })
}

#[cfg(test)]
mod tests {
    /// A run records which of its steps may share a child checkpoint
    /// namespace when it is claimed. Unknown stays NULL, which keeps every
    /// child namespace.
    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn the_initial_claim_records_shared_child_steps() {
        use runtara_core::persistence::checkpoint_scope::SharedChildSteps;
        let _db = crate::test_support::db().await;
        let pool = _db.pool.clone();
        let repo = LaunchRepository {
            pool: pool.clone(),
            metrics: None,
        };
        for (shared, expected) in [
            (
                SharedChildSteps::known(["y", "x"]),
                Some(vec!["x".to_string(), "y".to_string()]),
            ),
            (SharedChildSteps::known::<&str>([]), Some(vec![])),
            (SharedChildSteps::unknown(), None),
        ] {
            let id = uuid::Uuid::new_v4().to_string();
            sqlx::query("INSERT INTO images (image_id, tenant_id, name, binary_path) VALUES ($1, $1, 'shared', '/unused')")
                .bind(&id).execute(&pool).await.unwrap();
            let request = InitialLaunchRequest {
                run_label: None,
                parent: None,
                launch: EnqueueRequest::immediate(
                    &id,
                    &id,
                    &id,
                    &id,
                    LaunchKind::Start,
                    Duration::from_secs(600),
                ),
                input: None,
                env: None,
                timeout_seconds: None,
                lifetime_seconds: None,
                shared_child_steps: shared,
                permissions: None,
            };
            assert!(matches!(
                repo.claim_initial(request).await.unwrap(),
                InitialLaunchOutcome::Enqueued(_)
            ));
            let stored: Option<Vec<String>> = sqlx::query_scalar(
                "SELECT shared_child_steps FROM instances WHERE instance_id = $1",
            )
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(stored, expected);
        }
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn telemetry_counts_only_committed_changes_and_finishes_queue_once() {
        use opentelemetry::metrics::MeterProvider;
        use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData};
        use opentelemetry_sdk::metrics::{InMemoryMetricExporter, SdkMeterProvider};
        let _db = crate::test_support::db().await;
        let pool = _db.pool.clone();
        let exporter = InMemoryMetricExporter::default();
        let provider = SdkMeterProvider::builder()
            .with_periodic_exporter(exporter.clone())
            .build();
        let repo = LaunchRepository {
            pool: pool.clone(),
            metrics: Some(crate::pipeline_metrics::PipelineMetrics::new(
                provider.meter("test"),
            )),
        };
        let id = uuid::Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO images (image_id, tenant_id, name, binary_path) VALUES ($1, $1, 'telemetry', '/unused')")
            .bind(&id).execute(&pool).await.unwrap();
        let request = InitialLaunchRequest {
            run_label: None,
            parent: None,
            launch: EnqueueRequest::immediate(
                &id,
                &id,
                &id,
                &id,
                LaunchKind::Start,
                Duration::from_secs(600),
            ),
            input: None,
            env: None,
            timeout_seconds: None,
            lifetime_seconds: None,
            shared_child_steps: Default::default(),
            permissions: None,
        };
        assert!(matches!(
            repo.claim_initial(request.clone()).await.unwrap(),
            InitialLaunchOutcome::Enqueued(_)
        ));
        assert!(matches!(
            repo.claim_initial(request).await.unwrap(),
            InitialLaunchOutcome::ExistingLaunch(_)
        ));
        // Force the instance update to reject cancellation after the launch UPDATE:
        // the entire transaction must roll back without incrementing telemetry.
        sqlx::query("UPDATE instances SET status = 'completed' WHERE instance_id = $1")
            .bind(&id)
            .execute(&pool)
            .await
            .unwrap();
        assert!(repo.cancel_before_start(&id).await.is_err());
        assert_eq!(
            repo.get(&id).await.unwrap().unwrap().state,
            LaunchState::Queued
        );
        provider.force_flush().unwrap();
        let count = |name: &str| -> u64 {
            exporter
                .get_finished_metrics()
                .unwrap()
                .iter()
                .rev()
                .flat_map(|r| r.scope_metrics())
                .flat_map(|s| s.metrics())
                .find_map(|m| {
                    if m.name() != name {
                        None
                    } else {
                        match m.data() {
                            AggregatedMetrics::U64(MetricData::Sum(s)) => {
                                Some(s.data_points().map(|p| p.value()).sum())
                            }
                            AggregatedMetrics::F64(MetricData::Histogram(h)) => {
                                Some(h.data_points().map(|p| p.count()).sum())
                            }
                            _ => None,
                        }
                    }
                })
                .unwrap_or(0)
        };
        assert_eq!(count("runtara.launch.transitions"), 1);
        assert_eq!(count("runtara.launch.queue.duration"), 0);
        sqlx::query("UPDATE instances SET status = 'pending' WHERE instance_id = $1")
            .bind(&id)
            .execute(&pool)
            .await
            .unwrap();
        repo.cancel_before_start(&id).await.unwrap();
        repo.cancel_before_start(&id).await.unwrap(); // replay returns Cancelled, but changed nothing
        provider.force_flush().unwrap();
        assert_eq!(count("runtara.launch.transitions"), 2);
        assert_eq!(count("runtara.launch.queue.duration"), 1);

        // A queued terminal transition (including reconciliation) closes queue time,
        // while a confirmed running generation does not record it again.
        for (suffix, reconcile, confirm) in [
            ("terminal", false, false),
            ("reconcile", true, false),
            ("running", false, true),
        ] {
            let next = format!("{id}-{suffix}");
            repo.claim_initial(InitialLaunchRequest {
                run_label: None,
                parent: None,
                launch: EnqueueRequest::immediate(
                    &next,
                    &next,
                    &id,
                    &id,
                    LaunchKind::Start,
                    Duration::from_secs(600),
                ),
                input: None,
                env: None,
                timeout_seconds: None,
                lifetime_seconds: None,
                shared_child_steps: Default::default(),
                permissions: None,
            })
            .await
            .unwrap();
            if confirm {
                sqlx::query("UPDATE instance_launches SET state = 'running', attempt_count = 1, start_gate_deadline_at = NOW() + INTERVAL '1 minute' WHERE launch_id = $1")
                    .bind(&next).execute(&pool).await.unwrap();
                assert!(repo.confirm_gate_open(&next, 1).await.unwrap().is_some());
                assert!(repo.confirm_gate_open(&next, 1).await.unwrap().is_none());
            }
            if reconcile {
                sqlx::query("UPDATE instances SET status = 'failed' WHERE instance_id = $1")
                    .bind(&next)
                    .execute(&pool)
                    .await
                    .unwrap();
                assert_eq!(
                    repo.reconcile_released_instance(&next).await.unwrap().len(),
                    1
                );
                assert!(
                    repo.reconcile_released_instance(&next)
                        .await
                        .unwrap()
                        .is_empty()
                );
            } else {
                assert!(
                    repo.mark_terminal(&next, LaunchState::Failed, Some("private diagnostic"))
                        .await
                        .unwrap()
                        .is_some()
                );
                assert!(
                    repo.mark_terminal(&next, LaunchState::Failed, None)
                        .await
                        .unwrap()
                        .is_none()
                );
            }
        }
        provider.force_flush().unwrap();
        assert_eq!(count("runtara.launch.transitions"), 8);
        assert_eq!(count("runtara.launch.queue.duration"), 4);
        // Collection remains valid with its database closed: no callbacks query it.
        pool.close().await;
        provider.force_flush().unwrap();
        provider.shutdown().unwrap();
    }

    /// The Rust vocabulary and the database `CHECK` constraint must agree.
    ///
    /// They cannot be generated from one another: a committed migration is
    /// immutable, so a new state always needs a forward migration. What this
    /// catches is the half-done change — a variant added to [`LaunchState`]
    /// with no migration widening the constraint — which would otherwise
    /// surface as a constraint violation the first time that state is written,
    /// in whatever code path happened to write it first.
    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn the_check_constraint_lists_exactly_the_states_rust_knows() {
        use super::LaunchState;

        let _db = crate::test_support::db().await;
        let pool = _db.pool.clone();
        let definition: String = sqlx::query_scalar(
            "SELECT pg_get_constraintdef(oid) FROM pg_constraint \
             WHERE conrelid = 'instance_launches'::regclass \
               AND contype = 'c' \
               AND pg_get_constraintdef(oid) LIKE '%state%'",
        )
        .fetch_one(&pool)
        .await
        .expect("instance_launches must have a state CHECK constraint");

        for state in LaunchState::ALL {
            assert!(
                definition.contains(state.as_str()),
                "{state:?} is known to Rust but missing from the CHECK constraint; \
                 it needs a forward migration. Constraint: {definition}"
            );
        }

        // And nothing the database allows is unknown to Rust, which would mean
        // a row could be stored that `from_db` then refuses to read back.
        for stored in definition
            .split('\'')
            .filter(|piece| piece.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
            .filter(|piece| !piece.is_empty())
        {
            assert!(
                LaunchState::ALL
                    .iter()
                    .any(|state| state.as_str() == stored),
                "the CHECK constraint allows '{stored}', which LaunchState cannot read back"
            );
        }
    }

    /// The rendered sets must stay byte-identical to the hand-written lists
    /// they replaced. That equality is the entire safety argument for
    /// interpolating them: identical SQL text means the partial indexes these
    /// queries lean on keep the plans they had, so this is a behavioural
    /// assertion and not a formatting one.
    #[test]
    fn rendered_state_sets_match_the_lists_they_replaced() {
        use super::LaunchState;

        assert_eq!(
            LaunchState::sql_list(LaunchState::ACTIVE),
            "'queued', 'preparing', 'leased', 'starting', 'running'"
        );
        assert_eq!(
            LaunchState::sql_list(LaunchState::PRE_RUNNER),
            "'queued', 'preparing', 'leased'"
        );
        assert_eq!(
            LaunchState::sql_list(LaunchState::LIVE),
            "'starting', 'running'"
        );
        assert_eq!(
            LaunchState::sql_list(LaunchState::CLAIMED),
            "'preparing', 'leased', 'starting'"
        );
    }

    /// Every state belongs to exactly one side of the active/terminal split,
    /// and the sets that carve up the active side stay inside it.
    #[test]
    fn the_state_sets_partition_cleanly() {
        use super::LaunchState;

        for state in LaunchState::ALL {
            assert_ne!(
                state.is_active(),
                state.is_terminal(),
                "{state:?} must be active or terminal, never both or neither"
            );
        }
        for subset in [
            LaunchState::PRE_RUNNER,
            LaunchState::LIVE,
            LaunchState::CLAIMED,
        ] {
            for state in subset {
                assert!(
                    state.is_active(),
                    "{state:?} is in a pre-terminal subset but not ACTIVE"
                );
            }
        }
        assert_eq!(
            LaunchState::ALL.len(),
            10,
            "a new state needs a forward migration and a place in these sets"
        );
    }

    use super::*;

    #[test]
    fn only_live_handoffs_hold_the_per_instance_slot() {
        for state in [
            LaunchState::Queued,
            LaunchState::Leased,
            LaunchState::Starting,
            LaunchState::Running,
        ] {
            assert!(state.is_active(), "{state:?} must retain the launch slot");
            assert!(!state.is_terminal());
        }
        for state in [
            LaunchState::Suspended,
            LaunchState::Completed,
            LaunchState::Failed,
            LaunchState::Cancelled,
        ] {
            assert!(state.is_terminal(), "{state:?} releases the launch slot");
            assert!(!state.is_active());
        }
    }

    #[test]
    fn duration_conversion_refuses_an_unrepresentable_database_interval() {
        let result = duration_to_micros(Duration::from_secs(u64::MAX), "queue_timeout");
        assert!(matches!(
            result,
            Err(LaunchQueueError::DurationOutOfRange {
                field: "queue_timeout"
            })
        ));
    }

    #[test]
    fn immediate_requests_are_ready_without_a_host_clock_timestamp() {
        let request = EnqueueRequest::immediate(
            "launch-1",
            "instance-1",
            "tenant-1",
            "image-1",
            LaunchKind::Start,
            Duration::from_secs(60),
        );
        assert_eq!(request.available_after, Duration::ZERO);
        assert_eq!(request.queue_timeout, Duration::from_secs(60));
    }

    #[test]
    fn database_spellings_match_the_closed_state_machine() {
        assert_eq!(LaunchState::Queued.as_str(), "queued");
        assert_eq!(LaunchState::Leased.as_str(), "leased");
        assert_eq!(LaunchState::Starting.as_str(), "starting");
        assert_eq!(LaunchState::Running.as_str(), "running");
        assert_eq!(LaunchState::Suspended.as_str(), "suspended");
        assert_eq!(LaunchState::Completed.as_str(), "completed");
        assert_eq!(LaunchState::Failed.as_str(), "failed");
        assert_eq!(LaunchState::Cancelled.as_str(), "cancelled");
    }
}

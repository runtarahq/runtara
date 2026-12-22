//! Persistence interfaces and backends for runtara-core.
//!
//! This module defines the persistence abstraction and backend implementations.

/// In-memory backend, for tests and for hosts that need no durability.
#[cfg(any(test, feature = "test-support"))]
pub mod memory;

/// The executable definition of the [`Persistence`] contract, for backends to
/// prove themselves against.
#[cfg(any(test, feature = "test-support"))]
pub mod conformance;

pub mod vocabulary;

/// Atomic optional ownership for isolated invocation persistence.
pub mod invocations;

/// Authoritative external input requests and immutable acceptance receipts.
pub mod inputs;

/// Intent-first, success-only receipts of control mutations.
pub mod control_receipts;

/// Durable instance waits: a run parks until other runs finish.
pub mod waits;

/// Attempt-tagged per-operation continuations of suspending agent capabilities.
pub mod continuations;

/// A run's queryable state, merged once per writing step.
pub mod run_state;

/// Durable metadata ledger, quota accounting, and run pinning for `BlobRef` objects.
pub mod blobs;

/// Where a structured checkpoint sits in its run, and which rows recording a
/// composite step's result makes obsolete.
pub mod checkpoint_scope;

pub use self::vocabulary::{EventVocabulary, EventVocabularySpec};

use crate::domain::{EventType, InstanceStatus, SignalType};
use crate::error::CoreError;

/// Instance record from the persistence layer.
#[derive(Debug, Clone)]
pub struct InstanceRecord {
    /// Unique identifier for the instance.
    pub instance_id: String,
    /// Tenant identifier for multi-tenancy isolation.
    pub tenant_id: String,
    /// Version of the workflow definition.
    pub definition_version: i32,
    /// Current status (pending, running, suspended, completed, failed, cancelled).
    pub status: InstanceStatus,
    /// Last checkpoint ID if instance was checkpointed.
    pub checkpoint_id: Option<String>,
    /// Current attempt number (for retries).
    pub attempt: i32,
    /// Maximum allowed attempts before permanent failure.
    pub max_attempts: i32,
    /// When the instance was created.
    pub created_at: DateTime<Utc>,
    /// When the instance started running.
    pub started_at: Option<DateTime<Utc>>,
    /// When the instance finished (completed, failed, or cancelled).
    pub finished_at: Option<DateTime<Utc>>,
    /// Input data provided at launch time.
    pub input: Option<Vec<u8>>,
    /// Optional user-defined execution label.
    pub run_label: Option<String>,
    /// Output data from successful completion.
    pub output: Option<Vec<u8>>,
    /// Error message from failure.
    pub error: Option<String>,
    /// When a sleeping instance should be woken.
    pub sleep_until: Option<DateTime<Utc>>,
    /// Scheduled or most recently claimed host wake cause. Preserved across claim/retry and execution
    /// start; lifecycle commands can clear an obsolete wake intent.
    pub wake_reason: Option<crate::domain::WakeReason>,
    /// How/why the instance reached its terminal state.
    pub termination_reason: Option<String>,
    /// Process exit code if available.
    pub exit_code: Option<i32>,
    /// Consecutive no-progress auto-restarts after an Environment restart.
    /// Reset to 0 when the instance's checkpoint count advances between
    /// recoveries. The host owns recovery bookkeeping.
    pub recovery_attempts: i32,
    /// Checkpoint count observed at the last auto-recovery, as text. Compared
    /// against the current count to distinguish "made progress" from "stuck".
    pub recovery_marker: Option<String>,
    /// The run that started this one through `control:start`, with the
    /// author's parent-close policy and the admission time. `None` for a
    /// top-level run.
    pub parent: Option<ParentLink>,
    /// Timestamp of the most recent manual retry-from-step, if any.
    pub retried_at: Option<DateTime<Utc>>,
    /// 1-based step number requested on the most recent manual retry, if any.
    pub retried_from_step: Option<i32>,
}

/// Archived execution attempt of one step, recorded before a manual
/// retry-from-step truncates that step's prior `instance_events`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StepAttemptRecord {
    /// Instance ID owning the step attempt.
    pub instance_id: String,
    /// Root step identifier (`stepId`).
    pub step_id: String,
    /// Execution scope identifier, if scoped.
    pub scope_id: Option<String>,
    /// Parent scope identifier, if nested.
    pub parent_scope_id: Option<String>,
    /// Human-readable step name recorded on the debug event.
    pub step_name: Option<String>,
    /// Step kind / type string.
    pub step_type: String,
    /// 1-based attempt number for this step within the instance history.
    pub attempt: i32,
    /// Recorded status string (`finished`, `failed`, `running`, `waiting`, ...).
    pub status: String,
    /// UTC timestamp when the attempt started.
    pub started_at: DateTime<Utc>,
    /// UTC timestamp when the attempt completed or failed, if terminal.
    pub completed_at: Option<DateTime<Utc>>,
    /// Measured execution duration in milliseconds, if terminal.
    pub duration_ms: Option<i64>,
    /// Time waited before the attempt resumed, if recorded.
    pub waited_ms_before: Option<i64>,
    /// Whether this attempt belonged to a manual retry.
    pub manual: bool,
    /// Error summary recorded when the attempt failed, if any.
    pub error: Option<String>,
}

/// Scope-qualified step target for [`RetryTruncationPlan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryStepTarget {
    /// Step ID (`"dup"`, `"split_1"`, ...).
    pub step_id: String,
    /// Enclosing `(step_type, step_id)` chain from outermost `Split`/`While` to
    /// innermost for subgraph steps; empty for root steps.
    pub loop_path: Vec<(String, String)>,
}

/// The records of one step a retry from a step clears, in a run whose
/// workflow was compiled to a module (`docs/lisp-module.md`): the step's
/// result and every record under its frame path, by the durability keys'
/// prefix rules (`runtara_durable_keys`): `X`, `X_…`, `X.…` and `X~…`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetryRecordTarget {
    /// The frame path of the step: for a step run again whole, its step ID.
    pub frame_path: String,
}

impl RetryRecordTarget {
    /// A target of the step at `frame_path`.
    pub fn new(frame_path: impl Into<String>) -> Self {
        Self {
            frame_path: frame_path.into(),
        }
    }

    /// Whether `checkpoint_id` is the step's result or a record under it. A
    /// key that only starts as the frame path does (`rows-2` against `rows`)
    /// is not: a separator follows the frame path in every key under it.
    pub fn covers(&self, checkpoint_id: &str) -> bool {
        let path = self.frame_path.as_str();
        !path.is_empty()
            && (checkpoint_id == path
                || runtara_durable_keys::own_records(path).contains(checkpoint_id)
                || runtara_durable_keys::inside(path)
                    .iter()
                    .any(|range| range.contains(checkpoint_id)))
    }
}

/// What a set of [`RetryRecordTarget`]s clears beside the checkpoints
/// themselves, once the checkpoints to clear are known.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetryRecordsCleared {
    /// The operation ids of the state writes to clear.
    pub state_operation_ids: std::collections::HashSet<String>,
    /// The signal ids of the input requests and checkpoint signals to clear.
    pub signal_ids: std::collections::HashSet<String>,
    /// The ids of the waits for other runs to clear.
    pub wait_ids: std::collections::HashSet<String>,
}

impl RetryRecordsCleared {
    /// Whether `checkpoint_id` is a checkpoint `targets` clear.
    ///
    /// When `targets` is non-empty, every `Kind::Capture` branch pair (`_c`,
    /// `x_c`, `each~i_c`) is also cleared so the retried run cannot jump past
    /// the retried step via a stale snapshot.
    pub fn is_target(targets: &[RetryRecordTarget], checkpoint_id: &str) -> bool {
        (!targets.is_empty() && checkpoint_scope::is_capture_checkpoint(checkpoint_id))
            || targets.iter().any(|target| target.covers(checkpoint_id))
    }

    /// Note what the record `checkpoint_id` names elsewhere, when `targets`
    /// clear it. Its key says, by its record:
    ///
    /// - a state write (`s`): the write's operation id is the key's hash;
    /// - a wait (`w`): the key is the signal id of the input request a wait
    ///   for a signal made, and the key of the wait a wait for other runs
    ///   registered, whose id is its hash;
    /// - an agent's call record (`d`): a call of a workflow published as an
    ///   agent waits for its child run under the call's key, the frame path.
    pub fn note(&mut self, targets: &[RetryRecordTarget], checkpoint_id: &str) {
        if !Self::is_target(targets, checkpoint_id) {
            return;
        }
        let Ok(key) = runtara_durable_keys::parse(checkpoint_id) else {
            return;
        };
        let hash = checkpoint_scope::state_operation_id_hash;
        match key.record().map(|record| record.kind()) {
            Some(runtara_durable_keys::Kind::State) => {
                self.state_operation_ids.insert(hash(checkpoint_id));
            }
            Some(runtara_durable_keys::Kind::Wait) => {
                self.signal_ids.insert(checkpoint_id.to_string());
                self.wait_ids.insert(hash(checkpoint_id));
            }
            Some(runtara_durable_keys::Kind::Deadline) => {
                self.wait_ids.insert(hash(&key.frame_path()));
            }
            _ => {}
        }
    }
}

/// Truncation specification for [`Persistence::prepare_retry_from_step`].
#[derive(Debug, Clone)]
pub struct RetryTruncationPlan {
    /// 1-based step number from which the run will re-execute.
    pub from_step: i32,
    /// Root step IDs at or after `from_step` whose checkpoints, debug events,
    /// waits, and input requests must be archived and cleared (legacy fallback
    /// when `target_step_scopes` is empty).
    pub target_step_ids: Vec<String>,
    /// Scope-qualified targets at or after `from_step`. When non-empty,
    /// truncation disambiguates duplicate `step_id`s across root and
    /// `Split`/`While` subgraphs by `(step_id, loop_path)`.
    pub target_step_scopes: Vec<RetryStepTarget>,
    /// Precomputed 64-char hex `operation_id`s for `SetState` steps in
    /// `target_step_ids` whose `instance_state_writes` must be cleared.
    pub state_operation_ids: Vec<String>,
    /// The steps of a run compiled to a module run again, whose records are
    /// cleared beside what the targets above match, with the state writes,
    /// input requests and waits their records name
    /// ([`RetryRecordsCleared::note`]).
    pub record_targets: Vec<RetryRecordTarget>,
    /// Timestamp recorded on `instances.retried_at`.
    pub retried_at: DateTime<Utc>,
}

/// Outcome returned by [`Persistence::prepare_retry_from_step`].
#[derive(Debug, Clone)]
pub struct RetryPrepareOutcome {
    /// Most recent remaining checkpoint ID (for steps `< from_step`), if any.
    pub checkpoint_id: Option<String>,
    /// Timestamp recorded on `instances.retried_at`.
    pub retried_at: DateTime<Utc>,
    /// Number of prior step attempts archived into `instance_step_attempts`.
    pub archived_attempts: usize,
}

/// Parent-close policies a child may carry, in the order the editor offers
/// them (`cancel` is preselected).
pub const PARENT_CLOSE_POLICIES: [&str; 2] = ["cancel", "leave_running"];

/// How a child run relates to the run that started it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParentLink {
    /// The parent run, always of the child's tenant.
    pub parent_instance_id: String,
    /// `cancel` or `leave_running` ([`PARENT_CLOSE_POLICIES`]).
    pub parent_close_policy: String,
    /// When `control:start` admitted the child; orders a parent's children.
    pub admitted_at: DateTime<Utc>,
}

impl ParentLink {
    /// Reject a link no backend may store: an empty or self parent, or an
    /// unknown policy.
    pub fn validate(&self, instance_id: &str) -> Result<(), CoreError> {
        let invalid = |message: &str| CoreError::ValidationError {
            field: "parentInstanceId".into(),
            message: message.into(),
        };
        if self.parent_instance_id.trim().is_empty() {
            return Err(invalid("the parent instance id must not be empty"));
        }
        if self.parent_instance_id == instance_id {
            return Err(invalid("a run cannot be its own parent"));
        }
        if !PARENT_CLOSE_POLICIES.contains(&self.parent_close_policy.as_str()) {
            return Err(CoreError::ValidationError {
                field: "parentClosePolicy".into(),
                message: "the parent-close policy must be cancel or leave_running".into(),
            });
        }
        Ok(())
    }
}

/// How a child admitted by `control:start` ended without ever launching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalOutcomeKind {
    /// Its admission expired or was refused before a launch.
    NotStarted,
    /// It was cancelled while still in admission.
    Cancelled,
}

impl ExternalOutcomeKind {
    /// Storage spelling (`not_started`, `cancelled`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotStarted => "not_started",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parse the storage spelling.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "not_started" => Some(Self::NotStarted),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

/// The fenced outcome of a child that never launched: the host publishes it
/// once, and only while no instance row exists for the id. The row a launch
/// writes and this outcome exclude each other (see
/// [`Persistence::publish_external_outcome`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalOutcome {
    /// The child's instance id.
    pub instance_id: String,
    /// The child's tenant.
    pub tenant_id: String,
    /// The run that started it.
    pub parent_instance_id: String,
    /// `not_started` or `cancelled`.
    pub outcome: ExternalOutcomeKind,
    /// Why, when known (the admission's terminal or cancel reason).
    pub reason: Option<String>,
    /// When `control:start` admitted it.
    pub admitted_at: DateTime<Utc>,
    /// The workflow it would have run.
    pub workflow_id: Option<String>,
    /// The resolved workflow version.
    pub workflow_version: Option<i32>,
    /// Its per-parent run label.
    pub run_label: Option<String>,
}

/// A published [`ExternalOutcome`] and when it was published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalOutcomeRecord {
    /// The outcome as published (the first publication wins).
    pub outcome: ExternalOutcome,
    /// When it was published; retention ages it from here.
    pub published_at: DateTime<Utc>,
}

/// What [`Persistence::publish_external_outcome`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishOutcome {
    /// This call published the outcome.
    Published,
    /// An outcome for the id was already published; it stands unchanged.
    AlreadyPublished,
    /// The id has an instance row: the launch won, and nothing was written.
    Launched,
}

/// What a parked run can be woken by, besides its deadline: the custom
/// signals it waits on and the instance waits
/// ([`waits::InstanceWaits`]) it registered.
#[derive(Debug, Clone, Copy, Default)]
pub struct ParkTargets<'a> {
    /// Signal ids of a [`crate::lifecycle::ParkReason::Signal`] park.
    pub signal_ids: &'a [String],
    /// Wait ids of a [`crate::lifecycle::ParkReason::Instances`] park.
    pub wait_ids: &'a [String],
}

/// Longest external-outcome reason a backend stores.
pub const MAX_EXTERNAL_OUTCOME_REASON_BYTES: usize = 1024;

impl ExternalOutcome {
    /// Reject an outcome no backend may store.
    pub fn validate(&self) -> Result<(), CoreError> {
        let invalid = |field: &str, message: &str| CoreError::ValidationError {
            field: field.into(),
            message: message.into(),
        };
        if self.instance_id.trim().is_empty() || self.tenant_id.trim().is_empty() {
            return Err(invalid("instanceId", "the instance and tenant must be set"));
        }
        if self.parent_instance_id.trim().is_empty() || self.parent_instance_id == self.instance_id
        {
            return Err(invalid(
                "parentInstanceId",
                "an external outcome needs another run as its parent",
            ));
        }
        if self
            .reason
            .as_ref()
            .is_some_and(|reason| reason.len() > MAX_EXTERNAL_OUTCOME_REASON_BYTES)
        {
            return Err(invalid(
                "reason",
                "the outcome reason must be at most 1024 bytes",
            ));
        }
        Ok(())
    }
}

/// Where a retention pass has read up to: the last terminal instance it saw,
/// in `(finished_at, instance_id)` order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetentionCursor {
    /// `finished_at` of the last row read.
    pub finished_at: DateTime<Utc>,
    /// Its instance id (ties broken bytewise).
    pub instance_id: String,
}

/// One page of a retention pass over terminal instances.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetentionPage {
    /// Terminal instances past retention that may be deleted.
    pub eligible: Vec<String>,
    /// Terminal children past their own retention that stay because their
    /// parent is not terminal, or finished too recently.
    pub pinned: u64,
    /// Where the next page starts; `None` when the pass is done.
    pub next: Option<RetentionCursor>,
}

/// One page of a prune pass over pinned terminal children.
///
/// See [`Persistence::prune_pinned_terminal`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrunePage {
    /// Children on this page that had anything left to prune. A child pruned
    /// by an earlier pass is read again but not counted, so a rerun reports 0.
    pub pruned: u64,
    /// Where the next page starts; `None` when the pass is done.
    pub next: Option<RetentionCursor>,
}

/// Checkpoint record from the persistence layer.
#[derive(Debug, Clone)]
pub struct CheckpointRecord {
    /// Instance this checkpoint belongs to.
    pub instance_id: String,
    /// Unique checkpoint identifier within the instance.
    pub checkpoint_id: String,
    /// Serialized state data.
    pub state: Vec<u8>,
    /// When the checkpoint was created.
    pub created_at: DateTime<Utc>,
}

/// The execution writing a root instance's guest state.
///
/// A guest's own writes (result and sleep checkpoints, continuations, retry
/// records, emitted events) are fenced by the store against the instance's
/// root lease, atomically with the write:
/// - `Some(lease)`: applied only while `lease` is the active root lease;
/// - `None`, a writer outside any launched execution (the instance protocol
///   over HTTP, tests): applied only while no execution holds the lease.
///
/// Otherwise the write is refused with [`CoreError::Superseded`] and nothing
/// is written. Host-side writers (monitor, recovery, API commands) do not use
/// these methods.
pub type ExecutionWriter<'a> = Option<&'a invocations::InvocationLease>;

/// Default trait methods cannot fence; they refuse an owned write rather
/// than silently accepting it unfenced.
fn unfenced_default(owner: ExecutionWriter<'_>, operation: &str) -> Result<(), CoreError> {
    match owner {
        None => Ok(()),
        Some(_) => Err(CoreError::PersistenceError {
            operation: operation.into(),
            details: "owned writes are not implemented by this backend".into(),
        }),
    }
}

/// Outcome of recording a result checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckpointWrite {
    /// This call stored the bytes and moved the instance's checkpoint pointer.
    Recorded,
    /// Another write committed first; these are its bytes, which the caller
    /// must adopt. Nothing was written.
    Existing(Vec<u8>),
}

/// Event record from the persistence layer.
#[derive(Debug, Clone)]
pub struct EventRecord {
    /// Position in the instance's append sequence, assigned by the store.
    ///
    /// `None` before the event is stored — a caller building one to append has
    /// no position yet. Readers rely on it to order events written within the
    /// same clock tick, so a store must assign values that increase with
    /// insertion order.
    pub id: Option<i64>,
    /// Instance this event belongs to.
    pub instance_id: String,
    /// Type of event (heartbeat, completed, failed, suspended, custom).
    pub event_type: EventType,
    /// Associated checkpoint ID if applicable.
    pub checkpoint_id: Option<String>,
    /// Optional event payload data.
    pub payload: Option<Vec<u8>>,
    /// When the event occurred.
    pub created_at: DateTime<Utc>,
    /// Arbitrary subtype for custom events.
    pub subtype: Option<String>,
}

/// Signal record from the persistence layer.
#[derive(Debug, Clone)]
pub struct SignalRecord {
    /// Opaque identity of this command; replacements receive a fresh identity.
    pub command_id: String,
    /// Instance this signal is for.
    pub instance_id: String,
    /// Type of signal (cancel, pause, shutdown).
    pub signal_type: SignalType,
    /// Optional signal payload data.
    pub payload: Option<Vec<u8>>,
    /// When the signal was created.
    pub created_at: DateTime<Utc>,
    /// When the signal was acknowledged by the instance.
    pub acknowledged_at: Option<DateTime<Utc>>,
}

impl SignalRecord {
    /// Borrow the command facts used by the pure lifecycle policy.
    pub fn command(&self) -> crate::lifecycle::Command<'_> {
        crate::lifecycle::Command {
            id: &self.command_id,
            kind: self.signal_type,
            acknowledged: self.acknowledged_at.is_some(),
        }
    }
}

/// Instance whose pending cancellation was applied without a running guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelledInstance {
    /// Cancelled instance identity.
    pub instance_id: String,
    /// Tenant to notify when releasing execution admission.
    pub tenant_id: String,
}

/// Instance whose pending pause was applied without a running guest.
pub type PausedInstance = CancelledInstance;

/// Pending custom signal scoped to a specific checkpoint.
#[derive(Debug, Clone)]
pub struct CustomSignalRecord {
    /// Identity of this retained value, distinct from its checkpoint address.
    pub signal_id: String,
    /// Instance this signal is for.
    pub instance_id: String,
    /// Target checkpoint/wait key.
    pub checkpoint_id: String,
    /// Optional payload.
    pub payload: Option<Vec<u8>>,
    /// When the signal was created.
    pub created_at: DateTime<Utc>,
}

/// Sort order for event queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EventSortOrder {
    /// Newest events first (default).
    #[default]
    Desc,
    /// Oldest events first.
    Asc,
}

/// Filter options for listing events.
#[derive(Debug, Clone, Default)]
pub struct ListEventsFilter {
    /// Filter by event type (e.g., "custom", "started", "completed").
    pub event_type: Option<EventType>,
    /// Filter by the producer's event subtype. Opaque to this crate.
    pub subtype: Option<String>,
    /// Filter events created at or after this time.
    pub created_after: Option<DateTime<Utc>>,
    /// Filter events created before this time.
    pub created_before: Option<DateTime<Utc>>,
    /// Full-text search in JSON payload content.
    pub payload_contains: Option<String>,
    /// Filter by scope_id in the event payload (for hierarchy filtering).
    /// When set, only events with matching scope_id in their payload are returned.
    pub scope_id: Option<String>,
    /// Filter by parent_scope_id in the event payload (for hierarchy filtering).
    /// When set, only events with matching parent_scope_id in their payload are returned.
    /// Use this to get direct children of a scope.
    pub parent_scope_id: Option<String>,
    /// When true, only return events that have no parent_scope_id (root-level scopes).
    /// This is useful for getting top-level execution scopes.
    pub root_scopes_only: bool,
    /// Sort order for events by created_at.
    pub sort_order: EventSortOrder,
}

// ============================================================================
// Paired Record Types
// ============================================================================

/// Status of a paired record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairedRecordStatus {
    /// The start event has arrived and no end event has paired with it yet.
    Running,
    /// The record closed without a failure.
    Completed,
    /// The record closed carrying failure detail, either under the
    /// vocabulary's error key or via its output error flag.
    Failed,
}

/// One unit of work, assembled from the start and end events that share a
/// correlation id within the same scope.
///
/// The field names are this crate's own. What the producer calls them is
/// supplied per query by an [`EventVocabulary`].
#[derive(Debug, Clone)]
pub struct PairedRecordSummary {
    /// Correlation id, unique within the instance and scope.
    pub correlation_id: String,
    /// Human-readable label, if the producer emitted one.
    pub label: Option<String>,
    /// Opaque classifier from the producer, exposed for filtering. This crate
    /// never matches on its value.
    pub kind: String,
    /// Current status of the record.
    pub status: PairedRecordStatus,
    /// When the start event was recorded.
    pub started_at: DateTime<Utc>,
    /// When the end event was recorded (None while still running).
    pub completed_at: Option<DateTime<Utc>>,
    /// Duration in milliseconds (None while still running).
    pub duration_ms: Option<i64>,
    /// Optional real launch wall-clock (epoch ms) of concurrent work, from the
    /// end event's payload. Present only for records that ran concurrently;
    /// pairs with [`Self::settled_at_ms`] to describe the true overlapping
    /// interval, versus `started_at`/`duration_ms` (which this summary derives
    /// from the sequential event rows).
    pub launched_at_ms: Option<i64>,
    /// Optional real settle wall-clock (epoch ms). See [`Self::launched_at_ms`].
    pub settled_at_ms: Option<i64>,
    /// Input recorded on the start event.
    pub inputs: Option<serde_json::Value>,
    /// Output recorded on the end event.
    pub outputs: Option<serde_json::Value>,
    /// Failure detail from the end event, if the record failed.
    pub error: Option<serde_json::Value>,
    /// Scope id for nested execution contexts. Opaque to this crate — it is
    /// only ever compared, never interpreted.
    pub scope_id: Option<String>,
    /// Enclosing scope id, for hierarchy.
    pub parent_scope_id: Option<String>,
}

/// Filter options for listing paired records.
#[derive(Debug, Clone, Default)]
pub struct ListPairedRecordsFilter {
    /// Sort order by start event.
    pub sort_order: EventSortOrder,
    /// Filter by record status.
    pub status: Option<PairedRecordStatus>,
    /// Filter by the producer's opaque classifier.
    pub kind: Option<String>,
    /// Filter by scope_id (records within a specific scope).
    pub scope_id: Option<String>,
    /// Filter by parent_scope_id (direct children of a scope).
    pub parent_scope_id: Option<String>,
    /// When true, only return records with no parent_scope_id (root-level).
    pub root_scopes_only: bool,
    /// Only return records whose correlation id is in this set. `None` means
    /// no correlation-id filtering; an empty vec matches nothing.
    pub correlation_ids: Option<Vec<String>>,
}

use async_trait::async_trait;
use chrono::{DateTime, Utc};

/// Execution facts about an instance that reached a terminal state.
///
/// A plain data carrier: Core assembles it from its own row and hands it to an
/// [`InstanceMetricsSink`]. Core does not know what a host does with it — the
/// OpenTelemetry vocabulary, the exporter and the attribute names all belong to
/// whoever implements the sink.
#[derive(Debug, Clone)]
pub struct InstanceCompletionMetrics {
    /// Tenant identifier for the invocation.
    pub tenant_id: String,
    /// Terminal status: completed, failed, or cancelled.
    pub status: InstanceStatus,
    /// Optional terminal reason such as timeout or heartbeat_timeout.
    pub termination_reason: Option<String>,
    /// When execution began.
    pub started_at: Option<DateTime<Utc>>,
    /// When execution reached a terminal state.
    pub finished_at: Option<DateTime<Utc>>,
    /// Peak memory collected by the runner cgroup.
    pub memory_peak_bytes: Option<u64>,
    /// CPU usage collected by the runner cgroup.
    pub cpu_usage_usec: Option<u64>,
}

impl InstanceCompletionMetrics {
    /// Wall-clock execution time, when both ends of the interval are known.
    pub fn duration_seconds(&self) -> Option<f64> {
        let started_at = self.started_at?;
        let finished_at = self.finished_at?;
        finished_at
            .signed_duration_since(started_at)
            .to_std()
            .ok()
            .map(|d| d.as_secs_f64())
    }
}

/// Notified when an instance reaches a terminal state, for a host that reports
/// on completions.
///
/// Exists for the same reason as
/// [`InstanceEventObserver`](crate::instance_handlers::InstanceEventObserver):
/// Core cannot depend on the crate that owns the telemetry pipeline, so it
/// defines the shape and the host implements it. A host that wires no sink
/// simply reports nothing; Core's behaviour is identical either way.
///
/// Called on the completion path, so implementations must be cheap and
/// non-blocking.
pub trait InstanceMetricsSink: Send + Sync {
    /// An instance reached `completed`, `failed`, or `cancelled`.
    fn on_terminal(&self, metrics: &InstanceCompletionMetrics);
}
/// Whether a `complete_instance` call should apply unconditionally or only
/// when the target row is still in the `running` state.
///
/// The `OnlyRunning` guard exists to prevent races between two independent
/// writers (typically: the SDK reporting a terminal status, and the
/// container monitor observing a process exit) from clobbering one another.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CompleteInstanceGuard {
    /// No guard — the update applies regardless of the current status.
    /// A missing row is reported as [`CoreError::InstanceNotFound`].
    #[default]
    Any,
    /// Apply the update only if the current status is `running`. A miss
    /// (row exists but has a different status) is reported as `Ok(false)`
    /// rather than an error.
    OnlyRunning,
}

/// Parameters for [`Persistence::complete_instance`], transitioning an
/// instance to a terminal or quasi-terminal state.
///
/// The optional fields split into two groups, and the difference matters.
///
/// `output` and `error` are **replaced**: passing `None` clears whatever was
/// there, so a failing transition cannot leave a stale success payload behind.
/// `termination_reason`, `exit_code`, `stderr` and `checkpoint_id` are
/// **merged**: passing `None` leaves what an earlier transition recorded, so a
/// later status change does not erase the reason a run ended. Both halves are
/// pinned by the conformance suite. The required fields
/// Blob and identifier fields borrow from the caller; status is a domain value.
///
/// Build with [`CompleteInstanceParams::new`] and the chained `with_*`
/// setters.
#[derive(Debug, Clone)]
pub struct CompleteInstanceParams<'a> {
    /// Instance being completed.
    pub instance_id: &'a str,
    /// Target status. One of `completed`, `failed`, `cancelled`,
    /// `suspended`, or `running` (for mid-execution transitions that
    /// carry metadata but don't finalize the instance).
    pub status: InstanceStatus,
    /// Whether to guard against races by requiring the current status
    /// to be `running`. See [`CompleteInstanceGuard`].
    pub guard: CompleteInstanceGuard,
    /// Output blob from successful completion.
    pub output: Option<&'a [u8]>,
    /// Error message from failure.
    pub error: Option<&'a str>,
    /// Container stderr captured at termination time.
    pub stderr: Option<&'a str>,
    /// Checkpoint identifier to associate with this state.
    pub checkpoint_id: Option<&'a str>,
    /// How/why the instance reached this terminal state (timeout, crash,
    /// shutdown_requested, heartbeat_timeout, oom, etc.).
    pub termination_reason: Option<&'a str>,
    /// Process exit code if available.
    pub exit_code: Option<i32>,
}

impl<'a> CompleteInstanceParams<'a> {
    /// Start a minimal completion request targeting `status`.
    pub fn new(instance_id: &'a str, status: InstanceStatus) -> Self {
        Self {
            instance_id,
            status,
            guard: CompleteInstanceGuard::Any,
            output: None,
            error: None,
            stderr: None,
            checkpoint_id: None,
            termination_reason: None,
            exit_code: None,
        }
    }

    /// Guard the update against races: only apply when the current status
    /// is `running`.
    #[must_use]
    pub fn if_running(mut self) -> Self {
        self.guard = CompleteInstanceGuard::OnlyRunning;
        self
    }

    /// Attach an output blob.
    #[must_use]
    pub fn with_output(mut self, output: &'a [u8]) -> Self {
        self.output = Some(output);
        self
    }

    /// Attach an error message.
    #[must_use]
    pub fn with_error(mut self, error: &'a str) -> Self {
        self.error = Some(error);
        self
    }

    /// Attach captured stderr.
    #[must_use]
    pub fn with_stderr(mut self, stderr: &'a str) -> Self {
        self.stderr = Some(stderr);
        self
    }

    /// Associate a checkpoint with this state transition.
    #[must_use]
    pub fn with_checkpoint(mut self, checkpoint_id: &'a str) -> Self {
        self.checkpoint_id = Some(checkpoint_id);
        self
    }

    /// Record the termination reason and optional exit code.
    #[must_use]
    pub fn with_termination(mut self, reason: &'a str, exit_code: Option<i32>) -> Self {
        self.termination_reason = Some(reason);
        self.exit_code = exit_code;
        self
    }
}

/// Persistence interface used by core handlers.
#[async_trait]
pub trait Persistence: Send + Sync {
    /// Atomic managed input capability. Callers must fail closed if unavailable.
    fn input_requests(&self) -> Option<&dyn inputs::InputRequests> {
        None
    }

    /// Optional atomic invocation fencing. Callers requiring durable fences must
    /// reject absence rather than use check-then-write persistence. Legacy calls
    /// are unchanged.
    fn invocation_fences(&self) -> Option<&dyn invocations::InvocationFences> {
        None
    }

    /// Optional receipts of control mutations. Control fails closed without
    /// them rather than mutating without replay safety.
    fn control_receipts(&self) -> Option<&dyn control_receipts::ControlReceipts> {
        None
    }

    /// Optional durable instance waits. A `WaitForInstances` step fails
    /// closed without them.
    fn instance_waits(&self) -> Option<&dyn waits::InstanceWaits> {
        None
    }

    /// Optional per-operation continuations of suspending agent capabilities.
    /// Typed agent suspension fails closed without them.
    fn agent_continuations(&self) -> Option<&dyn continuations::AgentContinuations> {
        None
    }

    /// Optional queryable run state. `SetState` fails closed without it, and
    /// readers report no state.
    fn run_state(&self) -> Option<&dyn run_state::RunState> {
        None
    }

    /// Optional `BlobRef` metadata ledger, quota accounting, and run pinning.
    fn blobs(&self) -> Option<&dyn blobs::BlobLedger> {
        None
    }

    /// Record which of the run's steps may share a child namespace (see
    /// [`checkpoint_scope::SharedChildSteps`]), so that recording a result
    /// keeps those namespaces. A run starts with this unknown, which keeps
    /// every child namespace; Environment records it when it starts the run.
    ///
    /// The default records nothing, so the run stays unknown.
    async fn set_shared_child_steps(
        &self,
        instance_id: &str,
        shared: &checkpoint_scope::SharedChildSteps,
    ) -> Result<(), CoreError> {
        let _ = (instance_id, shared);
        Ok(())
    }

    /// Insert a new instance row for `instance_id`, owned by `tenant_id`, in
    /// its initial pending state.
    ///
    /// The id is the primary key, so a second call for the same id is an
    /// error, not an update. A caller that treats the id as an idempotency key
    /// and needs to know which way the race went should use
    /// [`Self::try_register_instance`], which reports it.
    async fn register_instance(&self, instance_id: &str, tenant_id: &str) -> Result<(), CoreError>;

    /// Register an instance, reporting whether this call created the row.
    ///
    /// `Ok(true)` means this caller inserted it; `Ok(false)` means the id was
    /// already taken. Callers that treat the instance id as an idempotency key
    /// can use this to claim the id and learn they lost the race in a single
    /// statement, instead of a speculative `get_instance` before every insert.
    ///
    /// `input` is persisted by the same statement on the backends that can,
    /// rather than by a follow-up `store_instance_input`.
    ///
    /// This default is the naive read-then-insert and is *not* atomic; it
    /// exists so in-memory and test backends need no change. Backends that can
    /// do it in one statement should override it.
    async fn try_register_instance(
        &self,
        instance_id: &str,
        tenant_id: &str,
        input: Option<&[u8]>,
    ) -> Result<bool, CoreError> {
        self.try_register_instance_with_label(instance_id, tenant_id, input, None)
            .await
    }

    /// Atomically persist the start label with the instance and input. A replay
    /// never writes to the existing instance. Callers compare metadata on a lost claim.
    async fn try_register_instance_with_label(
        &self,
        instance_id: &str,
        tenant_id: &str,
        input: Option<&[u8]>,
        run_label: Option<&str>,
    ) -> Result<bool, CoreError> {
        if run_label.is_some() {
            return Err(CoreError::ValidationError {
                field: "runLabel".into(),
                message: "This persistence backend does not support labeled starts".into(),
            });
        }
        if self.get_instance(instance_id).await?.is_some() {
            return Ok(false);
        }
        self.register_instance(instance_id, tenant_id).await?;
        if let Some(input) = input {
            self.store_instance_input(instance_id, input).await?;
        }
        Ok(true)
    }

    /// Atomically register a child of `parent.parent_instance_id`, like
    /// [`Self::try_register_instance_with_label`] plus the parent link.
    ///
    /// The parent must be a run of the same tenant; anything else is a
    /// `ValidationError` on `parentInstanceId` and writes nothing, so a
    /// child can never hang off another tenant's run. `Ok(false)` when the
    /// id is already taken (the existing row is not touched).
    ///
    /// Backends without parent links refuse every child.
    async fn try_register_child_instance(
        &self,
        instance_id: &str,
        tenant_id: &str,
        input: Option<&[u8]>,
        run_label: Option<&str>,
        parent: &ParentLink,
    ) -> Result<bool, CoreError> {
        let _ = (instance_id, tenant_id, input, run_label, parent);
        Err(CoreError::ValidationError {
            field: "parentInstanceId".into(),
            message: "This persistence backend does not support parent links".into(),
        })
    }

    /// Publish the outcome of a child that never launched, fenced against its
    /// launch.
    ///
    /// Under the same per-instance fence that
    /// [`Self::try_register_child_instance`] (and any host path that writes a
    /// child's instance row) takes, in one step: an existing instance row
    /// wins and nothing is written ([`PublishOutcome::Launched`]); else the
    /// first outcome for the id is stored ([`PublishOutcome::Published`]) and
    /// later ones leave it unchanged ([`PublishOutcome::AlreadyPublished`]).
    /// A launch that follows a published outcome is refused, so an id never
    /// has both an instance row and an outcome.
    ///
    /// Backends without external outcomes refuse every publication.
    async fn publish_external_outcome(
        &self,
        outcome: &ExternalOutcome,
    ) -> Result<PublishOutcome, CoreError> {
        let _ = outcome;
        Err(CoreError::ValidationError {
            field: "instanceId".into(),
            message: "This persistence backend does not support external outcomes".into(),
        })
    }

    /// The published outcome of `instance_id` in `tenant_id`, if any. A
    /// foreign or unknown id is `None`.
    async fn get_external_outcome(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<Option<ExternalOutcomeRecord>, CoreError> {
        let _ = (tenant_id, instance_id);
        Ok(None)
    }

    /// Read an instance's full row, launch input included.
    ///
    /// `Ok(None)` for an id that was never registered — an unknown instance is
    /// an answer here, not an error. Use [`Self::get_instance_meta`] instead
    /// whenever the input is not what the caller came for; that blob is the
    /// expensive part of this row.
    async fn get_instance(&self, instance_id: &str) -> Result<Option<InstanceRecord>, CoreError>;

    /// Like [`Self::get_instance`] but without the `input` blob, for callers
    /// that only need status/tenant/recovery state.
    ///
    /// The returned record always has `input: None` — that is the point, not a
    /// missing row. Never use this when the input is what you came for; the
    /// launch payload can be large, and reading it back on every status check
    /// is what this exists to avoid.
    ///
    /// The default reads the whole row and drops the input, which is correct
    /// but not cheap — it still pays to fetch the blob. Backends that can
    /// project it away in the query should override this; what they must not
    /// do is return the input, which is the one thing every caller here is
    /// trying to avoid loading.
    async fn get_instance_meta(
        &self,
        instance_id: &str,
    ) -> Result<Option<InstanceRecord>, CoreError> {
        Ok(self.get_instance(instance_id).await?.map(|mut instance| {
            instance.input = None;
            instance
        }))
    }

    /// Set an instance's status, stamping `started_at` when one is supplied
    /// and leaving it untouched when it is not.
    ///
    /// Supplying `started_at` says the row is entering a run, and carries one
    /// required guarantee with it: `finished_at` and `termination_reason` are
    /// cleared in the same write. A row that ran before may still hold both
    /// from an earlier suspend or drain force-stop; those describe a run that
    /// is no longer over, and leaving them puts `finished_at` before
    /// `started_at`, which renders a resumed run as a negative duration.
    /// `exit_code` is deliberately not part of the clear. Omitting
    /// `started_at` writes the status alone and touches nothing else.
    ///
    /// The clear is not optional for a backend to implement, and it is not
    /// only this method's concern: the default
    /// [`Self::mark_instance_running`] and [`Self::mark_instance_started`]
    /// both route here with a `started_at`, so they inherit it, and a backend
    /// overriding either owes the same clear there.
    ///
    /// Past that, the raw write: it applies the status it is given and guards
    /// the transition not at all. A caller stamping `running` after a launch
    /// wants [`Self::mark_instance_started`], which refuses once the run has
    /// moved past the pre-run states; a wake or resume wants
    /// [`Self::mark_instance_running`], which is deliberately unguarded
    /// because it promotes from `suspended` — the state the other one refuses.
    /// A terminal transition wants [`Self::complete_instance`], which is what
    /// stamps `finished_at`.
    ///
    /// Errors with [`CoreError::InstanceNotFound`] if no row matched.
    async fn update_instance_status(
        &self,
        instance_id: &str,
        status: InstanceStatus,
        started_at: Option<DateTime<Utc>>,
    ) -> Result<(), CoreError>;

    /// Point an instance at the checkpoint it most recently wrote, so a
    /// relaunch knows where to resume from.
    ///
    /// Errors with [`CoreError::InstanceNotFound`] if no row matched.
    async fn update_instance_checkpoint(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
    ) -> Result<(), CoreError>;

    /// Transition an instance to a terminal or quasi-terminal state.
    ///
    /// Single consolidated entry point for what were previously five
    /// overlapping `complete_instance*` variants. The behavior is
    /// controlled entirely by the [`CompleteInstanceParams`] struct —
    /// see its documentation for the per-field semantics (which fields are
    /// replaced and which are merged, guard against races).
    ///
    /// `finished_at` is stamped for `completed`, `failed`, `cancelled` **and**
    /// `suspended`. Parking counts: it ends the attempt that was in flight,
    /// even though the instance will run again. A `running` transition carries
    /// metadata without finalizing anything and stamps nothing. A supplied
    /// `termination_reason` is written on the same transition.
    ///
    /// Those two fields are what [`Self::update_instance_status`] clears when a
    /// later call supplies a `started_at`. The pairing is the whole reason a
    /// resumed run does not report a negative duration, so a backend that
    /// declines to stamp here silently weakens the clear over there.
    ///
    /// Return value:
    /// - `Ok(true)` — the update matched a row.
    /// - `Ok(false)` — guarded update
    ///   ([`CompleteInstanceGuard::OnlyRunning`]) skipped because the
    ///   current status is not `running`. This is an expected outcome
    ///   during races, not an error.
    /// - `Err(CoreError::InstanceNotFound)` — unguarded update against
    ///   a missing row.
    async fn complete_instance(
        &self,
        params: CompleteInstanceParams<'_>,
    ) -> Result<bool, CoreError>;

    /// Store input data for an instance.
    ///
    /// This is an environment-specific operation for storing instance input.
    /// Core implementations can ignore this (default is no-op).
    async fn store_instance_input(
        &self,
        _instance_id: &str,
        _input: &[u8],
    ) -> Result<(), CoreError> {
        // Default: no-op (Core doesn't store input)
        Ok(())
    }

    /// Write the serialized `state` for `(instance_id, checkpoint_id)`.
    ///
    /// Saving the same pair again **refreshes** it rather than failing.
    /// Replay is ordinary here: a relaunched instance re-runs the durable
    /// steps it already checkpointed, and a save that rejected the repeat
    /// would turn every recovery into an error.
    ///
    /// A refresh restamps `created_at` to the time of the rewrite, so the
    /// timestamp is when this state was written and not when the key was
    /// first used. [`Self::list_checkpoints`] pages on that field, so a
    /// backend that keeps the original stamp pages a replayed instance in a
    /// different order than one that does not.
    async fn save_checkpoint(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
        state: &[u8],
    ) -> Result<(), CoreError>;

    /// Record a result checkpoint: the first committed bytes for
    /// `(instance_id, checkpoint_id)` win and are never replaced.
    ///
    /// On a fresh key this stores `state` and points the instance at it in
    /// one transaction, returning [`CheckpointWrite::Recorded`]. When the key
    /// already exists, including when a concurrent writer committed between
    /// the caller's read and this write, nothing is written and the stored
    /// bytes come back as [`CheckpointWrite::Existing`].
    ///
    /// Unlike [`Self::save_checkpoint`], this is the write a guest's result
    /// checkpoint uses. `save_checkpoint` stays the replace primitive for
    /// continuation-like state such as a durable sleep.
    ///
    /// The write is fenced by `owner` (see [`ExecutionWriter`]): a superseded
    /// execution gets [`CoreError::Superseded`] and writes nothing.
    ///
    /// When the key is a composite step's result with a
    /// [`checkpoint_scope::closure`], the transaction that stores it also
    /// Record a checkpoint inside one fenced transaction, returning whether
    /// this call stored it or another writer already had.
    ///
    /// - For step/effect results (all non-capture keys), first-write-wins:
    ///   when a row exists, returns [`CheckpointWrite::Existing`] and writes
    ///   nothing. When it stores a step's result whose [`checkpoint_scope::closure`]
    ///   is `Some`, it deletes the rows that closure names in the same transaction.
    /// - For branch capture pairs (`Kind::Capture`: `_c`, `x_c`, `each~i_c`),
    ///   latest-write-wins: overwrites the stored bytes and timestamp in place
    ///   without overwriting `instances.checkpoint_id` or collapsing.
    ///
    /// The default is a non-atomic, unfenced read-then-write for test
    /// doubles, and collapses nothing; durable backends override it.
    async fn record_checkpoint(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
        state: &[u8],
        owner: ExecutionWriter<'_>,
    ) -> Result<CheckpointWrite, CoreError> {
        unfenced_default(owner, "record_checkpoint")?;
        if checkpoint_scope::is_capture_checkpoint(checkpoint_id) {
            self.save_checkpoint(instance_id, checkpoint_id, state)
                .await?;
            return Ok(CheckpointWrite::Recorded);
        }
        if let Some(existing) = self.load_checkpoint(instance_id, checkpoint_id).await? {
            return Ok(CheckpointWrite::Existing(existing.state));
        }
        self.save_checkpoint(instance_id, checkpoint_id, state)
            .await?;
        self.update_instance_checkpoint(instance_id, checkpoint_id)
            .await?;
        Ok(CheckpointWrite::Recorded)
    }

    /// Save a durable sleep's checkpoint and point the instance at it, in one
    /// fenced transaction. Unlike [`Self::record_checkpoint`] this replaces
    /// the stored bytes: a sleep checkpoint is continuation-like state, not a
    /// result. Fenced by `owner` (see [`ExecutionWriter`]).
    ///
    /// The default is unfenced, for test doubles.
    async fn save_sleep_checkpoint(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
        state: &[u8],
        owner: ExecutionWriter<'_>,
    ) -> Result<(), CoreError> {
        unfenced_default(owner, "save_sleep_checkpoint")?;
        self.save_checkpoint(instance_id, checkpoint_id, state)
            .await?;
        self.update_instance_checkpoint(instance_id, checkpoint_id)
            .await
    }

    /// Read back one checkpoint by `(instance_id, checkpoint_id)`.
    ///
    /// `Ok(None)` for a pair that was never saved — a step that has not run
    /// yet, which is what a replaying instance is asking about.
    async fn load_checkpoint(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
    ) -> Result<Option<CheckpointRecord>, CoreError>;

    /// The instance's status and, if stored, its checkpoint `checkpoint_id`:
    /// `None` when there is no such instance. A checkpoint lookup checks the
    /// instance first; a store may read both at once.
    async fn load_checkpoint_with_status(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
    ) -> Result<Option<(InstanceStatus, Option<CheckpointRecord>)>, CoreError> {
        let Some(instance) = self.get_instance_meta(instance_id).await? else {
            return Ok(None);
        };
        Ok(Some((
            instance.status,
            self.load_checkpoint(instance_id, checkpoint_id).await?,
        )))
    }

    /// Page through an instance's checkpoints, newest first.
    ///
    /// Ordered by `(created_at, checkpoint_id)` descending, comparing the id
    /// **bytewise**. Without a total order, `offset` walks a set the store is
    /// free to re-shuffle between pages, and a paginating caller silently
    /// skips and repeats rows.
    ///
    /// The id is a tie-break and nothing more: its order carries no meaning of
    /// its own, it just has to be the same order every time and on every
    /// backend. Bytewise is what makes that last part true — a SQL backend
    /// sorting text under its database collation orders `-`, `_` and case
    /// differently from every backend that compares the raw bytes, so it must
    /// ask for the byte order explicitly.
    ///
    /// Ties are rare rather than routine: a backend that stamps `created_at`
    /// per write has to land two writes inside one tick of its clock to
    /// produce one. The tie-break is here so that the order is defined when
    /// that happens, not because it happens often.
    ///
    /// Every filter is optional and narrows the set: `checkpoint_id` to a
    /// single id, `created_after` inclusive, `created_before` exclusive — a
    /// half-open window, so back-to-back pages tile a time range without
    /// double-counting the boundary.
    async fn list_checkpoints(
        &self,
        instance_id: &str,
        checkpoint_id: Option<&str>,
        limit: i64,
        offset: i64,
        created_after: Option<DateTime<Utc>>,
        created_before: Option<DateTime<Utc>>,
    ) -> Result<Vec<CheckpointRecord>, CoreError>;

    /// Count what [`Self::list_checkpoints`] would return for the same
    /// filters, ignoring `limit`/`offset`.
    ///
    /// The total a paginating caller reports, not the size of the page it
    /// just read.
    async fn count_checkpoints(
        &self,
        instance_id: &str,
        checkpoint_id: Option<&str>,
        created_after: Option<DateTime<Utc>>,
        created_before: Option<DateTime<Utc>>,
    ) -> Result<i64, CoreError>;

    /// Page through an instance's user-visible checkpoints (excluding internal
    /// `Kind::Capture` branch pairs such as `_c`, `x_c`, `each~i_c`) along with
    /// the total count matching the filter.
    async fn list_visible_checkpoints(
        &self,
        instance_id: &str,
        checkpoint_id: Option<&str>,
        limit: i64,
        offset: i64,
        created_after: Option<DateTime<Utc>>,
        created_before: Option<DateTime<Utc>>,
    ) -> Result<(Vec<CheckpointRecord>, i64), CoreError> {
        if checkpoint_id.is_some_and(checkpoint_scope::is_capture_checkpoint) {
            return Ok((Vec::new(), 0));
        }
        let checkpoints: Vec<CheckpointRecord> = self
            .list_checkpoints(
                instance_id,
                checkpoint_id,
                limit,
                offset,
                created_after,
                created_before,
            )
            .await?
            .into_iter()
            .filter(|cp| !checkpoint_scope::is_capture_checkpoint(&cp.checkpoint_id))
            .collect();
        let total = self
            .count_checkpoints(instance_id, checkpoint_id, created_after, created_before)
            .await
            .unwrap_or(checkpoints.len() as i64);
        Ok((checkpoints, total))
    }

    /// A number that rises whenever the instance stores a new checkpoint row,
    /// and does not fall when recording a composite step's result deletes the
    /// rows inside it (see [`Self::record_checkpoint`]).
    ///
    /// Recovery compares it across restarts to tell an instance that moved
    /// forward from one stuck in a crash loop. A row count cannot do that once
    /// rows are collapsed: it falls while the run makes progress.
    ///
    /// The default is [`Self::count_checkpoints`], which is right for a
    /// backend that never collapses rows.
    async fn checkpoint_progress(&self, instance_id: &str) -> Result<i64, CoreError> {
        self.count_checkpoints(instance_id, None, None, None).await
    }

    /// Append an event to an instance's timeline.
    ///
    /// `event.created_at` is the time the emitter observed, and an
    /// implementation must store it verbatim — never substituting its own
    /// write time. Readers order events by this
    /// timestamp, and [`Self::list_paired_records`] derives every duration from
    /// the delta between a record's paired start and end events, so a
    /// receive-time stamp silently reorders the timeline and rewrites every
    /// duration into the interval between two writes.
    async fn insert_event(&self, event: &EventRecord) -> Result<(), CoreError>;

    /// Append an event an execution emits (its heartbeats, custom and debug
    /// events, terminal events), fenced by `owner` in the same statement
    /// (see [`ExecutionWriter`]). Host-side writers use [`Self::insert_event`].
    ///
    /// The default is unfenced, for test doubles.
    async fn append_execution_event(
        &self,
        event: &EventRecord,
        owner: ExecutionWriter<'_>,
    ) -> Result<(), CoreError> {
        unfenced_default(owner, "append_execution_event")?;
        self.insert_event(event).await
    }

    /// Store a fresh lifecycle command, replacing the previous slot. An unacknowledged
    /// cancellation dominates subsequent commands and retains its identity and payload.
    async fn insert_signal(
        &self,
        instance_id: &str,
        signal_type: SignalType,
        payload: &[u8],
    ) -> Result<(), CoreError>;

    /// Read the lifecycle command waiting for an instance, if one is.
    ///
    /// Only *unacknowledged* commands: once
    /// [`Self::acknowledge_signal`] accepts one it must never be handed back.
    /// A guest acknowledges on read precisely so the command is consumed once,
    /// and redelivering a cancel or shutdown would re-suspend a relaunched
    /// instance on a command it already handled.
    async fn get_pending_signal(
        &self,
        instance_id: &str,
    ) -> Result<Option<SignalRecord>, CoreError>;

    /// Atomically acknowledge exactly the delivered command and apply its lifecycle
    /// transition and suspension event. Shutdown also schedules immediate wake.
    /// Returns false for a replaced/missing command, a type mismatch, or a transition
    /// that would revive a terminal instance. Repeating an accepted acknowledgment
    /// returns true without applying its transition again. No new receipt may
    /// overwrite an accepted terminal outcome, including cancellation receipts.
    async fn acknowledge_signal(
        &self,
        instance_id: &str,
        command_id: &str,
        signal_type: SignalType,
    ) -> Result<bool, CoreError> {
        Ok(self
            .apply_lifecycle_command(instance_id, command_id, signal_type)
            .await?
            .accepted())
    }

    /// Evaluate core command policy against locked state and atomically apply its
    /// effects. Return the typed disposition, retaining idempotency information.
    async fn apply_lifecycle_command(
        &self,
        instance_id: &str,
        command_id: &str,
        signal_type: SignalType,
    ) -> Result<crate::lifecycle::Decision, CoreError>;

    /// [`Self::apply_lifecycle_command`], acknowledged by the execution
    /// `owner` names: refused as [`CoreError::Superseded`] unless it still
    /// holds the run, so a lost executor cannot pause or cancel for its
    /// replacement.
    async fn apply_owned_lifecycle_command(
        &self,
        instance_id: &str,
        command_id: &str,
        signal_type: SignalType,
        owner: ExecutionWriter<'_>,
    ) -> Result<crate::lifecycle::Decision, CoreError> {
        unfenced_default(owner, "apply_owned_lifecycle_command")?;
        self.apply_lifecycle_command(instance_id, command_id, signal_type)
            .await
    }

    /// Evaluate the core parking guard and commit suspension metadata and its
    /// deadline atomically. A concurrent terminal transition cannot be overwritten.
    async fn park_instance(
        &self,
        instance_id: &str,
        request: crate::lifecycle::ParkRequest,
    ) -> Result<crate::lifecycle::Decision, CoreError>;

    /// Park with the exact signal identities that can resume this execution.
    /// Managed-input backends must atomically persist this association and
    /// schedule a wake for a response accepted before the park.
    async fn park_instance_on_signals(
        &self,
        instance_id: &str,
        request: crate::lifecycle::ParkRequest,
        _signals: &[String],
    ) -> Result<crate::lifecycle::Decision, CoreError> {
        if self.input_requests().is_some() {
            return Err(CoreError::PersistenceError {
                operation: "park_instance_on_signals".into(),
                details: "managed input parking is not implemented".into(),
            });
        }
        self.park_instance(instance_id, request).await
    }

    /// Park with every target that can wake this execution, in one step:
    /// [`Self::park_instance_on_signals`] for `targets.signal_ids`, plus the
    /// instance waits `targets.wait_ids` of a
    /// [`crate::lifecycle::ParkReason::Instances`] park.
    ///
    /// In the park's own transaction a backend with instance waits evaluates
    /// each wait (persisting a resolution the first time) and schedules an
    /// immediate wake when one already resolved, is closed or is missing, so
    /// a target that finished between the wait's registration and this park
    /// is never lost. Later, a target finishing wakes the parked run when
    /// its wait holds; a paused run (no suspension reason) is never woken.
    ///
    /// Without wait ids this is exactly [`Self::park_instance_on_signals`];
    /// backends without instance waits refuse wait ids.
    async fn park_instance_on_targets(
        &self,
        instance_id: &str,
        request: crate::lifecycle::ParkRequest,
        targets: ParkTargets<'_>,
    ) -> Result<crate::lifecycle::Decision, CoreError> {
        if !targets.wait_ids.is_empty() {
            return Err(CoreError::PersistenceError {
                operation: "park_instance_on_targets".into(),
                details: "instance waits are not implemented by this backend".into(),
            });
        }
        self.park_instance_on_signals(instance_id, request, targets.signal_ids)
            .await
    }

    /// Park the execution holding `lease`, with the same targets and in the
    /// same transaction as [`Self::park_instance_on_targets`].
    ///
    /// Ownership is checked against the stored root lease under the instance
    /// row lock, never by the caller:
    /// - the lease is active: apply [`crate::lifecycle::park`] and record that
    ///   this execution parked ([`crate::lifecycle::TransitionOutcome::Applied`]);
    /// - this execution already parked and the instance is still suspended:
    ///   [`crate::lifecycle::TransitionOutcome::AlreadyApplied`], writing nothing, so
    ///   a retry after a lost acknowledgement is safe;
    /// - anything else (another epoch, a pause, a cancel, a terminal state):
    ///   [`crate::lifecycle::TransitionOutcome::Superseded`], writing nothing.
    async fn park_execution(
        &self,
        _lease: &invocations::InvocationLease,
        _request: crate::lifecycle::ParkRequest,
        _targets: ParkTargets<'_>,
    ) -> Result<crate::lifecycle::TransitionOutcome, CoreError> {
        Err(CoreError::PersistenceError {
            operation: "park_execution".into(),
            details: "owned parking is not implemented by this backend".into(),
        })
    }

    /// Complete, fail or suspend the run of the execution holding `lease`,
    /// appending its terminal `event` (if any) in the same transaction.
    /// `params.guard` is ignored: an active lease implies a running instance.
    ///
    /// Ownership is checked against the stored root lease under the instance
    /// row lock:
    /// - the lease is active: apply the transition, append the event, and
    ///   record on the lease that this execution moved the run to
    ///   `params.status` ([`crate::lifecycle::TransitionOutcome::Applied`]);
    /// - this execution already moved the run to `params.status` and it is
    ///   still there: [`crate::lifecycle::TransitionOutcome::AlreadyApplied`],
    ///   writing nothing, so a retry after a lost acknowledgement appends no
    ///   second event;
    /// - anything else: [`crate::lifecycle::TransitionOutcome::Superseded`],
    ///   writing nothing.
    ///
    /// Host-side writers (monitor, recovery, API commands) use
    /// [`Self::complete_instance`].
    async fn complete_execution(
        &self,
        _lease: &invocations::InvocationLease,
        _params: CompleteInstanceParams<'_>,
        _event: Option<&EventRecord>,
    ) -> Result<crate::lifecycle::TransitionOutcome, CoreError> {
        Err(CoreError::PersistenceError {
            operation: "complete_execution".into(),
            details: "owned completion is not implemented by this backend".into(),
        })
    }

    /// Atomically cancel suspended instances with pending cancel commands, clear
    /// their wake deadlines, and acknowledge those exact commands. Returns only
    /// newly cancelled instances. Active runs and terminal instances are untouched.
    /// `Some(id)` targets an API request; `None` recovers interrupted delivery in
    /// bounded batches. Locked instances may be skipped for the next recovery pass.
    async fn cancel_suspended_instances(
        &self,
        instance_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<CancelledInstance>, CoreError>;

    /// Atomically pause suspended instances with pending pause commands
    /// (decision D4: a parked run pauses immediately): acknowledge the exact
    /// command, keep the instance suspended, and clear its suspension reason
    /// and wake, so no timer or signal relaunches it until an explicit resume.
    /// Returns only newly paused instances; running and terminal instances
    /// keep their command. `Some(id)` targets an API request; `None` recovers
    /// interrupted delivery in bounded batches.
    async fn pause_suspended_instances(
        &self,
        _instance_id: Option<&str>,
        _limit: i64,
    ) -> Result<Vec<PausedInstance>, CoreError> {
        Err(CoreError::PersistenceError {
            operation: "pause_suspended_instances".into(),
            details: "parked pause is not implemented by this backend".into(),
        })
    }

    /// Replace the retained value at an instance/checkpoint address. Last write
    /// wins; every successful write receives a fresh signal ID, even for identical
    /// payloads. This is neither a queue nor retry deduplication. Returns that ID.
    async fn put_custom_signal(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
        payload: &[u8],
    ) -> Result<String, CoreError>;

    /// Read the current retained value without consuming it. Replays see the
    /// same identity and payload until a later write replaces it. The checkpoint
    /// ID is an address; the returned signal ID identifies the stored value.
    async fn get_custom_signal(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
    ) -> Result<Option<CustomSignalRecord>, CoreError>;

    /// [`Self::get_pending_signal`] and [`Self::get_custom_signal`] for
    /// `checkpoint_id`, which a checkpoint call answers with: a store may read
    /// both at once.
    async fn get_signals(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
    ) -> Result<(Option<SignalRecord>, Option<CustomSignalRecord>), CoreError> {
        Ok((
            self.get_pending_signal(instance_id).await?,
            self.get_custom_signal(instance_id, checkpoint_id).await?,
        ))
    }

    /// Record that a durable step failed and is being retried: a record of
    /// the step, `X_r<attempt>`, beside its result `X` (`checkpoint_id`,
    /// which is a step's result: anything else is refused).
    ///
    /// An audit trail: nothing in this crate reads it back, and no execution
    /// decision depends on it. Re-saving the same `(checkpoint_id, attempt)`
    /// updates that record in place rather than appending a duplicate.
    async fn save_retry_attempt(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
        attempt: i32,
        error_message: Option<&str>,
    ) -> Result<(), CoreError>;

    /// [`Self::save_retry_attempt`] for an executing guest, fenced by `owner`
    /// in the same statement (see [`ExecutionWriter`]).
    ///
    /// The default is unfenced, for test doubles.
    async fn record_retry_attempt(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
        attempt: i32,
        error_message: Option<&str>,
        owner: ExecutionWriter<'_>,
    ) -> Result<(), CoreError> {
        unfenced_default(owner, "record_retry_attempt")?;
        self.save_retry_attempt(instance_id, checkpoint_id, attempt, error_message)
            .await
    }

    /// Page through instances, newest first, optionally narrowed to one
    /// tenant and/or one status.
    ///
    /// Ordered by `(created_at, instance_id)` descending, comparing the id
    /// **bytewise**. Without a total order, `offset` walks a set the store is
    /// free to re-shuffle between pages, and a paginating caller silently
    /// skips and repeats rows.
    ///
    /// The id is a tie-break and nothing more: its order carries no meaning
    /// of its own, it just has to be the same order every time and on every
    /// backend. Bytewise is what makes that last part true — a SQL backend
    /// sorting text under its database collation orders `-`, `_` and case
    /// differently from every backend that compares the raw bytes, so it must
    /// ask for the byte order explicitly.
    ///
    /// Ties are not exotic here: a bulk launch registers instances as fast as
    /// the store will take them, and whether two land inside one tick of its
    /// clock is a property of the clock rather than of the workload.
    ///
    /// The returned records carry no `input`, like
    /// [`Self::get_instance_meta`] — a listing that loaded every launch
    /// payload would pay for the one field none of its callers want.
    async fn list_instances(
        &self,
        tenant_id: Option<&str>,
        status: Option<InstanceStatus>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<InstanceRecord>, CoreError>;

    /// Whether the store is reachable and answering.
    async fn health_check(&self) -> Result<bool, CoreError>;

    /// Count the instances currently occupying a concurrency slot, meaning
    /// those that are `running`.
    ///
    /// `suspended` is deliberately excluded. Durable sleep and a signal-wait
    /// both park an instance there, parking is a steady state rather than a
    /// transient one, and a workflow can sit suspended for days while running
    /// no code and holding no host resource. Counting those rows would let a
    /// handful of long-parked workflows hold a concurrency cap closed
    /// indefinitely.
    ///
    /// A row left `running` by a crashed host still counts, and nothing in
    /// this crate reaps one — the heartbeat monitor that does lives in the
    /// embedding host.
    async fn count_active_instances(&self) -> Result<i64, CoreError>;

    /// Promote an instance to `running` on a relaunch, preserving its
    /// original `started_at`.
    ///
    /// For wake and resume, which promote from `suspended` — a state
    /// [`Self::mark_instance_started`] deliberately refuses. The default is the
    /// read-then-write this replaces; a backend that can do it in one operation
    /// should.
    async fn mark_instance_running(
        &self,
        instance_id: &str,
        started_at: DateTime<Utc>,
    ) -> Result<(), CoreError> {
        let started_at = match self.get_instance(instance_id).await {
            Ok(Some(instance)) => instance.started_at.unwrap_or(started_at),
            _ => started_at,
        };
        self.update_instance_status(
            instance_id,
            crate::domain::InstanceStatus::Running,
            Some(started_at),
        )
        .await
    }

    /// Promote an instance to `running`, but only if it has not already moved
    /// past the pre-run states. Returns whether the promotion applied.
    ///
    /// Exists because a detached launch returns as soon as the run is spawned:
    /// a workflow that parks immediately (a `Delay` or a `WaitForSignal`) can
    /// be `suspended` before the launching caller stamps `running`. Writing
    /// `running` unconditionally at that point resurrects a parked instance
    /// with no live process behind it, and the container monitor then fails it
    /// as a crash. Callers stamping `running` *after* a launch must use this;
    /// callers that stamp it *before* launching can use
    /// [`Persistence::update_instance_status`] directly.
    ///
    /// The default reads then writes, which is adequate for a backend whose
    /// store cannot express a guarded update in one operation. One that can
    /// should override it.
    async fn mark_instance_started(
        &self,
        instance_id: &str,
        started_at: DateTime<Utc>,
    ) -> Result<bool, CoreError> {
        match self.get_instance(instance_id).await? {
            Some(inst)
                if matches!(
                    inst.status,
                    InstanceStatus::Pending | InstanceStatus::Running
                ) =>
            {
                self.update_instance_status(
                    instance_id,
                    crate::domain::InstanceStatus::Running,
                    Some(inst.started_at.unwrap_or(started_at)),
                )
                .await?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Set the sleep_until timestamp for an instance.
    /// Terminal instances retain no wake deadline, including when this write
    /// races with cancellation or completion.
    async fn set_instance_sleep(
        &self,
        instance_id: &str,
        sleep_until: DateTime<Utc>,
    ) -> Result<(), CoreError> {
        self.schedule_wake(instance_id, sleep_until, crate::domain::WakeReason::Timer)
            .await
    }

    /// Atomically persist a wake deadline and its host-side cause. Terminal
    /// instances retain no scheduled wake. A wake reason is never a guest signal.
    async fn schedule_wake(
        &self,
        instance_id: &str,
        deadline: DateTime<Utc>,
        reason: crate::domain::WakeReason,
    ) -> Result<(), CoreError>;

    /// Wake an unmanaged signal waiter under the same lock as lifecycle changes.
    /// Preserve a scheduler claim already handed off for the current park.
    async fn schedule_signal_wake(&self, _instance_id: &str) -> Result<bool, CoreError> {
        Err(CoreError::PersistenceError {
            operation: "schedule_signal_wake".into(),
            details: "conditional signal wake is not implemented".into(),
        })
    }

    /// Return a claimed wake to the scheduler only if this exact lease is still
    /// current. A pause, terminal transition, enqueue or newer claim wins over
    /// a late failed-launch/drain retry.
    async fn reschedule_claimed_wake(
        &self,
        _instance_id: &str,
        _claimed_until: DateTime<Utc>,
        _retry_at: DateTime<Utc>,
        _reason: crate::domain::WakeReason,
    ) -> Result<bool, CoreError> {
        Err(CoreError::PersistenceError {
            operation: "reschedule_claimed_wake".into(),
            details: "conditional wake retry is not implemented".into(),
        })
    }

    /// Clear the sleep_until timestamp for an instance.
    async fn clear_instance_sleep(&self, instance_id: &str) -> Result<(), CoreError>;

    /// Atomically claim one due sleeping instance before waking it.
    ///
    /// The per-row form, for a caller that already holds a single instance id.
    /// The scheduler's wake path claims a whole batch at once — see
    /// [`Persistence::claim_sleeping_instances_due`], which is what it calls.
    ///
    /// Clear `sleep_until` only while the instance is still suspended with a
    /// present `sleep_until` that is **already due** (`sleep_until <= now`),
    /// and report whether this caller won the claim: `true` if it did, `false`
    /// if another waker (or another scheduler sharing this store) already took
    /// it. Callers MUST launch only when this returns `true` — this is what
    /// prevents concurrent double-launch of the same instance. On a launch
    /// failure after a successful claim, re-stamp `sleep_until` via
    /// [`Persistence::schedule_wake`], carrying the instance's existing
    /// `wake_reason` over, so it is retried without losing why it was parked.
    ///
    /// The due-ness check is what makes a lease a lease: a batch claim pushes
    /// `sleep_until` into the future rather than clearing it, and an instance
    /// leased that way must lose a later claim until the lease expires.
    ///
    /// The test and the mutation must be **one indivisible operation** — a
    /// conditional statement whose own report of what it changed is the claim,
    /// or a claim taken under the store's own lock. Read-then-clear does not
    /// qualify: two callers can each read a claimable row before either clears
    /// it, and both win.
    ///
    /// There is deliberately no default. Double-launch protection is the whole
    /// reason this method exists, and a backend cannot inherit it from a
    /// composition of the other methods on this trait — only from a statement
    /// its own store executes indivisibly. A backend that genuinely cannot do
    /// that must say so by never claiming (`Ok(false)`), which parks instances
    /// rather than running them twice.
    async fn claim_sleeping_instance(&self, instance_id: &str) -> Result<bool, CoreError>;

    /// Get instances that are due to wake (sleep_until <= now).
    ///
    /// Selects without claiming, so two callers see the same rows. The wake
    /// path claims as it selects instead — see
    /// [`Persistence::claim_sleeping_instances_due`].
    async fn get_sleeping_instances_due(
        &self,
        limit: i64,
    ) -> Result<Vec<InstanceRecord>, CoreError>;

    /// Select **and claim** up to `limit` due sleeping instances in one step,
    /// leasing them until `retry_at`.
    ///
    /// This is the wake path: the scheduler relaunches exactly what this
    /// returns, and calls nothing else to decide what is due.
    ///
    /// `retry_at` must be strictly in the future. A lease already in the past
    /// leaves every claimed row immediately re-claimable, which is the
    /// double-launch this method exists to prevent; backends stamp what they
    /// are given and cannot repair it.
    ///
    /// Move `sleep_until` forward to `retry_at` rather than clearing it, so a
    /// caller that dies between claiming and launching does not strand its
    /// batch: the rows simply become due again when the lease expires. Clearing
    /// leaves a row `suspended` with no deadline, which is exactly what a
    /// signal waiter looks like, so no sweep can tell them apart — the wake
    /// scan skips it for having no deadline and the retention sweep skips it
    /// for not being terminal, and the instance is parked for good.
    ///
    /// Every returned record is already claimed — the caller owns it and must
    /// launch it, exactly as if [`Persistence::claim_sleeping_instance`] had
    /// returned `true` — and carries its new `retry_at` deadline, not the one
    /// it was selected on. On a launch failure, re-stamp `sleep_until` via
    /// [`Persistence::schedule_wake`], passing the record's own existing
    /// `wake_reason`, so the instance is retried sooner than the lease would.
    /// Not [`Persistence::set_instance_sleep`]: that one hardcodes
    /// [`crate::domain::WakeReason::Timer`], so re-stamping through it would
    /// rewrite why the instance was parked in the first place.
    ///
    /// Separate from `get_sleeping_instances_due` + `claim_sleeping_instance`
    /// because a scheduler that polls back-to-back (rather than sleeping a
    /// fixed interval between batches) keeps re-selecting rows whose claim has
    /// not landed yet. Folding the claim into the selecting statement removes
    /// that window entirely, and costs one round trip per batch instead of one
    /// per instance.
    ///
    /// The selection and the lease must be **one indivisible operation** — a
    /// single statement that returns the rows it just stamped, or a claim taken
    /// under the store's own lock.
    ///
    /// There is deliberately no default. Composing the two operations above
    /// cannot produce this contract: the per-row claim clears `sleep_until` and
    /// the re-stamp is a second statement, so a caller that dies between them
    /// strands that row in precisely the undetectable state described above. A
    /// backend inherits the batch shape but not the guarantee, which is the
    /// failure this signature exists to prevent.
    ///
    /// A backend that cannot select and lease indivisibly must refuse at
    /// startup. It must **not** quietly return an empty `Vec` forever: nothing
    /// distinguishes that from a store with nothing due, so the scheduler logs
    /// an ordinary idle poll while every durable sleep silently never wakes —
    /// no error, no metric, no failed instance.
    async fn claim_sleeping_instances_due(
        &self,
        limit: i64,
        retry_at: DateTime<Utc>,
    ) -> Result<Vec<InstanceRecord>, CoreError>;

    /// [`Self::claim_sleeping_instances_due`], of `tenants`' instances only
    /// when given: a process serving some tenants of a store that others
    /// share never wakes another's runs, which it has neither the keys nor
    /// the routing for. A backend that cannot filter refuses a list rather
    /// than claim every tenant's.
    async fn claim_sleeping_instances_due_of(
        &self,
        limit: i64,
        retry_at: DateTime<Utc>,
        tenants: Option<&[String]>,
    ) -> Result<Vec<InstanceRecord>, CoreError> {
        match tenants {
            None => self.claim_sleeping_instances_due(limit, retry_at).await,
            Some(_) => Err(CoreError::PersistenceError {
                operation: "claim_sleeping_instances_due_of".into(),
                details: "this store cannot claim by tenant".into(),
            }),
        }
    }

    /// List events for an instance with filtering and pagination.
    ///
    /// Events are returned in reverse chronological order (newest first).
    async fn list_events(
        &self,
        instance_id: &str,
        filter: &ListEventsFilter,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<EventRecord>, CoreError>;

    /// Count events for an instance with filtering.
    async fn count_events(
        &self,
        instance_id: &str,
        filter: &ListEventsFilter,
    ) -> Result<i64, CoreError>;

    // ========================================================================
    // Paired Records
    // ========================================================================

    /// List an instance's paired records, joining each start event to the end
    /// event that shares its correlation id within the same scope.
    ///
    /// `vocabulary` names the subtypes and payload keys of the caller's event
    /// protocol; this crate reads them and interprets none of them.
    async fn list_paired_records(
        &self,
        instance_id: &str,
        vocabulary: &EventVocabulary,
        filter: &ListPairedRecordsFilter,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<PairedRecordSummary>, CoreError>;

    /// Count an instance's paired records under the same filter.
    async fn count_paired_records(
        &self,
        instance_id: &str,
        vocabulary: &EventVocabulary,
        filter: &ListPairedRecordsFilter,
    ) -> Result<i64, CoreError>;

    // ========================================================================
    // Data Retention / Cleanup (optional - default implementations no-op)
    // ========================================================================

    /// One page of a retention pass: up to `limit` terminal instances
    /// (completed, failed, cancelled) that finished before `older_than`,
    /// strictly after `after`, in `(finished_at, instance_id)` order.
    ///
    /// Each row read is either eligible for deletion or pinned. A child
    /// (`parent` set) is pinned while its parent exists and is not terminal,
    /// or finished at or after `older_than`: a finished child stays readable
    /// until its parent is terminal, and its age counts from the later of
    /// the two finishes. Pinning is one level deep (a grandchild depends on
    /// its own parent only) and a missing parent counts as terminal.
    ///
    /// The caller starts a pass with `after = None` and follows
    /// [`RetentionPage::next`] until it is `None`, so pinned rows are read
    /// once per pass rather than once per page.
    async fn get_terminal_instances_older_than(
        &self,
        _older_than: DateTime<Utc>,
        _after: Option<&RetentionCursor>,
        _limit: i64,
    ) -> Result<RetentionPage, CoreError> {
        // Default: nothing to sweep (no cleanup supported)
        Ok(RetentionPage::default())
    }

    /// One page of a prune pass: strip the bulky, no-longer-needed data of
    /// terminal children that retention would already have deleted were they
    /// not pinned, and keep their `instances` row and outcome.
    ///
    /// A child is on the page when it is terminal, finished before
    /// `older_than` by its own `finished_at`, and its parent (same tenant)
    /// exists and is not terminal: the inverse of the retention pin in
    /// [`Self::get_terminal_instances_older_than`], narrowed to live parents.
    /// A child of a recently finished parent is left alone; retention deletes
    /// it outright soon.
    ///
    /// Pruning drops the child's checkpoints, lifecycle and custom signals,
    /// closed input requests, input park, invocation lease and attempts, and
    /// clears its `input` and `stderr`. It keeps the row itself (status,
    /// output, error, termination reason, parent link, run label, metadata),
    /// its events, and its accepted input requests, whose receipts a replayed
    /// `send-signal` still returns; so `get` and `wait` read the same result
    /// before and after.
    ///
    /// Up to `limit` children strictly after `after`, in `(finished_at,
    /// instance_id)` order, one transaction per page. The caller starts with
    /// `after = None` and follows [`PrunePage::next`] until it is `None`.
    /// Pruning an already pruned child changes nothing.
    async fn prune_pinned_terminal(
        &self,
        _older_than: DateTime<Utc>,
        _after: Option<&RetentionCursor>,
        _limit: i64,
    ) -> Result<PrunePage, CoreError> {
        Ok(PrunePage::default())
    }

    /// Delete up to `limit` external outcomes published before `older_than`
    /// whose parent is terminal and finished before `older_than`, or gone:
    /// the same pin as [`Self::get_terminal_instances_older_than`], aged by
    /// `published_at`. Returns how many were removed; callers loop until it
    /// is below `limit`.
    async fn delete_external_outcomes_older_than(
        &self,
        _older_than: DateTime<Utc>,
        _limit: i64,
    ) -> Result<u64, CoreError> {
        Ok(0)
    }

    /// Delete instances by their IDs.
    ///
    /// Implementations must also remove the instances' checkpoints, events,
    /// lifecycle signals, custom signals, and retry history. Host-owned
    /// associations must be cleaned up by the host as part of its deletion flow.
    ///
    /// Returns the count of deleted instances.
    async fn delete_instances_batch(&self, _instance_ids: &[String]) -> Result<u64, CoreError> {
        // Default: no-op (no deletion supported)
        Ok(0)
    }

    /// Delete the paired events named by `vocabulary` older than `older_than`,
    /// up to `limit` rows.
    ///
    /// These payloads dominate event storage — on a large run they are the
    /// great majority of rows — but they are only read while a run is recent.
    /// Ageing them out on their own, shorter window keeps event storage bounded
    /// during a burst without touching the lifecycle events (`completed`,
    /// `failed`, `suspended`) that are the run's durable history, and without
    /// reducing what producers record in the first place.
    ///
    /// Only the vocabulary's start and end subtypes are removed; this crate
    /// picks no subtypes of its own.
    ///
    /// Callers should loop until this returns fewer than `limit`.
    ///
    /// Returns the count of deleted events.
    async fn delete_paired_events_older_than(
        &self,
        _vocabulary: &EventVocabulary,
        _older_than: DateTime<Utc>,
        _limit: i64,
    ) -> Result<u64, CoreError> {
        // Default: no-op (no retention supported)
        Ok(0)
    }

    /// Atomically prepare a failed instance for manual retry from `plan.from_step`:
    /// archive prior step records for `plan.target_step_ids` into
    /// `instance_step_attempts`, truncate checkpoints/events/state writes/waits
    /// belonging to `plan.target_step_ids`, and reset the instance to
    /// `Suspended` with `WakeReason::ManualResume` and retry tracking columns.
    async fn prepare_retry_from_step(
        &self,
        _tenant_id: &str,
        instance_id: &str,
        _plan: &RetryTruncationPlan,
        _vocabulary: &EventVocabulary,
    ) -> Result<RetryPrepareOutcome, CoreError> {
        Err(CoreError::PersistenceError {
            operation: "prepare_retry_from_step".into(),
            details: format!("retry_from_step is not supported by this backend ({instance_id})"),
        })
    }

    /// List archived step attempts recorded across retries for `instance_id`.
    async fn list_step_attempts(
        &self,
        _tenant_id: &str,
        _instance_id: &str,
    ) -> Result<Vec<StepAttemptRecord>, CoreError> {
        Ok(Vec::new())
    }
}

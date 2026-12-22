//! Execution Engine
//!
//! Single source of truth for workflow execution. Responsible for:
//! - Queuing async executions onto the Valkey trigger stream.
//! - Running synchronous executions end-to-end via the Runtime client.
//! - Proxying execution status / list / stop / pause / resume calls through
//!   the Runtara Management SDK.
//!
//! Sync and async entrypoints are thin wrappers around this engine — see
//! `ExecutionEngine::queue`, `ExecutionEngine::run_sync`, and the various
//! status / lifecycle helpers.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use dashmap::DashMap;
use serde_json::Value;
use sqlx::PgPool;
use tracing::{debug, info, instrument, warn};
use uuid::Uuid;

use crate::runtime_types::{ListInstancesOptions, ListInstancesOrder};

use crate::api::dto::executions::ExecutionFilters;
use crate::api::dto::trigger_event::TriggerEvent;
use crate::api::dto::workflows::{
    PageWorkflowInstanceHistoryDto, ValidationErrorDto, WorkflowInstanceDto,
    validate_workflow_inputs,
};
use crate::api::repositories::trigger_stream::TriggerStreamPublisher;
use crate::api::repositories::workflows::{CompilationStatus, WorkflowRepository};
use crate::product_events::{ActorType, EventSource, EventType, ProductEvent, ProductEventSink};
use crate::runtime_client::{RuntimeClient, RuntimeError};
use crate::workers::execution_outbox::{
    EnqueuedExecution, ExecutionOutbox, ExecutionOutboxError, source_idempotency_key,
};
use crate::workers::runtara_dto::{
    ExecutionWithMetadata, enrich_pending_input, execution_statuses_to_runtara, parse_image_id,
    runtara_info_to_dto, runtara_info_to_execution_with_metadata,
    runtara_instance_to_dto_with_info,
};
use runtara_environment::execution_timeout::ExecutionTimeoutSeconds;
use runtara_workflows::input_validation::validate_workflow_start_inputs;

mod control_start;
pub(crate) mod workflow_tools;
pub use control_start::{
    ChildStart, START_FINGERPRINT_PREFIX, StartChildError, StartedChild, control_start_key,
    lineage_depth, normalize_start,
};

/// Recover workflow identity from an artifact-qualified runtime image name.
///
/// The server database retains only the currently selected image ID for a
/// workflow version.  Older instances still retain their Environment image
/// name, whose readable prefix is durable provenance for listings after a
/// recompile.
fn workflow_info_from_image_name(image_name: &str) -> Option<(String, i32)> {
    let (workflow_id, version) = parse_image_id(image_name);
    (!workflow_id.is_empty() && version > 0).then_some((workflow_id, version))
}

/// Result of workflow execution (native path; currently unused by the server).
#[derive(Debug)]
pub struct ExecutionResult {
    pub success: bool,
    pub output: Option<Value>,
    pub error: Option<String>,
    pub duration_seconds: f64,
    /// Peak memory usage in MB (from cgroup metrics)
    pub max_memory_mb: Option<f64>,
    /// CPU usage in milliseconds (from cgroup metrics)
    pub cpu_usage_ms: Option<f64>,
}

/// Unified error surface for the execution engine.
///
/// This is a superset of the previous `ExecutionError` (engine), the
/// `ServiceError` in `api/services/executions.rs`, and the `ServiceError`
/// from `api/services/workflows.rs` that was reused by the sync path.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub enum ExecutionError {
    ValidationError(String),
    RunLabelConflict,
    WorkflowValidationError {
        message: String,
        errors: Vec<ValidationErrorDto>,
    },
    NotFound(String),
    WorkflowNotFound(String),
    BinaryNotFound(String),
    CompilationFailed(String),
    CompilationTimeout(String),
    NotCompiled {
        workflow_id: String,
        version: i32,
        compilation_queued: bool,
    },
    /// The workflow cannot run as authored — no steps, an unreachable entry
    /// point, and so on. Permanent until the graph is edited, and reported to
    /// the author rather than alerted on.
    WorkflowNotRunnable {
        workflow_id: String,
        version: i32,
        error: String,
    },
    /// A guarded trigger lost the durable workflow-wide launch race.
    SingleInstanceActive,
    /// The workflow refuses a run for a label another run holds, or one
    /// that has completed (`labelConcurrency: refuse` or `once`).
    LabelRefused(String),
    /// The workflow requires a run label (`labelRequired`), and the start
    /// carries none.
    LabelRequired(String),
    RuntimeError(String),
    DatabaseError(String),
    NotConnected(String),
    /// Refused: over the tenant's `max_concurrent_executions`, or the
    /// tenant is not served now. Carries the [`crate::limit_error::Refusal`]
    /// so the handler can render its body via `refusal.json_body()`.
    Refused(crate::limit_error::Refusal),
    /// Instance is not in `failed` state (for `retry`).
    NotFailed(String),
    /// Requested step number is out of range (for `retry`).
    InvalidStep(String),
    /// State changed concurrently or another operation conflicts with this one.
    Conflict(String),
}

impl std::fmt::Display for ExecutionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExecutionError::RunLabelConflict => {
                write!(f, "Idempotent start conflicts with the original runLabel")
            }
            ExecutionError::ValidationError(msg) => write!(f, "Validation error: {}", msg),
            ExecutionError::WorkflowValidationError { message, .. } => {
                write!(f, "Workflow validation failed: {}", message)
            }
            ExecutionError::NotFound(msg) => write!(f, "Not found: {}", msg),
            ExecutionError::WorkflowNotFound(msg) => write!(f, "Workflow not found: {}", msg),
            ExecutionError::BinaryNotFound(msg) => write!(f, "Binary not found: {}", msg),
            ExecutionError::CompilationFailed(msg) => write!(f, "Compilation failed: {}", msg),
            ExecutionError::CompilationTimeout(msg) => write!(f, "Compilation timeout: {}", msg),
            ExecutionError::NotCompiled {
                workflow_id,
                version,
                compilation_queued,
            } => {
                write!(
                    f,
                    "Workflow '{}' version {} not compiled (compilation queued: {})",
                    workflow_id, version, compilation_queued
                )
            }
            ExecutionError::WorkflowNotRunnable {
                workflow_id,
                version,
                error,
            } => {
                write!(
                    f,
                    "Workflow '{}' version {} cannot run: {}",
                    workflow_id, version, error
                )
            }
            ExecutionError::SingleInstanceActive => {
                write!(f, "single-instance workflow already has active work")
            }
            ExecutionError::LabelRefused(reason) => write!(f, "{reason}"),
            ExecutionError::LabelRequired(reason) => write!(f, "{reason}"),
            ExecutionError::RuntimeError(msg) => write!(f, "Runtime error: {}", msg),
            ExecutionError::DatabaseError(msg) => write!(f, "Database error: {}", msg),
            ExecutionError::NotConnected(msg) => write!(f, "Not connected: {}", msg),
            ExecutionError::Refused(refusal) => write!(f, "{}", refusal.message()),
            ExecutionError::NotFailed(status) => {
                write!(f, "Instance is not failed (current status: {status})")
            }
            ExecutionError::InvalidStep(msg) => write!(f, "{msg}"),
            ExecutionError::Conflict(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for ExecutionError {}

impl ExecutionError {
    /// Default HTTP status mapping for this error.
    ///
    /// Handlers are free to override this when they want a more specific
    /// status (e.g. `503 SERVICE_UNAVAILABLE` for `NotConnected`). Unless a
    /// handler opts out, this is the recommended mapping.
    pub fn http_status(&self) -> StatusCode {
        match self {
            ExecutionError::RunLabelConflict => StatusCode::CONFLICT,
            ExecutionError::ValidationError(_) => StatusCode::BAD_REQUEST,
            ExecutionError::WorkflowValidationError { .. } => StatusCode::BAD_REQUEST,
            ExecutionError::NotFound(_) => StatusCode::NOT_FOUND,
            ExecutionError::WorkflowNotFound(_) => StatusCode::NOT_FOUND,
            ExecutionError::BinaryNotFound(_) => StatusCode::NOT_FOUND,
            ExecutionError::CompilationFailed(_) => StatusCode::INTERNAL_SERVER_ERROR,
            ExecutionError::CompilationTimeout(_) => StatusCode::GATEWAY_TIMEOUT,
            ExecutionError::NotCompiled { .. } => StatusCode::CONFLICT,
            ExecutionError::WorkflowNotRunnable { .. } => StatusCode::UNPROCESSABLE_ENTITY,
            ExecutionError::SingleInstanceActive => StatusCode::CONFLICT,
            ExecutionError::LabelRefused(_) => StatusCode::CONFLICT,
            ExecutionError::LabelRequired(_) => StatusCode::BAD_REQUEST,
            ExecutionError::RuntimeError(_) => StatusCode::INTERNAL_SERVER_ERROR,
            ExecutionError::DatabaseError(_) => StatusCode::INTERNAL_SERVER_ERROR,
            ExecutionError::NotConnected(_) => StatusCode::SERVICE_UNAVAILABLE,
            ExecutionError::Refused(refusal) => refusal.status(),
            ExecutionError::NotFailed(_) => StatusCode::CONFLICT,
            ExecutionError::InvalidStep(_) => StatusCode::UNPROCESSABLE_ENTITY,
            ExecutionError::Conflict(_) => StatusCode::CONFLICT,
        }
    }

    /// Stable machine-readable error code for HTTP error envelopes.
    pub fn code(&self) -> &'static str {
        match self {
            ExecutionError::RunLabelConflict => "run_label_conflict",
            ExecutionError::ValidationError(_) => "validation_error",
            ExecutionError::WorkflowValidationError { .. } => "workflow_validation_error",
            ExecutionError::NotFound(_) => "not_found",
            ExecutionError::WorkflowNotFound(_) => "workflow_not_found",
            ExecutionError::BinaryNotFound(_) => "binary_not_found",
            ExecutionError::CompilationFailed(_) => "compilation_failed",
            ExecutionError::CompilationTimeout(_) => "compilation_timeout",
            ExecutionError::NotCompiled { .. } => "not_compiled",
            ExecutionError::WorkflowNotRunnable { .. } => "workflow_not_runnable",
            ExecutionError::SingleInstanceActive => "single_instance_active",
            ExecutionError::LabelRefused(_) => "label_refused",
            ExecutionError::LabelRequired(_) => "label_required",
            ExecutionError::RuntimeError(_) => "runtime_error",
            ExecutionError::DatabaseError(_) => "database_error",
            ExecutionError::NotConnected(_) => "not_connected",
            ExecutionError::Refused(refusal) => refusal.code(),
            ExecutionError::NotFailed(_) => "not_failed",
            ExecutionError::InvalidStep(_) => "invalid_step",
            ExecutionError::Conflict(_) => "conflict",
        }
    }
}

/// Trigger source classification used to dispatch to the matching
/// `TriggerEvent::*` factory.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum TriggerSource {
    HttpApi,
    Session,
    Webhook,
    Cron,
    Replay { original_instance_id: String },
}

/// Request to queue an async workflow execution onto the trigger stream.
pub struct QueueRequest<'a> {
    /// Immutable optional execution reference, validated at start.
    pub run_label: Option<String>,

    pub tenant_id: &'a str,
    pub workflow_id: &'a str,
    pub version: Option<i32>,
    pub inputs: Value,
    pub debug: bool,
    pub correlation_id: Option<String>,
    /// Optional stable source identity (for example an HTTP Idempotency-Key).
    /// When absent the generated/caller-supplied instance ID remains the
    /// idempotency identity for this one queue submission.
    pub idempotency_key: Option<String>,
    pub trigger_source: TriggerSource,
    /// Optional caller-provided identity for idempotent queueing. Environment
    /// deduplicates starts by instance ID, so retries can safely republish the
    /// trigger without creating a second execution history entry.
    pub instance_id: Option<Uuid>,
    /// Optional within-tenant permission set narrowing what this run (and any
    /// children it starts) may reach. Intersected with any automatic API-key
    /// scope ceiling for the verified caller.
    pub permissions: Option<runtara_dsl::run_permissions::RunPermissions>,
}

/// Result of queuing an execution.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct QueuedExecution {
    pub instance_id: Uuid,
    pub status: String,
    pub workflow_id: String,
    pub version: i32,
}

/// Outcome of submitting a detached execution to Environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetachedExecution {
    /// This call reserved the instance ID and launched the process.
    Started(String),
    /// Environment had already accepted this instance ID, so no process was
    /// launched by this replayed trigger delivery.
    Deduplicated(String),
}

impl DetachedExecution {
    pub fn instance_id(&self) -> &str {
        match self {
            Self::Started(instance_id) | Self::Deduplicated(instance_id) => instance_id,
        }
    }
}

/// Request for synchronous execution via `ExecutionEngine::run_sync`.
pub struct SyncRequest<'a> {
    /// Immutable optional execution reference, validated at start.
    pub run_label: Option<String>,

    pub tenant_id: &'a str,
    pub workflow_id: &'a str,
    pub version: Option<i32>,
    pub inputs: Value,
    /// Optional within-tenant permission set narrowing what this run (and any
    /// children it starts) may reach. Intersected with any automatic API-key
    /// scope ceiling for the verified caller.
    pub permissions: Option<runtara_dsl::run_permissions::RunPermissions>,
}

/// Metrics reported for a synchronous execution.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SyncExecutionMetrics {
    pub execution_duration_seconds: f64,
    pub max_memory_mb: f64,
    pub total_duration_seconds: f64,
}

/// Result of `ExecutionEngine::run_sync` — the full synchronous execution
/// output. Handlers adapt this into their own wire types.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SyncExecution {
    pub success: bool,
    pub outputs: Value,
    pub error: Option<String>,
    pub stderr: Option<String>,
    pub metrics: SyncExecutionMetrics,
}

/// What a lifecycle command did: the public API's `data.outcome` and
/// control's `command-outcome`. Acceptance is not arrival: `requested` means
/// the target applies it at its next checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CommandEffect {
    /// The target applies it at its next checkpoint.
    Requested,
    /// It took effect at once (a parked run paused, a parked or queued run
    /// cancelled, a paused run relaunched).
    Applied,
    /// The target was already in the requested state.
    Unchanged,
    /// The target had already finished; nothing changed.
    AlreadyTerminal,
}

impl CommandEffect {
    /// Wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Requested => "requested",
            Self::Applied => "applied",
            Self::Unchanged => "unchanged",
            Self::AlreadyTerminal => "already_terminal",
        }
    }
}

/// Result of `ExecutionEngine::stop`.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub enum StopOutcome {
    AlreadyStopped {
        status: String,
    },
    Stopped {
        previous_status: String,
        effect: CommandEffect,
    },
}

/// Result of `ExecutionEngine::pause`.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub enum PauseOutcome {
    Paused {
        previous_status: String,
        effect: CommandEffect,
    },
    AlreadyPaused,
    NotPausable {
        status: String,
    },
}

/// Result of `ExecutionEngine::resume`.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub enum ResumeOutcome {
    Resumed {
        previous_status: String,
    },
    AlreadyRunning,
    NotResumable {
        status: String,
    },
    /// A `require_paused` resume of a run that is suspended without being
    /// explicitly paused (parked on a timer or a signal).
    NotPaused,
}

fn status_name(status: runtara_core::domain::InstanceStatus) -> String {
    format!("{status:?}").to_lowercase()
}

async fn tenant_instance(
    client: &RuntimeClient,
    tenant_id: &str,
    instance_id: &str,
) -> Result<runtara_environment::control_reads::ControlInstance, ExecutionError> {
    client
        .control_instance(tenant_id, instance_id, 0, 0)
        .await
        .map_err(|e| ExecutionError::DatabaseError(format!("Failed to read instance: {e}")))?
        .ok_or_else(|| ExecutionError::NotFound(format!("Instance not found: {instance_id}")))
}

/// Why a Stop from the API stops a run.
const STOP_REASON: &str = "Stopped by runtara-server";

/// Cancel an instance of `tenant_id`, forcing the stop after `grace_seconds`
/// (0-3600) with `reason`. Shared by the public API and control `cancel`.
pub async fn stop_for(
    client: &RuntimeClient,
    tenant_id: &str,
    instance_id: &str,
    grace_seconds: u32,
    reason: &str,
) -> Result<StopOutcome, ExecutionError> {
    let before = tenant_instance(client, tenant_id, instance_id).await?;
    if before.status.is_terminal() {
        return Ok(StopOutcome::AlreadyStopped {
            status: status_name(before.status),
        });
    }
    client
        .stop_instance_with(instance_id, grace_seconds, reason)
        .await
        .map_err(|e| ExecutionError::DatabaseError(format!("Failed to cancel instance: {e}")))?;
    let after = tenant_instance(client, tenant_id, instance_id).await?;
    info!(
        instance_id = %instance_id,
        previous_status = ?before.status,
        "Requested instance cancellation via runtara-environment"
    );
    Ok(StopOutcome::Stopped {
        previous_status: status_name(before.status),
        effect: if after.status.is_terminal() {
            CommandEffect::Applied
        } else {
            CommandEffect::Requested
        },
    })
}

/// Pause an instance of `tenant_id`. A parked (waiting) run pauses at once
/// (decision D4); a running one — or a launching (`Pending`) one when
/// `allow_pending` is true — pauses at its next checkpoint. Shared by the
/// public API (`allow_pending = true`) and control `pause` (`allow_pending = false`).
pub async fn pause_for(
    client: &RuntimeClient,
    tenant_id: &str,
    instance_id: &str,
    allow_pending: bool,
) -> Result<PauseOutcome, ExecutionError> {
    use runtara_environment::handlers::PauseInstanceOutcome as Env;
    let before = tenant_instance(client, tenant_id, instance_id).await?;
    let previous_status = status_name(before.status);
    if before.status.is_terminal()
        || (!allow_pending && before.status == runtara_core::domain::InstanceStatus::Pending)
    {
        return Ok(PauseOutcome::NotPausable {
            status: previous_status,
        });
    }
    let outcome = client
        .pause_instance_outcome(instance_id)
        .await
        .map_err(|e| ExecutionError::DatabaseError(format!("Failed to pause instance: {e}")))?;
    info!(instance_id = %instance_id, ?outcome, "Paused workflow instance");
    Ok(match outcome {
        Env::Applied => PauseOutcome::Paused {
            previous_status,
            effect: CommandEffect::Applied,
        },
        Env::Requested => PauseOutcome::Paused {
            previous_status,
            effect: CommandEffect::Requested,
        },
        Env::Unchanged => PauseOutcome::AlreadyPaused,
        Env::NotPausable { status } => PauseOutcome::NotPausable { status },
        Env::InstanceNotFound => {
            return Err(ExecutionError::NotFound(format!(
                "Instance not found: {instance_id}"
            )));
        }
    })
}

/// Resume a suspended instance of `tenant_id`; with `require_paused` (control
/// `resume`) only an explicitly paused one. Failed and cancelled runs are not
/// resumable.
pub async fn resume_for(
    client: &RuntimeClient,
    tenant_id: &str,
    instance_id: &str,
    require_paused: bool,
) -> Result<ResumeOutcome, ExecutionError> {
    use runtara_core::domain::InstanceStatus as Core;
    use runtara_environment::handlers::ResumeRejection;
    let before = tenant_instance(client, tenant_id, instance_id).await?;
    let previous_status = status_name(before.status);
    match before.status {
        Core::Running if require_paused => return Ok(ResumeOutcome::NotPaused),
        Core::Running => return Ok(ResumeOutcome::AlreadyRunning),
        Core::Suspended => {}
        _ if require_paused => return Ok(ResumeOutcome::NotPaused),
        _ => {
            return Ok(ResumeOutcome::NotResumable {
                status: previous_status,
            });
        }
    }
    let refused = client
        .resume_instance_with(instance_id, require_paused)
        .await
        .map_err(|e| ExecutionError::DatabaseError(format!("Failed to resume instance: {e}")))?;
    match refused {
        None => {
            info!(instance_id = %instance_id, "Resumed workflow instance");
            Ok(ResumeOutcome::Resumed { previous_status })
        }
        Some((Some(ResumeRejection::NotPaused), _)) => Ok(ResumeOutcome::NotPaused),
        Some((Some(ResumeRejection::NotSuspended { status }), _)) => {
            Ok(ResumeOutcome::NotResumable { status })
        }
        Some((Some(ResumeRejection::NotFound), _)) => Err(ExecutionError::NotFound(format!(
            "Instance not found: {instance_id}"
        ))),
        Some((None, message)) => Err(ExecutionError::DatabaseError(format!(
            "Failed to resume instance: {message}"
        ))),
    }
}

fn validate_instance_uuid(instance_id: &str) -> Result<(), ExecutionError> {
    Uuid::parse_str(instance_id).map(|_| ()).map_err(|_| {
        ExecutionError::ValidationError(
            "Invalid instance ID. Instance ID must be a valid UUID".to_string(),
        )
    })
}

fn is_runtime_instance_not_found(error: &crate::runtime_client::RuntimeError) -> bool {
    let message = error.to_string();
    message.to_ascii_lowercase().contains("not found") || message.contains("InstanceNotFound")
}

/// Execution engine — the single orchestrator for workflow execution.
type LiveEngineHandles = (
    Option<Arc<dyn crate::engine::Engine>>,
    Arc<crate::valkey::live_bus::LiveEventBus>,
);

pub struct ExecutionEngine {
    pool: PgPool,
    workflow_repo: Arc<WorkflowRepository>,
    runtime_client: Option<Arc<RuntimeClient>>,
    /// Stream availability is a prerequisite for synchronous callers: their
    /// durable request must be relayed to a trigger worker before this API can
    /// return a result. Publishing itself remains owned by [`ExecutionOutbox`]
    /// and its relay, never by an intake source.
    trigger_stream: Option<Arc<TriggerStreamPublisher>>,
    /// Durable source request + admission reservation writer.
    outbox: ExecutionOutbox,
    /// Sink for product-analytics execution events.
    events: ProductEventSink,
    /// Short-lived cache of the per-tenant in-flight count used by the
    /// concurrency gate, so a burst of intake does not issue two status counts
    /// per accepted execution.
    concurrency_counts: Arc<DashMap<String, (Instant, u64)>>,
    /// Executions admitted by the gate that the cached count cannot see yet.
    ///
    /// The count is cached, and an accepted request does not appear in it until
    /// the instance exists and the entry is refreshed. Without this, a cap of
    /// one and a cached zero admits every request arriving inside the TTL —
    /// the overshoot is bounded by arrival rate, not by the limit. Counting
    /// admissions alongside the cached figure keeps the decision honest until
    /// a fresh count subsumes them.
    concurrency_reservations: Arc<DashMap<String, Arc<AtomicU64>>>,
    /// Held by whichever task is currently refreshing a tenant's count.
    ///
    /// Without this the TTL does not bound how often the count runs: while one
    /// refresh is in flight every other intake still sees an expired entry and
    /// starts its own. That is self-reinforcing, because each extra concurrent
    /// count makes the database slower, which widens the window, which admits
    /// more of them.
    concurrency_refresh: Arc<DashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Serializes the in-process active-runtime decision with a durable
    /// enqueue for one tenant. The database reservation remains authoritative
    /// across processes/restarts; this prevents a local cached-count race
    /// before the next background runtime refresh observes a launch.
    concurrency_admission: Arc<DashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Live SSE event bus (installed once at composition root).
    live_bus: std::sync::Arc<std::sync::OnceLock<Arc<crate::valkey::live_bus::LiveEventBus>>>,
    /// Weak handle to `Engine` for projecting workflow/rollup refreshes without reference cycles.
    live_engine: std::sync::Arc<std::sync::OnceLock<std::sync::Weak<dyn crate::engine::Engine>>>,
    /// Last timestamp when `invocation_trigger.last_run` was stamped for each
    /// trigger ID, used to debounce non-critical `last_run` updates off the
    /// hot execution-launch path (SYN-992).
    trigger_last_run_stamped: Arc<DashMap<String, Instant>>,
}

/// Minimum interval between `UPDATE invocation_trigger SET last_run = NOW()`
/// writes for the same trigger ID.
const TRIGGER_LAST_RUN_DEBOUNCE: Duration = Duration::from_secs(5);
/// Soft bound before pruning stale entries from `trigger_last_run_stamped`.
const TRIGGER_LAST_RUN_MAX_ENTRIES: usize = 4096;

/// How long an in-flight execution count stays usable for the concurrency gate.
///
/// Short enough that the cap still tracks reality, long enough that a
/// sustained intake burst collapses two counts per execution into two counts
/// per tick.
const CONCURRENCY_COUNT_TTL: Duration = Duration::from_millis(500);

/// The execution limit a run launches with: the workflow's, or a child's own
/// when its `control:start` named a lower one (rounded up to whole seconds).
fn child_execution_timeout(
    workflow: ExecutionTimeoutSeconds,
    child_ms: Option<u64>,
) -> ExecutionTimeoutSeconds {
    let Some(ms) = child_ms else {
        return workflow;
    };
    let seconds = u32::try_from(ms.div_ceil(1000)).unwrap_or(u32::MAX).max(1);
    if seconds >= workflow.as_secs() {
        return workflow;
    }
    ExecutionTimeoutSeconds::new(seconds).unwrap_or(workflow)
}

/// One verified compilation result, carried unchanged to `start_instance`.
///
/// The image ID and timeout come from the same verified readiness read.
struct ReadyLaunch {
    image_id: String,
    execution_timeout: Option<ExecutionTimeoutSeconds>,
    label_policy: crate::api::repositories::workflows::LabelPolicy,
}

/// Admissions still unaccounted for after a fresh count landed.
///
/// `subsumed` is the counter as it stood when the query was issued: those
/// admissions have had time to become instances and are in the result, so they
/// are forgiven. Anything admitted while the query was in flight is not in that
/// result and has to stay counted, or a burst arriving during the query is
/// admitted twice over — once against the stale figure and again against the
/// fresh one.
fn retained_reservations(subsumed: u64, current: u64) -> u64 {
    current.saturating_sub(subsumed.min(current))
}

impl ExecutionEngine {
    /// Create a new execution engine.
    pub fn new(
        pool: PgPool,
        workflow_repo: Arc<WorkflowRepository>,
        runtime_client: Option<Arc<RuntimeClient>>,
        trigger_stream: Option<Arc<TriggerStreamPublisher>>,
        events: ProductEventSink,
    ) -> Self {
        Self {
            pool: pool.clone(),
            workflow_repo,
            runtime_client,
            trigger_stream,
            outbox: ExecutionOutbox::new(pool.clone()),
            events,
            concurrency_counts: Arc::new(DashMap::new()),
            concurrency_reservations: Arc::new(DashMap::new()),
            concurrency_refresh: Arc::new(DashMap::new()),
            concurrency_admission: Arc::new(DashMap::new()),
            live_bus: Arc::new(std::sync::OnceLock::new()),
            live_engine: Arc::new(std::sync::OnceLock::new()),
            trigger_last_run_stamped: Arc::new(DashMap::new()),
        }
    }

    /// Install the Live SSE event bus and weak engine handle once the composition
    /// root has wrapped `LocalEngine` in an `Arc`.
    pub fn install_live(
        &self,
        engine: std::sync::Weak<dyn crate::engine::Engine>,
        bus: Arc<crate::valkey::live_bus::LiveEventBus>,
    ) {
        let _ = self.live_engine.set(engine);
        let _ = self.live_bus.set(bus);
    }

    fn live_handles(&self) -> Option<LiveEngineHandles> {
        let bus = self.live_bus.get()?.clone();
        let engine = self.live_engine.get().and_then(|w| w.upgrade());
        Some((engine, bus))
    }

    fn is_concurrency_count_stale(&self, tenant_id: &str) -> bool {
        self.concurrency_counts
            .get(tenant_id)
            .is_none_or(|e| e.0.elapsed() >= CONCURRENCY_COUNT_TTL)
    }

    /// Count the tenant's currently in-flight executions (Running + Pending)
    /// as reported by the runtime — the source of truth. Two cheap
    /// `total_count` lookups (limit 1) rather than fetching rows.
    ///
    /// SYN-433 Finding 1: we query the runtime instead of maintaining our own
    /// counter precisely because the runtime reflects real completion — an
    /// execution drops out of this count the instant it terminates, so the
    /// gate means "N concurrent", not "N started recently".
    fn active_execution_count(&self, tenant_id: &str, ceiling: u64) -> u64 {
        let reserved = self.reservations_for(tenant_id);
        let cached = self.concurrency_counts.get(tenant_id).map(|e| (e.0, e.1));

        // Refresh behind the caller, never in front of it. The count reads a
        // table that the same workload is churning, so its cost tracks dead
        // tuples rather than the answer's size; on the request path that makes
        // admission slower exactly when admissions are frequent. Answering from
        // the last count keeps the decision honest, because every admission
        // since it was taken is counted in `reserved` and added below.
        let stale = cached.is_none_or(|(at, _)| at.elapsed() >= CONCURRENCY_COUNT_TTL);
        if stale {
            self.spawn_count_refresh(tenant_id.to_string(), ceiling);
        }

        cached
            .map(|(_, count)| count)
            .unwrap_or(0)
            .saturating_add(reserved.load(Ordering::SeqCst))
    }

    /// Synchronously refresh one tenant's cached concurrency count using `fetch`,
    /// coalescing with any in-flight background refresh via `refresh_lock_for`.
    async fn refresh_concurrency_count_with<F, Fut>(&self, tenant_id: &str, fetch: F) -> bool
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<u64, String>>,
    {
        let refresh = self.refresh_lock_for(tenant_id);
        let _refreshing = refresh.lock().await;
        if !self.is_concurrency_count_stale(tenant_id) {
            return true;
        }
        let reserved = self.reservations_for(tenant_id);
        let subsumed = reserved.load(Ordering::SeqCst);
        match fetch().await {
            Ok(count) => {
                let retained = retained_reservations(subsumed, reserved.load(Ordering::SeqCst));
                reserved.store(retained, Ordering::SeqCst);
                self.concurrency_counts
                    .insert(tenant_id.to_string(), (Instant::now(), count));
                true
            }
            Err(e) => {
                tracing::warn!(
                    tenant_id = %tenant_id,
                    error = %e,
                    "concurrency gate: inline refresh on stale denial failed, keeping the previous figure"
                );
                false
            }
        }
    }

    /// Synchronously refresh one tenant's cached concurrency count from the
    /// runtime client.
    ///
    /// Only invoked on the denial path when the cached entry is already stale,
    /// so an idle tenant whose earlier burst has drained does not receive a
    /// false `429 maxConcurrentExecutions` just to trigger a background refresh.
    async fn refresh_concurrency_count_now(&self, tenant_id: &str, ceiling: u64) -> bool {
        let Some(client) = self.runtime_client.clone() else {
            return false;
        };
        let statuses = vec!["running".to_string(), "pending".to_string()];
        self.refresh_concurrency_count_with(tenant_id, || async move {
            client
                .count_instances_by_status(tenant_id, &statuses, ceiling.saturating_add(1))
                .await
                .map_err(|e| e.to_string())
        })
        .await
    }

    /// Refresh one tenant's count in the background, at most one at a time.
    ///
    /// Without the guard the TTL does not bound how often the count runs: every
    /// caller past it would start another, and each concurrent count makes the
    /// database slower, which widens the window and starts more of them.
    fn spawn_count_refresh(&self, tenant_id: String, ceiling: u64) {
        let Some(client) = self.runtime_client.clone() else {
            return;
        };
        let refresh = self.refresh_lock_for(&tenant_id);
        let reserved = self.reservations_for(&tenant_id);
        let counts = Arc::clone(&self.concurrency_counts);

        runtara_store_postgres::tenant_scope::spawn(async move {
            let Ok(_refreshing) = refresh.try_lock() else {
                return;
            };
            // Snapshot before the query, not after: anything admitted while it
            // is in flight is not in the result, so only the admissions this
            // count subsumes may be forgiven.
            let subsumed = reserved.load(Ordering::SeqCst);
            let statuses = vec!["running".to_string(), "pending".to_string()];
            match client
                .count_instances_by_status(&tenant_id, &statuses, ceiling.saturating_add(1))
                .await
            {
                Ok(count) => {
                    let retained = retained_reservations(subsumed, reserved.load(Ordering::SeqCst));
                    reserved.store(retained, Ordering::SeqCst);
                    counts.insert(tenant_id, (Instant::now(), count));
                }
                Err(e) => {
                    tracing::warn!(
                        tenant_id = %tenant_id,
                        error = %e,
                        "concurrency gate: background count failed, keeping the previous figure"
                    );
                }
            }
        });
    }

    /// The refresh mutex for a tenant, created on first use.
    fn refresh_lock_for(&self, tenant_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            self.concurrency_refresh
                .entry(tenant_id.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .value(),
        )
    }

    /// The admission counter for a tenant, created on first use.
    /// Take one local admission slot for `tenant_id`, or refuse.
    ///
    /// The check and the increment it feeds happen under the same per-tenant
    /// guard, which is the whole point of the guard. Incrementing after the
    /// guard released made this a check-then-act with the act outside the
    /// lock: every request in a burst observed the same pre-burst count, all
    /// passed, and only then incremented, so the gate admitted well past its
    /// ceiling and the resulting spike denied legitimate work until a
    /// background refresh caught up.
    ///
    /// The slot is optimistic — the caller hands it back via
    /// [`Self::release_local_reservation`] for anything that does not become
    /// newly accepted work. The durable enqueue stays outside the guard: it is
    /// the authoritative bound, and holding this lock across its ~6 ms of
    /// database work serialized intake for the whole tenant.
    async fn try_admit_locally(&self, tenant_id: &str) -> Result<u64, crate::limit_error::Refusal> {
        // A tenant not served now (not ready, or suspended) starts nothing.
        crate::tenant_status::admit(tenant_id).await?;
        let admission_lock = self.admission_lock_for(tenant_id);
        let _admission_guard = admission_lock.lock().await;

        self.concurrent_execution_decision(tenant_id).await?;
        self.reservations_for(tenant_id)
            .fetch_add(1, Ordering::SeqCst);
        Ok(self.effective_concurrency_cap(tenant_id))
    }

    /// Hand back an optimistic local reservation taken during admission.
    ///
    /// Saturating, because the background count refresh may `store` a smaller
    /// figure between the increment and this call; an unchecked `fetch_sub`
    /// would wrap to `u64::MAX` and wedge the gate closed for the tenant.
    fn release_local_reservation(&self, tenant_id: &str) {
        let _ = self.reservations_for(tenant_id).try_update(
            Ordering::SeqCst,
            Ordering::SeqCst,
            |held| Some(held.saturating_sub(1)),
        );
    }

    fn reservations_for(&self, tenant_id: &str) -> Arc<AtomicU64> {
        Arc::clone(
            self.concurrency_reservations
                .entry(tenant_id.to_string())
                .or_insert_with(|| Arc::new(AtomicU64::new(0)))
                .value(),
        )
    }

    fn admission_lock_for(&self, tenant_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            self.concurrency_admission
                .entry(tenant_id.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .value(),
        )
    }

    fn effective_concurrency_cap(&self, tenant_id: &str) -> u64 {
        crate::limits::effective_limit(
            crate::config::max_concurrent_executions(),
            crate::limits::for_tenant(tenant_id).max_concurrent_executions,
        ) as u64
    }

    async fn concurrent_execution_decision(
        &self,
        tenant_id: &str,
    ) -> Result<(), crate::limit_error::Refusal> {
        let cap = self.effective_concurrency_cap(tenant_id);
        self.concurrent_execution_decision_with(tenant_id, || {
            self.refresh_concurrency_count_now(tenant_id, cap)
        })
        .await
    }

    async fn concurrent_execution_decision_with<F, Fut>(
        &self,
        tenant_id: &str,
        refresh_now: F,
    ) -> Result<(), crate::limit_error::Refusal>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let limits = crate::limits::for_tenant(tenant_id);
        let cap = self.effective_concurrency_cap(tenant_id);
        let was_stale = self.is_concurrency_count_stale(tenant_id);
        let active = self.active_execution_count(tenant_id, cap);
        let decision = crate::limits::concurrent_executions_decision(
            &limits,
            active,
            crate::config::max_concurrent_executions(),
        );
        if decision.is_err() && was_stale && refresh_now().await {
            let fresh_active = self.active_execution_count(tenant_id, cap);
            return crate::limits::concurrent_executions_decision(
                &limits,
                fresh_active,
                crate::config::max_concurrent_executions(),
            )
            .inspect_err(|denial| denial.audit_log(tenant_id));
        }
        decision.inspect_err(|denial| denial.audit_log(tenant_id))
    }

    /// The only source-admission path. It first returns an existing
    /// idempotent request, then commits the source reservation and outbox
    /// record before any relay touches Valkey.
    ///
    /// The returned request ID is carried by the relay in the stream entry and
    /// is the handoff token for P0.1's launch queue. Stream delivery never
    /// releases the source reservation: it remains held until the durable
    /// launch parks, terminalizes, expires, or is cancelled.
    pub async fn enqueue_trigger_event(
        &self,
        tenant_id: &str,
        event: TriggerEvent,
        idempotency_key: String,
    ) -> Result<EnqueuedExecution, ExecutionError> {
        self.enqueue_trigger_event_with_freshness(tenant_id, event, idempotency_key, false)
            .await
    }

    /// Like [`Self::enqueue_trigger_event`], but when `fresh_idempotency` is
    /// `true` the server generated a fresh random UUID for this request so
    /// pre-admission idempotency lookups and advisory locks can be skipped
    /// (the DB `UNIQUE (tenant_id, idempotency_key)` constraint still protects
    /// inserts).
    pub async fn enqueue_trigger_event_with_freshness(
        &self,
        tenant_id: &str,
        event: TriggerEvent,
        idempotency_key: String,
        fresh_idempotency: bool,
    ) -> Result<EnqueuedExecution, ExecutionError> {
        let telemetry = crate::observability::metrics().map(|metrics| (metrics, Instant::now()));
        let result = self
            .enqueue_trigger_event_inner(tenant_id, event, idempotency_key, fresh_idempotency)
            .await;
        if let Some((metrics, started)) = telemetry {
            let outcome = admission_outcome(&result);
            let mut attributes = vec![opentelemetry::KeyValue::new("outcome", outcome)];
            attributes.extend(crate::observability::tenant_attribute(tenant_id));
            metrics.admission_requests.add(1, &attributes);
            metrics
                .admission_duration
                .record(started.elapsed().as_secs_f64(), &attributes);
        }
        result
    }

    async fn enqueue_trigger_event_inner(
        &self,
        tenant_id: &str,
        mut event: TriggerEvent,
        idempotency_key: String,
        fresh_idempotency: bool,
    ) -> Result<EnqueuedExecution, ExecutionError> {
        runtara_dsl::run_label::normalize_run_label(event.run_label.as_deref())
            .map_err(ExecutionError::ValidationError)?;
        if let Some(permissions) = &event.permissions {
            permissions
                .validate()
                .map_err(ExecutionError::ValidationError)?;
        }
        // Apply any automatic caller-scope ceiling for restricted API keys so a
        // queued run can never escalate past the verified caller's own scope.
        let ceiling = crate::authz::scope::current_run_permissions_ceiling();
        let effective = match event.permissions.take() {
            Some(requested) => ceiling.narrow(&requested),
            None => ceiling,
        };
        event.permissions = (!effective.is_unrestricted()).then_some(effective);
        if !fresh_idempotency
            && let Some(existing) = self
                .outbox
                .find_by_idempotency(tenant_id, &idempotency_key, event.run_label.as_deref())
                .await
                .map_err(map_outbox_error)?
        {
            return Ok(existing);
        }

        // The local gate is a check-then-decide on an in-process count, so it
        // still needs its per-tenant lock to be atomic. The durable enqueue
        // below does not: it is the authoritative admission decision, bounding
        // the counter inside one transaction, and it deduplicates the
        // idempotency key under its own advisory lock. Holding this guard
        // across it serialized every intake for a tenant behind ~6 ms of
        // database work — one request in flight at a time, which caps a
        // single-tenant deployment near 170 launches/second regardless of
        // cores or connections.
        let cap = match self.try_admit_locally(tenant_id).await {
            Ok(cap) => cap,
            Err(denial) => {
                return Err(ExecutionError::Refused(denial));
            }
        };

        let enqueue_result = if fresh_idempotency {
            self.outbox
                .enqueue_fresh(tenant_id, &event, &idempotency_key, cap)
                .await
        } else {
            self.outbox
                .enqueue(tenant_id, &event, &idempotency_key, cap)
                .await
        };

        match enqueue_result {
            Ok(enqueued) if enqueued.duplicate => {
                // A replay admits no new work, so the optimistic reservation
                // above is not backing anything.
                self.release_local_reservation(tenant_id);
                Ok(enqueued)
            }
            Ok(enqueued) => {
                // Keep the reservation: it preserves the active-runtime gate's
                // short handoff protection until the runtime count refresh
                // subsumes this accepted request. The durable DB reservation
                // independently protects a restart or a Valkey outage before
                // relay delivery.
                if let Some((engine_arc, bus)) = self.live_handles() {
                    let started_by = if event.parent_instance_id.is_some() {
                        "child_run"
                    } else {
                        match &event.trigger {
                            crate::api::dto::trigger_event::TriggerSource::Cron { .. } => "cron",
                            crate::api::dto::trigger_event::TriggerSource::HttpEvent { .. }
                            | crate::api::dto::trigger_event::TriggerSource::Email { .. }
                            | crate::api::dto::trigger_event::TriggerSource::Application {
                                ..
                            } => "webhook",
                            crate::api::dto::trigger_event::TriggerSource::Control { .. } => {
                                "child_run"
                            }
                            _ => "manual",
                        }
                    };
                    let pool = self.pool.clone();
                    let tenant = tenant_id.to_string();
                    let instance_id = enqueued.instance_id.clone();
                    let workflow_id = event.workflow_id.clone();
                    let run_label = event.run_label.clone();
                    runtara_store_postgres::tenant_scope::spawn(async move {
                        crate::api::services::live_events::publish_queued_run_started(
                            &pool,
                            engine_arc,
                            &bus,
                            &tenant,
                            &instance_id,
                            &workflow_id,
                            started_by,
                            run_label,
                        )
                        .await;
                    });
                }
                Ok(enqueued)
            }
            Err(ExecutionOutboxError::AdmissionFull { limit }) => {
                self.release_local_reservation(tenant_id);
                let denial = crate::limit_error::Refusal::limit_exceeded(
                    crate::limits::Limit::MaxConcurrentExecutions,
                    limit,
                );
                denial.audit_log(tenant_id);
                Err(ExecutionError::Refused(denial))
            }
            Err(error) => {
                // Release the optimistic reservation on a failed durable enqueue.
                self.release_local_reservation(tenant_id);
                Err(map_outbox_error(error))
            }
        }
    }

    async fn workflow_id_for_instance_image(
        &self,
        tenant_id: &str,
        image_name: &str,
        image_id: &str,
    ) -> Result<String, ExecutionError> {
        let parsed_workflow_id = if image_name.trim().is_empty() {
            None
        } else {
            let (workflow_id, _) = parse_image_id(image_name);
            (!workflow_id.trim().is_empty()).then_some(workflow_id)
        };

        if image_name.contains(':')
            && let Some(workflow_id) = parsed_workflow_id.clone()
        {
            return Ok(workflow_id);
        }

        if !image_id.trim().is_empty() {
            let image_ids = vec![image_id.to_string()];
            let workflow_info = self
                .workflow_repo
                .get_workflow_info_by_image_ids(tenant_id, &image_ids)
                .await
                .map_err(|e| {
                    ExecutionError::DatabaseError(format!(
                        "Failed to look up workflow for original instance image: {}",
                        e
                    ))
                })?;

            if let Some((workflow_id, _, _)) = workflow_info.get(image_id)
                && !workflow_id.trim().is_empty()
            {
                return Ok(workflow_id.clone());
            }
        }

        if let Some(workflow_id) = parsed_workflow_id {
            return Ok(workflow_id);
        }

        Err(ExecutionError::NotFound(
            "Workflow for original instance image not found".to_string(),
        ))
    }

    // =========================================================================
    // Async queuing
    // =========================================================================

    /// Queue a workflow execution through the durable source outbox.
    ///
    /// Validates the workflow exists, validates inputs against the workflow's
    /// input schema (if non-empty), then commits a `TriggerEvent` and its
    /// admission reservation before the relay publishes it for the trigger
    /// worker to pick up.
    pub async fn queue(&self, req: QueueRequest<'_>) -> Result<QueuedExecution, ExecutionError> {
        let run_label = runtara_dsl::run_label::normalize_run_label(req.run_label.as_deref())
            .map_err(ExecutionError::ValidationError)?;
        if let Some(permissions) = &req.permissions {
            permissions
                .validate()
                .map_err(ExecutionError::ValidationError)?;
        }
        // 1. Resolve version
        let version = self
            .resolve_version(req.tenant_id, req.workflow_id, req.version)
            .await?;
        // A caller who may run it asked for this run: the version is approved
        // as its definition stands. A run nobody asked for approves nothing.
        crate::engine::approvals::approve_as_asked(req.tenant_id, req.workflow_id, version)
            .await
            .map_err(ExecutionError::DatabaseError)?;
        self.require_approved(req.tenant_id, req.workflow_id, version)
            .await?;

        // 1.5 A compilation that failed for this unchanged definition fails
        // every launch the same way, so refuse now rather than report a
        // queued run that never starts. A version not compiled yet is still
        // admitted: the launch path compiles it.
        let (_, compilation) = self
            .workflow_repo
            .ensure_compilation_ready(req.tenant_id, req.workflow_id, Some(version))
            .await
            .map_err(|e| {
                ExecutionError::DatabaseError(format!("Failed to read compilation status: {e}"))
            })?;
        if let CompilationStatus::Failed {
            error,
            terminal: true,
            ..
        } = &compilation
        {
            return Err(ExecutionError::WorkflowNotRunnable {
                workflow_id: req.workflow_id.to_string(),
                version,
                error: error.clone(),
            });
        }
        if let CompilationStatus::Ready { label_policy, .. } = &compilation
            && label_policy.required
            && run_label.is_none()
        {
            return Err(ExecutionError::LabelRequired(
                "this workflow requires a run label".to_owned(),
            ));
        }

        // 2. Get workflow for input schema
        let workflow = self
            .workflow_repo
            .get_by_id(req.tenant_id, req.workflow_id, Some(version))
            .await
            .map_err(|e| ExecutionError::DatabaseError(format!("Failed to get workflow: {}", e)))?
            .ok_or_else(|| {
                ExecutionError::NotFound(format!(
                    "Workflow '{}' version {} not found",
                    req.workflow_id, version
                ))
            })?;

        // 3. Validate canonical inputs and inputs.data against input schema
        let validated_inputs =
            validate_workflow_start_inputs(req.inputs.clone(), &workflow.input_schema)
                .map_err(|e| ExecutionError::ValidationError(e.message))?;

        // 4. Generate instance ID. It is also the durable idempotency identity
        // for retries that originate from this queue request.
        let instance_id = req.instance_id.unwrap_or_else(Uuid::new_v4);

        // 5. Build TriggerEvent appropriate to the source.
        //
        // Sessions, webhooks, and cron-originated requests that go
        // through the engine share the `http_api` factory. Replay keeps its
        // own source metadata so runtime history can distinguish it.
        let source_name = match &req.trigger_source {
            TriggerSource::HttpApi => "http-api",
            TriggerSource::Session => "session",
            TriggerSource::Webhook => "webhook",
            TriggerSource::Cron => "cron",
            TriggerSource::Replay { .. } => "replay",
        };
        let mut event = match req.trigger_source {
            TriggerSource::HttpApi
            | TriggerSource::Session
            | TriggerSource::Webhook
            | TriggerSource::Cron => TriggerEvent::http_api(
                instance_id.to_string(),
                req.tenant_id.to_string(),
                req.workflow_id.to_string(),
                Some(version),
                validated_inputs,
                req.correlation_id,
                req.debug,
            ),
            TriggerSource::Replay {
                original_instance_id,
            } => TriggerEvent::replay(
                instance_id.to_string(),
                req.tenant_id.to_string(),
                req.workflow_id.to_string(),
                Some(version),
                validated_inputs,
                original_instance_id,
                req.debug,
            ),
        };

        event.run_label = run_label;
        event.started_by_user = crate::engine::approvals::asker();
        event.permissions = req.permissions;

        // 6. Atomically reserve admission + record the source request + write
        // its relay outbox row. A Valkey outage now leaves a durable pending
        // request instead of losing an already-accepted execution.
        let fresh_idempotency = req.idempotency_key.is_none() && req.instance_id.is_none();
        let idempotency_key = req
            .idempotency_key
            .unwrap_or_else(|| source_idempotency_key(source_name, &instance_id.to_string()));
        let enqueued = self
            .enqueue_trigger_event_with_freshness(
                req.tenant_id,
                event,
                idempotency_key,
                fresh_idempotency,
            )
            .await?;

        // A retry carrying an HTTP idempotency key can find a request whose
        // original instance ID differs from the freshly generated local UUID.
        // Return the durable identity so clients can observe/cancel the
        // execution they actually retried rather than a phantom UUID.
        let instance_id = Uuid::parse_str(&enqueued.instance_id).map_err(|error| {
            ExecutionError::DatabaseError(format!(
                "durable execution request stored an invalid instance ID '{}': {error}",
                enqueued.instance_id
            ))
        })?;

        info!(
            instance_id = %instance_id,
            workflow_id = %req.workflow_id,
            version = version,
            "Queued durable execution request"
        );

        Ok(QueuedExecution {
            instance_id,
            status: "queued".to_string(),
            workflow_id: req.workflow_id.to_string(),
            version,
        })
    }

    // =========================================================================
    // Synchronous execution (http-sync path)
    // =========================================================================

    /// Run a workflow synchronously, returning the full execution output.
    ///
    /// Blocks on compilation via `compilation_worker::wait_for_compilation`
    /// (max 5 minutes). It then enters the same durable outbox/admission path
    /// as every other HTTP execution and waits for that instance to complete.
    /// Records metrics (including failures) before returning.
    #[instrument(skip(self, req), fields(tenant_id = %req.tenant_id, workflow_id = %req.workflow_id))]
    pub async fn run_sync(&self, req: SyncRequest<'_>) -> Result<SyncExecution, ExecutionError> {
        let total_start = Instant::now();
        let runtime_client = self.runtime_client.as_ref().ok_or_else(|| {
            ExecutionError::NotConnected("Runtime client not configured".to_string())
        })?;
        if self.trigger_stream.is_none() {
            return Err(ExecutionError::NotConnected(
                "Synchronous execution requires the durable trigger relay".to_string(),
            ));
        }

        // 1. Resolve + 2. validate + cache workflow for its schema
        let version = self
            .resolve_version(req.tenant_id, req.workflow_id, req.version)
            .await?;
        crate::engine::approvals::approve_as_asked(req.tenant_id, req.workflow_id, version)
            .await
            .map_err(ExecutionError::DatabaseError)?;
        self.require_approved(req.tenant_id, req.workflow_id, version)
            .await?;
        let workflow = self
            .workflow_repo
            .get_by_id(req.tenant_id, req.workflow_id, Some(version))
            .await
            .map_err(|e| ExecutionError::DatabaseError(format!("Failed to get workflow: {}", e)))?
            .ok_or_else(|| {
                ExecutionError::NotFound(format!(
                    "Workflow '{}' version {} not found",
                    req.workflow_id, version
                ))
            })?;

        let validated_inputs =
            validate_workflow_start_inputs(req.inputs.clone(), &workflow.input_schema)
                .map_err(|e| ExecutionError::ValidationError(e.message))?;

        // 3. Block on compilation readiness (delegated to compilation worker).
        // The durable trigger worker will re-read the ready artifact before it
        // asks Environment to launch. This wait preserves the synchronous
        // endpoint's established compile-before-run behavior.
        let ReadyLaunch {
            execution_timeout, ..
        } = self
            .wait_for_compilation_blocking(req.tenant_id, req.workflow_id, version)
            .await?;

        let execution_timeout = runtime_client
            .resolve_execution_timeout(execution_timeout)
            .map_err(|error| ExecutionError::ValidationError(error.to_string()))?;

        // `queue` performs the cross-process, transactionally bounded
        // admission reservation together with the source record and relay
        // outbox row. Do not call the process-local runtime-count gate here:
        // it is only a fast prefilter, whereas this durable enqueue is the
        // authoritative admission decision.
        let queued = self
            .queue(QueueRequest {
                run_label: req.run_label,
                tenant_id: req.tenant_id,
                workflow_id: req.workflow_id,
                version: Some(version),
                inputs: validated_inputs,
                debug: false,
                correlation_id: None,
                idempotency_key: None,
                trigger_source: TriggerSource::HttpApi,
                instance_id: Some(Uuid::new_v4()),
                permissions: req.permissions,
            })
            .await?;
        let instance_id = queued.instance_id.to_string();

        // The source row commits before the relay and trigger worker create
        // the Environment instance. Wait through that handoff first, rather
        // than treating the expected short-lived `InstanceNotFound` as a
        // synchronous execution failure.
        let execution_result = match self
            .wait_for_queued_sync_start(runtime_client, &instance_id)
            .await
        {
            Ok(()) => {
                runtime_client
                    .wait_for_completion(&instance_id, None, Some(execution_timeout))
                    .await
            }
            Err(error) => Err(error),
        };

        let total_duration = total_start.elapsed().as_secs_f64();

        // 7. Metrics + result shaping

        match execution_result {
            Ok(result) => {
                let execution_duration_secs = result
                    .duration_ms
                    .map(|ms| ms as f64 / 1000.0)
                    .unwrap_or(0.0);
                let max_memory_mb = result
                    .memory_peak_bytes
                    .map(|bytes| bytes as f64 / (1024.0 * 1024.0));
                info!(
                    tenant_id = req.tenant_id,
                    workflow_id = req.workflow_id,
                    version = version,
                    execution_duration_seconds = execution_duration_secs,
                    total_duration_seconds = total_duration,
                    "Synchronous execution completed"
                );

                Ok(SyncExecution {
                    success: result.success,
                    outputs: result.output.unwrap_or(Value::Null),
                    error: result.error,
                    stderr: result.stderr,
                    metrics: SyncExecutionMetrics {
                        execution_duration_seconds: execution_duration_secs,
                        max_memory_mb: max_memory_mb.unwrap_or(0.0),
                        total_duration_seconds: total_duration,
                    },
                })
            }
            Err(e) => {
                let error_message = e.to_string();

                info!(
                    tenant_id = req.tenant_id,
                    workflow_id = req.workflow_id,
                    version = version,
                    error = error_message.as_str(),
                    total_duration_seconds = total_duration,
                    "Synchronous execution failed"
                );

                Ok(SyncExecution {
                    success: false,
                    outputs: Value::Null,
                    error: Some(error_message),
                    stderr: None,
                    metrics: SyncExecutionMetrics {
                        execution_duration_seconds: 0.0,
                        max_memory_mb: 0.0,
                        total_duration_seconds: total_duration,
                    },
                })
            }
        }
    }

    /// Wait for an accepted durable source request to become visible in
    /// Environment. The source outbox deadline bounds this pre-start phase;
    /// once visible, [`RuntimeClient::wait_for_completion`] applies the
    /// workflow's active-execution deadline.
    async fn wait_for_queued_sync_start(
        &self,
        runtime_client: &RuntimeClient,
        instance_id: &str,
    ) -> Result<(), RuntimeError> {
        const POLL_INTERVAL: Duration = Duration::from_millis(10);

        let deadline = self.outbox.policy().request_deadline;
        let started = Instant::now();
        loop {
            match runtime_client.get_instance_status(instance_id).await {
                Ok(_) => return Ok(()),
                Err(error) if is_runtime_instance_not_found(&error) => {
                    if started.elapsed() >= deadline {
                        return Err(RuntimeError::ExecutionFailed(format!(
                            "queued synchronous execution did not reach Environment within {} seconds",
                            deadline.as_secs()
                        )));
                    }
                    tokio::time::sleep(POLL_INTERVAL).await;
                }
                Err(error) => return Err(error),
            }
        }
    }

    // =========================================================================
    // Async detached execution (trigger worker path)
    // =========================================================================

    /// Execute a workflow in fire-and-forget mode for distributed execution.
    ///
    /// 1. Ensures the workflow is compiled
    /// 2. Starts an instance via the Management SDK (non-blocking)
    /// 3. Returns immediately without waiting for completion
    ///
    /// The instance will run on the runtara-environment server.
    /// Use `get_instance_status` to poll for completion.
    #[instrument(skip(self, event), fields(instance_id = %event.instance_id, workflow_id = %event.workflow_id))]
    pub(in crate::workers) async fn execute_detached(
        &self,
        event: &TriggerEvent,
    ) -> Result<DetachedExecution, ExecutionError> {
        self.execute_detached_with_scope(event, false).await
    }

    /// Atomically enforce `single_instance` through Environment's durable
    /// workflow-scoped launch lease.
    ///
    /// The scope is persisted with the launch row, and Environment serializes
    /// admission in PostgreSQL. It therefore survives worker/server restarts
    /// and is released by the same durable transition that parks or
    /// terminalizes its generation. A suspended approval intentionally has no
    /// active lease.
    ///
    /// `None` means another active or in-flight instance already owns the
    /// workflow-wide single-instance slot. The caller should ACK the trigger
    /// as a deliberate skip.
    pub(crate) async fn execute_single_instance_detached(
        &self,
        event: &TriggerEvent,
    ) -> Result<Option<DetachedExecution>, ExecutionError> {
        match self.execute_detached_with_scope(event, true).await {
            Ok(launch) => Ok(Some(launch)),
            Err(ExecutionError::SingleInstanceActive) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Run one durable Environment start and emit the detached execution
    /// analytics only after the start is accepted.
    async fn execute_detached_with_scope(
        &self,
        event: &TriggerEvent,
        single_instance: bool,
    ) -> Result<DetachedExecution, ExecutionError> {
        let result = self.execute_detached_inner(event, single_instance).await;

        // Product analytics: an async execution started. No user context survives into the
        // worker, so attribute to the firing trigger when present, else the system. `source`
        // is `worker` (engine-emitted).
        if matches!(result, Ok(DetachedExecution::Started(_))) {
            let actor = match event.trigger_id() {
                Some(trigger_id) => {
                    ProductEvent::for_tenant(EventType::ExecutionStarted, &event.tenant_id)
                        .no_user_actor(trigger_id, ActorType::Trigger)
                }
                None => ProductEvent::for_tenant(EventType::ExecutionStarted, &event.tenant_id)
                    .no_user_actor("execution_engine", ActorType::System),
            };
            self.events.emit(
                actor
                    .resource(&event.workflow_id, "workflow")
                    .source(EventSource::Worker)
                    .properties(serde_json::json!({
                        "instance_id": event.instance_id,
                        "trigger_type": event.trigger_type(),
                    })),
            );
        }

        // Product analytics: unlike the sync path, this call returns before the instance
        // finishes, so the terminal event has to be observed in the background. Spawn a
        // best-effort watcher — never blocks/fails `execute_detached` itself, and never
        // cancels the instance (see `RuntimeClient::poll_until_terminal` doc comment).
        if let (Ok(DetachedExecution::Started(instance_id)), Some(runtime_client)) =
            (&result, self.runtime_client.clone())
        {
            let events = self.events.clone();
            let workflow_id = event.workflow_id.clone();
            let version = event.version;
            let instance_id = instance_id.clone();
            let trigger_id = event.trigger_id().map(|s| s.to_string());
            let tenant_id = event.tenant_id.clone();
            const ANALYTICS_POLL_INTERVAL: Duration = Duration::from_secs(2);
            runtara_store_postgres::tenant_scope::spawn(async move {
                // Wait one interval before the first look. The run was started
                // microseconds ago, so an immediate poll almost never sees a
                // terminal state, and each poll is the two-join instance read.
                // Skipping it takes a workflow that starts and parks from two
                // of those reads down to one; anything that really did finish
                // in under an interval is simply observed an interval later,
                // which for an analytics event is not a meaningful delay.
                tokio::time::sleep(ANALYTICS_POLL_INTERVAL).await;
                let outcome = runtime_client
                    .poll_until_terminal(
                        &instance_id,
                        ANALYTICS_POLL_INTERVAL,
                        Duration::from_secs(24 * 3600),
                    )
                    .await;
                let (event_type, output) = match outcome {
                    Ok(crate::runtime_client::TerminalOutcome::Completed(o)) => {
                        (EventType::ExecutionCompleted, o)
                    }
                    Ok(crate::runtime_client::TerminalOutcome::Failed(o)) => {
                        (EventType::ExecutionFailed, o)
                    }
                    Ok(crate::runtime_client::TerminalOutcome::Cancelled(o)) => {
                        (EventType::ExecutionCancelled, o)
                    }
                    Ok(crate::runtime_client::TerminalOutcome::TimedOut(o)) => {
                        (EventType::ExecutionTimeout, o)
                    }
                    Ok(crate::runtime_client::TerminalOutcome::GaveUp)
                    | Ok(crate::runtime_client::TerminalOutcome::Suspended) => return,
                    Err(e) => {
                        warn!(
                            instance_id = %instance_id,
                            error = %e,
                            "product events: failed to observe async execution outcome"
                        );
                        return;
                    }
                };
                let actor = match trigger_id {
                    Some(trigger_id) => ProductEvent::for_tenant(event_type, &tenant_id)
                        .no_user_actor(trigger_id, ActorType::Trigger),
                    None => ProductEvent::for_tenant(event_type, &tenant_id)
                        .no_user_actor("execution_engine", ActorType::System),
                };
                events.emit(
                    actor
                        .resource(&workflow_id, "workflow")
                        .source(EventSource::Worker)
                        .properties(serde_json::json!({
                            "version": version,
                            "duration_ms": output.duration_ms,
                            "success": output.success,
                            "error": output.error,
                        })),
                );
            });
        }

        result
    }

    /// Inner implementation of execute_detached
    async fn execute_detached_inner(
        &self,
        event: &TriggerEvent,
        single_instance: bool,
    ) -> Result<DetachedExecution, ExecutionError> {
        let runtime_client = self.runtime_client.as_ref().ok_or_else(|| {
            ExecutionError::NotConnected("Runtime client not configured".to_string())
        })?;

        // Resolve the version and check compilation together. Both live in the
        // server database and hang off the same workflow, so an unversioned
        // event costs one statement rather than a read of `workflows` followed
        // by a read of its definition. The readiness check reads that
        // definition anyway, so the image, timeout, and label policy ride
        // along as one verified artifact snapshot.
        let (version, ready) = self
            .ensure_compiled(&event.tenant_id, &event.workflow_id, event.version)
            .await?;
        let execution_timeout = runtime_client
            .resolve_execution_timeout(ready.execution_timeout)
            .map_err(|error| ExecutionError::ValidationError(error.to_string()))?;
        let execution_timeout =
            child_execution_timeout(execution_timeout, event.execution_timeout_ms);
        let image_id = ready.image_id;
        let label_policy = ready.label_policy;

        // Inputs are already in canonical format {"data": {...}, "variables": {...}}
        // from the API layer.
        let workflow_input = event.inputs.clone();

        // Resolve `connections: "declared"` against the concrete workflow
        // version's statically referenced connection IDs before persisting on
        // the instance row.
        let effective_permissions = match event.permissions.as_ref() {
            Some(perms)
                if perms.connections
                    == runtara_dsl::run_permissions::ConnectionsPermission::Declared =>
            {
                let wf = self
                    .workflow_repo
                    .get_by_id(&event.tenant_id, &event.workflow_id, Some(version))
                    .await
                    .map_err(|e| {
                        ExecutionError::RuntimeError(format!(
                            "failed to load workflow version for declared connections: {e}"
                        ))
                    })?;
                let resolved = control_start::resolve_declared_connections(
                    wf.as_ref().and_then(|w| w.lisp_source.as_deref()),
                    perms,
                );
                resolved.into_narrowed()
            }
            Some(perms) => perms.clone().into_narrowed(),
            None => None,
        };

        // Start instance (non-blocking)
        let start = match runtime_client
            .start_instance(
                &image_id,
                &event.tenant_id,
                &event.workflow_id,
                Some(event.instance_id.clone()),
                event.run_label.clone(),
                event.parent_link(),
                Some(workflow_input),
                Some(execution_timeout),
                event.debug,
                single_instance,
                label_policy,
                effective_permissions,
            )
            .await
        {
            Ok(start) => start,
            Err(RuntimeError::ImageNotFound(error)) => {
                tracing::warn!(
                    tenant_id = %event.tenant_id,
                    workflow_id = %event.workflow_id,
                    version = version,
                    image_id = %image_id,
                    error,
                    "Image or image artifact missing in Environment; forcing recompilation"
                );

                // The local compilation record and Environment image metadata
                // can both outlive the on-disk artifact.
                return Err(self
                    .recompile_image(&event.tenant_id, &event.workflow_id, version, &image_id)
                    .await);
            }
            Err(RuntimeError::SingleInstanceActive) => {
                return Err(ExecutionError::SingleInstanceActive);
            }
            Err(RuntimeError::LabelRefused(reason)) => {
                return Err(ExecutionError::LabelRefused(reason));
            }
            Err(RuntimeError::LabelRequired(reason)) => {
                return Err(ExecutionError::LabelRequired(reason));
            }
            Err(e) => return Err(ExecutionError::RuntimeError(e.to_string())),
        };

        let outcome = if start.deduplicated {
            info!(
                instance_id = %start.instance_id,
                workflow_id = %event.workflow_id,
                version,
                "Detached instance start was deduplicated"
            );
            DetachedExecution::Deduplicated(start.instance_id)
        } else {
            info!(
                instance_id = %start.instance_id,
                workflow_id = %event.workflow_id,
                version,
                "Started instance in detached mode"
            );
            if let Some((engine_arc, bus)) = self.live_handles() {
                let pool = self.pool.clone();
                let runtime_client = self.runtime_client.clone();
                let tenant = event.tenant_id.clone();
                let instance_id = start.instance_id.clone();
                runtara_store_postgres::tenant_scope::spawn(async move {
                    crate::api::services::live_events::publish_run_lifecycle_coalesced(
                        &pool,
                        runtime_client.as_deref(),
                        engine_arc,
                        &bus,
                        &tenant,
                        &instance_id,
                        false,
                    )
                    .await;
                });
            }
            DetachedExecution::Started(start.instance_id)
        };

        Ok(outcome)
    }

    /// The tenant's workflow named by `workflow`, an id or a slug; `None` if
    /// it has none by that name.
    pub(crate) async fn resolve_workflow(
        &self,
        tenant_id: &str,
        workflow: &str,
    ) -> Result<Option<String>, ExecutionError> {
        sqlx::query_scalar(
            "SELECT workflow_id FROM workflows \
             WHERE tenant_id = $1 AND deleted_at IS NULL AND (workflow_id = $2 OR slug = $2) \
             ORDER BY (workflow_id = $2) DESC LIMIT 1",
        )
        .bind(tenant_id)
        .bind(workflow)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| ExecutionError::DatabaseError(e.to_string()))
    }

    // =========================================================================
    // Trigger + single_instance helpers
    // =========================================================================

    fn should_stamp_trigger_last_run_at(
        stamped: &DashMap<String, Instant>,
        trigger_id: &str,
        now: Instant,
        debounce: Duration,
    ) -> bool {
        if stamped.len() > TRIGGER_LAST_RUN_MAX_ENTRIES {
            stamped.retain(|_, last| now.saturating_duration_since(*last) < debounce);
        }
        match stamped.entry(trigger_id.to_string()) {
            dashmap::mapref::entry::Entry::Vacant(slot) => {
                slot.insert(now);
                true
            }
            dashmap::mapref::entry::Entry::Occupied(mut slot) => {
                if now.saturating_duration_since(*slot.get()) >= debounce {
                    *slot.get_mut() = now;
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Check if a trigger has `single_instance` mode enabled.
    ///
    /// Returns `Some(true)` if enabled, `Some(false)` if disabled, or `None`
    /// if the trigger doesn't exist.
    ///
    /// Uses a read-only `SELECT` on the launch hot path and debounces
    /// `invocation_trigger.last_run` updates asynchronously so high-RPS bursts
    /// on the same trigger do not serialize on a row lock + WAL sync per run.
    pub async fn get_trigger_single_instance(
        &self,
        trigger_id: &str,
    ) -> Result<Option<bool>, ExecutionError> {
        let single_instance = sqlx::query_scalar::<_, bool>(
            "SELECT single_instance FROM invocation_trigger WHERE id = $1",
        )
        .bind(trigger_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| ExecutionError::DatabaseError(format!("Failed to get trigger: {}", e)))?;

        if single_instance.is_some()
            && Self::should_stamp_trigger_last_run_at(
                &self.trigger_last_run_stamped,
                trigger_id,
                Instant::now(),
                TRIGGER_LAST_RUN_DEBOUNCE,
            )
        {
            let pool = self.pool.clone();
            let trigger_id = trigger_id.to_string();
            runtara_store_postgres::tenant_scope::spawn(async move {
                if let Err(err) =
                    sqlx::query("UPDATE invocation_trigger SET last_run = NOW() WHERE id = $1")
                        .bind(&trigger_id)
                        .execute(&pool)
                        .await
                {
                    warn!(
                        trigger_id = %trigger_id,
                        error = %err,
                        "Failed to stamp debounced invocation_trigger.last_run"
                    );
                }
            });
        }

        Ok(single_instance)
    }

    // =========================================================================
    // Execution read API (proxy to Runtara)
    // =========================================================================

    /// Get execution results by instance ID (proxies to runtara-environment).
    pub async fn get_execution(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<WorkflowInstanceDto, ExecutionError> {
        let client = self.require_runtime_client()?;

        let info = match client.get_instance_info(instance_id).await {
            Ok(info) => info,
            Err(e) if is_runtime_instance_not_found(&e) => {
                if let Some(instance) = self
                    .find_recent_execution_summary(tenant_id, instance_id, None)
                    .await?
                {
                    warn!(
                        tenant_id = %tenant_id,
                        instance_id = %instance_id,
                        "Runtime detail lookup returned not found; returning execution list summary"
                    );
                    return Ok(instance);
                }
                // A queued run, or one whose launch failed (for example its
                // compilation), has a durable request but no runtime instance.
                let request = self
                    .outbox
                    .request_for_instance(tenant_id, instance_id)
                    .await
                    .map_err(|e| {
                        ExecutionError::DatabaseError(format!(
                            "Failed to read execution request: {e}"
                        ))
                    })?;
                if let Some(instance) = request.and_then(|request| {
                    crate::workers::runtara_dto::request_instance_dto(instance_id, request)
                }) {
                    return Ok(instance);
                }
                return Err(ExecutionError::NotFound(format!(
                    "Instance '{}' not found",
                    instance_id
                )));
            }
            Err(e) => {
                return Err(ExecutionError::DatabaseError(format!(
                    "Failed to get instance from Runtara: {}",
                    e
                )));
            }
        };

        if info.tenant_id != tenant_id {
            warn!(
                instance_id = %instance_id,
                requested_tenant_id = %tenant_id,
                instance_tenant_id = %info.tenant_id,
                "Execution lookup denied because instance tenant does not match request tenant"
            );
            return Err(ExecutionError::NotFound(format!(
                "Instance '{}' not found",
                instance_id
            )));
        }

        let mut instance = runtara_info_to_dto(info);
        self.enrich_state(&mut instance, tenant_id, instance_id)
            .await;
        self.enrich_detail_metadata(&mut instance, tenant_id).await;
        // A run moved onto another version says so: it is not running the
        // version it started on.
        match client.run_upgrades().history(tenant_id, instance_id).await {
            Ok(upgrades) => instance.upgrades = upgrades,
            Err(error) => {
                warn!(instance_id = %instance_id, %error, "a run's upgrades could not be read")
            }
        }
        Ok(instance)
    }

    async fn enrich_detail_metadata(&self, instance: &mut WorkflowInstanceDto, tenant_id: &str) {
        if !instance.workflow_id.is_empty()
            && let Ok(Some(wf)) = self
                .workflow_repo
                .get_by_id(tenant_id, &instance.workflow_id, None)
                .await
        {
            if instance.workflow_name.is_none() {
                instance.workflow_name = Some(wf.name);
            }
            if instance.space_id.is_none() {
                instance.space_id = wf.space_id;
            }
        }
        if instance.started_by.is_none() {
            if instance.parent_instance_id.is_some() {
                instance.started_by = Some("child_run".to_string());
            } else if let Ok(Some(req)) = self
                .outbox
                .request_for_instance(tenant_id, &instance.id)
                .await
            {
                instance.started_by = Some(super::runtara_dto::started_by_from_trigger_event(
                    &req.trigger_event,
                    req.parent_instance_id.as_deref(),
                ));
                instance.started_by_user =
                    super::runtara_dto::started_by_user_from_trigger_event(&req.trigger_event);
            } else {
                instance.started_by = Some("manual".to_string());
            }
        }
        if let Some(client) = self.runtime_client.as_ref() {
            if let Ok(mut decisions) = client
                .open_decision_ids_for_instances(tenant_id, std::slice::from_ref(&instance.id))
                .await
            {
                instance.decision_id = decisions.remove(&instance.id);
            }
            match client.get_instance_permissions(&instance.id).await {
                Ok(permissions) => {
                    instance.permissions = permissions.filter(|p| !p.is_unrestricted());
                }
                Err(error) => {
                    warn!(
                        instance_id = %instance.id,
                        %error,
                        "a run's permissions could not be read"
                    );
                }
            }
            if matches!(
                instance.status,
                crate::types::ExecutionStatus::Failed | crate::types::ExecutionStatus::Timeout
            ) && instance.failed_step.is_none()
            {
                instance.failed_step =
                    Self::resolve_failed_step_number(client, tenant_id, &instance.id).await;
            }
        }
        let disp = super::runtara_dto::workflow_instance_display_status(instance);
        instance.status_text = super::runtara_dto::format_status_text(
            disp,
            instance.error.as_deref(),
            instance.suspension_reason,
            instance.failed_step,
            instance.retried_from_step,
        );
    }

    fn summary_step_number(
        ordered: &[crate::api::services::spaces::OrderedWorkflowStep],
        subgraph_counts: &std::collections::HashMap<&str, usize>,
        summary: &crate::runtime_types::StepSummary,
        ancestry: Option<&crate::api::handlers::step_summaries::ScopeAncestry>,
    ) -> Option<i32> {
        match summary.scope_id.as_deref() {
            None => ordered
                .iter()
                .find(|s| s.step_id == summary.step_id && s.loop_path.is_empty())
                .map(|s| s.number),
            Some(scope_id) => {
                let scope_parent = ancestry.map(|a| &a.parents);
                let scope_step = ancestry.map(|a| &a.steps);
                if let Some(found) = ordered.iter().find(|s| {
                    s.step_id == summary.step_id
                        && !s.loop_path.is_empty()
                        && runtara_core::persistence::checkpoint_scope::scope_id_matches_loop_path(
                            scope_id,
                            &s.loop_path,
                            scope_parent,
                            scope_step,
                        )
                }) {
                    return Some(found.number);
                }
                let allow_opaque = subgraph_counts
                    .get(summary.step_id.as_str())
                    .copied()
                    .unwrap_or(0)
                    == 1;
                if allow_opaque
                    && !runtara_core::persistence::checkpoint_scope::is_structured_scope_id(
                        scope_id,
                    )
                {
                    return ordered
                        .iter()
                        .find(|s| s.step_id == summary.step_id && !s.loop_path.is_empty())
                        .map(|s| s.number);
                }
                None
            }
        }
    }

    #[cfg(test)]
    fn failed_step_from_summaries(
        ordered: &[crate::api::services::spaces::OrderedWorkflowStep],
        summaries: &[crate::runtime_types::StepSummary],
    ) -> (Option<i32>, std::collections::HashSet<i32>) {
        Self::failed_step_from_summaries_with_ancestry(ordered, summaries, None)
    }

    fn failed_step_from_summaries_with_ancestry(
        ordered: &[crate::api::services::spaces::OrderedWorkflowStep],
        summaries: &[crate::runtime_types::StepSummary],
        ancestry: Option<&crate::api::handlers::step_summaries::ScopeAncestry>,
    ) -> (Option<i32>, std::collections::HashSet<i32>) {
        let mut subgraph_counts: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        for s in ordered {
            if !s.loop_path.is_empty() {
                *subgraph_counts.entry(s.step_id.as_str()).or_insert(0) += 1;
            }
        }
        let mut executed_numbers = std::collections::HashSet::with_capacity(summaries.len());
        let mut explicit_failed_num = None;
        let mut running_num = None;
        let mut envelope_failed_num = None;
        let mut fail_node_summaries: Vec<&crate::runtime_types::StepSummary> = Vec::new();
        for summary in summaries {
            if let Some(num) =
                Self::summary_step_number(ordered, &subgraph_counts, summary, ancestry)
            {
                executed_numbers.insert(num);
                match summary.status {
                    crate::runtime_types::StepStatus::Failed => {
                        explicit_failed_num =
                            Some(explicit_failed_num.map_or(num, |m: i32| m.max(num)));
                    }
                    crate::runtime_types::StepStatus::Running => {
                        running_num = Some(running_num.map_or(num, |m: i32| m.max(num)));
                    }
                    crate::runtime_types::StepStatus::Completed => {
                        if summary
                            .outputs
                            .as_ref()
                            .and_then(|o| o.get("_error").and_then(|v| v.as_bool()))
                            == Some(true)
                        {
                            envelope_failed_num =
                                Some(envelope_failed_num.map_or(num, |m: i32| m.max(num)));
                        }
                    }
                }
            } else if summary.step_type == "Fail"
                && (summary.status == crate::runtime_types::StepStatus::Failed
                    || summary
                        .outputs
                        .as_ref()
                        .and_then(|o| o.get("_error").and_then(|v| v.as_bool()))
                        == Some(true))
            {
                fail_node_summaries.push(summary);
            }
        }
        let fail_node_num = if !fail_node_summaries.is_empty() && !ordered.is_empty() {
            fail_node_summaries.sort_by_key(|s| s.started_at);
            let num = ordered.len() as i32 + fail_node_summaries.len() as i32;
            executed_numbers.insert(num);
            Some(num)
        } else {
            None
        };
        let failed = explicit_failed_num
            .or(running_num)
            .or(envelope_failed_num)
            .or(fail_node_num);
        (failed, executed_numbers)
    }

    async fn fetch_scope_ancestry(
        client: &RuntimeClient,
        instance_id: &str,
    ) -> crate::api::handlers::step_summaries::ScopeAncestry {
        const PAGE_SIZE: u32 = 1000;
        const MAX_PAGES: usize = 20;
        let mut events = Vec::new();
        for subtype in ["scope_enter", "scope_exit"] {
            let mut offset = 0u32;
            for _ in 0..MAX_PAGES {
                let opts = crate::runtime_types::ListEventsOptions {
                    subtype: Some(subtype.to_string()),
                    limit: Some(PAGE_SIZE),
                    offset: Some(offset),
                    sort_order: Some(crate::runtime_types::EventSortOrder::Asc),
                    ..Default::default()
                };
                let Ok(page) = client.list_events(instance_id, Some(opts)).await else {
                    break;
                };
                let count = page.events.len();
                let total = page.total_count as usize;
                events.extend(page.events);
                if count == 0 || count < PAGE_SIZE as usize || total <= offset as usize + count {
                    break;
                }
                offset = offset.saturating_add(PAGE_SIZE);
            }
        }
        crate::api::handlers::step_summaries::build_scope_ancestry_from_events(&events)
    }

    async fn list_all_step_summaries(
        client: &RuntimeClient,
        instance_id: &str,
    ) -> Result<Vec<crate::runtime_types::StepSummary>, crate::runtime_client::RuntimeError> {
        const PAGE_SIZE: u32 = 1000;
        let mut all = Vec::new();
        let mut offset = 0u32;
        loop {
            let opts = crate::runtime_types::ListStepSummariesOptions::new()
                .with_limit(PAGE_SIZE)
                .with_offset(offset);
            let page = client.list_step_summaries(instance_id, Some(opts)).await?;
            let count = page.steps.len();
            let total = page.total_count as usize;
            all.extend(page.steps);
            if count == 0 || count < PAGE_SIZE as usize || all.len() >= total {
                break;
            }
            offset = offset.saturating_add(PAGE_SIZE);
        }
        Ok(all)
    }

    /// The steps of the module `image_id` was compiled to, when the module
    /// lowering compiled it (`api::services::lisp_module_steps`). `None` for
    /// an image of the way in use, and for one that cannot be read.
    async fn lisp_module_steps_of_image(
        client: &RuntimeClient,
        tenant_id: &str,
        image_id: &str,
    ) -> Option<Vec<crate::api::services::lisp_module_steps::LispModuleStep>> {
        let image = client.get_image(image_id, tenant_id).await.ok()??;
        crate::api::services::lisp_module_steps::steps_of_image(&image)
    }

    /// [`Self::lisp_module_steps_of_image`] for the image a run ran.
    async fn lisp_module_steps_of_run(
        client: &RuntimeClient,
        tenant_id: &str,
        instance_id: &str,
    ) -> Option<Vec<crate::api::services::lisp_module_steps::LispModuleStep>> {
        let info = client.get_instance_info(instance_id).await.ok()?;
        Self::lisp_module_steps_of_image(client, tenant_id, &info.image_id).await
    }

    async fn resolve_failed_step_number(
        client: &RuntimeClient,
        tenant_id: &str,
        instance_id: &str,
    ) -> Option<i32> {
        let steps = Self::lisp_module_steps_of_run(client, tenant_id, instance_id).await?;
        let ordered = crate::api::services::lisp_module_steps::ordered_module_steps(&steps);
        if ordered.is_empty() {
            return None;
        }
        let summaries = Self::list_all_step_summaries(client, instance_id)
            .await
            .ok()?;
        let ancestry = if summaries.iter().any(|s| s.scope_id.is_some()) {
            Some(Self::fetch_scope_ancestry(client, instance_id).await)
        } else {
            None
        };
        Self::failed_step_from_summaries_with_ancestry(&ordered, &summaries, ancestry.as_ref()).0
    }

    async fn find_recent_execution_summary(
        &self,
        tenant_id: &str,
        instance_id: &str,
        workflow_id: Option<&str>,
    ) -> Result<Option<WorkflowInstanceDto>, ExecutionError> {
        const PAGE_SIZE: u32 = 100;
        const MAX_PAGES: u32 = 10;

        let client = self.require_runtime_client()?;

        for page in 0..MAX_PAGES {
            let mut options = ListInstancesOptions::new()
                .with_tenant_id(tenant_id)
                .with_limit(PAGE_SIZE)
                .with_offset(page * PAGE_SIZE)
                .with_order_by(ListInstancesOrder::CreatedAtDesc);

            if let Some(workflow_id) = workflow_id {
                options = options.with_image_name_prefix(format!("{}:", workflow_id));
            }

            let result = client
                .list_instances_with_options(options)
                .await
                .map_err(|e| {
                    ExecutionError::DatabaseError(format!(
                        "Failed to query Runtara for execution fallback: {}",
                        e
                    ))
                })?;

            let total_count = result.total_count;
            let page_len = result.instances.len() as u32;

            if let Some(instance) = result
                .instances
                .into_iter()
                .find(|instance| instance.instance_id == instance_id)
            {
                let image_ids = vec![instance.image_id.clone()];
                let workflow_info = self
                    .workflow_repo
                    .get_workflow_info_by_image_ids(tenant_id, &image_ids)
                    .await
                    .map_err(|e| {
                        ExecutionError::DatabaseError(format!(
                            "Failed to fetch workflow info for execution fallback: {}",
                            e
                        ))
                    })?;

                let (resolved_workflow_id, version, workflow_name) =
                    match workflow_info.get(&instance.image_id) {
                        Some((sid, version, name)) => {
                            let name = (!name.is_empty()).then_some(name.clone());
                            (sid.clone(), *version, name)
                        }
                        None => {
                            let (workflow_id, version) = workflow_info_from_image_name(
                                &instance.image_name,
                            )
                            .unwrap_or_else(|| (workflow_id.unwrap_or_default().to_string(), 0));
                            (workflow_id, version, None)
                        }
                    };

                return Ok(Some(runtara_instance_to_dto_with_info(
                    instance,
                    resolved_workflow_id,
                    version,
                    workflow_name,
                )));
            }

            if page_len == 0 || (page + 1) * PAGE_SIZE >= total_count {
                break;
            }
        }

        Ok(None)
    }

    /// Replay a previous instance by queuing the latest version of the same
    /// workflow with the original instance inputs.
    pub async fn replay(
        &self,
        tenant_id: &str,
        original_instance_id: &str,
    ) -> Result<QueuedExecution, ExecutionError> {
        let _ = Uuid::parse_str(original_instance_id).map_err(|_| {
            ExecutionError::ValidationError(
                "Invalid instance ID format. Instance ID must be a valid UUID".to_string(),
            )
        })?;

        let client = self.require_runtime_client()?;
        let info = client
            .get_instance_info(original_instance_id)
            .await
            .map_err(|e| {
                let error_str = e.to_string();
                warn!(
                    instance_id = %original_instance_id,
                    tenant_id = %tenant_id,
                    error = %error_str,
                    "Failed to get original instance info for replay"
                );
                if error_str.contains("not found") || error_str.contains("InstanceNotFound") {
                    ExecutionError::NotFound(format!(
                        "Instance '{}' not found",
                        original_instance_id
                    ))
                } else {
                    ExecutionError::DatabaseError(format!(
                        "Failed to get instance from Runtara: {}",
                        e
                    ))
                }
            })?;

        if info.tenant_id != tenant_id {
            warn!(
                instance_id = %original_instance_id,
                requested_tenant_id = %tenant_id,
                instance_tenant_id = %info.tenant_id,
                "Replay denied because instance tenant does not match request tenant"
            );
            return Err(ExecutionError::NotFound(format!(
                "Instance '{}' not found",
                original_instance_id
            )));
        }

        let workflow_id = self
            .workflow_id_for_instance_image(tenant_id, &info.image_name, &info.image_id)
            .await?;
        let latest_version = self
            .workflow_repo
            .get_latest_version(tenant_id, &workflow_id)
            .await
            .map_err(|e| {
                ExecutionError::DatabaseError(format!(
                    "Failed to get latest workflow version for replay: {}",
                    e
                ))
            })?
            .ok_or_else(|| {
                ExecutionError::NotFound(format!("Workflow '{}' not found", workflow_id))
            })?;

        if latest_version <= 0 {
            return Err(ExecutionError::NotFound(format!(
                "Workflow '{}' has no versions",
                workflow_id
            )));
        }

        let original_inputs = info.input.ok_or_else(|| {
            ExecutionError::ValidationError(format!(
                "Original instance '{}' does not have stored inputs and cannot be replayed",
                original_instance_id
            ))
        })?;
        let validated_inputs = validate_workflow_inputs(original_inputs)
            .map_err(|e| ExecutionError::ValidationError(e.message))?;
        let original_permissions = client
            .get_instance_permissions(original_instance_id)
            .await
            .map_err(|e| {
                ExecutionError::DatabaseError(format!(
                    "Failed to load permissions for original instance '{}': {}",
                    original_instance_id, e
                ))
            })?;

        self.queue(QueueRequest {
            run_label: info.run_label,
            tenant_id,
            workflow_id: &workflow_id,
            version: Some(latest_version),
            inputs: validated_inputs,
            debug: false,
            correlation_id: None,
            idempotency_key: None,
            trigger_source: TriggerSource::Replay {
                original_instance_id: original_instance_id.to_string(),
            },
            instance_id: None,
            permissions: original_permissions,
        })
        .await
    }

    /// Verify retained instance ownership without pending-input or liveness checks.
    pub async fn authorize_execution(
        &self,
        workflow_id: &str,
        instance_id: &str,
        tenant_id: &str,
    ) -> Result<crate::runtime_client::InstanceInfo, ExecutionError> {
        let _ = Uuid::parse_str(instance_id).map_err(|_| {
            ExecutionError::ValidationError(
                "Invalid instance ID format. Instance ID must be a valid UUID".to_string(),
            )
        })?;

        let client = self.require_runtime_client()?;

        let info = client.get_instance_info(instance_id).await.map_err(|e| {
            let error_str = e.to_string();
            warn!(
                instance_id = %instance_id,
                workflow_id = %workflow_id,
                error = %error_str,
                "Failed to get instance info from Runtara"
            );
            if error_str.contains("not found") || error_str.contains("InstanceNotFound") {
                ExecutionError::NotFound(format!(
                    "Instance '{}' not found for workflow '{}'",
                    instance_id, workflow_id
                ))
            } else {
                ExecutionError::DatabaseError(format!("Failed to get instance from Runtara: {}", e))
            }
        })?;

        // Verify the instance belongs to the expected workflow by checking image_name
        let expected_prefix = format!("{}:", workflow_id);
        debug!(
            instance_id = %instance_id,
            image_name = %info.image_name,
            image_id = %info.image_id,
            expected_prefix = %expected_prefix,
            "Checking instance workflow match"
        );
        if info.tenant_id != tenant_id || !info.image_name.starts_with(&expected_prefix) {
            warn!(
                instance_id = %instance_id,
                image_name = %info.image_name,
                expected_prefix = %expected_prefix,
                "Instance image_name does not match expected workflow prefix"
            );
            return Err(ExecutionError::NotFound(format!(
                "Instance '{}' not found for workflow '{}'",
                instance_id, workflow_id
            )));
        }

        Ok(info)
    }

    /// Read published state consistently on both instance-detail endpoints.
    async fn enrich_state(
        &self,
        instance: &mut WorkflowInstanceDto,
        tenant_id: &str,
        instance_id: &str,
    ) {
        let Some(client) = self.runtime_client.as_ref() else {
            return;
        };
        // The run's published state; a failed read leaves it out rather than
        // failing the whole lookup.
        match client.get_run_state(tenant_id, instance_id).await {
            Ok(Some(record)) => {
                instance.state = Some(Value::Object(record.state));
                instance.state_updated_at = Some(record.updated_at.to_rfc3339());
            }
            Ok(None) => {}
            Err(error) => warn!(
                instance_id = %instance_id,
                error = %error,
                "Reading the run's state failed"
            ),
        }
    }

    /// Get an execution enriched with workflow metadata.
    pub async fn get_execution_with_metadata(
        &self,
        workflow_id: &str,
        instance_id: &str,
        tenant_id: &str,
    ) -> Result<ExecutionWithMetadata, ExecutionError> {
        let info = self
            .authorize_execution(workflow_id, instance_id, tenant_id)
            .await?;
        let client = self.require_runtime_client()?;

        let workflow = self
            .workflow_repo
            .get_by_id(tenant_id, workflow_id, None)
            .await
            .map_err(|e| ExecutionError::DatabaseError(format!("Failed to get workflow: {}", e)))?;

        let (workflow_name, workflow_description) = match workflow {
            Some(s) => (Some(s.name), Some(s.description)),
            None => (None, None),
        };

        let mut result =
            runtara_info_to_execution_with_metadata(info, workflow_name, workflow_description);
        self.enrich_state(&mut result.instance, tenant_id, instance_id)
            .await;
        enrich_pending_input(
            std::slice::from_mut(&mut result.instance),
            client,
            tenant_id,
        )
        .await
        .map_err(|error| ExecutionError::RuntimeError(error.to_string()))?;
        match client.run_upgrades().history(tenant_id, instance_id).await {
            Ok(upgrades) => result.instance.upgrades = upgrades,
            Err(error) => {
                warn!(instance_id = %instance_id, %error, "a run's upgrades could not be read")
            }
        }
        match client.get_instance_permissions(instance_id).await {
            Ok(permissions) => {
                result.instance.permissions = permissions.filter(|p| !p.is_unrestricted());
            }
            Err(error) => {
                warn!(instance_id = %instance_id, %error, "a run's permissions could not be read")
            }
        }

        Ok(result)
    }

    /// List executions for a specific workflow (with pagination).
    pub async fn list_executions(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        page: Option<i32>,
        size: Option<i32>,
    ) -> Result<PageWorkflowInstanceHistoryDto, ExecutionError> {
        let page = crate::api::utils::pagination::normalize_page(page);
        let size = size.unwrap_or(10).clamp(1, 100);

        let client = self.require_runtime_client()?;

        // Image names retain the `{workflow_id}:` prefix, with an optional
        // artifact fingerprint after the version.
        let image_name_prefix = format!("{}:", workflow_id);

        let options = ListInstancesOptions::new()
            .with_tenant_id(tenant_id)
            .with_image_name_prefix(&image_name_prefix)
            .with_limit(size as u32)
            .with_offset((page * size) as u32);

        debug!(
            tenant_id = %tenant_id,
            workflow_id = %workflow_id,
            image_name_prefix = %image_name_prefix,
            page = page,
            size = size,
            "Listing executions from Runtara"
        );

        let result = client
            .list_instances_with_options(options)
            .await
            .map_err(|e| {
                ExecutionError::DatabaseError(format!("Failed to query Runtara: {}", e))
            })?;

        // Fetch the workflow name directly (we already know the workflow id)
        let workflow_name = match self
            .workflow_repo
            .get_workflow_names_bulk(tenant_id, &[workflow_id.to_string()])
            .await
        {
            Ok(names) => names
                .get(workflow_id)
                .map(|(name, _)| name.clone())
                .filter(|n| !n.is_empty()),
            Err(e) => {
                warn!(
                    tenant_id = %tenant_id,
                    workflow_id = %workflow_id,
                    error = %e,
                    "Failed to fetch workflow name"
                );
                None
            }
        };

        // Collect unique image IDs to look up version info
        let image_ids: Vec<String> = result
            .instances
            .iter()
            .map(|inst| inst.image_id.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();

        let version_info: std::collections::HashMap<String, i32> = if !image_ids.is_empty() {
            match self
                .workflow_repo
                .get_workflow_info_by_image_ids(tenant_id, &image_ids)
                .await
            {
                Ok(info) => info.into_iter().map(|(k, (_, ver, _))| (k, ver)).collect(),
                Err(e) => {
                    warn!(
                        tenant_id = %tenant_id,
                        workflow_id = %workflow_id,
                        error = %e,
                        "Failed to fetch version info for executions list"
                    );
                    std::collections::HashMap::new()
                }
            }
        } else {
            std::collections::HashMap::new()
        };

        let mut instances: Vec<WorkflowInstanceDto> = result
            .instances
            .into_iter()
            .map(|inst| {
                let version = version_info
                    .get(&inst.image_id)
                    .copied()
                    .or_else(|| {
                        workflow_info_from_image_name(&inst.image_name)
                            .filter(|(parsed_workflow_id, _)| parsed_workflow_id == workflow_id)
                            .map(|(_, version)| version)
                    })
                    .unwrap_or(0);
                runtara_instance_to_dto_with_info(
                    inst,
                    workflow_id.to_string(),
                    version,
                    workflow_name.clone(),
                )
            })
            .collect();

        enrich_pending_input(&mut instances, client, tenant_id)
            .await
            .map_err(|error| ExecutionError::RuntimeError(error.to_string()))?;

        let total_elements = result.total_count as i64;
        let total_pages = if total_elements == 0 {
            0
        } else {
            ((total_elements as f64) / (size as f64)).ceil() as i32
        };
        let number_of_elements = instances.len() as i32;

        Ok(PageWorkflowInstanceHistoryDto {
            content: instances,
            total_pages,
            total_elements,
            size,
            number: page,
            first: page == 0,
            last: page >= total_pages.max(1) - 1,
            number_of_elements,
        })
    }

    /// Shared run predicates for run lists and request-level Operations queries.
    pub async fn execution_listing_options(
        &self,
        tenant_id: &str,
        page: i32,
        size: i32,
        filters: &ExecutionFilters,
    ) -> Result<ListInstancesOptions, ExecutionError> {
        let mut options = ListInstancesOptions::new()
            .with_tenant_id(tenant_id)
            .with_limit(size as u32)
            .with_offset((i64::from(page) * i64::from(size)).min(i64::from(u32::MAX)) as u32);

        options.search = filters.search.clone();
        options.parent_instance_id = filters.parent_instance_id.clone();
        options.handoff = filters.handoff.clone();
        options.state_filters = filters.state_filters.clone();
        options.state_sort = filters.state_sort.clone();
        options.run_label =
            runtara_dsl::run_label::normalize_run_label(filters.run_label.as_deref())
                .map_err(ExecutionError::ValidationError)?;
        if let Some(search) = filters.search.as_deref() {
            options.search_workflow_ids = self
                .workflow_repo
                .workflow_ids_matching_execution_search(tenant_id, search)
                .await
                .map_err(|e| ExecutionError::DatabaseError(e.to_string()))?;
        }

        if let Some(ref workflow_id) = filters.workflow_id {
            let image_name_prefix = format!("{}:", workflow_id);
            options = options.with_image_name_prefix(&image_name_prefix);
        }

        options.display_statuses = filters.display_statuses.clone();
        options.workflow_ids = filters.workflow_ids.clone();
        options.exact_instance_id = filters.exact_instance_id.clone();

        if let Some(ref statuses) = filters.statuses {
            let runtara_statuses = execution_statuses_to_runtara(statuses);
            if !runtara_statuses.is_empty() {
                options = options.with_statuses(runtara_statuses);
            }
        }

        if let Some(created_from) = filters.created_from {
            options = options.with_created_after(created_from);
        }
        if let Some(created_to) = filters.created_to {
            options = options.with_created_before(inclusive_execution_date_bound(created_to)?);
        }
        if let Some(completed_from) = filters.completed_from {
            options = options.with_finished_after(completed_from);
        }
        if let Some(completed_to) = filters.completed_to {
            options = options.with_finished_before(inclusive_execution_date_bound(completed_to)?);
        }

        let order = match (filters.sort_by.as_str(), filters.sort_order.as_str()) {
            ("created_at", "ASC") => ListInstancesOrder::CreatedAtAsc,
            ("created_at", "DESC") => ListInstancesOrder::CreatedAtDesc,
            ("started_at", "ASC") => ListInstancesOrder::StartedAtAsc,
            ("started_at", "DESC") => ListInstancesOrder::StartedAtDesc,
            ("completed_at", "ASC") => ListInstancesOrder::FinishedAtAsc,
            ("completed_at", "DESC") => ListInstancesOrder::FinishedAtDesc,
            (_, "ASC") => ListInstancesOrder::FinishedAtAsc,
            _ => ListInstancesOrder::FinishedAtDesc,
        };
        options = options.with_order_by(order);

        Ok(options)
    }

    /// Status totals over exactly the listing predicates, without fetching rows.
    pub async fn execution_summary(
        &self,
        tenant_id: &str,
        mut filters: ExecutionFilters,
    ) -> Result<crate::api::dto::executions::ExecutionSummary, ExecutionError> {
        filters.statuses = None;
        filters.display_statuses = None;
        let options = self
            .execution_listing_options(tenant_id, 0, 1, &filters)
            .await?;
        let client = self.require_runtime_client()?;
        let rows = client
            .execution_counts(&options)
            .await
            .map_err(|e| ExecutionError::DatabaseError(e.to_string()))?;
        let mut counts = std::collections::BTreeMap::new();
        let mut total = 0;
        for (status, count) in rows {
            let status = super::runtara_dto::runtara_status_to_execution_status(status).to_string();
            *counts.entry(status).or_insert(0) += count;
            total += count;
        }
        let display_rows = client
            .execution_display_counts(&options)
            .await
            .map_err(|e| ExecutionError::DatabaseError(e.to_string()))?;
        let mut by_display_status = crate::api::dto::executions::RunStatus::empty_display_counts();
        for (status, count) in display_rows {
            if let Some(slot) = by_display_status.get_mut(&status) {
                *slot += count;
            }
        }
        let created_to_bound = match filters.created_to {
            Some(dt) => Some(inclusive_execution_date_bound(dt)?),
            None => None,
        };
        // A request turned away for its run label never launched, so no
        // space handed it anything: as the listing, none is a hand-off.
        let turned_away = if filters.handoff.is_some() {
            0
        } else {
            self.outbox
                .count_label_refused_requests(
                    tenant_id,
                    filters.workflow_id.as_deref(),
                    filters.workflow_ids.as_deref(),
                    options.run_label.as_deref(),
                    filters.parent_instance_id.as_deref(),
                    filters.created_from,
                    created_to_bound,
                    filters.search.as_deref(),
                    &options.search_workflow_ids,
                )
                .await
                .map_err(|e| ExecutionError::DatabaseError(e.to_string()))?
        };
        by_display_status.insert("turned_away".to_string(), turned_away);
        Ok(crate::api::dto::executions::ExecutionSummary {
            total,
            counts,
            by_display_status,
        })
    }

    /// List all executions across all workflows with filtering, sorting, and pagination.
    pub async fn list_all_executions(
        &self,
        tenant_id: &str,
        page: Option<i32>,
        size: Option<i32>,
        filters: ExecutionFilters,
    ) -> Result<PageWorkflowInstanceHistoryDto, ExecutionError> {
        let page = crate::api::utils::pagination::normalize_page(page);
        let size = size.unwrap_or(20).clamp(1, 200);

        let mut filters = filters;
        // A request turned away for its run label never launched, so no
        // space handed it anything.
        if filters.only_label_refused && filters.handoff.is_some() {
            filters.workflow_ids = Some(Vec::new());
        }

        if filters.only_label_refused {
            let normalized_label =
                runtara_dsl::run_label::normalize_run_label(filters.run_label.as_deref())
                    .map_err(ExecutionError::ValidationError)?;
            let search_workflow_ids = if let Some(search) = filters.search.as_deref() {
                self.workflow_repo
                    .workflow_ids_matching_execution_search(tenant_id, search)
                    .await
                    .map_err(|e| ExecutionError::DatabaseError(e.to_string()))?
            } else {
                Vec::new()
            };
            let created_to_bound = match filters.created_to {
                Some(dt) => Some(inclusive_execution_date_bound(dt)?),
                None => None,
            };
            let total_elements = self
                .outbox
                .count_label_refused_requests(
                    tenant_id,
                    filters.workflow_id.as_deref(),
                    filters.workflow_ids.as_deref(),
                    normalized_label.as_deref(),
                    filters.parent_instance_id.as_deref(),
                    filters.created_from,
                    created_to_bound,
                    filters.search.as_deref(),
                    &search_workflow_ids,
                )
                .await
                .map_err(|e| ExecutionError::DatabaseError(e.to_string()))?;
            let rows = self
                .outbox
                .list_label_refused_requests(
                    tenant_id,
                    filters.workflow_id.as_deref(),
                    filters.workflow_ids.as_deref(),
                    normalized_label.as_deref(),
                    filters.parent_instance_id.as_deref(),
                    filters.created_from,
                    created_to_bound,
                    filters.search.as_deref(),
                    &search_workflow_ids,
                    i64::from(size),
                    i64::from(page) * i64::from(size),
                )
                .await
                .map_err(|e| ExecutionError::DatabaseError(e.to_string()))?;
            let wf_ids: Vec<String> = rows
                .iter()
                .map(|(_, req)| req.workflow_id.clone())
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            let workflow_names: std::collections::HashMap<String, String> = if !wf_ids.is_empty() {
                self.workflow_repo
                    .get_workflow_names_bulk(tenant_id, &wf_ids)
                    .await
                    .map(|names| {
                        names
                            .into_iter()
                            .filter(|(_, (name, _))| !name.is_empty())
                            .map(|(sid, (name, _))| (sid, name))
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                std::collections::HashMap::new()
            };
            let content: Vec<WorkflowInstanceDto> = rows
                .into_iter()
                .filter_map(|(instance_id, req)| {
                    let mut dto = super::runtara_dto::request_instance_dto(&instance_id, req)?;
                    if dto.workflow_name.is_none() {
                        dto.workflow_name = workflow_names.get(&dto.workflow_id).cloned();
                    }
                    if dto.status_text.is_none() {
                        dto.status_text = dto.error.clone();
                    }
                    Some(dto)
                })
                .collect();
            let total_pages = if total_elements == 0 {
                0
            } else {
                ((total_elements as f64) / (size as f64)).ceil() as i32
            };
            let number_of_elements = content.len() as i32;
            return Ok(PageWorkflowInstanceHistoryDto {
                content,
                total_pages,
                total_elements,
                size,
                number: page,
                first: page == 0,
                last: page >= total_pages.max(1) - 1,
                number_of_elements,
            });
        }

        let client = self.require_runtime_client()?;

        let options = self
            .execution_listing_options(tenant_id, page, size, &filters)
            .await?;

        debug!(
            tenant_id = %tenant_id,
            page = page,
            size = size,
            workflow_id_filter = ?filters.workflow_id,
            status_filter = ?filters.statuses,
            created_from = ?filters.created_from,
            created_to = ?filters.created_to,
            completed_from = ?filters.completed_from,
            completed_to = ?filters.completed_to,
            "Listing all executions from Runtara"
        );

        let result = client
            .list_instances_with_options(options)
            .await
            .map_err(|e| {
                ExecutionError::DatabaseError(format!("Failed to query Runtara: {}", e))
            })?;

        let image_ids: Vec<String> = result
            .instances
            .iter()
            .map(|inst| inst.image_id.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();

        let workflow_info: std::collections::HashMap<String, (String, i32, String)> =
            if !image_ids.is_empty() {
                match self
                    .workflow_repo
                    .get_workflow_info_by_image_ids(tenant_id, &image_ids)
                    .await
                {
                    Ok(info) => info,
                    Err(e) => {
                        warn!(
                            tenant_id = %tenant_id,
                            error = %e,
                            "Failed to fetch workflow info for executions list"
                        );
                        std::collections::HashMap::new()
                    }
                }
            } else {
                std::collections::HashMap::new()
            };

        let workflow_ids_needing_names: Vec<String> = workflow_info
            .values()
            .filter(|(_, _, name)| name.is_empty())
            .map(|(sid, _, _)| sid.clone())
            .chain(
                result
                    .instances
                    .iter()
                    .filter(|instance| !workflow_info.contains_key(&instance.image_id))
                    .filter_map(|instance| {
                        workflow_info_from_image_name(&instance.image_name)
                            .map(|(workflow_id, _)| workflow_id)
                    }),
            )
            .filter(|sid| !sid.is_empty())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();

        let workflow_names: std::collections::HashMap<String, String> =
            if !workflow_ids_needing_names.is_empty() {
                match self
                    .workflow_repo
                    .get_workflow_names_bulk(tenant_id, &workflow_ids_needing_names)
                    .await
                {
                    Ok(names) => names
                        .into_iter()
                        .filter(|(_, (name, _))| !name.is_empty())
                        .map(|(sid, (name, _))| (sid, name))
                        .collect(),
                    Err(e) => {
                        warn!(
                            tenant_id = %tenant_id,
                            error = %e,
                            "Failed to fetch workflow names"
                        );
                        std::collections::HashMap::new()
                    }
                }
            } else {
                std::collections::HashMap::new()
            };

        let mut instances: Vec<WorkflowInstanceDto> = result
            .instances
            .into_iter()
            .map(|inst| {
                let (workflow_id, version, workflow_name) = workflow_info
                    .get(&inst.image_id)
                    .map(|(sid, ver, name)| {
                        let final_name = if name.is_empty() {
                            workflow_names.get(sid).cloned()
                        } else {
                            Some(name.clone())
                        };
                        (sid.clone(), *ver, final_name)
                    })
                    .unwrap_or_else(|| {
                        let (workflow_id, version) =
                            workflow_info_from_image_name(&inst.image_name)
                                .unwrap_or_else(|| (String::new(), 0));
                        let workflow_name = workflow_names.get(&workflow_id).cloned();
                        (workflow_id, version, workflow_name)
                    });

                runtara_instance_to_dto_with_info(inst, workflow_id, version, workflow_name)
            })
            .collect();

        enrich_pending_input(&mut instances, client, tenant_id)
            .await
            .map_err(|error| ExecutionError::RuntimeError(error.to_string()))?;

        let failed_ids = instances
            .iter()
            .filter(|i| {
                matches!(
                    i.status,
                    crate::types::ExecutionStatus::Failed | crate::types::ExecutionStatus::Timeout
                )
            })
            .map(|i| i.id.clone())
            .collect::<Vec<_>>();
        if !failed_ids.is_empty() {
            let mut failures = client
                .operation_failures(tenant_id, &failed_ids)
                .await
                .map_err(|e| ExecutionError::RuntimeError(e.to_string()))?
                .into_iter()
                .map(|f| (f.instance_id.clone(), f))
                .collect::<std::collections::HashMap<_, _>>();
            for instance in &mut instances {
                if let Some(failure) = failures.remove(&instance.id) {
                    instance.error = failure.error;
                    // Error steps may terminate with structured instance.error
                    // without emitting a failed step_debug_end event.
                    if let Some(detail) = failure
                        .detail
                        .as_deref()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        .or_else(|| {
                            instance
                                .error
                                .as_deref()
                                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        })
                    {
                        instance.error_summary =
                            Some(crate::api::dto::operations::OperationErrorSummary {
                                code: detail
                                    .get("code")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned),
                                category: detail
                                    .get("category")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned),
                                message: detail
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .or_else(|| detail.as_str())
                                    .unwrap_or("Step failed")
                                    .into(),
                                retryable: detail.get("retryable").and_then(Value::as_bool),
                                severity: detail
                                    .get("severity")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned),
                            });
                    }
                }
            }
        }

        if !filters.state_fields.is_empty() {
            let ids = instances.iter().map(|i| i.id.clone()).collect::<Vec<_>>();
            let mut projected = client
                .operation_state_projection(tenant_id, &ids, &filters.state_fields)
                .await
                .map_err(|e| ExecutionError::RuntimeError(e.to_string()))?
                .into_iter()
                .collect::<std::collections::HashMap<_, _>>();
            for instance in &mut instances {
                instance.state = projected.remove(&instance.id).flatten();
            }
        }

        if !instances.is_empty() {
            let ids: Vec<String> = instances.iter().map(|i| i.id.clone()).collect();
            let mut decisions = client
                .open_decision_ids_for_instances(tenant_id, &ids)
                .await
                .unwrap_or_default();
            let mut sources = self
                .outbox
                .request_sources_for_instances(tenant_id, &ids)
                .await
                .unwrap_or_default();
            for instance in &mut instances {
                if instance.decision_id.is_none() {
                    instance.decision_id = decisions.remove(&instance.id);
                }
                if instance.started_by.is_none() {
                    let (started_by, user) = sources
                        .remove(&instance.id)
                        .unwrap_or_else(|| ("manual".to_string(), None));
                    instance.started_by = if instance.parent_instance_id.is_some() {
                        Some("child_run".to_string())
                    } else {
                        Some(started_by)
                    };
                    instance.started_by_user = user;
                }
                if instance.status_text.is_none() {
                    let disp = super::runtara_dto::workflow_instance_display_status(instance);
                    instance.status_text = super::runtara_dto::format_status_text(
                        disp,
                        instance.error.as_deref(),
                        instance.suspension_reason,
                        instance.failed_step,
                        instance.retried_from_step,
                    );
                }
            }
        }

        let total_elements = result.total_count as i64;
        let total_pages = if total_elements == 0 {
            0
        } else {
            ((total_elements as f64) / (size as f64)).ceil() as i32
        };
        let number_of_elements = instances.len() as i32;

        Ok(PageWorkflowInstanceHistoryDto {
            content: instances,
            total_pages,
            total_elements,
            size,
            number: page,
            first: page == 0,
            last: page >= total_pages.max(1) - 1,
            number_of_elements,
        })
    }

    // =========================================================================
    // Lifecycle control (stop / pause / resume)
    // =========================================================================

    /// Stop a running instance of `tenant_id`.
    /// Stop a run the runtime does not hold: one still in admission is
    /// cancelled there and never launches; one Environment has just accepted
    /// is stopped there. `missing` is the runtime's not-found, kept for a run
    /// that is in neither.
    async fn stop_in_admission(
        &self,
        client: &RuntimeClient,
        tenant_id: &str,
        instance_id: &str,
        missing: String,
    ) -> Result<StopOutcome, ExecutionError> {
        use crate::workers::execution_outbox::AdmissionCancel;
        let grace_ms = u64::from(crate::runtime_client::DEFAULT_STOP_GRACE_SECONDS) * 1000;
        let cancelled = self
            .outbox
            .cancel_in_admission(tenant_id, instance_id, STOP_REASON, grace_ms)
            .await
            .map_err(|e| {
                ExecutionError::DatabaseError(format!("Failed to cancel a queued run: {e}"))
            })?;
        let queued = "queued".to_string();
        Ok(match cancelled {
            AdmissionCancel::Cancelled => StopOutcome::Stopped {
                previous_status: queued,
                effect: CommandEffect::Applied,
            },
            // Launching: the cancel is applied once the launch is accepted, or
            // here if it comes back to admission.
            AdmissionCancel::IntentStored => StopOutcome::Stopped {
                previous_status: queued,
                effect: CommandEffect::Requested,
            },
            // Environment accepted it meanwhile: the runtime holds it now.
            AdmissionCancel::Accepted => {
                stop_for(
                    client,
                    tenant_id,
                    instance_id,
                    crate::runtime_client::DEFAULT_STOP_GRACE_SECONDS,
                    STOP_REASON,
                )
                .await?
            }
            AdmissionCancel::AlreadyEnded { state } => StopOutcome::AlreadyStopped {
                status: if state == "cancelled" {
                    state
                } else {
                    "failed".to_string()
                },
            },
            AdmissionCancel::NotFound => return Err(ExecutionError::NotFound(missing)),
        })
    }

    pub async fn stop(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<StopOutcome, ExecutionError> {
        validate_instance_uuid(instance_id)?;
        let client = self.require_runtime_client()?;
        let open_decision_ids: Vec<String> = if self.live_handles().is_some() {
            client
                .list_decision_sources(tenant_id, false)
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|r| r.instance_id == instance_id)
                .map(|r| r.request_id)
                .collect()
        } else {
            Vec::new()
        };
        let outcome = match stop_for(
            client,
            tenant_id,
            instance_id,
            crate::runtime_client::DEFAULT_STOP_GRACE_SECONDS,
            STOP_REASON,
        )
        .await
        {
            // The runtime does not hold the run yet: it is still in admission,
            // where a Stop cancels it (it shows as running there too).
            Err(ExecutionError::NotFound(missing)) => {
                self.stop_in_admission(client, tenant_id, instance_id, missing)
                    .await?
            }
            other => other?,
        };
        if matches!(outcome, StopOutcome::Stopped { .. })
            && let Some((engine_arc, bus)) = self.live_handles()
        {
            crate::api::services::live_events::publish_run_lifecycle_coalesced(
                &self.pool,
                Some(client),
                engine_arc.clone(),
                &bus,
                tenant_id,
                instance_id,
                false,
            )
            .await;
            crate::api::services::live_events::publish_run_step(
                &self.pool,
                Some(client),
                engine_arc.as_deref(),
                &bus,
                tenant_id,
                instance_id,
                None,
            )
            .await;
            for decision_id in &open_decision_ids {
                crate::api::services::live_events::publish_decision_by_id(
                    &self.pool,
                    Some(client),
                    &bus,
                    tenant_id,
                    instance_id,
                    decision_id,
                    true,
                )
                .await;
            }
            if !open_decision_ids.is_empty() {
                crate::api::services::live_events::publish_waiting_count(
                    &self.pool,
                    Some(client),
                    &bus,
                    tenant_id,
                )
                .await;
            }
        }
        Ok(outcome)
    }

    /// Pause a workflow instance of `tenant_id`; a waiting run pauses at once.
    pub async fn pause(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<PauseOutcome, ExecutionError> {
        validate_instance_uuid(instance_id)?;
        let client = self.require_runtime_client()?;
        let outcome = pause_for(client, tenant_id, instance_id, true).await?;
        if matches!(outcome, PauseOutcome::Paused { .. })
            && let Some((engine_arc, bus)) = self.live_handles()
        {
            crate::api::services::live_events::publish_run_lifecycle_coalesced(
                &self.pool,
                Some(client),
                engine_arc,
                &bus,
                tenant_id,
                instance_id,
                false,
            )
            .await;
        }
        Ok(outcome)
    }

    /// Tells live views of `instance_id` that the run changed where nothing
    /// of its own lifecycle said so: it was moved onto another version.
    pub async fn publish_run_update(&self, tenant_id: &str, instance_id: &str) {
        if let (Some(client), Some((engine_arc, bus))) =
            (self.runtime_client.as_ref(), self.live_handles())
        {
            crate::api::services::live_events::publish_run_lifecycle_coalesced(
                &self.pool,
                Some(client),
                engine_arc,
                &bus,
                tenant_id,
                instance_id,
                false,
            )
            .await;
        }
    }

    /// How each of `instance_ids` was started, and by whom, where the server
    /// recorded it: `(started_by, started_by_user)` as the run list says them.
    pub async fn started_by_of(
        &self,
        tenant_id: &str,
        instance_ids: &[String],
    ) -> std::collections::HashMap<String, (String, Option<String>)> {
        self.outbox
            .request_sources_for_instances(tenant_id, instance_ids)
            .await
            .unwrap_or_default()
    }

    /// Resume a suspended workflow instance of `tenant_id` (requires explicit pause
    /// on the public HTTP API).
    pub async fn resume(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<ResumeOutcome, ExecutionError> {
        validate_instance_uuid(instance_id)?;
        let client = self.require_runtime_client()?;
        let outcome = resume_for(client, tenant_id, instance_id, true).await?;
        if matches!(outcome, ResumeOutcome::Resumed { .. })
            && let Some((engine_arc, bus)) = self.live_handles()
        {
            crate::api::services::live_events::publish_run_lifecycle_coalesced(
                &self.pool,
                Some(client),
                engine_arc,
                &bus,
                tenant_id,
                instance_id,
                false,
            )
            .await;
        }
        Ok(outcome)
    }

    /// Retry a failed workflow instance from 1-based step `from_step`.
    pub async fn retry_instance(
        &self,
        tenant_id: &str,
        instance_id: &str,
        from_step: i32,
    ) -> Result<WorkflowInstanceDto, ExecutionError> {
        validate_instance_uuid(instance_id)?;
        let client = self.require_runtime_client()?;
        let info = match client.get_instance_info(instance_id).await {
            Ok(info) if info.tenant_id == tenant_id => info,
            Ok(_) => {
                return Err(ExecutionError::NotFound(format!(
                    "Instance '{instance_id}' not found"
                )));
            }
            Err(e) if is_runtime_instance_not_found(&e) => {
                return Err(ExecutionError::NotFound(format!(
                    "Instance '{instance_id}' not found"
                )));
            }
            Err(e) => {
                return Err(ExecutionError::DatabaseError(format!(
                    "Failed to get instance from Runtara: {e}"
                )));
            }
        };

        if info.status != crate::runtime_types::InstanceStatus::Failed {
            return Err(ExecutionError::NotFailed(info.status.as_str().to_string()));
        }

        // What a retry clears is named by the keys the run recorded under. A
        // run compiled to a module records under its plug's own, which its
        // image names; one whose image does not is refused here, before
        // anything of the run is changed. An image that cannot be read is
        // refused too: its lowering is not known.
        let image = client
            .get_image(&info.image_id, tenant_id)
            .await
            .map_err(|e| {
                ExecutionError::RuntimeError(format!(
                    "Failed to read image '{}' of the run to retry: {e}",
                    info.image_id
                ))
            })?;
        let module = retried_module_of(image.as_ref())?;

        let ordered_steps =
            crate::api::services::lisp_module_steps::ordered_module_steps(&module.steps);
        let summaries = Self::list_all_step_summaries(client, instance_id)
            .await
            .unwrap_or_default();
        let has_scoped_summaries = summaries.iter().any(|s| s.scope_id.is_some());
        let ancestry = if has_scoped_summaries {
            Some(Self::fetch_scope_ancestry(client, instance_id).await)
        } else {
            None
        };
        let (failed_step_num, executed_step_numbers) =
            Self::failed_step_from_summaries_with_ancestry(
                &ordered_steps,
                &summaries,
                ancestry.as_ref(),
            );
        validate_retry_from_step(
            &ordered_steps,
            &executed_step_numbers,
            failed_step_num,
            from_step,
        )?;

        // For a run compiled to a module, what is run again is the outermost
        // step around the one asked for and every step after it, and what is
        // cleared is what its plug recorded of them.
        let module_retry = module.retry(from_step).ok_or_else(|| {
            ExecutionError::InvalidStep(format!(
                "Step {from_step} does not exist in the workflow's module"
            ))
        })?;
        let (target_steps, target_step_ids) = crate::api::services::spaces::reachable_retry_steps(
            &ordered_steps,
            module_retry.first_step,
        );
        let record_targets = module_retry.record_targets;
        let target_step_scopes = crate::api::services::spaces::retry_step_targets(&target_steps);

        // The state writes are found by the store from the records it clears
        // (each a state write's record, `<frames>_s`): none is named here.
        let state_operation_ids: Vec<String> = Vec::new();

        match client
            .retry_instance(runtara_environment::handlers::RetryInstanceRequest {
                tenant_id: tenant_id.to_string(),
                instance_id: instance_id.to_string(),
                from_step,
                target_step_ids,
                target_step_scopes,
                state_operation_ids,
                record_targets,
            })
            .await
            .map_err(|e| ExecutionError::DatabaseError(format!("Failed to retry instance: {e}")))?
        {
            runtara_environment::handlers::RetryInstanceOutcome::Enqueued(_) => {}
            runtara_environment::handlers::RetryInstanceOutcome::NotFound => {
                return Err(ExecutionError::NotFound(format!(
                    "Instance '{instance_id}' not found"
                )));
            }
            runtara_environment::handlers::RetryInstanceOutcome::NotFailed { status } => {
                return Err(ExecutionError::NotFailed(status));
            }
            runtara_environment::handlers::RetryInstanceOutcome::InvalidStep(msg) => {
                return Err(ExecutionError::InvalidStep(msg));
            }
            runtara_environment::handlers::RetryInstanceOutcome::Conflict(msg) => {
                return Err(ExecutionError::DatabaseError(msg));
            }
        }

        if let Some((engine_arc, bus)) = self.live_handles() {
            crate::api::services::live_events::publish_run_lifecycle_coalesced(
                &self.pool,
                Some(client),
                engine_arc.clone(),
                &bus,
                tenant_id,
                instance_id,
                false,
            )
            .await;
            crate::api::services::live_events::publish_run_step(
                &self.pool,
                Some(client),
                engine_arc.as_deref(),
                &bus,
                tenant_id,
                instance_id,
                None,
            )
            .await;
        }

        self.get_execution(tenant_id, instance_id).await
    }

    /// List archived step attempts preserved across manual retries.
    pub async fn list_step_attempts(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<Vec<runtara_core::persistence::StepAttemptRecord>, ExecutionError> {
        validate_instance_uuid(instance_id)?;
        self.require_runtime_client()?
            .list_step_attempts(tenant_id, instance_id)
            .await
            .map_err(|e| {
                ExecutionError::DatabaseError(format!("Failed to list step attempts: {e}"))
            })
    }

    // =========================================================================
    // Internal helpers
    // =========================================================================

    fn require_runtime_client(&self) -> Result<&Arc<RuntimeClient>, ExecutionError> {
        self.runtime_client.as_ref().ok_or_else(|| {
            ExecutionError::NotConnected(
                "Runtime client not configured. Cannot reach runtara-environment.".to_string(),
            )
        })
    }

    /// Resolve an explicit or current/latest version for a workflow.
    /// The version that runs when none is named and none was chosen through
    /// the engine: the latest that is not known to fail to compile. In a
    /// process that keeps no record of what was chosen, the server database's
    /// choice stands, by the same rule when there is none.
    async fn version_when_none_was_chosen(
        &self,
        tenant_id: &str,
        workflow_id: &str,
    ) -> Result<Option<i32>, sqlx::Error> {
        // The latest version not known to fail to compile: a save that does
        // not compile does not take the workflow over.
        if crate::engine::approvals::installed().is_some() {
            self.workflow_repo
                .get_latest_runnable_version(tenant_id, workflow_id)
                .await
        } else {
            self.workflow_repo
                .get_current_or_latest_version(tenant_id, workflow_id)
                .await
        }
    }

    /// Refuses a version whose definition is not the one approved to run,
    /// before anything is compiled or queued for it. Every launch is held to
    /// the same in `ensure_compiled`; this says so to whoever asked.
    async fn require_approved(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<(), ExecutionError> {
        let Some(approvals) = crate::engine::approvals::installed() else {
            return Ok(());
        };
        // A version that is not there is said to be so by what looks for it.
        if approvals
            .source(tenant_id, workflow_id, version)
            .await
            .map_err(ExecutionError::DatabaseError)?
            .is_none()
        {
            return Ok(());
        }
        match approvals
            .verdict(tenant_id, workflow_id, version, None)
            .await
            .map_err(ExecutionError::DatabaseError)?
        {
            crate::engine::approvals::Verdict::Refuse => Err(ExecutionError::WorkflowNotRunnable {
                workflow_id: workflow_id.to_string(),
                version,
                error: crate::engine::approvals::NOT_APPROVED.to_string(),
            }),
            _ => Ok(()),
        }
    }

    async fn resolve_version(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: Option<i32>,
    ) -> Result<i32, ExecutionError> {
        match version {
            Some(v) if v > 0 => Ok(v),
            Some(_) => Err(ExecutionError::NotFound(format!(
                "Workflow '{}' has no versions",
                workflow_id
            ))),
            None => {
                // The version that runs when none is named is the one chosen
                // through the engine, by its own record; the server
                // database's is the API's to write.
                if let Some(approvals) = crate::engine::approvals::installed()
                    && let Some(chosen) = approvals
                        .current(tenant_id, workflow_id)
                        .await
                        .map_err(ExecutionError::DatabaseError)?
                {
                    return Ok(chosen);
                }
                let resolved = self
                    .version_when_none_was_chosen(tenant_id, workflow_id)
                    .await
                    .map_err(|e| {
                        ExecutionError::DatabaseError(format!(
                            "Failed to get current version: {}",
                            e
                        ))
                    })?
                    .ok_or_else(|| {
                        ExecutionError::NotFound(format!("Workflow '{}' not found", workflow_id))
                    })?;

                if resolved == 0 {
                    return Err(ExecutionError::NotFound(format!(
                        "Workflow '{}' has no versions",
                        workflow_id
                    )));
                }

                Ok(resolved)
            }
        }
    }

    /// Drop the compile row of exactly `image_id` and queue a forced compile
    /// of the version, returning the [`ExecutionError::NotCompiled`] a launch
    /// reports while it waits. Another compile may have attached a newer
    /// immutable image to the same version meanwhile, so only this image's
    /// row goes.
    async fn recompile_image(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        image_id: &str,
    ) -> ExecutionError {
        let _ = sqlx::query(
            "DELETE FROM workflow_compilations \
             WHERE tenant_id = $1 AND workflow_id = $2 AND version = $3 \
               AND registered_image_id = $4",
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(version)
        .bind(image_id)
        .execute(&self.pool)
        .await;

        let compilation_queued =
            if let Some(valkey_config) = crate::valkey::ValkeyConfig::from_env() {
                crate::workers::compilation_worker::enqueue_compilation(
                    &valkey_config.connection_url(),
                    tenant_id,
                    workflow_id,
                    version,
                    true,
                )
                .await
                .unwrap_or(false)
            } else {
                false
            };

        ExecutionError::NotCompiled {
            workflow_id: workflow_id.to_string(),
            version,
            compilation_queued,
        }
    }

    /// Ensure the workflow is compiled (non-blocking: queues compilation if
    /// needed and returns `NotCompiled` for the caller to retry).
    ///
    /// Returns the ready artifact's ID, `executionTimeoutSeconds`, and label
    /// policy together so the launch cannot mix fields from different reads.
    async fn ensure_compiled(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: Option<i32>,
    ) -> Result<(i32, ReadyLaunch), ExecutionError> {
        let approvals = crate::engine::approvals::installed();
        let version = match version {
            None if approvals.is_some() => Some(
                self.resolve_version(tenant_id, workflow_id, None)
                    .await
                    .map_err(|_| {
                        ExecutionError::WorkflowNotFound(format!(
                            "No runnable version for workflow '{workflow_id}'"
                        ))
                    })?,
            ),
            named => named,
        };
        let (resolved, status) = self
            .workflow_repo
            .ensure_compilation_ready(tenant_id, workflow_id, version)
            .await
            .map_err(|e| {
                ExecutionError::DatabaseError(format!("Failed to check compilation: {}", e))
            })?;
        let version = resolved.or(version).ok_or_else(|| {
            ExecutionError::WorkflowNotFound(format!(
                "No runnable version for workflow '{workflow_id}'"
            ))
        })?;

        // Every launch passes here too for what makes a workflow runnable:
        // the definition is the one someone who may run it approved, and the
        // image is the one the engine compiled from it. What the server
        // database says of either is not taken on its word.
        let run_it = match approvals {
            None => true,
            Some(approvals) => {
                let image = match &status {
                    CompilationStatus::Ready {
                        registered_image_id,
                        ..
                    } => Some(registered_image_id.as_str()),
                    _ => None,
                };
                match approvals
                    .verdict(tenant_id, workflow_id, version, image)
                    .await
                    .map_err(ExecutionError::DatabaseError)?
                {
                    crate::engine::approvals::Verdict::Run => true,
                    crate::engine::approvals::Verdict::Compile => false,
                    crate::engine::approvals::Verdict::Refuse => {
                        tracing::warn!(
                            tenant_id = %tenant_id,
                            workflow_id = %workflow_id,
                            version,
                            "A version that was not approved to run was not run"
                        );
                        return Err(ExecutionError::WorkflowNotRunnable {
                            workflow_id: workflow_id.to_string(),
                            version,
                            error: crate::engine::approvals::NOT_APPROVED.to_string(),
                        });
                    }
                }
            }
        };

        if run_it
            && let CompilationStatus::Ready {
                registered_image_id,
                execution_timeout,
                label_policy,
                ..
            } = status
        {
            return Ok((
                version,
                ReadyLaunch {
                    image_id: registered_image_id,
                    execution_timeout,
                    label_policy,
                },
            ));
        }

        // A terminal failure will repeat for as long as the definition is
        // unchanged, so surface it as a permanent error instead of queueing a
        // compilation the caller would retry until it exhausted its budget.
        if let CompilationStatus::Failed {
            error,
            terminal: true,
            authoring,
        } = &status
        {
            return Err(if *authoring {
                ExecutionError::WorkflowNotRunnable {
                    workflow_id: workflow_id.to_string(),
                    version,
                    error: error.clone(),
                }
            } else {
                ExecutionError::CompilationFailed(format!(
                    "Workflow '{}' version {} failed to compile: {}",
                    workflow_id, version, error
                ))
            });
        }

        // Not compiled - queue compilation if not already pending
        let compilation_queued =
            if let Some(valkey_config) = crate::valkey::ValkeyConfig::from_env() {
                let redis_url = valkey_config.connection_url();

                let is_pending = crate::workers::compilation_worker::is_compilation_pending(
                    &redis_url,
                    tenant_id,
                    workflow_id,
                    version,
                )
                .await
                .unwrap_or(false);

                if is_pending {
                    info!(
                        tenant_id = %tenant_id,
                        workflow_id = %workflow_id,
                        version = version,
                        "Compilation already pending, returning NotCompiled for retry"
                    );
                    false
                } else {
                    info!(
                        tenant_id = %tenant_id,
                        workflow_id = %workflow_id,
                        version = version,
                        "Workflow not compiled, queueing compilation..."
                    );

                    match crate::workers::compilation_worker::enqueue_compilation(
                        &redis_url,
                        tenant_id,
                        workflow_id,
                        version,
                        false,
                    )
                    .await
                    {
                        Ok(queued) => {
                            info!(
                                tenant_id = %tenant_id,
                                workflow_id = %workflow_id,
                                version = version,
                                queued = queued,
                                "Compilation queued, returning NotCompiled for retry"
                            );
                            queued
                        }
                        Err(e) => {
                            tracing::warn!(
                                tenant_id = %tenant_id,
                                workflow_id = %workflow_id,
                                version = version,
                                error = %e,
                                "Failed to queue compilation"
                            );
                            false
                        }
                    }
                }
            } else {
                tracing::warn!(
                    tenant_id = %tenant_id,
                    workflow_id = %workflow_id,
                    version = version,
                    "Valkey not configured, cannot queue compilation"
                );
                false
            };

        Err(ExecutionError::NotCompiled {
            workflow_id: workflow_id.to_string(),
            version,
            compilation_queued,
        })
    }

    /// Block until compilation completes (used by the synchronous execution
    /// path), returning one ready-artifact launch snapshot.
    /// Delegates the actual wait to `compilation_worker::wait_for_compilation`.
    async fn wait_for_compilation_blocking(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<ReadyLaunch, ExecutionError> {
        let status = self
            .workflow_repo
            .ensure_compilation_ready(tenant_id, workflow_id, Some(version))
            .await
            .map(|(_, status)| status)
            .map_err(|e| {
                ExecutionError::DatabaseError(format!("Failed to check compilation: {}", e))
            })?;
        if let CompilationStatus::Ready {
            registered_image_id,
            execution_timeout,
            label_policy,
            ..
        } = status
        {
            return Ok(ReadyLaunch {
                image_id: registered_image_id,
                execution_timeout,
                label_policy,
            });
        }

        // Waiting cannot help a failure that will reproduce on the unchanged
        // definition - report it now rather than after the compile timeout.
        if let CompilationStatus::Failed {
            error,
            terminal: true,
            authoring,
        } = &status
        {
            return Err(if *authoring {
                ExecutionError::WorkflowNotRunnable {
                    workflow_id: workflow_id.to_string(),
                    version,
                    error: error.clone(),
                }
            } else {
                ExecutionError::CompilationFailed(format!(
                    "Workflow '{}' version {} failed to compile: {}",
                    workflow_id, version, error
                ))
            });
        }

        let valkey_config = match crate::valkey::ValkeyConfig::from_env() {
            Some(v) => v,
            None => {
                return Err(ExecutionError::NotFound(format!(
                    "Workflow '{}' version {} not compiled and Valkey is not configured for auto-compilation.",
                    workflow_id, version
                )));
            }
        };
        let redis_url = valkey_config.connection_url();

        let is_pending = crate::workers::compilation_worker::is_compilation_pending(
            &redis_url,
            tenant_id,
            workflow_id,
            version,
        )
        .await
        .unwrap_or(false);

        if is_pending {
            info!(
                tenant_id = %tenant_id,
                workflow_id = %workflow_id,
                version = version,
                "Compilation pending, waiting for it to complete..."
            );
        } else {
            info!(
                tenant_id = %tenant_id,
                workflow_id = %workflow_id,
                version = version,
                "Workflow not compiled, queueing compilation..."
            );
            match crate::workers::compilation_worker::enqueue_compilation(
                &redis_url,
                tenant_id,
                workflow_id,
                version,
                false,
            )
            .await
            {
                Ok(_) => {
                    info!(
                        tenant_id = %tenant_id,
                        workflow_id = %workflow_id,
                        version = version,
                        "Compilation queued, waiting for it to complete..."
                    );
                }
                Err(e) => {
                    return Err(ExecutionError::CompilationFailed(format!(
                        "Failed to queue compilation for workflow '{}' version {}: {}",
                        workflow_id, version, e
                    )));
                }
            }
        }

        // Delegate the actual blocking wait
        let timeout = Duration::from_secs(300);
        let completed = crate::workers::compilation_worker::wait_for_compilation(
            &redis_url,
            tenant_id,
            workflow_id,
            version,
            timeout,
        )
        .await
        .unwrap_or(false);

        if !completed {
            return Err(ExecutionError::CompilationTimeout(format!(
                "Compilation for workflow '{}' version {} timed out after 5 minutes.",
                workflow_id, version
            )));
        }

        let status_after = self
            .workflow_repo
            .ensure_compilation_ready(tenant_id, workflow_id, Some(version))
            .await
            .map(|(_, status)| status)
            .map_err(|e| {
                ExecutionError::DatabaseError(format!("Failed to check compilation: {}", e))
            })?;
        match status_after {
            CompilationStatus::Ready {
                registered_image_id,
                execution_timeout,
                label_policy,
                ..
            } => Ok(ReadyLaunch {
                image_id: registered_image_id,
                execution_timeout,
                label_policy,
            }),
            // The compilation we waited on recorded why it failed; report that
            // rather than the generic missing-binary message.
            CompilationStatus::Failed { error, .. } => {
                Err(ExecutionError::CompilationFailed(format!(
                    "Workflow '{}' version {} failed to compile: {}",
                    workflow_id, version, error
                )))
            }
            _ => Err(ExecutionError::CompilationFailed(format!(
                "Compilation for workflow '{}' version {} completed but binary not found.",
                workflow_id, version
            ))),
        }
    }
}

// The public/report contract uses inclusive end dates; the runtime query uses
// an exclusive upper bound. PostgreSQL timestamps have microsecond precision.
fn inclusive_execution_date_bound(
    value: chrono::DateTime<chrono::Utc>,
) -> Result<chrono::DateTime<chrono::Utc>, ExecutionError> {
    value
        .checked_add_signed(chrono::Duration::microseconds(1))
        .ok_or_else(|| {
            ExecutionError::ValidationError("Execution date boundary is out of range".into())
        })
}

fn map_outbox_error(error: ExecutionOutboxError) -> ExecutionError {
    match error {
        ExecutionOutboxError::AdmissionFull { limit } => {
            ExecutionError::Refused(crate::limit_error::Refusal::limit_exceeded(
                crate::limits::Limit::MaxConcurrentExecutions,
                limit,
            ))
        }
        ExecutionOutboxError::RunLabelConflict | ExecutionOutboxError::ParentRunLabelConflict => {
            ExecutionError::RunLabelConflict
        }
        ExecutionOutboxError::StartReplayConflict => {
            ExecutionError::ValidationError(error.to_string())
        }
        ExecutionOutboxError::ControlShareFull { share } => {
            ExecutionError::Refused(crate::limit_error::Refusal::limit_exceeded(
                crate::limits::Limit::MaxConcurrentExecutions,
                share,
            ))
        }
        ExecutionOutboxError::InvalidRunLabel(_)
        | ExecutionOutboxError::InvalidIdempotencyKey
        | ExecutionOutboxError::TenantMismatch => {
            ExecutionError::ValidationError(error.to_string())
        }
        ExecutionOutboxError::Serialization(_) | ExecutionOutboxError::Database(_) => {
            ExecutionError::DatabaseError(error.to_string())
        }
    }
}

fn admission_outcome(result: &Result<EnqueuedExecution, ExecutionError>) -> &'static str {
    match result {
        Ok(enqueued) if enqueued.duplicate => "duplicate",
        Ok(_) => "accepted",
        Err(ExecutionError::Refused(_)) => "rejected",
        Err(_) => "error",
    }
}

/// What the image of a run to retry keeps of its module. A run whose image
/// lacks a module record or does not record what a retry clears is refused
/// (`lisp_module_steps::RETRY_REFUSED`).
fn retried_module_of(
    image: Option<&crate::runtime_types::ImageSummary>,
) -> Result<crate::api::services::lisp_module_steps::ModuleRecord, ExecutionError> {
    match image.and_then(crate::api::services::lisp_module_steps::record_of_image) {
        Some(module) if module.sites.is_some() => Ok(module),
        _ => Err(ExecutionError::InvalidStep(
            crate::api::services::lisp_module_steps::RETRY_REFUSED.to_string(),
        )),
    }
}

/// Whether a run of `image` can be retried from a step.
#[cfg(test)]
fn retry_is_possible_for(
    image: Option<&crate::runtime_types::ImageSummary>,
) -> Result<(), ExecutionError> {
    retried_module_of(image).map(|_| ())
}

fn validate_retry_from_step(
    ordered_steps: &[crate::api::services::spaces::OrderedWorkflowStep],
    executed_step_numbers: &HashSet<i32>,
    failed_step_num: Option<i32>,
    from_step: i32,
) -> Result<(), ExecutionError> {
    if ordered_steps.is_empty() {
        return Err(ExecutionError::InvalidStep(
            "Workflow definition has no steps to retry".to_string(),
        ));
    }
    let max_allowed_step = failed_step_num.unwrap_or(ordered_steps.len() as i32);
    if from_step < 1 || from_step > max_allowed_step {
        return Err(ExecutionError::InvalidStep(format!(
            "fromStep {from_step} is out of valid range 1..={max_allowed_step}"
        )));
    }
    let Some(target) = ordered_steps.iter().find(|s| s.number == from_step) else {
        return Err(ExecutionError::InvalidStep(format!(
            "Step {from_step} does not exist in workflow definition"
        )));
    };
    if from_step != 1 && !executed_step_numbers.contains(&from_step) {
        return Err(ExecutionError::InvalidStep(format!(
            "fromStep {from_step} ('{}') was not reached in this run",
            target.step_id
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_child_launches_with_the_lower_of_its_own_limit_and_its_workflow_s() {
        use super::{ExecutionTimeoutSeconds, child_execution_timeout};
        let workflow = ExecutionTimeoutSeconds::new(3_600).unwrap();
        assert_eq!(child_execution_timeout(workflow, None).as_secs(), 3_600);
        assert_eq!(
            child_execution_timeout(workflow, Some(60_000)).as_secs(),
            60
        );
        assert_eq!(
            child_execution_timeout(workflow, Some(1_500)).as_secs(),
            2,
            "rounded up"
        );
        assert_eq!(child_execution_timeout(workflow, Some(1)).as_secs(), 1);
        assert_eq!(
            child_execution_timeout(workflow, Some(7_200_000)).as_secs(),
            3_600,
            "never above the workflow's own"
        );
    }

    #[test]
    fn qualified_image_name_preserves_historical_workflow_identity() {
        assert_eq!(
            workflow_info_from_image_name("workflow-a:7@artifact-fingerprint"),
            Some(("workflow-a".to_string(), 7))
        );
        assert_eq!(workflow_info_from_image_name("not-a-workflow"), None);
    }

    #[test]
    fn sync_path_uses_durable_admission_before_waiting_for_runtime() {
        // Synchronous HTTP execution used to call the in-process gate and
        // `start_instance` directly. That bypassed the transactional source
        // reservation used by every other intake path. Guard the production
        // slice so a future refactor cannot quietly reintroduce it.
        let source = include_str!("execution_engine.rs");
        let production = source
            .split("\n#[cfg(test)]")
            .next()
            .expect("source has a production section");

        let sync_start = production
            .find("pub async fn run_sync")
            .expect("sync launch path exists");
        let detached_start = production
            .find("async fn execute_detached_inner")
            .expect("detached launch path exists");
        let sync = &production[sync_start..detached_start];
        let queued = sync
            .find(".queue(QueueRequest")
            .expect("sync path uses the durable queue");
        let handoff_wait = sync
            .find("wait_for_queued_sync_start")
            .expect("sync path waits for its durable handoff");
        let waited = sync
            .find(".wait_for_completion(")
            .expect("sync path waits for completion");
        assert!(
            queued < handoff_wait && handoff_wait < waited,
            "sync path must enqueue durably, wait for the handoff, then wait for completion"
        );
        assert!(
            !sync.contains("self.check_concurrency_gate("),
            "sync path must not use the process-local admission gate"
        );
        assert!(
            !sync.contains(".start_instance("),
            "sync path must not bypass the durable trigger handoff"
        );
    }

    /// The gate must answer from memory, never from a query.
    ///
    /// The count reads a table the same workload is churning, so its cost
    /// tracks dead tuples rather than the size of the answer: measured at 15ms
    /// standalone, it reached 11s per call under load and took 94% of all
    /// database time. On the request path that makes admission slowest exactly
    /// when admissions are most frequent, so the caller takes the last count
    /// and a refresh happens behind it.
    #[tokio::test]
    async fn admission_slot_is_visible_the_moment_it_is_granted() {
        // The local gate is a check-then-act on an in-process count. The
        // increment used to happen after the guard released -- in the caller,
        // once the durable enqueue had returned -- so for the whole width of
        // that transaction a granted slot was invisible to the next caller.
        // Concurrent intake therefore read the same pre-burst count, all
        // passed, and the gate admitted well past its ceiling; the resulting
        // spike then denied legitimate work until a background refresh caught
        // up. Granting a slot must publish it, so assert exactly that.
        crate::config::init_for_test();

        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused/unused")
            .expect("lazy pool");
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let engine = ExecutionEngine::new(
            pool.clone(),
            Arc::new(WorkflowRepository::new(pool)),
            None,
            None,
            ProductEventSink::new(tx),
        );
        let tenant = format!("tenant-{}", uuid::Uuid::new_v4());

        // Fresh, so nothing is served from a stale entry or a refresh.
        engine
            .concurrency_counts
            .insert(tenant.clone(), (Instant::now(), 0));

        let cap = engine.effective_concurrency_cap(&tenant);
        for granted in 1..=3u64 {
            engine
                .try_admit_locally(&tenant)
                .await
                .expect("under the ceiling, admission should be granted");

            assert_eq!(
                engine.active_execution_count(&tenant, cap),
                granted,
                "a granted slot must be visible to the very next caller; \
                 incrementing after the guard releases lets a burst admit \
                 past the ceiling"
            );
        }

        // And handing a slot back is symmetric, so a refusal or a duplicate
        // does not strand budget until the next background refresh.
        engine.release_local_reservation(&tenant);
        assert_eq!(engine.active_execution_count(&tenant, cap), 2);
    }

    #[tokio::test]
    async fn the_gate_answers_from_memory_without_querying() {
        // No runtime client, so any attempt to refresh in-band would have to
        // fail or hang rather than silently succeed.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused/unused")
            .expect("lazy pool");
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let engine = ExecutionEngine::new(
            pool.clone(),
            Arc::new(WorkflowRepository::new(pool)),
            None,
            None,
            ProductEventSink::new(tx),
        );
        let tenant = format!("tenant-{}", uuid::Uuid::new_v4());

        // Deliberately stale, so the TTL cannot be what serves this.
        engine.concurrency_counts.insert(
            tenant.clone(),
            (
                Instant::now() - CONCURRENCY_COUNT_TTL - Duration::from_secs(1),
                7,
            ),
        );
        engine.reservations_for(&tenant).store(2, Ordering::SeqCst);

        assert_eq!(
            engine.active_execution_count(&tenant, 100),
            9,
            "expected the last count (7) plus the admissions since (2); a stale \
             entry must be answered from, not waited on"
        );

        // And with nothing cached at all it still answers rather than querying,
        // counting only what this process has admitted.
        let fresh = format!("tenant-{}", uuid::Uuid::new_v4());
        engine.reservations_for(&fresh).store(3, Ordering::SeqCst);
        assert_eq!(engine.active_execution_count(&fresh, 100), 3);
    }

    #[tokio::test]
    async fn fresh_idempotency_429_hits_zero_postgres_queries() {
        crate::config::init_for_test();
        // Lazy pool pointing at an unreachable host: any Postgres query
        // (such as find_by_idempotency) would return DatabaseError instead of
        // Refused (429).
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://127.0.0.1:1/unused")
            .expect("lazy pool");
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let engine = ExecutionEngine::new(
            pool.clone(),
            Arc::new(WorkflowRepository::new(pool)),
            None,
            None,
            ProductEventSink::new(tx),
        );
        let tenant = format!("tenant-{}", uuid::Uuid::new_v4());
        let cap = engine.effective_concurrency_cap(&tenant);
        engine
            .concurrency_counts
            .insert(tenant.clone(), (Instant::now(), cap));

        let event = TriggerEvent::http_event(
            Uuid::new_v4().to_string(),
            tenant.clone(),
            "wf-1".to_string(),
            None,
            serde_json::json!({"data": {}, "variables": {}}),
            "trig-1".to_string(),
            "run".to_string(),
            "POST".to_string(),
            vec![],
            false,
            None,
        );
        let err = engine
            .enqueue_trigger_event_with_freshness(
                &tenant,
                event,
                source_idempotency_key("http-event", &Uuid::new_v4().to_string()),
                true,
            )
            .await
            .expect_err(
                "fresh UUID webhook at cap must be refused with 429 without querying Postgres",
            );
        assert!(
            matches!(err, ExecutionError::Refused(ref r) if r.status() == StatusCode::TOO_MANY_REQUESTS),
            "expected 429 Refused without touching Postgres, got {err:?}"
        );
    }

    /// Admissions the gate has made but the cached count cannot see yet must
    /// keep counting, or a burst inside one TTL is admitted against a figure
    /// that predates all of it — with a cap of one and a cached zero, every
    /// request arriving in that window gets in.
    #[test]
    fn a_refresh_only_forgives_the_admissions_it_could_see() {
        use super::retained_reservations;

        // Nothing admitted during the query: the fresh count covers them all.
        assert_eq!(retained_reservations(3, 3), 0);
        assert_eq!(retained_reservations(0, 0), 0);

        // Two more arrived while the query was in flight. They are not in the
        // result, so they must survive it — forgiving them would let the same
        // burst be admitted twice, once per count.
        assert_eq!(retained_reservations(3, 5), 2);
        assert_eq!(retained_reservations(0, 4), 4);

        // A concurrent refresh may already have cleared the counter; never
        // underflow back into a huge number.
        assert_eq!(retained_reservations(5, 2), 0);
        assert_eq!(retained_reservations(u64::MAX, 1), 0);
    }

    /// The concurrency-count TTL must collapse a burst without letting the
    /// admission gate reason from an old runtime count for an age.
    #[test]
    fn concurrency_count_cache_has_a_sane_window() {
        use super::CONCURRENCY_COUNT_TTL;
        use std::time::Duration;

        // Long enough to collapse a burst.
        assert!(CONCURRENCY_COUNT_TTL >= Duration::from_millis(100));

        // Short enough to stay honest. The concurrency count is a backstop
        // against runaway intake, not a quota, but it still has to track
        // reality.
        assert!(CONCURRENCY_COUNT_TTL <= Duration::from_secs(2));
    }

    #[tokio::test]
    async fn stale_cache_at_cap_refreshes_inline_instead_of_false_429() {
        crate::config::init_for_test();

        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused/unused")
            .expect("lazy pool");
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let engine = ExecutionEngine::new(
            pool.clone(),
            Arc::new(WorkflowRepository::new(pool)),
            None,
            None,
            ProductEventSink::new(tx),
        );
        let tenant = format!("tenant-{}", uuid::Uuid::new_v4());
        let cap = engine.effective_concurrency_cap(&tenant);

        // 1. Fresh cache at cap refuses in memory without invoking refresh.
        let calls = Arc::new(AtomicU64::new(0));
        engine
            .concurrency_counts
            .insert(tenant.clone(), (Instant::now(), cap));
        let c = Arc::clone(&calls);
        assert!(
            engine
                .concurrent_execution_decision_with(&tenant, || {
                    c.fetch_add(1, Ordering::SeqCst);
                    async { true }
                })
                .await
                .is_err(),
            "fresh cache at cap should refuse without querying"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // 2. Stale cache at cap (after a burst drained to 0 active) refreshes
        //    inline and admits instead of returning a false 429.
        engine.concurrency_counts.insert(
            tenant.clone(),
            (
                Instant::now() - CONCURRENCY_COUNT_TTL - Duration::from_secs(1),
                cap,
            ),
        );
        engine.reservations_for(&tenant).store(4, Ordering::SeqCst);
        let c = Arc::clone(&calls);
        engine
            .concurrent_execution_decision_with(&tenant, || {
                c.fetch_add(1, Ordering::SeqCst);
                engine.refresh_concurrency_count_with(&tenant, || async { Ok(0) })
            })
            .await
            .expect("stale cache at cap must refresh inline when runtime is idle");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(engine.active_execution_count(&tenant, cap), 0);

        // 3. Stale cache at cap when runtime is genuinely still at cap stays
        //    denied and leaves the cache fresh for subsequent denials.
        engine.concurrency_counts.insert(
            tenant.clone(),
            (
                Instant::now() - CONCURRENCY_COUNT_TTL - Duration::from_secs(1),
                cap,
            ),
        );
        assert!(
            engine
                .concurrent_execution_decision_with(&tenant, || {
                    engine.refresh_concurrency_count_with(&tenant, || async move { Ok(cap) })
                })
                .await
                .is_err(),
            "stale cache at cap must still deny when runtime count is still at cap"
        );
        assert!(!engine.is_concurrency_count_stale(&tenant));
    }
    use super::*;
    use serde_json::json;

    // =========================================================================
    // ExecutionError Display tests
    // =========================================================================

    #[test]
    fn test_execution_error_display_workflow_not_found() {
        let error = ExecutionError::WorkflowNotFound("test-workflow".to_string());
        assert_eq!(format!("{}", error), "Workflow not found: test-workflow");
    }

    #[test]
    fn test_execution_error_display_not_compiled() {
        let error = ExecutionError::NotCompiled {
            workflow_id: "test-workflow".to_string(),
            version: 5,
            compilation_queued: true,
        };
        let display = format!("{}", error);
        assert!(display.contains("test-workflow"));
        assert!(display.contains("5"));
        assert!(display.contains("true"));
    }

    #[test]
    fn test_execution_error_display_compilation_failed() {
        let error = ExecutionError::CompilationFailed("syntax error".to_string());
        assert_eq!(format!("{}", error), "Compilation failed: syntax error");
    }

    #[test]
    fn test_execution_error_single_instance_active_is_a_conflict() {
        let error = ExecutionError::SingleInstanceActive;
        assert_eq!(
            format!("{error}"),
            "single-instance workflow already has active work"
        );
        assert_eq!(error.http_status(), StatusCode::CONFLICT);
    }

    #[test]
    fn test_execution_error_http_status_validation() {
        assert_eq!(
            ExecutionError::ValidationError("bad".to_string()).http_status(),
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn test_execution_error_http_status_not_compiled() {
        let err = ExecutionError::NotCompiled {
            workflow_id: "s".into(),
            version: 1,
            compilation_queued: false,
        };
        assert_eq!(err.http_status(), StatusCode::CONFLICT);
    }

    #[test]
    fn test_execution_error_http_status_compilation_timeout() {
        assert_eq!(
            ExecutionError::CompilationTimeout("slow".to_string()).http_status(),
            StatusCode::GATEWAY_TIMEOUT
        );
    }

    #[test]
    fn test_execution_error_http_status_not_connected() {
        assert_eq!(
            ExecutionError::NotConnected("no conn".to_string()).http_status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[test]
    fn detached_execution_preserves_started_and_deduplicated_instance_ids() {
        let started = DetachedExecution::Started("started-id".into());
        let deduplicated = DetachedExecution::Deduplicated("deduplicated-id".into());

        assert_eq!(started.instance_id(), "started-id");
        assert_eq!(deduplicated.instance_id(), "deduplicated-id");
        assert_ne!(started, deduplicated);
    }

    // =========================================================================
    // ExecutionResult tests
    // =========================================================================

    #[test]
    fn test_execution_result_success() {
        let result = ExecutionResult {
            success: true,
            output: Some(json!({"result": 42})),
            error: None,
            duration_seconds: 1.5,
            max_memory_mb: Some(128.0),
            cpu_usage_ms: Some(500.0),
        };

        assert!(result.success);
        assert!(result.error.is_none());
        assert_eq!(result.output.unwrap()["result"], 42);
    }

    #[test]
    fn test_execution_result_failure() {
        let result = ExecutionResult {
            success: false,
            output: None,
            error: Some("Something went wrong".to_string()),
            duration_seconds: 0.1,
            max_memory_mb: None,
            cpu_usage_ms: None,
        };

        assert!(!result.success);
        assert!(result.output.is_none());
        assert_eq!(result.error.unwrap(), "Something went wrong");
    }

    #[test]
    fn retry_error_codes_map_to_conflict_and_unprocessable() {
        let not_failed = ExecutionError::NotFailed("completed".into());
        assert_eq!(not_failed.http_status(), StatusCode::CONFLICT);
        assert_eq!(not_failed.code(), "not_failed");

        let invalid_step = ExecutionError::InvalidStep("out of range".into());
        assert_eq!(invalid_step.http_status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(invalid_step.code(), "invalid_step");
    }

    #[test]
    fn retry_rejects_not_run_conditional_branch_before_failed_join_step() {
        use crate::api::services::spaces::OrderedWorkflowStep;

        // 1: Conditional -> 2: Main (executed) -> 3: Alt (not_run) -> 4: Join (failed)
        let ordered: Vec<OrderedWorkflowStep> = [
            ("cond", 1, "Conditional"),
            ("main_branch", 2, "Agent"),
            ("alt_branch", 3, "Agent"),
            ("join", 4, "Agent"),
        ]
        .into_iter()
        .map(|(id, num, st)| OrderedWorkflowStep {
            step_id: id.to_string(),
            number: num,
            step_name: id.to_string(),
            step_type: st.to_string(),
            kind_label: st.to_string(),
            effect: None,
            connection_id: None,
            root_step_id: id.to_string(),
            loop_path: Vec::new(),
            named: true,
        })
        .collect();

        let executed: HashSet<i32> = [1, 2, 4].into_iter().collect();

        assert!(validate_retry_from_step(&ordered, &executed, Some(4), 1).is_ok());
        assert!(validate_retry_from_step(&ordered, &executed, Some(4), 2).is_ok());
        assert!(validate_retry_from_step(&ordered, &executed, Some(4), 4).is_ok());

        let err = validate_retry_from_step(&ordered, &executed, Some(4), 3).unwrap_err();
        assert!(
            matches!(err, ExecutionError::InvalidStep(_)),
            "expected InvalidStep for not_run branch step 3, got {err:?}"
        );
        assert_eq!(err.http_status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(err.code(), "invalid_step");

        // Even if no step summaries exist at all, step 1 stays valid while unreached >1 is rejected.
        let empty = HashSet::new();
        assert!(validate_retry_from_step(&ordered, &empty, None, 1).is_ok());
        assert!(matches!(
            validate_retry_from_step(&ordered, &empty, None, 3),
            Err(ExecutionError::InvalidStep(_))
        ));
    }

    /// A run compiled to a module reports its steps under the compiler's
    /// ids and in the scope of each pass (`sc_<step>_<index>`): the failed
    /// step is found over the module's steps, as it is over the mirror of
    /// the way in use. The run is the one `runtara-workflows`' end-to-end
    /// test of the component route makes.
    #[test]
    fn failed_step_of_a_run_compiled_to_a_module_is_found_among_the_module_s_steps() {
        use crate::api::services::lisp_module_steps::{ordered_module_steps, viewed_steps};
        use crate::runtime_types::{StepStatus, StepSummary};

        let ordered = ordered_module_steps(&viewed_steps());
        let number = |id: &str| ordered.iter().find(|s| s.step_id == id).unwrap().number;
        let now = chrono::Utc::now();
        let summary = |id: &str, scope: Option<&str>, status: StepStatus| StepSummary {
            step_id: id.to_string(),
            step_name: None,
            step_type: "Step".to_string(),
            scope_id: scope.map(str::to_string),
            parent_scope_id: None,
            status,
            started_at: now,
            completed_at: Some(now),
            duration_ms: Some(1),
            inputs: None,
            outputs: (status == StepStatus::Failed)
                .then(|| json!({"_error": true, "error": {"code": "BOOM"}})),
            error: None,
            launched_at_ms: None,
            settled_at_ms: None,
        };
        use StepStatus::{Completed, Failed};

        // The last step failed, at the root.
        let at_the_root = vec![
            summary("call-2", None, Completed),
            summary("rows", None, Completed),
            summary("call-4", None, Completed),
            summary("last", None, Failed),
        ];
        let (failed, executed) =
            ExecutionEngine::failed_step_from_summaries(&ordered, &at_the_root);
        assert_eq!(failed, Some(number("last")));
        assert_eq!(
            executed,
            ["call-2", "rows", "call-4", "last"].map(number).into()
        );
        // A step failed in the second pass of the mapping form, in the first
        // of its loop: the loop and the mapping form failed with it, and the
        // failed step is the innermost.
        let in_a_pass = vec![
            summary("call-1", None, Completed),
            summary("rows", None, Failed),
            summary("while-3", Some("rows~0"), Completed),
            summary("note", Some("rows~0.while-3~0"), Completed),
            summary("note", Some("rows~0.while-3~1"), Completed),
            summary("while-3", Some("rows~1"), Failed),
            summary("note", Some("rows~1.while-3~0"), Failed),
        ];
        let (failed, executed) = ExecutionEngine::failed_step_from_summaries(&ordered, &in_a_pass);
        assert_eq!(failed, Some(number("note")));
        assert_eq!(
            executed,
            ["call-1", "rows", "while-3", "note"].map(number).into()
        );

        // Under the ids of the way in use the same run names none of these.
        let (failed, executed) = ExecutionEngine::failed_step_from_summaries(
            &ordered,
            &[
                summary("log_3", None, Completed),
                summary("journal_9", None, Failed),
            ],
        );
        assert_eq!((failed, executed.len()), (None, 0));
    }

    /// A run compiled to a module whose image does not record what a retry
    /// clears is not retried from a step: it is refused before anything of it
    /// is changed, and says why. One whose image does is retried.
    #[test]
    fn a_retry_of_a_run_compiled_to_a_module_is_refused_and_says_why() {
        use crate::api::services::lisp_module_steps::{IMAGE_RECORD, viewed_steps};
        let image = |workflow: Value| crate::runtime_types::ImageSummary {
            image_id: "image".into(),
            tenant_id: "tenant".into(),
            name: "workflow:1".into(),
            description: None,
            created_at: chrono::Utc::now(),
            metadata: Some(json!({ "workflow": workflow })),
        };
        let the_way_in_use = |image: &dyn Fn(Value) -> crate::runtime_types::ImageSummary| {
            image(json!({"loweringMode": "x,lisp-lowering=module-v1"}))
        };
        let compiled_to_a_module = image(json!({ IMAGE_RECORD: {"steps": viewed_steps()} }));
        let refused = retry_is_possible_for(Some(&compiled_to_a_module)).unwrap_err();
        assert_eq!(refused.http_status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(refused.code(), "invalid_step");
        let said = refused.to_string();
        assert!(said.contains("do not record what a retry"), "{said}");
        assert!(said.contains("cannot be retried from a step"), "{said}");

        // An image that records the module's effect sites says what a retry
        // clears, and its run is retried by the module's steps.
        let recorded = image(json!({ IMAGE_RECORD: {"steps": viewed_steps(), "sites": []} }));
        let module = retried_module_of(Some(&recorded)).unwrap();
        assert_eq!(module.steps.len(), viewed_steps().len());
        assert!(retried_module_of(Some(&the_way_in_use(&image))).is_err());

        // An image without a module record (or a missing image) cannot be retried from a step.
        let the_way_in_use = the_way_in_use(&image);
        assert!(retry_is_possible_for(Some(&the_way_in_use)).is_err());
        assert!(retry_is_possible_for(None).is_err());
    }

    #[test]
    fn failed_step_from_summaries_resolves_lisp_split_and_while_scoped_child() {
        use crate::api::services::spaces::OrderedWorkflowStep;
        use crate::runtime_types::{StepStatus, StepSummary};

        let ordered = vec![
            OrderedWorkflowStep {
                step_id: "init_step".into(),
                number: 1,
                step_name: "Init".into(),
                step_type: "SetState".into(),
                kind_label: "State".into(),
                effect: None,
                connection_id: None,
                root_step_id: "init_step".into(),
                loop_path: vec![],
                named: true,
            },
            OrderedWorkflowStep {
                step_id: "my_while".into(),
                number: 2,
                step_name: "My While".into(),
                step_type: "While".into(),
                kind_label: "Loop".into(),
                effect: None,
                connection_id: None,
                root_step_id: "my_while".into(),
                loop_path: vec![],
                named: true,
            },
            OrderedWorkflowStep {
                step_id: "cond_1".into(),
                number: 3,
                step_name: "cond_1".into(),
                step_type: "Conditional".into(),
                kind_label: "Conditional".into(),
                effect: None,
                connection_id: None,
                root_step_id: "my_while".into(),
                loop_path: vec![("While".into(), "my_while".into())],
                named: false,
            },
            OrderedWorkflowStep {
                step_id: "inner_set".into(),
                number: 4,
                step_name: "Inner Set".into(),
                step_type: "SetState".into(),
                kind_label: "State".into(),
                effect: None,
                connection_id: None,
                root_step_id: "my_while".into(),
                loop_path: vec![("While".into(), "my_while".into())],
                named: true,
            },
        ];
        // The loop's body is an `if` (continue or end), a Conditional step before the set.
        assert_eq!(ordered.len(), 4);
        assert_eq!(ordered[0].step_id, "init_step");
        assert_eq!(ordered[1].step_id, "my_while");
        assert_eq!(ordered[2].step_id, "cond_1");
        assert_eq!(ordered[3].step_id, "inner_set");

        let now = chrono::Utc::now();
        let summaries = vec![
            StepSummary {
                step_id: "init_step".to_string(),
                step_name: None,
                step_type: "SetState".to_string(),
                scope_id: None,
                parent_scope_id: None,
                status: StepStatus::Completed,
                started_at: now,
                completed_at: Some(now),
                duration_ms: Some(1),
                inputs: None,
                outputs: None,
                error: None,
                launched_at_ms: None,
                settled_at_ms: None,
            },
            StepSummary {
                step_id: "my_while".to_string(),
                step_name: None,
                step_type: "While".to_string(),
                scope_id: None,
                parent_scope_id: None,
                status: StepStatus::Failed,
                started_at: now,
                completed_at: Some(now),
                duration_ms: Some(2),
                inputs: None,
                outputs: None,
                error: Some(json!("inner failed")),
                launched_at_ms: None,
                settled_at_ms: None,
            },
            StepSummary {
                step_id: "inner_set".to_string(),
                step_name: None,
                step_type: "SetState".to_string(),
                scope_id: Some("sc_my_while_0".to_string()),
                parent_scope_id: None,
                status: StepStatus::Failed,
                started_at: now,
                completed_at: Some(now),
                duration_ms: Some(3),
                inputs: None,
                outputs: None,
                error: Some(json!("boom")),
                launched_at_ms: None,
                settled_at_ms: None,
            },
        ];

        let (failed_num, executed) =
            ExecutionEngine::failed_step_from_summaries(&ordered, &summaries);
        assert_eq!(failed_num, Some(4));
        assert!(executed.contains(&4));
        assert!(validate_retry_from_step(&ordered, &executed, failed_num, 2).is_ok());
        assert!(validate_retry_from_step(&ordered, &executed, failed_num, 4).is_ok());
    }

    #[test]
    fn failed_step_from_summaries_does_not_blame_completed_step_and_maps_uncaught_fail() {
        use crate::api::services::spaces::OrderedWorkflowStep;
        use crate::runtime_types::{StepStatus, StepSummary};

        let ordered = vec![
            OrderedWorkflowStep {
                step_id: "log-1".into(),
                number: 1,
                step_name: "Step 1".into(),
                step_type: "Log".into(),
                kind_label: "Log".into(),
                effect: None,
                connection_id: None,
                root_step_id: "log-1".into(),
                loop_path: vec![],
                named: true,
            },
            OrderedWorkflowStep {
                step_id: "log-2".into(),
                number: 2,
                step_name: "Step 2".into(),
                step_type: "Log".into(),
                kind_label: "Log".into(),
                effect: None,
                connection_id: None,
                root_step_id: "log-2".into(),
                loop_path: vec![],
                named: true,
            },
        ];

        let now = chrono::Utc::now();
        let ok_step = |id: &str| StepSummary {
            step_id: id.to_string(),
            step_name: None,
            step_type: "Log".to_string(),
            scope_id: None,
            parent_scope_id: None,
            status: StepStatus::Completed,
            started_at: now,
            completed_at: Some(now),
            duration_ms: Some(1),
            inputs: None,
            outputs: Some(json!({"level": "info", "message": "done"})),
            error: None,
            launched_at_ms: None,
            settled_at_ms: None,
        };

        // Two green completed steps and no failed step -> failed_step is None (not Step 2!).
        let only_green = vec![ok_step("log-1"), ok_step("log-2")];
        let (failed_num, executed) =
            ExecutionEngine::failed_step_from_summaries(&ordered, &only_green);
        assert_eq!(failed_num, None);
        assert_eq!(executed, [1, 2].into_iter().collect());

        // Adding an uncaught Fail node reports Step 3 (matching assemble_run_steps_over).
        let with_fail = vec![
            ok_step("log-1"),
            ok_step("log-2"),
            StepSummary {
                step_id: "fail-1".to_string(),
                step_name: None,
                step_type: "Fail".to_string(),
                scope_id: None,
                parent_scope_id: None,
                status: StepStatus::Failed,
                started_at: now,
                completed_at: Some(now),
                duration_ms: Some(0),
                inputs: None,
                outputs: Some(json!({"_error": true, "error": {"code": "STOP"}})),
                error: None,
                launched_at_ms: None,
                settled_at_ms: None,
            },
        ];
        let (failed_num, executed) =
            ExecutionEngine::failed_step_from_summaries(&ordered, &with_fail);
        assert_eq!(failed_num, Some(3));
        assert_eq!(executed, [1, 2, 3].into_iter().collect());
    }

    #[test]
    fn trigger_last_run_debounce_stamps_first_then_throttles_per_trigger() {
        let stamped: DashMap<String, Instant> = DashMap::new();
        let t0 = Instant::now();
        let debounce = Duration::from_secs(5);

        // First launch for a trigger always stamps immediately.
        assert!(ExecutionEngine::should_stamp_trigger_last_run_at(
            &stamped, "trig-a", t0, debounce
        ));
        // Rapid repeats within the debounce window are suppressed.
        assert!(!ExecutionEngine::should_stamp_trigger_last_run_at(
            &stamped,
            "trig-a",
            t0 + Duration::from_millis(10),
            debounce
        ));
        assert!(!ExecutionEngine::should_stamp_trigger_last_run_at(
            &stamped,
            "trig-a",
            t0 + Duration::from_millis(4_999),
            debounce
        ));
        // Another trigger is debounced independently.
        assert!(ExecutionEngine::should_stamp_trigger_last_run_at(
            &stamped,
            "trig-b",
            t0 + Duration::from_millis(10),
            debounce
        ));
        // Once the debounce window elapses, trig-a stamps again and starts a new window.
        let t1 = t0 + Duration::from_secs(5);
        assert!(ExecutionEngine::should_stamp_trigger_last_run_at(
            &stamped, "trig-a", t1, debounce
        ));
        assert!(!ExecutionEngine::should_stamp_trigger_last_run_at(
            &stamped,
            "trig-a",
            t1 + Duration::from_secs(1),
            debounce
        ));
    }
}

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
use dashmap::{DashMap, DashSet};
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
use crate::api::services::compilation::{CompileAgentGateError, check_compile_agent_allowlist};
use crate::metrics::MetricsService;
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
#[allow(dead_code)] // A few variants are reserved for handler migrations.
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
    /// Per-tenant entitlement gate denied the request
    /// (`maxConcurrentExecutions` or similar). Carries the full
    /// `EntitlementDenial` so the handler can render the standard
    /// `ENTITLEMENT_LIMIT_EXCEEDED` body via `denial.json_body()`.
    EntitlementDenied(crate::entitlement_error::EntitlementDenial),
    /// Instance is not in `failed` state (for `retry`).
    NotFailed(String),
    /// Requested step number is out of range (for `retry`).
    InvalidStep(String),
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
            ExecutionError::EntitlementDenied(denial) => write!(f, "{}", denial.message()),
            ExecutionError::NotFailed(status) => {
                write!(f, "Instance is not failed (current status: {status})")
            }
            ExecutionError::InvalidStep(msg) => write!(f, "{msg}"),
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
            ExecutionError::EntitlementDenied(
                crate::entitlement_error::EntitlementDenial::TenantStatusUnavailable,
            ) => StatusCode::SERVICE_UNAVAILABLE,
            ExecutionError::EntitlementDenied(_) => StatusCode::FORBIDDEN,
            ExecutionError::NotFailed(_) => StatusCode::CONFLICT,
            ExecutionError::InvalidStep(_) => StatusCode::UNPROCESSABLE_ENTITY,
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
            ExecutionError::EntitlementDenied(denial) => denial.code(),
            ExecutionError::NotFailed(_) => "not_failed",
            ExecutionError::InvalidStep(_) => "invalid_step",
        }
    }
}

/// Trigger source classification used to dispatch to the matching
/// `TriggerEvent::*` factory.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[allow(dead_code)] // Future trigger sources carried for parity with existing factories.
pub enum TriggerSource {
    HttpApi,
    Session,
    Chat,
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

/// Inject `_workflow_id` into the inputs' variables to ensure cache key isolation.
///
/// This prevents cache key collisions when different workflows have EmbedWorkflow steps
/// with the same step_id calling the same child workflow. The workflow_id becomes part
/// of the cache key prefix, ensuring each workflow's child executions are isolated.
fn inject_workflow_id(inputs: Value, workflow_id: &str) -> Value {
    let mut inputs = inputs;
    if let Some(obj) = inputs.as_object_mut() {
        // Get or create variables object
        let variables = obj
            .entry("variables")
            .or_insert_with(|| serde_json::json!({}));

        if let Some(vars_obj) = variables.as_object_mut() {
            vars_obj.insert(
                "_workflow_id".to_string(),
                serde_json::Value::String(workflow_id.to_string()),
            );
        }
    }
    inputs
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
    /// Registered images whose recorded agents passed the allowlist in this
    /// process; see [`Self::require_allowed_image_agents`].
    allowlisted_images: DashSet<String>,
    /// Live SSE event bus (installed once at composition root).
    live_bus: std::sync::Arc<std::sync::OnceLock<Arc<crate::valkey::live_bus::LiveEventBus>>>,
    /// Weak handle to `Engine` for projecting workflow/rollup refreshes without reference cycles.
    live_engine: std::sync::Arc<std::sync::OnceLock<std::sync::Weak<dyn crate::engine::Engine>>>,
}

/// Images [`ExecutionEngine::allowlisted_images`] remembers before it starts
/// over. Each recompile registers a new image, so the set would otherwise grow
/// for as long as the process runs.
const ALLOWLISTED_IMAGES_CAPACITY: usize = 4096;

/// The agent the compiler adds to an image for every AiAgent step.
const AI_TOOLS_AGENT_ID: &str = "ai-tools";

/// Refuse an image that records an agent the tenant may not use.
///
/// Each agent goes through the rule the MCP step tools apply
/// ([`crate::middleware::entitlement::tenant_agent_decision`]): the allowlist
/// must enable it, unless it is a workflow-agent the tenant publishes now and
/// no built-in has its id. An agent that is neither, such as a built-in
/// uninstalled since the image was built, is refused rather than assumed to
/// be a workflow-agent. `ai-tools` is skipped, because the compiler adds it
/// for every AiAgent step and the allowlist does not gate AiAgent steps on
/// save or compile. `published_agent_ids` is read at most once, and only
/// for an agent the allowlist refuses.
fn image_agents_decision(
    snapshot: &crate::entitlements::EntitlementSnapshot,
    agents: &[String],
    published_agent_ids: impl Fn() -> std::collections::HashSet<String>,
) -> Result<(), crate::entitlement_error::EntitlementDenial> {
    let published = std::cell::OnceCell::new();
    agents
        .iter()
        .filter(|agent| agent.as_str() != AI_TOOLS_AGENT_ID)
        .try_for_each(|agent| {
            crate::middleware::entitlement::tenant_agent_decision(snapshot, agent, || {
                published.get_or_init(&published_agent_ids).clone()
            })
        })
}

/// How long an in-flight execution count stays usable for the concurrency gate.
///
/// Short enough that the cap still tracks reality, long enough that a
/// sustained intake burst collapses two counts per execution into two counts
/// per tick.
const CONCURRENCY_COUNT_TTL: Duration = Duration::from_millis(500);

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
            allowlisted_images: DashSet::new(),
            live_bus: Arc::new(std::sync::OnceLock::new()),
            live_engine: Arc::new(std::sync::OnceLock::new()),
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
    async fn try_admit_locally(
        &self,
        tenant_id: &str,
    ) -> Result<u64, crate::entitlement_error::EntitlementDenial> {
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
        let snapshot = crate::config::entitlements_for(tenant_id);
        crate::middleware::entitlement::effective_limit(
            crate::config::raw_max_concurrent_executions(),
            snapshot.limits.max_concurrent_executions,
        ) as u64
    }

    async fn concurrent_execution_decision(
        &self,
        tenant_id: &str,
    ) -> Result<(), crate::entitlement_error::EntitlementDenial> {
        let snapshot = crate::config::entitlements_for(tenant_id);
        let cap = self.effective_concurrency_cap(tenant_id);
        let active = self.active_execution_count(tenant_id, cap);
        crate::middleware::entitlement::concurrent_executions_decision(
            &snapshot,
            active,
            crate::config::raw_max_concurrent_executions(),
        )
        .inspect_err(|denial| denial.audit_log(tenant_id))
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
        let telemetry = crate::observability::metrics().map(|metrics| (metrics, Instant::now()));
        let result = self
            .enqueue_trigger_event_inner(tenant_id, event, idempotency_key)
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
        event: TriggerEvent,
        idempotency_key: String,
    ) -> Result<EnqueuedExecution, ExecutionError> {
        runtara_dsl::run_label::normalize_run_label(event.run_label.as_deref())
            .map_err(ExecutionError::ValidationError)?;
        if let Some(existing) = self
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
                return Err(ExecutionError::EntitlementDenied(denial));
            }
        };

        match self
            .outbox
            .enqueue(tenant_id, &event, &idempotency_key, cap)
            .await
        {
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
                    crate::api::services::live_events::publish_queued_run_started(
                        &self.pool,
                        engine_arc.as_deref(),
                        &bus,
                        tenant_id,
                        &enqueued.instance_id,
                        &event.workflow_id,
                        started_by,
                        event.run_label.clone(),
                    )
                    .await;
                }
                Ok(enqueued)
            }
            Err(ExecutionOutboxError::AdmissionFull { limit }) => {
                self.release_local_reservation(tenant_id);
                let denial = crate::entitlement_error::EntitlementDenial::LimitExceeded {
                    limit: "maxConcurrentExecutions",
                    maximum: limit,
                };
                denial.audit_log(tenant_id);
                Err(ExecutionError::EntitlementDenied(denial))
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

        // 1.6 The launch refuses a workflow that calls an agent the tenant may
        // not use; refuse it here too, so the caller hears it now. An image
        // being rebuilt is admitted like a version not compiled yet.
        match self
            .require_allowed_agents(req.tenant_id, req.workflow_id, version, &compilation)
            .await
        {
            Ok(()) | Err(ExecutionError::NotCompiled { .. }) => {}
            Err(error) => return Err(error),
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

        // 4. Carry the workflow's tracking mode into the queued event. The
        // launch path rereads it from the ready artifact, because a queued
        // request is not itself evidence that a run ever started.
        let track_events = workflow.track_events;

        // 5. Generate instance ID. It is also the durable idempotency identity
        // for retries that originate from this queue request.
        let instance_id = req.instance_id.unwrap_or_else(Uuid::new_v4);

        // 6. Build TriggerEvent appropriate to the source.
        //
        // Sessions, chat, webhooks, and cron-originated requests that go
        // through the engine share the `http_api` factory. Replay keeps its
        // own source metadata so runtime history can distinguish it.
        let source_name = match &req.trigger_source {
            TriggerSource::HttpApi => "http-api",
            TriggerSource::Session => "session",
            TriggerSource::Chat => "chat",
            TriggerSource::Webhook => "webhook",
            TriggerSource::Cron => "cron",
            TriggerSource::Replay { .. } => "replay",
        };
        let mut event = match req.trigger_source {
            TriggerSource::HttpApi
            | TriggerSource::Session
            | TriggerSource::Chat
            | TriggerSource::Webhook
            | TriggerSource::Cron => TriggerEvent::http_api(
                instance_id.to_string(),
                req.tenant_id.to_string(),
                req.workflow_id.to_string(),
                Some(version),
                validated_inputs,
                track_events,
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
                track_events,
                original_instance_id,
                req.debug,
            ),
        };

        event.run_label = run_label;
        event.started_by_user = crate::engine::approvals::asker();

        // 7. Atomically reserve admission + record the source request + write
        // its relay outbox row. A Valkey outage now leaves a durable pending
        // request instead of losing an already-accepted execution.
        let idempotency_key = req
            .idempotency_key
            .unwrap_or_else(|| source_idempotency_key(source_name, &instance_id.to_string()));
        let enqueued = self
            .enqueue_trigger_event(req.tenant_id, event, idempotency_key)
            .await
            .inspect_err(|error| {
                if let ExecutionError::EntitlementDenied(denial) = &error {
                    crate::product_events::emit_quota_exceeded(
                        &self.events,
                        ProductEvent::for_tenant(EventType::QuotaExceeded, req.tenant_id)
                            .no_user_actor("execution_engine", ActorType::System)
                            .resource(req.workflow_id, "workflow")
                            .source(EventSource::Worker),
                        denial,
                    );
                }
            })?;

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

        // 1. Resolve + 2. validate + cache workflow for track_events / schema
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
        let metrics_service = MetricsService::new(self.workflow_repo.pool().clone());

        match execution_result {
            Ok(result) => {
                let execution_duration_secs = result
                    .duration_ms
                    .map(|ms| ms as f64 / 1000.0)
                    .unwrap_or(0.0);
                let max_memory_mb = result
                    .memory_peak_bytes
                    .map(|bytes| bytes as f64 / (1024.0 * 1024.0));

                let _ = metrics_service
                    .record_execution_completion(
                        req.tenant_id,
                        req.workflow_id,
                        version,
                        result.success,
                        execution_duration_secs,
                        max_memory_mb,
                    )
                    .await;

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

                let _ = metrics_service
                    .record_execution_completion(
                        req.tenant_id,
                        req.workflow_id,
                        version,
                        false,
                        total_duration,
                        None,
                    )
                    .await;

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
        // definition anyway, so the image, timeout, and tracking mode ride
        // along as one verified artifact snapshot.
        let (version, ready) = self
            .ensure_compiled(&event.tenant_id, &event.workflow_id, event.version)
            .await?;
        let execution_timeout = runtime_client
            .resolve_execution_timeout(ready.execution_timeout)
            .map_err(|error| ExecutionError::ValidationError(error.to_string()))?;
        let image_id = ready.image_id;
        let label_policy = ready.label_policy;

        // Inputs are already in canonical format {"data": {...}, "variables": {...}}
        // from the API layer - inject _workflow_id for cache key isolation
        let workflow_input = inject_workflow_id(event.inputs.clone(), &event.workflow_id);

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
                crate::api::services::live_events::publish_run_lifecycle(
                    &self.pool,
                    self.runtime_client.as_deref(),
                    engine_arc.as_deref(),
                    &bus,
                    &event.tenant_id,
                    &start.instance_id,
                    false,
                )
                .await;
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

    /// Check if a trigger has `single_instance` mode enabled.
    ///
    /// Returns `Some(true)` if enabled, `Some(false)` if disabled, or `None`
    /// if the trigger doesn't exist.
    pub async fn get_trigger_single_instance(
        &self,
        trigger_id: &str,
    ) -> Result<Option<bool>, ExecutionError> {
        // Stamping `last_run` here rather than at webhook intake keeps it one
        // statement instead of two, and makes it mean what it says: the row is
        // touched when the run is actually being started, not when the event
        // was queued.
        let result = sqlx::query!(
            r#"
            UPDATE invocation_trigger
            SET last_run = NOW()
            WHERE id = $1
            RETURNING single_instance
            "#,
            trigger_id
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| ExecutionError::DatabaseError(format!("Failed to get trigger: {}", e)))?;

        Ok(result.map(|r| r.single_instance))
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
            if matches!(
                instance.status,
                crate::types::ExecutionStatus::Failed | crate::types::ExecutionStatus::Timeout
            ) && instance.failed_step.is_none()
            {
                instance.failed_step = self
                    .resolve_failed_step_number(
                        client,
                        tenant_id,
                        &instance.id,
                        &instance.workflow_id,
                        instance.used_version,
                    )
                    .await;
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

    async fn resolve_definition_and_ordered_steps(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> (
        Option<Value>,
        Vec<crate::api::services::spaces::OrderedWorkflowStep>,
    ) {
        let mut ver = version;
        if ver <= 0
            && let Ok(Some(latest)) = self
                .workflow_repo
                .get_latest_version(tenant_id, workflow_id)
                .await
        {
            ver = latest;
        }
        if ver <= 0 {
            return (None, Vec::new());
        }
        match self
            .workflow_repo
            .get_definition_with_lisp(tenant_id, workflow_id, ver)
            .await
        {
            Ok(Some((def, lisp))) => {
                let is_lisp = lisp
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .is_some_and(|s| runtara_dsl::lisp_steps::parse_workflow(s).is_ok());
                let steps = crate::api::services::spaces::ordered_workflow_steps(
                    Some(&def),
                    lisp.as_deref(),
                );
                let graph_def = if is_lisp { None } else { Some(def) };
                (graph_def, steps)
            }
            _ => (None, Vec::new()),
        }
    }

    async fn resolve_ordered_steps(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Vec<crate::api::services::spaces::OrderedWorkflowStep> {
        self.resolve_definition_and_ordered_steps(tenant_id, workflow_id, version)
            .await
            .1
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
        let mut last_executed_num = None;
        for summary in summaries {
            if let Some(num) =
                Self::summary_step_number(ordered, &subgraph_counts, summary, ancestry)
            {
                executed_numbers.insert(num);
                last_executed_num = Some(last_executed_num.map_or(num, |m: i32| m.max(num)));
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
            }
        }
        let failed = explicit_failed_num
            .or(running_num)
            .or(envelope_failed_num)
            .or(last_executed_num);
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
        &self,
        client: &RuntimeClient,
        tenant_id: &str,
        instance_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Option<i32> {
        // A run compiled to a module names its steps as the module does.
        let ordered = match Self::lisp_module_steps_of_run(client, tenant_id, instance_id).await {
            Some(steps) => crate::api::services::lisp_module_steps::ordered_module_steps(&steps),
            None => {
                self.resolve_ordered_steps(tenant_id, workflow_id, version)
                    .await
            }
        };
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
        let outcome = stop_for(
            client,
            tenant_id,
            instance_id,
            crate::runtime_client::DEFAULT_STOP_GRACE_SECONDS,
            "Stopped by runtara-server",
        )
        .await?;
        if matches!(outcome, StopOutcome::Stopped { .. })
            && let Some((engine_arc, bus)) = self.live_handles()
        {
            crate::api::services::live_events::publish_run_lifecycle(
                &self.pool,
                Some(client),
                engine_arc.as_deref(),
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
            crate::api::services::live_events::publish_run_lifecycle(
                &self.pool,
                Some(client),
                engine_arc.as_deref(),
                &bus,
                tenant_id,
                instance_id,
                false,
            )
            .await;
        }
        Ok(outcome)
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
            crate::api::services::live_events::publish_run_lifecycle(
                &self.pool,
                Some(client),
                engine_arc.as_deref(),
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

        let (parsed_wf_id, parsed_ver) =
            workflow_info_from_image_name(&info.image_name).unwrap_or_else(|| (String::new(), 0));
        let workflow_id = if parsed_wf_id.is_empty() {
            self.workflow_id_for_instance_image(tenant_id, &info.image_name, &info.image_id)
                .await?
        } else {
            parsed_wf_id
        };

        // A run compiled to a module names its steps as the module does.
        let (graph_def, ordered_steps) = match &module {
            Some(module) => (
                None,
                crate::api::services::lisp_module_steps::ordered_module_steps(&module.steps),
            ),
            None => {
                self.resolve_definition_and_ordered_steps(tenant_id, &workflow_id, parsed_ver)
                    .await
            }
        };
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
        let module_retry = match &module {
            Some(module) => Some(module.retry(from_step, instance_id).ok_or_else(|| {
                ExecutionError::InvalidStep(format!(
                    "Step {from_step} does not exist in the workflow's module"
                ))
            })?),
            None => None,
        };
        let (target_steps, target_step_ids) = crate::api::services::spaces::reachable_retry_steps(
            graph_def.as_ref(),
            &ordered_steps,
            module_retry
                .as_ref()
                .map_or(from_step, |retry| retry.first_step),
        );
        let record_targets = module_retry
            .map(|retry| retry.record_targets)
            .unwrap_or_default();
        let target_step_scopes = crate::api::services::spaces::retry_step_targets(&target_steps);

        // A module's state writes are found from the records cleared, by the
        // store: none is named here.
        let needs_loop_events = module.is_none()
            && target_steps
                .iter()
                .any(|s| s.step_type == "SetState" && !s.loop_path.is_empty());
        let ancestry = if needs_loop_events && ancestry.is_none() {
            Some(Self::fetch_scope_ancestry(client, instance_id).await)
        } else {
            ancestry
        };
        let loop_events = if needs_loop_events {
            const PAGE_SIZE: u32 = 1000;
            let mut all_events = Vec::new();
            let mut offset = 0u32;
            loop {
                let ev_opts = crate::runtime_types::ListEventsOptions {
                    subtype: Some("step_debug_start".to_string()),
                    limit: Some(PAGE_SIZE),
                    offset: Some(offset),
                    sort_order: Some(crate::runtime_types::EventSortOrder::Asc),
                    ..Default::default()
                };
                let Ok(page) = client.list_events(instance_id, Some(ev_opts)).await else {
                    break;
                };
                let count = page.events.len();
                let total = page.total_count as usize;
                all_events.extend(page.events);
                if count == 0 || count < PAGE_SIZE as usize || all_events.len() >= total {
                    break;
                }
                offset = offset.saturating_add(PAGE_SIZE);
            }
            all_events
        } else {
            Vec::new()
        };

        let mut state_ops_set: HashSet<String> = HashSet::new();
        for s in target_steps.iter().filter(|_| module.is_none()) {
            if s.step_type == "SetState" {
                if s.loop_path.is_empty() {
                    for op in crate::api::services::spaces::set_state_operation_ids(
                        &workflow_id,
                        &s.step_id,
                        &s.graph_scope,
                    ) {
                        state_ops_set.insert(op);
                    }
                } else {
                    for ev in &loop_events {
                        let Some(json) = ev.payload.as_ref() else {
                            continue;
                        };
                        if json.get("step_id").and_then(Value::as_str) != Some(s.step_id.as_str()) {
                            continue;
                        }
                        let scope_matches = json
                            .get("scope_id")
                            .and_then(Value::as_str)
                            .is_some_and(|sid| {
                                runtara_core::persistence::checkpoint_scope::scope_id_matches_loop_path(
                                    sid,
                                    &s.loop_path,
                                    ancestry.as_ref().map(|a| &a.parents),
                                    ancestry.as_ref().map(|a| &a.steps),
                                ) || !runtara_core::persistence::checkpoint_scope::is_structured_scope_id(sid)
                            });
                        if !scope_matches {
                            continue;
                        }
                        if let Some(arr) = json.get("loop_indices").and_then(Value::as_array) {
                            let indices: Option<Vec<u32>> = arr
                                .iter()
                                .map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()))
                                .collect();
                            if let Some(indices) = indices
                                && let Some(op) =
                                    crate::api::services::spaces::set_state_operation_id_for_loop(
                                        &workflow_id,
                                        &s.step_id,
                                        &s.loop_path,
                                        &s.graph_scope,
                                        &indices,
                                    )
                            {
                                state_ops_set.insert(op);
                            }
                        }
                    }
                }
            }
        }
        let state_operation_ids: Vec<String> = state_ops_set.into_iter().collect();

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
            crate::api::services::live_events::publish_run_lifecycle(
                &self.pool,
                Some(client),
                engine_arc.as_deref(),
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

    /// Refuse a run whose workflow calls an agent the tenant's allowlist
    /// leaves out.
    ///
    /// Save and compile check the allowlist, but it can change after a version
    /// was compiled, and a compiled image runs whatever it was built with. So
    /// every launch, and the admissions in front of it, check again before
    /// the ready image runs or a compile of the version is queued:
    ///
    /// - A ready image is judged by the agents it recorded when it was
    ///   registered, since it keeps the children it was built with, whatever
    ///   the stored ones say now; see [`Self::require_allowed_image_agents`].
    /// - A version not compiled yet is checked as stored, with
    ///   [`check_compile_agent_allowlist`], since that is what its compile
    ///   builds. Only a denial the check finds refuses it: the compile reports
    ///   a closure it cannot load or parse, as before, and the image it builds
    ///   is checked before it runs.
    /// - A version whose compile failed for good passes: it cannot run, and
    ///   the caller reports why.
    async fn require_allowed_agents(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        compilation: &CompilationStatus,
    ) -> Result<(), ExecutionError> {
        match compilation {
            CompilationStatus::Ready {
                registered_image_id,
                ..
            } => {
                self.require_allowed_image_agents(
                    tenant_id,
                    workflow_id,
                    version,
                    registered_image_id,
                )
                .await
            }
            CompilationStatus::Failed { terminal: true, .. } => Ok(()),
            _ => match check_compile_agent_allowlist(&self.pool, tenant_id, workflow_id, version)
                .await
            {
                Err(CompileAgentGateError::Denied(denial)) => {
                    denial.audit_log(tenant_id);
                    Err(ExecutionError::EntitlementDenied(denial))
                }
                Ok(_)
                | Err(CompileAgentGateError::Unchecked(_) | CompileAgentGateError::Invalid(_)) => {
                    Ok(())
                }
            },
        }
    }

    /// Refuse a ready image that records an agent the tenant may not use, and
    /// remember one that does not; see [`image_agents_decision`].
    ///
    /// The allowlist is fixed for the life of the process and a registered
    /// image never changes, so an image that passed is remembered by its id
    /// and later runs of it skip the check. An image registered without the
    /// record is rebuilt, and the run waits for the compile like any version
    /// not compiled yet ([`ExecutionError::NotCompiled`]).
    async fn require_allowed_image_agents(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        image_id: &str,
    ) -> Result<(), ExecutionError> {
        if self.allowlisted_images.contains(image_id) {
            return Ok(());
        }
        // Admission can run without a runtime; a launch cannot, and checks
        // the image then.
        let Some(runtime_client) = self.runtime_client.as_ref() else {
            return Ok(());
        };
        let image = runtime_client
            .get_image(image_id, tenant_id)
            .await
            .map_err(|e| {
                ExecutionError::RuntimeError(format!(
                    "Failed to read image '{image_id}' to check its agents: {e}"
                ))
            })?;
        let Some(agents) = image
            .as_ref()
            .and_then(crate::api::services::compilation::image_agent_ids)
        else {
            // Without Valkey nothing could rebuild it, so its compile row
            // stays: dropping it would leave nothing to run at all. A forced
            // compile re-registers the image with the record.
            if crate::valkey::ValkeyConfig::from_env().is_none() {
                warn!(
                    tenant_id,
                    workflow_id,
                    version,
                    image_id,
                    "Image records no agents to check against the allowlist, and no compile can be queued to rebuild it; compile the workflow with forceRecompile"
                );
                return Err(ExecutionError::NotCompiled {
                    workflow_id: workflow_id.to_string(),
                    version,
                    compilation_queued: false,
                });
            }
            warn!(
                tenant_id,
                workflow_id,
                version,
                image_id,
                "Image records no agents to check against the allowlist; rebuilding it"
            );
            return Err(self
                .recompile_image(tenant_id, workflow_id, version, image_id)
                .await);
        };
        image_agents_decision(&crate::config::entitlements_for(tenant_id), &agents, || {
            crate::workflow_agents::published_agent_ids(tenant_id)
        })
        .map_err(|denial| {
            denial.audit_log(tenant_id);
            ExecutionError::EntitlementDenied(denial)
        })?;
        self.remember_allowlisted_image(image_id);
        Ok(())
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

    /// Remember an image that passed [`Self::require_allowed_agents`],
    /// starting over once [`ALLOWLISTED_IMAGES_CAPACITY`] are remembered.
    fn remember_allowlisted_image(&self, image_id: &str) {
        if self.allowlisted_images.len() >= ALLOWLISTED_IMAGES_CAPACITY {
            self.allowlisted_images.clear();
        }
        self.allowlisted_images.insert(image_id.to_string());
    }

    /// Ensure the workflow is compiled (non-blocking: queues compilation if
    /// needed and returns `NotCompiled` for the caller to retry).
    ///
    /// Returns the ready artifact's ID, `executionTimeoutSeconds`, and tracking
    /// mode together so the launch cannot mix fields from different reads.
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

        // Every launch passes here, so this is the check that holds for runs
        // no admission saw (cron, events, requests queued before a restart).
        self.require_allowed_agents(tenant_id, workflow_id, version, &status)
            .await?;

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
        // Before the compile this may queue, as on launch. An image being
        // rebuilt is waited for like a version not compiled yet.
        let rebuilding = match self
            .require_allowed_agents(tenant_id, workflow_id, version, &status)
            .await
        {
            Ok(()) => false,
            Err(ExecutionError::NotCompiled { .. }) => true,
            Err(error) => return Err(error),
        };
        if !rebuilding
            && let CompilationStatus::Ready {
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
        ExecutionOutboxError::AdmissionFull { limit } => ExecutionError::EntitlementDenied(
            crate::entitlement_error::EntitlementDenial::LimitExceeded {
                limit: "maxConcurrentExecutions",
                maximum: limit,
            },
        ),
        ExecutionOutboxError::RunLabelConflict | ExecutionOutboxError::ParentRunLabelConflict => {
            ExecutionError::RunLabelConflict
        }
        ExecutionOutboxError::StartReplayConflict => {
            ExecutionError::ValidationError(error.to_string())
        }
        ExecutionOutboxError::ControlShareFull { share } => ExecutionError::EntitlementDenied(
            crate::entitlement_error::EntitlementDenial::LimitExceeded {
                limit: "maxConcurrentExecutions",
                maximum: share,
            },
        ),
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
        Err(ExecutionError::EntitlementDenied(_)) => "rejected",
        Err(_) => "error",
    }
}

/// What the image of a run to retry keeps of its module: `None` for a run
/// compiled the way in use, which is retried by the keys of that way. A run
/// compiled to a module whose image does not record what a retry clears is
/// refused (`lisp_module_steps::RETRY_REFUSED`).
fn retried_module_of(
    image: Option<&crate::runtime_types::ImageSummary>,
) -> Result<Option<crate::api::services::lisp_module_steps::ModuleRecord>, ExecutionError> {
    match image.and_then(crate::api::services::lisp_module_steps::record_of_image) {
        Some(module) if module.sites.is_none() => Err(ExecutionError::InvalidStep(
            crate::api::services::lisp_module_steps::RETRY_REFUSED.to_string(),
        )),
        module => Ok(module),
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

    /// An engine whose database refuses connections, so any allowlist check
    /// that reaches it fails.
    fn engine_without_database() -> ExecutionEngine {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(500))
            .connect_lazy("postgres://127.0.0.1:1/unused")
            .expect("lazy pool");
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        ExecutionEngine::new(
            pool.clone(),
            Arc::new(WorkflowRepository::new(pool)),
            None,
            None,
            ProductEventSink::new(tx),
        )
    }

    fn ready_image(image_id: &str) -> CompilationStatus {
        CompilationStatus::Ready {
            translated_path: String::new(),
            registered_image_id: image_id.to_string(),
            execution_timeout: None,
            track_events: false,
            label_policy: Default::default(),
        }
    }

    #[tokio::test]
    async fn an_image_that_passed_the_allowlist_runs_without_another_check() {
        let engine = engine_without_database();
        engine.remember_allowlisted_image("img-passed");

        assert!(
            engine
                .require_allowed_agents("tenant", "wf", 1, &ready_image("img-passed"))
                .await
                .is_ok(),
            "a remembered image must not reach the database"
        );
        // A compile that failed for good is reported by the caller, unchecked.
        let failed = CompilationStatus::Failed {
            error: "no steps".to_string(),
            terminal: true,
            authoring: true,
        };
        assert!(
            engine
                .require_allowed_agents("tenant", "wf", 1, &failed)
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn a_ready_image_is_judged_by_its_record_not_the_stored_closure() {
        let engine = engine_without_database();

        // The database refuses connections, so reading the stored closure
        // would fail: a ready image never reads it. Admission has no runtime
        // here to read the image's record, so the launch checks it, and the
        // image is not remembered.
        assert!(
            engine
                .require_allowed_agents("tenant", "wf", 1, &ready_image("img-unchecked"))
                .await
                .is_ok()
        );
        assert!(!engine.allowlisted_images.contains("img-unchecked"));

        // Not compiled yet: the stored closure is what its compile builds.
        // A check that cannot read it is left to the compile, which reports
        // what it cannot load or parse.
        assert!(
            engine
                .require_allowed_agents("tenant", "wf", 1, &CompilationStatus::NotReady)
                .await
                .is_ok()
        );
    }

    #[test]
    fn image_agents_are_gated_unless_published_workflow_agents() {
        let snapshot = crate::entitlements::EntitlementSnapshot::parse_entitlements(
            "tenant-test",
            None,
            Some(r#"{"agents":["http"]}"#),
            None,
            &crate::entitlements::parse_agents(&["http", "csv", "ai-tools", "control"]),
        )
        .expect("snapshot parses");
        let agents = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        let published = || std::collections::HashSet::from(["shout-echo".to_string()]);
        let denied_agent = |result: Result<(), crate::entitlement_error::EntitlementDenial>| {
            let denial = result.expect_err("the image must be refused");
            assert_eq!(
                denial.code(),
                crate::entitlement_error::codes::AGENT_NOT_ENABLED
            );
            denial.json_body()["agent"].as_str().map(str::to_owned)
        };

        assert_eq!(
            denied_agent(image_agents_decision(
                &snapshot,
                &agents(&["http", "csv"]),
                published
            )),
            Some("csv".to_string())
        );
        // A built-in uninstalled since the image was built is no longer
        // registered, and no workflow-agent of the tenant has its id.
        assert_eq!(
            denied_agent(image_agents_decision(
                &snapshot,
                &agents(&["xlsx"]),
                published
            )),
            Some("xlsx".to_string())
        );
        // `ai-tools` comes with every AiAgent step, `control` is always
        // enabled, and `shout-echo` is a workflow-agent the tenant publishes.
        assert!(
            image_agents_decision(
                &snapshot,
                &agents(&["http", "ai-tools", "control", "shout-echo"]),
                published
            )
            .is_ok()
        );
        // The published ids are read only when the allowlist refuses one.
        assert!(
            image_agents_decision(&snapshot, &agents(&["http"]), || {
                panic!("an allowed image must not read the published workflow-agents")
            })
            .is_ok()
        );
    }

    #[tokio::test]
    async fn remembered_images_start_over_at_capacity() {
        let engine = engine_without_database();
        for n in 0..ALLOWLISTED_IMAGES_CAPACITY {
            engine.remember_allowlisted_image(&format!("img-{n}"));
        }
        assert_eq!(engine.allowlisted_images.len(), ALLOWLISTED_IMAGES_CAPACITY);

        engine.remember_allowlisted_image("img-next");
        assert_eq!(engine.allowlisted_images.len(), 1);
        assert!(engine.allowlisted_images.contains("img-next"));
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
            connection_id: None,
            root_step_id: id.to_string(),
            loop_path: Vec::new(),
            graph_scope: Vec::new(),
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

    #[test]
    fn retry_diamond_dag_reachability_and_step_validation() {
        use crate::api::services::spaces::{ordered_workflow_steps, reachable_retry_steps};
        use crate::runtime_types::{StepStatus, StepSummary};

        let diamond = serde_json::json!({
            "entryPoint": "cond",
            "steps": {
                "cond": { "stepType": "Conditional", "name": "Branch" },
                "main_step": { "stepType": "Agent", "name": "Main", "agentId": "http" },
                "alt_step": { "stepType": "Agent", "name": "Alt", "agentId": "http" },
                "join_step": { "stepType": "Log", "name": "Join" },
                "finish": { "stepType": "Finish", "name": "Done" }
            },
            "executionPlan": [
                { "fromStep": "cond", "toStep": "alt_step", "label": "false" },
                { "fromStep": "cond", "toStep": "main_step", "label": "true" },
                { "fromStep": "main_step", "toStep": "join_step" },
                { "fromStep": "alt_step", "toStep": "join_step" },
                { "fromStep": "join_step", "toStep": "finish" }
            ]
        });

        let ordered = ordered_workflow_steps(Some(&diamond), None);
        assert_eq!(
            ordered
                .iter()
                .find(|s| s.step_id == "alt_step")
                .unwrap()
                .number,
            3
        );
        assert_eq!(
            ordered
                .iter()
                .find(|s| s.step_id == "join_step")
                .unwrap()
                .number,
            4
        );

        let now = chrono::Utc::now();
        let mk_summary = |step_id: &str, status: StepStatus| StepSummary {
            step_id: step_id.to_string(),
            step_name: Some(step_id.to_string()),
            step_type: "Agent".to_string(),
            scope_id: None,
            parent_scope_id: None,
            status,
            started_at: now,
            completed_at: Some(now),
            duration_ms: Some(5),
            inputs: None,
            outputs: None,
            error: None,
            launched_at_ms: None,
            settled_at_ms: None,
        };
        let summaries = vec![
            mk_summary("cond", StepStatus::Completed),
            mk_summary("alt_step", StepStatus::Completed),
            mk_summary("join_step", StepStatus::Failed),
        ];
        let (failed_num, executed) =
            ExecutionEngine::failed_step_from_summaries(&ordered, &summaries);
        assert_eq!(failed_num, Some(4));

        // main_step (#2) was NOT executed -> 422 invalid_step
        assert!(matches!(
            validate_retry_from_step(&ordered, &executed, failed_num, 2),
            Err(ExecutionError::InvalidStep(_))
        ));
        // finish (#5) is beyond failed_step_num (4) -> 422 invalid_step
        assert!(matches!(
            validate_retry_from_step(&ordered, &executed, failed_num, 5),
            Err(ExecutionError::InvalidStep(_))
        ));
        // alt_step (#3) and join_step (#4) are both valid!
        assert!(validate_retry_from_step(&ordered, &executed, failed_num, 3).is_ok());
        assert!(validate_retry_from_step(&ordered, &executed, failed_num, 4).is_ok());

        // Retrying alt_step (3) only truncates alt_step -> join_step -> finish (NOT main_step/cond).
        let (_, target_3) = reachable_retry_steps(Some(&diamond), &ordered, 3);
        assert_eq!(target_3, vec!["alt_step", "finish", "join_step"]);

        // Retrying join_step (4) only truncates join_step -> finish (NOT wiping alt_step!).
        let (_, target_4) = reachable_retry_steps(Some(&diamond), &ordered, 4);
        assert_eq!(target_4, vec!["finish", "join_step"]);
    }

    #[test]
    fn failed_step_and_retry_validation_disambiguate_duplicate_subgraph_step_ids() {
        use crate::api::services::spaces::ordered_workflow_steps;
        use crate::runtime_types::{StepStatus, StepSummary};

        let def = serde_json::json!({
            "entryPoint": "dup",
            "steps": {
                "dup": { "stepType": "SetState", "name": "Root Dup" },
                "split_1": {
                    "stepType": "Split",
                    "name": "Split 1",
                    "subgraph": {
                        "entryPoint": "dup",
                        "steps": {
                            "dup": { "stepType": "SetState", "name": "Loop Dup" }
                        },
                        "executionPlan": []
                    }
                }
            },
            "executionPlan": [
                { "fromStep": "dup", "toStep": "split_1" }
            ]
        });
        let ordered = ordered_workflow_steps(Some(&def), None);
        let now = chrono::Utc::now();
        let summaries = vec![
            StepSummary {
                step_id: "dup".to_string(),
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
                step_id: "split_1".to_string(),
                step_name: None,
                step_type: "Split".to_string(),
                scope_id: None,
                parent_scope_id: None,
                status: StepStatus::Failed,
                started_at: now,
                completed_at: Some(now),
                duration_ms: Some(2),
                inputs: None,
                outputs: None,
                error: Some(serde_json::json!("split err")),
                launched_at_ms: None,
                settled_at_ms: None,
            },
            StepSummary {
                step_id: "dup".to_string(),
                step_name: None,
                step_type: "SetState".to_string(),
                scope_id: Some("sc_split_1_0".to_string()),
                parent_scope_id: None,
                status: StepStatus::Failed,
                started_at: now,
                completed_at: Some(now),
                duration_ms: Some(3),
                inputs: None,
                outputs: None,
                error: Some(serde_json::json!("loop dup err")),
                launched_at_ms: None,
                settled_at_ms: None,
            },
        ];

        let (failed_num, executed) =
            ExecutionEngine::failed_step_from_summaries(&ordered, &summaries);
        // Step 3 (subgraph dup) failed, NOT step 1 (root dup)!
        assert_eq!(failed_num, Some(3));
        assert!(validate_retry_from_step(&ordered, &executed, failed_num, 2).is_ok());
        assert!(validate_retry_from_step(&ordered, &executed, failed_num, 3).is_ok());

        // If only root dup ran before split_1 failed (step 3 unreached), retrying step 3 is invalid.
        let (failed_2, exec_2) =
            ExecutionEngine::failed_step_from_summaries(&ordered, &summaries[..2]);
        assert_eq!(failed_2, Some(2));
        assert!(matches!(
            validate_retry_from_step(&ordered, &exec_2, failed_2, 3),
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
            summary("Call:3", None, Completed),
            summary("rows", None, Completed),
            summary("Call:6", None, Completed),
            summary("last", None, Failed),
        ];
        let (failed, executed) =
            ExecutionEngine::failed_step_from_summaries(&ordered, &at_the_root);
        assert_eq!(failed, Some(number("last")));
        assert_eq!(
            executed,
            ["Call:3", "rows", "Call:6", "last"].map(number).into()
        );
        // A step failed in the second pass of the mapping form, in the first
        // of its loop: the loop and the mapping form failed with it, and the
        // failed step is the innermost.
        let in_a_pass = vec![
            summary("Call:2", None, Completed),
            summary("rows", None, Failed),
            summary("While:4", Some("sc_rows_0"), Completed),
            summary("note", Some("sc_rows_0_While:4_0"), Completed),
            summary("note", Some("sc_rows_0_While:4_1"), Completed),
            summary("While:4", Some("sc_rows_1"), Failed),
            summary("note", Some("sc_rows_1_While:4_0"), Failed),
        ];
        let (failed, executed) = ExecutionEngine::failed_step_from_summaries(&ordered, &in_a_pass);
        assert_eq!(failed, Some(number("note")));
        assert_eq!(
            executed,
            ["Call:2", "rows", "While:4", "note"].map(number).into()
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
        assert!(said.contains("compiled to a module"), "{said}");
        assert!(said.contains("cannot be retried from a step"), "{said}");

        // An image that records the module's effect sites says what a retry
        // clears, and its run is retried by the module's steps.
        let recorded = image(json!({ IMAGE_RECORD: {"steps": viewed_steps(), "sites": []} }));
        let module = retried_module_of(Some(&recorded)).unwrap().unwrap();
        assert_eq!(module.steps.len(), viewed_steps().len());
        assert!(
            retried_module_of(Some(&the_way_in_use(&image)))
                .unwrap()
                .is_none()
        );

        // An image of the way in use is retried as it was, whatever the
        // switch says now, and so is a run whose image is gone.
        let the_way_in_use = the_way_in_use(&image);
        assert!(retry_is_possible_for(Some(&the_way_in_use)).is_ok());
        assert!(retry_is_possible_for(None).is_ok());
    }

    #[test]
    fn failed_step_from_summaries_resolves_lisp_split_and_while_scoped_child() {
        use crate::api::services::spaces::ordered_workflow_steps;
        use crate::runtime_types::{StepStatus, StepSummary};

        let lisp_src = r#"
(ns wf.fail-probe
  (:require [runtara.core :as wf]))

(defn run [data]
  (do
    (wf/set-state {:init true} {:id "init_step" :name "Init"})
    ^{:id "my_while" :name "My While"} (loop [prev nil i 0] (if (and (< i 10) (< i 2)) (recur (wf/set-state {:i i} {:id "inner_set" :name "Inner Set"}) (inc i)) prev))))
"#;
        let ordered = ordered_workflow_steps(None, Some(lisp_src));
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
    fn failed_step_and_retry_disambiguate_ambiguous_sc_a_1_b_0_using_scope_ancestry() {
        use crate::api::handlers::step_summaries::build_scope_ancestry_from_events;
        use crate::api::services::spaces::ordered_workflow_steps;
        use crate::runtime_types::{EventSummary, StepStatus, StepSummary};

        let def = serde_json::json!({
            "entryPoint": "a",
            "steps": {
                "a": {
                    "stepType": "Split",
                    "name": "Split a",
                    "subgraph": {
                        "entryPoint": "b",
                        "steps": {
                            "b": {
                                "stepType": "While",
                                "name": "While b",
                                "subgraph": {
                                    "entryPoint": "child",
                                    "steps": { "child": { "stepType": "SetState", "name": "Nested Child" } },
                                    "executionPlan": []
                                }
                            }
                        },
                        "executionPlan": []
                    }
                },
                "a_1_b": {
                    "stepType": "Split",
                    "name": "Split a_1_b",
                    "subgraph": {
                        "entryPoint": "child",
                        "steps": { "child": { "stepType": "SetState", "name": "Flat Child" } },
                        "executionPlan": []
                    }
                }
            },
            "executionPlan": [{ "fromStep": "a", "toStep": "a_1_b" }]
        });
        let ordered = ordered_workflow_steps(Some(&def), None);
        // 1: a, 2: b, 3: child (in Split a -> While b), 4: a_1_b, 5: child (in Split a_1_b)
        assert_eq!(ordered.len(), 5);
        assert_eq!(ordered[4].step_id, "child");
        assert_eq!(
            ordered[4].loop_path,
            vec![("Split".to_string(), "a_1_b".to_string())]
        );

        let now = chrono::Utc::now();
        let events = vec![EventSummary {
            id: 1,
            instance_id: "inst-ambig".to_string(),
            event_type: "custom".to_string(),
            checkpoint_id: None,
            payload: Some(json!({
                "scope_id": "sc_a_1_b_0",
                "parent_scope_id": null,
                "step_id": "a_1_b",
            })),
            created_at: now,
            subtype: Some("scope_enter".to_string()),
        }];
        let ancestry = build_scope_ancestry_from_events(&events);

        let summaries = vec![
            StepSummary {
                step_id: "a".to_string(),
                step_name: None,
                step_type: "Split".to_string(),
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
                step_id: "a_1_b".to_string(),
                step_name: None,
                step_type: "Split".to_string(),
                scope_id: None,
                parent_scope_id: None,
                status: StepStatus::Failed,
                started_at: now,
                completed_at: Some(now),
                duration_ms: Some(2),
                inputs: None,
                outputs: None,
                error: Some(json!("flat child failed")),
                launched_at_ms: None,
                settled_at_ms: None,
            },
            StepSummary {
                step_id: "child".to_string(),
                step_name: None,
                step_type: "SetState".to_string(),
                scope_id: Some("sc_a_1_b_0".to_string()),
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

        let (failed_num, executed) = ExecutionEngine::failed_step_from_summaries_with_ancestry(
            &ordered,
            &summaries,
            Some(&ancestry),
        );
        // Must attribute to step 5 (Split a_1_b -> child), NOT step 3 (Split a -> While b -> child)!
        assert_eq!(failed_num, Some(5));
        assert!(executed.contains(&5));
        assert!(!executed.contains(&3));
        assert!(validate_retry_from_step(&ordered, &executed, failed_num, 5).is_ok());
        assert!(validate_retry_from_step(&ordered, &executed, failed_num, 3).is_err());
    }

    #[test]
    fn failed_step_and_retry_align_with_compiled_manifests_across_seven_lisp_patterns() {
        use crate::api::services::spaces::{ordered_workflow_steps, reachable_retry_steps};
        use crate::runtime_types::{StepStatus, StepSummary};

        let compile_steps = |src: &str, id: &str| -> std::collections::HashSet<String> {
            let parsed = runtara_lisp::parse_workflow(src).expect("valid lisp");
            let tmp = tempfile::tempdir().expect("tempdir");
            let compiled = runtara_workflows::direct_wasm::compile_direct_lisp_workflow(
                runtara_workflows::direct_wasm::DirectLispCompilationInput {
                    workflow_id: id.to_string(),
                    version: 1,
                    source_checksum: Some("test".to_string()),
                    workflow: parsed,
                    child_workflows: vec![],
                    agent_id_map: std::collections::HashMap::new(),
                    output_dir: tmp.path().to_path_buf(),
                    track_events: true,
                    agent_catalog: None,
                    agent_slug: None,
                },
                runtara_workflows::direct_wasm::WorkflowRole::Root,
                true,
            )
            .expect("compile");
            let manifest: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(&compiled.manifest_path).expect("manifest"),
            )
            .expect("json");
            let mut ids = std::collections::HashSet::new();
            for s in manifest
                .pointer("/graph/steps")
                .and_then(|v| v.as_array())
                .unwrap()
            {
                if let Some(id_str) = s.get("id").and_then(|v| v.as_str()) {
                    ids.insert(id_str.to_string());
                }
                if let Some(sub) = s
                    .pointer("/nestedGraphs/0/graph/steps")
                    .and_then(|v| v.as_array())
                {
                    for ns in sub {
                        if let Some(id_str) = ns.get("id").and_then(|v| v.as_str()) {
                            ids.insert(id_str.to_string());
                        }
                    }
                }
            }
            ids
        };

        let mk_summary = |step_id: &str, scope_id: Option<&str>, status: StepStatus| StepSummary {
            step_id: step_id.to_string(),
            step_name: None,
            step_type: "SetState".to_string(),
            scope_id: scope_id.map(str::to_string),
            parent_scope_id: None,
            status,
            started_at: chrono::Utc::now(),
            completed_at: Some(chrono::Utc::now()),
            duration_ms: Some(1),
            inputs: None,
            outputs: None,
            error: (status == StepStatus::Failed).then(|| json!("boom")),
            launched_at_ms: None,
            settled_at_ms: None,
        };

        // 1. do_if: cond_2 -> log_3 (true) -> set_state_5 (failed)
        let do_if = r#"
(ns wf.do-if (:require [runtara.core :as wf]))
(defn run [data]
  (do (if (:flag data) (wf/log :info "a") (wf/log :info "b"))
      (wf/set-state {:x 1})))
"#;
        let m = compile_steps(do_if, "do_if");
        let ord = ordered_workflow_steps(None, Some(do_if));
        assert!(m.contains("cond_2") && m.contains("log_3") && m.contains("set_state_5"));
        let (f, ex) = ExecutionEngine::failed_step_from_summaries(
            &ord,
            &[
                mk_summary("cond_2", None, StepStatus::Completed),
                mk_summary("log_3", None, StepStatus::Completed),
                mk_summary("set_state_5", None, StepStatus::Failed),
            ],
        );
        assert_eq!(f, Some(4)); // set_state_5 is step 4
        assert!(validate_retry_from_step(&ord, &ex, f, 4).is_ok());
        assert!(validate_retry_from_step(&ord, &ex, f, 3).is_err()); // log_4 unreached
        let (_, target_ids) = reachable_retry_steps(None, &ord, 4);
        assert_eq!(target_ids, vec!["set_state_5"]);

        // 2. tail_if_pure_then: cond_1 -> set_state_3 (failed)
        let tail_if_pure = r#"
(ns wf.tail-if-pure (:require [runtara.core :as wf]))
(defn run [data] (if (:flag data) {:ok true} (wf/set-state {:branch "else"})))
"#;
        let m = compile_steps(tail_if_pure, "tail_if_pure");
        let ord = ordered_workflow_steps(None, Some(tail_if_pure));
        assert!(m.contains("set_state_3"));
        let (f, ex) = ExecutionEngine::failed_step_from_summaries(
            &ord,
            &[
                mk_summary("cond_1", None, StepStatus::Completed),
                mk_summary("set_state_3", None, StepStatus::Failed),
            ],
        );
        assert_eq!(f, Some(2));
        assert!(validate_retry_from_step(&ord, &ex, f, 2).is_ok());

        // 3. tail_if_both: cond_1 -> set_state_4 (failed)
        let tail_if_both = r#"
(ns wf.tail-if-both (:require [runtara.core :as wf]))
(defn run [data] (if (:flag data) (wf/log :info "then") (wf/set-state {:branch "else"})))
"#;
        let m = compile_steps(tail_if_both, "tail_if_both");
        let ord = ordered_workflow_steps(None, Some(tail_if_both));
        assert!(m.contains("set_state_4"));
        let (f, ex) = ExecutionEngine::failed_step_from_summaries(
            &ord,
            &[
                mk_summary("cond_1", None, StepStatus::Completed),
                mk_summary("set_state_4", None, StepStatus::Failed),
            ],
        );
        assert_eq!(f, Some(3));
        assert!(validate_retry_from_step(&ord, &ex, f, 3).is_ok());

        // 4. cond_multi: cond_1 -> cond_4 -> set_state_7 (failed)
        let cond_multi = r#"
(ns wf.cond-multi (:require [runtara.core :as wf]))
(defn run [data]
  (cond (= (:x data) 1) (wf/log :info "1")
        (= (:x data) 2) (wf/log :info "2")
        :else (wf/set-state {:branch "else"})))
"#;
        let m = compile_steps(cond_multi, "cond_multi");
        let ord = ordered_workflow_steps(None, Some(cond_multi));
        assert!(m.contains("cond_1") && m.contains("cond_4") && m.contains("set_state_7"));
        let (f, ex) = ExecutionEngine::failed_step_from_summaries(
            &ord,
            &[
                mk_summary("cond_1", None, StepStatus::Completed),
                mk_summary("cond_4", None, StepStatus::Completed),
                mk_summary("set_state_7", None, StepStatus::Failed),
            ],
        );
        assert_eq!(f, Some(5));
        assert!(validate_retry_from_step(&ord, &ex, f, 5).is_ok());

        // 5. case_multi: cond_1 -> cond_4 -> set_state_7 (failed)
        let case_multi = r#"
(ns wf.case-multi (:require [runtara.core :as wf]))
(defn run [data]
  (case (:k data)
    "a" (wf/log :info "a")
    "b" (wf/log :info "b")
    (wf/set-state {:branch "else"})))
"#;
        let m = compile_steps(case_multi, "case_multi");
        let ord = ordered_workflow_steps(None, Some(case_multi));
        assert!(m.contains("cond_1") && m.contains("cond_4") && m.contains("set_state_7"));
        let (f, ex) = ExecutionEngine::failed_step_from_summaries(
            &ord,
            &[
                mk_summary("cond_1", None, StepStatus::Completed),
                mk_summary("cond_4", None, StepStatus::Completed),
                mk_summary("set_state_7", None, StepStatus::Failed),
            ],
        );
        assert_eq!(f, Some(5));
        assert!(validate_retry_from_step(&ord, &ex, f, 5).is_ok());

        // 6. try_fail: log_3 (failed) -> log_1 (catch)
        let try_fail = r#"
(ns wf.try-fail (:require [runtara.core :as wf]))
(defn run [data]
  (try (fn [] (wf/log :info "try")) (fn [err] (wf/log :error "caught"))))
"#;
        let m = compile_steps(try_fail, "try_fail");
        let ord = ordered_workflow_steps(None, Some(try_fail));
        assert!(m.contains("log_4") && m.contains("log_2"));
        let (f, ex) = ExecutionEngine::failed_step_from_summaries(
            &ord,
            &[
                mk_summary("log_4", None, StepStatus::Completed),
                mk_summary("log_2", None, StepStatus::Failed),
            ],
        );
        assert_eq!(f, Some(2));
        assert!(validate_retry_from_step(&ord, &ex, f, 2).is_ok());

        // 7. split_tail_if: sp -> cond_1 -> set_state_4 (failed in sc_sp_0)
        let split_tail_if = r#"
(ns wf.split-tail-if (:require [runtara.core :as wf]))
(defn run [data]
  ^{:id "sp"} (mapv (fn [item] (if (:ok item) (wf/log :info "ok") (wf/set-state {:bad item}))) (:items data)))
"#;
        let m = compile_steps(split_tail_if, "split_tail_if");
        let ord = ordered_workflow_steps(None, Some(split_tail_if));
        assert!(m.contains("sp") && m.contains("cond_1") && m.contains("set_state_4"));
        let (f, ex) = ExecutionEngine::failed_step_from_summaries(
            &ord,
            &[
                mk_summary("sp", None, StepStatus::Failed),
                mk_summary("cond_1", Some("sc_sp_0"), StepStatus::Completed),
                mk_summary("set_state_4", Some("sc_sp_0"), StepStatus::Failed),
            ],
        );
        assert_eq!(f, Some(4));
        assert!(validate_retry_from_step(&ord, &ex, f, 4).is_ok());
    }

    #[test]
    fn failed_step_and_retry_resolve_do_try_catch_continuation_failure() {
        use crate::api::services::spaces::{ordered_workflow_steps, reachable_retry_steps};
        use crate::runtime_types::{StepStatus, StepSummary};

        let do_try = r#"
(ns wf.do-try
  (:require [runtara.core :as wf]))
(defn run [data]
  (do
    (try
      (fn [] (wf/log :info "try"))
      (fn [err] (wf/log :error "catch")))
    (wf/set-state {:after true})))
"#;
        let ord = ordered_workflow_steps(None, Some(do_try));
        let set_state_5_num = ord
            .iter()
            .find(|s| s.step_id == "set_state_6")
            .expect("set_state_6 must be present in ordered steps")
            .number;
        assert_eq!(set_state_5_num, 3);

        let now = chrono::Utc::now();
        let summaries = vec![
            StepSummary {
                step_id: "log_5".to_string(),
                step_name: None,
                step_type: "Log".to_string(),
                scope_id: None,
                parent_scope_id: None,
                status: StepStatus::Completed,
                started_at: now,
                completed_at: Some(now),
                duration_ms: Some(1),
                inputs: None,
                outputs: Some(json!({"logged": true})),
                error: None,
                launched_at_ms: None,
                settled_at_ms: None,
            },
            StepSummary {
                step_id: "set_state_6".to_string(),
                step_name: None,
                step_type: "SetState".to_string(),
                scope_id: None,
                parent_scope_id: None,
                status: StepStatus::Failed,
                started_at: now,
                completed_at: Some(now),
                duration_ms: Some(2),
                inputs: None,
                outputs: None,
                error: Some(json!("catch continuation failed")),
                launched_at_ms: None,
                settled_at_ms: None,
            },
        ];

        let (failed_num, executed) = ExecutionEngine::failed_step_from_summaries(&ord, &summaries);
        assert_eq!(failed_num, Some(set_state_5_num));
        assert!(validate_retry_from_step(&ord, &executed, failed_num, set_state_5_num).is_ok());
        assert!(validate_retry_from_step(&ord, &executed, failed_num, 2).is_ok());
        assert!(matches!(
            validate_retry_from_step(&ord, &executed, failed_num, 4),
            Err(ExecutionError::InvalidStep(_))
        ));

        let (_, target_ids) = reachable_retry_steps(None, &ord, set_state_5_num);
        assert!(target_ids.contains(&"set_state_6".to_string()));
    }
}

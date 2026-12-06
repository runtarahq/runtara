// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Environment protocol handlers.
//!
//! Handles requests from Management SDK and proxies to Core when needed.

use chrono::{DateTime, Utc};
use runtara_core::domain::InstanceStatus as CoreInstanceStatus;

use serde_json::Value;
use sqlx::PgPool;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tracing::{debug, error, info, instrument, warn};

use runtara_core::persistence::{PairedRecordStatus, Persistence};

use crate::container_registry::ContainerRegistry;
use crate::db;
use crate::error::Result;
use crate::execution_timeout::ExecutionTimeoutPolicy;
use crate::image_registry::{
    ImageBuilder, ImageRegistry, default_artifact_store, inspect_current_workflow_image,
};
use crate::instance_repository::InstanceRepository;
use crate::launch_dispatcher::{DEFAULT_LAUNCH_QUEUE_TIMEOUT, LaunchLifecycleObservers};
use crate::launch_queue::{
    CancelOutcome, EnqueueOutcome, EnqueueRequest, InitialLaunchOutcome, InitialLaunchRequest,
    LaunchKind, LaunchRepository, LaunchState, SINGLE_INSTANCE_ACTIVE, SINGLE_INSTANCE_LAUNCH_ENV,
};
use crate::runner::{Runner, RunnerHandle, StartGate, StartGateOutcome};
use runtara_artifact_store::ArtifactStore;

/// Shared drain state for the environment runtime.
///
/// When `is_draining()` returns true:
/// - `spawn_container_monitor` exits its poll loop early.
/// - The crash branch of `spawn_container_monitor` writes `status=suspended +
///   termination_reason="shutdown_requested"` instead of `failed + crashed`,
///   because an in-flight instance dying during drain is a graceful outcome.
/// - `HeartbeatMonitor` pauses scanning so it doesn't mark an in-progress
///   instance as failed while we're waiting for it to checkpoint.
#[derive(Debug, Default, Clone)]
pub struct DrainController {
    inner: Arc<DrainInner>,
}

#[derive(Debug, Default)]
struct DrainInner {
    flag: AtomicBool,
}

impl DrainController {
    /// Create a new drain controller in the not-draining state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Mark draining as active. Idempotent.
    pub fn set(&self) {
        self.inner.flag.store(true, Ordering::SeqCst);
    }

    /// Returns `true` if drain has been requested.
    pub fn is_draining(&self) -> bool {
        self.inner.flag.load(Ordering::SeqCst)
    }
}

/// Convert a path to absolute if it's relative.
///
/// The data directory roots the default artifact store and per-run files, so
/// it must not move with the current working directory.
fn ensure_absolute_path(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&path))
            .unwrap_or(path)
    }
}

/// Keep the last `max` characters of `s`, prefixing an ellipsis when truncated.
/// Used to bound a crash reason folded into the instance error; the host writes
/// the failure reason at the tail of stderr, so the tail is the relevant part.
/// Char-based (not byte-based) so it never splits a UTF-8 boundary.
fn tail_chars(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max {
        return s.to_string();
    }
    let mut out = String::from("…");
    out.extend(&chars[chars.len() - max..]);
    out
}

/// Shared state for environment handlers.
///
/// Contains database connection, runner, and configuration shared across all handlers.
pub struct EnvironmentHandlerState {
    /// PostgreSQL connection pool (for Environment-specific tables: images, containers, etc.).
    ///
    /// Crate-private: a pool is authority over every table in the database, so
    /// handing one out makes anything reachable from it part of this crate's
    /// public surface whether or not that was intended. Callers outside the
    /// crate take a repository instead — see [`Self::instances`],
    /// [`Self::images`] and [`Self::launches`] — which grant exactly the reads
    /// and writes their table owner has thought about.
    pub(crate) pool: PgPool,
    /// Core persistence layer (for instance lifecycle, checkpoints, signals).
    ///
    /// Everything core reasons about — status, termination, sleep — changes
    /// through here and nowhere else. Two deliberate exceptions write the
    /// `instances` row directly, both for columns core never reads: the
    /// forensic ones a run leaves behind and the crash-loop counters, which
    /// [`crate::instance_repository::InstanceRepository`] owns; and the
    /// pending-instance insert inside
    /// [`crate::launch_queue::LaunchRepository::claim_initial`], which shares a
    /// transaction with the launch row on purpose.
    pub persistence: Arc<dyn Persistence>,
    /// When the server started (for uptime calculation).
    pub start_time: std::time::Instant,
    /// Server version string.
    pub version: String,
    /// Runner for launching instances.
    pub runner: Arc<dyn Runner>,
    /// Data directory for images and instance I/O.
    pub data_dir: PathBuf,
    /// Where images' workflow artifacts are kept, by digest. The runner reads
    /// launches' artifacts from the same store.
    pub artifacts: Arc<dyn ArtifactStore>,
    /// Request timeout for database operations.
    pub request_timeout: Duration,
    /// Bounded active-execution timeout policy shared with the server.
    pub execution_timeout_policy: ExecutionTimeoutPolicy,
    /// Drain signal observed by container monitors and workers.
    pub drain: DrainController,
    /// Wakes the durable dispatcher after a source commits a launch row.
    pub launch_notifier: Arc<tokio::sync::Notify>,
    /// Optional server-side admission-release hook installed after startup.
    pub lifecycle_observers: LaunchLifecycleObservers,
}

/// Default request timeout for database operations (30 seconds).
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// A monitor that already knows guest execution never started must not become
/// another unbounded waiter when PostgreSQL is unhealthy. The durable marked
/// generation remains recoverable by the expiry scan after this local budget.
const START_GATE_MONITOR_CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);

impl EnvironmentHandlerState {
    /// The repository that owns the `instances` row.
    pub fn instances(&self) -> InstanceRepository {
        InstanceRepository::new(self.pool.clone())
    }

    /// What runs that wait for their run label wait for
    /// ([`crate::launch_queue::LaunchRepository::label_waits`]).
    pub async fn label_waits(
        &self,
        instance_ids: &[String],
    ) -> std::result::Result<
        std::collections::HashMap<String, crate::launch_queue::LabelWait>,
        crate::launch_queue::LaunchQueueError,
    > {
        LaunchRepository::new(self.pool.clone())
            .label_waits(instance_ids)
            .await
    }

    /// The registry that owns the `images` table.
    pub fn images(&self) -> ImageRegistry {
        ImageRegistry::new(self.pool.clone())
    }

    /// The repository that owns the durable launch queue.
    pub fn launches(&self) -> LaunchRepository {
        LaunchRepository::new(self.pool.clone())
    }

    /// Create a new environment handler state.
    ///
    /// # Arguments
    ///
    /// * `pool` - PostgreSQL pool for Environment-specific queries (reads with JOINs)
    /// * `persistence` - Core persistence layer for all instance write operations
    /// * `runner` - Container runner for launching instances
    /// * `data_dir` - Data directory for images and instance I/O
    pub fn new(
        pool: PgPool,
        persistence: Arc<dyn Persistence>,
        runner: Arc<dyn Runner>,
        data_dir: PathBuf,
    ) -> Self {
        let data_dir = ensure_absolute_path(data_dir);
        Self {
            pool,
            persistence,
            start_time: std::time::Instant::now(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            runner,
            artifacts: Arc::new(default_artifact_store(&data_dir)),
            data_dir,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            execution_timeout_policy: ExecutionTimeoutPolicy::default(),
            drain: DrainController::new(),
            launch_notifier: Arc::new(tokio::sync::Notify::new()),
            lifecycle_observers: LaunchLifecycleObservers::default(),
        }
    }

    /// Keep images' workflow artifacts in `artifacts` instead of the default
    /// store under the data directory.
    pub fn with_artifacts(mut self, artifacts: Arc<dyn ArtifactStore>) -> Self {
        self.artifacts = artifacts;
        self
    }

    /// Set the request timeout for database operations.
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Set the bounded active-execution timeout policy.
    pub fn with_execution_timeout_policy(mut self, policy: ExecutionTimeoutPolicy) -> Self {
        self.execution_timeout_policy = policy;
        self
    }

    /// Attach an externally-managed drain controller.
    pub fn with_drain(mut self, drain: DrainController) -> Self {
        self.drain = drain;
        self
    }

    /// Attach a shared dispatcher wake notification and lifecycle observer
    /// holder created by the embedding runtime.
    pub fn with_launch_control(
        mut self,
        launch_notifier: Arc<tokio::sync::Notify>,
        lifecycle_observers: LaunchLifecycleObservers,
    ) -> Self {
        self.launch_notifier = launch_notifier;
        self.lifecycle_observers = lifecycle_observers;
        self
    }

    /// Get the server uptime in milliseconds.
    pub fn uptime_ms(&self) -> i64 {
        self.start_time.elapsed().as_millis() as i64
    }
}

// ============================================================================
// Start Instance
// ============================================================================

/// Request to start a new instance.
pub struct StartInstanceRequest {
    /// Immutable optional execution reference, validated at start.
    pub run_label: Option<String>,
    /// The run that started this one through `control:start`; it must be a
    /// run of the same tenant.
    pub parent: Option<runtara_core::persistence::ParentLink>,

    /// Image ID to create instance from.
    pub image_id: String,
    /// Tenant ID for multi-tenancy isolation.
    pub tenant_id: String,
    /// Optional instance ID (generated if not provided).
    pub instance_id: Option<String>,
    /// Optional input data for the instance.
    pub input: Option<serde_json::Value>,
    /// Optional execution timeout in seconds.
    pub timeout_seconds: Option<u64>,
    /// The workflow's `:max-lifetime` in seconds: the run fails if it is still going this long
    /// after it starts, parks included.
    pub max_lifetime_seconds: Option<u64>,
    /// Custom environment variables (override system vars).
    pub env: std::collections::HashMap<String, String>,
}

/// Response from starting an instance.
pub struct StartInstanceResponse {
    /// Instance ID (assigned or generated). Empty on a rejection.
    pub instance_id: String,
    /// Whether an earlier request had already reserved this exact instance.
    /// A deduplicated response never launches another process.
    pub deduplicated: bool,
    /// Why the start was refused, or `None` when it was accepted.
    pub rejection: Option<StartRejection>,
}

impl StartInstanceResponse {
    /// The start was accepted and a launch generation exists.
    pub fn accepted(instance_id: impl Into<String>, deduplicated: bool) -> Self {
        Self {
            instance_id: instance_id.into(),
            deduplicated,
            rejection: None,
        }
    }

    /// The start was refused. No instance id is reported: the caller asked for
    /// work that will not happen, and returning an id invites treating the
    /// refusal as a launch.
    pub fn rejected(rejection: StartRejection) -> Self {
        Self {
            instance_id: String::new(),
            deduplicated: false,
            rejection: Some(rejection),
        }
    }

    /// Whether a launch was accepted.
    pub fn is_accepted(&self) -> bool {
        self.rejection.is_none()
    }
}

/// Why Environment refused to start an instance.
///
/// These used to be a `success: bool` beside a free-text `error`, which left
/// the caller recovering the category by searching the message for "not found".
/// Two unrelated refusals then collapsed into one: a genuinely missing image,
/// and a database failure whose text happened to contain the phrase. The
/// server reacts to a missing image by deleting the workflow's compilation
/// record and forcing a rebuild, so a transient database error was able to
/// discard a perfectly good compilation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartRejection {
    /// The request itself was malformed; retrying it unchanged cannot work.
    InvalidRequest(String),

    /// No image with this id is visible to this tenant.
    ///
    /// Deliberately covers "no such image" and "the image belongs to another
    /// tenant" alike. Telling those apart would confirm the existence of an
    /// image the caller is not entitled to see, so the refusal is identical.
    ImageNotFound {
        /// The image the caller asked for.
        image_id: String,
    },

    /// The image row exists but cannot be launched: its artifact is missing
    /// from disk, or it does not export the workflow entry.
    ///
    /// Grouped with [`Self::ImageNotFound`] by callers on purpose — both are
    /// repaired by registering the image again, and neither is retryable as-is.
    ImageNotRunnable {
        /// The image the caller asked for.
        image_id: String,
        /// What was wrong with it.
        detail: String,
    },

    /// A guarded trigger lost the durable workflow-wide launch race. Not a
    /// failure: the workflow is already doing the work that was asked for.
    SingleInstanceActive,

    /// Another run of the workflow holds the run label, and the workflow
    /// refuses a start while it does (`labelConcurrency: refuse` or `once`).
    LabelHeld {
        /// The label.
        label: String,
        /// The run holding it.
        holder: String,
    },

    /// A run with the label has completed, and the workflow lets each label
    /// complete once (`labelConcurrency: once`).
    LabelUsed {
        /// The label.
        label: String,
    },

    /// The workflow requires a run label (`labelRequired`), and the start
    /// has none.
    LabelRequired,

    /// The instance id is taken by a row this request does not own, or by one
    /// with no active launch generation.
    InstanceAlreadyExists {
        /// The contested instance id.
        instance_id: String,
    },

    /// A child admitted by `control:start` already has a published
    /// never-launched outcome; it is never launched. Not retryable.
    LaunchFenced {
        /// The fenced child.
        instance_id: String,
        /// The published outcome (`not_started` or `cancelled`).
        outcome: String,
    },

    /// Environment could not carry the start through — a database, queue or
    /// persistence failure. Unlike every refusal above, the same request may
    /// succeed on a retry, so a caller must not treat it as a bad image.
    Internal(String),
}

impl std::fmt::Display for StartRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidRequest(detail) => write!(formatter, "{detail}"),
            Self::ImageNotFound { image_id } => {
                write!(formatter, "Image '{image_id}' not found")
            }
            Self::ImageNotRunnable { image_id, detail } => {
                write!(formatter, "Image '{image_id}' is not runnable: {detail}")
            }
            Self::SingleInstanceActive => write!(formatter, "{SINGLE_INSTANCE_ACTIVE}"),
            Self::LabelHeld { label, holder } => write!(
                formatter,
                "run label '{label}' is held by run {holder}, and this workflow does not start \
                 another run for a label while one holds it"
            ),
            Self::LabelUsed { label } => write!(
                formatter,
                "a run with label '{label}' has completed, and this workflow completes each \
                 label once"
            ),
            Self::LabelRequired => write!(formatter, "this workflow requires a run label"),
            Self::InstanceAlreadyExists { instance_id } => {
                write!(formatter, "Instance '{instance_id}' already exists")
            }
            Self::LaunchFenced {
                instance_id,
                outcome,
            } => write!(
                formatter,
                "Child '{instance_id}' was not launched: its {outcome} outcome is already published"
            ),
            Self::Internal(detail) => write!(formatter, "Failed to create instance: {detail}"),
        }
    }
}

async fn existing_start_response(
    state: &EnvironmentHandlerState,
    instance_id: &str,
    tenant_id: &str,
    image_id: &str,
    run_label: Option<&str>,
) -> Result<Option<StartInstanceResponse>> {
    let Some(existing) = state.persistence.get_instance_meta(instance_id).await? else {
        return Ok(None);
    };

    if existing.tenant_id != tenant_id {
        warn!(
            instance_id,
            requested_tenant_id = tenant_id,
            existing_tenant_id = %existing.tenant_id,
            "Rejecting reuse of an instance ID owned by another tenant"
        );
        return Ok(Some(StartInstanceResponse::rejected(
            StartRejection::InstanceAlreadyExists {
                instance_id: instance_id.to_string(),
            },
        )));
    }

    if existing.run_label.as_deref() != run_label {
        return Ok(Some(StartInstanceResponse::rejected(
            StartRejection::InvalidRequest(
                "Idempotent start conflicts with the original runLabel".into(),
            ),
        )));
    }

    match InstanceRepository::new(state.pool.clone())
        .image_binding(instance_id)
        .await?
        .map(|binding| binding.image_id)
    {
        Some(existing_image_id) if existing_image_id == image_id => {}
        Some(existing_image_id) => {
            warn!(
                instance_id,
                requested_image_id = image_id,
                existing_image_id,
                "Rejecting reuse of an instance ID for a different image"
            );
            return Ok(Some(StartInstanceResponse::rejected(
                StartRejection::InstanceAlreadyExists {
                    instance_id: instance_id.to_string(),
                },
            )));
        }
        None => {
            // An instance row without an image association is an incomplete or
            // self-registered instance, not proof that this exact start request
            // was accepted.
            warn!(
                instance_id,
                requested_image_id = image_id,
                "Rejecting reuse of an instance ID without an image association"
            );
            return Ok(Some(StartInstanceResponse::rejected(
                StartRejection::InstanceAlreadyExists {
                    instance_id: instance_id.to_string(),
                },
            )));
        }
    }

    info!(
        instance_id,
        tenant_id,
        image_id,
        status = ?existing.status,
        "Instance start already accepted; returning deduplicated response"
    );
    Ok(Some(StartInstanceResponse::accepted(instance_id, true)))
}

/// Enrich instance input for storage (display/audit purposes):
/// 1. Merge default variable values from image metadata (fill missing only)
/// 2. Strip system variables (prefixed with `_`)
///
/// This ensures the stored input reflects what the workflow actually receives,
/// while hiding internal runtime variables from API users.
pub fn enrich_input_for_storage(
    mut input: serde_json::Value,
    image: &crate::image_registry::Image,
) -> serde_json::Value {
    // Merge defaults from image metadata (if available)
    if let Some(ref metadata) = image.metadata
        && let Some(default_vars) = metadata.get("variables").and_then(|v| v.as_object())
    {
        // The guest treats stored input variables as overrides of its compiled
        // defaults, so only bare values may be merged. Images registered before
        // the `variablesFormat` marker store `{type, value}` declarations.
        let declarations =
            metadata.get("variablesFormat").and_then(Value::as_str) != Some("values");
        let input_obj = input
            .as_object_mut()
            .expect("input should be a JSON object");
        let vars = input_obj
            .entry("variables")
            .or_insert_with(|| serde_json::json!({}));
        if let Some(vars_obj) = vars.as_object_mut() {
            for (key, value) in default_vars {
                if !key.starts_with('_') {
                    let value = if declarations {
                        declared_variable_value(value)
                    } else {
                        value.clone()
                    };
                    vars_obj.entry(key.clone()).or_insert(value);
                }
            }
        }
    }

    // Strip system variables (prefixed with _)
    if let Some(vars) = input.get_mut("variables").and_then(|v| v.as_object_mut()) {
        vars.retain(|key, _| !key.starts_with('_'));
    }

    input
}

/// The value of a legacy `{type, value}` variable declaration; anything else
/// is already a value. Mirrors the compiler's flattening of declared variables.
fn declared_variable_value(declaration: &Value) -> Value {
    match declaration {
        Value::Object(fields) if fields.contains_key("type") && fields.contains_key("value") => {
            fields.get("value").cloned().unwrap_or(Value::Null)
        }
        other => other.clone(),
    }
}

/// Handle start instance request.
#[instrument(skip(state, request), fields(
    tenant_id = %request.tenant_id,
    image_id = %request.image_id,
    instance_id = ?request.instance_id,
))]
pub async fn handle_start_instance(
    state: &EnvironmentHandlerState,
    request: StartInstanceRequest,
) -> Result<StartInstanceResponse> {
    info!(
        image_id = %request.image_id,
        tenant_id = %request.tenant_id,
        "Start instance request received"
    );

    let run_label = match runtara_dsl::run_label::normalize_run_label(request.run_label.as_deref())
    {
        Ok(label) => label,
        Err(error) => {
            return Ok(StartInstanceResponse::rejected(
                StartRejection::InvalidRequest(error),
            ));
        }
    };

    // Validate image_id
    if request.image_id.is_empty() {
        return Ok(StartInstanceResponse::rejected(
            StartRejection::InvalidRequest("image_id is required".to_string()),
        ));
    }

    // Look up image
    let image_registry = ImageRegistry::new(state.pool.clone());
    let image = match image_registry.get(&request.image_id).await {
        Ok(Some(img)) => img,
        Ok(None) => {
            return Ok(StartInstanceResponse::rejected(
                StartRejection::ImageNotFound {
                    image_id: request.image_id.clone(),
                },
            ));
        }
        Err(e) => {
            error!(error = %e, "Failed to look up image");
            // Deliberately NOT an image refusal. The caller repairs a missing
            // image by rebuilding it; doing that because the database blinked
            // would throw away a compilation that was never at fault.
            return Ok(StartInstanceResponse::rejected(StartRejection::Internal(
                format!("failed to look up image: {e}"),
            )));
        }
    };

    // Verify tenant owns this image (multi-tenant isolation)
    if image.tenant_id != request.tenant_id {
        warn!(
            image_id = %request.image_id,
            image_tenant = %image.tenant_id,
            request_tenant = %request.tenant_id,
            "Tenant mismatch: tenant does not own this image"
        );
        return Ok(StartInstanceResponse::rejected(
            StartRejection::ImageNotFound {
                image_id: request.image_id.clone(),
            },
        ));
    }

    // Generate or use provided instance ID
    let instance_id = request
        .instance_id
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

    // The trigger stream is intentionally at-least-once. A worker can lose its
    // response or fail XACK after Environment has durably reserved the ID. The
    // primary key is therefore an idempotency key, not a permanent start error,
    // so a replay is answered with the original response rather than an error.
    //
    // The claim itself is the INSERT below: it reports whether it won the id,
    // which costs one statement instead of a SELECT that misses on every fresh
    // launch. The only place a replay still has to be recognised *before* then
    // is the artifact check, because an already-accepted start does not depend
    // on the wasm still being on disk.

    // Validate the artifact half of the image registration before writing
    // any instance state. Otherwise a stale image row creates a failed instance
    // and the trigger retry collides with that row after recompilation.
    let artifact_present = match image.artifact_digest() {
        Ok(digest) => state.artifacts.exists(&digest).await.unwrap_or(false),
        Err(_) => false,
    };
    if !artifact_present {
        // A replay of an already-accepted start is still answered from the
        // existing row: it was accepted when the artifact was present, and
        // losing the file afterwards must not turn a duplicate into an error.
        if let Some(response) = existing_start_response(
            state,
            &instance_id,
            &request.tenant_id,
            &request.image_id,
            run_label.as_deref(),
        )
        .await?
        {
            return Ok(response);
        }
        warn!(
            image_id = %request.image_id,
            digest = ?image.binary_digest,
            "Registered image artifact is missing"
        );
        return Ok(StartInstanceResponse::rejected(
            StartRejection::ImageNotRunnable {
                image_id: request.image_id.clone(),
                detail: "registered artifact is missing from the artifact store".to_string(),
            },
        ));
    }

    // Every image must export the workflow entry before we create a pending
    // instance. This keeps any other artifact from ever taking a runner permit
    // or consuming admission while it waits. The same read finds the steps
    // whose child checkpoint namespace another step may share, which the run
    // records so that collapsing a result keeps those namespaces.
    let shared_child_steps =
        match inspect_current_workflow_image(&image, state.artifacts.as_ref()).await {
            Ok(shared) => shared,
            Err(error) => {
                warn!(
                    image_id = %request.image_id,
                    error = %error,
                    "Refusing workflow image without the workflow entry"
                );
                return Ok(StartInstanceResponse::rejected(
                    StartRejection::ImageNotRunnable {
                        image_id: request.image_id.clone(),
                        detail: error.to_string(),
                    },
                ));
            }
        };
    if shared_child_steps.steps().is_none() {
        warn!(
            image_id = %request.image_id,
            "Could not read the workflow manifests of this image; the run keeps every child checkpoint namespace"
        );
    }

    // Prepare the durable input envelope before the atomic initial claim. The
    // dispatcher reads this committed value later; it never retains request
    // memory while it waits for a runner slot.
    let input = request.input.unwrap_or(serde_json::json!({}));
    let input_for_storage = enrich_input_for_storage(input.clone(), &image);
    let input_bytes = serde_json::to_vec(&input_for_storage).ok();

    // Resolve the effective execution timeout once, before claiming an
    // instance. A malformed direct Environment request must not leave a
    // durable pending/queued pair behind.
    let timeout = state
        .execution_timeout_policy
        .resolve_raw(request.timeout_seconds)
        .map_err(|error| {
            crate::error::Error::InvalidRequest(format!("invalid execution timeout: {error}"))
        })?
        .as_duration();

    // The instance, immutable image binding, and first physical launch must be
    // one transaction. A process loss after just the first two writes used to
    // create an unowned `pending` instance that occupied admission forever.
    let repository = LaunchRepository::new(state.pool.clone());
    let request_tenant_id = request.tenant_id.clone();
    let request_image_id = request.image_id.clone();
    // The embedded server supplies workflow identity on the regular guest
    // environment and marks only guarded trigger deliveries with this
    // short-lived reserved key. Consume the marker before persisting guest
    // environment so this internal admission detail never reaches a workflow.
    let mut launch_env = request.env;
    let single_instance = launch_env
        .remove(SINGLE_INSTANCE_LAUNCH_ENV)
        .is_some_and(|value| value.eq_ignore_ascii_case("true"));
    // The workflow's label settings, set by the engine from the definition
    // it approved; consumed like the single-instance marker.
    let label_concurrency = launch_env
        .remove(crate::launch_queue::LABEL_CONCURRENCY_LAUNCH_ENV)
        .and_then(|value| runtara_dsl::LabelConcurrency::parse(&value))
        .unwrap_or_default();
    let label_required = launch_env
        .remove(crate::launch_queue::LABEL_REQUIRED_LAUNCH_ENV)
        .is_some_and(|value| value.eq_ignore_ascii_case("true"));
    let carry_state = launch_env
        .remove(crate::launch_queue::CARRY_STATE_LAUNCH_ENV)
        .is_some_and(|value| value.eq_ignore_ascii_case("true"));
    let keep_latest = launch_env
        .remove(crate::launch_queue::KEEP_LATEST_LAUNCH_ENV)
        .map(|value| value.eq_ignore_ascii_case("true"));
    let workflow_id = launch_env
        .get("WORKFLOW_ID")
        .filter(|workflow_id| !workflow_id.is_empty())
        .cloned();
    let launch = EnqueueRequest::immediate(
        uuid::Uuid::new_v4().to_string(),
        instance_id.clone(),
        request_tenant_id.clone(),
        request_image_id.clone(),
        LaunchKind::Start,
        DEFAULT_LAUNCH_QUEUE_TIMEOUT,
    );
    let launch = match workflow_id {
        Some(workflow_id) => launch.with_workflow_scope(workflow_id, single_instance),
        None => launch,
    }
    .with_label_policy(label_concurrency, label_required)
    .with_keep_latest(keep_latest)
    .with_carry_state(carry_state);
    let initial = InitialLaunchRequest {
        run_label: run_label.clone(),
        parent: request.parent,
        launch,
        input: input_bytes,
        env: Some(launch_env),
        timeout_seconds: Some(
            i64::try_from(timeout.as_secs())
                .expect("bounded execution timeout fits in database integer"),
        ),
        lifetime_seconds: request
            .max_lifetime_seconds
            .map(|secs| i64::try_from(secs).unwrap_or(i64::MAX)),
        shared_child_steps,
    };

    match repository.claim_initial(initial).await {
        Ok(InitialLaunchOutcome::Enqueued(launch)) => {
            state.launch_notifier.notify_one();
            info!(
                instance_id = %instance_id,
                launch_id = %launch.launch_id,
                "Instance start durably queued"
            );
            Ok(StartInstanceResponse::accepted(instance_id, false))
        }
        Ok(InitialLaunchOutcome::Waiting(launch)) => {
            // Created, and queued once the label's holder ends: an accepted
            // start, though not occupying runner/admission capacity while it
            // waits (like a suspended run).
            state
                .lifecycle_observers
                .notify_released(&launch, "waiting_for_label");
            info!(
                instance_id = %instance_id,
                launch_id = %launch.launch_id,
                "Instance start waits for its run label"
            );
            Ok(StartInstanceResponse::accepted(instance_id, false))
        }
        Ok(InitialLaunchOutcome::LabelHeld { label, holder }) => {
            Ok(StartInstanceResponse::rejected(StartRejection::LabelHeld {
                label,
                holder,
            }))
        }
        Ok(InitialLaunchOutcome::LabelUsed { label }) => {
            Ok(StartInstanceResponse::rejected(StartRejection::LabelUsed {
                label,
            }))
        }
        Ok(InitialLaunchOutcome::LabelRequired) => Ok(StartInstanceResponse::rejected(
            StartRejection::LabelRequired,
        )),
        Ok(InitialLaunchOutcome::SingleInstanceActive) => {
            // This is a deliberate trigger skip, not a failed Environment
            // start. The embedded client maps the stable code back to the
            // trigger worker, which ACKs it without creating an instance.
            Ok(StartInstanceResponse::rejected(
                StartRejection::SingleInstanceActive,
            ))
        }
        Ok(InitialLaunchOutcome::ExistingLaunch(_)) => {
            // The existing active generation is the idempotency winner. Keep
            // the older response contract while never enqueueing a second run.
            if let Some(response) = existing_start_response(
                state,
                &instance_id,
                &request_tenant_id,
                &request_image_id,
                run_label.as_deref(),
            )
            .await?
            {
                Ok(response)
            } else {
                Ok(StartInstanceResponse::rejected(
                    StartRejection::InstanceAlreadyExists {
                        instance_id: instance_id.clone(),
                    },
                ))
            }
        }
        Ok(InitialLaunchOutcome::ExistingInstance) => {
            // A legacy or malformed row has no active durable owner. Do not
            // call it a successful replay: doing so would hide exactly the
            // stranded state the queue is supposed to surface and recover.
            warn!(instance_id = %instance_id, "Existing instance has no active launch generation");
            Ok(StartInstanceResponse::rejected(StartRejection::Internal(
                format!("instance '{instance_id}' exists without an active launch generation"),
            )))
        }
        Err(crate::launch_queue::LaunchQueueError::LaunchFenced {
            instance_id: fenced,
            outcome,
        }) => {
            info!(instance_id = %fenced, outcome, "Refusing the launch of a child whose outcome is published");
            Ok(StartInstanceResponse::rejected(
                StartRejection::LaunchFenced {
                    instance_id: fenced,
                    outcome: outcome.to_string(),
                },
            ))
        }
        Err(crate::launch_queue::LaunchQueueError::InvalidParent(detail)) => {
            warn!(instance_id = %instance_id, detail, "Refusing a child start with an invalid parent");
            Ok(StartInstanceResponse::rejected(
                StartRejection::InvalidRequest(format!("invalid parent: {detail}")),
            ))
        }
        Err(error) => {
            error!(error = %error, "Failed to atomically queue instance start");
            Ok(StartInstanceResponse::rejected(StartRejection::Internal(
                error.to_string(),
            )))
        }
    }
}

// ============================================================================
// Stop Instance
// ============================================================================

/// Request to stop an instance.
pub struct StopInstanceRequest {
    /// Instance ID to stop.
    pub instance_id: String,
    /// Reason for stopping.
    pub reason: String,
    /// Grace period before force kill in seconds.
    ///
    /// Cooperative cancellation is signalled immediately. Zero requests a full
    /// abort without waiting; longer grace never extends an earlier deadline.
    pub grace_period_seconds: u64,
}

/// Response from stopping an instance.
pub struct StopInstanceResponse {
    /// Whether the stop was initiated.
    pub success: bool,
    /// Error message if failed.
    pub error: Option<String>,
}

/// Handle stop instance request.
#[instrument(skip(state, request), fields(
    instance_id = %request.instance_id,
    reason = %request.reason,
))]
pub async fn handle_stop_instance(
    state: &EnvironmentHandlerState,
    request: StopInstanceRequest,
) -> Result<StopInstanceResponse> {
    let Some(abort_at) = tokio::time::Instant::now()
        .checked_add(std::time::Duration::from_secs(request.grace_period_seconds))
    else {
        return Ok(StopInstanceResponse {
            success: false,
            error: Some("Cancellation grace period exceeds the monotonic clock range".into()),
        });
    };
    let Some(instance) = state
        .persistence
        .get_instance_meta(&request.instance_id)
        .await?
    else {
        return Ok(StopInstanceResponse {
            success: false,
            error: Some(format!("Instance '{}' not found", request.instance_id)),
        });
    };
    if instance.status.is_terminal() {
        return Ok(StopInstanceResponse {
            success: true,
            error: None,
        });
    }
    info!(
        instance_id = %request.instance_id,
        reason = %request.reason,
        "Stop instance request received"
    );

    // A queued/leased or label-waiting launch has no runner handle yet. Cancel
    // it in the same transaction that terminalizes Core, before signalling an
    // active guest. If a waiting launch promotes to `queued` between
    // `get_active_for_instance` and `cancel_waiting`, retry the active check
    // once so the promoted launch is cancelled before a runner claims it.
    let launches = LaunchRepository::new(state.pool.clone());
    let mut active = match launches.get_active_for_instance(&request.instance_id).await {
        Ok(active) => active,
        Err(error) => {
            return Ok(StopInstanceResponse {
                success: false,
                error: Some(format!("Failed to inspect queued launch: {error}")),
            });
        }
    };
    if active.is_none() {
        match launches.cancel_waiting(&request.instance_id).await {
            // A run waiting for its label has no runner: it ends here.
            Ok(Some(cancelled)) => {
                state
                    .lifecycle_observers
                    .notify_released(&cancelled, "cancelled");
                return Ok(StopInstanceResponse {
                    success: true,
                    error: None,
                });
            }
            Ok(None) => {
                active = match launches.get_active_for_instance(&request.instance_id).await {
                    Ok(active) => active,
                    Err(error) => {
                        return Ok(StopInstanceResponse {
                            success: false,
                            error: Some(format!("Failed to inspect queued launch: {error}")),
                        });
                    }
                };
            }
            Err(error) => {
                return Ok(StopInstanceResponse {
                    success: false,
                    error: Some(format!("Failed to cancel a waiting launch: {error}")),
                });
            }
        }
    }
    if let Some(active) = active {
        match launches.cancel_before_start(&active.launch_id).await {
            Ok(CancelOutcome::Cancelled(cancelled)) => {
                state
                    .lifecycle_observers
                    .notify_released(&cancelled, "cancelled");
                info!(
                    instance_id = %request.instance_id,
                    launch_id = %cancelled.launch_id,
                    "Cancelled instance before runner handoff"
                );
                return Ok(StopInstanceResponse {
                    success: true,
                    error: None,
                });
            }
            Ok(CancelOutcome::TooLate(_)) | Ok(CancelOutcome::NotFound) => {
                // The dispatcher passed the generation's start fence. The
                // registry/runner path below owns cancellation from here.
            }
            Err(error) => {
                return Ok(StopInstanceResponse {
                    success: false,
                    error: Some(format!("Failed to cancel queued launch: {error}")),
                });
            }
        }
    }

    let signal = handle_send_signal(
        state,
        &request.instance_id,
        "cancel",
        Some(request.reason.as_bytes()),
    )
    .await?;
    match signal {
        SendSignalOutcome::Delivered => {}
        SendSignalOutcome::NotSignalable { .. } => {
            return Ok(StopInstanceResponse {
                success: true,
                error: None,
            });
        }
        other => {
            return Ok(StopInstanceResponse {
                success: false,
                error: Some(format!("Could not deliver cancellation: {other:?}")),
            });
        }
    }
    if state
        .persistence
        .get_instance_meta(&request.instance_id)
        .await?
        .is_some_and(|instance| instance.status.is_terminal())
    {
        return Ok(StopInstanceResponse {
            success: true,
            error: None,
        });
    }

    // Look up container
    let container_registry = ContainerRegistry::new(state.pool.clone());
    let container = match container_registry.get(&request.instance_id).await {
        Ok(Some(c)) => c,
        Ok(None) => {
            return stop_after_handle_retired(state, &request).await;
        }
        Err(e) => {
            error!(error = %e, "Failed to look up container");
            return Ok(StopInstanceResponse {
                success: false,
                error: Some(format!("Database error: {}", e)),
            });
        }
    };

    // The registry's persisted generation is the cancellation fence. Older
    // rows are backfilled by the migration from their legacy handle id.
    let handle = RunnerHandle {
        launch_id: container.launch_id.clone(),
        handle_id: container.container_id,
        instance_id: request.instance_id.clone(),
        tenant_id: container.tenant_id,
        started_at: container.started_at,
        metrics: None,
    };

    match state.runner.schedule_abort(&handle, abort_at).await {
        Ok(true) => {}
        Ok(false) => {
            // Cooperative signals are already durable. A peer additionally
            // needs proof that the physical owner armed whole-run emergency
            // grace; persisting a request alone is not that proof.
            let delivery = async {
                let Some(deadline) = container_registry.request_abort(&handle, abort_at).await?
                else {
                    return stop_after_handle_retired(state, &request).await;
                };
                loop {
                    if container_registry.abort_is_armed(&handle, deadline).await?
                        || state
                            .persistence
                            .get_instance_meta(&request.instance_id)
                            .await?
                            .is_some_and(|instance| instance.status.is_terminal())
                    {
                        return Ok(StopInstanceResponse {
                            success: true,
                            error: None,
                        });
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                }
            };
            // This bounds acknowledgement waiting only. The persisted deadline
            // retains the original request budget, including zero grace.
            return match tokio::time::timeout(std::time::Duration::from_secs(5), delivery).await {
                Ok(result) => result,
                Err(_) => Ok(StopInstanceResponse {
                    success: false,
                    error: Some("Cancellation was signalled, but its owner did not confirm the emergency deadline".into()),
                }),
            };
        }
        Err(error) => {
            return Ok(StopInstanceResponse {
                success: false,
                error: Some(format!(
                    "Cancellation was signalled, but its grace deadline could not be armed: {error}"
                )),
            });
        }
    }
    // The guest acknowledgement or runner exit owns terminal publication.
    // The existing monitor releases the launch and registry after actual exit.
    info!("Cancellation requested and grace deadline armed");
    Ok(StopInstanceResponse {
        success: true,
        error: None,
    })
}

async fn stop_after_handle_retired(
    state: &EnvironmentHandlerState,
    request: &StopInstanceRequest,
) -> Result<StopInstanceResponse> {
    // Completion/parking can retire the handle after the initial signal. The
    // existing idempotent signal path also resolves parked cancellation. A
    // still-running foreign/missing handle cannot promise grace enforcement.
    handle_send_signal(
        state,
        &request.instance_id,
        "cancel",
        Some(request.reason.as_bytes()),
    )
    .await?;
    let terminal = state
        .persistence
        .get_instance_meta(&request.instance_id)
        .await?
        .is_some_and(|instance| instance.status.is_terminal());
    Ok(StopInstanceResponse {
        success: terminal,
        error: (!terminal).then(|| {
            "Cancellation was signalled, but this runner does not own an active handle for its grace deadline".into()
        }),
    })
}
// ============================================================================
// Resume Instance
// ============================================================================

/// Request to resume a suspended instance.
pub struct ResumeInstanceRequest {
    /// Instance ID to resume.
    pub instance_id: String,
    /// Refuse anything but an explicitly paused instance (control `resume`):
    /// a run parked on a timer or a signal is not relaunched early.
    pub require_paused: bool,
}

/// Why a resume was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumeRejection {
    /// No such instance.
    NotFound,
    /// The instance is not suspended.
    NotSuspended {
        /// Its status.
        status: String,
    },
    /// `require_paused` and the instance is suspended without being paused.
    NotPaused,
}

/// Response from resuming an instance.
pub struct ResumeInstanceResponse {
    /// Whether resume was initiated.
    pub success: bool,
    /// Error message if failed.
    pub error: Option<String>,
    /// Set when the instance's state refused the resume.
    pub rejection: Option<ResumeRejection>,
}

/// Handle resume instance request.
#[instrument(skip(state, request), fields(instance_id = %request.instance_id))]
pub async fn handle_resume_instance(
    state: &EnvironmentHandlerState,
    request: ResumeInstanceRequest,
) -> Result<ResumeInstanceResponse> {
    info!(instance_id = %request.instance_id, "Resume instance request received");

    // Get instance from DB
    let (status, tenant_id) = match db::instance_identity(&state.pool, &request.instance_id).await?
    {
        Some(identity) => identity,
        None => {
            return Ok(ResumeInstanceResponse {
                success: false,
                error: Some(format!("Instance '{}' not found", request.instance_id)),
                rejection: Some(ResumeRejection::NotFound),
            });
        }
    };

    // A physical resume is only meaningful for a parked instance. Failed and
    // cancelled instances are terminal; accepting them here used to bypass
    // their terminal lifecycle state by flipping it to running before a
    // detached runner launch.
    if status != "suspended" {
        return Ok(ResumeInstanceResponse {
            success: false,
            error: Some(format!(
                "Cannot resume instance in '{}' state (must be suspended)",
                status
            )),
            rejection: Some(ResumeRejection::NotSuspended { status }),
        });
    }
    if request.require_paused
        && !explicitly_paused(state, &request.instance_id)
            .await?
            .is_some_and(|(_, paused)| paused)
    {
        return Ok(ResumeInstanceResponse {
            success: false,
            error: Some("Instance is not explicitly paused".into()),
            rejection: Some(ResumeRejection::NotPaused),
        });
    }

    // Read only the durable image binding. Artifact and timeout preflight is
    // owned by the dispatcher, after this request has a recoverable queue row.
    let image_id = match InstanceRepository::new(state.pool.clone())
        .image_binding(&request.instance_id)
        .await?
    {
        Some(binding) => binding.image_id,
        None => {
            return Ok(ResumeInstanceResponse {
                success: false,
                error: Some("Instance has no associated image".to_string()),
                rejection: None,
            });
        }
    };

    let repository = LaunchRepository::new(state.pool.clone());
    for released in repository
        .reconcile_released_instance(&request.instance_id)
        .await
        .map_err(|error| {
            crate::error::Error::Other(format!("Failed to reconcile parked launch: {error}"))
        })?
    {
        state
            .lifecycle_observers
            .notify_released(&released, "reconciled");
    }
    let enqueue = EnqueueRequest::immediate(
        uuid::Uuid::new_v4().to_string(),
        request.instance_id.clone(),
        tenant_id,
        image_id,
        LaunchKind::Resume,
        DEFAULT_LAUNCH_QUEUE_TIMEOUT,
    );
    match repository.enqueue(enqueue).await {
        Ok(EnqueueOutcome::Enqueued(launch)) | Ok(EnqueueOutcome::Existing(launch)) => {
            // Enqueuing a new resume clears the old timer in its transaction.
            // Clearing here could erase a timer set by a fast resumed guest.
            state.launch_notifier.notify_one();
            info!(
                instance_id = %request.instance_id,
                launch_id = %launch.launch_id,
                "Instance resume durably queued"
            );
            Ok(ResumeInstanceResponse {
                success: true,
                error: None,
                rejection: None,
            })
        }
        Ok(EnqueueOutcome::SingleInstanceActive) => Ok(ResumeInstanceResponse {
            success: false,
            error: Some(
                "Resume deferred because this single-instance workflow already has active work"
                    .to_string(),
            ),
            rejection: None,
        }),
        Err(error) => Ok(ResumeInstanceResponse {
            success: false,
            error: Some(format!("Resume could not be queued: {error}")),
            rejection: None,
        }),
    }
}

/// Request to retry a failed instance from a specific 1-based step number.
#[derive(Debug, Clone)]
pub struct RetryInstanceRequest {
    /// Owning tenant ID.
    pub tenant_id: String,
    /// Instance ID to retry.
    pub instance_id: String,
    /// 1-based step number from which the run will re-execute.
    pub from_step: i32,
    /// Step IDs at or after `from_step` to archive and clear.
    pub target_step_ids: Vec<String>,
    /// Scope-qualified `(step_id, loop_path)` targets at or after `from_step`
    /// to disambiguate duplicate `step_id`s across root and `Split`/`While` subgraphs.
    pub target_step_scopes: Vec<runtara_core::persistence::RetryStepTarget>,
    /// Precomputed `SetState` `operation_id`s at or after `from_step`.
    pub state_operation_ids: Vec<String>,
    /// Records the run keeps under keys of its own, to clear beside those:
    /// empty unless its workflow was compiled to a module.
    pub record_targets: Vec<runtara_core::persistence::RetryRecordTarget>,
}

/// Outcome of [`handle_retry_instance`].
#[derive(Debug, Clone)]
pub enum RetryInstanceOutcome {
    /// Failed instance state was truncated and relaunch queued cleanly.
    Enqueued(runtara_core::persistence::RetryPrepareOutcome),
    /// Instance does not exist or belongs to another tenant.
    NotFound,
    /// Instance is not in `failed` state.
    NotFailed {
        /// Actual stored status string.
        status: String,
    },
    /// Requested `from_step` is invalid.
    InvalidStep(String),
    /// Retry could not be scheduled (e.g. missing image binding or single-instance conflict).
    Conflict(String),
}

/// Archive failed step attempts, truncate checkpoints/events/state from
/// `from_step` onward, and enqueue `LaunchKind::Resume` on the same instance.
#[instrument(skip(state, request), fields(instance_id = %request.instance_id, from_step = request.from_step))]
pub async fn handle_retry_instance(
    state: &EnvironmentHandlerState,
    request: RetryInstanceRequest,
) -> Result<RetryInstanceOutcome> {
    if request.from_step < 1 {
        return Ok(RetryInstanceOutcome::InvalidStep(
            "fromStep must be >= 1".to_string(),
        ));
    }

    let Some((status, owner_tenant)) =
        db::instance_identity(&state.pool, &request.instance_id).await?
    else {
        return Ok(RetryInstanceOutcome::NotFound);
    };
    if owner_tenant != request.tenant_id {
        return Ok(RetryInstanceOutcome::NotFound);
    }
    if status != "failed" {
        return Ok(RetryInstanceOutcome::NotFailed { status });
    }

    let image_id = match InstanceRepository::new(state.pool.clone())
        .image_binding(&request.instance_id)
        .await?
    {
        Some(binding) => binding.image_id,
        None => {
            return Ok(RetryInstanceOutcome::Conflict(
                "Instance has no associated image".to_string(),
            ));
        }
    };

    let plan = runtara_core::persistence::RetryTruncationPlan {
        from_step: request.from_step,
        target_step_ids: request.target_step_ids,
        target_step_scopes: request.target_step_scopes,
        state_operation_ids: request.state_operation_ids,
        record_targets: request.record_targets,
        retried_at: Utc::now(),
    };
    let vocabulary = crate::step_vocabulary::workflow_steps();
    let prepared = match state
        .persistence
        .prepare_retry_from_step(&request.tenant_id, &request.instance_id, &plan, vocabulary)
        .await
    {
        Ok(outcome) => outcome,
        Err(runtara_core::error::CoreError::InstanceNotFound { .. }) => {
            return Ok(RetryInstanceOutcome::NotFound);
        }
        Err(runtara_core::error::CoreError::InvalidInstanceState { actual, .. }) => {
            return Ok(RetryInstanceOutcome::NotFailed { status: actual });
        }
        Err(runtara_core::error::CoreError::ValidationError { message, .. }) => {
            return Ok(RetryInstanceOutcome::InvalidStep(message));
        }
        Err(e) => return Err(e.into()),
    };

    let repository = LaunchRepository::new(state.pool.clone());
    for released in repository
        .reconcile_released_instance(&request.instance_id)
        .await
        .map_err(|error| {
            crate::error::Error::Other(format!("Failed to reconcile parked launch: {error}"))
        })?
    {
        state
            .lifecycle_observers
            .notify_released(&released, "reconciled");
    }
    let enqueue = EnqueueRequest::immediate(
        uuid::Uuid::new_v4().to_string(),
        request.instance_id.clone(),
        request.tenant_id,
        image_id,
        LaunchKind::Resume,
        DEFAULT_LAUNCH_QUEUE_TIMEOUT,
    );
    match repository.enqueue(enqueue).await {
        Ok(EnqueueOutcome::Enqueued(_)) | Ok(EnqueueOutcome::Existing(_)) => {
            state.launch_notifier.notify_one();
            Ok(RetryInstanceOutcome::Enqueued(prepared))
        }
        Ok(EnqueueOutcome::SingleInstanceActive) => Ok(RetryInstanceOutcome::Conflict(
            "Retry deferred because this single-instance workflow already has active work"
                .to_string(),
        )),
        Err(error) => Err(crate::error::Error::Other(format!(
            "Retry could not be queued: {error}"
        ))),
    }
}

// ============================================================================
// Container Monitor
// ============================================================================

/// Spawn a background task that monitors the container and processes output when done.
///
/// This function should be called after launching an instance to monitor its lifecycle
/// and process output when the container finishes. The timeout is enforced here - if the
/// container runs longer than the specified timeout, it will be killed.
///
/// ## Structure
///
/// The body is a `tokio::select!` over two futures:
/// - `runner.wait_for_exit(...)` — runner-specific exit detection (the embedded
///   runner awaits its run task; the default impl polls).
/// - `tokio::time::sleep_until(...)` — the timeout deadline.
///
/// Each runner's `wait_for_exit` impl is cancel-safe, so dropping it when the
/// timeout branch fires is sound.
///
/// ## Exit branch
///
/// When the process exits, we:
/// 1. Collect metrics and stderr (`runner.collect_result`).
/// 2. Persist them best-effort.
/// 3. Persist an exit intent against the exact launch and physical handle.
/// 4. Under its ownership locks, preserve accepted Core outcomes or record the
///    crash/drain fallback. Retain and retry the intent on storage failure.
/// 5. Remove the registration only after Core cleanup commits. Restart recovery
///    consumes the same intent if the monitor itself is lost.
///
/// ## Timeout branch
///
/// We stop the runner, mark the instance failed with `termination_reason="timeout"`,
/// and clean up the registry. Metrics/stderr are deliberately NOT collected here
/// — the previous implementation did not collect them on timeout either, and
/// doing so now would race with `runner.stop`.
async fn release_launch_after_monitor(
    pool: &PgPool,
    persistence: &dyn Persistence,
    launch_id: &str,
    instance_id: &str,
    lifecycle_observers: &LaunchLifecycleObservers,
) {
    let instance = match persistence.get_instance_meta(instance_id).await {
        Ok(Some(instance)) => instance,
        Ok(None) => {
            warn!(
                launch_id,
                instance_id, "Launched instance disappeared before queue reconciliation"
            );
            return;
        }
        Err(error) => {
            warn!(launch_id, instance_id, error = %error, "Could not read instance after runner exit for queue reconciliation");
            return;
        }
    };
    let repository = LaunchRepository::new(pool.clone());
    let result = match instance.status {
        CoreInstanceStatus::Suspended => repository
            .mark_suspended(launch_id)
            .await
            .map(|launch| launch.map(|launch| (launch, "suspended"))),
        CoreInstanceStatus::Completed => repository
            .mark_terminal(launch_id, LaunchState::Completed, None)
            .await
            .map(|launch| launch.map(|launch| (launch, "completed"))),
        CoreInstanceStatus::Failed => repository
            .mark_terminal(launch_id, LaunchState::Failed, instance.error.as_deref())
            .await
            .map(|launch| launch.map(|launch| (launch, "failed"))),
        CoreInstanceStatus::Cancelled => repository
            .mark_terminal(launch_id, LaunchState::Cancelled, None)
            .await
            .map(|launch| launch.map(|launch| (launch, "cancelled"))),
        status => {
            debug!(
                launch_id,
                instance_id,
                ?status,
                "Launch monitor left nonterminal queue generation active"
            );
            return;
        }
    };

    match result {
        Ok(Some((launch, reason))) => lifecycle_observers.notify_released(&launch, reason),
        Ok(None) => {}
        Err(error) => warn!(
            launch_id,
            instance_id,
            error = %error,
            "Failed to reconcile queue generation after runner exit"
        ),
    }
}

/// Run one bounded cleanup step for a start-gate handoff that never opened.
///
/// Both failure modes are logged and neither aborts the caller: whatever is
/// left behind is reclaimed by durable expiry or restart recovery, which stay
/// authoritative precisely so this path can be best-effort. The two callers
/// carried the same twenty-five line `timeout` / three-way `match` between
/// them, differing only in these two messages.
async fn best_effort_start_gate_cleanup<T, E: std::fmt::Display>(
    instance_id: &str,
    launch_id: &str,
    failed: &'static str,
    timed_out: &'static str,
    step: impl std::future::Future<Output = std::result::Result<T, E>>,
) {
    match tokio::time::timeout(START_GATE_MONITOR_CLEANUP_TIMEOUT, step).await {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => warn!(
            instance_id = %instance_id,
            launch_id = %launch_id,
            error = %error,
            "{}", failed
        ),
        Err(_) => warn!(
            instance_id = %instance_id,
            launch_id = %launch_id,
            "{}", timed_out
        ),
    }
}

/// Kill and settle a guest that outlived its execution timeout.
///
/// Unlike the exit path there is nothing to collect: the process is still
/// running and is about to be stopped, so this writes the terminal status
/// itself rather than reading one the guest reported.
async fn settle_execution_timeout(
    pool: &PgPool,
    runner: &Arc<dyn Runner>,
    handle: &RunnerHandle,
    persistence: &Arc<dyn Persistence>,
    lifecycle_observers: &LaunchLifecycleObservers,
    instance_id: &str,
    timeout: Duration,
) {
    warn!(
        instance_id = %instance_id,
        timeout_secs = %timeout.as_secs(),
        "Execution timed out, killing container"
    );
    let _ = runner.stop(handle).await;

    match crate::observed_exit::settle_with_retry(
        pool,
        persistence.as_ref(),
        handle,
        crate::observed_exit::ObservedExit::timeout(),
        crate::observed_exit::Resources::default(),
    )
    .await
    {
        crate::observed_exit::Settled::NotOwned => return,
        crate::observed_exit::Settled::Released(launch, reason) => {
            lifecycle_observers.notify_released(&launch, reason);
            return;
        }
        crate::observed_exit::Settled::Owned => {}
    }

    release_launch_after_monitor(
        pool,
        persistence.as_ref(),
        &handle.launch_id,
        instance_id,
        lifecycle_observers,
    )
    .await;
}

/// Persist what the finished process left behind, and read back the status the
/// guest reported.
///
/// Ordering matters and is the reason this runs before the staleness check: a
/// monitor that has been superseded still holds the only copy of its own run's
/// diagnostics, so it writes them before discovering it is stale.
async fn record_exit_diagnostics(
    pool: &PgPool,
    runner: &Arc<dyn Runner>,
    handle: &RunnerHandle,
    instance_id: &str,
) -> (Option<String>, crate::observed_exit::Resources) {
    let (_output, stderr, metrics) = runner.collect_result(handle).await;
    // The measurements are stored as the run settles, in its transaction.
    let resources = crate::observed_exit::Resources {
        memory_peak_bytes: metrics.memory_peak_bytes,
        cpu_usage_usec: metrics.cpu_usage_usec,
    };

    // Store stderr via Persistence trait for debugging (even if instance succeeds via Core)
    if let Some(ref stderr_content) = stderr {
        if let Err(e) =
            crate::metrics::record_instance_stderr(pool, instance_id, stderr_content).await
        {
            warn!(
                instance_id = %instance_id,
                error = %e,
                "Failed to store container stderr"
            );
        } else {
            debug!(
                instance_id = %instance_id,
                stderr_len = stderr_content.len(),
                "Stored container stderr"
            );
        }
    }

    (stderr, resources)
}

/// Settle a guest that exited without reporting a terminal status.
///
/// Two very different situations reach here and the drain flag is what tells
/// them apart: during a drain this is the expected force-kill, and the instance
/// is parked for the wake scheduler to relaunch; otherwise the process died on
/// its own and the run is a crash.
fn observed_unreported_exit(
    drain: &DrainController,
    stderr: Option<&str>,
) -> crate::observed_exit::ObservedExit {
    let draining = drain.is_draining();
    let default_error = if draining {
        "Process terminated during graceful shutdown"
    } else {
        "Process terminated without SDK event"
    };

    // A crash with no terminal SDK event (e.g. a guest trap such as
    // the per-instance memory limit being exceeded) leaves its only
    // diagnostic in the per-run stderr, where the host writes
    // "workflow failed: <reason>". Fold that reason into the instance
    // `error` so the failure is visible in the API rather than the
    // generic "terminated without SDK event" — otherwise the step that
    // was in flight surfaces as running with a null error.
    let crash_error: String = match stderr.map(str::trim) {
        Some(reason) if !draining && !reason.is_empty() => {
            format!("{default_error}: {}", tail_chars(reason, 2000))
        }
        _ => default_error.to_string(),
    };

    crate::observed_exit::ObservedExit::unreported(draining, crash_error, stderr.map(str::to_owned))
}

/// What the monitor should do once a start gate has failed to open.
enum AfterFailedGate {
    /// The runner's confirmation won the marker race after all, so there is a
    /// live guest to watch.
    Watch,
    /// The handoff is settled, or has been left to durable recovery. Either
    /// way this monitor has nothing further to do.
    Done,
}

/// Terminalize a handoff whose runner never durably crossed the start gate.
///
/// Every failure here ends in `Done` rather than an error: the durable expiry
/// scan and restart recovery own anything this cannot finish, and a monitor
/// that pressed on regardless would be acting on a generation it no longer
/// owns. The one path back to `Watch` is the race where the confirmation
/// committed just as its response was lost — the marker is already cleared, so
/// there is a running guest and no terminal row to write.
async fn settle_failed_start_gate(
    pool: &PgPool,
    runner: &Arc<dyn Runner>,
    handle: &RunnerHandle,
    lifecycle_observers: &LaunchLifecycleObservers,
    instance_id: &str,
    attempt_count: i32,
) -> AfterFailedGate {
    warn!(
        instance_id = %instance_id,
        launch_id = %handle.launch_id,
        attempt_count,
        "Start gate did not permit guest execution; terminalizing exact handoff"
    );

    let repository = LaunchRepository::new(pool.clone());
    let terminal = match tokio::time::timeout(
        START_GATE_MONITOR_CLEANUP_TIMEOUT,
        repository.fail_unconfirmed_running(
            &handle.launch_id,
            attempt_count,
            "runner did not durably cross start gate",
        ),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => {
            warn!(
                instance_id = %instance_id,
                launch_id = %handle.launch_id,
                attempt_count,
                "Timed out terminalizing failed start-gate handoff; durable expiry will recover it"
            );
            return AfterFailedGate::Done;
        }
    };

    match terminal {
        // This monitor owns the generation: stop the runner and drop the
        // registry row before releasing admission.
        Ok(Some(failed)) => {
            best_effort_start_gate_cleanup(
                instance_id,
                &handle.launch_id,
                "Failed to stop runner after failed start-gate confirmation",
                "Timed out stopping failed start-gate runner; closed gate/lease recovery remains authoritative",
                runner.stop(handle),
            )
            .await;
            best_effort_start_gate_cleanup(
                instance_id,
                &handle.launch_id,
                "Could not remove failed start-gate runner registry row",
                "Timed out removing failed start-gate registry row; restart recovery will reconcile it",
                ContainerRegistry::new(pool.clone()).cleanup_handle(
                    instance_id,
                    &handle.launch_id,
                    &handle.handle_id,
                ),
            )
            .await;
            lifecycle_observers.notify_released(&failed, "start_gate_failed");
            AfterFailedGate::Done
        }
        // Nothing to terminalize. Either the confirmation beat us to the
        // marker — a live guest — or someone else already settled this.
        Ok(None) => match tokio::time::timeout(
            START_GATE_MONITOR_CLEANUP_TIMEOUT,
            repository.is_gate_confirmed(&handle.launch_id, attempt_count),
        )
        .await
        {
            Ok(Ok(true)) => {
                warn!(
                    instance_id = %instance_id,
                    launch_id = %handle.launch_id,
                    attempt_count,
                    "Start gate was confirmed while monitor observed its deadline"
                );
                AfterFailedGate::Watch
            }
            Ok(Ok(false)) => {
                debug!(
                    instance_id = %instance_id,
                    launch_id = %handle.launch_id,
                    attempt_count,
                    "Failed start-gate handoff was already recovered or terminalized"
                );
                AfterFailedGate::Done
            }
            Ok(Err(error)) => {
                warn!(
                    instance_id = %instance_id,
                    launch_id = %handle.launch_id,
                    attempt_count,
                    error = %error,
                    "Could not read failed start-gate handoff; retaining registry for recovery"
                );
                AfterFailedGate::Done
            }
            Err(_) => {
                warn!(
                    instance_id = %instance_id,
                    launch_id = %handle.launch_id,
                    attempt_count,
                    "Timed out reading failed start-gate handoff; retaining registry for durable recovery"
                );
                AfterFailedGate::Done
            }
        },
        Err(error) => {
            warn!(
                instance_id = %instance_id,
                launch_id = %handle.launch_id,
                attempt_count,
                error = %error,
                "Could not terminalize failed start-gate handoff; retaining registry for recovery"
            );
            AfterFailedGate::Done
        }
    }
}

#[allow(clippy::too_many_arguments)]
/// Spawn the generation-owned monitor for a runner handoff.
///
/// The monitor collects diagnostics, writes a crash/timeout fallback when the
/// guest did not report one, and reconciles the matching durable launch row
/// only after the Core lifecycle transition has committed.
pub fn spawn_container_monitor(
    pool: PgPool,
    runner: Arc<dyn Runner>,
    handle: RunnerHandle,
    persistence: Arc<dyn Persistence>,
    timeout: Duration,
    drain: DrainController,
    lifecycle_observers: LaunchLifecycleObservers,
    // A durable dispatcher installs the monitor before it opens this gate.
    // The active execution timeout begins only once guest execution is
    // allowed; a closed gate is bounded by its separate handoff lease. The
    // durable attempt fences cleanup when a recovered launch reuses its id.
    start_gate: Option<(StartGate, i32)>,
    execution_lease: Option<crate::execution_lease::ExecutionLease>,
) {
    let instance_id = handle.instance_id.clone();

    let lease_runner = runner.clone();
    let lease_handle = handle.clone();
    let lease_pool = pool.clone();
    let lease_gate = start_gate.as_ref().map(|(gate, _)| gate.clone());
    let monitoring = async move {
        // Why the runner lost the run before its guest started, when it did.
        let mut lost_before_start = None;
        if let Some((gate, attempt_count)) = start_gate {
            // Matched exhaustively rather than tested for `Opened`: a variant
            // added later must not silently join the failure set.
            let next = match gate.wait_for_runner_confirmation().await {
                StartGateOutcome::Opened => AfterFailedGate::Watch,
                StartGateOutcome::Cancelled
                | StartGateOutcome::TimedOut
                | StartGateOutcome::ConfirmationFailed => {
                    // A run its runner could not place (where it runs
                    // refused it for now, or was lost) never started, and is
                    // not a failed start: it is recovered like any lost run.
                    match runner.take_exit_report(&handle).await {
                        Some(crate::runner::RunExitReport::Lost { reason }) => {
                            lost_before_start = Some(reason);
                            AfterFailedGate::Watch
                        }
                        _ => {
                            settle_failed_start_gate(
                                &pool,
                                &runner,
                                &handle,
                                &lifecycle_observers,
                                &instance_id,
                                attempt_count,
                            )
                            .await
                        }
                    }
                }
            };
            if matches!(next, AfterFailedGate::Done) {
                return;
            }
        }

        // Brief initial delay to let the process start before we begin watching it.
        tokio::time::sleep(Duration::from_millis(50)).await;

        let poll_interval = Duration::from_millis(50);
        let sleep_until = tokio::time::Instant::now() + timeout;

        let wait_fut = runner.wait_for_exit(&handle, poll_interval);
        tokio::pin!(wait_fut);

        tokio::select! {
            _ = &mut wait_fut => {
                info!(
                    instance_id = %instance_id,
                    "Process terminated, checking Core status"
                );

                let (stderr, resources) = record_exit_diagnostics(
                    &pool,
                    &runner,
                    &handle,
                    &instance_id,
                )
                .await;

                // A run that exited to suspend but could not commit its park
                // is resumable, not crashed. A drain suspends it anyway.
                let report = match lost_before_start.take() {
                    Some(reason) => Some(crate::runner::RunExitReport::Lost { reason }),
                    None => runner.take_exit_report(&handle).await,
                };
                let intent = match report {
                    Some(crate::runner::RunExitReport::SuspendNotParked { error })
                        if !drain.is_draining() =>
                    {
                        crate::observed_exit::ObservedExit::unparked_suspend(error)
                    }
                    Some(crate::runner::RunExitReport::Lost { reason })
                        if !drain.is_draining() =>
                    {
                        crate::observed_exit::ObservedExit::lost(reason)
                    }
                    report => {
                        // A run without a stderr file says why it trapped
                        // through its exit report.
                        let trapped = match report {
                            Some(crate::runner::RunExitReport::Trapped { reason }) => {
                                Some(format!("workflow trapped: {reason}"))
                            }
                            _ => None,
                        };
                        observed_unreported_exit(&drain, stderr.as_deref().or(trapped.as_deref()))
                    }
                };
                // Retain the observed exit before Core cleanup. Both local retry
                // and restart recovery keep the exact physical ownership fence.
                let settled = crate::observed_exit::settle_with_retry(
                    &pool, persistence.as_ref(), &handle, intent, resources,
                ).await;
                if (resources.memory_peak_bytes.is_some() || resources.cpu_usage_usec.is_some())
                    && let Err(error) = crate::metrics::emit_resources(&pool, &instance_id).await
                {
                    debug!(instance_id = %instance_id, %error, "Could not report resource metrics");
                }
                match settled {
                    crate::observed_exit::Settled::NotOwned => {}
                    crate::observed_exit::Settled::Released(launch, reason) => {
                        lifecycle_observers.notify_released(&launch, reason);
                    }
                    crate::observed_exit::Settled::Owned => {
                        release_launch_after_monitor(
                            &pool, persistence.as_ref(), &handle.launch_id,
                            &instance_id, &lifecycle_observers,
                        ).await;
                    }
                }

            }
            _ = tokio::time::sleep_until(sleep_until) => {
                settle_execution_timeout(
                    &pool,
                    &runner,
                    &handle,
                    &persistence,
                    &lifecycle_observers,
                    &instance_id,
                    timeout,
                )
                .await;
            }
        }
    };
    runtara_store_postgres::tenant_scope::spawn(async move {
        tokio::pin!(monitoring);
        let Some(lease) = execution_lease else {
            monitoring.await;
            return;
        };
        tokio::select! {
            () = &mut monitoring => {}
            reason = lease.watch(&lease_pool, &lease_handle) => {
                warn!(instance_id = %lease_handle.instance_id, handle_id = %lease_handle.handle_id, reason,
                    "Stopping physical execution after ownership loss");
                if let Err(error) = lease_runner.stop(&lease_handle).await {
                    error!(%error, "Failed to stop execution after ownership loss");
                }
                if let Some(gate) = lease_gate {
                    gate.cancel();
                }
                // The normal monitor still owns actual-exit observation,
                // terminal fallback and exact-handle resource release.
                monitoring.await;
            }
        }
    });
}

// ============================================================================
// Reads and signals
//
// These used to live inside `http_server.rs`, each one implemented directly in
// its axum route. That left the transport owning real behaviour — database
// queries, tenant isolation, the on-signal waker — and made every one of them
// reachable only over a socket. They are plain async functions here for the
// same reason the lifecycle handlers above are: the HTTP layer should decode,
// call, and map, and nothing more.
//
// The response types report what the store holds — instants as instants, bodies
// as the bytes that were written. They used to be wire-shaped (`*_ms`
// timestamps, base64 bodies, `Serialize` with the absent fields skipped)
// because a socket used to carry them. Nothing has serialized them since
// environment became a library the server links, so they are plain structs:
// the one consumer reads their fields and builds its own types.
// ============================================================================

/// What happened to a lifecycle signal.
///
/// The refusals are outcomes rather than errors because each maps to a distinct
/// answer the caller can act on, and only the transport knows how to say so.
#[derive(Debug, PartialEq, Eq)]
pub enum SendSignalOutcome {
    /// The signal was stored for the instance to pick up.
    Delivered,
    /// No such instance.
    InstanceNotFound,
    /// The instance is past the point of accepting signals.
    NotSignalable {
        /// The status that refused it.
        status: String,
    },
    /// The signal type is not one of `cancel`, `pause`, `shutdown`.
    UnknownSignalType {
        /// What the caller asked for.
        signal_type: String,
    },
}

/// Send a lifecycle signal (`cancel`, `pause`, `shutdown`) to an instance.
///
/// `shutdown` is how a draining host asks a guest to checkpoint and exit so it
/// can be resumed after the restart. The drain that runs today,
/// [`crate::runtime::EnvironmentRuntime::drain`], writes that signal straight
/// through `Persistence` and never arrives here — which is how this handler
/// came to disagree with the rest of the crate about what a signal type is.
pub async fn handle_send_signal(
    state: &EnvironmentHandlerState,
    instance_id: &str,
    signal_type: &str,
    payload: Option<&[u8]>,
) -> Result<SendSignalOutcome> {
    let Some(instance) = state.persistence.get_instance_meta(instance_id).await? else {
        return Ok(SendSignalOutcome::InstanceNotFound);
    };

    if !matches!(
        instance.status,
        CoreInstanceStatus::Running | CoreInstanceStatus::Suspended | CoreInstanceStatus::Pending
    ) {
        return Ok(SendSignalOutcome::NotSignalable {
            status: crate::core_types::status_name(instance.status).to_owned(),
        });
    }

    // Decoded with the storage layer's own parser rather than a match here, so
    // the set this accepts is by construction the set the column can hold. The
    // local match had drifted from it: it never admitted `shutdown`, though
    // `signal_type_to_str` writes it, the column holds it and `runtime_host`
    // decodes it. Environment's drain writes directly through Persistence,
    // so that path did not expose the handler's missing shutdown support.
    let Ok(signal_type) = runtara_store_postgres::encoding::signal_type_from_str(signal_type)
    else {
        return Ok(SendSignalOutcome::UnknownSignalType {
            signal_type: signal_type.to_string(),
        });
    };

    state
        .persistence
        .insert_signal(instance_id, signal_type, payload.unwrap_or_default())
        .await?;

    if signal_type == runtara_core::domain::SignalType::Cancel {
        for cancelled in state
            .persistence
            .cancel_suspended_instances(Some(instance_id), 1)
            .await?
        {
            state.lifecycle_observers.notify_instance_released(
                cancelled.tenant_id,
                cancelled.instance_id,
                "cancelled",
            );
        }
    }
    if signal_type == runtara_core::domain::SignalType::Pause {
        // Decision D4: a parked (waiting) run pauses now instead of at a
        // checkpoint it would reach only after its wait ends. A run locked by
        // a concurrent transition keeps the command for the recovery pass.
        state
            .persistence
            .pause_suspended_instances(Some(instance_id), 1)
            .await?;
    }
    Ok(SendSignalOutcome::Delivered)
}

/// What a pause request did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PauseInstanceOutcome {
    /// A parked run paused at once (decision D4).
    Applied,
    /// A running or launching run pauses at its next checkpoint.
    Requested,
    /// The run was already explicitly paused.
    Unchanged,
    /// The run finished; nothing changed.
    NotPausable {
        /// Its terminal status.
        status: String,
    },
    /// No such instance.
    InstanceNotFound,
}

/// Whether a stored instance is explicitly paused: suspended with neither a
/// suspension reason nor a wake ([`crate::control_reads::is_explicitly_paused`]).
async fn explicitly_paused(
    state: &EnvironmentHandlerState,
    instance_id: &str,
) -> Result<Option<(CoreInstanceStatus, bool)>> {
    Ok(state
        .persistence
        .get_instance(instance_id)
        .await?
        .map(|instance| {
            let wake_reason = instance
                .wake_reason
                .map(runtara_store_postgres::encoding::wake_reason_to_str);
            (
                instance.status,
                crate::control_reads::is_explicitly_paused(
                    instance.status,
                    instance.termination_reason.as_deref(),
                    wake_reason,
                ),
            )
        }))
}

/// Pause an instance and report what happened. A parked run pauses at once
/// (decision D4), in the public API and in control alike; a running one is
/// asked to pause at its next checkpoint.
#[instrument(skip(state))]
pub async fn handle_pause_instance(
    state: &EnvironmentHandlerState,
    instance_id: &str,
) -> Result<PauseInstanceOutcome> {
    let Some((status, paused)) = explicitly_paused(state, instance_id).await? else {
        return Ok(PauseInstanceOutcome::InstanceNotFound);
    };
    if status.is_terminal() {
        return Ok(PauseInstanceOutcome::NotPausable {
            status: crate::core_types::status_name(status).to_owned(),
        });
    }
    if paused {
        return Ok(PauseInstanceOutcome::Unchanged);
    }
    match handle_send_signal(state, instance_id, "pause", None).await? {
        SendSignalOutcome::Delivered => {}
        SendSignalOutcome::InstanceNotFound => {
            return Ok(PauseInstanceOutcome::InstanceNotFound);
        }
        SendSignalOutcome::NotSignalable { status } => {
            return Ok(PauseInstanceOutcome::NotPausable { status });
        }
        SendSignalOutcome::UnknownSignalType { signal_type } => {
            return Err(crate::error::Error::Other(format!(
                "pause is not a known signal type: {signal_type}"
            )));
        }
    }
    Ok(match explicitly_paused(state, instance_id).await? {
        Some((_, true)) => PauseInstanceOutcome::Applied,
        Some((status, false)) if status.is_terminal() => PauseInstanceOutcome::NotPausable {
            status: crate::core_types::status_name(status).to_owned(),
        },
        Some((_, false)) => PauseInstanceOutcome::Requested,
        None => PauseInstanceOutcome::InstanceNotFound,
    })
}

/// What happened to a custom signal.
#[derive(Debug, PartialEq, Eq)]
pub enum SendCustomSignalOutcome {
    /// The signal was stored, and a parked instance woken if one was waiting.
    Delivered {
        /// Identity of the retained value written by this request.
        signal_id: String,
    },
    /// No such instance.
    InstanceNotFound,
}

/// Send a custom (workflow-defined) signal addressed to one checkpoint: a
/// durability key, the key of the wait that reads it.
pub async fn handle_send_custom_signal(
    state: &EnvironmentHandlerState,
    instance_id: &str,
    checkpoint_id: &str,
    payload: Option<&[u8]>,
) -> Result<SendCustomSignalOutcome> {
    if state
        .persistence
        .get_instance_meta(instance_id)
        .await?
        .is_none()
    {
        return Ok(SendCustomSignalOutcome::InstanceNotFound);
    }

    if checkpoint_id.is_empty() {
        return Err(crate::error::Error::InvalidRequest(
            "checkpoint_id is required".to_string(),
        ));
    }
    // A signal is addressed to a durability key, the wait's: anything else
    // names no place a run waits at.
    if let Err(why) = runtara_durable_keys::parse(checkpoint_id) {
        return Err(crate::error::Error::InvalidRequest(format!(
            "checkpoint_id `{checkpoint_id}` is not a durability key: {why}"
        )));
    }

    let signal_id = state
        .persistence
        .put_custom_signal(instance_id, checkpoint_id, payload.unwrap_or_default())
        .await?;

    wake_suspended_on_signal(state.persistence.as_ref(), instance_id).await;
    Ok(SendCustomSignalOutcome::Delivered { signal_id })
}

/// On-signal waker (store-freeing Wait): a Wait compiled with the store-freeing
/// gate parks as `status='suspended'` with `sleep_until` = its timeout deadline
/// (or NULL when the wait has no timeout). The wake scheduler only relaunches on
/// a due `sleep_until`, so a custom signal for such an instance must stamp
/// `sleep_until=now` to relaunch it BEFORE the timeout (or at all, when there is
/// no timeout). The instance replays, re-polls the now-present signal
/// (non-destructive read), and proceeds.
///
/// No-op unless the instance is currently `suspended` AND was parked by an
/// on-signal wait (`termination_reason = 'waiting_signal'`, stamped by
/// `park_invoke_suspend`). `status='suspended'` alone is NOT sufficient: in
/// the default (blocking) configuration every suspended row is a
/// pause/breakpoint/shutdown ack whose pause signal was already consumed —
/// stamping `sleep_until` on those would relaunch a replay that runs PAST the
/// pause, silently auto-resuming a paused instance on any custom signal.
pub async fn wake_suspended_on_signal(persistence: &dyn Persistence, instance_id: &str) {
    match persistence.schedule_signal_wake(instance_id).await {
        Ok(true) => info!(instance_id, "Woke suspended instance for a custom signal"),
        Ok(false) => {}
        Err(error) => warn!(instance_id, %error, "Could not conditionally wake signal waiter"),
    }
}

/// Checkpoint summary.
#[derive(Debug)]
pub struct CheckpointSummary {
    /// Checkpoint id.
    pub checkpoint_id: String,
    /// Owning instance.
    pub instance_id: String,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Size of the stored state.
    pub data_size_bytes: u64,
}

/// Filters for [`handle_list_checkpoints`].
#[derive(Debug, Default)]
pub struct ListCheckpointsParams {
    /// Restrict to one checkpoint id.
    pub checkpoint_id: Option<String>,
    /// Lower bound on creation time.
    pub created_after: Option<chrono::DateTime<chrono::Utc>>,
    /// Upper bound on creation time.
    pub created_before: Option<chrono::DateTime<chrono::Utc>>,
    /// Page size.
    pub limit: i64,
    /// Page offset.
    pub offset: i64,
}

/// A page of checkpoints plus the unpaged total.
#[derive(Debug)]
pub struct ListCheckpointsResult {
    /// The page.
    pub checkpoints: Vec<CheckpointSummary>,
    /// Total matching the filter.
    pub total_count: i64,
}

/// List an instance's checkpoints.
pub async fn handle_list_checkpoints(
    state: &EnvironmentHandlerState,
    instance_id: &str,
    params: &ListCheckpointsParams,
) -> Result<ListCheckpointsResult> {
    let checkpoints = state
        .persistence
        .list_checkpoints(
            instance_id,
            params.checkpoint_id.as_deref(),
            params.limit,
            params.offset,
            params.created_after,
            params.created_before,
        )
        .await?;

    let total_count = state
        .persistence
        .count_checkpoints(
            instance_id,
            params.checkpoint_id.as_deref(),
            params.created_after,
            params.created_before,
        )
        .await
        .unwrap_or(0);

    Ok(ListCheckpointsResult {
        checkpoints: checkpoints
            .into_iter()
            .map(|cp| CheckpointSummary {
                checkpoint_id: cp.checkpoint_id,
                instance_id: cp.instance_id,
                created_at: cp.created_at,
                data_size_bytes: cp.state.len() as u64,
            })
            .collect(),
        total_count,
    })
}

/// Event summary.
#[derive(Debug)]
pub struct EventSummary {
    /// Row id.
    pub id: i64,
    /// Owning instance.
    pub instance_id: String,
    /// Event type.
    pub event_type: String,
    /// Checkpoint the event belongs to, when it has one.
    pub checkpoint_id: Option<String>,
    /// Payload bytes exactly as the emitter wrote them.
    pub payload: Option<Vec<u8>>,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Event subtype.
    pub subtype: Option<String>,
}

/// A page of events plus the unpaged total.
#[derive(Debug)]
pub struct ListEventsResult {
    /// The page.
    pub events: Vec<EventSummary>,
    /// Total matching the filter.
    pub total_count: i64,
}

/// List an instance's events.
pub async fn handle_list_events(
    state: &EnvironmentHandlerState,
    instance_id: &str,
    filter: &runtara_core::persistence::ListEventsFilter,
    limit: i64,
    offset: i64,
) -> Result<ListEventsResult> {
    let events = state
        .persistence
        .list_events(instance_id, filter, limit, offset)
        .await?;

    let total_count = state
        .persistence
        .count_events(instance_id, filter)
        .await
        .unwrap_or(0);

    Ok(ListEventsResult {
        events: events
            .into_iter()
            .map(|ev| EventSummary {
                id: ev.id.unwrap_or(0),
                instance_id: ev.instance_id,
                event_type: crate::core_types::event_name(ev.event_type).to_owned(),
                checkpoint_id: ev.checkpoint_id,
                payload: ev.payload,
                created_at: ev.created_at,
                subtype: ev.subtype,
            })
            .collect(),
        total_count,
    })
}

/// Step summary.
#[derive(Debug)]
pub struct StepSummary {
    /// Step id.
    pub step_id: String,
    /// Human-readable step name.
    pub step_name: Option<String>,
    /// Step type.
    pub step_type: String,
    /// Whether the step is still open, closed cleanly, or closed failing.
    pub status: PairedRecordStatus,
    /// Start time.
    pub started_at: DateTime<Utc>,
    /// Completion time.
    pub completed_at: Option<DateTime<Utc>>,
    /// Wall-clock duration.
    pub duration_ms: Option<i64>,
    /// Real launch/settle wall-clock (epoch ms) of a parallel branch's async
    /// work — present only for concurrent steps, so the timeline/replay render
    /// the true overlapping interval instead of the sequential assemble cascade.
    pub launched_at_ms: Option<i64>,
    /// See [`Self::launched_at_ms`].
    pub settled_at_ms: Option<i64>,
    /// Resolved step inputs.
    pub inputs: Option<Value>,
    /// Step outputs.
    pub outputs: Option<Value>,
    /// Failure detail.
    pub error: Option<Value>,
    /// Scope this step ran in.
    pub scope_id: Option<String>,
    /// Enclosing scope.
    pub parent_scope_id: Option<String>,
}

/// A page of step summaries plus the unpaged total.
#[derive(Debug)]
pub struct ListStepSummariesResult {
    /// The page.
    pub steps: Vec<StepSummary>,
    /// Total matching the filter.
    pub total_count: i64,
}

/// List an instance's per-step summaries.
pub async fn handle_list_step_summaries(
    state: &EnvironmentHandlerState,
    instance_id: &str,
    filter: &runtara_core::persistence::ListPairedRecordsFilter,
    limit: i64,
    offset: i64,
) -> Result<ListStepSummariesResult> {
    if instance_id.is_empty() {
        return Err(crate::error::Error::InvalidRequest(
            "instance_id is required".to_string(),
        ));
    }

    // Steps are this crate's concept, so this is where the kernel is told what
    // the guest's step events are called.
    let vocabulary = crate::step_vocabulary::workflow_steps();

    let steps = state
        .persistence
        .list_paired_records(instance_id, vocabulary, filter, limit, offset)
        .await?;

    let total_count = state
        .persistence
        .count_paired_records(instance_id, vocabulary, filter)
        .await
        .unwrap_or(0);

    Ok(ListStepSummariesResult {
        steps: steps
            .into_iter()
            .map(|step| StepSummary {
                status: step.status,
                step_id: step.correlation_id,
                step_name: step.label,
                step_type: step.kind,
                started_at: step.started_at,
                completed_at: step.completed_at,
                duration_ms: step.duration_ms,
                launched_at_ms: step.launched_at_ms,
                settled_at_ms: step.settled_at_ms,
                inputs: step.inputs,
                outputs: step.outputs,
                error: step.error,
                scope_id: step.scope_id,
                parent_scope_id: step.parent_scope_id,
            })
            .collect(),
        total_count,
    })
}

/// List archived step attempts preserved across manual retries for an instance.
pub async fn handle_list_step_attempts(
    state: &EnvironmentHandlerState,
    tenant_id: &str,
    instance_id: &str,
) -> Result<Vec<runtara_core::persistence::StepAttemptRecord>> {
    if instance_id.is_empty() {
        return Err(crate::error::Error::InvalidRequest(
            "instance_id is required".to_string(),
        ));
    }
    state
        .persistence
        .list_step_attempts(tenant_id, instance_id)
        .await
        .map_err(Into::into)
}

/// One scope in an ancestry chain.
#[derive(Debug)]
pub struct ScopeInfo {
    /// Scope id.
    pub scope_id: String,
    /// Enclosing scope, absent at the root.
    pub parent_scope_id: Option<String>,
    /// Step that opened the scope.
    pub step_id: String,
    /// Human-readable step name.
    pub step_name: Option<String>,
    /// Step type.
    pub step_type: String,
    /// Iteration index, for scopes opened per-iteration.
    pub index: Option<u32>,
    /// Creation time.
    pub created_at: DateTime<Utc>,
}

/// Walk a scope's ancestry, innermost first.
///
/// Reconstructed from `scope_enter` events rather than stored directly. A scope
/// whose enter event is missing ends the walk instead of failing it — a partial
/// chain is more useful than none, and a truncated ancestry is what the caller
/// would have to handle anyway for an instance still running.
pub async fn handle_get_scope_ancestors(
    state: &EnvironmentHandlerState,
    instance_id: &str,
    scope_id: &str,
) -> Result<Vec<ScopeInfo>> {
    use runtara_core::persistence::{EventSortOrder, ListEventsFilter};

    if instance_id.is_empty() || scope_id.is_empty() {
        return Err(crate::error::Error::InvalidRequest(
            "instance_id and scope_id are required".to_string(),
        ));
    }

    let filter = ListEventsFilter {
        event_type: Some(runtara_core::domain::EventType::Custom),
        subtype: Some("scope_enter".to_string()),
        created_after: None,
        created_before: None,
        payload_contains: None,
        scope_id: None,
        parent_scope_id: None,
        root_scopes_only: false,
        sort_order: EventSortOrder::Asc,
    };

    let events = state
        .persistence
        .list_events(instance_id, &filter, 10000, 0)
        .await?;

    let mut scope_map: std::collections::HashMap<String, ScopeInfo> =
        std::collections::HashMap::new();

    for event in events {
        let Some(payload) = &event.payload else {
            continue;
        };
        let Ok(payload_json) = serde_json::from_slice::<Value>(payload) else {
            continue;
        };
        let Some(sid) = payload_json.get("scope_id").and_then(|v| v.as_str()) else {
            continue;
        };

        scope_map.insert(
            sid.to_string(),
            ScopeInfo {
                scope_id: sid.to_string(),
                parent_scope_id: payload_json
                    .get("parent_scope_id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                step_id: payload_json
                    .get("step_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                step_name: payload_json
                    .get("step_name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                step_type: payload_json
                    .get("step_type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                index: payload_json
                    .get("index")
                    .and_then(|v| v.as_u64())
                    .map(|i| i as u32),
                created_at: event.created_at,
            },
        );
    }

    let mut ancestors = Vec::new();
    let mut current = Some(scope_id.to_string());

    while let Some(sid) = current {
        // `remove` rather than `get`: a payload that names itself (or a cycle
        // through several scopes) would otherwise loop forever.
        if let Some(info) = scope_map.remove(&sid) {
            current = info.parent_scope_id.clone();
            ancestors.push(info);
        } else {
            break;
        }
    }

    Ok(ancestors)
}

/// Options for tenant metrics aggregation.
#[derive(Debug, Clone)]
pub struct TenantMetricsOptions {
    /// Tenant ID.
    pub tenant_id: String,
    /// Start of time range.
    pub start_time: DateTime<Utc>,
    /// End of time range.
    pub end_time: DateTime<Utc>,
    /// Bucket width in seconds.
    ///
    /// A plain number rather than an enum: the aggregation query only ever needs
    /// the width, and the named granularities callers speak in (`hourly`,
    /// `daily`) belong at the API boundary that has to parse them.
    pub bucket_seconds: u32,
}

/// Widest bucket count the aggregation query may be asked to build.
///
/// Mirrors `runtara_server`'s limit of the same name. Kept as its own constant
/// rather than shared because this crate does not depend on that one, and the
/// bound is a property of the query living here.
pub const MAX_METRIC_BUCKETS: i64 = 1_000;

/// Buckets a width produces over `[start, end]`, matching the query's spine.
///
/// The query floors the first bucket down to a multiple of the width, so a
/// range that starts mid-bucket still yields the partial bucket containing it.
/// Counting any other way would let a request slip past the cap and then build
/// more rows than the cap allows.
fn bucket_count(
    bucket_seconds: u32,
    start: chrono::DateTime<chrono::Utc>,
    end: chrono::DateTime<chrono::Utc>,
) -> i64 {
    let width = i64::from(bucket_seconds.max(1));
    let aligned_start = start.timestamp().div_euclid(width) * width;
    ((end.timestamp() - aligned_start).max(0) / width) + 1
}

/// One bucket of tenant execution metrics.
#[derive(Debug)]
pub struct MetricsBucket {
    /// Bucket start.
    pub bucket_time: DateTime<Utc>,
    /// Invocations started in the bucket.
    pub invocation_count: i64,
    /// Invocations that completed successfully.
    pub success_count: i64,
    /// Invocations that failed.
    pub failure_count: i64,
    /// Invocations that were cancelled.
    pub cancelled_count: i64,
    /// Mean duration.
    pub avg_duration_ms: Option<f64>,
    /// Fastest duration.
    pub min_duration_ms: Option<f64>,
    /// Slowest duration.
    pub max_duration_ms: Option<f64>,
    /// Mean peak memory.
    pub avg_memory_bytes: Option<i64>,
    /// Highest peak memory.
    pub max_memory_bytes: Option<i64>,
    /// Successes as a percentage of terminal invocations.
    pub success_rate_percent: Option<f64>,
}

/// Read a tenant's execution metrics, bucketed.
///
/// The success rate is computed over *terminal* invocations only, so runs still
/// in flight neither count against it nor inflate it; a bucket with nothing
/// terminal yet reports `None` rather than 0%.
pub async fn handle_get_tenant_metrics(
    state: &EnvironmentHandlerState,
    options: &TenantMetricsOptions,
) -> Result<Vec<MetricsBucket>> {
    if options.tenant_id.is_empty() {
        return Err(crate::error::Error::InvalidRequest(
            "tenant_id is required".to_string(),
        ));
    }

    // Checked here as well as at the HTTP boundary because this crate is a
    // library and that boundary is not its only door. A zero width divides by
    // zero in the query, and an unbounded bucket count turns the empty-bucket
    // spine into the dominant cost of the whole aggregation.
    if options.bucket_seconds == 0 {
        return Err(crate::error::Error::InvalidRequest(
            "bucket_seconds must be at least 1".to_string(),
        ));
    }
    let buckets = bucket_count(options.bucket_seconds, options.start_time, options.end_time);
    if buckets > MAX_METRIC_BUCKETS {
        return Err(crate::error::Error::InvalidRequest(format!(
            "a {}s bucket width over this range would produce {} buckets; the maximum is {}",
            options.bucket_seconds, buckets, MAX_METRIC_BUCKETS
        )));
    }

    let bucket_rows = db::get_tenant_metrics(
        &state.pool,
        &options.tenant_id,
        options.start_time,
        options.end_time,
        options.bucket_seconds,
    )
    .await?;

    Ok(bucket_rows
        .into_iter()
        .map(|row| {
            let terminal_count = row.success_count + row.failure_count + row.cancelled_count;
            MetricsBucket {
                bucket_time: row.bucket_time,
                invocation_count: row.invocation_count,
                success_count: row.success_count,
                failure_count: row.failure_count,
                cancelled_count: row.cancelled_count,
                avg_duration_ms: row.avg_duration_ms,
                min_duration_ms: row.min_duration_ms,
                max_duration_ms: row.max_duration_ms,
                avg_memory_bytes: row.avg_memory_bytes.map(|v| v as i64),
                max_memory_bytes: row.max_memory_bytes,
                success_rate_percent: (terminal_count > 0)
                    .then(|| (row.success_count as f64 / terminal_count as f64) * 100.0),
            }
        })
        .collect())
}

/// Identity and metadata for an uploaded image.
#[derive(Debug)]
pub struct StoreImageParams {
    /// Owning tenant.
    pub tenant_id: String,
    /// Image name; unique per tenant, and re-uploading the same name replaces
    /// the artifact in place rather than creating a second row.
    pub name: String,
    /// Optional description.
    pub description: Option<String>,
    /// Free-form metadata.
    pub metadata: Option<Value>,
}

/// Why an image upload could not be stored.
///
/// Split by stage rather than collapsed into one error because the caller is
/// told something different by each: a name-claim or register failure is the
/// registry's, an I/O failure is the volume's.
#[derive(Debug)]
pub enum StoreImageError {
    /// Claiming an existing image name failed.
    Lookup(String),
    /// Creating the image directory or writing the artifact failed.
    Io(String),
    /// Writing the image row failed.
    Register(String),
    /// The metadata does not record the uploaded binary's checksum.
    Invalid(String),
}

impl std::fmt::Display for StoreImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Lookup(message)
            | Self::Io(message)
            | Self::Register(message)
            | Self::Invalid(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for StoreImageError {}

/// Store an uploaded image artifact and register (or replace) its row.
///
/// The name claim comes first so all concurrent writers resolve the same
/// image ID. The bytes go to the artifact store under their digest, which a
/// reader sees whole or not at all, and the row records that digest.
pub async fn handle_store_image(
    state: &EnvironmentHandlerState,
    params: StoreImageParams,
    binary: &[u8],
) -> std::result::Result<String, StoreImageError> {
    let digest = runtara_artifact_store::Digest::of(binary);
    handle_store_image_digested(state, params, binary, digest).await
}

/// [`handle_store_image`] of `binary` whose digest the caller computed
/// (`digest` must be [`runtara_artifact_store::Digest::of`] it), so it is
/// hashed once on its way in.
pub async fn handle_store_image_digested(
    state: &EnvironmentHandlerState,
    params: StoreImageParams,
    binary: &[u8],
    digest: runtara_artifact_store::Digest,
) -> std::result::Result<String, StoreImageError> {
    // Every image records the checksum of its exact bytes, which durable
    // preparation compares to what it reads before running them.
    let actual = digest.as_str().to_owned();
    let recorded = params
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.pointer("/workflow/binaryChecksum"))
        .and_then(Value::as_str);
    if recorded != Some(actual.as_str()) {
        return Err(StoreImageError::Invalid(format!(
            "image metadata must record the binary's checksum at workflow.binaryChecksum \
             ({actual}), got {recorded:?}"
        )));
    }

    let image_registry = ImageRegistry::new(state.pool.clone());
    let candidate_image_id = uuid::Uuid::new_v4().to_string();
    let name_claim = image_registry
        .claim_name(&params.tenant_id, &params.name, &candidate_image_id)
        .await
        .map_err(|e| StoreImageError::Lookup(format!("Failed to claim image name: {e}")))?;
    let image_id = name_claim.image_id;

    let mut builder = ImageBuilder::new(&params.tenant_id, &params.name).image_id(&image_id);
    if let Some(desc) = &params.description {
        builder = builder.description(desc);
    }
    if let Some(meta) = params.metadata {
        builder = builder.metadata(meta);
    }

    let image = builder.build();

    if let Err(e) = image_registry
        .register_digested(&image, binary, digest, state.artifacts.as_ref())
        .await
    {
        return Err(StoreImageError::Register(format!(
            "Failed to register image: {}",
            e
        )));
    }

    info!(
        image_id = %image_id,
        claimed_new_name = name_claim.created,
        bytes = binary.len(),
        "Streaming image registration complete"
    );
    Ok(image_id)
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "db-integration-tests")]
    use crate::test_support;
    #[cfg(feature = "db-integration-tests")]
    use runtara_core::persistence::CompleteInstanceParams;

    /// A suspended instance with the given `termination_reason` marker.
    #[cfg(feature = "db-integration-tests")]
    async fn suspended_instance(marker: Option<&str>) -> (Arc<dyn Persistence>, String) {
        let (persistence, instance_id) = test_support::running_instance("waker").await;
        let mut params =
            CompleteInstanceParams::new(&instance_id, CoreInstanceStatus::Suspended).if_running();
        if let Some(marker) = marker {
            params = params.with_termination(marker, None);
        }
        persistence
            .complete_instance(params)
            .await
            .expect("suspend");
        (persistence, instance_id)
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn waker_ignores_a_pause_shaped_suspend() {
        // A pause/breakpoint ack parks `suspended` with NO wake marker and its
        // pause signal already consumed — a custom signal must NOT relaunch it
        // (the replay would run straight past the pause).
        let (persistence, instance_id) = suspended_instance(None).await;
        wake_suspended_on_signal(persistence.as_ref(), &instance_id).await;

        let inst = persistence
            .get_instance(&instance_id)
            .await
            .expect("get")
            .expect("instance exists");
        assert_eq!(inst.status, CoreInstanceStatus::Suspended);
        assert!(
            inst.sleep_until.is_none(),
            "a custom signal must never schedule a wake for a paused instance"
        );
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn waker_stamps_sleep_for_an_on_signal_park() {
        let (persistence, instance_id) =
            suspended_instance(Some(crate::runner::embedded::WAITING_SIGNAL_TERMINATION)).await;
        wake_suspended_on_signal(persistence.as_ref(), &instance_id).await;

        let inst = persistence
            .get_instance(&instance_id)
            .await
            .expect("get")
            .expect("instance exists");
        assert_eq!(inst.status, CoreInstanceStatus::Suspended);
        assert!(
            inst.sleep_until.is_some(),
            "an on-signal park must be scheduled for relaunch when its signal arrives"
        );
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn waker_ignores_a_timed_sleep_park() {
        // A store-freeing durable Delay parks with the `sleeping` marker and a
        // deadline; a custom signal must not fast-forward it.
        let (persistence, instance_id) = suspended_instance(Some("sleeping")).await;
        wake_suspended_on_signal(persistence.as_ref(), &instance_id).await;

        let inst = persistence
            .get_instance(&instance_id)
            .await
            .expect("get")
            .expect("instance exists");
        assert!(
            inst.sleep_until.is_none(),
            "a timed sleep is scheduler-woken at its deadline, not signal-woken"
        );
    }

    use super::*;
    use crate::image_registry::Image;
    use chrono::Utc;
    use serde_json::json;

    /// Handler state whose reads and writes all land in memory.
    ///
    /// `handle_send_signal` only ever touches `persistence`, so the pool is
    /// built lazily and never connected — the signal path needs no database.
    fn in_memory_state() -> (
        EnvironmentHandlerState,
        Arc<runtara_core::persistence::memory::InMemoryPersistence>,
    ) {
        let persistence = Arc::new(runtara_core::persistence::memory::InMemoryPersistence::new());
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgresql://localhost:1/unused")
            .expect("a lazy pool never connects");
        let state = EnvironmentHandlerState::new(
            pool,
            persistence.clone(),
            Arc::new(crate::runner::MockRunner::new()),
            std::env::temp_dir(),
        );
        (state, persistence)
    }

    /// Every signal the storage layer can encode must also be one this handler
    /// accepts.
    ///
    /// `shutdown` is the one that regressed: the handler used to match only
    /// `cancel` and `pause`, rejecting shutdown requests through this handler.
    /// Environment's drain bypasses the handler and writes through Persistence,
    /// so retain explicit coverage of shutdown delivery here.
    #[tokio::test]
    async fn every_storable_signal_type_is_accepted() {
        use runtara_core::domain::SignalType;

        for signal_type in [SignalType::Cancel, SignalType::Pause, SignalType::Shutdown] {
            let name = runtara_store_postgres::encoding::signal_type_to_str(signal_type);
            let (state, persistence) = in_memory_state();
            let instance_id = format!("signal-{name}");
            persistence
                .register_instance(&instance_id, "tenant-1")
                .await
                .expect("register");
            persistence
                .update_instance_status(&instance_id, CoreInstanceStatus::Running, None)
                .await
                .expect("mark running");

            let outcome = handle_send_signal(&state, &instance_id, name, None)
                .await
                .expect("signal send must not error");

            assert_eq!(
                outcome,
                SendSignalOutcome::Delivered,
                "`{name}` is a signal the column can hold, so the handler must take it"
            );

            let stored = persistence
                .get_pending_signal(&instance_id)
                .await
                .expect("read back the signal")
                .expect("a delivered signal is pending");
            assert_eq!(stored.signal_type, signal_type, "stored as sent: {name}");
        }
    }

    /// A name the column cannot hold is still refused, rather than everything
    /// being waved through now that the parse is shared.
    #[tokio::test]
    async fn an_unstorable_signal_type_is_still_refused() {
        let (state, persistence) = in_memory_state();
        persistence
            .register_instance("signal-bogus", "tenant-1")
            .await
            .expect("register");
        persistence
            .update_instance_status("signal-bogus", CoreInstanceStatus::Running, None)
            .await
            .expect("mark running");

        let outcome = handle_send_signal(&state, "signal-bogus", "detonate", None)
            .await
            .expect("an unknown name is an outcome, not an error");

        assert_eq!(
            outcome,
            SendSignalOutcome::UnknownSignalType {
                signal_type: "detonate".to_string(),
            }
        );
    }

    #[tokio::test]
    async fn handle_pause_instance_accepts_pending_run() {
        use runtara_core::domain::SignalType;

        let (state, persistence) = in_memory_state();
        let instance_id = "pause-pending-1";
        persistence
            .register_instance(instance_id, "tenant-1")
            .await
            .expect("register");

        let outcome = handle_pause_instance(&state, instance_id)
            .await
            .expect("pausing a pending instance must not error");
        assert_eq!(outcome, PauseInstanceOutcome::Requested);

        let stored = persistence
            .get_pending_signal(instance_id)
            .await
            .expect("read back the signal")
            .expect("a pause signal is pending");
        assert_eq!(stored.signal_type, SignalType::Pause);
    }

    /// A custom signal payload must reach the store byte for byte.
    ///
    /// The path used to run the bytes through `String::from_utf8_lossy` and
    /// back, so any byte sequence that is not valid UTF-8 was silently
    /// rewritten to U+FFFD on the way through.
    #[tokio::test]
    async fn a_custom_signal_payload_is_stored_byte_for_byte() {
        let (state, persistence) = in_memory_state();
        persistence
            .register_instance("signal-bytes", "tenant-1")
            .await
            .expect("register");

        // Lone continuation bytes and an interior NUL: not valid UTF-8, so
        // `from_utf8_lossy` would substitute replacement characters here.
        let payload: Vec<u8> = vec![0xff, 0xfe, 0x00, 0x01, 0x80, b'{'];
        assert!(
            std::str::from_utf8(&payload).is_err(),
            "the fixture must be invalid UTF-8 or it proves nothing"
        );

        let outcome = handle_send_custom_signal(&state, "signal-bytes", "cp-1", Some(&payload))
            .await
            .expect("send custom signal");
        assert!(
            matches!(outcome, SendCustomSignalOutcome::Delivered { .. }),
            "{outcome:?}"
        );

        let stored = persistence
            .get_custom_signal("signal-bytes", "cp-1")
            .await
            .expect("read back")
            .expect("a sent signal is retained");
        assert_eq!(
            stored.payload.as_deref(),
            Some(payload.as_slice()),
            "the payload must arrive as it was sent, not as lossy UTF-8"
        );

        assert_eq!(
            handle_send_custom_signal(&state, "no-such-instance", "cp-1", Some(&payload))
                .await
                .expect("a missing instance is an outcome, not an error"),
            SendCustomSignalOutcome::InstanceNotFound
        );
    }

    /// An instant a handler reports must be the instant the store holds,
    /// down to the microsecond Postgres actually keeps.
    ///
    /// These fields used to cross as `created_at_ms: i64` built with
    /// `timestamp_millis()`, so every timestamp the server read had been
    /// silently rounded down to the millisecond. Nothing asserted on it, so
    /// nothing caught it. A time carrying microseconds is the cheapest way to
    /// pin that the truncation is gone and does not come back.
    #[tokio::test]
    async fn instants_survive_the_handler_without_losing_precision() {
        use chrono::TimeZone;
        use runtara_core::domain::EventType;
        use runtara_core::persistence::{EventRecord, ListEventsFilter};

        let (state, persistence) = in_memory_state();
        // 123_456_000 ns = 123.456 ms. Anything below the millisecond is what
        // the old `timestamp_millis()` hop discarded.
        let precise = Utc
            .timestamp_opt(1_700_000_000, 123_456_000)
            .single()
            .expect("a representable instant");
        assert_ne!(
            precise.timestamp_subsec_micros() % 1_000,
            0,
            "the fixture must carry sub-millisecond detail or it proves nothing"
        );

        persistence
            .insert_event(&EventRecord {
                id: None,
                instance_id: "precision-1".to_string(),
                event_type: EventType::Custom,
                checkpoint_id: None,
                payload: None,
                created_at: precise,
                subtype: None,
            })
            .await
            .expect("insert event");

        let page = handle_list_events(&state, "precision-1", &ListEventsFilter::default(), 10, 0)
            .await
            .expect("list events");

        assert_eq!(page.events.len(), 1);
        assert_eq!(
            page.events[0].created_at, precise,
            "the handler must report the stored instant, not a rounded copy"
        );
    }

    /// A stored body crosses as the bytes that were written, whatever they are.
    ///
    /// Bodies used to be base64-encoded here and decoded again by the server
    /// with `serde_json::from_slice(..).ok()`, so anything that was not JSON
    /// arrived as `None` — the same answer as "there was no body". Environment
    /// stores opaque bytes and has no business deciding they are JSON; whether
    /// they parse is the reader's question to ask, and now it can.
    #[tokio::test]
    async fn a_body_that_is_not_json_still_crosses_intact() {
        use runtara_core::domain::EventType;
        use runtara_core::persistence::{EventRecord, ListEventsFilter};

        let (state, persistence) = in_memory_state();
        let raw: Vec<u8> = vec![0x00, 0xff, b'n', b'o', b't', 0x80, b'{'];
        assert!(
            serde_json::from_slice::<serde_json::Value>(&raw).is_err(),
            "the fixture must not be JSON or it proves nothing"
        );

        persistence
            .insert_event(&EventRecord {
                id: None,
                instance_id: "opaque-1".to_string(),
                event_type: EventType::Custom,
                checkpoint_id: None,
                payload: Some(raw.clone()),
                created_at: Utc::now(),
                subtype: None,
            })
            .await
            .expect("insert event");

        let page = handle_list_events(&state, "opaque-1", &ListEventsFilter::default(), 10, 0)
            .await
            .expect("list events");

        assert_eq!(page.events.len(), 1);
        assert_eq!(
            page.events[0].payload.as_deref(),
            Some(raw.as_slice()),
            "the handler must hand back the bytes it was given"
        );
    }

    fn make_image(metadata: Option<serde_json::Value>) -> Image {
        Image {
            image_id: "img-1".to_string(),
            tenant_id: "tenant-1".to_string(),
            name: "test-image".to_string(),
            description: None,
            binary_digest: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            metadata,
        }
    }

    #[test]
    fn enrich_input_merges_default_variables() {
        let input = json!({"data": {"key": "value"}});
        let image = make_image(Some(json!({
            "variables": {"color": "red", "size": 42}
        })));

        let result = enrich_input_for_storage(input, &image);

        assert_eq!(result["variables"]["color"], "red");
        assert_eq!(result["variables"]["size"], 42);
        assert_eq!(result["data"]["key"], "value");
    }

    #[test]
    fn enrich_input_flattens_legacy_declaration_metadata() {
        let input = json!({"data": {}});
        let image = make_image(Some(json!({
            "variables": {
                "color": {"type": "string", "value": "red"},
                "limits": {"type": "object", "value": {"max": 5}, "description": "d"}
            }
        })));

        let result = enrich_input_for_storage(input, &image);

        assert_eq!(result["variables"]["color"], "red");
        assert_eq!(result["variables"]["limits"], json!({"max": 5}));
    }

    #[test]
    fn enrich_input_keeps_values_format_metadata_verbatim() {
        let input = json!({"data": {}});
        let image = make_image(Some(json!({
            "variables": {"shape": {"type": "circle", "value": 3}},
            "variablesFormat": "values"
        })));

        let result = enrich_input_for_storage(input, &image);

        assert_eq!(
            result["variables"]["shape"],
            json!({"type": "circle", "value": 3})
        );
    }

    #[test]
    fn enrich_input_does_not_override_explicit_variables() {
        let input = json!({
            "data": {},
            "variables": {"color": "blue"}
        });
        let image = make_image(Some(json!({
            "variables": {"color": "red", "size": 42}
        })));

        let result = enrich_input_for_storage(input, &image);

        assert_eq!(result["variables"]["color"], "blue");
        assert_eq!(result["variables"]["size"], 42);
    }

    #[test]
    fn enrich_input_strips_system_variables() {
        let input = json!({
            "data": {},
            "variables": {
                "user_var": "keep",
                "_workflow_id": "should-be-removed",
                "_scope_id": "should-be-removed",
                "_cache_key_prefix": "should-be-removed",
                "_loop_indices": [0, 1],
                "_parent_workflow_id": "should-be-removed"
            }
        });
        let image = make_image(None);

        let result = enrich_input_for_storage(input, &image);

        let vars = result["variables"].as_object().unwrap();
        assert_eq!(vars.len(), 1);
        assert_eq!(vars["user_var"], "keep");
    }

    #[test]
    fn enrich_input_no_metadata() {
        let input = json!({"data": {"x": 1}});
        let image = make_image(None);

        let result = enrich_input_for_storage(input, &image);

        assert_eq!(result["data"]["x"], 1);
    }

    #[test]
    fn enrich_input_empty_input_with_defaults() {
        let input = json!({});
        let image = make_image(Some(json!({
            "variables": {"name": "default_name", "count": 10}
        })));

        let result = enrich_input_for_storage(input, &image);

        assert_eq!(result["variables"]["name"], "default_name");
        assert_eq!(result["variables"]["count"], 10);
    }

    #[test]
    fn enrich_input_filters_system_vars_from_defaults() {
        let input = json!({});
        let image = make_image(Some(json!({
            "variables": {"user_var": "ok", "_internal": "hidden"}
        })));

        let result = enrich_input_for_storage(input, &image);

        let vars = result["variables"].as_object().unwrap();
        assert_eq!(vars.len(), 1);
        assert_eq!(vars["user_var"], "ok");
    }
}

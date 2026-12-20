//! Runtime Client
//!
//! The server's view of workflow execution: start, stop, signal, and read back
//! instances, events and step summaries.
//!
//! runtara-environment runs in this process, so every call below reaches it
//! through [`EnvironmentClient`] as a direct function call. There is no socket
//! and nothing to connect to — a `RuntimeClient` exists exactly when the
//! embedded runtime does.

use std::sync::Arc;

use crate::environment_client::{EnvironmentClient, EnvironmentError};
use crate::runtime_types::{ListInstancesOptions, StartInstanceOptions};
use runtara_environment::execution_timeout::{ExecutionTimeoutPolicy, ExecutionTimeoutSeconds};
use runtara_environment::handlers::EnvironmentHandlerState;
use runtara_environment::launch_queue::SINGLE_INSTANCE_LAUNCH_ENV;
use serde_json::Value;

// Re-export types from the SDK for use by other modules
pub use crate::runtime_types::{
    InstanceInfo, InstanceStatus, InstanceSummary, ListInstancesResult, TerminationReason,
};

use thiserror::Error;
use tracing::{debug, info, warn};

use crate::observability::trace_context;

/// Default cooperative grace before a stop is forced.
pub const DEFAULT_STOP_GRACE_SECONDS: u32 = 5;
/// Longest grace a stop accepts.
pub const MAX_STOP_GRACE_SECONDS: u32 = 3600;

fn map_run_query_error(error: EnvironmentError) -> RuntimeError {
    match error {
        EnvironmentError::Environment(runtara_environment::error::Error::InvalidRequest(msg)) => {
            RuntimeError::InvalidRequest(msg)
        }
        EnvironmentError::Environment(runtara_environment::error::Error::Busy(msg)) => {
            RuntimeError::Busy(msg)
        }
        EnvironmentError::Environment(runtara_environment::error::Error::Timeout(msg)) => {
            RuntimeError::QueryTimeout(msg)
        }
        other => RuntimeError::SdkError(other.to_string()),
    }
}

/// Errors that can occur when interacting with the runtime
#[derive(Debug, Error, serde::Serialize, serde::Deserialize)]
pub enum RuntimeError {
    #[error("Connection failed: {0}")]
    ConnectionFailed(String),

    #[error("Instance start failed: {0}")]
    StartFailed(String),

    #[error("Image not found: {0}")]
    ImageNotFound(String),

    #[error("single-instance workflow already has active work")]
    SingleInstanceActive,

    /// The workflow refuses this run for its label.
    #[error("{0}")]
    LabelRefused(String),

    /// The workflow requires a run label.
    #[error("{0}")]
    LabelRequired(String),

    #[error("Instance not found: {0}")]
    InstanceNotFound(String),

    #[error("Execution failed: {0}")]
    ExecutionFailed(String),

    #[error("Timeout waiting for instance completion")]
    Timeout,

    /// The caller's request was invalid (e.g., an invalid run query).
    #[error("Invalid request: {0}")]
    InvalidRequest(String),

    /// The runtime refused work because a concurrency limit is full.
    #[error("{0}")]
    Busy(String),

    /// A database query exceeded its time limit.
    #[error("{0}")]
    QueryTimeout(String),

    #[error("SDK error: {0}")]
    SdkError(String),

    #[error("Invalid execution timeout: {0}")]
    InvalidExecutionTimeout(String),
}

/// Result of a workflow execution
#[derive(Debug, Clone)]
pub struct ExecutionOutput {
    pub success: bool,
    pub output: Option<Value>,
    pub error: Option<String>,
    /// Raw stderr output from the container (for debugging/logging).
    /// Separate from `error` to allow products to decide whether to show it to users.
    pub stderr: Option<String>,
    pub duration_ms: Option<u64>,
    /// Peak memory usage during execution (in bytes)
    pub memory_peak_bytes: Option<u64>,
    /// Total CPU time consumed (in microseconds)
    pub cpu_usage_usec: Option<u64>,
}

/// Result of submitting an instance start to runtara-environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartInstanceOutcome {
    pub instance_id: String,
    /// `true` when Environment had already accepted this idempotency key and
    /// deliberately did not launch another process.
    pub deduplicated: bool,
}

/// Terminal outcome of [`RuntimeClient::poll_until_terminal`]. Distinct from
/// [`ExecutionOutput`] (which collapses `Cancelled` into `success: false`) because callers
/// here need to tell "failed" and "cancelled" apart to emit the right product-analytics event.
#[derive(Debug)]
pub enum TerminalOutcome {
    Completed(ExecutionOutput),
    Failed(ExecutionOutput),
    Cancelled(ExecutionOutput),
    /// The instance was killed for exceeding its configured execution timeout (or missed
    /// heartbeats) — reported as `InstanceStatus::Failed` with `termination_reason` set to
    /// `Timeout`/`HeartbeatTimeout`. Distinct from a generic `Failed` so callers can tell
    /// "the platform cut this off" apart from "the workflow itself errored".
    TimedOut(ExecutionOutput),
    /// `max_wait` elapsed before the instance reached a terminal state. The instance is left
    /// running — this is an *observation* timeout, not an execution timeout.
    GaveUp,
    /// The instance parked durably: a `Delay`, or a `WaitForSignal` with no signal yet. It is
    /// not running and holds no runtime state; it resumes when its deadline passes or its
    /// signal arrives, which may be days away, or never.
    ///
    /// This ends the *observation*, not the run. Polling on would cost one query every
    /// `poll_interval` for the whole of `max_wait` per parked instance — with a 2 s interval
    /// and a 24 h cap that is ~43,000 queries each, and it is the dominant load on the
    /// database once parked instances accumulate. It also buys nothing: waking relaunches the
    /// instance as a fresh execution, which is observed on its own.
    Suspended,
}

/// Configuration for the runtime client.
///
/// It deliberately contains the same policy that Environment receives at
/// startup. A server must not choose one timeout while saving a workflow and a
/// different one after that workflow wakes.
#[derive(Debug, Clone)]
pub struct RuntimeClientConfig {
    /// The bounded active-execution timeout policy.
    pub execution_timeout_policy: ExecutionTimeoutPolicy,
}

impl RuntimeClientConfig {
    /// Build a client configuration from the already-validated process policy.
    pub const fn new(execution_timeout_policy: ExecutionTimeoutPolicy) -> Self {
        Self {
            execution_timeout_policy,
        }
    }
}

/// Client for executing workflows on the embedded runtara-environment.
pub struct RuntimeClient {
    client: EnvironmentClient,
    config: RuntimeClientConfig,
}

/// Decide what an observed [`InstanceInfo`] means for [`RuntimeClient::poll_until_terminal`].
///
/// `Some(outcome)` ends the observation; `None` means "poll again". Split out of the poll loop
/// so the classification — in particular that a `Suspended` instance ends observation rather
/// than being polled for the rest of `max_wait` — is testable without a live environment.
fn classify_observed_status(info: InstanceInfo) -> Option<TerminalOutcome> {
    let duration_ms = info.started_at.and_then(|start| {
        info.finished_at
            .map(|end| (end - start).num_milliseconds() as u64)
    });

    match info.status {
        InstanceStatus::Completed => Some(TerminalOutcome::Completed(ExecutionOutput {
            success: true,
            output: info.output,
            error: None,
            stderr: info.stderr,
            duration_ms,
            memory_peak_bytes: info.memory_peak_bytes,
            cpu_usage_usec: info.cpu_usage_usec,
        })),
        InstanceStatus::Failed => {
            let output = ExecutionOutput {
                success: false,
                output: info.output,
                error: info.error,
                stderr: info.stderr,
                duration_ms,
                memory_peak_bytes: info.memory_peak_bytes,
                cpu_usage_usec: info.cpu_usage_usec,
            };
            Some(match info.termination_reason {
                Some(TerminationReason::Timeout | TerminationReason::HeartbeatTimeout) => {
                    TerminalOutcome::TimedOut(output)
                }
                _ => TerminalOutcome::Failed(output),
            })
        }
        InstanceStatus::Cancelled => Some(TerminalOutcome::Cancelled(ExecutionOutput {
            success: false,
            output: info.output,
            error: info
                .error
                .or_else(|| Some("Instance was cancelled".to_string())),
            stderr: info.stderr,
            duration_ms,
            memory_peak_bytes: info.memory_peak_bytes,
            cpu_usage_usec: info.cpu_usage_usec,
        })),
        // Durably parked — stop observing. See `TerminalOutcome::Suspended`.
        InstanceStatus::Suspended => Some(TerminalOutcome::Suspended),
        // Still in progress, keep waiting.
        InstanceStatus::Pending | InstanceStatus::Running => None,
        InstanceStatus::Unknown => {
            warn!(
                instance_id = %info.instance_id,
                "Instance status unknown, continuing to wait"
            );
            None
        }
    }
}

/// Operation ids with this prefix are control's own; no public submission
/// path (signals, report actions, sessions, channels) may use them.
pub const CONTROL_OPERATION_PREFIX: &str = "control:";

/// Whether a caller-supplied operation id falls in control's reserved space.
pub fn is_reserved_operation_id(operation: &str) -> bool {
    operation.starts_with(CONTROL_OPERATION_PREFIX)
}

fn refuse_reserved_operation(
    operation: &str,
) -> runtara_core::persistence::inputs::InputResult<()> {
    if is_reserved_operation_id(operation) {
        return Err(runtara_core::persistence::inputs::InputError::InvalidRequest);
    }
    Ok(())
}

fn control_operation_only(operation: &str) -> runtara_core::persistence::inputs::InputResult<()> {
    if !is_reserved_operation_id(operation) {
        return Err(runtara_core::persistence::inputs::InputError::InvalidRequest);
    }
    Ok(())
}

impl RuntimeClient {
    /// Complete tenant/workflow association set for managed request pagination.
    pub async fn workflow_input_instances(
        &self,
        tenant: &str,
        workflow: &str,
    ) -> runtara_core::persistence::inputs::InputResult<Vec<String>> {
        self.client.workflow_input_instances(tenant, workflow).await
    }

    /// Return authorized roots with actionable managed inputs in one batch.
    pub async fn instances_with_open_inputs(
        &self,
        tenant: &str,
        instances: &[String],
    ) -> runtara_core::persistence::inputs::InputResult<std::collections::BTreeSet<String>> {
        self.client
            .instances_with_open_inputs(tenant, instances)
            .await
    }

    /// Authoritative tenant-scoped request discovery.
    pub async fn list_input_requests(
        &self,
        tenant: &str,
        instances: &[String],
        offset: u64,
        limit: u32,
    ) -> runtara_core::persistence::inputs::InputResult<
        runtara_core::persistence::inputs::InputRequestPage,
    > {
        self.client
            .list_input_requests(tenant, instances, offset, limit)
            .await
    }

    /// Control's narrow, capped read of one run of `tenant`.
    pub async fn control_instance(
        &self,
        tenant: &str,
        instance_id: &str,
        output_cap: usize,
        error_cap: usize,
    ) -> Result<Option<runtara_environment::control_reads::ControlInstance>, RuntimeError> {
        self.client
            .control_instance(tenant, instance_id, output_cap, error_cap)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// Control's payload-free page of runs, plus the unpaged total.
    pub async fn control_instances(
        &self,
        options: &runtara_environment::instance_repository::ListInstancesOptions,
    ) -> Result<
        (
            Vec<runtara_environment::control_reads::ControlInstance>,
            i64,
        ),
        RuntimeError,
    > {
        self.client
            .control_instances(options)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// A run's lineage in `tenant`, itself first, then its ancestors.
    pub async fn control_lineage(
        &self,
        tenant: &str,
        instance_id: &str,
    ) -> Result<Vec<(String, Option<String>)>, RuntimeError> {
        self.client
            .control_lineage(tenant, instance_id)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// One page of a parent's launched, admitted and never-launched
    /// children, plus the total.
    #[allow(clippy::too_many_arguments)]
    pub async fn control_children(
        &self,
        tenant: &str,
        parent: &str,
        options: &runtara_environment::instance_repository::ListInstancesOptions,
        include_launched: bool,
        admitted: &[runtara_environment::control_reads::AdmittedChild],
        outcomes: &runtara_environment::control_reads::ChildOutcomes,
        order: runtara_environment::control_reads::ChildOrder,
    ) -> Result<(Vec<runtara_environment::control_reads::ControlChild>, i64), RuntimeError> {
        self.client
            .control_children(
                tenant,
                parent,
                options,
                include_launched,
                admitted,
                outcomes,
                order,
            )
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// Publish a never-launched child's outcome, fenced against its launch
    /// (the instance row wins).
    pub async fn publish_external_outcome(
        &self,
        outcome: &runtara_core::persistence::ExternalOutcome,
    ) -> Result<runtara_core::persistence::PublishOutcome, RuntimeError> {
        self.client
            .publish_external_outcome(outcome)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// A run's published state, `None` when it has none.
    pub async fn get_run_state(
        &self,
        tenant: &str,
        instance_id: &str,
    ) -> Result<Option<runtara_core::persistence::run_state::RunStateRecord>, RuntimeError> {
        self.client
            .get_run_state(tenant, instance_id)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// A never-launched child's published outcome, if any.
    pub async fn get_external_outcome(
        &self,
        tenant: &str,
        instance_id: &str,
    ) -> Result<Option<runtara_core::persistence::ExternalOutcomeRecord>, RuntimeError> {
        self.client
            .get_external_outcome(tenant, instance_id)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// Live children of `parent` with open managed inputs.
    pub async fn parent_input_instances(
        &self,
        tenant: &str,
        parent: &str,
    ) -> runtara_core::persistence::inputs::InputResult<Vec<String>> {
        self.client.parent_input_instances(tenant, parent).await
    }

    /// Retained request lookup for submission and receipt replay.
    pub async fn get_input_request(
        &self,
        tenant: &str,
        instance: &str,
        request: &str,
    ) -> runtara_core::persistence::inputs::InputResult<
        runtara_core::persistence::inputs::InputRequest,
    > {
        self.client
            .get_input_request(tenant, instance, request)
            .await
    }

    /// Cross-instance tenant-scoped lookup by `request_id`.
    pub async fn get_input_by_request_id(
        &self,
        tenant: &str,
        request: &str,
    ) -> runtara_core::persistence::inputs::InputResult<
        runtara_core::persistence::inputs::InputRequest,
    > {
        self.client.get_input_by_request_id(tenant, request).await
    }

    /// Look up a persisted batch submission receipt for `(tenant, operation_id)`.
    pub async fn get_input_batch_receipt(
        &self,
        tenant: &str,
        operation_id: &str,
    ) -> runtara_core::persistence::inputs::InputResult<
        Option<runtara_core::persistence::inputs::InputBatchReceipt>,
    > {
        self.client
            .get_input_batch_receipt(tenant, operation_id)
            .await
    }

    /// Save or verify a persisted batch submission receipt.
    pub async fn save_input_batch_receipt(
        &self,
        receipt: &runtara_core::persistence::inputs::InputBatchReceipt,
    ) -> runtara_core::persistence::inputs::InputResult<
        runtara_core::persistence::inputs::InputBatchReceipt,
    > {
        self.client.save_input_batch_receipt(receipt).await
    }

    /// Look up a single cross-workflow decision source row by `request_id`.
    pub async fn get_decision_source(
        &self,
        tenant: &str,
        request_id: &str,
    ) -> Result<Option<runtara_environment::operations::DecisionSourceRow>, RuntimeError> {
        self.client
            .get_decision_source(tenant, request_id)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// Look up a single cross-workflow decision source row scoped to `(instance_id, request_id)`.
    pub async fn get_decision_source_for_instance(
        &self,
        tenant: &str,
        instance_id: &str,
        request_id: &str,
    ) -> Result<Option<runtara_environment::operations::DecisionSourceRow>, RuntimeError> {
        self.client
            .get_decision_source_for_instance(tenant, instance_id, request_id)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// List open (or open + answered) decision source rows across all workflows in `tenant`.
    pub async fn list_decision_sources(
        &self,
        tenant: &str,
        include_answered: bool,
    ) -> Result<Vec<runtara_environment::operations::DecisionSourceRow>, RuntimeError> {
        self.client
            .list_decision_sources(tenant, include_answered)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// The decisions of one run in `tenant` that closed because the run ended.
    pub async fn list_terminated_decision_sources(
        &self,
        tenant: &str,
        instance_id: &str,
    ) -> Result<Vec<runtara_environment::operations::DecisionSourceRow>, RuntimeError> {
        self.client
            .list_terminated_decision_sources(tenant, instance_id)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// Submit through the same validated acceptance path for all transports.
    /// The `control:` operation prefix is reserved for control's own answers.
    pub async fn submit_input_response(
        &self,
        tenant: &str,
        instance: &str,
        request: &str,
        operation: &str,
        payload: &Value,
    ) -> runtara_core::persistence::inputs::InputResult<
        runtara_core::persistence::inputs::InputReceipt,
    > {
        refuse_reserved_operation(operation)?;
        self.client
            .submit_input_response(tenant, instance, request, operation, payload)
            .await
    }

    /// Attribute a direct response to the authenticated caller, atomically
    /// with acceptance. Idempotent retries retain the original attribution.
    pub async fn submit_authenticated_input_response(
        &self,
        auth: &crate::auth::AuthContext,
        instance: &str,
        request: &str,
        operation: &str,
        payload: &Value,
    ) -> runtara_core::persistence::inputs::InputResult<
        runtara_core::persistence::inputs::InputReceipt,
    > {
        self.submit_authenticated_input_response_with_note(
            auth, instance, request, operation, payload, None,
        )
        .await
    }

    /// Attribute a direct response to the authenticated caller, persisting `note`
    /// and actor attribution atomically with acceptance.
    pub async fn submit_authenticated_input_response_with_note(
        &self,
        auth: &crate::auth::AuthContext,
        instance: &str,
        request: &str,
        operation: &str,
        payload: &Value,
        note: Option<&str>,
    ) -> runtara_core::persistence::inputs::InputResult<
        runtara_core::persistence::inputs::InputReceipt,
    > {
        refuse_reserved_operation(operation)?;
        let context = runtara_core::persistence::inputs::InputAcceptanceContext::new(
            "user",
            &auth.user_id,
            &serde_json::json!({
                "tenantId": auth.org_id,
                "userId": auth.user_id,
                "name": auth.name,
                "email": auth.email,
            }),
            payload,
        )?;
        self.client
            .submit_contextual_input_response_with_note(
                &auth.org_id,
                instance,
                request,
                operation,
                payload,
                &context,
                note,
                Some(auth.user_id.clone()),
            )
            .await
    }

    /// Control's `send-signal`: replay of its own `control:` operation.
    pub(crate) async fn replay_control_input_response(
        &self,
        tenant: &str,
        instance: &str,
        request: &str,
        operation: &str,
        context: &runtara_core::persistence::inputs::InputAcceptanceContext,
    ) -> runtara_core::persistence::inputs::InputResult<
        Option<runtara_core::persistence::inputs::InputReceipt>,
    > {
        control_operation_only(operation)?;
        self.client
            .replay_contextual_input_response(tenant, instance, request, operation, context)
            .await
    }

    /// Control's `send-signal`: validated acceptance under its own
    /// `control:` operation and `InputAcceptanceContext("control", …)`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn submit_control_input_response(
        &self,
        tenant: &str,
        instance: &str,
        request: &str,
        operation: &str,
        payload: &serde_json::Value,
        context: &runtara_core::persistence::inputs::InputAcceptanceContext,
    ) -> runtara_core::persistence::inputs::InputResult<
        runtara_core::persistence::inputs::InputReceipt,
    > {
        control_operation_only(operation)?;
        self.client
            .submit_contextual_input_response(
                tenant, instance, request, operation, payload, context,
            )
            .await
    }

    /// Checks and moves of parked runs onto other versions of their
    /// workflows (`runtara_environment::run_upgrade`).
    pub fn run_upgrades(&self) -> runtara_environment::run_upgrade::RunUpgrades {
        self.client.run_upgrades()
    }

    /// Bulk upgrades of workflows' parked runs
    /// (`runtara_environment::run_upgrade_jobs`).
    pub fn run_upgrade_jobs(&self) -> runtara_environment::run_upgrade_jobs::RunUpgradeJobs {
        self.client.run_upgrade_jobs()
    }

    /// Create a client over the embedded environment's shared handler state.
    pub fn new(state: Arc<EnvironmentHandlerState>, config: RuntimeClientConfig) -> Self {
        Self {
            client: EnvironmentClient::new(state),
            config,
        }
    }

    /// Resolve an optional workflow timeout through the one process-wide
    /// policy. ExecutionEngine calls this before both sync and async starts so
    /// a stored definition cannot bypass a stricter deployment maximum.
    pub fn resolve_execution_timeout(
        &self,
        timeout: Option<ExecutionTimeoutSeconds>,
    ) -> Result<ExecutionTimeoutSeconds, RuntimeError> {
        self.config
            .execution_timeout_policy
            .resolve(timeout)
            .map_err(|error| RuntimeError::InvalidExecutionTimeout(error.to_string()))
    }

    /// Read the immutable permission set persisted on `instance_id` (`None` = unrestricted).
    pub(crate) async fn get_instance_permissions(
        &self,
        instance_id: &str,
    ) -> Result<Option<runtara_dsl::run_permissions::RunPermissions>, RuntimeError> {
        self.client
            .get_instance_permissions(instance_id)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// Start a workflow instance
    ///
    /// # Arguments
    /// * `image_id` - The compiled workflow image ID (UUID from runtara-environment)
    /// * `tenant_id` - The tenant identifier
    /// * `workflow_id` - The workflow identifier (for tracing context)
    /// * `instance_id` - Optional custom instance ID
    /// * `input` - Input data for the workflow
    /// * `timeout` - Optional validated active-execution deadline
    /// * `single_instance` - Enforce the durable workflow-wide launch lease
    ///
    /// # Returns
    /// The instance ID of the started workflow
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn start_instance(
        &self,
        image_id: &str,
        tenant_id: &str,
        workflow_id: &str,
        instance_id: Option<String>,
        run_label: Option<String>,
        parent: Option<runtara_core::persistence::ParentLink>,
        input: Option<Value>,
        timeout: Option<ExecutionTimeoutSeconds>,
        debug: bool,
        single_instance: bool,
        label_policy: crate::api::repositories::workflows::LabelPolicy,
        permissions: Option<runtara_dsl::run_permissions::RunPermissions>,
    ) -> Result<StartInstanceOutcome, RuntimeError> {
        let sdk = &self.client;

        let mut options = StartInstanceOptions::new(image_id, tenant_id);
        options.run_label = run_label;
        options.parent = parent;
        options.permissions = permissions.and_then(|p| p.into_narrowed());

        // Store instance_id for later use in env vars
        let actual_instance_id = if let Some(ref id) = instance_id {
            options = options.with_instance_id(id);
            id.clone()
        } else {
            // Generate a UUID if not provided (so we can pass it as env var)
            let generated_id = uuid::Uuid::new_v4().to_string();
            options = options.with_instance_id(&generated_id);
            generated_id
        };

        if let Some(inp) = input {
            options = options.with_input(inp);
        }

        // Always pass a timeout to Environment. It owns the same policy, but
        // resolving it here keeps the synchronous observer and the active
        // runner on exactly the same deadline.
        let effective_timeout = self.resolve_execution_timeout(timeout)?;
        options = options.with_timeout(effective_timeout.as_secs());

        // Pass OpenTelemetry configuration for distributed tracing (if enabled)
        if trace_context::is_otel_enabled() {
            // OTEL endpoint
            if let Ok(endpoint) = std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT") {
                options = options.with_env_var("OTEL_EXPORTER_OTLP_ENDPOINT", &endpoint);
            }

            // Service name (standard OTEL var, derived from workflow_id)
            options = options.with_env_var(
                "OTEL_SERVICE_NAME",
                format!("runtara-workflow-{}", workflow_id),
            );

            // Resource attributes - map vendor-specific vars (DD_*) to standard OTEL format
            if let Some(attrs) = trace_context::build_resource_attributes() {
                options = options.with_env_var("OTEL_RESOURCE_ATTRIBUTES", &attrs);
            }

            // W3C Trace Context (links workflow spans to parent)
            if let Some(traceparent) = trace_context::format_traceparent() {
                options = options.with_env_var("TRACEPARENT", &traceparent);
                debug!(traceparent = %traceparent, "Propagating trace context to workflow");
            }
        }

        // Workflow context (always pass these for correlation)
        options = options.with_env_var("WORKFLOW_ID", workflow_id);
        options = options.with_env_var("TENANT_ID", tenant_id);
        options = options.with_env_var("INSTANCE_ID", &actual_instance_id);

        // Server-side service URLs and tenant ID forwarded to the guest. These
        // were previously read by runners via env::var against the host process
        // environment (set by an unsafe env::set_var in server startup) —
        // passing them explicitly through StartInstanceOptions removes that
        // race-prone pattern and makes the workflow ABI typed.
        options = options.with_env_var("RUNTARA_TENANT_ID", tenant_id);

        // Debug mode (pause at breakpoints)
        if debug {
            options = options.with_env_var("DEBUG_MODE", "true");
        }
        if single_instance {
            options = options.with_env_var(SINGLE_INSTANCE_LAUNCH_ENV, "true");
        }
        // The workflow's label settings, from the definition the engine
        // approved; Environment consumes them before the guest sees its env.
        options.max_lifetime_seconds = label_policy.max_lifetime_seconds;
        if label_policy.concurrency != runtara_dsl::LabelConcurrency::Allow {
            options = options.with_env_var(
                runtara_environment::launch_queue::LABEL_CONCURRENCY_LAUNCH_ENV,
                label_policy.concurrency.as_str(),
            );
        }
        if label_policy.required {
            options = options.with_env_var(
                runtara_environment::launch_queue::LABEL_REQUIRED_LAUNCH_ENV,
                "true",
            );
        }
        if label_policy.carry_state {
            options = options.with_env_var(
                runtara_environment::launch_queue::CARRY_STATE_LAUNCH_ENV,
                "true",
            );
        }
        // Sent either way, so turning the setting off is recorded too.
        options = options.with_env_var(
            runtara_environment::launch_queue::KEEP_LATEST_LAUNCH_ENV,
            if label_policy.keep_latest {
                "true"
            } else {
                "false"
            },
        );

        let result = sdk.start_instance(options).await.map_err(|e| match e {
            EnvironmentError::ImageNotFound(message) => RuntimeError::ImageNotFound(message),
            EnvironmentError::SingleInstanceActive => RuntimeError::SingleInstanceActive,
            EnvironmentError::LabelRefused(reason) => RuntimeError::LabelRefused(reason),
            EnvironmentError::LabelRequired(reason) => RuntimeError::LabelRequired(reason),
            other => RuntimeError::StartFailed(other.to_string()),
        })?;

        if !result.success {
            return Err(RuntimeError::StartFailed(
                result.error.unwrap_or_else(|| "Unknown error".to_string()),
            ));
        }

        info!(
            instance_id = %result.instance_id,
            image_id = %image_id,
            workflow_id = %workflow_id,
            tenant_id = %tenant_id,
            deduplicated = result.deduplicated,
            "Instance start accepted"
        );

        Ok(StartInstanceOutcome {
            instance_id: result.instance_id,
            deduplicated: result.deduplicated,
        })
    }

    /// Get the status of a workflow instance
    pub async fn get_instance_status(
        &self,
        instance_id: &str,
    ) -> Result<InstanceStatus, RuntimeError> {
        let sdk = &self.client;

        let info = sdk
            .get_instance_status(instance_id)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))?;

        Ok(info.status)
    }

    /// Wait for a workflow instance to complete and return its output
    ///
    /// # Arguments
    /// * `instance_id` - The instance to wait for
    /// * `poll_interval_ms` - How often to check status (default 10ms)
    /// * `timeout` - Maximum time to wait (default from the shared policy)
    pub async fn wait_for_completion(
        &self,
        instance_id: &str,
        poll_interval_ms: Option<u64>,
        timeout: Option<ExecutionTimeoutSeconds>,
    ) -> Result<ExecutionOutput, RuntimeError> {
        let sdk = &self.client;

        let poll_interval = std::time::Duration::from_millis(poll_interval_ms.unwrap_or(10));
        let timeout = self.resolve_execution_timeout(timeout)?.as_duration();
        let start_time = std::time::Instant::now();

        loop {
            let info = sdk
                .get_instance_status(instance_id)
                .await
                .map_err(|e| RuntimeError::SdkError(e.to_string()))?;

            match info.status {
                InstanceStatus::Completed => {
                    let duration_ms = info.started_at.and_then(|start| {
                        info.finished_at
                            .map(|end| (end - start).num_milliseconds() as u64)
                    });

                    return Ok(ExecutionOutput {
                        success: true,
                        output: info.output,
                        error: None,
                        stderr: info.stderr,
                        duration_ms,
                        memory_peak_bytes: info.memory_peak_bytes,
                        cpu_usage_usec: info.cpu_usage_usec,
                    });
                }
                InstanceStatus::Failed => {
                    let duration_ms = info.started_at.and_then(|start| {
                        info.finished_at
                            .map(|end| (end - start).num_milliseconds() as u64)
                    });

                    return Ok(ExecutionOutput {
                        success: false,
                        output: info.output,
                        error: info.error,
                        stderr: info.stderr,
                        duration_ms,
                        memory_peak_bytes: info.memory_peak_bytes,
                        cpu_usage_usec: info.cpu_usage_usec,
                    });
                }
                InstanceStatus::Cancelled => {
                    return Ok(ExecutionOutput {
                        success: false,
                        output: None,
                        error: Some("Instance was cancelled".to_string()),
                        stderr: info.stderr,
                        duration_ms: None,
                        memory_peak_bytes: info.memory_peak_bytes,
                        cpu_usage_usec: info.cpu_usage_usec,
                    });
                }
                InstanceStatus::Pending | InstanceStatus::Running | InstanceStatus::Suspended => {
                    // Still in progress, continue waiting
                }
                InstanceStatus::Unknown => {
                    warn!(instance_id = %instance_id, "Instance status unknown, continuing to wait");
                }
            }

            if start_time.elapsed() > timeout {
                // Attempt to cancel the running instance
                warn!(
                    instance_id = %instance_id,
                    timeout_secs = timeout.as_secs(),
                    "Execution timed out, cancelling instance"
                );
                if let Err(e) = self.cancel_instance(instance_id).await {
                    warn!(
                        instance_id = %instance_id,
                        error = %e,
                        "Failed to cancel instance after timeout"
                    );
                }

                return Err(RuntimeError::Timeout);
            }

            tokio::time::sleep(poll_interval).await;
        }
    }

    /// Poll for a terminal instance status, purely to observe the outcome.
    ///
    /// Unlike [`wait_for_completion`](Self::wait_for_completion), this NEVER cancels the
    /// instance when `max_wait` elapses — it just stops watching. Detached/async executions are
    /// explicitly allowed to run long; a background analytics observer must not be the thing
    /// that kills one just because it took a while.
    pub async fn poll_until_terminal(
        &self,
        instance_id: &str,
        poll_interval: std::time::Duration,
        max_wait: std::time::Duration,
    ) -> Result<TerminalOutcome, RuntimeError> {
        let start = std::time::Instant::now();
        loop {
            let info = self.get_instance_info(instance_id).await?;
            if let Some(outcome) = classify_observed_status(info) {
                return Ok(outcome);
            }

            if start.elapsed() > max_wait {
                warn!(
                    instance_id = %instance_id,
                    max_wait_secs = max_wait.as_secs(),
                    "Gave up observing instance for product-analytics; instance left running"
                );
                return Ok(TerminalOutcome::GaveUp);
            }

            tokio::time::sleep(poll_interval).await;
        }
    }

    /// Request cooperative cancellation with the default whole-run abort grace.
    pub async fn stop_instance(&self, instance_id: &str) -> Result<(), RuntimeError> {
        self.stop_instance_with(
            instance_id,
            DEFAULT_STOP_GRACE_SECONDS,
            "Stopped by runtara-server",
        )
        .await
    }

    /// Request cooperative cancellation, forcing the stop after `grace_seconds`
    /// (0-3600). `reason` travels with the cancel command.
    pub async fn stop_instance_with(
        &self,
        instance_id: &str,
        grace_seconds: u32,
        reason: &str,
    ) -> Result<(), RuntimeError> {
        if grace_seconds > MAX_STOP_GRACE_SECONDS {
            return Err(RuntimeError::SdkError(format!(
                "the stop grace period is at most {MAX_STOP_GRACE_SECONDS} seconds"
            )));
        }
        let options = crate::runtime_types::StopInstanceOptions::new(instance_id)
            .with_grace_period(grace_seconds)
            .with_reason(reason);

        self.client
            .stop_instance(options)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))?;

        info!(instance_id = %instance_id, grace_seconds, "Requested workflow cancellation with abort grace");
        Ok(())
    }

    /// Pause an instance and report what the pause did (decision D4: a parked
    /// run pauses at once).
    pub async fn pause_instance_outcome(
        &self,
        instance_id: &str,
    ) -> Result<runtara_environment::handlers::PauseInstanceOutcome, RuntimeError> {
        self.client
            .pause_instance(instance_id)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// Resume a suspended instance; with `require_paused`, only an explicitly
    /// paused one. `Some((rejection, message))` when refused.
    pub async fn resume_instance_with(
        &self,
        instance_id: &str,
        require_paused: bool,
    ) -> Result<
        Option<(
            Option<runtara_environment::handlers::ResumeRejection>,
            String,
        )>,
        RuntimeError,
    > {
        self.client
            .resume_instance_with(instance_id, require_paused)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// Receipts of control mutations, when the runtime store provides them.
    pub fn control_receipts(
        &self,
    ) -> Option<&dyn runtara_core::persistence::control_receipts::ControlReceipts> {
        self.client.control_receipts()
    }

    fn waits(
        &self,
    ) -> runtara_core::persistence::waits::WaitResult<
        &dyn runtara_core::persistence::waits::InstanceWaits,
    > {
        self.client.instance_waits().ok_or_else(|| {
            runtara_core::persistence::waits::WaitError::Storage(
                "the runtime store has no instance waits".into(),
            )
        })
    }

    /// Register (or read back) the wait of `waiter`'s operation `wait_id`.
    pub async fn register_instance_wait(
        &self,
        tenant: &str,
        waiter: &str,
        wait_id: &str,
        spec: &runtara_core::persistence::waits::WaitSpec,
    ) -> runtara_core::persistence::waits::WaitResult<runtara_core::persistence::waits::WaitView>
    {
        self.waits()?
            .register_or_evaluate(tenant, waiter, wait_id, spec)
            .await
    }

    /// Evaluate a registered wait now.
    pub async fn poll_instance_wait(
        &self,
        tenant: &str,
        waiter: &str,
        wait_id: &str,
    ) -> runtara_core::persistence::waits::WaitResult<runtara_core::persistence::waits::WaitView>
    {
        self.waits()?.poll_wait(tenant, waiter, wait_id).await
    }

    /// The narrow status read that authorizes a wait's targets.
    pub async fn wait_target_statuses(
        &self,
        tenant: &str,
        instance_ids: &[String],
    ) -> Result<Vec<runtara_environment::control_reads::WaitTargetStatus>, RuntimeError> {
        self.client
            .wait_target_statuses(tenant, instance_ids)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// Control's capped read of several runs of `tenant`.
    pub async fn control_instances_by_id(
        &self,
        tenant: &str,
        instance_ids: &[String],
        output_cap: usize,
        error_cap: usize,
    ) -> Result<Vec<runtara_environment::control_reads::ControlInstance>, RuntimeError> {
        self.client
            .control_instances_by_id(tenant, instance_ids, output_cap, error_cap)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// Count a tenant's instances in the given statuses.
    ///
    /// The admission gate wants a number. Asking for it via a list-with-limit-1
    /// also ran the paginated list query, whose rows were then thrown away.
    pub async fn count_instances_by_status(
        &self,
        tenant_id: &str,
        statuses: &[String],
        ceiling: u64,
    ) -> Result<u64, RuntimeError> {
        let count = self
            .client
            .count_instances_by_status(
                Some(tenant_id),
                statuses,
                i64::try_from(ceiling).unwrap_or(i64::MAX),
            )
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))?;
        Ok(u64::try_from(count).unwrap_or(0))
    }

    /// List running instances for a tenant (simple API)
    ///
    /// # Arguments
    /// * `tenant_id` - The tenant to list instances for
    /// * `status_filter` - Optional status filter (e.g., Running, Pending)
    /// * `limit` - Maximum number of instances to return
    pub async fn execution_counts(
        &self,
        options: &ListInstancesOptions,
    ) -> Result<Vec<(crate::runtime_types::InstanceStatus, i64)>, RuntimeError> {
        self.client
            .execution_counts(options)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    pub async fn execution_display_counts(
        &self,
        options: &ListInstancesOptions,
    ) -> Result<Vec<(String, i64)>, RuntimeError> {
        self.client
            .execution_display_counts(options)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    pub async fn open_decision_ids_for_instances(
        &self,
        tenant_id: &str,
        instance_ids: &[String],
    ) -> Result<std::collections::HashMap<String, String>, RuntimeError> {
        self.client
            .open_decision_ids_for_instances(tenant_id, instance_ids)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    pub async fn operation_failures(
        &self,
        tenant: &str,
        ids: &[String],
    ) -> Result<Vec<runtara_environment::operations::RunFailure>, RuntimeError> {
        self.client
            .operation_failures(tenant, ids)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    pub async fn operation_requests(
        &self,
        tenant: &str,
        workflow: &str,
        key: &str,
        listing: &ListInstancesOptions,
        fields: &[String],
    ) -> Result<runtara_environment::operations::RequestPage, RuntimeError> {
        self.client
            .operation_requests(tenant, workflow, key, listing, fields)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    pub async fn latest_run_for_label(
        &self,
        tenant: &str,
        workflow: &str,
        label: &str,
    ) -> Result<runtara_environment::run_query::RunQueryResult, RuntimeError> {
        self.client
            .latest_run_for_label(tenant, workflow, label)
            .await
            .map_err(map_run_query_error)
    }

    pub async fn query_runs(
        &self,
        tenant: &str,
        workflow: &str,
        query: runtara_environment::run_query::RunQuery,
    ) -> Result<runtara_environment::run_query::RunQueryResult, RuntimeError> {
        self.client
            .query_runs(tenant, workflow, query)
            .await
            .map_err(map_run_query_error)
    }

    pub async fn workflow_record_summaries(
        &self,
        tenant: &str,
    ) -> Result<Vec<runtara_environment::run_query::WorkflowRecordSummary>, RuntimeError> {
        self.client
            .workflow_record_summaries(tenant)
            .await
            .map_err(map_run_query_error)
    }

    pub async fn remove_records(
        &self,
        tenant: &str,
        workflow: &str,
        labels: &[String],
        purge: bool,
    ) -> Result<runtara_environment::record_removal::RemoveRecordsResult, RuntimeError> {
        self.client
            .remove_records(tenant, workflow, labels, purge)
            .await
            .map_err(map_run_query_error)
    }

    pub async fn active_operation_queues(
        &self,
        tenant: &str,
    ) -> Result<Vec<runtara_environment::operations::ActiveQueue>, RuntimeError> {
        self.client
            .active_operation_queues(tenant)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    pub async fn operation_state_projection(
        &self,
        tenant: &str,
        ids: &[String],
        fields: &[String],
    ) -> Result<Vec<(String, Option<Value>)>, RuntimeError> {
        self.client
            .operation_state_projection(tenant, ids, fields)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    pub async fn space_runtime_telemetry(
        &self,
        tenant: &str,
        window_start_utc: chrono::DateTime<chrono::Utc>,
        hour_buckets_utc: &[chrono::DateTime<chrono::Utc>],
    ) -> Result<runtara_environment::operations::SpaceRuntimeTelemetry, RuntimeError> {
        self.client
            .space_runtime_telemetry(tenant, window_start_utc, hour_buckets_utc)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    pub async fn materialize_instance_ai_usage(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<usize, RuntimeError> {
        self.client
            .materialize_instance_ai_usage(tenant_id, instance_id)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    pub async fn ai_usage_rollup(
        &self,
        tenant_id: &str,
        workflow_ids: Option<&[String]>,
        since_utc: chrono::DateTime<chrono::Utc>,
        until_utc: chrono::DateTime<chrono::Utc>,
    ) -> Result<runtara_environment::ai_usage::AiUsageRollup, RuntimeError> {
        self.client
            .ai_usage_rollup(tenant_id, workflow_ids, since_utc, until_utc)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    pub async fn list_instances(
        &self,
        tenant_id: &str,
        status_filter: Option<InstanceStatus>,
        limit: u32,
    ) -> Result<Vec<InstanceSummary>, RuntimeError> {
        let sdk = &self.client;

        let mut options = ListInstancesOptions::new()
            .with_tenant_id(tenant_id)
            .with_limit(limit);

        if let Some(status) = status_filter {
            options = options.with_status(status);
        }

        let result = sdk
            .list_instances(options)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))?;

        Ok(result.instances)
    }

    /// List instances with full filtering options
    ///
    /// Returns instances matching the provided filters with pagination info.
    pub async fn list_instances_with_options(
        &self,
        options: ListInstancesOptions,
    ) -> Result<ListInstancesResult, RuntimeError> {
        let sdk = &self.client;

        sdk.list_instances(options)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// Get detailed instance info including output and error
    pub async fn get_instance_info(&self, instance_id: &str) -> Result<InstanceInfo, RuntimeError> {
        let sdk = &self.client;

        sdk.get_instance_status(instance_id)
            .await
            .map_err(|error| match error {
                EnvironmentError::InstanceNotFound(id) => RuntimeError::InstanceNotFound(id),
                other => RuntimeError::SdkError(other.to_string()),
            })
    }

    /// Cancel using the same signal and bounded grace as public Stop.
    pub async fn cancel_instance(&self, instance_id: &str) -> Result<(), RuntimeError> {
        self.stop_instance(instance_id).await
    }

    /// Pause a running workflow instance
    ///
    /// Sends a pause signal to the instance. The instance will checkpoint its state
    /// and suspend execution until resumed.
    pub async fn pause_instance(&self, instance_id: &str) -> Result<(), RuntimeError> {
        let sdk = &self.client;

        sdk.send_signal(instance_id, crate::runtime_types::SignalType::Pause, None)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))?;

        info!(instance_id = %instance_id, "Sent pause signal to workflow instance");
        Ok(())
    }

    /// Resume a paused workflow instance
    ///
    /// Triggers the instance to resume execution from its last checkpoint.
    /// This uses the ResumeInstance request which relaunches the workflow process.
    pub async fn resume_instance(&self, instance_id: &str) -> Result<(), RuntimeError> {
        let sdk = &self.client;

        // Use resume_instance() which sends ResumeInstance request to relaunch the workflow
        // Resume is an explicit host launch operation, never a guest lifecycle command.
        sdk.resume_instance(instance_id)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))?;

        info!(instance_id = %instance_id, "Resumed workflow instance");
        Ok(())
    }

    /// Get image info by image ID
    ///
    /// Returns image details including the human-readable name (legacy
    /// `workflow_id:version` or artifact-qualified
    /// `workflow_id:version@fingerprint`).
    pub async fn get_image(
        &self,
        image_id: &str,
        tenant_id: &str,
    ) -> Result<Option<crate::runtime_types::ImageSummary>, RuntimeError> {
        let sdk = &self.client;

        sdk.get_image(image_id, tenant_id)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// List images for a tenant
    ///
    /// Returns a list of images registered for the given tenant.
    pub async fn list_images(
        &self,
        tenant_id: &str,
        limit: u32,
    ) -> Result<crate::runtime_types::ListImagesResult, RuntimeError> {
        let sdk = &self.client;

        let options = crate::runtime_types::ListImagesOptions::new()
            .with_tenant_id(tenant_id)
            .with_limit(limit);

        sdk.list_images(options)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// Find an image by name for a tenant
    ///
    /// Returns the image_id if found, None otherwise.
    pub async fn find_image_by_name(
        &self,
        tenant_id: &str,
        name: &str,
    ) -> Result<Option<String>, RuntimeError> {
        Ok(self
            .find_image_by_name_summary(tenant_id, name)
            .await?
            .map(|image| image.image_id))
    }

    /// Whether an image's registered artifact is still on disk.
    pub async fn image_artifact_present(&self, image_id: &str) -> Result<bool, RuntimeError> {
        self.client
            .image_artifact_present(image_id)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// A tenant's image with the digest of its artifact, where the artifact
    /// is in the store.
    pub async fn image_with_artifact(
        &self,
        image_id: &str,
        tenant_id: &str,
    ) -> Result<
        Option<(
            crate::runtime_types::ImageSummary,
            runtara_artifact_store::Digest,
        )>,
        RuntimeError,
    > {
        self.client
            .image_with_artifact(image_id, tenant_id)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// Find an image by name for a tenant and return the full summary.
    pub async fn find_image_by_name_summary(
        &self,
        tenant_id: &str,
        name: &str,
    ) -> Result<Option<crate::runtime_types::ImageSummary>, RuntimeError> {
        self.client
            .find_image_by_name(tenant_id, name)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// Register an image using streaming upload
    ///
    /// This method streams the binary data directly from a reader, avoiding the need
    /// to hold the entire binary in memory.
    pub async fn register_image_stream<R: tokio::io::AsyncRead + Unpin>(
        &self,
        options: crate::runtime_types::RegisterImageStreamOptions,
        reader: R,
    ) -> Result<crate::runtime_types::RegisterImageResult, RuntimeError> {
        let total_start = std::time::Instant::now();
        info!("RuntimeClient: register_image_stream starting");

        let sdk = &self.client;

        let upload_start = std::time::Instant::now();
        let result = sdk
            .register_image_stream(options, reader)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()));

        let upload_duration = upload_start.elapsed();
        let total_duration = total_start.elapsed();

        match &result {
            Ok(r) => info!(
                upload_ms = upload_duration.as_millis(),
                total_ms = total_duration.as_millis(),
                image_id = %r.image_id,
                "RuntimeClient: register_image_stream completed successfully"
            ),
            Err(e) => warn!(
                upload_ms = upload_duration.as_millis(),
                total_ms = total_duration.as_millis(),
                error = %e,
                "RuntimeClient: register_image_stream failed"
            ),
        }

        result
    }

    /// List one page of an instance's checkpoints.
    ///
    /// `offset` walks the order the store keeps them in. Passing `limit` alone
    /// yields a prefix rather than a page: every call re-reads rows `0..limit`,
    /// so a paginating caller reads the first page forever.
    pub async fn list_checkpoints(
        &self,
        instance_id: &str,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<crate::runtime_types::ListCheckpointsResult, RuntimeError> {
        let sdk = &self.client;

        let mut options = crate::runtime_types::ListCheckpointsOptions::new();
        if let Some(l) = limit {
            options = options.with_limit(l);
        }
        if let Some(o) = offset {
            options = options.with_offset(o);
        }

        sdk.list_checkpoints(instance_id, options)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// List events for an instance with optional filtering
    ///
    /// Returns events for the specified instance, including the debug step
    /// events every run reports.
    ///
    /// # Arguments
    /// * `instance_id` - The instance to list events for
    /// * `options` - Optional filtering options (event_type, subtype, limit, etc.)
    pub async fn list_events(
        &self,
        instance_id: &str,
        options: Option<crate::runtime_types::ListEventsOptions>,
    ) -> Result<crate::runtime_types::ListEventsResult, RuntimeError> {
        let sdk = &self.client;

        let opts = options.unwrap_or_default();

        sdk.list_events(instance_id, opts)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// List step summaries for an instance with optional filtering
    ///
    /// Returns unified step records with paired start/end events. Each step appears
    /// once with its complete lifecycle information (inputs, outputs, duration, status).
    ///
    /// # Arguments
    /// * `instance_id` - The instance to list step summaries for
    /// * `options` - Optional filtering options (status, step_type, scope_id, limit, etc.)
    pub async fn list_step_summaries(
        &self,
        instance_id: &str,
        options: Option<crate::runtime_types::ListStepSummariesOptions>,
    ) -> Result<crate::runtime_types::ListStepSummariesResult, RuntimeError> {
        let sdk = &self.client;

        let opts = options.unwrap_or_default();

        sdk.list_step_summaries(instance_id, opts)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// Retry a failed instance from a 1-based step number.
    pub async fn retry_instance(
        &self,
        request: runtara_environment::handlers::RetryInstanceRequest,
    ) -> Result<runtara_environment::handlers::RetryInstanceOutcome, RuntimeError> {
        self.client
            .retry_instance(request)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// List archived step attempts preserved across manual retries.
    pub async fn list_step_attempts(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<Vec<runtara_core::persistence::StepAttemptRecord>, RuntimeError> {
        self.client
            .list_step_attempts(tenant_id, instance_id)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }

    /// Get ancestor scopes for a given scope ID
    ///
    /// Returns the chain of parent scopes from the given scope up to the root,
    /// useful for reconstructing the call stack in hierarchical step execution
    /// (Split/While/EmbedWorkflow).
    pub async fn get_scope_ancestors(
        &self,
        instance_id: &str,
        scope_id: &str,
    ) -> Result<Vec<crate::runtime_types::ScopeInfo>, RuntimeError> {
        let sdk = &self.client;

        sdk.get_scope_ancestors(instance_id, scope_id)
            .await
            .map_err(|e| RuntimeError::SdkError(e.to_string()))
    }
}

#[cfg(test)]
mod classify_observed_status_tests {
    use super::*;
    use chrono::{Duration as ChronoDuration, Utc};

    fn info(status: InstanceStatus) -> InstanceInfo {
        let created = Utc::now();
        InstanceInfo {
            waiting_for: None,
            run_label: None,
            parent_instance_id: None,
            instance_id: "inst-1".to_string(),
            image_id: "img-1".to_string(),
            image_name: "wf:1".to_string(),
            tenant_id: "tenant-1".to_string(),
            status,
            checkpoint_id: None,
            created_at: created,
            started_at: Some(created),
            finished_at: Some(created + ChronoDuration::milliseconds(1_500)),
            input: None,
            output: None,
            error: None,
            stderr: None,
            retry_count: 0,
            max_retries: 0,
            memory_peak_bytes: None,
            cpu_usage_usec: None,
            termination_reason: None,
            suspension_reason: None,
            exit_code: None,
            retried_at: None,
            retried_from_step: None,
        }
    }

    /// The regression this function exists for: a durably parked instance ends the
    /// observation. Returning `None` here would poll it once per `poll_interval` for the
    /// whole of `max_wait` — ~43,000 queries per instance at the caller's 2 s / 24 h.
    #[test]
    fn suspended_ends_observation() {
        assert!(matches!(
            classify_observed_status(info(InstanceStatus::Suspended)),
            Some(TerminalOutcome::Suspended)
        ));
    }

    #[test]
    fn in_progress_states_poll_again() {
        for status in [InstanceStatus::Pending, InstanceStatus::Running] {
            assert!(
                classify_observed_status(info(status)).is_none(),
                "{status:?} should keep polling"
            );
        }
    }

    #[test]
    fn unknown_polls_again() {
        assert!(classify_observed_status(info(InstanceStatus::Unknown)).is_none());
    }

    #[test]
    fn completed_carries_output_and_duration() {
        let mut i = info(InstanceStatus::Completed);
        i.output = Some(serde_json::json!({"done": true}));
        match classify_observed_status(i) {
            Some(TerminalOutcome::Completed(o)) => {
                assert!(o.success);
                assert_eq!(o.duration_ms, Some(1_500));
                assert_eq!(o.output, Some(serde_json::json!({"done": true})));
            }
            other => panic!("expected Completed, got {other:?}"),
        }
    }

    #[test]
    fn failed_is_distinguished_from_platform_timeout() {
        let mut plain = info(InstanceStatus::Failed);
        plain.error = Some("boom".to_string());
        assert!(matches!(
            classify_observed_status(plain),
            Some(TerminalOutcome::Failed(_))
        ));

        for reason in [
            TerminationReason::Timeout,
            TerminationReason::HeartbeatTimeout,
        ] {
            let mut timed_out = info(InstanceStatus::Failed);
            timed_out.termination_reason = Some(reason);
            assert!(matches!(
                classify_observed_status(timed_out),
                Some(TerminalOutcome::TimedOut(_))
            ));
        }
    }

    /// A failed start gate (and a launch-queue timeout) is a platform failure
    /// to launch, not a run that outlived its deadline: it maps to `Failed`.
    #[test]
    fn a_failed_start_gate_is_a_failure_not_a_timeout() {
        for reason in [
            TerminationReason::StartGateFailed,
            TerminationReason::LaunchQueueTimeout,
        ] {
            let mut failed = info(InstanceStatus::Failed);
            failed.termination_reason = Some(reason);
            match classify_observed_status(failed) {
                Some(TerminalOutcome::Failed(o)) => assert!(!o.success, "{reason:?}"),
                other => panic!("{reason:?}: expected Failed, got {other:?}"),
            }
        }
    }

    #[test]
    fn cancelled_gets_a_default_error() {
        match classify_observed_status(info(InstanceStatus::Cancelled)) {
            Some(TerminalOutcome::Cancelled(o)) => {
                assert!(!o.success);
                assert_eq!(o.error.as_deref(), Some("Instance was cancelled"));
            }
            other => panic!("expected Cancelled, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod execution_timeout_tests {
    use super::*;

    #[test]
    fn runtime_client_config_carries_the_policy_unchanged() {
        let policy = ExecutionTimeoutPolicy::new(120, 300).unwrap();
        let config = RuntimeClientConfig::new(policy);

        assert_eq!(config.execution_timeout_policy, policy);
    }
}

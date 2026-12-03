// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! High-level types for the management SDK.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Instance status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceStatus {
    /// Status unknown.
    Unknown,
    /// Instance is queued, not yet started.
    Pending,
    /// Instance is currently executing.
    Running,
    /// Instance is sleeping/waiting for wake.
    Suspended,
    /// Instance finished successfully.
    Completed,
    /// Instance finished with error.
    Failed,
    /// Instance was cancelled.
    Cancelled,
}

impl InstanceStatus {
    /// The wire spelling used by the environment's query parameters, matching
    /// the `instance_status` values stored in the database.
    pub fn as_str(&self) -> &'static str {
        match self {
            InstanceStatus::Unknown => "unknown",
            InstanceStatus::Pending => "pending",
            InstanceStatus::Running => "running",
            InstanceStatus::Suspended => "suspended",
            InstanceStatus::Completed => "completed",
            InstanceStatus::Failed => "failed",
            InstanceStatus::Cancelled => "cancelled",
        }
    }

    /// Check if this is a terminal status.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            InstanceStatus::Completed | InstanceStatus::Failed | InstanceStatus::Cancelled
        )
    }
}

impl From<i32> for InstanceStatus {
    fn from(value: i32) -> Self {
        match value {
            1 => InstanceStatus::Pending,
            2 => InstanceStatus::Running,
            3 => InstanceStatus::Suspended,
            4 => InstanceStatus::Completed,
            5 => InstanceStatus::Failed,
            6 => InstanceStatus::Cancelled,
            _ => InstanceStatus::Unknown,
        }
    }
}

impl From<InstanceStatus> for i32 {
    fn from(status: InstanceStatus) -> Self {
        match status {
            InstanceStatus::Unknown => 0,
            InstanceStatus::Pending => 1,
            InstanceStatus::Running => 2,
            InstanceStatus::Suspended => 3,
            InstanceStatus::Completed => 4,
            InstanceStatus::Failed => 5,
            InstanceStatus::Cancelled => 6,
        }
    }
}

/// Signal type for controlling instances.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalType {
    /// Cancel execution.
    Cancel,
    /// Pause execution (checkpoint and wait).
    Pause,
    /// Server draining: suspend at next checkpoint so the instance can be
    /// resumed after restart.
    Shutdown,
}

impl From<SignalType> for i32 {
    fn from(signal: SignalType) -> Self {
        match signal {
            SignalType::Cancel => 0,
            SignalType::Pause => 1,
            SignalType::Shutdown => 3,
        }
    }
}

/// How an instance terminated.
///
/// Provides more detail than `InstanceStatus` about WHY the instance ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminationReason {
    /// Normal successful completion (SDK reported via `completed()` event).
    Completed,
    /// Application error (SDK reported via `failed()` event).
    ApplicationError,
    /// Process crashed without sending SDK terminal event.
    Crashed,
    /// Execution exceeded timeout limit.
    Timeout,
    /// No heartbeat received within timeout window.
    HeartbeatTimeout,
    /// User requested cancellation.
    Cancelled,
    /// Execution ended without a cooperative cancellation cleanup receipt.
    Aborted,
    /// Paused by pause signal. Never written; decode-only.
    Paused,
    /// Suspended for durable sleep.
    Sleeping,
    /// Instance was running but not tracked by any Environment (e.g., after restart).
    Orphaned,
    /// Suspended while parked on a signal (`WaitForSignal`).
    WaitingSignal,
    /// Suspended while parked on durable instance waits (`WaitForInstances`).
    WaitingInstances,
    /// Suspended after acknowledging a shutdown request.
    ShutdownRequested,
    /// Suspended by an environment restart, to be recovered.
    EnvironmentRestart,
    /// Suspended for recovery after the run exited to suspend but its park
    /// could not be committed.
    ParkFailed,
    /// Suspended for recovery after the runner lost the run's executor.
    ExecutorLost,
    /// Stayed queued past its launch-queue deadline and never started.
    LaunchQueueTimeout,
    /// The runner never durably crossed the start gate, so no guest code ran.
    StartGateFailed,
}

impl TerminationReason {
    /// Parse from string (protocol uses string representation).
    ///
    /// Named `from_str` (not the `FromStr` trait) predates this type's export from the crate
    /// root; renaming is a separate cleanup from wiring `execution.timeout`.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "completed" => Some(Self::Completed),
            "application_error" => Some(Self::ApplicationError),
            "crashed" => Some(Self::Crashed),
            "timeout" => Some(Self::Timeout),
            "heartbeat_timeout" => Some(Self::HeartbeatTimeout),
            "cancelled" => Some(Self::Cancelled),
            "aborted" => Some(Self::Aborted),
            "paused" => Some(Self::Paused),
            "sleeping" => Some(Self::Sleeping),
            "orphaned" => Some(Self::Orphaned),
            "waiting_signal" => Some(Self::WaitingSignal),
            "waiting_instances" => Some(Self::WaitingInstances),
            "shutdown_requested" => Some(Self::ShutdownRequested),
            "environment_restart" => Some(Self::EnvironmentRestart),
            "park_failed" => Some(Self::ParkFailed),
            "executor_lost" => Some(Self::ExecutorLost),
            "launch_queue_timeout" => Some(Self::LaunchQueueTimeout),
            "start_gate_failed" => Some(Self::StartGateFailed),
            _ => None,
        }
    }

    /// Convert to string for protocol.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::ApplicationError => "application_error",
            Self::Crashed => "crashed",
            Self::Timeout => "timeout",
            Self::HeartbeatTimeout => "heartbeat_timeout",
            Self::Cancelled => "cancelled",
            Self::Aborted => "aborted",
            Self::Paused => "paused",
            Self::Sleeping => "sleeping",
            Self::Orphaned => "orphaned",
            Self::WaitingSignal => "waiting_signal",
            Self::WaitingInstances => "waiting_instances",
            Self::ShutdownRequested => "shutdown_requested",
            Self::EnvironmentRestart => "environment_restart",
            Self::ParkFailed => "park_failed",
            Self::ExecutorLost => "executor_lost",
            Self::LaunchQueueTimeout => "launch_queue_timeout",
            Self::StartGateFailed => "start_gate_failed",
        }
    }
}

/// Health status of runtara-core.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthStatus {
    /// Whether the server is healthy.
    pub healthy: bool,
    /// Server version.
    pub version: String,
    /// Uptime in milliseconds.
    pub uptime_ms: i64,
    /// Number of active instances.
    pub active_instances: u32,
}

/// Instance status response with full details.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstanceInfo {
    /// What the run waits for, while it waits for its run label
    /// (`labelConcurrency: queue`): the label, the run holding it, and how
    /// many runs wait ahead of it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "waitingFor"
    )]
    pub waiting_for: Option<runtara_environment::launch_queue::LabelWait>,
    /// Optional immutable label supplied when the execution starts.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "runLabel")]
    pub run_label: Option<String>,
    /// The run that started this one through `control:start`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "parentInstanceId"
    )]
    pub parent_instance_id: Option<String>,
    // Identity
    /// Instance ID.
    pub instance_id: String,
    /// Image UUID used for this execution.
    pub image_id: String,
    /// Human-readable image name (format:
    /// `{workflow_id}:{version}` for legacy images or
    /// `{workflow_id}:{version}@{artifact_fingerprint}` for compiled images).
    pub image_name: String,
    /// Tenant/org that owns this instance.
    pub tenant_id: String,

    // Status
    /// Current status.
    pub status: InstanceStatus,
    /// Last checkpoint ID (if any).
    pub checkpoint_id: Option<String>,

    // Timing
    /// When the instance was created/queued.
    pub created_at: DateTime<Utc>,
    /// When the instance started executing (if started).
    pub started_at: Option<DateTime<Utc>>,
    /// When the instance finished (if finished).
    pub finished_at: Option<DateTime<Utc>>,

    // Execution data
    /// Input data provided when starting the instance.
    pub input: Option<serde_json::Value>,
    /// Output data (if completed).
    pub output: Option<serde_json::Value>,
    /// Error message (if failed).
    pub error: Option<String>,
    /// Raw stderr output from the container (for debugging/logging).
    /// This is separate from `error` to allow product to decide whether to show it to users.
    pub stderr: Option<String>,

    // Retry tracking
    /// Current retry attempt number.
    pub retry_count: u32,
    /// Maximum allowed retries configured for this instance.
    pub max_retries: u32,

    // Execution metrics (available for terminal states)
    /// Peak memory usage during execution (in bytes).
    pub memory_peak_bytes: Option<u64>,
    /// Total CPU time consumed during execution (in microseconds).
    pub cpu_usage_usec: Option<u64>,

    // Termination tracking (available for terminal states)
    /// How the instance terminated.
    pub termination_reason: Option<TerminationReason>,
    /// Why a suspended instance is not running.
    #[serde(default)]
    pub suspension_reason: Option<crate::types::SuspensionReason>,
    /// Process exit code (if available).
    pub exit_code: Option<i32>,
    /// When the most recent manual retry-from-step was requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retried_at: Option<DateTime<Utc>>,
    /// 1-based step number requested on the most recent manual retry-from-step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retried_from_step: Option<i32>,
}

/// Summary of an instance (used in list results).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstanceSummary {
    /// What the run waits for, while it waits for its run label
    /// (`labelConcurrency: queue`): the label, the run holding it, and how
    /// many runs wait ahead of it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "waitingFor"
    )]
    pub waiting_for: Option<runtara_environment::launch_queue::LabelWait>,
    /// Optional immutable label supplied when the execution starts.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "runLabel")]
    pub run_label: Option<String>,
    /// The run that started this one through `control:start`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "parentInstanceId"
    )]
    pub parent_instance_id: Option<String>,
    /// Instance ID.
    pub instance_id: String,
    /// Tenant ID.
    pub tenant_id: String,
    /// Image ID that this instance was created from.
    pub image_id: String,
    /// Human-readable image name captured from the runtime registry.
    ///
    /// Workflow artifacts use `workflow_id:version@fingerprint`; retaining the
    /// name lets historical instances remain attributable after a newer
    /// artifact replaces the compilation row's image ID.
    #[serde(default)]
    pub image_name: String,
    /// Current status.
    pub status: InstanceStatus,
    /// When the instance was created.
    pub created_at: DateTime<Utc>,
    /// When the instance started executing.
    pub started_at: Option<DateTime<Utc>>,
    /// When the instance finished (completed, failed, or cancelled).
    pub finished_at: Option<DateTime<Utc>>,
    /// Whether the instance has an error.
    pub has_error: bool,
    /// Why a suspended instance is not running.
    #[serde(default)]
    pub suspension_reason: Option<crate::types::SuspensionReason>,
    /// Raw termination reason from core, if recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub termination_reason: Option<TerminationReason>,
    /// Pending wake reason from core, if suspended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_reason: Option<String>,
    /// When the most recent manual retry-from-step was requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retried_at: Option<DateTime<Utc>>,
    /// 1-based step number requested on the most recent manual retry-from-step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retried_from_step: Option<i32>,
}

/// Result of listing instances.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListInstancesResult {
    /// List of instances.
    pub instances: Vec<InstanceSummary>,
    /// Total count (for pagination).
    pub total_count: u32,
}

/// Options for starting an instance.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StartInstanceOptions {
    /// Immutable optional execution reference, validated at start.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "runLabel")]
    pub run_label: Option<String>,
    /// The run that started this one through `control:start`, with its
    /// parent-close policy and admission time.
    #[serde(skip)]
    pub parent: Option<runtara_core::persistence::ParentLink>,

    /// Image ID to launch.
    pub image_id: String,
    /// Tenant ID.
    pub tenant_id: String,
    /// Optional custom instance ID.
    pub instance_id: Option<String>,
    /// Input data (JSON).
    pub input: Option<serde_json::Value>,
    /// Execution timeout in seconds.
    pub timeout_seconds: Option<u32>,
    /// The workflow's `:max-lifetime` in seconds.
    pub max_lifetime_seconds: Option<u64>,
    /// Custom environment variables (override system vars).
    pub env: std::collections::HashMap<String, String>,
}

impl StartInstanceOptions {
    /// Create new options with required fields.
    pub fn new(image_id: impl Into<String>, tenant_id: impl Into<String>) -> Self {
        Self {
            image_id: image_id.into(),
            tenant_id: tenant_id.into(),
            ..Default::default()
        }
    }

    /// Set a custom instance ID.
    pub fn with_instance_id(mut self, id: impl Into<String>) -> Self {
        self.instance_id = Some(id.into());
        self
    }

    /// Set the input data.
    pub fn with_input(mut self, input: serde_json::Value) -> Self {
        self.input = Some(input);
        self
    }

    /// Set an exact execution reference; Environment validates it before creation.
    pub fn with_run_label(mut self, label: impl Into<String>) -> Self {
        self.run_label = Some(label.into());
        self
    }

    /// Set the timeout.
    pub fn with_timeout(mut self, seconds: u32) -> Self {
        self.timeout_seconds = Some(seconds);
        self
    }

    /// Set custom environment variables (override system vars).
    pub fn with_env(mut self, env: std::collections::HashMap<String, String>) -> Self {
        self.env = env;
        self
    }

    /// Add a single environment variable.
    pub fn with_env_var(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }
}

/// Result of starting an instance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartInstanceResult {
    /// Whether the start was successful.
    pub success: bool,
    /// Instance ID (if successful).
    pub instance_id: String,
    /// Whether this request reused an instance start that had already been accepted.
    ///
    /// A deduplicated response never launches a second process. This is `false`
    /// when talking to an older Environment that does not return the field.
    #[serde(default)]
    pub deduplicated: bool,
    /// Error message (if failed).
    pub error: Option<String>,
}

/// Options for stopping an instance.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StopInstanceOptions {
    /// Instance ID to stop.
    pub instance_id: String,
    /// Grace period in seconds before force kill.
    pub grace_period_seconds: u32,
    /// Reason for stopping.
    pub reason: String,
}

impl StopInstanceOptions {
    /// Create new options with required fields.
    pub fn new(instance_id: impl Into<String>) -> Self {
        Self {
            instance_id: instance_id.into(),
            grace_period_seconds: 5,
            reason: String::new(),
        }
    }

    /// Set the grace period.
    pub fn with_grace_period(mut self, seconds: u32) -> Self {
        self.grace_period_seconds = seconds;
        self
    }

    /// Set the stop reason.
    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = reason.into();
        self
    }
}

/// Sort order for listing instances.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListInstancesOrder {
    /// Newest instances first (default).
    CreatedAtDesc,
    /// Oldest instances first.
    CreatedAtAsc,
    /// Most recently finished first.
    FinishedAtDesc,
    /// Earliest finished first.
    FinishedAtAsc,
    /// Most recently started first (made, where not started yet).
    StartedAtDesc,
    /// Earliest started first.
    StartedAtAsc,
}

impl ListInstancesOrder {
    /// Convert to string value for proto.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::CreatedAtDesc => "created_at_desc",
            Self::CreatedAtAsc => "created_at_asc",
            Self::FinishedAtDesc => "finished_at_desc",
            Self::FinishedAtAsc => "finished_at_asc",
            Self::StartedAtDesc => "started_at_desc",
            Self::StartedAtAsc => "started_at_asc",
        }
    }
}

/// Options for listing instances.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListInstancesOptions {
    /// Case-insensitive literal substring search across run metadata.
    pub search: Option<String>,
    /// Exact execution label filter (no normalization).
    pub run_label: Option<String>,
    /// Only the children of this run (`control:start`).
    #[serde(default)]
    pub parent_instance_id: Option<String>,
    /// Workflow IDs whose names match search, resolved in the server database.
    #[serde(default)]
    pub search_workflow_ids: Vec<String>,
    /// Filter by tenant ID.
    pub tenant_id: Option<String>,
    /// Filter by status — an instance matches if it holds any one of these.
    /// Empty means the status is left unfiltered.
    #[serde(default)]
    pub statuses: Vec<InstanceStatus>,
    /// Filter by 7-way runtime display status (`running`, `paused`, `suspended`,
    /// `failed`, `completed`, `cancelled`, `retrying`).
    #[serde(default)]
    pub display_statuses: Option<Vec<String>>,
    /// Filter to runs whose image workflow ID is in this list (`Some(vec![])` matches none).
    #[serde(default)]
    pub workflow_ids: Option<Vec<String>>,
    /// Filter to an exact instance ID.
    #[serde(default)]
    pub exact_instance_id: Option<String>,
    /// Filter by image ID (exact UUID match).
    pub image_id: Option<String>,
    /// Filter by image name prefix (e.g., `"workflow_id:"` matches every
    /// legacy or artifact-qualified version of that workflow).
    pub image_name_prefix: Option<String>,
    /// Filter by created_at >= value.
    pub created_after: Option<DateTime<Utc>>,
    /// Filter by created_at < value.
    pub created_before: Option<DateTime<Utc>>,
    /// Filter by finished_at >= value.
    pub finished_after: Option<DateTime<Utc>>,
    /// Filter by finished_at < value.
    pub finished_before: Option<DateTime<Utc>>,
    /// Filter by published state (normalised; AND-combined).
    #[serde(default)]
    pub state_filters: Vec<runtara_environment::state_filter::StateFilter>,
    /// Optional published-state sort, for Operations queries.
    #[serde(default)]
    pub state_sort: Option<runtara_environment::operations::StateSort>,
    /// Sort order.
    pub order_by: Option<ListInstancesOrder>,
    /// Maximum results to return.
    pub limit: u32,
    /// Pagination offset.
    pub offset: u32,
}

impl ListInstancesOptions {
    /// Create new options.
    pub fn new() -> Self {
        Self {
            limit: 100,
            ..Default::default()
        }
    }

    /// Filter by tenant ID.
    pub fn with_tenant_id(mut self, tenant_id: impl Into<String>) -> Self {
        self.tenant_id = Some(tenant_id.into());
        self
    }

    /// Filter by a single status.
    pub fn with_status(mut self, status: InstanceStatus) -> Self {
        self.statuses = vec![status];
        self
    }

    /// Filter by several statuses at once — an instance matches if it holds any
    /// one of them. Repeats are collapsed, so callers can pass the result of a
    /// lossy status mapping directly.
    pub fn with_statuses(mut self, statuses: impl IntoIterator<Item = InstanceStatus>) -> Self {
        let mut resolved: Vec<InstanceStatus> = Vec::new();
        for status in statuses {
            if !resolved.contains(&status) {
                resolved.push(status);
            }
        }
        self.statuses = resolved;
        self
    }

    /// Filter by image ID (exact UUID match).
    pub fn with_image_id(mut self, image_id: impl Into<String>) -> Self {
        self.image_id = Some(image_id.into());
        self
    }

    /// Filter by image name prefix (e.g., `"workflow_id:"` matches every
    /// legacy or artifact-qualified version of that workflow).
    pub fn with_image_name_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.image_name_prefix = Some(prefix.into());
        self
    }

    /// Filter by created_at >= value.
    pub fn with_created_after(mut self, created_after: DateTime<Utc>) -> Self {
        self.created_after = Some(created_after);
        self
    }

    /// Filter by created_at < value.
    pub fn with_created_before(mut self, created_before: DateTime<Utc>) -> Self {
        self.created_before = Some(created_before);
        self
    }

    /// Filter by finished_at >= value.
    pub fn with_finished_after(mut self, finished_after: DateTime<Utc>) -> Self {
        self.finished_after = Some(finished_after);
        self
    }

    /// Filter by finished_at < value.
    pub fn with_finished_before(mut self, finished_before: DateTime<Utc>) -> Self {
        self.finished_before = Some(finished_before);
        self
    }

    /// Set the sort order.
    pub fn with_order_by(mut self, order_by: ListInstancesOrder) -> Self {
        self.order_by = Some(order_by);
        self
    }

    /// Set the limit.
    pub fn with_limit(mut self, limit: u32) -> Self {
        self.limit = limit;
        self
    }

    /// Set the offset.
    pub fn with_offset(mut self, offset: u32) -> Self {
        self.offset = offset;
        self
    }
}

/// Runner type for images.
/// Result of registering an image.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterImageResult {
    /// Whether the registration was successful.
    pub success: bool,
    /// Assigned image ID (if successful).
    pub image_id: String,
    /// Error message (if failed).
    pub error: Option<String>,
}

/// Options for streaming image registration.
///
/// Use this for large binaries that shouldn't be held entirely in memory.
#[derive(Debug, Clone)]
pub struct RegisterImageStreamOptions {
    /// Tenant ID that owns this image.
    pub tenant_id: String,
    /// Human-readable name (unique per tenant).
    pub name: String,
    /// Optional description.
    pub description: Option<String>,
    /// Size of the binary in bytes.
    pub binary_size: u64,
    /// Optional metadata (JSON).
    pub metadata: Option<serde_json::Value>,
    /// Optional SHA256 checksum for verification.
    pub sha256: Option<String>,
}

impl RegisterImageStreamOptions {
    /// Create new streaming options with required fields.
    pub fn new(tenant_id: impl Into<String>, name: impl Into<String>, binary_size: u64) -> Self {
        Self {
            tenant_id: tenant_id.into(),
            name: name.into(),
            binary_size,
            description: None,
            metadata: None,
            sha256: None,
        }
    }

    /// Set the description.
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Set metadata.
    pub fn with_metadata(mut self, metadata: serde_json::Value) -> Self {
        self.metadata = Some(metadata);
        self
    }

    /// Set SHA256 checksum for verification.
    pub fn with_sha256(mut self, sha256: impl Into<String>) -> Self {
        self.sha256 = Some(sha256.into());
        self
    }
}

/// Summary of an image (used in list results).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageSummary {
    /// Image ID.
    pub image_id: String,
    /// Tenant ID.
    pub tenant_id: String,
    /// Human-readable name.
    pub name: String,
    /// Description.
    pub description: Option<String>,
    /// When the image was created.
    pub created_at: DateTime<Utc>,
    /// Optional metadata stored with the image.
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
}

/// Options for listing images.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListImagesOptions {
    /// Filter by tenant ID.
    pub tenant_id: Option<String>,
    /// Maximum results to return.
    pub limit: u32,
    /// Pagination offset.
    pub offset: u32,
}

impl ListImagesOptions {
    /// Create new options.
    pub fn new() -> Self {
        Self {
            limit: 100,
            ..Default::default()
        }
    }

    /// Filter by tenant ID.
    pub fn with_tenant_id(mut self, tenant_id: impl Into<String>) -> Self {
        self.tenant_id = Some(tenant_id.into());
        self
    }

    /// Set the limit.
    pub fn with_limit(mut self, limit: u32) -> Self {
        self.limit = limit;
        self
    }

    /// Set the offset.
    pub fn with_offset(mut self, offset: u32) -> Self {
        self.offset = offset;
        self
    }
}

/// Result of listing images.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListImagesResult {
    /// List of images.
    pub images: Vec<ImageSummary>,
    /// Total count (for pagination).
    pub total_count: u32,
}

// ============================================================================
// Agent Testing Types
// ============================================================================

/// Information about an agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentInfo {
    /// Agent module name (e.g., "http", "utils").
    pub id: String,
    /// Display name.
    pub name: String,
    /// Agent description.
    pub description: String,
    /// Whether the agent has side effects.
    pub has_side_effects: bool,
    /// Whether the agent supports connections.
    pub supports_connections: bool,
    /// Supported integration IDs for connections.
    pub integration_ids: Vec<String>,
    /// List of capabilities.
    pub capabilities: Vec<CapabilityInfo>,
}

/// Information about a capability.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityInfo {
    /// Capability ID.
    pub id: String,
    /// Capability name.
    pub name: String,
    /// Display name.
    pub display_name: Option<String>,
    /// Description.
    pub description: Option<String>,
    /// Whether the capability has side effects.
    pub has_side_effects: bool,
    /// Whether the capability is idempotent.
    pub is_idempotent: bool,
    /// Whether the capability is rate limited.
    pub rate_limited: bool,
}

/// Information about a capability input field.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityField {
    /// Field name.
    pub name: String,
    /// Field type.
    pub field_type: String,
    /// Display name.
    pub display_name: Option<String>,
    /// Description.
    pub description: Option<String>,
    /// Whether the field is required.
    pub required: bool,
    /// Default value.
    pub default_value: Option<serde_json::Value>,
    /// Example value.
    pub example: Option<String>,
}

// ============================================================================
// Checkpoint Types
// ============================================================================

/// Options for listing checkpoints.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListCheckpointsOptions {
    /// Filter by specific checkpoint_id.
    pub checkpoint_id: Option<String>,
    /// Maximum results to return.
    pub limit: Option<u32>,
    /// Pagination offset.
    pub offset: Option<u32>,
    /// Filter checkpoints created after this time.
    pub created_after: Option<DateTime<Utc>>,
    /// Filter checkpoints created before this time.
    pub created_before: Option<DateTime<Utc>>,
}

impl ListCheckpointsOptions {
    /// Create new options with defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Filter by checkpoint ID.
    pub fn with_checkpoint_id(mut self, checkpoint_id: impl Into<String>) -> Self {
        self.checkpoint_id = Some(checkpoint_id.into());
        self
    }

    /// Set the limit.
    pub fn with_limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Set the offset.
    pub fn with_offset(mut self, offset: u32) -> Self {
        self.offset = Some(offset);
        self
    }

    /// Filter checkpoints created after this time.
    pub fn with_created_after(mut self, created_after: DateTime<Utc>) -> Self {
        self.created_after = Some(created_after);
        self
    }

    /// Filter checkpoints created before this time.
    pub fn with_created_before(mut self, created_before: DateTime<Utc>) -> Self {
        self.created_before = Some(created_before);
        self
    }
}

/// Summary of a checkpoint (for list results).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointSummary {
    /// Checkpoint ID.
    pub checkpoint_id: String,
    /// Instance ID this checkpoint belongs to.
    pub instance_id: String,
    /// When the checkpoint was created.
    pub created_at: DateTime<Utc>,
    /// Size of checkpoint data in bytes (for UI display).
    pub data_size_bytes: u64,
}

/// Result of listing checkpoints.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListCheckpointsResult {
    /// List of checkpoint summaries.
    pub checkpoints: Vec<CheckpointSummary>,
    /// Total count (for pagination).
    pub total_count: u32,
    /// Limit used in query.
    pub limit: u32,
    /// Offset used in query.
    pub offset: u32,
}

/// Full checkpoint with data.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    /// Checkpoint ID.
    pub checkpoint_id: String,
    /// Instance ID this checkpoint belongs to.
    pub instance_id: String,
    /// When the checkpoint was created.
    pub created_at: DateTime<Utc>,
    /// The checkpoint state data (parsed JSON).
    pub data: serde_json::Value,
}

// ============================================================================
// Event Types
// ============================================================================

/// Sort order for listing events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventSortOrder {
    /// Newest events first (default).
    #[default]
    Desc,
    /// Oldest events first.
    Asc,
}

impl EventSortOrder {
    /// Convert to string value for proto.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Desc => "desc",
            Self::Asc => "asc",
        }
    }
}

/// Options for listing events.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListEventsOptions {
    /// Filter by event type (e.g., "custom", "started", "completed").
    pub event_type: Option<String>,
    /// Filter by subtype (e.g., "step_debug_start", "step_debug_end", "workflow_log").
    pub subtype: Option<String>,
    /// Maximum results to return.
    pub limit: Option<u32>,
    /// Pagination offset.
    pub offset: Option<u32>,
    /// Filter events created after this time.
    pub created_after: Option<DateTime<Utc>>,
    /// Filter events created before this time.
    pub created_before: Option<DateTime<Utc>>,
    /// Full-text search in JSON payload content.
    pub payload_contains: Option<String>,
    /// Filter by scope_id in event payload (for hierarchy filtering).
    pub scope_id: Option<String>,
    /// Filter by parent_scope_id in event payload (for hierarchy filtering).
    pub parent_scope_id: Option<String>,
    /// When true, only return events with no parent_scope_id (root-level scopes).
    /// This is useful for getting top-level execution scopes without nested children.
    pub root_scopes_only: bool,
    /// Sort order for events by created_at.
    pub sort_order: Option<EventSortOrder>,
}

impl ListEventsOptions {
    /// Create new options with defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the sort order for events.
    pub fn with_sort_order(mut self, sort_order: EventSortOrder) -> Self {
        self.sort_order = Some(sort_order);
        self
    }

    /// Filter by event type.
    pub fn with_event_type(mut self, event_type: impl Into<String>) -> Self {
        self.event_type = Some(event_type.into());
        self
    }

    /// Filter by subtype.
    pub fn with_subtype(mut self, subtype: impl Into<String>) -> Self {
        self.subtype = Some(subtype.into());
        self
    }

    /// Set the limit.
    pub fn with_limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Set the offset.
    pub fn with_offset(mut self, offset: u32) -> Self {
        self.offset = Some(offset);
        self
    }

    /// Filter events created after this time.
    pub fn with_created_after(mut self, created_after: DateTime<Utc>) -> Self {
        self.created_after = Some(created_after);
        self
    }

    /// Filter events created before this time.
    pub fn with_created_before(mut self, created_before: DateTime<Utc>) -> Self {
        self.created_before = Some(created_before);
        self
    }

    /// Full-text search in JSON payload.
    pub fn with_payload_contains(mut self, search: impl Into<String>) -> Self {
        self.payload_contains = Some(search.into());
        self
    }

    /// Filter by scope_id in event payload.
    pub fn with_scope_id(mut self, scope_id: impl Into<String>) -> Self {
        self.scope_id = Some(scope_id.into());
        self
    }

    /// Filter by parent_scope_id in event payload.
    pub fn with_parent_scope_id(mut self, parent_scope_id: impl Into<String>) -> Self {
        self.parent_scope_id = Some(parent_scope_id.into());
        self
    }

    /// Only return events with no parent_scope_id (root-level scopes).
    /// This is useful for getting top-level execution scopes without nested children.
    pub fn with_root_scopes_only(mut self) -> Self {
        self.root_scopes_only = true;
        self
    }
}

/// Summary of an event (for list results).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventSummary {
    /// Event ID.
    pub id: i64,
    /// Instance ID this event belongs to.
    pub instance_id: String,
    /// Event type (e.g., "custom", "started", "completed").
    pub event_type: String,
    /// Associated checkpoint ID if applicable.
    pub checkpoint_id: Option<String>,
    /// Event payload as JSON (parsed from bytes).
    pub payload: Option<serde_json::Value>,
    /// When the event was created.
    pub created_at: DateTime<Utc>,
    /// Event subtype (e.g., "step_debug_start", "workflow_log").
    pub subtype: Option<String>,
}

/// Result of listing events.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListEventsResult {
    /// List of event summaries.
    pub events: Vec<EventSummary>,
    /// Total count (for pagination).
    pub total_count: u32,
    /// Limit used in query.
    pub limit: u32,
    /// Offset used in query.
    pub offset: u32,
}

/// Information about a scope in the execution hierarchy.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScopeInfo {
    /// Unique scope identifier.
    pub scope_id: String,
    /// Parent scope ID (None for root scopes).
    pub parent_scope_id: Option<String>,
    /// Step ID that created this scope.
    pub step_id: String,
    /// Human-readable step name.
    pub step_name: Option<String>,
    /// Step type (e.g., "Split", "While", "EmbedWorkflow").
    pub step_type: String,
    /// Iteration index (for Split/While loops).
    pub index: Option<u32>,
    /// When this scope was entered.
    pub created_at: DateTime<Utc>,
}

// ============================================================================
// Step Summary Types
// ============================================================================

/// Status of a step in execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    /// Step is currently running (no end event yet).
    Running,
    /// Step completed successfully.
    Completed,
    /// Step failed with an error.
    Failed,
}

impl From<i32> for StepStatus {
    fn from(value: i32) -> Self {
        match value {
            1 => StepStatus::Completed,
            2 => StepStatus::Failed,
            _ => StepStatus::Running,
        }
    }
}

impl From<StepStatus> for i32 {
    fn from(status: StepStatus) -> Self {
        match status {
            StepStatus::Running => 0,
            StepStatus::Completed => 1,
            StepStatus::Failed => 2,
        }
    }
}

/// Sort order for listing step summaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepSortOrder {
    /// Newest steps first (default).
    #[default]
    Desc,
    /// Oldest steps first.
    Asc,
}

impl StepSortOrder {
    /// Convert to string value for proto.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Desc => "desc",
            Self::Asc => "asc",
        }
    }
}

/// Options for listing step summaries.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListStepSummariesOptions {
    /// Filter by step status (running, completed, failed).
    pub status: Option<StepStatus>,
    /// Filter by step type (e.g., "Http", "Transform").
    pub step_type: Option<String>,
    /// Filter by scope_id.
    pub scope_id: Option<String>,
    /// Filter by parent_scope_id.
    pub parent_scope_id: Option<String>,
    /// When true, only return steps with no parent_scope_id (root-level).
    pub root_scopes_only: bool,
    /// Only return steps whose step_id is in this set.
    pub step_ids: Option<Vec<String>>,
    /// Sort order for steps by started_at.
    pub sort_order: Option<StepSortOrder>,
    /// Maximum results to return.
    pub limit: Option<u32>,
    /// Pagination offset.
    pub offset: Option<u32>,
}

impl ListStepSummariesOptions {
    /// Create new options with defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Filter by step status.
    pub fn with_status(mut self, status: StepStatus) -> Self {
        self.status = Some(status);
        self
    }

    /// Filter by step type.
    pub fn with_step_type(mut self, step_type: impl Into<String>) -> Self {
        self.step_type = Some(step_type.into());
        self
    }

    /// Filter by scope_id.
    pub fn with_scope_id(mut self, scope_id: impl Into<String>) -> Self {
        self.scope_id = Some(scope_id.into());
        self
    }

    /// Filter by parent_scope_id.
    pub fn with_parent_scope_id(mut self, parent_scope_id: impl Into<String>) -> Self {
        self.parent_scope_id = Some(parent_scope_id.into());
        self
    }

    /// Only return steps with no parent_scope_id (root-level).
    pub fn with_root_scopes_only(mut self) -> Self {
        self.root_scopes_only = true;
        self
    }

    /// Only return steps whose step_id is in the given set. Step ids are
    /// sent as a comma-separated query value, so ids containing commas
    /// cannot be filtered on.
    pub fn with_step_ids<I, S>(mut self, step_ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.step_ids = Some(step_ids.into_iter().map(Into::into).collect());
        self
    }

    /// Set the sort order.
    pub fn with_sort_order(mut self, sort_order: StepSortOrder) -> Self {
        self.sort_order = Some(sort_order);
        self
    }

    /// Set the limit.
    pub fn with_limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Set the offset.
    pub fn with_offset(mut self, offset: u32) -> Self {
        self.offset = Some(offset);
        self
    }
}

/// Summary of a step execution (paired start/end events).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepSummary {
    /// Step ID.
    pub step_id: String,
    /// Human-readable step name.
    pub step_name: Option<String>,
    /// Step type (e.g., "Http", "Transform", "Split").
    pub step_type: String,
    /// Current status of the step.
    pub status: StepStatus,
    /// When the step started.
    pub started_at: DateTime<Utc>,
    /// When the step completed (None if still running).
    pub completed_at: Option<DateTime<Utc>>,
    /// Duration in milliseconds (None if still running).
    pub duration_ms: Option<i64>,
    /// Real launch wall-clock (epoch ms) of a parallel branch's async work.
    /// Present only for concurrent steps; with `settled_at_ms` gives the true
    /// overlapping interval (versus `started_at`/`duration_ms`, derived from the
    /// sequential assemble-order rows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launched_at_ms: Option<i64>,
    /// Real settle wall-clock (epoch ms) of a parallel branch's async work. See
    /// `launched_at_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at_ms: Option<i64>,
    /// Step inputs (JSON).
    pub inputs: Option<serde_json::Value>,
    /// Step outputs (JSON, None if not completed).
    pub outputs: Option<serde_json::Value>,
    /// Error details (JSON, None if not failed).
    pub error: Option<serde_json::Value>,
    /// Scope ID this step belongs to.
    pub scope_id: Option<String>,
    /// Parent scope ID (None for root-level steps).
    pub parent_scope_id: Option<String>,
}

/// Result of listing step summaries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListStepSummariesResult {
    /// List of step summaries.
    pub steps: Vec<StepSummary>,
    /// Total count (for pagination).
    pub total_count: u32,
    /// Limit used in query.
    pub limit: u32,
    /// Offset used in query.
    pub offset: u32,
}

// ============================================================================
// Tenant Metrics
// ============================================================================

/// Granularity for metrics aggregation buckets.
///
/// Every consumer of this type ultimately wants one number - the bucket width in
/// seconds - so that is what [`MetricsGranularity::seconds`] exposes and what the
/// aggregation query is written against. `Hourly` and `Daily` are kept as named
/// variants because the HTTP API, report block config and existing responses all
/// spell them that way; they are not a different kind of thing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricsGranularity {
    /// Hourly buckets (default).
    #[default]
    Hourly,
    /// Daily buckets.
    Daily,
    /// A fixed bucket width in seconds.
    ///
    /// Always at least one second. Construct through [`FromStr`](std::str::FromStr)
    /// or [`MetricsGranularity::from_seconds`], both of which enforce that; a zero
    /// width would be a division by zero inside the aggregation query.
    Seconds(u32),
}

/// Widest bucket count any caller may ask the aggregation query to build.
///
/// The `generate_series` spine is the only part of that query which scales with
/// the bucket width rather than with the rows scanned, so this - not the width -
/// is what needs bounding. One minute over ninety days would be 129,600 spine
/// rows; the console's widest legitimate ask is 420 (seven days at 24 minutes).
pub const MAX_METRIC_BUCKETS: i64 = 1_000;

impl MetricsGranularity {
    /// Build a width from a second count, rejecting zero.
    pub fn from_seconds(seconds: u32) -> Option<Self> {
        (seconds >= 1).then_some(Self::Seconds(seconds))
    }

    /// Bucket width in seconds. The single source of truth for the SQL.
    pub const fn seconds(self) -> u32 {
        match self {
            Self::Hourly => 3_600,
            Self::Daily => 86_400,
            Self::Seconds(s) => s,
        }
    }

    /// How many buckets this width produces over `[start, end]`.
    ///
    /// Mirrors the aggregation query's `generate_series` exactly - including the
    /// alignment of the first bucket down to a multiple of the width - so a caller
    /// checking this against [`MAX_METRIC_BUCKETS`] is measuring what the query
    /// will really build rather than an estimate of it.
    pub fn bucket_count(self, start: DateTime<Utc>, end: DateTime<Utc>) -> i64 {
        let width = i64::from(self.seconds().max(1));
        let aligned_start = start.timestamp().div_euclid(width) * width;
        ((end.timestamp() - aligned_start).max(0) / width) + 1
    }
}

impl std::fmt::Display for MetricsGranularity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // Deliberately the strings the API already returned for these two,
            // so adding the third variant is not an observable change for
            // callers that never ask for one.
            Self::Hourly => f.write_str("hourly"),
            Self::Daily => f.write_str("daily"),
            Self::Seconds(s) => match (s % 86_400, s % 3_600, s % 60) {
                (0, _, _) => write!(f, "{}d", s / 86_400),
                (_, 0, _) => write!(f, "{}h", s / 3_600),
                (_, _, 0) => write!(f, "{}m", s / 60),
                _ => write!(f, "{s}s"),
            },
        }
    }
}

impl std::str::FromStr for MetricsGranularity {
    type Err = String;

    /// Accepts the two named granularities, or a `<count><unit>` width such as
    /// `1m`, `6m`, `24m`, `2h`. Held here rather than at each call site because
    /// there were two parsers with different vocabularies before - the HTTP
    /// handler's and the report provider's - and they are the same question.
    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let value = raw.trim().to_ascii_lowercase();
        match value.as_str() {
            "hour" | "hourly" => return Ok(Self::Hourly),
            "day" | "daily" => return Ok(Self::Daily),
            _ => {}
        }

        let unrecognised = || format!("unrecognised granularity '{raw}'");
        let (count, unit) = value.split_at(value.len().saturating_sub(1));
        let multiplier: u32 = match unit {
            "s" => 1,
            "m" => 60,
            "h" => 3_600,
            "d" => 86_400,
            _ => return Err(unrecognised()),
        };
        let count: u32 = count.parse().map_err(|_| unrecognised())?;

        count
            .checked_mul(multiplier)
            .and_then(Self::from_seconds)
            .ok_or_else(|| format!("granularity '{raw}' is not a positive duration"))
    }
}

/// Options for getting tenant metrics.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GetTenantMetricsOptions {
    /// Tenant ID (required).
    pub tenant_id: String,
    /// Start of time range (default: 24 hours ago).
    pub start_time: Option<DateTime<Utc>>,
    /// End of time range (default: now).
    pub end_time: Option<DateTime<Utc>>,
    /// Bucket granularity (default: hourly).
    pub granularity: Option<MetricsGranularity>,
}

impl GetTenantMetricsOptions {
    /// Create new options with required tenant ID.
    pub fn new(tenant_id: impl Into<String>) -> Self {
        Self {
            tenant_id: tenant_id.into(),
            ..Default::default()
        }
    }

    /// Set the start time.
    pub fn with_start_time(mut self, start_time: DateTime<Utc>) -> Self {
        self.start_time = Some(start_time);
        self
    }

    /// Set the end time.
    pub fn with_end_time(mut self, end_time: DateTime<Utc>) -> Self {
        self.end_time = Some(end_time);
        self
    }

    /// Set the granularity.
    pub fn with_granularity(mut self, granularity: MetricsGranularity) -> Self {
        self.granularity = Some(granularity);
        self
    }
}

/// Result of tenant metrics aggregation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TenantMetricsResult {
    /// Tenant ID.
    pub tenant_id: String,
    /// Start of time range.
    pub start_time: DateTime<Utc>,
    /// End of time range.
    pub end_time: DateTime<Utc>,
    /// Bucket granularity used.
    pub granularity: MetricsGranularity,
    /// Time-bucketed metrics.
    pub buckets: Vec<MetricsBucket>,
}

/// A single time bucket of aggregated metrics.
///
/// This type *is* the wire contract for `GET /api/runtime/metrics/tenant`: the
/// handler serialises these buckets directly, so it carries `ToSchema` and is
/// registered in the OpenAPI components. A separate hand-written DTO used to
/// declare that shape and had drifted badly from it - different field names, a
/// different case convention, and three fields missing - which is why the
/// frontend carried fallbacks for a shape the server never sent.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct MetricsBucket {
    /// Start time of this bucket (UTC).
    pub bucket_time: DateTime<Utc>,

    // Counts
    /// Total number of invocations in this bucket.
    pub invocation_count: i64,
    /// Number of successful completions.
    pub success_count: i64,
    /// Number of failures.
    pub failure_count: i64,
    /// Number of cancellations.
    pub cancelled_count: i64,

    // Duration stats (seconds)
    /// Average execution duration in seconds.
    pub avg_duration_seconds: Option<f64>,
    /// Minimum execution duration in seconds.
    pub min_duration_seconds: Option<f64>,
    /// Maximum execution duration in seconds.
    pub max_duration_seconds: Option<f64>,

    // Memory stats (bytes)
    /// Average peak memory usage in bytes.
    pub avg_memory_bytes: Option<i64>,
    /// Maximum peak memory usage in bytes.
    pub max_memory_bytes: Option<i64>,

    // Calculated
    /// Success rate as percentage (0-100).
    pub success_rate_percent: Option<f64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // ========================================================================
    // TerminationReason tests
    // ========================================================================

    /// Every `termination_reason` label the database enum can hold decodes,
    /// and each variant encodes back to its label (by name and through serde).
    /// A label the server cannot decode reads as `None`, hiding why a run ended.
    #[test]
    fn termination_reason_labels_round_trip() {
        let labels = [
            "completed",
            "application_error",
            "crashed",
            "timeout",
            "heartbeat_timeout",
            "cancelled",
            "aborted",
            "paused",
            "sleeping",
            "orphaned",
            "waiting_signal",
            "waiting_instances",
            "shutdown_requested",
            "environment_restart",
            "park_failed",
            "executor_lost",
            "launch_queue_timeout",
            "start_gate_failed",
        ];
        for label in labels {
            let reason = TerminationReason::from_str(label)
                .unwrap_or_else(|| panic!("`{label}` must decode"));
            // Exhaustive: a new variant must join the label list above.
            match reason {
                TerminationReason::Completed
                | TerminationReason::ApplicationError
                | TerminationReason::Crashed
                | TerminationReason::Timeout
                | TerminationReason::HeartbeatTimeout
                | TerminationReason::Cancelled
                | TerminationReason::Aborted
                | TerminationReason::Paused
                | TerminationReason::Sleeping
                | TerminationReason::Orphaned
                | TerminationReason::WaitingSignal
                | TerminationReason::WaitingInstances
                | TerminationReason::ShutdownRequested
                | TerminationReason::EnvironmentRestart
                | TerminationReason::ParkFailed
                | TerminationReason::ExecutorLost
                | TerminationReason::LaunchQueueTimeout
                | TerminationReason::StartGateFailed => {}
            }
            assert_eq!(reason.as_str(), label);
            assert_eq!(serde_json::to_value(reason).unwrap(), json!(label));
            assert_eq!(
                serde_json::from_value::<TerminationReason>(json!(label)).unwrap(),
                reason
            );
        }
        assert_eq!(TerminationReason::from_str("not_a_reason"), None);
    }

    // ========================================================================
    // InstanceStatus tests
    // ========================================================================

    #[test]
    fn test_instance_status_is_terminal() {
        assert!(!InstanceStatus::Unknown.is_terminal());
        assert!(!InstanceStatus::Pending.is_terminal());
        assert!(!InstanceStatus::Running.is_terminal());
        assert!(!InstanceStatus::Suspended.is_terminal());
        assert!(InstanceStatus::Completed.is_terminal());
        assert!(InstanceStatus::Failed.is_terminal());
        assert!(InstanceStatus::Cancelled.is_terminal());
    }

    #[test]
    fn test_instance_status_from_i32() {
        assert_eq!(InstanceStatus::from(0), InstanceStatus::Unknown);
        assert_eq!(InstanceStatus::from(1), InstanceStatus::Pending);
        assert_eq!(InstanceStatus::from(2), InstanceStatus::Running);
        assert_eq!(InstanceStatus::from(3), InstanceStatus::Suspended);
        assert_eq!(InstanceStatus::from(4), InstanceStatus::Completed);
        assert_eq!(InstanceStatus::from(5), InstanceStatus::Failed);
        assert_eq!(InstanceStatus::from(6), InstanceStatus::Cancelled);
        assert_eq!(InstanceStatus::from(99), InstanceStatus::Unknown);
    }

    #[test]
    fn test_instance_status_to_i32() {
        assert_eq!(i32::from(InstanceStatus::Unknown), 0);
        assert_eq!(i32::from(InstanceStatus::Pending), 1);
        assert_eq!(i32::from(InstanceStatus::Running), 2);
        assert_eq!(i32::from(InstanceStatus::Suspended), 3);
        assert_eq!(i32::from(InstanceStatus::Completed), 4);
        assert_eq!(i32::from(InstanceStatus::Failed), 5);
        assert_eq!(i32::from(InstanceStatus::Cancelled), 6);
    }

    #[test]
    fn test_instance_status_serde() {
        let status = InstanceStatus::Running;
        let json = serde_json::to_string(&status).unwrap();
        assert_eq!(json, "\"running\"");

        let deserialized: InstanceStatus = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, InstanceStatus::Running);
    }

    // ========================================================================
    // SignalType tests
    // ========================================================================

    #[test]
    fn test_signal_type_to_i32() {
        assert_eq!(i32::from(SignalType::Cancel), 0);
        assert_eq!(i32::from(SignalType::Pause), 1);
    }

    #[test]
    fn test_signal_type_serde() {
        let signal = SignalType::Pause;
        let json = serde_json::to_string(&signal).unwrap();
        assert_eq!(json, "\"pause\"");

        let deserialized: SignalType = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, SignalType::Pause);
    }

    // ========================================================================
    // TerminationReason tests
    // ========================================================================

    #[test]
    fn test_termination_reason_from_str() {
        assert_eq!(
            TerminationReason::from_str("completed"),
            Some(TerminationReason::Completed)
        );
        assert_eq!(
            TerminationReason::from_str("application_error"),
            Some(TerminationReason::ApplicationError)
        );
        assert_eq!(
            TerminationReason::from_str("crashed"),
            Some(TerminationReason::Crashed)
        );
        assert_eq!(
            TerminationReason::from_str("timeout"),
            Some(TerminationReason::Timeout)
        );
        assert_eq!(
            TerminationReason::from_str("heartbeat_timeout"),
            Some(TerminationReason::HeartbeatTimeout)
        );
        assert_eq!(
            TerminationReason::from_str("cancelled"),
            Some(TerminationReason::Cancelled)
        );
        assert_eq!(
            TerminationReason::from_str("paused"),
            Some(TerminationReason::Paused)
        );
        assert_eq!(
            TerminationReason::from_str("sleeping"),
            Some(TerminationReason::Sleeping)
        );
        assert_eq!(TerminationReason::from_str("unknown"), None);
        assert_eq!(TerminationReason::from_str(""), None);
    }

    #[test]
    fn test_termination_reason_aborted_roundtrip() {
        let reason = TerminationReason::from_str("aborted").unwrap();
        assert_eq!(reason, TerminationReason::Aborted);
        assert_eq!(reason.as_str(), "aborted");
        let json = serde_json::to_string(&reason).unwrap();
        assert_eq!(json, "\"aborted\"");
        assert_eq!(
            serde_json::from_str::<TerminationReason>(&json).unwrap(),
            reason
        );
    }

    #[test]
    fn test_termination_reason_as_str() {
        assert_eq!(TerminationReason::Completed.as_str(), "completed");
        assert_eq!(
            TerminationReason::ApplicationError.as_str(),
            "application_error"
        );
        assert_eq!(TerminationReason::Crashed.as_str(), "crashed");
        assert_eq!(TerminationReason::Timeout.as_str(), "timeout");
        assert_eq!(
            TerminationReason::HeartbeatTimeout.as_str(),
            "heartbeat_timeout"
        );
        assert_eq!(TerminationReason::Cancelled.as_str(), "cancelled");
        assert_eq!(TerminationReason::Paused.as_str(), "paused");
        assert_eq!(TerminationReason::Sleeping.as_str(), "sleeping");
    }

    #[test]
    fn test_termination_reason_serde() {
        let reason = TerminationReason::ApplicationError;
        let json = serde_json::to_string(&reason).unwrap();
        assert_eq!(json, "\"application_error\"");

        let deserialized: TerminationReason = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, TerminationReason::ApplicationError);
    }

    #[test]
    fn test_termination_reason_roundtrip() {
        // Verify from_str and as_str are consistent
        for reason in [
            TerminationReason::Completed,
            TerminationReason::ApplicationError,
            TerminationReason::Crashed,
            TerminationReason::Timeout,
            TerminationReason::HeartbeatTimeout,
            TerminationReason::Cancelled,
            TerminationReason::Aborted,
            TerminationReason::Paused,
            TerminationReason::Sleeping,
        ] {
            let s = reason.as_str();
            let parsed = TerminationReason::from_str(s);
            assert_eq!(parsed, Some(reason));
        }
    }

    // ========================================================================
    // StartInstanceOptions tests
    // ========================================================================

    #[test]
    fn test_start_instance_options_builder() {
        let opts = StartInstanceOptions::new("image-123", "tenant-1")
            .with_instance_id("custom-id")
            .with_input(json!({"key": "value"}))
            .with_timeout(60);

        assert_eq!(opts.image_id, "image-123");
        assert_eq!(opts.tenant_id, "tenant-1");
        assert_eq!(opts.instance_id, Some("custom-id".to_string()));
        assert_eq!(opts.input, Some(json!({"key": "value"})));
        assert_eq!(opts.timeout_seconds, Some(60));
    }

    #[test]
    fn test_start_instance_options_defaults() {
        let opts = StartInstanceOptions::new("image-123", "tenant-1");

        assert_eq!(opts.image_id, "image-123");
        assert_eq!(opts.tenant_id, "tenant-1");
        assert!(opts.instance_id.is_none());
        assert!(opts.input.is_none());
        assert!(opts.timeout_seconds.is_none());
    }

    // ========================================================================
    // StopInstanceOptions tests
    // ========================================================================

    #[test]
    fn test_stop_instance_options_builder() {
        let opts = StopInstanceOptions::new("instance-123")
            .with_grace_period(10)
            .with_reason("User requested stop");

        assert_eq!(opts.instance_id, "instance-123");
        assert_eq!(opts.grace_period_seconds, 10);
        assert_eq!(opts.reason, "User requested stop");
    }

    #[test]
    fn test_stop_instance_options_defaults() {
        let opts = StopInstanceOptions::new("instance-123");

        assert_eq!(opts.instance_id, "instance-123");
        assert_eq!(opts.grace_period_seconds, 5);
        assert_eq!(opts.reason, "");
    }

    // ========================================================================
    // ListInstancesOptions tests
    // ========================================================================

    #[test]
    fn test_list_instances_options_builder() {
        let opts = ListInstancesOptions::new()
            .with_tenant_id("tenant-1")
            .with_status(InstanceStatus::Running)
            .with_limit(50)
            .with_offset(10);

        assert_eq!(opts.tenant_id, Some("tenant-1".to_string()));
        assert_eq!(opts.statuses, vec![InstanceStatus::Running]);
        assert_eq!(opts.limit, 50);
        assert_eq!(opts.offset, 10);
    }

    #[test]
    fn test_list_instances_options_with_statuses() {
        let opts = ListInstancesOptions::new()
            .with_statuses([InstanceStatus::Failed, InstanceStatus::Cancelled]);

        assert_eq!(
            opts.statuses,
            vec![InstanceStatus::Failed, InstanceStatus::Cancelled]
        );
    }

    #[test]
    fn test_list_instances_options_with_statuses_collapses_repeats() {
        // `failed` and `timeout` both map to Failed upstream, so the same status
        // can arrive twice.
        let opts = ListInstancesOptions::new().with_statuses([
            InstanceStatus::Failed,
            InstanceStatus::Failed,
            InstanceStatus::Cancelled,
        ]);

        assert_eq!(
            opts.statuses,
            vec![InstanceStatus::Failed, InstanceStatus::Cancelled]
        );
    }

    #[test]
    fn test_list_instances_options_with_status_replaces_statuses() {
        let opts = ListInstancesOptions::new()
            .with_statuses([InstanceStatus::Failed, InstanceStatus::Cancelled])
            .with_status(InstanceStatus::Running);

        assert_eq!(opts.statuses, vec![InstanceStatus::Running]);
    }

    #[test]
    fn test_list_instances_options_defaults() {
        let opts = ListInstancesOptions::new();

        assert!(opts.tenant_id.is_none());
        assert!(opts.statuses.is_empty());
        assert!(opts.image_id.is_none());
        assert!(opts.created_after.is_none());
        assert!(opts.created_before.is_none());
        assert!(opts.finished_after.is_none());
        assert!(opts.finished_before.is_none());
        assert!(opts.order_by.is_none());
        assert_eq!(opts.limit, 100);
        assert_eq!(opts.offset, 0);
    }

    #[test]
    fn test_list_instances_options_with_image_id() {
        let opts = ListInstancesOptions::new().with_image_id("image-123");

        assert_eq!(opts.image_id, Some("image-123".to_string()));
    }

    #[test]
    fn test_list_instances_options_with_date_filters() {
        use chrono::TimeZone;

        let created_after = Utc.with_ymd_and_hms(2024, 1, 1, 0, 0, 0).unwrap();
        let created_before = Utc.with_ymd_and_hms(2024, 12, 31, 23, 59, 59).unwrap();
        let finished_after = Utc.with_ymd_and_hms(2024, 6, 1, 0, 0, 0).unwrap();
        let finished_before = Utc.with_ymd_and_hms(2024, 6, 30, 23, 59, 59).unwrap();

        let opts = ListInstancesOptions::new()
            .with_created_after(created_after)
            .with_created_before(created_before)
            .with_finished_after(finished_after)
            .with_finished_before(finished_before);

        assert_eq!(opts.created_after, Some(created_after));
        assert_eq!(opts.created_before, Some(created_before));
        assert_eq!(opts.finished_after, Some(finished_after));
        assert_eq!(opts.finished_before, Some(finished_before));
    }

    #[test]
    fn test_list_instances_options_with_order_by() {
        let opts = ListInstancesOptions::new().with_order_by(ListInstancesOrder::FinishedAtDesc);

        assert_eq!(opts.order_by, Some(ListInstancesOrder::FinishedAtDesc));
    }

    #[test]
    fn test_list_instances_order_as_str() {
        assert_eq!(
            ListInstancesOrder::CreatedAtDesc.as_str(),
            "created_at_desc"
        );
        assert_eq!(ListInstancesOrder::CreatedAtAsc.as_str(), "created_at_asc");
        assert_eq!(
            ListInstancesOrder::FinishedAtDesc.as_str(),
            "finished_at_desc"
        );
        assert_eq!(
            ListInstancesOrder::FinishedAtAsc.as_str(),
            "finished_at_asc"
        );
        assert_eq!(
            ListInstancesOrder::StartedAtDesc.as_str(),
            "started_at_desc"
        );
        assert_eq!(ListInstancesOrder::StartedAtAsc.as_str(), "started_at_asc");
    }

    #[test]
    fn test_list_instances_order_serde() {
        let order = ListInstancesOrder::FinishedAtDesc;
        let json = serde_json::to_string(&order).unwrap();
        assert_eq!(json, "\"finished_at_desc\"");

        let deserialized: ListInstancesOrder = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, ListInstancesOrder::FinishedAtDesc);
    }

    // ========================================================================
    // RegisterImageStreamOptions tests
    // ========================================================================

    #[test]
    fn test_register_image_stream_options_builder() {
        let opts = RegisterImageStreamOptions::new("tenant-1", "my-image", 1024)
            .with_description("Streaming image")
            .with_metadata(json!({"tag": "latest"}))
            .with_sha256("abc123");

        assert_eq!(opts.tenant_id, "tenant-1");
        assert_eq!(opts.name, "my-image");
        assert_eq!(opts.binary_size, 1024);
        assert_eq!(opts.description, Some("Streaming image".to_string()));
        assert_eq!(opts.metadata, Some(json!({"tag": "latest"})));
        assert_eq!(opts.sha256, Some("abc123".to_string()));
    }

    // ========================================================================
    // ListImagesOptions tests
    // ========================================================================

    #[test]
    fn test_list_images_options_builder() {
        let opts = ListImagesOptions::new()
            .with_tenant_id("tenant-1")
            .with_limit(25)
            .with_offset(5);

        assert_eq!(opts.tenant_id, Some("tenant-1".to_string()));
        assert_eq!(opts.limit, 25);
        assert_eq!(opts.offset, 5);
    }

    #[test]
    fn test_list_images_options_defaults() {
        let opts = ListImagesOptions::new();

        assert!(opts.tenant_id.is_none());
        assert_eq!(opts.limit, 100);
        assert_eq!(opts.offset, 0);
    }

    // ========================================================================
    // AgentInfo tests
    // ========================================================================

    #[test]
    fn test_agent_info_serde() {
        let agent = AgentInfo {
            id: "http".to_string(),
            name: "HTTP Agent".to_string(),
            description: "Makes HTTP requests".to_string(),
            has_side_effects: true,
            supports_connections: true,
            integration_ids: vec!["bearer".to_string(), "basic".to_string()],
            capabilities: vec![CapabilityInfo {
                id: "http-request".to_string(),
                name: "http-request".to_string(),
                display_name: Some("HTTP Request".to_string()),
                description: Some("Make an HTTP request".to_string()),
                has_side_effects: true,
                is_idempotent: false,
                rate_limited: true,
            }],
        };

        let json = serde_json::to_string(&agent).unwrap();
        let deserialized: AgentInfo = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.id, "http");
        assert_eq!(deserialized.integration_ids.len(), 2);
        assert_eq!(deserialized.capabilities.len(), 1);
        assert_eq!(deserialized.capabilities[0].id, "http-request");
    }

    // ========================================================================
    // CapabilityField tests
    // ========================================================================

    #[test]
    fn test_capability_field_serde() {
        let field = CapabilityField {
            name: "url".to_string(),
            field_type: "string".to_string(),
            display_name: Some("URL".to_string()),
            description: Some("The request URL".to_string()),
            required: true,
            default_value: None,
            example: Some("/api/users".to_string()),
        };

        let json = serde_json::to_string(&field).unwrap();
        let deserialized: CapabilityField = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.name, "url");
        assert_eq!(deserialized.field_type, "string");
        assert!(deserialized.required);
        assert_eq!(deserialized.example, Some("/api/users".to_string()));
    }

    #[test]
    fn test_capability_field_with_default() {
        let field = CapabilityField {
            name: "method".to_string(),
            field_type: "string".to_string(),
            display_name: None,
            description: None,
            required: false,
            default_value: Some(json!("GET")),
            example: None,
        };

        assert!(!field.required);
        assert_eq!(field.default_value, Some(json!("GET")));
    }

    // ========================================================================
    // InstanceInfo tests (with metrics)
    // ========================================================================

    #[test]
    fn test_instance_info_with_metrics() {
        let info = InstanceInfo {
            waiting_for: None,
            run_label: None,
            parent_instance_id: None,
            instance_id: "inst-123".to_string(),
            image_id: "img-456".to_string(),
            image_name: "my-workflow:v1".to_string(),
            tenant_id: "tenant-1".to_string(),
            status: InstanceStatus::Completed,
            checkpoint_id: None,
            created_at: Utc::now(),
            started_at: Some(Utc::now()),
            finished_at: Some(Utc::now()),
            input: None,
            output: Some(json!({"result": "success"})),
            error: None,
            stderr: None,
            retry_count: 0,
            max_retries: 3,
            memory_peak_bytes: Some(536_870_912), // 512 MB
            cpu_usage_usec: Some(1_500_000),      // 1.5 seconds
            termination_reason: Some(TerminationReason::Completed),
            suspension_reason: None,
            exit_code: Some(0),
            retried_at: None,
            retried_from_step: None,
        };

        assert_eq!(info.memory_peak_bytes, Some(536_870_912));
        assert_eq!(info.cpu_usage_usec, Some(1_500_000));
        assert_eq!(info.termination_reason, Some(TerminationReason::Completed));
        assert_eq!(info.exit_code, Some(0));
    }

    #[test]
    fn test_instance_info_without_metrics() {
        let info = InstanceInfo {
            waiting_for: None,
            run_label: None,
            parent_instance_id: None,
            instance_id: "inst-123".to_string(),
            image_id: "img-456".to_string(),
            image_name: "my-workflow:v1".to_string(),
            tenant_id: "tenant-1".to_string(),
            status: InstanceStatus::Running,
            checkpoint_id: None,
            created_at: Utc::now(),
            started_at: Some(Utc::now()),
            finished_at: None,
            input: Some(json!({"key": "value"})),
            output: None,
            error: None,
            stderr: None,
            retry_count: 0,
            max_retries: 3,
            memory_peak_bytes: None,
            cpu_usage_usec: None,
            termination_reason: None, // Running, no termination yet
            suspension_reason: None,
            exit_code: None,
            retried_at: None,
            retried_from_step: None,
        };

        assert!(info.memory_peak_bytes.is_none());
        assert!(info.cpu_usage_usec.is_none());
        assert!(info.termination_reason.is_none());
        assert!(info.exit_code.is_none());
    }

    #[test]
    fn test_instance_info_serde_with_metrics() {
        let info = InstanceInfo {
            waiting_for: None,
            run_label: None,
            parent_instance_id: None,
            instance_id: "inst-123".to_string(),
            image_id: "img-456".to_string(),
            image_name: "workflow".to_string(),
            tenant_id: "tenant-1".to_string(),
            status: InstanceStatus::Completed,
            checkpoint_id: None,
            created_at: Utc::now(),
            started_at: Some(Utc::now()),
            finished_at: Some(Utc::now()),
            input: None,
            output: Some(json!("done")),
            error: None,
            stderr: None,
            retry_count: 1,
            max_retries: 3,
            memory_peak_bytes: Some(1_073_741_824), // 1 GB
            cpu_usage_usec: Some(5_000_000),        // 5 seconds
            termination_reason: Some(TerminationReason::Completed),
            suspension_reason: None,
            exit_code: Some(0),
            retried_at: None,
            retried_from_step: None,
        };

        let json_str = serde_json::to_string(&info).unwrap();
        let deserialized: InstanceInfo = serde_json::from_str(&json_str).unwrap();

        assert_eq!(deserialized.instance_id, "inst-123");
        assert_eq!(deserialized.memory_peak_bytes, Some(1_073_741_824));
        assert_eq!(deserialized.cpu_usage_usec, Some(5_000_000));
        assert_eq!(
            deserialized.termination_reason,
            Some(TerminationReason::Completed)
        );
        assert_eq!(deserialized.exit_code, Some(0));
    }

    #[test]
    fn test_instance_info_with_stderr() {
        let info = InstanceInfo {
            waiting_for: None,
            run_label: None,
            parent_instance_id: None,
            instance_id: "inst-123".to_string(),
            image_id: "img-456".to_string(),
            image_name: "my-workflow:v1".to_string(),
            tenant_id: "tenant-1".to_string(),
            status: InstanceStatus::Failed,
            checkpoint_id: None,
            created_at: Utc::now(),
            started_at: Some(Utc::now()),
            finished_at: Some(Utc::now()),
            input: None,
            output: None,
            error: Some("Connection refused".to_string()),
            stderr: Some("thread 'main' panicked at 'assertion failed'".to_string()),
            retry_count: 3,
            max_retries: 3,
            memory_peak_bytes: None,
            cpu_usage_usec: None,
            termination_reason: Some(TerminationReason::ApplicationError),
            suspension_reason: None,
            exit_code: Some(1),
            retried_at: None,
            retried_from_step: None,
        };

        assert_eq!(info.error, Some("Connection refused".to_string()));
        assert_eq!(
            info.stderr,
            Some("thread 'main' panicked at 'assertion failed'".to_string())
        );
        assert_eq!(
            info.termination_reason,
            Some(TerminationReason::ApplicationError)
        );
        assert_eq!(info.exit_code, Some(1));
    }

    // ========================================================================
    // StepStatus tests
    // ========================================================================

    #[test]
    fn test_step_status_from_i32() {
        assert_eq!(StepStatus::from(0), StepStatus::Running);
        assert_eq!(StepStatus::from(1), StepStatus::Completed);
        assert_eq!(StepStatus::from(2), StepStatus::Failed);
        assert_eq!(StepStatus::from(99), StepStatus::Running); // Unknown defaults to Running
    }

    #[test]
    fn test_step_status_to_i32() {
        assert_eq!(i32::from(StepStatus::Running), 0);
        assert_eq!(i32::from(StepStatus::Completed), 1);
        assert_eq!(i32::from(StepStatus::Failed), 2);
    }

    #[test]
    fn test_step_status_serde() {
        let status = StepStatus::Failed;
        let json = serde_json::to_string(&status).unwrap();
        assert_eq!(json, "\"failed\"");

        let deserialized: StepStatus = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, StepStatus::Failed);
    }

    // ========================================================================
    // StepSortOrder tests
    // ========================================================================

    #[test]
    fn test_step_sort_order_default() {
        assert_eq!(StepSortOrder::default(), StepSortOrder::Desc);
    }

    #[test]
    fn test_step_sort_order_as_str() {
        assert_eq!(StepSortOrder::Desc.as_str(), "desc");
        assert_eq!(StepSortOrder::Asc.as_str(), "asc");
    }

    #[test]
    fn test_step_sort_order_serde() {
        let order = StepSortOrder::Asc;
        let json = serde_json::to_string(&order).unwrap();
        assert_eq!(json, "\"asc\"");

        let deserialized: StepSortOrder = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, StepSortOrder::Asc);
    }

    // ========================================================================
    // ListStepSummariesOptions tests
    // ========================================================================

    #[test]
    fn test_list_step_summaries_options_builder() {
        let opts = ListStepSummariesOptions::new()
            .with_status(StepStatus::Failed)
            .with_step_type("Http")
            .with_scope_id("sc_main")
            .with_step_ids(["step-a", "step-b"])
            .with_limit(50)
            .with_offset(10);

        assert_eq!(opts.status, Some(StepStatus::Failed));
        assert_eq!(opts.step_type, Some("Http".to_string()));
        assert_eq!(opts.scope_id, Some("sc_main".to_string()));
        assert_eq!(
            opts.step_ids,
            Some(vec!["step-a".to_string(), "step-b".to_string()])
        );
        assert_eq!(opts.limit, Some(50));
        assert_eq!(opts.offset, Some(10));
    }

    #[test]
    fn test_list_step_summaries_options_defaults() {
        let opts = ListStepSummariesOptions::new();

        assert!(opts.status.is_none());
        assert!(opts.step_type.is_none());
        assert!(opts.scope_id.is_none());
        assert!(opts.parent_scope_id.is_none());
        assert!(!opts.root_scopes_only);
        assert!(opts.step_ids.is_none());
        assert!(opts.sort_order.is_none());
        assert!(opts.limit.is_none());
        assert!(opts.offset.is_none());
    }

    #[test]
    fn test_list_step_summaries_options_root_scopes_only() {
        let opts = ListStepSummariesOptions::new()
            .with_root_scopes_only()
            .with_sort_order(StepSortOrder::Asc);

        assert!(opts.root_scopes_only);
        assert_eq!(opts.sort_order, Some(StepSortOrder::Asc));
    }

    #[test]
    fn test_list_step_summaries_options_parent_scope() {
        let opts = ListStepSummariesOptions::new().with_parent_scope_id("sc_parent_123");

        assert_eq!(opts.parent_scope_id, Some("sc_parent_123".to_string()));
    }

    // ========================================================================
    // StepSummary tests
    // ========================================================================

    #[test]
    fn test_step_summary_serde() {
        let summary = StepSummary {
            step_id: "step-123".to_string(),
            step_name: Some("Fetch Orders".to_string()),
            step_type: "Http".to_string(),
            status: StepStatus::Completed,
            started_at: Utc::now(),
            completed_at: Some(Utc::now()),
            duration_ms: Some(150),
            launched_at_ms: None,
            settled_at_ms: None,
            inputs: Some(json!({"url": "/api/orders"})),
            outputs: Some(json!({"count": 42})),
            error: None,
            scope_id: Some("sc_main".to_string()),
            parent_scope_id: None,
        };

        let json = serde_json::to_string(&summary).unwrap();
        let deserialized: StepSummary = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.step_id, "step-123");
        assert_eq!(deserialized.step_name, Some("Fetch Orders".to_string()));
        assert_eq!(deserialized.step_type, "Http");
        assert_eq!(deserialized.status, StepStatus::Completed);
        assert_eq!(deserialized.duration_ms, Some(150));
    }

    #[test]
    fn test_step_summary_running_step() {
        let summary = StepSummary {
            step_id: "step-456".to_string(),
            step_name: None,
            step_type: "Transform".to_string(),
            status: StepStatus::Running,
            started_at: Utc::now(),
            completed_at: None,
            duration_ms: None,
            launched_at_ms: None,
            settled_at_ms: None,
            inputs: Some(json!({"data": [1, 2, 3]})),
            outputs: None,
            error: None,
            scope_id: None,
            parent_scope_id: None,
        };

        assert_eq!(summary.status, StepStatus::Running);
        assert!(summary.completed_at.is_none());
        assert!(summary.duration_ms.is_none());
        assert!(summary.outputs.is_none());
    }

    #[test]
    fn test_step_summary_failed_step() {
        let summary = StepSummary {
            step_id: "step-789".to_string(),
            step_name: Some("Call External API".to_string()),
            step_type: "Http".to_string(),
            status: StepStatus::Failed,
            started_at: Utc::now(),
            completed_at: Some(Utc::now()),
            duration_ms: Some(5000),
            launched_at_ms: None,
            settled_at_ms: None,
            inputs: Some(json!({"url": "/api/external"})),
            outputs: None,
            error: Some(json!({"message": "Connection timeout", "code": "ETIMEDOUT"})),
            scope_id: Some("sc_retry_0".to_string()),
            parent_scope_id: Some("sc_main".to_string()),
        };

        assert_eq!(summary.status, StepStatus::Failed);
        assert!(summary.error.is_some());
        assert_eq!(
            summary.error.as_ref().unwrap()["message"],
            "Connection timeout"
        );
    }

    // ========================================================================
    // ListStepSummariesResult tests
    // ========================================================================

    #[test]
    fn test_list_step_summaries_result_serde() {
        let result = ListStepSummariesResult {
            steps: vec![StepSummary {
                step_id: "step-1".to_string(),
                step_name: None,
                step_type: "Transform".to_string(),
                status: StepStatus::Completed,
                started_at: Utc::now(),
                completed_at: Some(Utc::now()),
                duration_ms: Some(10),
                launched_at_ms: None,
                settled_at_ms: None,
                inputs: None,
                outputs: None,
                error: None,
                scope_id: None,
                parent_scope_id: None,
            }],
            total_count: 1,
            limit: 100,
            offset: 0,
        };

        let json = serde_json::to_string(&result).unwrap();
        let deserialized: ListStepSummariesResult = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.steps.len(), 1);
        assert_eq!(deserialized.total_count, 1);
        assert_eq!(deserialized.limit, 100);
        assert_eq!(deserialized.offset, 0);
    }

    // ========================================================================
    // MetricsGranularity
    // ========================================================================

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(secs, 0).expect("timestamp in range")
    }

    #[test]
    fn granularity_parses_the_named_widths() {
        for raw in ["hourly", "hour", "HOURLY", "  Hourly  "] {
            assert_eq!(raw.parse(), Ok(MetricsGranularity::Hourly), "{raw}");
        }
        for raw in ["daily", "day", "DAY"] {
            assert_eq!(raw.parse(), Ok(MetricsGranularity::Daily), "{raw}");
        }
    }

    #[test]
    fn granularity_parses_count_unit_widths() {
        let cases = [
            ("30s", 30),
            ("1m", 60),
            ("6m", 360),
            ("24m", 1_440),
            ("2h", 7_200),
            ("6h", 21_600),
            ("7d", 604_800),
        ];
        for (raw, seconds) in cases {
            assert_eq!(
                raw.parse(),
                Ok(MetricsGranularity::Seconds(seconds)),
                "{raw}"
            );
        }
    }

    #[test]
    fn granularity_rejects_nonsense_and_zero() {
        // A zero width would divide by zero inside the aggregation query, so it
        // has to fail at parse time rather than reach the database.
        for raw in ["", "0m", "0s", "5x", "m", "-1m", "1.5h", "hourlyish"] {
            assert!(raw.parse::<MetricsGranularity>().is_err(), "{raw} parsed");
        }
    }

    #[test]
    fn granularity_seconds_are_the_declared_widths() {
        assert_eq!(MetricsGranularity::Hourly.seconds(), 3_600);
        assert_eq!(MetricsGranularity::Daily.seconds(), 86_400);
        assert_eq!(MetricsGranularity::Seconds(360).seconds(), 360);
    }

    #[test]
    fn granularity_display_keeps_the_existing_wire_strings() {
        // These two reach API responses and report rows. Adding the third
        // variant must not change what an existing caller sees.
        assert_eq!(MetricsGranularity::Hourly.to_string(), "hourly");
        assert_eq!(MetricsGranularity::Daily.to_string(), "daily");
    }

    #[test]
    fn granularity_display_humanises_widths() {
        let cases = [
            (30, "30s"),
            (60, "1m"),
            (360, "6m"),
            (1_440, "24m"),
            (7_200, "2h"),
            (21_600, "6h"),
            (86_400, "1d"),
            (90, "90s"),
        ];
        for (seconds, expected) in cases {
            assert_eq!(
                MetricsGranularity::Seconds(seconds).to_string(),
                expected,
                "{seconds}"
            );
        }
    }

    #[test]
    fn granularity_display_round_trips_through_parse() {
        for granularity in [
            MetricsGranularity::Hourly,
            MetricsGranularity::Daily,
            MetricsGranularity::Seconds(60),
            MetricsGranularity::Seconds(360),
            MetricsGranularity::Seconds(7_200),
        ] {
            let printed = granularity.to_string();
            let reparsed: MetricsGranularity = printed.parse().expect(&printed);
            assert_eq!(
                reparsed.seconds(),
                granularity.seconds(),
                "{printed} lost its width"
            );
        }
    }

    #[test]
    fn granularity_from_seconds_rejects_zero() {
        assert_eq!(MetricsGranularity::from_seconds(0), None);
        assert_eq!(
            MetricsGranularity::from_seconds(1),
            Some(MetricsGranularity::Seconds(1))
        );
    }

    #[test]
    fn bucket_count_matches_an_aligned_window() {
        // An hour of one-minute buckets: the spine is inclusive of both ends,
        // so 60 whole buckets means 61 series entries.
        let start = at(0);
        let end = at(3_600);
        assert_eq!(MetricsGranularity::Seconds(60).bucket_count(start, end), 61);
    }

    #[test]
    fn bucket_count_includes_the_partial_bucket_a_window_starts_inside() {
        // Start 30 seconds into a minute. The query floors the first bucket
        // down, so that partial bucket is built and must be counted - otherwise
        // a request could pass the cap and then exceed it.
        let start = at(30);
        let end = at(3_600);
        assert_eq!(MetricsGranularity::Seconds(60).bucket_count(start, end), 61);
    }

    #[test]
    fn bucket_count_covers_the_console_periods() {
        let cases = [
            (3_600_i64, MetricsGranularity::Seconds(60), 61),
            (86_400, MetricsGranularity::Seconds(360), 241),
            (7 * 86_400, MetricsGranularity::Seconds(1_440), 421),
            (30 * 86_400, MetricsGranularity::Seconds(7_200), 361),
            (90 * 86_400, MetricsGranularity::Seconds(21_600), 361),
        ];
        for (span, granularity, expected) in cases {
            let count = granularity.bucket_count(at(0), at(span));
            assert_eq!(count, expected, "{granularity} over {span}s");
            assert!(
                count <= MAX_METRIC_BUCKETS,
                "{granularity} over {span}s exceeds the cap at {count}"
            );
        }
    }

    #[test]
    fn bucket_count_catches_the_shape_the_cap_exists_for() {
        // One-minute buckets over ninety days: 129,601 spine rows.
        let count = MetricsGranularity::Seconds(60).bucket_count(at(0), at(90 * 86_400));
        assert_eq!(count, 129_601);
        assert!(count > MAX_METRIC_BUCKETS);
    }

    #[test]
    fn bucket_count_is_one_at_the_cap_boundary() {
        // Exactly MAX buckets is allowed; one more is not.
        let width = 60;
        let span = (MAX_METRIC_BUCKETS - 1) * i64::from(width);
        let granularity = MetricsGranularity::Seconds(width);
        assert_eq!(
            granularity.bucket_count(at(0), at(span)),
            MAX_METRIC_BUCKETS
        );
        assert_eq!(
            granularity.bucket_count(at(0), at(span + i64::from(width))),
            MAX_METRIC_BUCKETS + 1
        );
    }

    #[test]
    fn bucket_count_never_goes_negative_for_an_inverted_window() {
        assert_eq!(
            MetricsGranularity::Seconds(60).bucket_count(at(3_600), at(0)),
            1
        );
    }
}

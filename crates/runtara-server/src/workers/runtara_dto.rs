//! Conversions between Runtara SDK types and local DTOs.
//!
//! Helpers for translating between `runtara-management-sdk` instance
//! representations and the server-side `WorkflowInstanceDto`
//! / `ExecutionWithMetadata` shapes used by HTTP handlers.
//!
//! Previously housed inside `api/services/executions.rs`; extracted so the
//! shared `ExecutionEngine` can use them without pulling in the legacy
//! service.

use crate::runtime_types::{InstanceInfo, InstanceStatus as RuntaraInstanceStatus};
use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::api::dto::executions::RunStatus;
use crate::api::dto::workflows::{InstanceInputs, WorkflowInstanceDto};
use crate::runtime_client::RuntimeClient;
use crate::types::{ExecutionStatus, SuspensionReason, TerminationType};

/// Classify an instance summary or detail into its 8-way M4 `RunStatus`.
pub fn instance_display_status(
    status: RuntaraInstanceStatus,
    termination_reason: Option<crate::runtime_types::TerminationReason>,
    wake_reason: Option<&str>,
    retried_at: Option<DateTime<Utc>>,
) -> RunStatus {
    match status {
        RuntaraInstanceStatus::Completed => RunStatus::Completed,
        RuntaraInstanceStatus::Cancelled => RunStatus::Cancelled,
        RuntaraInstanceStatus::Failed => RunStatus::Failed,
        RuntaraInstanceStatus::Suspended
            if termination_reason.is_none() && wake_reason.is_none() =>
        {
            RunStatus::Paused
        }
        RuntaraInstanceStatus::Pending | RuntaraInstanceStatus::Running if retried_at.is_some() => {
            RunStatus::Retrying
        }
        RuntaraInstanceStatus::Suspended
            if retried_at.is_some() && wake_reason == Some("manual_resume") =>
        {
            RunStatus::Retrying
        }
        RuntaraInstanceStatus::Suspended => RunStatus::Suspended,
        RuntaraInstanceStatus::Pending
        | RuntaraInstanceStatus::Running
        | RuntaraInstanceStatus::Unknown => RunStatus::Running,
    }
}

/// Derive M4 `RunStatus` from an enriched `WorkflowInstanceDto`.
pub fn workflow_instance_display_status(dto: &WorkflowInstanceDto) -> RunStatus {
    match dto.status {
        ExecutionStatus::Completed => RunStatus::Completed,
        ExecutionStatus::Cancelled => RunStatus::Cancelled,
        ExecutionStatus::Failed | ExecutionStatus::Timeout => RunStatus::Failed,
        ExecutionStatus::Suspended => match dto.suspension_reason {
            Some(SuspensionReason::Paused) => RunStatus::Paused,
            None if dto.retried_at.is_some() => RunStatus::Retrying,
            _ => RunStatus::Suspended,
        },
        ExecutionStatus::Queued | ExecutionStatus::Compiling | ExecutionStatus::Running => {
            if dto.retried_at.is_some() {
                RunStatus::Retrying
            } else {
                RunStatus::Running
            }
        }
    }
}

/// Map core `TerminationReason` to public API `TerminationType`.
pub fn map_termination_type(
    reason: Option<crate::runtime_types::TerminationReason>,
    status: ExecutionStatus,
) -> Option<TerminationType> {
    use crate::runtime_types::TerminationReason as TR;
    match reason {
        Some(TR::Completed) => Some(TerminationType::NormalCompletion),
        Some(TR::Cancelled | TR::Aborted) => Some(TerminationType::UserInitiated),
        Some(TR::LaunchQueueTimeout) => Some(TerminationType::QueueTimeout),
        Some(TR::Timeout | TR::HeartbeatTimeout) => Some(TerminationType::ExecutionTimeout),
        Some(TR::ApplicationError | TR::Crashed | TR::StartGateFailed) => {
            Some(TerminationType::SystemError)
        }
        _ => match status {
            ExecutionStatus::Completed => Some(TerminationType::NormalCompletion),
            ExecutionStatus::Cancelled => Some(TerminationType::UserInitiated),
            ExecutionStatus::Timeout => Some(TerminationType::ExecutionTimeout),
            ExecutionStatus::Failed => Some(TerminationType::SystemError),
            _ => None,
        },
    }
}

/// Compute non-negative millisecond duration when terminal, or `None` when live.
pub fn terminal_duration_ms(
    status: ExecutionStatus,
    created_at: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
) -> Option<i64> {
    if !status.is_terminal() {
        return None;
    }
    let start = started_at.unwrap_or(created_at);
    let end = finished_at.unwrap_or(start);
    Some((end - start).num_milliseconds().max(0))
}

/// Human-readable status subtitle shared by `RunSummary` and `RunDetail`.
pub fn format_status_text(
    status: RunStatus,
    error: Option<&str>,
    suspension_reason: Option<SuspensionReason>,
    failed_step: Option<i32>,
    retried_from_step: Option<i32>,
) -> Option<String> {
    match status {
        RunStatus::Failed => {
            if let Some(step) = failed_step {
                if let Some(err) = error.filter(|s| !s.trim().is_empty()) {
                    Some(format!("Failed at step {step}: {err}"))
                } else {
                    Some(format!("Failed at step {step}"))
                }
            } else {
                error
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string)
                    .or_else(|| Some("Failed".to_string()))
            }
        }
        RunStatus::Suspended => Some(match suspension_reason {
            Some(SuspensionReason::WaitingSignal) => "Waiting for decision".to_string(),
            Some(SuspensionReason::WaitingInstances) => "Waiting for child runs".to_string(),
            Some(SuspensionReason::Sleeping) => "Waiting on delay".to_string(),
            _ => "Waiting".to_string(),
        }),
        RunStatus::Paused => Some("Paused".to_string()),
        RunStatus::Retrying => Some(match retried_from_step {
            Some(step) => format!("Retrying from step {step}"),
            None => "Retrying".to_string(),
        }),
        RunStatus::Cancelled => Some("Stopped".to_string()),
        _ => None,
    }
}

/// Normalize a persisted `trigger_event` JSON payload into the UI `startedBy` label.
pub fn started_by_from_trigger_event(
    trigger_event: &Value,
    parent_instance_id: Option<&str>,
) -> String {
    if parent_instance_id.is_some() {
        return "child_run".to_string();
    }
    match trigger_event
        .pointer("/trigger/type")
        .and_then(Value::as_str)
    {
        Some("cron") => "schedule".to_string(),
        Some("http_event" | "app_webhook" | "email") => "webhook".to_string(),
        Some("http_api" | "session" | "chat" | "replay") | None => "manual".to_string(),
        Some(other) => other.to_string(),
    }
}

/// The person who asked for a run (their subject), from its persisted `trigger_event`.
pub fn started_by_user_from_trigger_event(trigger_event: &Value) -> Option<String> {
    trigger_event
        .get("startedByUser")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// Extended execution data with metadata from the workflow record.
///
/// Used when fetching a single execution with full details.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct ExecutionWithMetadata {
    pub instance: WorkflowInstanceDto,
    pub workflow_name: Option<String>,
    pub workflow_description: Option<String>,
    pub worker_id: Option<String>,
    pub retry_count: Option<i32>,
    pub max_retries: Option<i32>,
    pub additional_metadata: Option<Value>,
    pub error_message: Option<String>,
    pub started_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
}

/// Convert Runtara instance status to the local `ExecutionStatus` enum.
pub fn runtara_status_to_execution_status(status: RuntaraInstanceStatus) -> ExecutionStatus {
    match status {
        RuntaraInstanceStatus::Unknown => ExecutionStatus::Queued,
        RuntaraInstanceStatus::Pending => ExecutionStatus::Queued,
        RuntaraInstanceStatus::Running => ExecutionStatus::Running,
        RuntaraInstanceStatus::Suspended => ExecutionStatus::Suspended,
        RuntaraInstanceStatus::Completed => ExecutionStatus::Completed,
        RuntaraInstanceStatus::Failed => ExecutionStatus::Failed,
        RuntaraInstanceStatus::Cancelled => ExecutionStatus::Cancelled,
    }
}

/// Convert a local execution status string to its Runtara counterpart.
pub fn execution_status_to_runtara(status: &str) -> Option<RuntaraInstanceStatus> {
    match status {
        "queued" => Some(RuntaraInstanceStatus::Pending),
        "compiling" => Some(RuntaraInstanceStatus::Pending), // No direct equivalent
        "running" => Some(RuntaraInstanceStatus::Running),
        "suspended" => Some(RuntaraInstanceStatus::Suspended),
        "completed" => Some(RuntaraInstanceStatus::Completed),
        "failed" | "timeout" => Some(RuntaraInstanceStatus::Failed),
        "cancelled" => Some(RuntaraInstanceStatus::Cancelled),
        _ => None,
    }
}

/// Convert a set of local execution statuses to the Runtara statuses a listing
/// should match.
///
/// The mapping is many-to-one — `queued` and `compiling` both mean `Pending`,
/// `failed` and `timeout` both mean `Failed` — so repeats are collapsed and the
/// result can be shorter than the input. Unrecognized entries are dropped;
/// callers validate the vocabulary before getting here.
pub fn execution_statuses_to_runtara(statuses: &[String]) -> Vec<RuntaraInstanceStatus> {
    let mut mapped: Vec<RuntaraInstanceStatus> = Vec::new();
    for status in statuses {
        if let Some(runtara_status) = execution_status_to_runtara(status)
            && !mapped.contains(&runtara_status)
        {
            mapped.push(runtara_status);
        }
    }
    mapped
}

/// Execution duration in seconds derived from the instance timestamps.
///
/// Returns `None` unless both timestamps are present and `finished_at` is at
/// or after `started_at`. A relaunched/resumed run can briefly carry a
/// `finished_at` stamped by an earlier suspend that predates its current
/// `started_at`; such a row would otherwise report a negative duration, so it
/// is dropped here rather than surfaced to the UI.
fn duration_seconds(
    started_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
) -> Option<f64> {
    let (start, end) = started_at.zip(finished_at)?;
    let ms = (end - start).num_milliseconds();
    (ms >= 0).then(|| ms as f64 / 1000.0)
}

/// Enrich authorized execution rows from one authoritative request snapshot.
/// Suspended and paused waits remain eligible. Failure propagates to the
/// enclosing response instead of presenting unknown state as no pending input.
pub async fn enrich_pending_input(
    instances: &mut [WorkflowInstanceDto],
    client: &RuntimeClient,
    tenant_id: &str,
) -> runtara_core::persistence::inputs::InputResult<()> {
    let ids: Vec<_> = instances
        .iter()
        .map(|instance| instance.id.clone())
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let pending = client.instances_with_open_inputs(tenant_id, &ids).await?;
    // Apply only after the entire lookup succeeded; never leave partial flags.
    for instance in instances {
        instance.has_pending_input = pending.contains(&instance.id);
    }
    Ok(())
}

/// Convert Runtara `InstanceSummary` to `WorkflowInstanceDto` with workflow
/// info from a database lookup.
pub fn runtara_instance_to_dto_with_info(
    inst: crate::runtime_types::InstanceSummary,
    workflow_id: String,
    version: i32,
    workflow_name: Option<String>,
) -> WorkflowInstanceDto {
    // Convert to execution status
    let status = runtara_status_to_execution_status(inst.status);

    // Calculate execution duration if available (dropping negatives from a
    // stale suspend `finished_at` on a resumed run).
    let execution_duration_seconds = duration_seconds(inst.started_at, inst.finished_at);

    let terminal_ms =
        terminal_duration_ms(status, inst.created_at, inst.started_at, inst.finished_at);
    let started_at_str = inst.started_at.unwrap_or(inst.created_at).to_rfc3339();
    let created_str = inst.created_at.to_rfc3339();
    let display_status = instance_display_status(
        inst.status,
        inst.termination_reason,
        inst.wake_reason.as_deref(),
        inst.retried_at,
    );

    WorkflowInstanceDto {
        error_summary: None,
        state: None,
        state_updated_at: None,
        guest_output: None,
        id: inst.instance_id.clone(),
        run_label: inst.run_label,
        parent_instance_id: inst.parent_instance_id,
        completed_at: inst.finished_at.map(|t| t.to_rfc3339()),
        created: created_str.clone(),
        updated: inst
            .finished_at
            .map(|t| t.to_rfc3339())
            .unwrap_or_else(|| inst.created_at.to_rfc3339()),
        status,
        suspension_reason: inst.suspension_reason,
        execution_phase: with_label_wait(
            execution_phase(status, inst.suspension_reason, &inst.instance_id),
            inst.waiting_for.is_some(),
        ),
        waiting_for: inst.waiting_for.clone(),
        upgrades: Vec::new(),
        termination_type: map_termination_type(inst.termination_reason, status),
        error: None, // Summary carries only `has_error`, not the message
        workflow_id,
        workflow_name,
        inputs: InstanceInputs {
            data: Value::Null,
            variables: Value::Null,
        },
        outputs: None, // Not available in summary
        tags: vec![],
        used_version: version,
        steps: vec![],
        execution_duration_seconds,
        max_memory_mb: None,
        queue_duration_seconds: None,
        processing_overhead_seconds: None,
        has_pending_input: false,
        version: Some(version),
        space_id: None,
        space_path: Some(String::new()),
        started_by: None,
        started_by_user: None,
        started_at: Some(started_at_str),
        started_by_at: Some(created_str),
        duration_ms: terminal_ms,
        status_text: format_status_text(
            display_status,
            None,
            inst.suspension_reason,
            None,
            inst.retried_from_step,
        ),
        decision_id: None,
        failed_step: None,
        retried_at: inst.retried_at.map(|t| t.to_rfc3339()),
        retried_from_step: inst.retried_from_step,
        permissions: None,
    }
}

/// A run that waits for its run label is in that phase, whatever its
/// status says.
fn with_label_wait(
    phase: Option<crate::types::ExecutionPhase>,
    waits_for_label: bool,
) -> Option<crate::types::ExecutionPhase> {
    if waits_for_label {
        Some(crate::types::ExecutionPhase::WaitingForLabel)
    } else {
        phase
    }
}

/// The execution's live phase. An in-process wait is known only to the
/// runtime host of this process, which owns its tenant's runs.
fn execution_phase(
    status: ExecutionStatus,
    suspension_reason: Option<crate::types::SuspensionReason>,
    instance_id: &str,
) -> Option<crate::types::ExecutionPhase> {
    crate::types::ExecutionPhase::derive(
        status,
        suspension_reason,
        status == ExecutionStatus::Running
            && runtara_environment::in_process_waits::is_waiting(instance_id),
    )
}

/// Convert Runtara `InstanceInfo` (detailed) to `WorkflowInstanceDto`.
pub fn runtara_info_to_dto(info: InstanceInfo) -> WorkflowInstanceDto {
    // Convert to execution status
    let status = runtara_status_to_execution_status(info.status);

    // Calculate execution duration if available (dropping negatives from a
    // stale suspend `finished_at` on a resumed run).
    let execution_duration_seconds = duration_seconds(info.started_at, info.finished_at);

    let created = info.created_at.to_rfc3339();

    let updated = info
        .finished_at
        .map(|t| t.to_rfc3339())
        .unwrap_or_else(|| created.clone());

    // Extract workflow_id and version from image_name (format:
    // workflow_id:version or workflow_id:version@artifact-fingerprint).
    let (workflow_id, version) = parse_image_id(&info.image_name);

    // Extract data and variables from input to avoid double-wrapping
    let (data, variables) = extract_input_fields(info.input.as_ref());
    let terminal_ms =
        terminal_duration_ms(status, info.created_at, info.started_at, info.finished_at);
    let started_at_str = info.started_at.unwrap_or(info.created_at).to_rfc3339();
    let termination_type = map_termination_type(info.termination_reason, status);
    let max_memory_mb = info
        .memory_peak_bytes
        .map(|b| (b as f64) / (1024.0 * 1024.0));
    let queue_duration_seconds = info
        .started_at
        .map(|s| ((s - info.created_at).num_milliseconds().max(0) as f64) / 1000.0);

    WorkflowInstanceDto {
        error_summary: None,
        state: None,
        state_updated_at: None,
        guest_output: info.stderr.clone(),
        id: info.instance_id.clone(),
        run_label: info.run_label.clone(),
        parent_instance_id: info.parent_instance_id.clone(),
        completed_at: info.finished_at.map(|t| t.to_rfc3339()),
        created: created.clone(),
        updated,
        status,
        suspension_reason: info.suspension_reason,
        execution_phase: with_label_wait(
            execution_phase(status, info.suspension_reason, &info.instance_id),
            info.waiting_for.is_some(),
        ),
        waiting_for: info.waiting_for.clone(),
        upgrades: Vec::new(),
        termination_type,
        error: info.error.clone(),
        workflow_id,
        workflow_name: None,
        inputs: InstanceInputs { data, variables },
        outputs: info.output,
        tags: vec![],
        used_version: version,
        steps: vec![],
        execution_duration_seconds,
        max_memory_mb,
        queue_duration_seconds,
        processing_overhead_seconds: None,
        has_pending_input: false,
        version: Some(version),
        space_id: None,
        space_path: Some(String::new()),
        started_by: None,
        started_by_user: None,
        started_at: Some(started_at_str),
        started_by_at: Some(created),
        duration_ms: terminal_ms,
        status_text: None,
        decision_id: None,
        failed_step: None,
        retried_at: info.retried_at.map(|t| t.to_rfc3339()),
        retried_from_step: info.retried_from_step,
        permissions: None,
    }
}

/// An instance view of a durable execution request that has no runtime
/// instance: `queued` while it waits to launch, `failed` (with why) when its
/// launch was refused, for example because the workflow failed to compile.
/// `None` once the request was accepted, when the runtime owns the record.
pub fn request_instance_dto(
    instance_id: &str,
    request: crate::workers::execution_outbox::InstanceRequest,
) -> Option<WorkflowInstanceDto> {
    let (status, termination_type) = match request.state.as_str() {
        "queued" | "delivered" | "launching" => (ExecutionStatus::Queued, None),
        "expired" => (ExecutionStatus::Failed, Some(TerminationType::QueueTimeout)),
        "cancelled" => (
            ExecutionStatus::Cancelled,
            Some(TerminationType::UserInitiated),
        ),
        // Refused for its run label: what the workflow asked for, not a fault.
        "terminal" if request.terminal_reason.as_deref() == Some("label_refused") => {
            (ExecutionStatus::Failed, Some(TerminationType::LabelRefused))
        }
        "terminal" => (ExecutionStatus::Failed, Some(TerminationType::SystemError)),
        _ => return None,
    };
    let error = (status != ExecutionStatus::Queued).then(|| {
        let why = request
            .last_error
            .or(request.terminal_reason)
            .unwrap_or_else(|| request.state.clone());
        format!("The run never started: {why}")
    });
    let inputs = request
        .trigger_event
        .get("inputs")
        .cloned()
        .unwrap_or_default();
    let (data, variables) = extract_input_fields(Some(&inputs));
    let created = request.created_at.to_rfc3339();
    let updated = request.updated_at.to_rfc3339();
    let used_version = request.workflow_version.unwrap_or_default();
    let started_by = started_by_from_trigger_event(
        &request.trigger_event,
        request.parent_instance_id.as_deref(),
    );
    let permissions = request
        .trigger_event
        .get("permissions")
        .filter(|v| !v.is_null())
        .and_then(|v| {
            serde_json::from_value::<runtara_dsl::run_permissions::RunPermissions>(v.clone()).ok()
        })
        .filter(|p| !p.is_unrestricted());
    Some(WorkflowInstanceDto {
        error_summary: None,
        state: None,
        state_updated_at: None,
        guest_output: None,
        id: instance_id.to_string(),
        run_label: request.run_label,
        parent_instance_id: request.parent_instance_id,
        completed_at: status.is_terminal().then(|| updated.clone()),
        created: created.clone(),
        updated,
        status,
        suspension_reason: None,
        execution_phase: None,
        waiting_for: None,
        upgrades: Vec::new(),
        termination_type,
        error: error.clone(),
        workflow_id: request.workflow_id,
        workflow_name: None,
        inputs: InstanceInputs { data, variables },
        outputs: None,
        tags: vec![],
        used_version,
        steps: vec![],
        execution_duration_seconds: None,
        max_memory_mb: None,
        queue_duration_seconds: None,
        processing_overhead_seconds: None,
        has_pending_input: false,
        version: Some(used_version),
        space_id: None,
        space_path: Some(String::new()),
        started_by: Some(started_by),
        started_by_user: started_by_user_from_trigger_event(&request.trigger_event),
        started_at: Some(created.clone()),
        started_by_at: Some(created),
        duration_ms: status.is_terminal().then_some(0),
        status_text: error,
        decision_id: None,
        failed_step: None,
        retried_at: None,
        retried_from_step: None,
        permissions,
    })
}

/// Convert Runtara `InstanceInfo` to `ExecutionWithMetadata`.
///
/// Used when enriching a single execution with workflow metadata.
pub fn runtara_info_to_execution_with_metadata(
    info: InstanceInfo,
    workflow_name: Option<String>,
    workflow_description: Option<String>,
) -> ExecutionWithMetadata {
    // Convert to WorkflowInstanceDto first
    let status = runtara_status_to_execution_status(info.status);

    // Calculate execution duration if available (dropping negatives from a
    // stale suspend `finished_at` on a resumed run).
    let execution_duration_seconds = duration_seconds(info.started_at, info.finished_at);

    let created = info.created_at.to_rfc3339();
    let updated = info
        .finished_at
        .map(|t| t.to_rfc3339())
        .unwrap_or_else(|| created.clone());

    let (workflow_id, version) = parse_image_id(&info.image_name);

    // Extract data and variables from input to avoid double-wrapping
    let (data, variables) = extract_input_fields(info.input.as_ref());
    let terminal_ms =
        terminal_duration_ms(status, info.created_at, info.started_at, info.finished_at);
    let started_at_str = info.started_at.unwrap_or(info.created_at).to_rfc3339();
    let termination_type = map_termination_type(info.termination_reason, status);
    let max_memory_mb = info
        .memory_peak_bytes
        .map(|b| (b as f64) / (1024.0 * 1024.0));
    let queue_duration_seconds = info
        .started_at
        .map(|s| ((s - info.created_at).num_milliseconds().max(0) as f64) / 1000.0);

    let instance = WorkflowInstanceDto {
        error_summary: None,
        state: None,
        state_updated_at: None,
        guest_output: info.stderr.clone(),
        id: info.instance_id.clone(),
        run_label: info.run_label.clone(),
        parent_instance_id: info.parent_instance_id.clone(),
        completed_at: info.finished_at.map(|t| t.to_rfc3339()),
        created: created.clone(),
        updated,
        status,
        suspension_reason: info.suspension_reason,
        execution_phase: with_label_wait(
            execution_phase(status, info.suspension_reason, &info.instance_id),
            info.waiting_for.is_some(),
        ),
        waiting_for: info.waiting_for.clone(),
        upgrades: Vec::new(),
        termination_type,
        error: info.error.clone(),
        workflow_id,
        workflow_name: workflow_name.clone(),
        inputs: InstanceInputs { data, variables },
        outputs: info.output,
        tags: vec![],
        used_version: version,
        steps: vec![],
        execution_duration_seconds,
        max_memory_mb,
        queue_duration_seconds,
        processing_overhead_seconds: None,
        has_pending_input: false,
        version: Some(version),
        space_id: None,
        space_path: Some(String::new()),
        started_by: None,
        started_by_user: None,
        started_at: Some(started_at_str),
        started_by_at: Some(created),
        duration_ms: terminal_ms,
        status_text: None,
        decision_id: None,
        failed_step: None,
        retried_at: info.retried_at.map(|t| t.to_rfc3339()),
        retried_from_step: info.retried_from_step,
        permissions: None,
    };

    ExecutionWithMetadata {
        instance,
        workflow_name,
        workflow_description,
        worker_id: None, // Not tracked by Runtara at server level
        retry_count: Some(info.retry_count as i32),
        max_retries: Some(info.max_retries as i32),
        additional_metadata: None,
        error_message: info.error,
        started_at: info.started_at,
        completed_at: info.finished_at,
    }
}

/// Extract `data` and `variables` from Runtara input.
///
/// Runtara stores inputs in the format: `{"data": {...}, "variables": {...}}`.
/// This helper peels those fields so callers don't double-wrap when
/// constructing `InstanceInputs`.
pub fn extract_input_fields(input: Option<&Value>) -> (Value, Value) {
    if let Some(obj) = input.and_then(|v| v.as_object()) {
        (
            obj.get("data").cloned().unwrap_or(Value::Null),
            obj.get("variables").cloned().unwrap_or(Value::Null),
        )
    } else {
        // Fallback: treat entire input as data
        (input.cloned().unwrap_or(Value::Null), Value::Null)
    }
}

/// Per-string ceiling for instance-detail input/output payloads. Strings above
/// this (overwhelmingly base64 file uploads inlined into the input envelope)
/// are replaced with a compact stub on the default detail fetch; the full value
/// is still retrievable via `?full=true`. 16 KB sits just above the 8 KB
/// step-debug cap so instance detail is never *more* aggressive than step IO.
pub const ELIDE_THRESHOLD_BYTES: usize = 16 * 1024;
const ELIDE_PREVIEW_CHARS: usize = 256;

/// Recursively replace any string longer than [`ELIDE_THRESHOLD_BYTES`] with a
/// `{_truncated,_elided,_original_size,_preview}` stub, walking objects and
/// arrays. The stub keys match the frontend's existing `truncated-payload`
/// shape so the truncation badge renders without client changes; `_elided`
/// marks that the full value is fetchable via `?full=true`. Catches base64
/// `content` fields, giant prose outputs, and stringified blobs uniformly —
/// cheaper and more robust than file-shape detection.
pub fn elide_large_strings(value: Value) -> Value {
    match value {
        Value::String(s) if s.len() > ELIDE_THRESHOLD_BYTES => {
            let mut cut = ELIDE_PREVIEW_CHARS.min(s.len());
            while cut > 0 && !s.is_char_boundary(cut) {
                cut -= 1;
            }
            serde_json::json!({
                "_truncated": true,
                "_elided": true,
                "_original_size": s.len(),
                "_preview": &s[..cut],
            })
        }
        Value::Array(items) => Value::Array(items.into_iter().map(elide_large_strings).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| (k, elide_large_strings(v)))
                .collect(),
        ),
        other => other,
    }
}

/// Elide large strings in a detail DTO's input/output payloads in place. Applied
/// on the default detail fetch; skipped when the caller asks for `?full=true`.
pub fn elide_instance_io(dto: &mut WorkflowInstanceDto) {
    dto.inputs.data = elide_large_strings(std::mem::take(&mut dto.inputs.data));
    dto.inputs.variables = elide_large_strings(std::mem::take(&mut dto.inputs.variables));
    if let Some(outputs) = dto.outputs.take() {
        dto.outputs = Some(elide_large_strings(outputs));
    }
}

/// Parse an image name (`"workflow_id:version"` or
/// `"workflow_id:version@artifact-fingerprint"`) into `(workflow_id, version)`.
/// Returns `(workflow_id, 0)` if no colon is found.
pub fn parse_image_id(image_id: &str) -> (String, i32) {
    if let Some(pos) = image_id.rfind(':') {
        let workflow_id = image_id[..pos].to_string();
        let version = image_id[pos + 1..]
            .split('@')
            .next()
            .unwrap_or_default()
            .parse::<i32>()
            .unwrap_or(0);
        (workflow_id, version)
    } else {
        (image_id.to_string(), 0)
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_run_keeps_who_asked_for_it() {
        let mut event = crate::api::dto::trigger_event::TriggerEvent::http_api(
            "i1".into(),
            "acme".into(),
            "wf".into(),
            Some(1),
            serde_json::json!({}),
            None,
            false,
        );
        let persisted = serde_json::to_value(&event).unwrap();
        assert_eq!(started_by_user_from_trigger_event(&persisted), None);
        assert!(persisted.get("startedByUser").is_none());

        event.started_by_user = Some("auth0|ada".into());
        let persisted = serde_json::to_value(&event).unwrap();
        assert_eq!(
            started_by_user_from_trigger_event(&persisted).as_deref(),
            Some("auth0|ada")
        );
        assert_eq!(started_by_from_trigger_event(&persisted, None), "manual");
    }

    use super::*;

    fn request(
        state: &str,
        last_error: Option<&str>,
    ) -> crate::workers::execution_outbox::InstanceRequest {
        crate::workers::execution_outbox::InstanceRequest {
            state: state.into(),
            terminal_reason: Some("environment_launch_failed".into()),
            last_error: last_error.map(Into::into),
            workflow_id: "wf".into(),
            workflow_version: Some(3),
            trigger_event: serde_json::json!({"inputs": {"data": {"x": 1}, "variables": {}}}),
            run_label: None,
            parent_instance_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn an_execution_detail_carries_its_guest_output() {
        let info = InstanceInfo {
            waiting_for: None,
            run_label: None,
            parent_instance_id: None,
            instance_id: "inst-1".into(),
            image_id: "img-1".into(),
            image_name: "wf:2".into(),
            tenant_id: "tenant-1".into(),
            status: RuntaraInstanceStatus::Completed,
            checkpoint_id: None,
            created_at: Utc::now(),
            started_at: Some(Utc::now()),
            finished_at: Some(Utc::now()),
            input: None,
            output: None,
            error: None,
            stderr: Some("guest says hello\n".into()),
            retry_count: 0,
            max_retries: 0,
            memory_peak_bytes: None,
            cpu_usage_usec: None,
            termination_reason: None,
            suspension_reason: None,
            exit_code: Some(0),
            retried_at: None,
            retried_from_step: None,
        };
        let dto = runtara_info_to_dto(info.clone());
        assert_eq!(dto.guest_output.as_deref(), Some("guest says hello\n"));
        let json = serde_json::to_value(&dto).unwrap();
        assert_eq!(json["guestOutput"], "guest says hello\n");
        let detail = runtara_info_to_execution_with_metadata(info, None, None);
        assert_eq!(
            detail.instance.guest_output.as_deref(),
            Some("guest says hello\n")
        );
    }

    #[test]
    fn a_run_waiting_for_its_label_says_so_and_for_whom() {
        let wait = runtara_environment::launch_queue::LabelWait {
            label: "order-1".into(),
            holder: Some("r-1".into()),
            ahead: 2,
        };
        let summary = crate::runtime_types::InstanceSummary {
            waiting_for: Some(wait.clone()),
            run_label: Some("order-1".into()),
            parent_instance_id: None,
            instance_id: "r-2".into(),
            tenant_id: "t".into(),
            image_id: "img".into(),
            image_name: "wf:1".into(),
            status: crate::runtime_types::InstanceStatus::Pending,
            created_at: Utc::now(),
            started_at: None,
            finished_at: None,
            has_error: false,
            suspension_reason: None,
            termination_reason: None,
            wake_reason: None,
            retried_at: None,
            retried_from_step: None,
        };
        let dto = runtara_instance_to_dto_with_info(summary.clone(), "wf".into(), 1, None);
        assert_eq!(
            dto.execution_phase,
            Some(crate::types::ExecutionPhase::WaitingForLabel)
        );
        assert_eq!(dto.waiting_for, Some(wait));
        let json = serde_json::to_value(&dto).unwrap();
        assert_eq!(json["executionPhase"], "waiting_for_label");
        assert_eq!(json["waitingFor"]["holder"], "r-1");
        assert_eq!(json["waitingFor"]["ahead"], 2);

        // Without a wait, a pending run has no phase, as before.
        let plain = crate::runtime_types::InstanceSummary {
            waiting_for: None,
            ..summary
        };
        let dto = runtara_instance_to_dto_with_info(plain, "wf".into(), 1, None);
        assert_eq!(dto.execution_phase, None);
        assert!(
            serde_json::to_value(&dto)
                .unwrap()
                .get("waitingFor")
                .is_none()
        );
    }

    #[test]
    fn request_without_runtime_instance_reports_queued_or_why_it_never_started() {
        let queued = request_instance_dto("i-1", request("queued", None)).expect("queued");
        assert_eq!(queued.status, ExecutionStatus::Queued);
        assert!(queued.error.is_none());
        assert_eq!(queued.inputs.data, serde_json::json!({"x": 1}));
        assert_eq!(queued.used_version, 3);

        let failed = request_instance_dto(
            "i-1",
            request("terminal", Some("Compilation failed: unsupported graph")),
        )
        .expect("failed");
        assert_eq!(failed.status, ExecutionStatus::Failed);
        assert_eq!(
            failed.error.as_deref(),
            Some("The run never started: Compilation failed: unsupported graph")
        );
        assert!(failed.completed_at.is_some());

        let reason_only = request_instance_dto("i-1", request("terminal", None)).expect("failed");
        assert_eq!(
            reason_only.error.as_deref(),
            Some("The run never started: environment_launch_failed")
        );

        assert!(request_instance_dto("i-1", request("accepted", None)).is_none());
        assert_eq!(
            reason_only.termination_type,
            Some(TerminationType::SystemError)
        );

        // Refused for its label: a decision, reported as such, with why.
        let mut refused = request(
            "terminal",
            Some(
                "run label 'order-1' is held by run r-1, and this workflow does not start another run for a label while one holds it",
            ),
        );
        refused.terminal_reason = Some("label_refused".into());
        let refused = request_instance_dto("i-1", refused).expect("refused");
        assert_eq!(refused.status, ExecutionStatus::Failed);
        assert_eq!(
            refused.termination_type,
            Some(TerminationType::LabelRefused)
        );
        assert!(refused.error.unwrap().contains("held by run r-1"));
    }
    use serde_json::json;

    /// A running run blocked in an in-process wait on this host reports it;
    /// once the wait ends it is plain running again.
    #[test]
    fn a_running_execution_reports_its_in_process_wait() {
        let id = format!("phase-{}", uuid::Uuid::new_v4());
        let summary = |status| crate::runtime_types::InstanceSummary {
            waiting_for: None,
            run_label: None,
            parent_instance_id: None,
            instance_id: id.clone(),
            tenant_id: "tenant".into(),
            image_id: "image".into(),
            image_name: "workflow:1".into(),
            status,
            created_at: chrono::Utc::now(),
            started_at: Some(chrono::Utc::now()),
            finished_at: None,
            has_error: false,
            suspension_reason: None,
            termination_reason: None,
            wake_reason: None,
            retried_at: None,
            retried_from_step: None,
        };
        let phase = |status| {
            runtara_instance_to_dto_with_info(summary(status), "workflow".into(), 1, None)
                .execution_phase
        };
        use crate::types::ExecutionPhase;
        assert_eq!(
            phase(RuntaraInstanceStatus::Running),
            Some(ExecutionPhase::Running)
        );
        let wait = runtara_environment::in_process_waits::enter(&id);
        assert_eq!(
            phase(RuntaraInstanceStatus::Running),
            Some(ExecutionPhase::WaitingInProcess)
        );
        drop(wait);
        assert_eq!(
            phase(RuntaraInstanceStatus::Running),
            Some(ExecutionPhase::Running)
        );
        assert_eq!(phase(RuntaraInstanceStatus::Completed), None);
    }

    fn input_flag_row(id: &str) -> WorkflowInstanceDto {
        serde_json::from_value(json!({
            "id": id, "created": "2026-01-01T00:00:00Z", "updated": "2026-01-01T00:00:00Z",
            "status": "suspended", "workflowId": "workflow", "usedVersion": 1, "inputs": {}
        }))
        .unwrap()
    }

    fn input_flag_client(
        persistence: std::sync::Arc<dyn runtara_core::persistence::Persistence>,
    ) -> RuntimeClient {
        use runtara_environment::{handlers::EnvironmentHandlerState, runner::MockRunner};
        use std::sync::Arc;
        let unused_pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgresql://localhost:1/unused")
            .unwrap();
        RuntimeClient::new(
            Arc::new(EnvironmentHandlerState::new(
                unused_pool,
                persistence,
                Arc::new(MockRunner::new()),
                std::env::temp_dir(),
            )),
            crate::runtime_client::RuntimeClientConfig::new(Default::default()),
        )
    }

    #[tokio::test]
    async fn pending_input_flags_include_suspended_waits_and_remove_accepted_requests() {
        use runtara_core::{
            domain::InstanceStatus,
            persistence::{Persistence, inputs::*, memory::InMemoryPersistence},
        };
        let persistence = std::sync::Arc::new(InMemoryPersistence::new());
        persistence
            .register_instance("waiting", "tenant")
            .await
            .unwrap();
        persistence
            .update_instance_status("waiting", InstanceStatus::Running, None)
            .await
            .unwrap();
        let spec = InputRequestSpec {
            signal_id: "wait".into(),
            response_schema: None,
            metadata: json!({}),
            deadline: None,
            on_timeout: Default::default(),
        };
        let inputs = persistence.input_requests().unwrap();
        inputs
            .register_input(
                &InputAuthority::Root {
                    tenant_id: "tenant".into(),
                    instance_id: "waiting".into(),
                },
                &spec,
            )
            .await
            .unwrap();
        persistence
            .update_instance_status("waiting", InstanceStatus::Suspended, None)
            .await
            .unwrap();
        let client = input_flag_client(persistence.clone());
        let mut rows = vec![input_flag_row("waiting")];
        enrich_pending_input(&mut rows, &client, "tenant")
            .await
            .unwrap();
        assert!(rows[0].has_pending_input);
        submit_input(
            inputs,
            "tenant",
            "waiting",
            &spec.request_id("waiting"),
            "reply",
            &json!({}),
        )
        .await
        .unwrap();
        enrich_pending_input(&mut rows, &client, "tenant")
            .await
            .unwrap();
        assert!(!rows[0].has_pending_input);
        assert!(
            enrich_pending_input(&mut rows, &client, "foreign")
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn pending_input_flags_propagate_storage_failure_without_mutating_rows() {
        let unavailable_pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgresql://localhost:1/unused")
            .unwrap();
        // A closed, never-connected fixture pool deterministically fails IO.
        unavailable_pool.close().await;
        let client = input_flag_client(std::sync::Arc::new(
            runtara_store_postgres::PostgresPersistence::new(unavailable_pool),
        ));
        let mut rows = vec![input_flag_row("waiting"), input_flag_row("other")];
        rows[0].has_pending_input = true;
        let result = enrich_pending_input(&mut rows, &client, "tenant").await;
        assert!(matches!(
            result,
            Err(runtara_core::persistence::inputs::InputError::Storage(_))
        ));
        assert!(rows[0].has_pending_input);
        assert!(!rows[1].has_pending_input);
    }

    #[test]
    fn elide_large_strings_collapses_big_strings_and_keeps_small_ones() {
        let big = "A".repeat(ELIDE_THRESHOLD_BYTES + 1);
        let input = json!({
            "data": {
                "upload": { "content": big, "filename": "big.bin" },
                "small": "hello",
                "n": 42,
            },
            "list": ["short", "x".repeat(ELIDE_THRESHOLD_BYTES + 10)],
        });

        let out = elide_large_strings(input);

        // Large string -> stub with the frontend-recognized keys.
        let stub = &out["data"]["upload"]["content"];
        assert_eq!(stub["_truncated"], json!(true));
        assert_eq!(stub["_elided"], json!(true));
        assert_eq!(stub["_original_size"], json!(ELIDE_THRESHOLD_BYTES + 1));
        assert!(stub["_preview"].as_str().unwrap().len() <= 256);

        // Small values pass through verbatim, including inside arrays/objects.
        assert_eq!(out["data"]["upload"]["filename"], json!("big.bin"));
        assert_eq!(out["data"]["small"], json!("hello"));
        assert_eq!(out["data"]["n"], json!(42));
        assert_eq!(out["list"][0], json!("short"));
        assert_eq!(out["list"][1]["_elided"], json!(true));
    }

    // =========================================================================
    // parse_image_id tests
    // =========================================================================

    #[test]
    fn test_parse_image_id_standard_format() {
        let (workflow_id, version) = parse_image_id("my-workflow:5");
        assert_eq!(workflow_id, "my-workflow");
        assert_eq!(version, 5);
    }

    #[test]
    fn test_parse_image_id_artifact_qualified_format() {
        let (workflow_id, version) =
            parse_image_id("550e8400-e29b-41d4-a716-446655440000:42@f81d4fae7dec11d0a32e");
        assert_eq!(workflow_id, "550e8400-e29b-41d4-a716-446655440000");
        assert_eq!(version, 42);
    }

    #[test]
    fn test_parse_image_id_uuid_format() {
        let (workflow_id, version) = parse_image_id("550e8400-e29b-41d4-a716-446655440000:42");
        assert_eq!(workflow_id, "550e8400-e29b-41d4-a716-446655440000");
        assert_eq!(version, 42);
    }

    #[test]
    fn test_parse_image_id_no_version() {
        let (workflow_id, version) = parse_image_id("workflow-without-version");
        assert_eq!(workflow_id, "workflow-without-version");
        assert_eq!(version, 0);
    }

    #[test]
    fn test_parse_image_id_invalid_version() {
        let (workflow_id, version) = parse_image_id("my-workflow:invalid");
        assert_eq!(workflow_id, "my-workflow");
        assert_eq!(version, 0);
    }

    #[test]
    fn test_parse_image_id_multiple_colons() {
        // Uses rfind so it should parse from the last colon
        let (workflow_id, version) = parse_image_id("org:tenant:workflow:10");
        assert_eq!(workflow_id, "org:tenant:workflow");
        assert_eq!(version, 10);
    }

    #[test]
    fn test_parse_image_id_empty_string() {
        let (workflow_id, version) = parse_image_id("");
        assert_eq!(workflow_id, "");
        assert_eq!(version, 0);
    }

    // =========================================================================
    // extract_input_fields tests
    // =========================================================================

    #[test]
    fn test_extract_input_fields_standard_format() {
        let input = json!({
            "data": {"user": "john"},
            "variables": {"env": "prod"}
        });

        let (data, variables) = extract_input_fields(Some(&input));
        assert_eq!(data, json!({"user": "john"}));
        assert_eq!(variables, json!({"env": "prod"}));
    }

    #[test]
    fn test_extract_input_fields_missing_variables() {
        let input = json!({"data": {"user": "john"}});

        let (data, variables) = extract_input_fields(Some(&input));
        assert_eq!(data, json!({"user": "john"}));
        assert_eq!(variables, Value::Null);
    }

    #[test]
    fn test_extract_input_fields_none() {
        let (data, variables) = extract_input_fields(None);
        assert_eq!(data, Value::Null);
        assert_eq!(variables, Value::Null);
    }

    #[test]
    fn test_extract_input_fields_non_object() {
        let input = json!("just a string");
        let (data, variables) = extract_input_fields(Some(&input));
        // Fallback: treat entire input as data
        assert_eq!(data, json!("just a string"));
        assert_eq!(variables, Value::Null);
    }

    // =========================================================================
    // execution_status_to_runtara tests
    // =========================================================================

    #[test]
    fn test_execution_status_to_runtara_queued() {
        assert_eq!(
            execution_status_to_runtara("queued"),
            Some(RuntaraInstanceStatus::Pending)
        );
    }

    #[test]
    fn test_execution_status_to_runtara_running() {
        assert_eq!(
            execution_status_to_runtara("running"),
            Some(RuntaraInstanceStatus::Running)
        );
    }

    #[test]
    fn test_execution_status_to_runtara_completed() {
        assert_eq!(
            execution_status_to_runtara("completed"),
            Some(RuntaraInstanceStatus::Completed)
        );
    }

    #[test]
    fn test_execution_status_to_runtara_failed() {
        assert_eq!(
            execution_status_to_runtara("failed"),
            Some(RuntaraInstanceStatus::Failed)
        );
    }

    #[test]
    fn test_execution_status_to_runtara_cancelled() {
        assert_eq!(
            execution_status_to_runtara("cancelled"),
            Some(RuntaraInstanceStatus::Cancelled)
        );
    }

    #[test]
    fn test_execution_status_to_runtara_unknown() {
        assert_eq!(execution_status_to_runtara("invalid_status"), None);
    }

    // =========================================================================
    // execution_statuses_to_runtara tests
    // =========================================================================

    fn statuses(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_execution_statuses_to_runtara_keeps_every_status() {
        assert_eq!(
            execution_statuses_to_runtara(&statuses(&["failed", "cancelled"])),
            vec![
                RuntaraInstanceStatus::Failed,
                RuntaraInstanceStatus::Cancelled
            ]
        );
    }

    #[test]
    fn test_execution_statuses_to_runtara_collapses_shared_mappings() {
        // failed/timeout and queued/compiling each collapse onto one runtime
        // status; the filter must not ask for it twice.
        assert_eq!(
            execution_statuses_to_runtara(&statuses(&["failed", "timeout"])),
            vec![RuntaraInstanceStatus::Failed]
        );
        assert_eq!(
            execution_statuses_to_runtara(&statuses(&["queued", "compiling"])),
            vec![RuntaraInstanceStatus::Pending]
        );
    }

    #[test]
    fn test_execution_statuses_to_runtara_preserves_order() {
        assert_eq!(
            execution_statuses_to_runtara(&statuses(&["cancelled", "running", "completed"])),
            vec![
                RuntaraInstanceStatus::Cancelled,
                RuntaraInstanceStatus::Running,
                RuntaraInstanceStatus::Completed
            ]
        );
    }

    #[test]
    fn test_execution_statuses_to_runtara_drops_unknown_entries() {
        assert_eq!(
            execution_statuses_to_runtara(&statuses(&["nonsense", "running"])),
            vec![RuntaraInstanceStatus::Running]
        );
        assert!(execution_statuses_to_runtara(&statuses(&["nonsense"])).is_empty());
        assert!(execution_statuses_to_runtara(&[]).is_empty());
    }

    // =========================================================================
    // runtara_status_to_execution_status tests
    // =========================================================================

    #[test]
    fn test_runtara_status_to_execution_status_pending() {
        assert_eq!(
            runtara_status_to_execution_status(RuntaraInstanceStatus::Pending),
            ExecutionStatus::Queued
        );
    }

    #[test]
    fn test_runtara_status_to_execution_status_running() {
        assert_eq!(
            runtara_status_to_execution_status(RuntaraInstanceStatus::Running),
            ExecutionStatus::Running
        );
    }

    #[test]
    fn test_runtara_status_to_execution_status_completed() {
        assert_eq!(
            runtara_status_to_execution_status(RuntaraInstanceStatus::Completed),
            ExecutionStatus::Completed
        );
    }

    #[test]
    fn test_runtara_status_to_execution_status_failed() {
        assert_eq!(
            runtara_status_to_execution_status(RuntaraInstanceStatus::Failed),
            ExecutionStatus::Failed
        );
    }

    #[test]
    fn test_runtara_status_to_execution_status_cancelled() {
        assert_eq!(
            runtara_status_to_execution_status(RuntaraInstanceStatus::Cancelled),
            ExecutionStatus::Cancelled
        );
    }

    #[test]
    fn test_runtara_status_to_execution_status_suspended() {
        assert_eq!(
            runtara_status_to_execution_status(RuntaraInstanceStatus::Suspended),
            ExecutionStatus::Suspended
        );
    }

    #[test]
    fn instance_display_status_classifies_all_runtime_and_retry_states() {
        use crate::api::dto::executions::RunStatus;
        use crate::runtime_types::TerminationReason as TR;

        assert_eq!(
            instance_display_status(RuntaraInstanceStatus::Completed, None, None, None),
            RunStatus::Completed
        );
        assert_eq!(
            instance_display_status(RuntaraInstanceStatus::Cancelled, None, None, None),
            RunStatus::Cancelled
        );
        assert_eq!(
            instance_display_status(RuntaraInstanceStatus::Failed, None, None, None),
            RunStatus::Failed
        );
        assert_eq!(
            instance_display_status(RuntaraInstanceStatus::Suspended, None, None, None),
            RunStatus::Paused
        );
        assert_eq!(
            instance_display_status(
                RuntaraInstanceStatus::Suspended,
                Some(TR::WaitingSignal),
                None,
                None,
            ),
            RunStatus::Suspended
        );
        assert_eq!(
            instance_display_status(
                RuntaraInstanceStatus::Suspended,
                None,
                Some("manual_resume"),
                Some(Utc::now()),
            ),
            RunStatus::Retrying
        );
        assert_eq!(
            instance_display_status(RuntaraInstanceStatus::Running, None, None, Some(Utc::now())),
            RunStatus::Retrying
        );
        assert_eq!(
            instance_display_status(RuntaraInstanceStatus::Running, None, None, None),
            RunStatus::Running
        );
    }

    #[test]
    fn request_instance_dto_exposes_only_narrowed_permissions() {
        let now = Utc::now();
        let narrowed = crate::workers::execution_outbox::InstanceRequest {
            workflow_id: "wf-1".into(),
            workflow_version: Some(2),
            run_label: None,
            parent_instance_id: Some("parent-1".into()),
            state: "queued".into(),
            terminal_reason: None,
            last_error: None,
            trigger_event: json!({
                "inputs": { "data": {}, "variables": {} },
                "permissions": {
                    "publicHttp": "none",
                    "reads": "lineage"
                }
            }),
            created_at: now,
            updated_at: now,
        };
        let dto = request_instance_dto("inst-1", narrowed).expect("queued request maps");
        let serialized = serde_json::to_value(&dto).unwrap();
        assert_eq!(serialized["permissions"]["publicHttp"], "none");
        assert_eq!(serialized["permissions"]["reads"], "lineage");

        let unrestricted = crate::workers::execution_outbox::InstanceRequest {
            workflow_id: "wf-1".into(),
            workflow_version: Some(2),
            run_label: None,
            parent_instance_id: None,
            state: "queued".into(),
            terminal_reason: None,
            last_error: None,
            trigger_event: json!({
                "inputs": { "data": {}, "variables": {} },
                "permissions": {
                    "start": "any",
                    "signal": "any",
                    "control": "children",
                    "connections": "any",
                    "publicHttp": "any",
                    "reads": "tenant"
                }
            }),
            created_at: now,
            updated_at: now,
        };
        let dto = request_instance_dto("inst-2", unrestricted).expect("queued request maps");
        assert!(dto.permissions.is_none());
        let serialized = serde_json::to_value(&dto).unwrap();
        assert!(serialized.get("permissions").is_none());
    }
}

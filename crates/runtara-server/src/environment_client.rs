// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Direct client for the embedded runtara-environment.
//!
//! runtara-environment is a library, and it runs in this process — same tokio
//! runtime, same connection pool, same `Arc<dyn Persistence>`. So this calls
//! [`runtara_environment::handlers`] as functions. There is no socket, no JSON
//! round trip, and nothing to connect to or reconnect to.
//!
//! What remains is a vocabulary translation, not a shape conversion.
//! Environment answers in `runtara-core`'s terms — `DateTime<Utc>`, the bytes
//! it stored, core's own status enums — and [`crate::runtime_types`] holds the
//! forms the server's handlers speak. Nothing round-trips through epoch
//! milliseconds, base64 or status strings any more; the mappings left here are
//! total, so no reading of a stored row can fall through one.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::Utc;
use runtara_environment::handlers::{
    self, EnvironmentHandlerState, ResumeInstanceRequest, SendSignalOutcome, StartInstanceRequest,
    StartRejection, StopInstanceRequest,
};
use runtara_environment::image_registry::{Image, ImageFilter, ImageRegistry};
use runtara_environment::instance_repository::{self, InstanceRepository};
use thiserror::Error;
use tracing::{debug, info, instrument, warn};

use crate::runtime_types::{
    CheckpointSummary, EventSummary, ImageSummary, InstanceInfo, InstanceStatus, InstanceSummary,
    ListCheckpointsOptions, ListCheckpointsResult, ListEventsOptions, ListEventsResult,
    ListImagesOptions, ListImagesResult, ListInstancesOptions, ListInstancesResult,
    ListStepSummariesOptions, ListStepSummariesResult, RegisterImageResult,
    RegisterImageStreamOptions, ScopeInfo, SignalType, StartInstanceResult, StepStatus,
    StepSummary, StopInstanceOptions, TerminationReason,
};

/// Errors from a call into the embedded environment.
#[derive(Debug, Error)]
pub enum EnvironmentError {
    /// The instance does not exist.
    #[error("instance not found: {0}")]
    InstanceNotFound(String),

    /// The image does not exist.
    #[error("image not found: {0}")]
    ImageNotFound(String),

    /// A guarded trigger lost the durable workflow-wide launch race.
    #[error("single-instance workflow already has active work")]
    SingleInstanceActive,

    /// The workflow refuses this run for its label.
    #[error("{0}")]
    LabelRefused(String),

    /// The workflow requires a run label.
    #[error("{0}")]
    LabelRequired(String),

    /// The caller supplied something the handler rejected.
    #[error("invalid input: {0}")]
    InvalidInput(String),

    /// The handler reported the operation failed.
    #[error("environment error [{code}]: {message}")]
    Failed {
        /// Stable code for the failing operation.
        code: String,
        /// Human-readable detail.
        message: String,
    },

    /// The handler itself errored.
    #[error(transparent)]
    Environment(#[from] runtara_environment::error::Error),
}

/// Result type for environment calls.
pub type Result<T> = std::result::Result<T, EnvironmentError>;

/// In-process client for the embedded environment.
#[derive(Clone)]
pub struct EnvironmentClient {
    state: Arc<EnvironmentHandlerState>,
}

impl std::fmt::Debug for EnvironmentClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvironmentClient").finish_non_exhaustive()
    }
}

impl EnvironmentClient {
    pub async fn execution_counts(
        &self,
        options: &ListInstancesOptions,
    ) -> Result<Vec<(InstanceStatus, i64)>> {
        Ok(self
            .instances()
            .execution_counts(&list_instances_options(options))
            .await?
            .into_iter()
            .map(|(status, count)| (instance_status_from_core(status), count))
            .collect())
    }

    pub async fn execution_display_counts(
        &self,
        options: &ListInstancesOptions,
    ) -> Result<Vec<(String, i64)>> {
        Ok(self
            .instances()
            .execution_display_counts(&list_instances_options(options))
            .await?)
    }

    pub async fn open_decision_ids_for_instances(
        &self,
        tenant_id: &str,
        instance_ids: &[String],
    ) -> Result<HashMap<String, String>> {
        Ok(self
            .instances()
            .open_decision_ids_for_instances(tenant_id, instance_ids)
            .await?)
    }

    pub async fn operation_failures(
        &self,
        tenant: &str,
        ids: &[String],
    ) -> Result<Vec<runtara_environment::operations::RunFailure>> {
        Ok(self.instances().operation_failures(tenant, ids).await?)
    }

    /// Request-level Operations query over one workflow.
    pub async fn operation_requests(
        &self,
        tenant: &str,
        workflow: &str,
        key: &str,
        listing: &ListInstancesOptions,
        fields: &[String],
    ) -> Result<runtara_environment::operations::RequestPage> {
        Ok(self
            .instances()
            .operation_requests(
                tenant,
                workflow,
                key,
                &list_instances_options(listing),
                fields,
            )
            .await?)
    }

    /// The latest run of one label of a tenant's workflow, without taking a
    /// query turn: a lookup by key.
    pub async fn latest_run_for_label(
        &self,
        tenant: &str,
        workflow: &str,
        label: &str,
    ) -> Result<runtara_environment::run_query::RunQueryResult> {
        Ok(self
            .instances()
            .latest_run_for_label(tenant, workflow, label)
            .await?)
    }

    /// A query over a tenant's runs of one workflow.
    pub async fn query_runs(
        &self,
        tenant: &str,
        workflow: &str,
        query: runtara_environment::run_query::RunQuery,
    ) -> Result<runtara_environment::run_query::RunQueryResult> {
        Ok(self.instances().query_runs(tenant, workflow, query).await?)
    }

    /// Active record counts and last-updated timestamps per workflow for a tenant.
    pub async fn workflow_record_summaries(
        &self,
        tenant: &str,
    ) -> Result<Vec<runtara_environment::run_query::WorkflowRecordSummary>> {
        Ok(self.instances().workflow_record_summaries(tenant).await?)
    }

    /// Remove records of one workflow: each label's next generation.
    pub async fn remove_records(
        &self,
        tenant: &str,
        workflow: &str,
        labels: &[String],
        purge: bool,
    ) -> Result<runtara_environment::record_removal::RemoveRecordsResult> {
        Ok(self
            .instances()
            .remove_records(tenant, workflow, labels, purge)
            .await?)
    }

    /// Discover outstanding queues across workflow versions.
    pub async fn active_operation_queues(
        &self,
        tenant: &str,
    ) -> Result<Vec<runtara_environment::operations::ActiveQueue>> {
        Ok(self.instances().active_operation_queues(tenant).await?)
    }

    /// Look up a single cross-workflow decision source row by `request_id`.
    pub async fn get_decision_source(
        &self,
        tenant: &str,
        request_id: &str,
    ) -> Result<Option<runtara_environment::operations::DecisionSourceRow>> {
        Ok(self
            .instances()
            .get_decision_source(tenant, request_id)
            .await?)
    }

    /// Look up a single cross-workflow decision source row scoped to `(instance_id, request_id)`.
    pub async fn get_decision_source_for_instance(
        &self,
        tenant: &str,
        instance_id: &str,
        request_id: &str,
    ) -> Result<Option<runtara_environment::operations::DecisionSourceRow>> {
        Ok(self
            .instances()
            .get_decision_source_for_instance(tenant, instance_id, request_id)
            .await?)
    }

    /// List open (or open + answered) decision source rows across all workflows in `tenant`.
    pub async fn list_decision_sources(
        &self,
        tenant: &str,
        include_answered: bool,
    ) -> Result<Vec<runtara_environment::operations::DecisionSourceRow>> {
        Ok(self
            .instances()
            .list_decision_sources(tenant, include_answered)
            .await?)
    }

    /// The decisions of one run that closed because the run ended.
    pub async fn list_terminated_decision_sources(
        &self,
        tenant: &str,
        instance_id: &str,
    ) -> Result<Vec<runtara_environment::operations::DecisionSourceRow>> {
        Ok(self
            .instances()
            .list_terminated_decision_sources(tenant, instance_id)
            .await?)
    }

    /// Project selected state fields in one batched read.
    pub async fn operation_state_projection(
        &self,
        tenant: &str,
        ids: &[String],
        fields: &[String],
    ) -> Result<Vec<(String, Option<serde_json::Value>)>> {
        Ok(self
            .instances()
            .operation_state_projection(tenant, ids, fields)
            .await?)
    }

    /// Compact per-workflow runtime telemetry for SpaceOverview, Rollup, Groups, and GettingStarted.
    pub async fn space_runtime_telemetry(
        &self,
        tenant: &str,
        window_start_utc: chrono::DateTime<Utc>,
        hour_buckets_utc: &[chrono::DateTime<Utc>],
    ) -> Result<runtara_environment::operations::SpaceRuntimeTelemetry> {
        Ok(self
            .instances()
            .space_runtime_telemetry(tenant, window_start_utc, hour_buckets_utc)
            .await?)
    }

    /// Materialize AI token usage for a terminal instance into `instance_ai_usage`.
    pub async fn materialize_instance_ai_usage(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<usize> {
        Ok(
            handlers::handle_materialize_instance_ai_usage(&self.state, tenant_id, instance_id)
                .await?,
        )
    }

    /// Query aggregated AI token usage from `instance_ai_usage`.
    pub async fn ai_usage_rollup(
        &self,
        tenant_id: &str,
        workflow_ids: Option<&[String]>,
        since_utc: chrono::DateTime<Utc>,
        until_utc: chrono::DateTime<Utc>,
    ) -> Result<runtara_environment::ai_usage::AiUsageRollup> {
        Ok(handlers::handle_query_ai_usage_rollup(
            &self.state,
            tenant_id,
            workflow_ids,
            since_utc,
            until_utc,
        )
        .await?)
    }

    /// Resolve live workflow instances with open inputs before paging requests.
    pub async fn workflow_input_instances(
        &self,
        tenant: &str,
        workflow: &str,
    ) -> runtara_core::persistence::inputs::InputResult<Vec<String>> {
        self.instances()
            .input_candidate_ids_for_image_name_prefix(tenant, &format!("{workflow}:"))
            .await
            .map_err(|error| {
                runtara_core::persistence::inputs::InputError::Storage(error.to_string())
            })
    }

    /// Authoritative batched flags, including suspended/explicitly paused waits.
    pub async fn instances_with_open_inputs(
        &self,
        tenant: &str,
        instances: &[String],
    ) -> runtara_core::persistence::inputs::InputResult<std::collections::BTreeSet<String>> {
        self.state
            .persistence
            .input_requests()
            .ok_or_else(|| {
                runtara_core::persistence::inputs::InputError::Storage(
                    "managed inputs unavailable".into(),
                )
            })?
            .instances_with_open_inputs(tenant, instances)
            .await
    }

    /// Authoritative tenant-scoped discovery, paginated over requests.
    pub async fn list_input_requests(
        &self,
        tenant: &str,
        instances: &[String],
        offset: u64,
        limit: u32,
    ) -> runtara_core::persistence::inputs::InputResult<
        runtara_core::persistence::inputs::InputRequestPage,
    > {
        self.state
            .persistence
            .input_requests()
            .ok_or_else(|| {
                runtara_core::persistence::inputs::InputError::Storage(
                    "managed inputs unavailable".into(),
                )
            })?
            .list_inputs(tenant, instances, offset, limit)
            .await
    }

    /// Read retained request metadata, including accepted/closed requests.
    pub async fn get_input_request(
        &self,
        tenant: &str,
        instance: &str,
        request: &str,
    ) -> runtara_core::persistence::inputs::InputResult<
        runtara_core::persistence::inputs::InputRequest,
    > {
        self.state
            .persistence
            .input_requests()
            .ok_or_else(|| {
                runtara_core::persistence::inputs::InputError::Storage(
                    "managed inputs unavailable".into(),
                )
            })?
            .get_input(tenant, instance, request)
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
        self.state
            .persistence
            .input_requests()
            .ok_or_else(|| {
                runtara_core::persistence::inputs::InputError::Storage(
                    "managed inputs unavailable".into(),
                )
            })?
            .get_input_by_request_id(tenant, request)
            .await
    }

    /// Look up a persisted batch submission receipt for `(tenant, operation_id)`.
    pub async fn get_input_batch_receipt(
        &self,
        tenant: &str,
        operation_id: &str,
    ) -> runtara_core::persistence::inputs::InputResult<
        Option<runtara_core::persistence::inputs::InputBatchReceipt>,
    > {
        self.state
            .persistence
            .input_requests()
            .ok_or_else(|| {
                runtara_core::persistence::inputs::InputError::Storage(
                    "managed inputs unavailable".into(),
                )
            })?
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
        self.state
            .persistence
            .input_requests()
            .ok_or_else(|| {
                runtara_core::persistence::inputs::InputError::Storage(
                    "managed inputs unavailable".into(),
                )
            })?
            .save_input_batch_receipt(receipt)
            .await
    }

    /// Validate and accept an external input with durable operation replay.
    pub async fn submit_input_response(
        &self,
        tenant: &str,
        instance: &str,
        request: &str,
        operation: &str,
        payload: &serde_json::Value,
    ) -> runtara_core::persistence::inputs::InputResult<
        runtara_core::persistence::inputs::InputReceipt,
    > {
        let inputs = self.state.persistence.input_requests().ok_or_else(|| {
            runtara_core::persistence::inputs::InputError::Storage(
                "managed inputs unavailable".into(),
            )
        })?;
        runtara_core::persistence::inputs::submit_input(
            inputs, tenant, instance, request, operation, payload,
        )
        .await
    }

    /// Replay a trusted adapter's original caller intent after current authorization.
    pub(crate) async fn replay_contextual_input_response(
        &self,
        tenant: &str,
        instance: &str,
        request: &str,
        operation: &str,
        context: &runtara_core::persistence::inputs::InputAcceptanceContext,
    ) -> runtara_core::persistence::inputs::InputResult<
        Option<runtara_core::persistence::inputs::InputReceipt>,
    > {
        let inputs = self.state.persistence.input_requests().ok_or_else(|| {
            runtara_core::persistence::inputs::InputError::Storage(
                "managed inputs unavailable".into(),
            )
        })?;
        inputs
            .replay_input(
                tenant,
                instance,
                request,
                operation,
                runtara_core::persistence::inputs::InputReplayIdentity::Context(context.as_bytes()),
            )
            .await
    }

    /// Commit trusted retry context with the validated effective response.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn submit_contextual_input_response(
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
        self.submit_contextual_input_response_with_note(
            tenant, instance, request, operation, payload, context, None, None,
        )
        .await
    }

    /// Commit trusted retry context, optional human note, and actor attribution.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn submit_contextual_input_response_with_note(
        &self,
        tenant: &str,
        instance: &str,
        request: &str,
        operation: &str,
        payload: &serde_json::Value,
        context: &runtara_core::persistence::inputs::InputAcceptanceContext,
        note: Option<&str>,
        answered_by: Option<String>,
    ) -> runtara_core::persistence::inputs::InputResult<
        runtara_core::persistence::inputs::InputReceipt,
    > {
        let inputs = self.state.persistence.input_requests().ok_or_else(|| {
            runtara_core::persistence::inputs::InputError::Storage(
                "managed inputs unavailable".into(),
            )
        })?;
        runtara_core::persistence::inputs::submit_input_with_context_and_note(
            inputs,
            tenant,
            instance,
            request,
            operation,
            payload,
            Some(context),
            note,
            answered_by,
        )
        .await
    }

    /// Wrap the running environment's shared handler state.
    pub fn new(state: Arc<EnvironmentHandlerState>) -> Self {
        Self { state }
    }

    /// The registry that owns the `images` table.
    ///
    /// Image reads go straight to it. They used to pass through a pair of
    /// handlers that only re-shaped the row, which is a layer worth having when
    /// something has to cross a socket and not when the caller is linked
    /// against the same crate.
    fn image_registry(&self) -> ImageRegistry {
        self.state.images()
    }

    /// The repository that owns the `instances` row.
    /// Checks and moves of parked runs onto other versions of their
    /// workflows.
    pub(crate) fn run_upgrades(&self) -> runtara_environment::run_upgrade::RunUpgrades {
        self.state.run_upgrades()
    }

    /// Bulk upgrades of workflows' parked runs.
    pub(crate) fn run_upgrade_jobs(&self) -> runtara_environment::run_upgrade_jobs::RunUpgradeJobs {
        self.state.run_upgrade_jobs()
    }

    fn instances(&self) -> InstanceRepository {
        self.state.instances()
    }

    // =========================================================================
    // Instance operations
    // =========================================================================

    /// Read one instance's full state.
    #[instrument(skip(self), fields(instance_id = %instance_id), level = "debug")]
    pub async fn get_instance_status(&self, instance_id: &str) -> Result<InstanceInfo> {
        debug!("Getting instance status");

        let Some(inst) = self.instances().detail(instance_id).await? else {
            return Err(EnvironmentError::InstanceNotFound(instance_id.to_string()));
        };

        let suspension_reason = crate::types::SuspensionReason::from_stored(
            inst.status == runtara_core::domain::InstanceStatus::Suspended,
            inst.termination_reason.as_deref(),
            inst.wake_reason.as_deref(),
        );
        let waiting_for = if inst.status == runtara_core::domain::InstanceStatus::Pending {
            self.state
                .label_waits(std::slice::from_ref(&inst.instance_id))
                .await
                .map_err(|error| EnvironmentError::Failed {
                    code: "label_waits".into(),
                    message: error.to_string(),
                })?
                .remove(&inst.instance_id)
        } else {
            None
        };
        Ok(InstanceInfo {
            waiting_for,
            suspension_reason,
            instance_id: inst.instance_id,
            run_label: inst.run_label,
            parent_instance_id: inst.parent_instance_id,
            image_id: inst.image_id.unwrap_or_default(),
            image_name: inst.image_name.unwrap_or_default(),
            tenant_id: inst.tenant_id,
            status: instance_status_from_core(inst.status),
            checkpoint_id: inst.checkpoint_id,
            created_at: inst.created_at,
            started_at: inst.started_at,
            finished_at: inst.finished_at,
            input: decode_json_body(inst.input.as_deref(), instance_id, "input"),
            output: decode_json_body(inst.output.as_deref(), instance_id, "output"),
            error: inst.error,
            stderr: inst.stderr,
            retry_count: inst.retry_count,
            max_retries: inst.max_retries,
            memory_peak_bytes: inst.memory_peak_bytes,
            cpu_usage_usec: inst.cpu_usage_usec,
            termination_reason: inst
                .termination_reason
                .and_then(|s| TerminationReason::from_str(&s)),
            exit_code: inst.exit_code,
            retried_at: inst.retried_at,
            retried_from_step: inst.retried_from_step,
        })
    }

    /// Control's narrow read of one run of `tenant`; payloads over their
    /// caps are left out. `None` for a missing or foreign run.
    pub async fn control_instance(
        &self,
        tenant: &str,
        instance_id: &str,
        output_cap: usize,
        error_cap: usize,
    ) -> Result<Option<runtara_environment::control_reads::ControlInstance>> {
        Ok(self
            .instances()
            .control_instance(tenant, instance_id, output_cap, error_cap)
            .await?)
    }

    /// Control's payload-free page of runs, plus the unpaged total.
    pub async fn control_instances(
        &self,
        options: &instance_repository::ListInstancesOptions,
    ) -> Result<(
        Vec<runtara_environment::control_reads::ControlInstance>,
        i64,
    )> {
        Ok(self.instances().control_instances(options).await?)
    }

    /// A run's lineage in `tenant`, itself first ([`control_lineage`]).
    ///
    /// [`control_lineage`]: runtara_environment::instance_repository::InstanceRepository::control_lineage
    pub async fn control_lineage(
        &self,
        tenant: &str,
        instance_id: &str,
    ) -> Result<Vec<(String, Option<String>)>> {
        Ok(self
            .instances()
            .control_lineage(tenant, instance_id)
            .await?)
    }

    /// One page of a parent's launched, admitted and never-launched
    /// children.
    #[allow(clippy::too_many_arguments)]
    pub async fn control_children(
        &self,
        tenant: &str,
        parent: &str,
        options: &instance_repository::ListInstancesOptions,
        include_launched: bool,
        admitted: &[runtara_environment::control_reads::AdmittedChild],
        outcomes: &runtara_environment::control_reads::ChildOutcomes,
        order: runtara_environment::control_reads::ChildOrder,
    ) -> Result<(Vec<runtara_environment::control_reads::ControlChild>, i64)> {
        Ok(self
            .instances()
            .control_children(
                tenant,
                parent,
                options,
                include_launched,
                admitted,
                outcomes,
                order,
            )
            .await?)
    }

    /// Publish a never-launched child's outcome under the launch fence.
    pub async fn publish_external_outcome(
        &self,
        outcome: &runtara_core::persistence::ExternalOutcome,
    ) -> Result<runtara_core::persistence::PublishOutcome> {
        Ok(self
            .state
            .persistence
            .publish_external_outcome(outcome)
            .await
            .map_err(runtara_environment::error::Error::Core)?)
    }

    /// A run's published state, `None` when it has none or the run is
    /// unknown in `tenant`.
    pub async fn get_run_state(
        &self,
        tenant: &str,
        instance_id: &str,
    ) -> Result<Option<runtara_core::persistence::run_state::RunStateRecord>> {
        let Some(store) = self.state.persistence.run_state() else {
            return Ok(None);
        };
        match store.get_state(tenant, instance_id).await {
            Ok(record) => Ok(record),
            Err(runtara_core::error::CoreError::InstanceNotFound { .. }) => Ok(None),
            Err(error) => Err(runtara_environment::error::Error::Core(error).into()),
        }
    }

    /// A never-launched child's published outcome, if any.
    pub async fn get_external_outcome(
        &self,
        tenant: &str,
        instance_id: &str,
    ) -> Result<Option<runtara_core::persistence::ExternalOutcomeRecord>> {
        Ok(self
            .state
            .persistence
            .get_external_outcome(tenant, instance_id)
            .await
            .map_err(runtara_environment::error::Error::Core)?)
    }

    /// Live children of `parent` with open managed inputs.
    pub async fn parent_input_instances(
        &self,
        tenant: &str,
        parent: &str,
    ) -> runtara_core::persistence::inputs::InputResult<Vec<String>> {
        self.instances()
            .input_candidate_ids_for_parent(tenant, parent)
            .await
            .map_err(|error| {
                runtara_core::persistence::inputs::InputError::Storage(error.to_string())
            })
    }

    /// Count a tenant's instances in the given statuses.
    #[instrument(skip(self), level = "debug")]
    pub async fn count_instances_by_status(
        &self,
        tenant_id: Option<&str>,
        statuses: &[String],
        ceiling: i64,
    ) -> Result<i64> {
        Ok(self
            .instances()
            .count_by_status(tenant_id, statuses, ceiling)
            .await?)
    }

    /// List instances with optional filtering.
    #[instrument(skip(self, options), level = "debug")]
    pub async fn list_instances(
        &self,
        options: ListInstancesOptions,
    ) -> Result<ListInstancesResult> {
        debug!("Listing instances");

        let result = self
            .instances()
            .list(&list_instances_options(&options))
            .await?;
        // What the pending ones that wait for their run label wait for.
        let pending: Vec<String> = result
            .instances
            .iter()
            .filter(|inst| inst.status == runtara_core::domain::InstanceStatus::Pending)
            .map(|inst| inst.instance_id.clone())
            .collect();
        let mut waits =
            self.state
                .label_waits(&pending)
                .await
                .map_err(|error| EnvironmentError::Failed {
                    code: "label_waits".into(),
                    message: error.to_string(),
                })?;

        Ok(ListInstancesResult {
            instances: result
                .instances
                .into_iter()
                .map(|inst| InstanceSummary {
                    waiting_for: waits.remove(&inst.instance_id),
                    instance_id: inst.instance_id,
                    run_label: inst.run_label,
                    parent_instance_id: inst.parent_instance_id,
                    tenant_id: inst.tenant_id,
                    image_id: inst.image_id.unwrap_or_default(),
                    image_name: inst.image_name.unwrap_or_default(),
                    status: instance_status_from_core(inst.status),
                    created_at: inst.created_at,
                    started_at: inst.started_at,
                    finished_at: inst.finished_at,
                    has_error: inst.has_error,
                    suspension_reason: crate::types::SuspensionReason::from_stored(
                        inst.status == runtara_core::domain::InstanceStatus::Suspended,
                        inst.termination_reason.as_deref(),
                        inst.wake_reason.as_deref(),
                    ),
                    termination_reason: inst
                        .termination_reason
                        .as_deref()
                        .and_then(TerminationReason::from_str),
                    wake_reason: inst.wake_reason,
                    retried_at: inst.retried_at,
                    retried_from_step: inst.retried_from_step,
                })
                .collect(),
            total_count: result.total_count as u32,
        })
    }

    /// Read the immutable permission set persisted on `instance_id` (`None` = unrestricted).
    pub(crate) async fn get_instance_permissions(
        &self,
        instance_id: &str,
    ) -> Result<Option<runtara_dsl::run_permissions::RunPermissions>> {
        Ok(self.state.instances().get_permissions(instance_id).await?)
    }

    /// Start a new instance.
    #[instrument(skip(self, options), fields(image_id = %options.image_id, tenant_id = %options.tenant_id))]
    pub(crate) async fn start_instance(
        &self,
        options: crate::runtime_types::StartInstanceOptions,
    ) -> Result<StartInstanceResult> {
        info!("Starting instance");

        let resp = handlers::handle_start_instance(
            &self.state,
            StartInstanceRequest {
                run_label: options.run_label,
                parent: options.parent,
                image_id: options.image_id,
                tenant_id: options.tenant_id,
                instance_id: options.instance_id,
                input: options.input,
                timeout_seconds: options.timeout_seconds.map(u64::from),
                max_lifetime_seconds: options.max_lifetime_seconds,
                env: options.env,
                permissions: options.permissions,
            },
        )
        .await?;

        // Environment reports a typed refusal, so the category is read from
        // the variant rather than recovered by searching the message. Matching
        // on the text used to fold a database failure that happened to say
        // "not found" into ImageNotFound, whose handler deletes the workflow's
        // compilation record and forces a rebuild.
        match resp.rejection {
            None => Ok(StartInstanceResult {
                success: true,
                instance_id: resp.instance_id,
                deduplicated: resp.deduplicated,
                error: None,
            }),
            Some(StartRejection::SingleInstanceActive) => {
                Err(EnvironmentError::SingleInstanceActive)
            }
            Some(rejection @ StartRejection::LabelHeld { .. })
            | Some(rejection @ StartRejection::LabelUsed { .. }) => {
                Err(EnvironmentError::LabelRefused(rejection.to_string()))
            }
            Some(rejection @ StartRejection::LabelRequired) => {
                Err(EnvironmentError::LabelRequired(rejection.to_string()))
            }
            // Both are repaired by registering the image again, which is what
            // the caller's ImageNotFound handler does.
            Some(rejection @ StartRejection::ImageNotFound { .. })
            | Some(rejection @ StartRejection::ImageNotRunnable { .. }) => {
                Err(EnvironmentError::ImageNotFound(rejection.to_string()))
            }
            Some(rejection) => Ok(StartInstanceResult {
                success: false,
                instance_id: resp.instance_id,
                deduplicated: resp.deduplicated,
                error: Some(rejection.to_string()),
            }),
        }
    }

    /// Stop a running instance.
    #[instrument(skip(self, options), fields(instance_id = %options.instance_id))]
    pub async fn stop_instance(&self, options: StopInstanceOptions) -> Result<()> {
        info!(reason = %options.reason, "Stopping instance");

        let resp = handlers::handle_stop_instance(
            &self.state,
            StopInstanceRequest {
                instance_id: options.instance_id,
                reason: options.reason,
                grace_period_seconds: u64::from(options.grace_period_seconds),
            },
        )
        .await?;

        failed_unless(resp.success, "STOP_FAILED", resp.error)
    }

    /// Resume a suspended instance.
    #[instrument(skip(self), fields(instance_id = %instance_id))]
    pub async fn resume_instance(&self, instance_id: &str) -> Result<()> {
        match self.resume_instance_with(instance_id, false).await? {
            None => Ok(()),
            Some((_, error)) => failed_unless(false, "RESUME_FAILED", Some(error)),
        }
    }

    /// Resume a suspended instance; with `require_paused`, only an explicitly
    /// paused one. `Some((rejection, message))` when it was refused.
    #[instrument(skip(self), fields(instance_id = %instance_id))]
    pub async fn resume_instance_with(
        &self,
        instance_id: &str,
        require_paused: bool,
    ) -> Result<Option<(Option<handlers::ResumeRejection>, String)>> {
        info!(require_paused, "Resuming instance");

        let resp = handlers::handle_resume_instance(
            &self.state,
            ResumeInstanceRequest {
                instance_id: instance_id.to_string(),
                require_paused,
            },
        )
        .await?;
        Ok((!resp.success).then(|| {
            (
                resp.rejection,
                resp.error.unwrap_or_else(|| "Unknown error".to_string()),
            )
        }))
    }

    /// Pause an instance; a parked one pauses at once (decision D4).
    #[instrument(skip(self), fields(instance_id = %instance_id))]
    pub async fn pause_instance(
        &self,
        instance_id: &str,
    ) -> Result<handlers::PauseInstanceOutcome> {
        info!("Pausing instance");
        Ok(handlers::handle_pause_instance(&self.state, instance_id).await?)
    }

    /// Retry a failed instance from a specific 1-based step number.
    #[instrument(skip(self, request), fields(instance_id = %request.instance_id, from_step = request.from_step))]
    pub async fn retry_instance(
        &self,
        request: handlers::RetryInstanceRequest,
    ) -> Result<handlers::RetryInstanceOutcome> {
        info!("Retrying instance from step");
        Ok(handlers::handle_retry_instance(&self.state, request).await?)
    }

    /// List archived step attempts preserved across manual retries.
    #[instrument(skip(self), fields(instance_id = %instance_id), level = "debug")]
    pub async fn list_step_attempts(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<Vec<runtara_core::persistence::StepAttemptRecord>> {
        Ok(handlers::handle_list_step_attempts(&self.state, tenant_id, instance_id).await?)
    }

    /// Receipts of control mutations, when the runtime store provides them.
    pub fn control_receipts(
        &self,
    ) -> Option<&dyn runtara_core::persistence::control_receipts::ControlReceipts> {
        self.state.persistence.control_receipts()
    }

    /// Durable instance waits, when the runtime store provides them.
    pub fn instance_waits(&self) -> Option<&dyn runtara_core::persistence::waits::InstanceWaits> {
        self.state.persistence.instance_waits()
    }

    /// The narrow status read that authorizes a wait's targets.
    pub async fn wait_target_statuses(
        &self,
        tenant: &str,
        instance_ids: &[String],
    ) -> Result<Vec<runtara_environment::control_reads::WaitTargetStatus>> {
        Ok(self
            .instances()
            .wait_target_statuses(tenant, instance_ids)
            .await?)
    }

    /// Control's capped read of several runs of `tenant`.
    pub async fn control_instances_by_id(
        &self,
        tenant: &str,
        instance_ids: &[String],
        output_cap: usize,
        error_cap: usize,
    ) -> Result<Vec<runtara_environment::control_reads::ControlInstance>> {
        Ok(self
            .instances()
            .control_instances_by_id(tenant, instance_ids, output_cap, error_cap)
            .await?)
    }

    // =========================================================================
    // Signal operations
    // =========================================================================

    /// Send a lifecycle signal to an instance.
    #[instrument(skip(self), fields(instance_id = %instance_id, signal = ?signal_type))]
    pub async fn send_signal(
        &self,
        instance_id: &str,
        signal_type: SignalType,
        payload: Option<&[u8]>,
    ) -> Result<()> {
        info!("Sending signal to instance");

        let signal_str = match signal_type {
            SignalType::Cancel => "cancel",
            SignalType::Pause => "pause",
            SignalType::Shutdown => "shutdown",
        };

        match handlers::handle_send_signal(&self.state, instance_id, signal_str, payload).await? {
            SendSignalOutcome::Delivered => Ok(()),
            SendSignalOutcome::InstanceNotFound => {
                Err(EnvironmentError::InstanceNotFound(instance_id.to_string()))
            }
            SendSignalOutcome::NotSignalable { status } => Err(EnvironmentError::Failed {
                code: "SIGNAL_FAILED".to_string(),
                message: format!("Cannot send signal to instance in '{}' state", status),
            }),
            SendSignalOutcome::UnknownSignalType { signal_type } => Err(
                EnvironmentError::InvalidInput(format!("Unknown signal type: {}", signal_type)),
            ),
        }
    }

    // =========================================================================
    // Image operations
    // =========================================================================

    /// List images.
    #[instrument(skip(self, options), level = "debug")]
    pub async fn list_images(&self, options: ListImagesOptions) -> Result<ListImagesResult> {
        debug!("Listing images");

        let images = self
            .image_registry()
            .list_filtered(&ImageFilter {
                tenant_id: options.tenant_id,
                name: None,
                limit: i64::from(options.limit),
                offset: i64::from(options.offset),
            })
            .await?;

        let total_count = images.len() as u32;
        Ok(ListImagesResult {
            images: images.into_iter().map(image_summary).collect(),
            total_count,
        })
    }

    /// Look up one image by its tenant-scoped name.
    ///
    /// This goes through Environment's exact-name path rather than scanning a
    /// paginated image list. Compiled artifacts are immutable and accumulate
    /// over time, so a bounded list scan can otherwise miss a valid orphaned
    /// artifact after the first page.
    #[instrument(skip(self), fields(tenant_id = %tenant_id, name = %name), level = "debug")]
    pub async fn find_image_by_name(
        &self,
        tenant_id: &str,
        name: &str,
    ) -> Result<Option<ImageSummary>> {
        debug!("Finding image by name");

        Ok(self
            .image_registry()
            .list_filtered(&ImageFilter {
                tenant_id: Some(tenant_id.to_string()),
                name: Some(name.to_string()),
                limit: 1,
                offset: 0,
            })
            .await?
            .into_iter()
            .next()
            .map(image_summary))
    }

    /// Whether an image's registered artifact is still on disk.
    ///
    /// The compile path reuses an immutable artifact on the strength of its
    /// row; this is how it checks the file is actually there before doing so.
    #[instrument(skip(self), fields(image_id = %image_id), level = "debug")]
    pub async fn image_artifact_present(&self, image_id: &str) -> Result<bool> {
        Ok(self
            .image_registry()
            .artifact_present(image_id, self.state.artifacts.as_ref())
            .await?)
    }

    /// A tenant's image with the digest of its artifact, where the artifact
    /// is in the store: what can be run as it is. `None` for an image that is
    /// not the tenant's, has no artifact, or whose artifact is gone.
    #[instrument(skip(self), fields(image_id = %image_id, tenant_id = %tenant_id), level = "debug")]
    pub async fn image_with_artifact(
        &self,
        image_id: &str,
        tenant_id: &str,
    ) -> Result<Option<(ImageSummary, runtara_artifact_store::Digest)>> {
        let Some(image) = self
            .image_registry()
            .get_scoped(image_id, Some(tenant_id))
            .await?
        else {
            return Ok(None);
        };
        let Ok(digest) = image.artifact_digest() else {
            return Ok(None);
        };
        if !self.state.artifacts.exists(&digest).await.unwrap_or(false) {
            return Ok(None);
        }
        Ok(Some((image_summary(image), digest)))
    }

    /// Get one image, scoped to a tenant.
    #[instrument(skip(self), fields(image_id = %image_id, tenant_id = %tenant_id), level = "debug")]
    pub async fn get_image(&self, image_id: &str, tenant_id: &str) -> Result<Option<ImageSummary>> {
        debug!("Getting image");

        Ok(self
            .image_registry()
            .get_scoped(image_id, Some(tenant_id))
            .await?
            .map(image_summary))
    }

    /// Store an uploaded image artifact and register (or replace) its row.
    ///
    /// The reader is drained into memory first. Over HTTP this was a streaming
    /// multipart upload; in-process the bytes have to be materialized anyway to
    /// verify the checksum and write the file, so streaming bought nothing but
    /// a socket.
    #[instrument(skip(self, options, reader), fields(tenant_id = %options.tenant_id, name = %options.name))]
    pub async fn register_image_stream<R: tokio::io::AsyncRead + Unpin>(
        &self,
        options: RegisterImageStreamOptions,
        mut reader: R,
    ) -> Result<RegisterImageResult> {
        use tokio::io::AsyncReadExt;

        info!("Registering image");

        let mut binary = Vec::with_capacity(options.binary_size as usize);
        reader
            .read_to_end(&mut binary)
            .await
            .map_err(|e| EnvironmentError::Failed {
                code: "UPLOAD_ERROR".to_string(),
                message: format!("Failed to read image binary: {}", e),
            })?;

        // Checksum before anything is written, so a corrupted upload never
        // reaches the registry: once, for every check on the way in.
        let digest = runtara_artifact_store::Digest::of(&binary);
        if let Some(ref expected) = options.sha256
            && digest.as_str() != expected
        {
            return Err(EnvironmentError::InvalidInput(format!(
                "Checksum mismatch: expected {}, got {}",
                expected,
                digest.as_str()
            )));
        }

        let image_id = handlers::handle_store_image_digested(
            &self.state,
            handlers::StoreImageParams {
                tenant_id: options.tenant_id,
                name: options.name,
                description: options.description,
                metadata: options.metadata,
            },
            &binary,
            digest,
        )
        .await
        .map_err(|e| match e {
            handlers::StoreImageError::Io(message) => EnvironmentError::Failed {
                code: "IO_ERROR".to_string(),
                message,
            },
            handlers::StoreImageError::Invalid(message) => EnvironmentError::InvalidInput(message),
            handlers::StoreImageError::Lookup(message)
            | handlers::StoreImageError::Register(message) => EnvironmentError::Failed {
                code: "REGISTER_IMAGE_ERROR".to_string(),
                message,
            },
        })?;

        Ok(RegisterImageResult {
            success: true,
            image_id,
            error: None,
        })
    }

    // =========================================================================
    // Checkpoints, events, steps
    // =========================================================================

    /// List an instance's checkpoints.
    #[instrument(skip(self, options), fields(instance_id = %instance_id), level = "debug")]
    pub async fn list_checkpoints(
        &self,
        instance_id: &str,
        options: ListCheckpointsOptions,
    ) -> Result<ListCheckpointsResult> {
        debug!("Listing checkpoints");

        let limit = options.limit.unwrap_or(100);
        let offset = options.offset.unwrap_or(0);

        let result = handlers::handle_list_checkpoints(
            &self.state,
            instance_id,
            &handlers::ListCheckpointsParams {
                checkpoint_id: options.checkpoint_id,
                created_after: options.created_after,
                created_before: options.created_before,
                limit: i64::from(limit),
                offset: i64::from(offset),
            },
        )
        .await?;

        Ok(ListCheckpointsResult {
            checkpoints: result
                .checkpoints
                .into_iter()
                .map(|cp| CheckpointSummary {
                    checkpoint_id: cp.checkpoint_id,
                    instance_id: cp.instance_id,
                    created_at: cp.created_at,
                    data_size_bytes: cp.data_size_bytes,
                })
                .collect(),
            total_count: result.total_count as u32,
            limit,
            offset,
        })
    }

    /// List an instance's events.
    #[instrument(skip(self, options), fields(instance_id = %instance_id), level = "debug")]
    pub async fn list_events(
        &self,
        instance_id: &str,
        options: ListEventsOptions,
    ) -> Result<ListEventsResult> {
        use runtara_core::persistence::{EventSortOrder as CoreSort, ListEventsFilter};

        debug!("Listing events");

        let limit = options.limit.unwrap_or(100);
        let offset = options.offset.unwrap_or(0);

        // Event filters historically accept arbitrary strings. An unknown name
        // cannot match a domain event, so preserve the empty page response.
        let event_type = match options.event_type.as_deref() {
            Some(value) => match parse_event_type(value) {
                Some(event_type) => Some(event_type),
                None => {
                    return Ok(ListEventsResult {
                        events: Vec::new(),
                        total_count: 0,
                        limit,
                        offset,
                    });
                }
            },
            None => None,
        };

        let filter = ListEventsFilter {
            event_type,
            subtype: options.subtype,
            created_after: options.created_after,
            created_before: options.created_before,
            payload_contains: options.payload_contains,
            scope_id: options.scope_id,
            parent_scope_id: options.parent_scope_id,
            root_scopes_only: options.root_scopes_only,
            sort_order: match options.sort_order.map(|o| o.as_str()) {
                Some("asc") => CoreSort::Asc,
                _ => CoreSort::Desc,
            },
        };

        let result = handlers::handle_list_events(
            &self.state,
            instance_id,
            &filter,
            i64::from(limit),
            i64::from(offset),
        )
        .await?;

        Ok(ListEventsResult {
            events: result
                .events
                .into_iter()
                .map(|ev| EventSummary {
                    id: ev.id,
                    instance_id: ev.instance_id,
                    event_type: ev.event_type,
                    checkpoint_id: ev.checkpoint_id,
                    payload: decode_json_body(ev.payload.as_deref(), instance_id, "event payload"),
                    created_at: ev.created_at,
                    subtype: ev.subtype,
                })
                .collect(),
            total_count: result.total_count as u32,
            limit,
            offset,
        })
    }

    /// List an instance's per-step summaries.
    #[instrument(skip(self, options), fields(instance_id = %instance_id), level = "debug")]
    pub async fn list_step_summaries(
        &self,
        instance_id: &str,
        options: ListStepSummariesOptions,
    ) -> Result<ListStepSummariesResult> {
        use runtara_core::persistence::{
            EventSortOrder as CoreSort, ListPairedRecordsFilter,
            PairedRecordStatus as CoreStepStatus,
        };

        debug!("Listing step summaries");

        let limit = options.limit.unwrap_or(100);
        let offset = options.offset.unwrap_or(0);

        let filter = ListPairedRecordsFilter {
            sort_order: match options.sort_order.map(|o| o.as_str()) {
                Some("asc") => CoreSort::Asc,
                _ => CoreSort::Desc,
            },
            status: options.status.map(|s| match s {
                StepStatus::Running => CoreStepStatus::Running,
                StepStatus::Completed => CoreStepStatus::Completed,
                StepStatus::Failed => CoreStepStatus::Failed,
            }),
            kind: options.step_type,
            scope_id: options.scope_id,
            parent_scope_id: options.parent_scope_id,
            root_scopes_only: options.root_scopes_only,
            correlation_ids: options.step_ids.filter(|ids| !ids.is_empty()),
        };

        let result = handlers::handle_list_step_summaries(
            &self.state,
            instance_id,
            &filter,
            i64::from(limit),
            i64::from(offset),
        )
        .await?;

        Ok(ListStepSummariesResult {
            steps: result
                .steps
                .into_iter()
                .map(|step| StepSummary {
                    step_id: step.step_id,
                    step_name: step.step_name,
                    step_type: step.step_type,
                    status: step_status_from_core(step.status),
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
            total_count: result.total_count as u32,
            limit,
            offset,
        })
    }

    /// Walk a scope's ancestry, innermost first.
    #[instrument(skip(self), fields(instance_id = %instance_id, scope_id = %scope_id), level = "debug")]
    pub async fn get_scope_ancestors(
        &self,
        instance_id: &str,
        scope_id: &str,
    ) -> Result<Vec<ScopeInfo>> {
        debug!("Getting scope ancestors");

        Ok(
            handlers::handle_get_scope_ancestors(&self.state, instance_id, scope_id)
                .await?
                .into_iter()
                .map(|info| ScopeInfo {
                    scope_id: info.scope_id,
                    parent_scope_id: info.parent_scope_id,
                    step_id: info.step_id,
                    step_name: info.step_name,
                    step_type: info.step_type,
                    index: info.index,
                    created_at: info.created_at,
                })
                .collect(),
        )
    }
}

/// `Ok(())` when the handler reported success, otherwise the failure it named.
fn failed_unless(success: bool, code: &str, error: Option<String>) -> Result<()> {
    if success {
        return Ok(());
    }
    Err(EnvironmentError::Failed {
        code: code.to_string(),
        message: error.unwrap_or_else(|| "Unknown error".to_string()),
    })
}

/// The image fields the server reports, dropping the ones only environment
/// uses (where the artifact sits on disk, when its row was last rewritten).
fn image_summary(img: Image) -> ImageSummary {
    ImageSummary {
        image_id: img.image_id,
        tenant_id: img.tenant_id,
        name: img.name,
        description: img.description,
        created_at: img.created_at,
        metadata: img.metadata,
    }
}

/// Core's lifecycle status in the server's vocabulary.
///
/// Total, so nothing falls through. The string version this replaces carried
/// two arms that could never be taken: `instance_status` is a six-label
/// Postgres enum declared in `001_initial_schema.sql` and never altered since,
/// so the `"sleeping"` alias (a `termination_reason` label, a different column)
/// and the `_ => Unknown` catch-all were both unreachable. `Unknown` stays in
/// the server's own enum for callers that model "not observed yet"; no
/// conversion produces it from a stored row.
fn instance_status_from_core(status: runtara_core::domain::InstanceStatus) -> InstanceStatus {
    use runtara_core::domain::InstanceStatus as Core;
    match status {
        Core::Pending => InstanceStatus::Pending,
        Core::Running => InstanceStatus::Running,
        Core::Suspended => InstanceStatus::Suspended,
        Core::Completed => InstanceStatus::Completed,
        Core::Failed => InstanceStatus::Failed,
        Core::Cancelled => InstanceStatus::Cancelled,
    }
}

/// Translate the caller's filter into environment's own options.
///
/// An empty status list means "no filter", not "match nothing" — the same
/// normalization the query-string form used to do on the way in.
fn list_instances_options(
    options: &ListInstancesOptions,
) -> instance_repository::ListInstancesOptions {
    instance_repository::ListInstancesOptions {
        search: options.search.clone(),
        run_label: options.run_label.clone(),
        parent_instance_id: options.parent_instance_id.clone(),
        handoff: options.handoff.clone(),
        search_workflow_ids: options.search_workflow_ids.clone(),
        tenant_id: options.tenant_id.clone(),
        statuses: (!options.statuses.is_empty()).then(|| {
            options
                .statuses
                .iter()
                .map(|status| status.as_str().to_string())
                .collect()
        }),
        display_statuses: options.display_statuses.clone(),
        workflow_ids: options.workflow_ids.clone(),
        exact_instance_id: options.exact_instance_id.clone(),
        image_id: options.image_id.clone(),
        image_name_prefix: options.image_name_prefix.clone(),
        created_after: options.created_after,
        created_before: options.created_before,
        finished_after: options.finished_after,
        finished_before: options.finished_before,
        state_filters: options.state_filters.clone(),
        state_sort: options.state_sort.clone(),
        order_by: options.order_by.map(|o| o.as_str().to_string()),
        limit: i64::from(options.limit),
        offset: i64::from(options.offset),
    }
}

fn step_status_from_core(status: runtara_core::persistence::PairedRecordStatus) -> StepStatus {
    use runtara_core::persistence::PairedRecordStatus as Core;
    match status {
        Core::Running => StepStatus::Running,
        Core::Completed => StepStatus::Completed,
        Core::Failed => StepStatus::Failed,
    }
}

/// Parse a stored body as JSON, or `None` when there is nothing to parse.
///
/// The server's types model these as `Option<Value>`, so a body that is not
/// JSON has to come back as `None` — which is also what "no body at all" looks
/// like. That collapse used to happen behind a bare `.ok()`, silently: a
/// workflow whose output failed to parse was indistinguishable from one that
/// produced no output, with nothing anywhere to say so. It still collapses, but
/// it says so first.
fn decode_json_body(
    bytes: Option<&[u8]>,
    instance_id: &str,
    what: &str,
) -> Option<serde_json::Value> {
    let bytes = bytes?;
    if bytes.is_empty() {
        return None;
    }
    match serde_json::from_slice(bytes) {
        Ok(value) => Some(value),
        Err(error) => {
            warn!(
                instance_id = %instance_id,
                body = what,
                byte_len = bytes.len(),
                %error,
                "Stored body is not JSON; reporting it as absent"
            );
            None
        }
    }
}

/// Keeps `HashMap` in the signature list honest for callers building env maps.
pub type EnvMap = HashMap<String, String>;

fn parse_event_type(value: &str) -> Option<runtara_core::domain::EventType> {
    use runtara_core::domain::EventType;
    match value {
        "started" => Some(EventType::Started),
        "progress" => Some(EventType::Progress),
        "heartbeat" => Some(EventType::Heartbeat),
        "completed" => Some(EventType::Completed),
        "failed" => Some(EventType::Failed),
        "suspended" => Some(EventType::Suspended),
        "paused" => Some(EventType::Paused),
        "custom" => Some(EventType::Custom),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_core::domain::EventType;
    use runtara_core::persistence::{EventRecord, Persistence, memory::InMemoryPersistence};
    use runtara_environment::runner::MockRunner;

    #[tokio::test]
    async fn event_filters_keep_wire_names_and_unknown_names_match_nothing() {
        let persistence = Arc::new(InMemoryPersistence::new());
        let events = [
            ("started", EventType::Started),
            ("progress", EventType::Progress),
            ("heartbeat", EventType::Heartbeat),
            ("completed", EventType::Completed),
            ("failed", EventType::Failed),
            ("suspended", EventType::Suspended),
            ("paused", EventType::Paused),
            ("custom", EventType::Custom),
        ];
        for (_, event_type) in events {
            persistence
                .insert_event(&EventRecord {
                    id: None,
                    instance_id: "event-filter-test".into(),
                    event_type,
                    checkpoint_id: None,
                    payload: None,
                    created_at: Utc::now(),
                    subtype: None,
                })
                .await
                .unwrap();
        }
        // Event reads must use the injected persistence, with no environment I/O.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgresql://localhost:1/unused")
            .unwrap();
        let client = EnvironmentClient::new(Arc::new(EnvironmentHandlerState::new(
            pool,
            persistence,
            Arc::new(MockRunner::new()),
            std::env::temp_dir(),
        )));
        for (name, _) in events {
            let page = client
                .list_events(
                    "event-filter-test",
                    ListEventsOptions::new().with_event_type(name),
                )
                .await
                .unwrap();
            assert_eq!(page.total_count, 1, "{name}");
            assert_eq!(page.events.len(), 1, "{name}");
            assert_eq!(page.events[0].event_type, name);
        }
        let all = client
            .list_events("event-filter-test", ListEventsOptions::new())
            .await
            .unwrap();
        assert_eq!(all.total_count as usize, events.len());
        for name in ["unknown", "CUSTOM", ""] {
            let page = client
                .list_events(
                    "event-filter-test",
                    ListEventsOptions::new()
                        .with_event_type(name)
                        .with_limit(12)
                        .with_offset(3),
                )
                .await
                .unwrap();
            assert!(page.events.is_empty(), "{name}");
            assert_eq!(page.total_count, 0);
            assert_eq!((page.limit, page.offset), (12, 3));
        }
    }
}

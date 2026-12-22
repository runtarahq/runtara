// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What crosses between the API and the engine when they are two processes:
//! every operation of [`Engine`] as a named message with its answer.
//!
//! Each operation is written once here. Its name is its path, its fields are
//! its JSON body, and its answer is what the engine's method returns, written
//! as JSON. The engine answers one in the scope of the tenant it names.

use std::future::Future;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use uuid::Uuid;

use super::*;
use crate::auth::AuthContext;
use crate::authz::Permission;
use crate::workers::execution_engine::TriggerSource;

/// The path of an operation is this, then its name.
pub(crate) const OPERATIONS: &str = "/engine/v1/operations/";
/// The path of a request to a part of the API the engine serves is this, the
/// part's name, then the request's own path.
pub(crate) const SERVED: &str = "/engine/v1/served/";
/// Streaming mTLS blob upload path (`PUT /engine/v1/blobs/stream/{blob_id}`),
/// bypassing `OPERATION_LIMIT` / `HANDED_OVER_LIMIT` buffering.
pub(crate) const BLOB_STREAM: &str = "/engine/v1/blobs/stream/";
/// Dedicated `Peer::Api`-only streaming mTLS preview path
/// (`GET /engine/v1/blobs/preview/{token}`), outside `Served` and `OPERATIONS`.
pub(crate) const BLOB_PREVIEW: &str = "/engine/v1/blobs/preview/";

/// What the caller presented to the API ([`crate::auth::presented`]), on
/// every call made for one. The engine verifies it itself.
pub(crate) const PRESENTED: &str = "x-runtara-presented";
/// The tenant a request's path named, on a request it hands over.
pub(crate) const REQUESTED_TENANT: &str = "x-runtara-requested-tenant";
/// What a request came through (the API, MCP), on a request it hands over.
pub(crate) const EVENT_SOURCE: &str = "x-runtara-event-source";

/// One operation of the engine, as it is sent.
pub(crate) trait Operation: Serialize + DeserializeOwned + Send + 'static {
    const NAME: &'static str;
    type Answer: Serialize + DeserializeOwned + Send;

    /// The tenant it is for, whose scope the engine answers it in.
    fn tenant(&self) -> Option<&str>;

    /// What the caller's role and credential must allow, any one of them,
    /// for the operation to be answered: the permissions of the API's routes
    /// that ask it (`middleware::authorization::permission_for`). An
    /// operation several routes ask names each route's. Empty only where the
    /// API's own route for the same thing is open to every caller.
    const NEEDS: &'static [Permission];

    /// Makes the caller the operation names the one the engine found. Only an
    /// operation that names its caller does anything.
    fn of_caller(&mut self, caller: &AuthContext);

    fn ask(self, engine: &dyn Engine) -> impl Future<Output = Self::Answer> + Send;
}

/// Why an operation was not answered.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// Its body is not the operation, or the answer could not be written.
    Unreadable(String),
    /// It is for a tenant and came with nothing presented.
    NoCaller,
    /// It is for a tenant its caller does not act for.
    NotTheCallers,
    /// The caller's role, or what its credential is held to, does not allow
    /// it.
    NotPermitted,
    /// It is not one this peer may ask: the API asks for callers, and intake
    /// asks the few things anyone may have done.
    NotThePeers,
}

/// What the engine says of itself, which does not change while it runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct EngineFacts {
    pub available: bool,
    pub queues_compilations: bool,
    pub tests_agents: bool,
    /// What it compiles by, by which the API tells whether a compiled
    /// workflow is current.
    pub compiles_by: crate::api::repositories::workflows::CompilesBy,
    /// The release it runs. Engines behind one address run one release.
    #[serde(default)]
    pub release: Option<String>,
}

/// Whether `caller` may do what needs any one of `needs`: by its role, as
/// the API's route gate decides it, and by what its credential is held to.
fn permitted(caller: &AuthContext, needs: &[Permission]) -> bool {
    if needs.is_empty() {
        return true;
    }
    needs.iter().any(|permission| {
        caller
            .api_key_scope
            .permits(Some(*permission), &axum::http::Method::POST)
            && crate::middleware::authorization::require_permission(caller.role, *permission)
                .is_ok()
    })
}

/// Who is on the other end of the engine's listener, by its certificate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Peer {
    /// The API role, which asks for the callers it authenticated.
    Api,
    /// The intake role, which receives what anyone may send.
    Intake,
}

/// The operations intake asks, and nobody else. Each does for intake what
/// the engine does for whoever sends the request intake received: there is
/// no caller behind it, and it gives intake nothing a sender does not have.
pub(crate) const ASKED_BY_INTAKE: &[&str] = &[
    "RunSyncForAnyone",
    "OAuthRedirectForAnyone",
    "RecordPendingTriggerSample",
    "OffloadIntakeBlob",
];

macro_rules! operations {
    ($(
        $name:ident { $($(#[$field_meta:meta])* $field:ident : $ty:ty),* $(,)? } -> $answer:ty,
        needs [$($needs:ident),*],
        |$engine:ident, $op:ident| for $tenant:expr $(, as $caller:ident)? => $call:expr;
    )*) => {
        $(
            #[derive(Serialize, Deserialize)]
            pub(crate) struct $name { $($(#[$field_meta])* pub $field: $ty,)* }

            impl Operation for $name {
                const NAME: &'static str = stringify!($name);
                type Answer = $answer;
                const NEEDS: &'static [Permission] = &[$(Permission::$needs),*];

                fn tenant(&self) -> Option<&str> {
                    #[allow(unused_variables)]
                    let $op = self;
                    $tenant
                }

                fn of_caller(&mut self, _caller: &AuthContext) {
                    $(self.$caller = _caller.clone();)?
                }

                async fn ask(self, $engine: &dyn Engine) -> $answer {
                    let $op = self;
                    $call
                }
            }
        )*

        /// The name of every operation.
        #[cfg(test)]
        pub(crate) const NAMES: &[&str] = &[$(stringify!($name)),*];

        /// What each operation needs, by its name.
        #[cfg(test)]
        pub(crate) const NEEDS: &[(&str, &[Permission])] =
            &[$((stringify!($name), <$name as Operation>::NEEDS)),*];

        /// Has `engine` answer the operation `name` sent as `body` for
        /// `caller`, whom the engine verified. `None` if there is no such
        /// operation.
        ///
        /// An operation for a tenant is answered only for a caller who acts
        /// for that tenant, in that tenant's scope.
        pub(crate) async fn answer(
            engine: &dyn Engine,
            name: &str,
            body: &[u8],
            caller: Option<&AuthContext>,
            peer: Peer,
        ) -> Option<Result<Vec<u8>, Refused>> {
            let for_anyone = ASKED_BY_INTAKE.contains(&name);
            match name {
                $(stringify!($name) if for_anyone != (peer == Peer::Intake) => {
                    Some(Err(Refused::NotThePeers))
                })*
                $(stringify!($name) => Some(match serde_json::from_slice::<$name>(body) {
                    Err(error) => Err(Refused::Unreadable(error.to_string())),
                    Ok(mut operation) => {
                        let answer = match operation.tenant().map(str::to_owned) {
                            // What anyone may have done has no caller to
                            // verify: it is answered in its tenant's scope.
                            Some(tenant) if for_anyone => {
                                scoped(tenant, Box::pin(operation.ask(engine))).await
                            }
                            Some(tenant) => {
                                match caller {
                                    None => return Some(Err(Refused::NoCaller)),
                                    Some(caller) if caller.org_id != tenant => {
                                        return Some(Err(Refused::NotTheCallers));
                                    }
                                    Some(caller) if !permitted(caller, <$name>::NEEDS) => {
                                        return Some(Err(Refused::NotPermitted));
                                    }
                                    Some(caller) => operation.of_caller(caller),
                                }
                                let asker = caller.map(|caller| caller.user_id.clone());
                                let caller_scope = caller.map(|caller| caller.api_key_scope);
                                scoped(tenant, async {
                                    let answered = async {
                                        match asker {
                                            Some(asker) => {
                                                approvals::asked_by(
                                                    asker,
                                                    Box::pin(operation.ask(engine)),
                                                )
                                                .await
                                            }
                                            None => Box::pin(operation.ask(engine)).await,
                                        }
                                    };
                                    match caller_scope {
                                        Some(scope) => {
                                            crate::authz::scope::with_caller_scope(scope, answered)
                                                .await
                                        }
                                        None => answered.await,
                                    }
                                })
                                .await
                            }
                            None => Box::pin(operation.ask(engine)).await,
                        };
                        serde_json::to_vec(&answer)
                            .map_err(|error| Refused::Unreadable(error.to_string()))
                    }
                }),)*
                _ => None,
            }
        }
    };
}

operations! {
    Facts {} -> EngineFacts,
    needs [],
    |engine, _op| for None => EngineFacts {
        available: engine.available(),
        queues_compilations: engine.queues_compilations(),
        tests_agents: engine.tests_agents(),
        compiles_by: crate::api::repositories::workflows::own_compiles_by(),
        release: Some(crate::peers::release()),
    };

    // ---- Launch ---------------------------------------------------------------
    Queue {
        run_label: Option<String>,
        tenant_id: String,
        workflow_id: String,
        version: Option<i32>,
        inputs: Value,
        debug: bool,
        correlation_id: Option<String>,
        idempotency_key: Option<String>,
        trigger_source: TriggerSource,
        instance_id: Option<Uuid>,
        permissions: Option<runtara_dsl::run_permissions::RunPermissions>,
    } -> Result<QueuedExecution, ExecutionError>,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.tenant_id) => engine.queue(QueueRequest {
        run_label: op.run_label,
        tenant_id: &op.tenant_id,
        workflow_id: &op.workflow_id,
        version: op.version,
        inputs: op.inputs,
        debug: op.debug,
        correlation_id: op.correlation_id,
        idempotency_key: op.idempotency_key,
        trigger_source: op.trigger_source,
        instance_id: op.instance_id,
        permissions: op.permissions,
    }).await;

    RunSync {
        run_label: Option<String>,
        tenant_id: String,
        workflow_id: String,
        version: Option<i32>,
        inputs: Value,
        permissions: Option<runtara_dsl::run_permissions::RunPermissions>,
    } -> Result<SyncExecution, ExecutionError>,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.tenant_id) => engine.run_sync(SyncRequest {
        run_label: op.run_label,
        tenant_id: &op.tenant_id,
        workflow_id: &op.workflow_id,
        version: op.version,
        inputs: op.inputs,
        permissions: op.permissions,
    }).await;

    // Finish an OAuth flow a provider sent a user back from: what the
    // redirect does for whoever follows it. Intake asks it, having received
    // one, and hands over what was asked (a `GET` of a path and its query)
    // and the browser's cookie, and nothing else of the request. No tenant is named: the redirect
    // names its own, and the engine answers it in that tenant's scope.
    OAuthRedirectForAnyone { path_and_query: String, cookie: Option<String> }
        -> Result<HandedBack, String>,
    needs [],
    |engine, op| for None =>
        engine.finish_oauth_redirect(op.path_and_query, op.cookie).await;

    // Run a workflow and wait, for anyone: what intake asks when an HTTP
    // webhook trigger (`events/http/{trigger_id}/{action}`) has
    // `configuration.synchronous = true`. No version is named: the engine
    // runs what it approved.
    RunSyncForAnyone {
        run_label: Option<String>,
        tenant_id: String,
        workflow_id: String,
        inputs: Value,
        permissions: Option<runtara_dsl::run_permissions::RunPermissions>,
    } -> Result<SyncExecution, ExecutionError>,
    needs [],
    |engine, op| for Some(&op.tenant_id) => engine.run_sync(SyncRequest {
        run_label: op.run_label,
        tenant_id: &op.tenant_id,
        workflow_id: &op.workflow_id,
        version: None,
        inputs: op.inputs,
        permissions: op.permissions,
    }).await;

    EnqueueTriggerEvent {
        tenant_id: String,
        event: TriggerEvent,
        idempotency_key: String,
        #[serde(default)]
        fresh_idempotency: bool,
    } -> Result<EnqueuedExecution, ExecutionError>,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.tenant_id) =>
        engine
            .enqueue_trigger_event_with_freshness(
                &op.tenant_id,
                op.event,
                op.idempotency_key,
                op.fresh_idempotency,
            )
            .await;

    Replay { tenant_id: String, original_instance_id: String }
        -> Result<QueuedExecution, ExecutionError>,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.tenant_id) =>
        engine.replay(&op.tenant_id, &op.original_instance_id).await;

    // ---- Lifecycle ------------------------------------------------------------
    Stop { tenant_id: String, instance_id: String } -> Result<StopOutcome, ExecutionError>,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.tenant_id) => engine.stop(&op.tenant_id, &op.instance_id).await;

    Pause { tenant_id: String, instance_id: String } -> Result<PauseOutcome, ExecutionError>,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.tenant_id) => engine.pause(&op.tenant_id, &op.instance_id).await;

    Resume { tenant_id: String, instance_id: String } -> Result<ResumeOutcome, ExecutionError>,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.tenant_id) => engine.resume(&op.tenant_id, &op.instance_id).await;

    // A check reads the run and changes nothing: whoever may read the run's
    // history may ask. A move acts on the run, as a resume does.
    CheckUpgrade {
        tenant_id: String,
        instance_id: String,
        request: super::run_upgrades::UpgradeCheckRequest,
    } -> Result<runtara_environment::run_upgrade::UpgradeCheck, ExecutionError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) =>
        engine.check_upgrade(&op.tenant_id, &op.instance_id, op.request).await;

    ApplyUpgrade {
        tenant_id: String,
        instance_id: String,
        request: super::run_upgrades::UpgradeApplyRequest,
    } -> Result<runtara_environment::run_upgrade::UpgradeApplied, ExecutionError>,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.tenant_id) =>
        engine.apply_upgrade(&op.tenant_id, &op.instance_id, op.request).await;

    // A bulk upgrade moves runs, as a move does; reading one reads runs.
    StartRunUpgrades {
        tenant_id: String,
        workflow_id: String,
        request: super::run_upgrades::UpgradeRunsRequest,
    } -> Result<runtara_environment::run_upgrade_jobs::UpgradeJob, ExecutionError>,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.tenant_id) =>
        engine.start_run_upgrades(&op.tenant_id, &op.workflow_id, op.request).await;

    ListRunUpgrades { tenant_id: String, workflow_id: String }
        -> Result<Vec<runtara_environment::run_upgrade_jobs::UpgradeJob>, ExecutionError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) =>
        engine.list_run_upgrades(&op.tenant_id, &op.workflow_id).await;

    UpgradableRuns {
        tenant_id: String,
        workflow_id: String,
        query: super::run_upgrades::UpgradableRunsQuery,
    } -> Result<super::run_upgrades::UpgradableRunsPage, ExecutionError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) =>
        engine.upgradable_runs(&op.tenant_id, &op.workflow_id, op.query).await;

    GetRunUpgrades {
        tenant_id: String,
        workflow_id: String,
        job_id: Uuid,
        query: super::run_upgrades::UpgradeJobRunsQuery,
    } -> Result<runtara_environment::run_upgrade_jobs::UpgradeJobView, ExecutionError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) =>
        engine.get_run_upgrades(&op.tenant_id, &op.workflow_id, op.job_id, op.query).await;

    CancelRunUpgrades { tenant_id: String, workflow_id: String, job_id: Uuid }
        -> Result<runtara_environment::run_upgrade_jobs::UpgradeJobView, ExecutionError>,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.tenant_id) =>
        engine.cancel_run_upgrades(&op.tenant_id, &op.workflow_id, op.job_id).await;

    RetryInstance { tenant_id: String, instance_id: String, from_step: i32 }
        -> Result<WorkflowInstanceDto, ExecutionError>,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.tenant_id) =>
        engine.retry_instance(&op.tenant_id, &op.instance_id, op.from_step).await;

    // ---- Runs, as the API shows them ----------------------------------------------
    GetExecution { tenant_id: String, instance_id: String }
        -> Result<WorkflowInstanceDto, ExecutionError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) =>
        engine.get_execution(&op.tenant_id, &op.instance_id).await;

    GetExecutionWithMetadata { workflow_id: String, instance_id: String, tenant_id: String }
        -> Result<ExecutionWithMetadata, ExecutionError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) => engine
        .get_execution_with_metadata(&op.workflow_id, &op.instance_id, &op.tenant_id)
        .await;

    ListExecutions { tenant_id: String, workflow_id: String, page: Option<i32>, size: Option<i32> }
        -> Result<PageWorkflowInstanceHistoryDto, ExecutionError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) => engine
        .list_executions(&op.tenant_id, &op.workflow_id, op.page, op.size)
        .await;

    ListAllExecutions {
        tenant_id: String,
        page: Option<i32>,
        size: Option<i32>,
        filters: ExecutionFilters,
    } -> Result<PageWorkflowInstanceHistoryDto, ExecutionError>,
    needs [InvocationHistoryRead, WorkflowRead],
    |engine, op| for Some(&op.tenant_id) => engine
        .list_all_executions(&op.tenant_id, op.page, op.size, op.filters)
        .await;

    ExecutionSummaryOf { tenant_id: String, filters: ExecutionFilters }
        -> Result<ExecutionSummary, ExecutionError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) =>
        engine.execution_summary(&op.tenant_id, op.filters).await;

    ExecutionListingOptions { tenant_id: String, page: i32, size: i32, filters: ExecutionFilters }
        -> Result<ListInstancesOptions, ExecutionError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) => engine
        .execution_listing_options(&op.tenant_id, op.page, op.size, &op.filters)
        .await;

    AuthorizeExecution { workflow_id: String, instance_id: String, tenant_id: String }
        -> Result<InstanceInfo, ExecutionError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) => engine
        .authorize_execution(&op.workflow_id, &op.instance_id, &op.tenant_id)
        .await;

    // ---- A run's own records ------------------------------------------------------
    GetInstanceInfo { tenant_id: String, instance_id: String } -> Result<InstanceInfo, RuntimeError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) =>
        engine.get_instance_info(&op.tenant_id, &op.instance_id).await;

    ListEvents { tenant_id: String, instance_id: String, options: Option<ListEventsOptions> }
        -> Result<ListEventsResult, RuntimeError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) =>
        engine.list_events(&op.tenant_id, &op.instance_id, op.options).await;

    ListStepSummaries {
        tenant_id: String,
        instance_id: String,
        options: Option<ListStepSummariesOptions>,
    } -> Result<ListStepSummariesResult, RuntimeError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) =>
        engine.list_step_summaries(&op.tenant_id, &op.instance_id, op.options).await;

    ListStepAttempts { tenant_id: String, instance_id: String }
        -> Result<Vec<runtara_core::persistence::StepAttemptRecord>, ExecutionError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) =>
        engine.list_step_attempts(&op.tenant_id, &op.instance_id).await;

    GetScopeAncestors { tenant_id: String, instance_id: String, scope_id: String }
        -> Result<Vec<ScopeInfo>, RuntimeError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) => engine
        .get_scope_ancestors(&op.tenant_id, &op.instance_id, &op.scope_id)
        .await;

    LispModuleSteps { tenant_id: String, instance_id: String }
        -> Result<Option<Vec<crate::api::services::lisp_module_steps::LispModuleStep>>, RuntimeError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) =>
        engine.lisp_module_steps(&op.tenant_id, &op.instance_id).await;

    RunUpgradeHistory { tenant_id: String, instance_id: String }
        -> Result<Vec<runtara_environment::run_upgrade::RunUpgradeRecord>, RuntimeError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) =>
        engine.run_upgrade_history(&op.tenant_id, &op.instance_id).await;

    ListCheckpoints {
        tenant_id: String,
        instance_id: String,
        limit: Option<u32>,
        offset: Option<u32>,
    } -> Result<ListCheckpointsResult, RuntimeError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) => engine
        .list_checkpoints(&op.tenant_id, &op.instance_id, op.limit, op.offset)
        .await;

    OperationRequests {
        tenant_id: String,
        workflow_id: String,
        key: String,
        listing: ListInstancesOptions,
        fields: Vec<String>,
    } -> Result<runtara_environment::operations::RequestPage, RuntimeError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) => engine
        .operation_requests(&op.tenant_id, &op.workflow_id, &op.key, &op.listing, &op.fields)
        .await;

    // A query over one workflow's runs, read as records: paths, operators
    // and aggregates from short lists, and no SQL.
    QueryRuns {
        tenant_id: String,
        workflow_id: String,
        query: runtara_environment::run_query::RunQuery,
    } -> Result<runtara_environment::run_query::RunQueryResult, RuntimeError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) =>
        engine.query_runs(&op.tenant_id, &op.workflow_id, op.query).await;

    WorkflowRecordSummaries {
        tenant_id: String,
    } -> Result<Vec<runtara_environment::run_query::WorkflowRecordSummary>, RuntimeError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) =>
        engine.workflow_record_summaries(&op.tenant_id).await;

    // Remove records of one workflow: each label's next generation. The
    // labels' runs are not touched.
    RemoveRecords {
        tenant_id: String,
        workflow_id: String,
        labels: Vec<String>,
        purge: bool,
    } -> Result<runtara_environment::record_removal::RemoveRecordsResult, RuntimeError>,
    needs [InvocationHistoryDelete],
    |engine, op| for Some(&op.tenant_id) => engine
        .remove_records(&op.tenant_id, &op.workflow_id, op.labels, op.purge)
        .await;

    // ---- Input a run waits for ------------------------------------------------
    SubmitInputResponse {
        tenant_id: String,
        instance_id: String,
        request: String,
        operation: String,
        payload: Value,
    } -> InputResult<InputReceipt>,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.tenant_id) => engine
        .submit_input_response(
            &op.tenant_id,
            &op.instance_id,
            &op.request,
            &op.operation,
            &op.payload,
        )
        .await;

    SubmitAuthenticatedInputResponse {
        auth: AuthContext,
        instance_id: String,
        request: String,
        operation: String,
        payload: Value,
    } -> InputResult<InputReceipt>,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.auth.org_id), as auth => engine
        .submit_authenticated_input_response(
            &op.auth,
            &op.instance_id,
            &op.request,
            &op.operation,
            &op.payload,
        )
        .await;

    PendingInputPageOf { tenant_id: String, instance_id: String } -> InputResult<PendingInputPage>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) =>
        engine.pending_input_page(&op.tenant_id, &op.instance_id).await;

    // ---- Actions a workflow offers while it waits ------------------------------
    ListInstanceActions { tenant_id: String, workflow_id: String, instance_id: String }
        -> Result<Vec<WorkflowRuntimeAction>, WorkflowRuntimeError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) => engine
        .list_instance_actions(&op.tenant_id, &op.workflow_id, &op.instance_id)
        .await;

    ListWorkflowActions {
        tenant_id: String,
        workflow_id: String,
        page: Option<i32>,
        size: Option<i32>,
    } -> Result<WorkflowRuntimeActionPage, WorkflowRuntimeError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) => engine
        .list_workflow_actions(&op.tenant_id, &op.workflow_id, op.page, op.size)
        .await;

    SubmitWorkflowAction {
        auth: AuthContext,
        workflow_id: String,
        instance_id: String,
        request_id: String,
        operation_id: String,
        payload: Value,
        note: Option<String>,
    } -> Result<WorkflowActionReceipt, WorkflowRuntimeError>,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.auth.org_id), as auth => engine
        .submit_workflow_action(
            &op.auth,
            &op.workflow_id,
            &op.instance_id,
            &op.request_id,
            &op.operation_id,
            &op.payload,
            op.note.as_deref(),
        )
        .await;

    SubmitAuthenticatedInput {
        auth: AuthContext,
        instance_id: String,
        request_id: String,
        operation_id: String,
        payload: Value,
        note: Option<String>,
    } -> Result<WorkflowActionReceipt, WorkflowRuntimeError>,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.auth.org_id), as auth => engine
        .submit_authenticated_input(
            &op.auth,
            &op.instance_id,
            &op.request_id,
            &op.operation_id,
            &op.payload,
            op.note.as_deref(),
        )
        .await;

    OperationQueues { tenant_id: String } -> Result<Vec<OperationQueue>, WorkflowRuntimeError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) => engine.operation_queues(&op.tenant_id).await;

    OperationDecisionQueues { auth: AuthContext, for_whom: String }
        -> Result<DecisionQuestionsResponseDto, WorkflowRuntimeError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.auth.org_id), as auth =>
        engine.operation_decision_queues(&op.auth, &op.for_whom).await;

    QueryOperationDecisions { auth: AuthContext, body: QueryOperationRequests }
        -> Result<DecisionsResponseDto, WorkflowRuntimeError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.auth.org_id), as auth =>
        engine.query_operation_decisions(&op.auth, &op.body).await;

    GetOperationDecision { auth: AuthContext, request_id: String }
        -> Result<DecisionDto, WorkflowRuntimeError>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.auth.org_id), as auth =>
        engine.get_operation_decision(&op.auth, &op.request_id).await;

    SubmitOperationDecisionsBatch { auth: AuthContext, body: SubmitBatchRequestDto }
        -> Result<AnswerManyResultDto, WorkflowRuntimeError>,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.auth.org_id), as auth =>
        engine.submit_operation_decisions_batch(&op.auth, &op.body).await;

    // ---- Compilation ------------------------------------------------------------
    CompileWorkflow { tenant_id: String, workflow_id: String, version: i32, force_recompile: bool }
        -> Result<CompilationResultDto, CompilationError>,
    needs [WorkflowExecute, WorkflowCreate, WorkflowUpdate],
    |engine, op| for Some(&op.tenant_id) => engine
        .compile_workflow(&op.tenant_id, &op.workflow_id, op.version, op.force_recompile)
        .await;

    PublishWorkflowAgent { tenant_id: String, workflow_id: String, version: i32, slug: String }
        -> Result<Value, CompilationError>,
    needs [WorkflowExecute, WorkflowCreate, WorkflowUpdate],
    |engine, op| for Some(&op.tenant_id) => engine
        .publish_workflow_agent(&op.tenant_id, &op.workflow_id, op.version, op.slug)
        .await;

    GetImage { tenant_id: String, image_id: String } -> Result<Option<ImageSummary>, RuntimeError>,
    needs [WorkflowExecute, WorkflowCreate, WorkflowUpdate],
    |engine, op| for Some(&op.tenant_id) => engine.get_image(&op.tenant_id, &op.image_id).await;

    // ---- Connections, as a workflow names them -----------------------------------
    TenantConnections { tenant_id: String } -> Result<Vec<ConnectionRef>, String>,
    needs [WorkflowRead, WorkflowCreate, WorkflowUpdate, InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) => engine.tenant_connections(&op.tenant_id).await;

    // ---- Space overview, rollup, and table grouping ------------------------------
    // Read for the views, and by the routes that change spaces, for the live
    // events they publish.
    SpaceConnections { tenant_id: String } -> Result<Vec<SpaceConnectionInfo>, String>,
    needs [WorkflowRead, WorkflowFolderRename],
    |engine, op| for Some(&op.tenant_id) => engine.space_connections(&op.tenant_id).await;

    SpaceRuntimeTelemetry {
        tenant_id: String,
        window_start_utc: chrono::DateTime<chrono::Utc>,
        hour_buckets_utc: Vec<chrono::DateTime<chrono::Utc>>,
    } -> Result<runtara_environment::operations::SpaceRuntimeTelemetry, String>,
    needs [WorkflowRead, WorkflowFolderRename],
    |engine, op| for Some(&op.tenant_id) => engine
        .space_runtime_telemetry(&op.tenant_id, op.window_start_utc, op.hour_buckets_utc)
        .await;

    AiUsageRollup {
        tenant_id: String,
        workflow_ids: Option<Vec<String>>,
        since_utc: chrono::DateTime<chrono::Utc>,
        until_utc: chrono::DateTime<chrono::Utc>,
    } -> Result<runtara_environment::ai_usage::AiUsageRollup, String>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) => engine
        .ai_usage_rollup(&op.tenant_id, op.workflow_ids, op.since_utc, op.until_utc)
        .await;

    // Removing a space: what the engine keeps placed in it moves out first.
    VacateSpace {
        tenant_id: String,
        space_id: String,
        home_to: String,
        tag_to: Option<String>,
        dry_run: bool,
    } -> Result<SpaceVacated, String>,
    needs [WorkflowFolderRename],
    |engine, op| for Some(&op.tenant_id) => engine
        .vacate_space(
            &op.tenant_id,
            &op.space_id,
            &op.home_to,
            op.tag_to.as_deref(),
            op.dry_run,
        )
        .await;

    // Validating a closure, as saving it does: asked by the validate route
    // and by every save.
    ValidateClosure {
        tenant_id: String,
        root_workflow_id: String,
        lisp: runtara_workflows::LispClosureValidationInput,
    } -> Result<runtara_workflows::ClosureValidationReport, String>,
    needs [WorkflowRead, WorkflowCreate, WorkflowUpdate],
    |engine, op| for Some(&op.tenant_id) => engine
        .validate_closure(&op.tenant_id, &op.root_workflow_id, op.lisp)
        .await;

    // What agents a tenant published: the API lists agents to every caller
    // (its agent routes are ungated), so any member may ask.
    WorkflowAgents { tenant_id: String } -> Vec<runtara_dsl::agent_meta::AgentInfo>,
    needs [],
    |engine, op| for Some(&op.tenant_id) => engine.workflow_agents(&op.tenant_id).await;

    // What agents the engine loaded and what each can do: the agent routes
    // are ungated too. Which of them a tenant's plan includes is decided by
    // the API, which reads the plan.
    ListAgents { tenant_id: String } -> Result<AgentListing, String>,
    needs [],
    |engine, op| for Some(&op.tenant_id) => engine.list_agents(&op.tenant_id).await;

    AgentNamed { tenant_id: String, name: String, published: bool }
        -> Result<Option<runtara_dsl::agent_meta::AgentInfo>, String>,
    needs [],
    |engine, op| for Some(&op.tenant_id) =>
        engine.agent(&op.tenant_id, &op.name, op.published).await;

    // The agents' summaries the catalog lists and searches.
    AgentCatalogOf { tenant_id: String }
        -> Result<crate::api::services::agent_catalog::CatalogSnapshot, String>,
    needs [],
    |engine, op| for Some(&op.tenant_id) => engine.agent_catalog(&op.tenant_id).await;

    ComponentsStatusOf { tenant_id: String } -> Result<ComponentsStatus, String>,
    needs [],
    |engine, op| for Some(&op.tenant_id) => engine.components_status(&op.tenant_id).await;

    UnstageWorkflowAgent { tenant_id: String, slug: String } -> Result<(), String>,
    needs [WorkflowDelete, WorkflowUpdate],
    |engine, op| for Some(&op.tenant_id) =>
        engine.unstage_workflow_agent(&op.tenant_id, &op.slug).await;

    // ---- Who a caller is ---------------------------------------------------------
    // No tenant's and with no caller: it is how a caller is found.
    ApiKeyByHash { key_hash: String } -> Result<crate::api::handlers::api_keys::ApiKey, String>,
    needs [],
    |engine, op| for None => engine.api_key_by_hash(&op.key_hash).await;

    // ---- Who belongs ---------------------------------------------------------------
    // Each made by the caller, in the caller's tenant.
    InvitePeople { auth: AuthContext, request: crate::api::dto::people::InviteRequest }
        -> Result<crate::api::dto::people::InviteResponse, crate::members::MembersError>,
    needs [UserManagementAccess],
    |engine, op| for Some(&op.auth.org_id), as auth => engine.invite_people(op.auth, op.request).await;

    RevokeInvitation { auth: AuthContext, id: String } -> Result<(), crate::members::MembersError>,
    needs [UserManagementAccess],
    |engine, op| for Some(&op.auth.org_id), as auth => engine.revoke_invitation(op.auth, &op.id).await;

    RenewInvitation { auth: AuthContext, id: String }
        -> Result<crate::api::dto::people::Invitation, crate::members::MembersError>,
    needs [UserManagementAccess],
    |engine, op| for Some(&op.auth.org_id), as auth => engine.renew_invitation(op.auth, &op.id).await;

    SetMemberRole { auth: AuthContext, user_id: String, role: String }
        -> Result<(), crate::members::MembersError>,
    needs [UserManagementAccess],
    |engine, op| for Some(&op.auth.org_id), as auth => engine
        .set_member_role(op.auth, &op.user_id, &op.role)
        .await;

    RemoveMember { auth: AuthContext, user_id: String } -> Result<(), crate::members::MembersError>,
    needs [UserManagementAccess],
    |engine, op| for Some(&op.auth.org_id), as auth => engine.remove_member(op.auth, &op.user_id).await;

    // Any member may leave; the engine keeps the last owner.
    LeaveWorkspace { auth: AuthContext } -> Result<(), crate::members::MembersError>,
    needs [],
    |engine, op| for Some(&op.auth.org_id), as auth => engine.leave_workspace(op.auth).await;

    // Asked by someone who is not a member yet: what their identity provider
    // vouches for decides.
    AcceptInvitation { auth: AuthContext, token: String }
        -> Result<crate::api::dto::people::AcceptedInvitation, crate::members::MembersError>,
    needs [],
    |engine, op| for Some(&op.auth.org_id), as auth => engine.accept_invitation(op.auth, &op.token).await;

    // The tenants the caller belongs to. Asked as of the tenant the request
    // resolved to, with no membership there required: it is the caller's own.
    MyTenants { auth: AuthContext } -> Result<Vec<crate::members::MyTenant>, String>,
    needs [],
    |engine, op| for Some(&op.auth.org_id), as auth => engine.my_tenants(op.auth).await;

    SetCurrentVersion { tenant_id: String, workflow_id: String, version: i32 }
        -> Result<bool, String>,
    needs [WorkflowUpdate, WorkflowCreate],
    |engine, op| for Some(&op.tenant_id) => engine
        .set_current_version(&op.tenant_id, &op.workflow_id, op.version)
        .await;

    ActiveExecutionCount { tenant_id: String } -> Result<u64, String>,
    needs [WorkflowRead],
    |engine, op| for Some(&op.tenant_id) => engine.active_execution_count(&op.tenant_id).await;

    ListPlatformOAuthApps { tenant_id: String }
        -> Result<Vec<runtara_connections::oauth_apps::OAuthAppSummary>, String>,
    needs [ConnectionRead],
    |engine, op| for Some(&op.tenant_id) => engine.list_platform_oauth_apps(&op.tenant_id).await;

    RunStepDecisions { tenant_id: String, instance_id: String }
        -> Result<Vec<crate::api::handlers::step_summaries::RunStepDecision>, String>,
    needs [InvocationHistoryRead],
    |engine, op| for Some(&op.tenant_id) => engine
        .run_step_decisions(&op.tenant_id, &op.instance_id)
        .await;

    InvalidateCompilation { tenant_id: String, workflow_id: String, version: i32 }
        -> Result<(), String>,
    needs [WorkflowExecute, WorkflowCreate, WorkflowUpdate],
    |engine, op| for Some(&op.tenant_id) => engine
        .invalidate_compilation(&op.tenant_id, &op.workflow_id, op.version)
        .await;

    // ---- Compilation, through the queue ------------------------------------------
    EnqueueCompilation {
        tenant_id: String,
        workflow_id: String,
        version: i32,
        force_recompile: bool,
        compiled: Option<ProductEvent>,
    } -> Result<bool, CompilationQueueError>,
    needs [WorkflowExecute, WorkflowCreate, WorkflowUpdate],
    |engine, op| for Some(&op.tenant_id) => engine
        .enqueue_compilation(
            &op.tenant_id,
            &op.workflow_id,
            op.version,
            op.force_recompile,
            op.compiled,
        )
        .await;

    WaitForCompilation { tenant_id: String, workflow_id: String, version: i32, timeout_ms: u64 }
        -> Result<bool, CompilationQueueError>,
    needs [WorkflowExecute, WorkflowCreate, WorkflowUpdate],
    |engine, op| for Some(&op.tenant_id) => engine
        .wait_for_compilation(
            &op.tenant_id,
            &op.workflow_id,
            op.version,
            std::time::Duration::from_millis(op.timeout_ms),
        )
        .await;

    IsCompilationPending { tenant_id: String, workflow_id: String, version: i32 }
        -> Result<bool, CompilationQueueError>,
    needs [WorkflowExecute, WorkflowCreate, WorkflowUpdate],
    |engine, op| for Some(&op.tenant_id) => engine
        .is_compilation_pending(&op.tenant_id, &op.workflow_id, op.version)
        .await;

    MarkCompilationQueued { tenant_id: String, workflow_id: String, version: i32 } -> (),
    needs [WorkflowExecute, WorkflowCreate, WorkflowUpdate],
    |engine, op| for Some(&op.tenant_id) => engine
        .mark_compilation_queued(&op.tenant_id, &op.workflow_id, op.version)
        .await;

    CompilationProgressOf { tenant_id: String, workflow_id: String, version: i32 }
        -> Option<CompilationProgress>,
    needs [WorkflowRead],
    |engine, op| for Some(&op.tenant_id) => engine
        .compilation_progress(&op.tenant_id, &op.workflow_id, op.version)
        .await;

    // ---- Running an agent on request ----------------------------------------------
    TestAgent {
        tenant_id: String,
        agent_name: String,
        capability_id: String,
        input: Value,
        connection_id: Option<String>,
        permissions: Option<runtara_dsl::run_permissions::RunPermissions>,
    } -> Result<TestResult, AgentTestError>,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.tenant_id) => engine
        .test_agent(
            &op.tenant_id,
            &op.agent_name,
            &op.capability_id,
            op.input,
            op.connection_id,
            op.permissions,
        )
        .await;

    // ---- Ephemeral WASM Lisp REPL -------------------------------------------------
    EvalLispRepl {
        tenant_id: String,
        request: ReplEvalRequest,
    } -> Result<ReplEvalResponse, ReplEvalError>,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.tenant_id) => engine
        .eval_lisp_repl(&op.tenant_id, op.request)
        .await;

    // ---- Dry runs ---------------------------------------------------------------
    DryRun {
        tenant_id: String,
        request: crate::api::dto::dry_run::DryRunRequest,
    } -> Result<crate::api::dto::dry_run::DryRunResponse, ReplEvalError>,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.tenant_id) => engine
        .dry_run(&op.tenant_id, op.request)
        .await;

    // Record a real HTTP event payload onto a pending (`workflow_id IS NULL`)
    // start trigger. Intake asks this for whoever posted to the webhook URL.
    RecordPendingTriggerSample {
        tenant_id: String,
        trigger_id: String,
        payload: Value,
    } -> Result<bool, String>,
    needs [],
    |engine, op| for Some(&op.tenant_id) => engine
        .record_pending_trigger_sample(&op.tenant_id, &op.trigger_id, op.payload)
        .await;

    // ---- BlobRef storage, upload, preview & intake offload ------------------
    InitBlobUpload {
        tenant_id: String,
        request: crate::api::services::blob_host::BlobUploadInitRequest,
    } -> Result<
        crate::api::services::blob_host::BlobUploadInitResponse,
        crate::api::services::blob_host::BlobServiceError,
    >,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.tenant_id) => engine
        .init_blob_upload(&op.tenant_id, op.request)
        .await;

    CommitBlobUpload {
        tenant_id: String,
        blob_id: String,
    } -> Result<runtara_dsl::BlobRef, crate::api::services::blob_host::BlobServiceError>,
    needs [WorkflowExecute],
    |engine, op| for Some(&op.tenant_id) => engine
        .commit_blob_upload(&op.tenant_id, &op.blob_id)
        .await;

    GetBlobMeta {
        tenant_id: String,
        blob_id: String,
    } -> Result<runtara_dsl::BlobRef, crate::api::services::blob_host::BlobServiceError>,
    needs [WorkflowRead],
    |engine, op| for Some(&op.tenant_id) => engine
        .get_blob_meta(&op.tenant_id, &op.blob_id)
        .await;

    CreateBlobPreviewToken {
        tenant_id: String,
        blob_id: String,
    } -> Result<
        crate::api::services::blob_host::BlobPreviewUrlResponse,
        crate::api::services::blob_host::BlobServiceError,
    >,
    needs [WorkflowRead],
    |engine, op| for Some(&op.tenant_id) => engine
        .create_blob_preview_token(&op.tenant_id, &op.blob_id)
        .await;

    OffloadIntakeBlob {
        request: crate::api::services::blob_host::OffloadIntakeBlobRequest,
    } -> Result<runtara_dsl::BlobRef, crate::api::services::blob_host::BlobServiceError>,
    needs [],
    |engine, op| for Some(&op.request.tenant_id) => engine
        .offload_intake_blob(op.request)
        .await;

    GetTenantBlobConfig {
        tenant_id: String,
    } -> Result<
        crate::api::services::blob_host::TenantBlobConfigDto,
        crate::api::services::blob_host::BlobServiceError,
    >,
    needs [WorkflowRead],
    |engine, op| for Some(&op.tenant_id) => engine
        .get_tenant_blob_config(&op.tenant_id)
        .await;

    PutTenantBlobConfig {
        tenant_id: String,
        config: crate::api::services::blob_host::TenantBlobConfigDto,
    } -> Result<
        crate::api::services::blob_host::TenantBlobConfigDto,
        crate::api::services::blob_host::BlobServiceError,
    >,
    needs [UserManagementAccess],
    |engine, op| for Some(&op.tenant_id) => engine
        .put_tenant_blob_config(&op.tenant_id, op.config)
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enqueue_trigger_event_defaults_fresh_idempotency_to_false() {
        let event = TriggerEvent::http_event(
            Uuid::new_v4().to_string(),
            "tenant-1".to_string(),
            "wf-1".to_string(),
            None,
            serde_json::json!({}),
            "trig-1".to_string(),
            "run".to_string(),
            "POST".to_string(),
            vec![],
            false,
            None,
        );
        let legacy_json = serde_json::json!({
            "tenant_id": "tenant-1",
            "event": event,
            "idempotency_key": "http-event:abc",
        });
        let parsed: EnqueueTriggerEvent =
            serde_json::from_value(legacy_json).expect("legacy wire payload must deserialize");
        assert!(!parsed.fresh_idempotency);
    }
}

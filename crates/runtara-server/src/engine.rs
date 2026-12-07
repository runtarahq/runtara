// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the API asks of the engine.
//!
//! The server is two things in one process: the API, which takes requests
//! (handlers, chat channels, MCP), and the engine, which owns durable
//! execution (instances, checkpoints, signals, launches, and everything done
//! with a connection's credentials). [`Engine`] is the whole of what the
//! first may ask of the second. Code that takes requests holds an
//! `Arc<dyn Engine>` and nothing else of the engine: not the runtime client,
//! not the execution engine, not seal.
//!
//! Today the one implementation, [`LocalEngine`], calls the engine in this
//! process. The interface is kept to what can cross a process boundary, so
//! that the API and the engine can later run apart (see
//! `docs/separating-concerns.md`):
//!
//! - every call names the tenant it is for, instead of relying on the scope
//!   of the task that makes it, which does not leave the process;
//! - nothing is handed across but values: no pool, no client, no callback.

pub mod approvals;
pub mod listener;
pub mod remote;
mod wire;

use std::future::Future;
use std::sync::Arc;

use async_trait::async_trait;
use runtara_core::persistence::inputs::{InputError, InputReceipt, InputResult};
use runtara_store_postgres::tenant_scope::scoped;
use serde_json::Value;

use crate::api::dto::agent_testing::TestEngine;
use crate::api::dto::executions::{ExecutionFilters, ExecutionSummary};
use crate::api::dto::operations::{
    AnswerManyResultDto, DecisionDto, DecisionQuestionsResponseDto, DecisionsResponseDto,
    OperationQueue, QueryOperationRequests, SubmitBatchRequestDto,
};
use crate::api::dto::repl::{
    EvaluateExpressionRequest, EvaluateExpressionResponse, ReplEvalError, ReplEvalRequest,
    ReplEvalResponse,
};
use crate::api::dto::trigger_event::TriggerEvent;
use crate::api::dto::workflows::{PageWorkflowInstanceHistoryDto, WorkflowInstanceDto};
use crate::api::services::agent_testing::{
    AgentTestingService, ServiceError as AgentTestError, TestResult,
};
use crate::api::services::compilation::{
    CompilationResultDto, CompilationService, ServiceError as CompilationError,
};
use crate::api::services::conversations::{
    ConversationEvent, ConversationList, ConversationResult, ConversationState, Conversations,
    EngineRuns, ListConversations, Message, OpenConversation, ReadEvents, Sent, Stopped,
};
use crate::api::services::operators::{AgentListing, AgentsService, ComponentsStatus};
use crate::api::services::pending_inputs::PendingInputPage;
use crate::api::services::workflow_runtime::{
    WorkflowActionReceipt, WorkflowRuntimeAction, WorkflowRuntimeActionPage, WorkflowRuntimeError,
};
use crate::api::utils::connection_validation::ConnectionRef;
use crate::product_events::ProductEvent;
use crate::runtime_client::{
    GetTenantMetricsOptions, InstanceInfo, RuntimeClient, RuntimeError, TenantMetricsResult,
};
use crate::runtime_types::{
    ImageSummary, ListCheckpointsResult, ListEventsOptions, ListEventsResult, ListInstancesOptions,
    ListStepSummariesOptions, ListStepSummariesResult, ScopeInfo,
};
use crate::valkey::compilation_progress::CompilationProgress;
use crate::valkey::compilation_queue::CompilationQueueError;
use crate::workers::execution_engine::{
    ExecutionEngine, ExecutionError, PauseOutcome, QueueRequest, QueuedExecution, ResumeOutcome,
    StopOutcome, SyncExecution, SyncRequest,
};
use crate::workers::execution_outbox::EnqueuedExecution;
use crate::workers::runtara_dto::ExecutionWithMetadata;

/// A part of the HTTP API the engine serves itself, because answering it uses
/// a connection's credentials: the API hands the engine the request as it
/// arrived, once it has authenticated it, and returns what the engine answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Served {
    /// Connections: their records, types, OAuth authorization and rate limits.
    Connections,
    /// The OAuth redirect a provider sends a user back to.
    OAuthCallbacks,
    /// A tenant's object model: schemas, instances, SQL and CSV.
    ObjectModel,
    /// Triggers: registering one may register a webhook at its provider.
    Triggers,
    /// A trigger's HTTP events, each checked against its connection, from
    /// whoever sends them.
    Events,
}

impl Served {
    /// Every part.
    pub(crate) const ALL: &'static [Served] = &[
        Served::Connections,
        Served::OAuthCallbacks,
        Served::ObjectModel,
        Served::Triggers,
        Served::Events,
    ];

    /// The part's name, as it is written between two processes.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Served::Connections => "connections",
            Served::OAuthCallbacks => "o-auth-callbacks",
            Served::ObjectModel => "object-model",
            Served::Triggers => "triggers",
            Served::Events => "events",
        }
    }

    /// Whether the part is served to a caller the API authenticated. The
    /// others are sent by anyone, and say whose they are themselves: a
    /// provider's redirect, a webhook.
    pub(crate) fn has_a_caller(self) -> bool {
        match self {
            Served::Connections | Served::ObjectModel | Served::Triggers => true,
            Served::OAuthCallbacks | Served::Events => false,
        }
    }

    /// The part of that name.
    pub(crate) fn named(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|part| part.name() == name)
    }
}

/// What the API asks of the engine. See the module.
#[async_trait]
pub trait Engine: Send + Sync {
    /// Whether the engine runs workflows at all. A server started without a
    /// runtime database answers `false`, and what needs a run is refused.
    fn available(&self) -> bool;

    // ---- Launch -----------------------------------------------------------

    /// Accepts a run of a workflow, to be started as capacity allows.
    async fn queue(&self, request: QueueRequest<'_>) -> Result<QueuedExecution, ExecutionError>;

    /// Accepts a run and waits for its result.
    async fn run_sync(&self, request: SyncRequest<'_>) -> Result<SyncExecution, ExecutionError>;

    /// Accepts the run a trigger's event asks for.
    async fn enqueue_trigger_event(
        &self,
        tenant_id: &str,
        event: TriggerEvent,
        idempotency_key: String,
    ) -> Result<EnqueuedExecution, ExecutionError>;

    /// Accepts a new run with the inputs of an earlier one.
    async fn replay(
        &self,
        tenant_id: &str,
        original_instance_id: &str,
    ) -> Result<QueuedExecution, ExecutionError>;

    // ---- Lifecycle --------------------------------------------------------

    async fn stop(&self, tenant_id: &str, instance_id: &str)
    -> Result<StopOutcome, ExecutionError>;

    async fn pause(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<PauseOutcome, ExecutionError>;

    async fn resume(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<ResumeOutcome, ExecutionError>;

    async fn retry_instance(
        &self,
        tenant_id: &str,
        instance_id: &str,
        from_step: i32,
    ) -> Result<WorkflowInstanceDto, ExecutionError>;

    // ---- Runs, as the API shows them --------------------------------------

    async fn get_execution(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<WorkflowInstanceDto, ExecutionError>;

    async fn get_execution_with_metadata(
        &self,
        workflow_id: &str,
        instance_id: &str,
        tenant_id: &str,
    ) -> Result<ExecutionWithMetadata, ExecutionError>;

    async fn list_executions(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        page: Option<i32>,
        size: Option<i32>,
    ) -> Result<PageWorkflowInstanceHistoryDto, ExecutionError>;

    async fn list_all_executions(
        &self,
        tenant_id: &str,
        page: Option<i32>,
        size: Option<i32>,
        filters: ExecutionFilters,
    ) -> Result<PageWorkflowInstanceHistoryDto, ExecutionError>;

    async fn execution_summary(
        &self,
        tenant_id: &str,
        filters: ExecutionFilters,
    ) -> Result<ExecutionSummary, ExecutionError>;

    async fn execution_listing_options(
        &self,
        tenant_id: &str,
        page: i32,
        size: i32,
        filters: &ExecutionFilters,
    ) -> Result<ListInstancesOptions, ExecutionError>;

    /// The run, if it is this workflow's and this tenant's.
    async fn authorize_execution(
        &self,
        workflow_id: &str,
        instance_id: &str,
        tenant_id: &str,
    ) -> Result<InstanceInfo, ExecutionError>;

    // ---- A run's own records ----------------------------------------------

    async fn get_instance_info(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<InstanceInfo, RuntimeError>;

    async fn list_events(
        &self,
        tenant_id: &str,
        instance_id: &str,
        options: Option<ListEventsOptions>,
    ) -> Result<ListEventsResult, RuntimeError>;

    async fn list_step_summaries(
        &self,
        tenant_id: &str,
        instance_id: &str,
        options: Option<ListStepSummariesOptions>,
    ) -> Result<ListStepSummariesResult, RuntimeError>;

    async fn list_step_attempts(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<Vec<runtara_core::persistence::StepAttemptRecord>, ExecutionError>;

    async fn get_scope_ancestors(
        &self,
        tenant_id: &str,
        instance_id: &str,
        scope_id: &str,
    ) -> Result<Vec<ScopeInfo>, RuntimeError>;
    /// The steps of the module a run's image was compiled to, when the
    /// module lowering compiled it (`docs/lisp-module.md`); `None` for an
    /// image of the way in use. A view of the run names its steps by these.
    async fn lisp_module_steps(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<Option<Vec<crate::api::services::lisp_module_steps::LispModuleStep>>, RuntimeError>;

    async fn list_checkpoints(
        &self,
        tenant_id: &str,
        instance_id: &str,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<ListCheckpointsResult, RuntimeError>;

    /// A tenant's runs over time. `options` names the tenant.
    async fn get_tenant_metrics(
        &self,
        options: GetTenantMetricsOptions,
    ) -> Result<TenantMetricsResult, RuntimeError>;

    async fn operation_requests(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        key: &str,
        listing: &ListInstancesOptions,
        fields: &[String],
    ) -> Result<runtara_environment::operations::RequestPage, RuntimeError>;

    /// A query over a tenant's runs of one workflow, read as records
    /// (`docs/workflow-records.md`). It takes no SQL.
    async fn query_runs(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        query: runtara_environment::run_query::RunQuery,
    ) -> Result<runtara_environment::run_query::RunQueryResult, RuntimeError>;

    /// Per-workflow active record count and last-updated timestamp from `run_keys`.
    async fn workflow_record_summaries(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<runtara_environment::run_query::WorkflowRecordSummary>, RuntimeError>;

    /// Remove records of one workflow (`docs/workflow-records.md`, "Removing
    /// records"): each label's next generation. Never waits for or is
    /// refused by the labels' runs, which go on to their end.
    async fn remove_records(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        labels: Vec<String>,
        purge: bool,
    ) -> Result<runtara_environment::record_removal::RemoveRecordsResult, RuntimeError>;

    // ---- Input a run waits for --------------------------------------------

    async fn submit_input_response(
        &self,
        tenant_id: &str,
        instance_id: &str,
        request: &str,
        operation: &str,
        payload: &Value,
    ) -> InputResult<InputReceipt>;

    /// An answer from a signed-in caller, held to what that caller may answer.
    async fn submit_authenticated_input_response(
        &self,
        auth: &crate::auth::AuthContext,
        instance_id: &str,
        request: &str,
        operation: &str,
        payload: &Value,
    ) -> InputResult<InputReceipt>;

    /// What a run is waiting to be told, as the API shows it.
    async fn pending_input_page(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> InputResult<PendingInputPage>;

    // ---- Conversations with a workflow ------------------------------------

    /// Opens the conversation `key` names with a workflow, or finds it.
    async fn open_conversation(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        key: &str,
        open: OpenConversation,
    ) -> ConversationResult<ConversationState>;

    async fn conversation(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        key: &str,
    ) -> ConversationResult<ConversationState>;

    /// Sends a message into a conversation, which starts a run with it,
    /// answers what its run waits for, or holds it until its turn.
    async fn send_conversation_message(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        key: &str,
        message: Message,
        wait_ms: u32,
    ) -> ConversationResult<Sent>;

    /// What a conversation has for its user after event `read.after`. With
    /// `read.wait_ms`, the answer waits that long for an event when there
    /// is none, and comes as soon as there is one.
    async fn conversation_events(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        key: &str,
        read: ReadEvents,
    ) -> ConversationResult<Vec<ConversationEvent>>;

    /// A workflow's conversations, most recently active first.
    async fn conversations_of(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        list: ListConversations,
    ) -> ConversationResult<ConversationList>;

    /// Stops the run that carries a conversation; with `clear_queue`, fails
    /// the messages waiting their turn too.
    async fn stop_conversation(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        key: &str,
        clear_queue: bool,
    ) -> ConversationResult<Stopped>;

    async fn delete_conversation(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        key: &str,
    ) -> ConversationResult<bool>;

    // ---- Actions a workflow offers while it waits ---------------------------

    async fn list_instance_actions(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        instance_id: &str,
    ) -> Result<Vec<WorkflowRuntimeAction>, WorkflowRuntimeError>;

    async fn list_workflow_actions(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        page: Option<i32>,
        size: Option<i32>,
    ) -> Result<WorkflowRuntimeActionPage, WorkflowRuntimeError>;

    #[allow(clippy::too_many_arguments)]
    async fn submit_workflow_action(
        &self,
        auth: &crate::auth::AuthContext,
        workflow_id: &str,
        instance_id: &str,
        request_id: &str,
        operation_id: &str,
        payload: &Value,
        note: Option<&str>,
    ) -> Result<WorkflowActionReceipt, WorkflowRuntimeError>;

    async fn submit_authenticated_input(
        &self,
        auth: &crate::auth::AuthContext,
        instance_id: &str,
        request_id: &str,
        operation_id: &str,
        payload: &Value,
        note: Option<&str>,
    ) -> Result<WorkflowActionReceipt, WorkflowRuntimeError>;

    /// The operation queues a tenant's workflows have work in.
    async fn operation_queues(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<OperationQueue>, WorkflowRuntimeError>;

    /// Discovered M5 decision queues grouped by workflow question (`?for=me|team`).
    async fn operation_decision_queues(
        &self,
        auth: &crate::auth::AuthContext,
        for_whom: &str,
    ) -> Result<DecisionQuestionsResponseDto, WorkflowRuntimeError>;

    /// Cross-workflow inbox decision query (`POST /operations/requests/query`).
    async fn query_operation_decisions(
        &self,
        auth: &crate::auth::AuthContext,
        body: &QueryOperationRequests,
    ) -> Result<DecisionsResponseDto, WorkflowRuntimeError>;

    /// Single decision lookup across workflows (`GET /operations/requests/{requestId}`).
    async fn get_operation_decision(
        &self,
        auth: &crate::auth::AuthContext,
        request_id: &str,
    ) -> Result<DecisionDto, WorkflowRuntimeError>;

    /// Batch answer submission (`POST /operations/requests/submit-batch`).
    async fn submit_operation_decisions_batch(
        &self,
        auth: &crate::auth::AuthContext,
        body: &SubmitBatchRequestDto,
    ) -> Result<AnswerManyResultDto, WorkflowRuntimeError>;

    // ---- Compilation --------------------------------------------------------

    /// Compiles a version of a workflow and registers what it built, now.
    async fn compile_workflow(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        force_recompile: bool,
    ) -> Result<CompilationResultDto, CompilationError>;

    /// Compiles a version of a workflow as an agent other workflows may use.
    async fn publish_workflow_agent(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        slug: String,
    ) -> Result<Value, CompilationError>;

    /// What was built for an image, if the engine has it.
    async fn get_image(
        &self,
        tenant_id: &str,
        image_id: &str,
    ) -> Result<Option<ImageSummary>, RuntimeError>;

    // ---- Workflows published as agents -----------------------------------

    /// The agents a tenant published from its workflows, which its other
    /// workflows may use beside the built-in ones.
    /// Validates the closure of `root`, as saving it does, against the
    /// agents this engine has and the tenant's published ones. Where the
    /// engine validates is its own to say: on an executor, where executors
    /// are its runner. `Err` says why there is no report: the closure was
    /// not validated.
    async fn validate_closure(
        &self,
        tenant_id: &str,
        root_workflow_id: &str,
        root: runtara_dsl::ExecutionGraph,
        children: Vec<runtara_workflows::ClosureChildGraph>,
        lisp: Option<runtara_workflows::LispClosureValidationInput>,
    ) -> Result<runtara_workflows::ClosureValidationReport, String>;

    async fn workflow_agents(&self, tenant_id: &str) -> Vec<runtara_dsl::agent_meta::AgentInfo>;

    /// The agents the engine loaded, and the tenant's published ones.
    async fn list_agents(&self, tenant_id: &str) -> Result<AgentListing, String>;

    /// One agent with its capabilities: one the engine loaded, or, asked for
    /// a `published` one, one of the tenant's own.
    async fn agent(
        &self,
        tenant_id: &str,
        name: &str,
        published: bool,
    ) -> Result<Option<runtara_dsl::agent_meta::AgentInfo>, String>;

    /// The summaries of the agents a tenant may use (the engine's and the
    /// tenant's published ones), each with a digest of its full metadata:
    /// what the agent catalog lists, searches and versions, without any
    /// capability's schema.
    async fn agent_catalog(
        &self,
        tenant_id: &str,
    ) -> Result<crate::api::services::agent_catalog::CatalogSnapshot, String>;

    /// Whether the engine loaded its components, and which.
    async fn components_status(&self, tenant_id: &str) -> Result<ComponentsStatus, String>;

    /// Takes a published workflow-agent out of use, when its workflow is
    /// deleted.
    async fn unstage_workflow_agent(&self, tenant_id: &str, slug: &str) -> Result<(), String>;

    /// The API key whose hash is `key_hash`, whichever tenant's it is, if it
    /// is still good. The key is all a caller presented, so its row is looked
    /// for across tenants, which only the engine may do.
    async fn api_key_by_hash(
        &self,
        key_hash: &str,
    ) -> Result<crate::api::handlers::api_keys::ApiKey, String>;

    /// Invite people to the caller's tenant, as the caller.
    async fn invite_people(
        &self,
        auth: crate::auth::AuthContext,
        request: crate::api::dto::people::InviteRequest,
    ) -> Result<crate::api::dto::people::InviteResponse, crate::members::MembersError>;

    /// Withdraw an open invitation to the caller's tenant.
    async fn revoke_invitation(
        &self,
        auth: crate::auth::AuthContext,
        id: &str,
    ) -> Result<(), crate::members::MembersError>;

    async fn renew_invitation(
        &self,
        auth: crate::auth::AuthContext,
        id: &str,
    ) -> Result<crate::api::dto::people::Invitation, crate::members::MembersError>;

    /// Give a member of the caller's tenant another role.
    async fn set_member_role(
        &self,
        auth: crate::auth::AuthContext,
        user_id: &str,
        role: &str,
    ) -> Result<(), crate::members::MembersError>;

    /// Remove a member of the caller's tenant.
    async fn remove_member(
        &self,
        auth: crate::auth::AuthContext,
        user_id: &str,
    ) -> Result<(), crate::members::MembersError>;

    /// The caller leaves their tenant, whatever their role, unless they are its last owner.
    async fn leave_workspace(
        &self,
        auth: crate::auth::AuthContext,
    ) -> Result<(), crate::members::MembersError>;

    /// Accept an invitation to the tenant the caller's request names. The caller need not be a
    /// member yet: what their identity provider vouches for decides.
    async fn accept_invitation(
        &self,
        auth: crate::auth::AuthContext,
        token: &str,
    ) -> Result<crate::api::dto::people::AcceptedInvitation, crate::members::MembersError>;

    /// The tenants `auth`, the caller, is a member of: the one read of the
    /// members across tenants, for the caller's own subject.
    async fn my_tenants(
        &self,
        auth: crate::auth::AuthContext,
    ) -> Result<Vec<crate::members::MyTenant>, String>;

    /// What the conversation token whose hash is `token_hash` grants,
    /// whichever tenant's it is, if it has not expired. Looked for across
    /// tenants, as an API key is.
    async fn conversation_token_by_hash(
        &self,
        token_hash: &str,
    ) -> Result<crate::api::services::conversation_tokens::TokenGrant, String>;

    /// Makes a token for one conversation, acting as `auth`, the caller.
    async fn issue_conversation_token(
        &self,
        auth: crate::auth::AuthContext,
        workflow_id: &str,
        key: &str,
        issue: crate::api::services::conversation_tokens::IssueToken,
    ) -> ConversationResult<crate::api::services::conversation_tokens::IssuedToken>;

    /// Makes `version` the one that runs when a run names none, on the
    /// engine's own record. `Ok(false)` if the workflow has no such version.
    async fn set_current_version(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<bool, String>;

    /// Forgets what a version was compiled to, so that it is compiled again
    /// before it next runs: its definition was changed, or a rebuild was
    /// asked for. The record of compilations is the engine's.
    async fn invalidate_compilation(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<(), String>;

    // ---- Connections, as a workflow names them ----------------------------

    /// The connections a tenant has: what a workflow's steps may name. Their
    /// ids, kinds and titles, and nothing of what they hold.
    async fn tenant_connections(&self, tenant_id: &str) -> Result<Vec<ConnectionRef>, String>;

    // ---- Space overview, rollup, and table grouping -----------------------

    /// Connection summaries for SpaceOverview/Rollup/Groups (no credentials).
    async fn space_connections(&self, tenant_id: &str) -> Result<Vec<SpaceConnectionInfo>, String>;

    /// Object-model table summaries + space placements for SpaceOverview/Rollup/Groups.
    async fn space_tables(&self, tenant_id: &str) -> Result<Vec<SpaceTableInfo>, String>;

    /// Per-workflow runtime telemetry for SpaceOverview/Rollup/Groups/GettingStarted.
    async fn space_runtime_telemetry(
        &self,
        tenant_id: &str,
        window_start_utc: chrono::DateTime<chrono::Utc>,
        hour_buckets_utc: Vec<chrono::DateTime<chrono::Utc>>,
    ) -> Result<runtara_environment::operations::SpaceRuntimeTelemetry, String>;

    /// Assigns object-model tables to spaces atomically in `object_schema_placements`.
    async fn assign_tables_space(
        &self,
        tenant_id: &str,
        expected_source_space_id: &str,
        top_space_id: &str,
        assignments: Vec<TableSpaceGroupAssignment>,
    ) -> Result<usize, TableAssignmentError>;

    /// Moves what the engine keeps out of a space that is being removed:
    /// connections, object-model tables and triggers whose home is `space_id`
    /// go to `home_to`, and a tag of `space_id` becomes `tag_to`, or is
    /// dropped when there is none. With `dry_run` it only counts them.
    async fn vacate_space(
        &self,
        tenant_id: &str,
        space_id: &str,
        home_to: &str,
        tag_to: Option<&str>,
        dry_run: bool,
    ) -> Result<SpaceVacated, String>;

    /// Shared live event bus when running in-process on `Engine` (`LocalEngine`).
    fn live_bus(&self) -> Option<Arc<crate::valkey::live_bus::LiveEventBus>> {
        None
    }

    // ---- Compilation, through the queue -------------------------------------

    /// Whether compiles are queued for a worker, and not done as they are
    /// asked for.
    fn queues_compilations(&self) -> bool;

    /// Queues a compile of a version. `false` if one was already queued.
    /// `compiled` is the event to record when it is done, for a compile a
    /// caller asked for.
    async fn enqueue_compilation(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        force_recompile: bool,
        compiled: Option<ProductEvent>,
    ) -> Result<bool, CompilationQueueError>;

    /// Waits for a queued compile to be done. `false` if it is not in time.
    async fn wait_for_compilation(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        timeout: std::time::Duration,
    ) -> Result<bool, CompilationQueueError>;

    async fn is_compilation_pending(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<bool, CompilationQueueError>;

    /// Says a compile is queued, for whoever watches its progress.
    async fn mark_compilation_queued(&self, tenant_id: &str, workflow_id: &str, version: i32);

    /// How far a compile has got, while it is queued or under way.
    async fn compilation_progress(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Option<CompilationProgress>;

    // ---- Running an agent on request ---------------------------------------

    /// Whether this engine runs an agent's capability on request at all.
    fn tests_agents(&self) -> bool;

    /// Runs one capability of an agent with the given input, with a
    /// connection's credentials if it names one.
    async fn test_agent(
        &self,
        tenant_id: &str,
        agent_name: &str,
        capability_id: &str,
        input: Value,
        connection_id: Option<String>,
        engine: TestEngine,
    ) -> Result<TestResult, AgentTestError>;

    /// Evaluates one Runtara Lisp REPL snippet / inline workflow inside an
    /// isolated ephemeral WASM guest with no durable run or approval persisted.
    async fn eval_lisp_repl(
        &self,
        tenant_id: &str,
        request: ReplEvalRequest,
    ) -> Result<ReplEvalResponse, ReplEvalError>;

    /// Evaluates one pure expression: compiled with no effects and run in a
    /// sandbox with limits on its fuel and memory
    /// (`crate::expression_eval`). It reaches nothing of the tenant's.
    async fn evaluate_expression(
        &self,
        tenant_id: &str,
        request: EvaluateExpressionRequest,
    ) -> Result<EvaluateExpressionResponse, ReplEvalError>;

    /// Dry-runs a workflow source: compiled as deploy would, every agent call
    /// answered by `request.mocks`, no durable state, nothing leaving the
    /// sandbox but capabilities run for real.
    async fn dry_run(
        &self,
        tenant_id: &str,
        request: crate::api::dto::dry_run::DryRunRequest,
    ) -> Result<crate::api::dto::dry_run::DryRunResponse, ReplEvalError>;

    // ---- Parts of the API the engine serves --------------------------------

    /// Answers a request for `part` of the API. The request carries what the
    /// API established about its caller. A part this engine does not serve
    /// is not found.
    async fn serve(
        &self,
        part: Served,
        request: axum::extract::Request,
    ) -> axum::response::Response;

    /// Finishes an OAuth flow a provider sent a user back from: the redirect
    /// is a `GET` of `path_and_query` (under `/api/oauth/`) that anyone may
    /// send, with the `cookie` the browser sent, which binds the flow to the
    /// browser that began it. Nothing else of the request is the sender's.
    /// Intake receives it and asks this; the engine exchanges the code and
    /// seals the tokens, and answers what the user's browser is to be told.
    async fn finish_oauth_redirect(
        &self,
        path_and_query: String,
        cookie: Option<String>,
    ) -> Result<HandedBack, String>;

    /// Record a real HTTP event payload onto a pending (`workflow_id IS NULL`)
    /// start trigger. Intake asks this when an unattached trigger receives an
    /// HTTP event; the engine writes `sample_status = 'received'`, `received_via = 'real'`.
    async fn record_pending_trigger_sample(
        &self,
        tenant_id: &str,
        trigger_id: &str,
        payload: Value,
    ) -> Result<bool, String>;
}

/// The longest redirect taken: a provider's answer is in its query.
pub const MAX_OAUTH_REDIRECT: usize = 16 * 1024;
/// The most of a browser's `Cookie` header taken with a redirect.
pub const MAX_OAUTH_COOKIE: usize = 8 * 1024;
/// The most of an answer handed back for a redirect: a page that says how
/// the flow ended, or nothing with a `Location`.
const MAX_HANDED_BACK: usize = 1024 * 1024;

/// An answer to a request that was handed over as what it asked, not as it
/// arrived: its status, where it sends the browser, and its page.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct HandedBack {
    pub status: u16,
    pub location: Option<String>,
    pub content_type: Option<String>,
    /// The cookies the browser is told to keep or forget.
    #[serde(default)]
    pub set_cookies: Vec<String>,
    pub body: Vec<u8>,
}

impl axum::response::IntoResponse for HandedBack {
    fn into_response(self) -> axum::response::Response {
        use axum::http::{StatusCode, header};
        let mut response = axum::response::Response::new(axum::body::Body::from(self.body));
        *response.status_mut() =
            StatusCode::from_u16(self.status).unwrap_or(StatusCode::BAD_GATEWAY);
        for (name, value) in [
            (header::LOCATION, self.location),
            (header::CONTENT_TYPE, self.content_type),
        ] {
            if let Some(value) = value.and_then(|value| value.parse().ok()) {
                response.headers_mut().insert(name, value);
            }
        }
        for cookie in self.set_cookies {
            if let Ok(value) = cookie.parse() {
                response.headers_mut().append(header::SET_COOKIE, value);
            }
        }
        response
    }
}

/// The browser's cookie as it may be handed on with a redirect: one line,
/// of no more than [`MAX_OAUTH_COOKIE`].
pub fn a_browsers_cookie(cookie: Option<&str>) -> Option<String> {
    cookie
        .filter(|cookie| cookie.len() <= MAX_OAUTH_COOKIE && !cookie.contains(['\r', '\n']))
        .map(str::to_owned)
}

/// Whether `path_and_query` is a redirect an OAuth flow is finished with.
pub fn is_an_oauth_redirect(path_and_query: &str) -> bool {
    path_and_query.len() <= MAX_OAUTH_REDIRECT
        && path_and_query.starts_with("/api/oauth/")
        && !path_and_query.contains(['\r', '\n', ' '])
        && path_and_query.parse::<axum::http::Uri>().is_ok()
}

/// Connection metadata returned by `Engine::space_connections` (never includes secrets).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SpaceConnectionInfo {
    pub id: String,
    pub title: String,
    pub integration_id: Option<String>,
    pub status: String,
    pub space_id: Option<String>,
    pub tags: Vec<String>,
    pub valid_until: Option<chrono::DateTime<chrono::Utc>>,
}

/// Object-model table metadata + placement returned by `Engine::space_tables`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SpaceTableInfo {
    pub id: String,
    pub name: String,
    pub table_name: String,
    pub space_id: Option<String>,
    pub tags: Vec<String>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    #[serde(default)]
    pub rows: i64,
    #[serde(default)]
    pub size_bytes: i64,
    #[serde(default)]
    pub last_written_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// One group's table-to-space move instruction for `Engine::assign_tables_space`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TableSpaceGroupAssignment {
    pub group_name: String,
    pub target_space_id: String,
    pub table_ids: Vec<String>,
}

/// An item placed in spaces: its home and tags, as they were.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Placed {
    pub id: String,
    pub space_id: Option<String>,
    pub tags: Vec<String>,
}

/// What `Engine::vacate_space` moved, or would move: each connection and
/// table whose home or tags named the space, as it was placed before, and
/// the number of triggers.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SpaceVacated {
    pub connections: Vec<Placed>,
    pub tables: Vec<Placed>,
    pub triggers: i64,
}

/// Error from `Engine::assign_tables_space`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum TableAssignmentError {
    EmptyGroup(String),
    NotFound(String),
    Database(String),
}

/// The engine in this process.
pub struct LocalEngine {
    /// The workflow runtime, if this server has one.
    runtime: Option<Arc<RuntimeClient>>,
    executions: Arc<ExecutionEngine>,
    /// The server database, which the engine reads definitions from.
    pool: sqlx::PgPool,
    /// The conversations with workflows, and what carries them.
    conversations: Conversations,
    /// The agents a compiled workflow may use.
    agent_catalog: Option<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
    /// Runs an agent's capability on request, if this server allows it.
    agent_testing: Option<AgentTestingService>,
    /// What agents this engine loaded, and what each can do.
    agents: AgentsService,
    /// Connections and their sealed secrets.
    connections: Option<Arc<runtara_connections::ConnectionsFacade>>,
    /// Object-model store manager for tenant external Postgres databases.
    object_store_manager: Option<Arc<crate::api::repositories::object_model::ObjectStoreManager>>,
    /// Live SSE event bus (optional).
    live_bus: Option<Arc<crate::valkey::live_bus::LiveEventBus>>,
    /// The parts of the API this engine serves, each a router of its own.
    /// They are built after the engine is, from what the engine holds.
    served: std::sync::RwLock<std::collections::HashMap<Served, axum::Router>>,
    /// The engine that runs workflows, for a process that only receives
    /// what anyone may send (intake): it has no runtime, and asks that
    /// engine to run a workflow and wait.
    runs_elsewhere: Option<Arc<remote::RemoteEngine>>,
}

impl LocalEngine {
    pub fn new(
        runtime: Option<Arc<RuntimeClient>>,
        executions: Arc<ExecutionEngine>,
        pool: sqlx::PgPool,
    ) -> Self {
        Self {
            conversations: Conversations::new(
                pool.clone(),
                Arc::new(EngineRuns::new(runtime.clone(), executions.clone())),
            )
            .with_queue_bound(crate::api::services::conversations::queue_bound_from_env()),
            runtime,
            executions,
            pool,
            agent_catalog: None,
            agent_testing: None,
            agents: AgentsService::default(),
            connections: None,
            object_store_manager: None,
            live_bus: None,
            served: std::sync::RwLock::default(),
            runs_elsewhere: None,
        }
    }

    /// With the tenant object-model store manager.
    #[must_use]
    pub fn with_object_store_manager(
        mut self,
        manager: Arc<crate::api::repositories::object_model::ObjectStoreManager>,
    ) -> Self {
        self.object_store_manager = Some(manager);
        self
    }

    /// Attach the shared live SSE event bus.
    #[must_use]
    pub fn with_live_bus(mut self, bus: Arc<crate::valkey::live_bus::LiveEventBus>) -> Self {
        self.live_bus = Some(bus);
        self
    }

    /// The conversations this engine keeps, for what carries them.
    pub fn conversations(&self) -> Conversations {
        self.conversations.clone()
    }

    /// Keeps the pieces of conversations' replies in Valkey, where every
    /// engine reads them.
    pub fn with_valkey(mut self, valkey: Option<redis::aio::ConnectionManager>) -> Self {
        self.conversations = self.conversations.with_pieces_in(valkey);
        self
    }

    /// For intake: workflows are run by `engine`, in another process.
    pub fn with_runs_elsewhere(mut self, engine: Arc<remote::RemoteEngine>) -> Self {
        self.runs_elsewhere = Some(engine);
        self
    }

    /// With the tenants' connections.
    #[must_use]
    pub fn with_connections(
        mut self,
        connections: Arc<runtara_connections::ConnectionsFacade>,
    ) -> Self {
        self.connections = Some(connections);
        self
    }

    /// Where compiles are queued, if they are: Valkey, as the worker that
    /// takes them from the queue reads it.
    fn compile_queue(&self) -> Option<String> {
        crate::valkey::ValkeyConfig::from_env().map(|config| config.connection_url())
    }

    fn queued_compiles(&self) -> Result<String, CompilationQueueError> {
        self.compile_queue().ok_or_else(|| {
            CompilationQueueError::ConnectionError(
                "compiles are not queued on this server".to_owned(),
            )
        })
    }

    /// With the service that runs an agent's capability on request.
    #[must_use]
    /// With the agents this engine loaded.
    pub fn with_agents(mut self, agents: AgentsService) -> Self {
        self.agents = agents;
        self
    }

    pub fn with_agent_testing(mut self, agent_testing: Option<AgentTestingService>) -> Self {
        self.agent_testing = agent_testing;
        self
    }

    /// Has this engine serve `part` of the API with `router`.
    pub fn serves(&self, part: Served, router: axum::Router) {
        self.served
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(part, router);
    }

    /// With the agents this server loaded, which a compile checks a workflow
    /// against.
    #[must_use]
    pub fn with_agent_catalog(
        mut self,
        agent_catalog: Arc<runtara_dsl::agent_meta::AgentCatalog>,
    ) -> Self {
        self.agent_catalog = Some(agent_catalog);
        self
    }

    fn compiler(&self) -> CompilationService {
        let repository = Arc::new(
            crate::api::repositories::workflows::WorkflowRepository::new(self.pool.clone()),
        );
        let service = CompilationService::new(repository, self.runtime.clone())
            .with_direct_compilation(
                crate::api::services::compilation::direct_compilation_settings_from_config(),
            );
        match &self.agent_catalog {
            Some(agent_catalog) => service.with_agent_catalog(agent_catalog.clone()),
            None => service,
        }
    }

    /// An engine with no workflow runtime, as a server started without a
    /// runtime database has: it answers for what needs none (a tenant's
    /// connections, the compile queue), and refuses what needs a run.
    pub fn without_runtime(pool: sqlx::PgPool) -> Self {
        let (events, _dropped) = tokio::sync::mpsc::channel(1);
        let executions = Arc::new(ExecutionEngine::new(
            pool.clone(),
            Arc::new(crate::api::repositories::workflows::WorkflowRepository::new(pool.clone())),
            None,
            None,
            crate::product_events::ProductEventSink::new(events),
        ));
        Self::new(None, executions, pool)
    }

    fn actions(&self) -> Result<&RuntimeClient, WorkflowRuntimeError> {
        self.runtime
            .as_deref()
            .ok_or(WorkflowRuntimeError::RuntimeUnavailable)
    }

    fn runtime(&self) -> Result<&RuntimeClient, RuntimeError> {
        self.runtime.as_deref().ok_or_else(|| {
            RuntimeError::ConnectionFailed("the workflow runtime is not available".to_owned())
        })
    }

    fn inputs(&self) -> InputResult<&RuntimeClient> {
        self.runtime
            .as_deref()
            .ok_or_else(|| InputError::Storage("the workflow runtime is not available".to_owned()))
    }
}

#[async_trait]
impl Engine for LocalEngine {
    fn available(&self) -> bool {
        self.runtime.is_some()
    }

    async fn queue(&self, request: QueueRequest<'_>) -> Result<QueuedExecution, ExecutionError> {
        self.executions.queue(request).await
    }

    async fn run_sync(&self, request: SyncRequest<'_>) -> Result<SyncExecution, ExecutionError> {
        if let Some(engine) = &self.runs_elsewhere {
            return engine.run_sync_for_anyone(request).await;
        }
        self.executions.run_sync(request).await
    }

    async fn enqueue_trigger_event(
        &self,
        tenant_id: &str,
        event: TriggerEvent,
        idempotency_key: String,
    ) -> Result<EnqueuedExecution, ExecutionError> {
        self.executions
            .enqueue_trigger_event(tenant_id, event, idempotency_key)
            .await
    }

    async fn replay(
        &self,
        tenant_id: &str,
        original_instance_id: &str,
    ) -> Result<QueuedExecution, ExecutionError> {
        self.executions
            .replay(tenant_id, original_instance_id)
            .await
    }

    async fn stop(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<StopOutcome, ExecutionError> {
        self.executions.stop(tenant_id, instance_id).await
    }

    async fn pause(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<PauseOutcome, ExecutionError> {
        self.executions.pause(tenant_id, instance_id).await
    }

    async fn resume(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<ResumeOutcome, ExecutionError> {
        self.executions.resume(tenant_id, instance_id).await
    }

    async fn retry_instance(
        &self,
        tenant_id: &str,
        instance_id: &str,
        from_step: i32,
    ) -> Result<WorkflowInstanceDto, ExecutionError> {
        self.executions
            .retry_instance(tenant_id, instance_id, from_step)
            .await
    }

    async fn get_execution(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<WorkflowInstanceDto, ExecutionError> {
        self.executions.get_execution(tenant_id, instance_id).await
    }

    async fn get_execution_with_metadata(
        &self,
        workflow_id: &str,
        instance_id: &str,
        tenant_id: &str,
    ) -> Result<ExecutionWithMetadata, ExecutionError> {
        self.executions
            .get_execution_with_metadata(workflow_id, instance_id, tenant_id)
            .await
    }

    async fn list_executions(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        page: Option<i32>,
        size: Option<i32>,
    ) -> Result<PageWorkflowInstanceHistoryDto, ExecutionError> {
        self.executions
            .list_executions(tenant_id, workflow_id, page, size)
            .await
    }

    async fn list_all_executions(
        &self,
        tenant_id: &str,
        page: Option<i32>,
        size: Option<i32>,
        filters: ExecutionFilters,
    ) -> Result<PageWorkflowInstanceHistoryDto, ExecutionError> {
        self.executions
            .list_all_executions(tenant_id, page, size, filters)
            .await
    }

    async fn execution_summary(
        &self,
        tenant_id: &str,
        filters: ExecutionFilters,
    ) -> Result<ExecutionSummary, ExecutionError> {
        self.executions.execution_summary(tenant_id, filters).await
    }

    async fn execution_listing_options(
        &self,
        tenant_id: &str,
        page: i32,
        size: i32,
        filters: &ExecutionFilters,
    ) -> Result<ListInstancesOptions, ExecutionError> {
        self.executions
            .execution_listing_options(tenant_id, page, size, filters)
            .await
    }

    async fn authorize_execution(
        &self,
        workflow_id: &str,
        instance_id: &str,
        tenant_id: &str,
    ) -> Result<InstanceInfo, ExecutionError> {
        self.executions
            .authorize_execution(workflow_id, instance_id, tenant_id)
            .await
    }

    // A run's own records are read by its id alone, so it is the tenant's
    // scope that keeps another tenant's run from being found. The caller
    // names the tenant; the scope is entered here, on the engine's side.

    async fn get_instance_info(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<InstanceInfo, RuntimeError> {
        let runtime = self.runtime()?;
        scoped(tenant_id, runtime.get_instance_info(instance_id)).await
    }

    async fn list_events(
        &self,
        tenant_id: &str,
        instance_id: &str,
        options: Option<ListEventsOptions>,
    ) -> Result<ListEventsResult, RuntimeError> {
        let runtime = self.runtime()?;
        scoped(tenant_id, runtime.list_events(instance_id, options)).await
    }

    async fn list_step_summaries(
        &self,
        tenant_id: &str,
        instance_id: &str,
        options: Option<ListStepSummariesOptions>,
    ) -> Result<ListStepSummariesResult, RuntimeError> {
        let runtime = self.runtime()?;
        scoped(tenant_id, runtime.list_step_summaries(instance_id, options)).await
    }

    async fn list_step_attempts(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<Vec<runtara_core::persistence::StepAttemptRecord>, ExecutionError> {
        self.executions
            .list_step_attempts(tenant_id, instance_id)
            .await
    }

    async fn get_scope_ancestors(
        &self,
        tenant_id: &str,
        instance_id: &str,
        scope_id: &str,
    ) -> Result<Vec<ScopeInfo>, RuntimeError> {
        let runtime = self.runtime()?;
        scoped(
            tenant_id,
            runtime.get_scope_ancestors(instance_id, scope_id),
        )
        .await
    }

    async fn lisp_module_steps(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<Option<Vec<crate::api::services::lisp_module_steps::LispModuleStep>>, RuntimeError>
    {
        let runtime = self.runtime()?;
        scoped(tenant_id, async {
            let info = runtime.get_instance_info(instance_id).await?;
            let image = runtime.get_image(&info.image_id, tenant_id).await?;
            Ok(image
                .as_ref()
                .and_then(crate::api::services::lisp_module_steps::steps_of_image))
        })
        .await
    }

    async fn list_checkpoints(
        &self,
        tenant_id: &str,
        instance_id: &str,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<ListCheckpointsResult, RuntimeError> {
        let runtime = self.runtime()?;
        scoped(
            tenant_id,
            runtime.list_checkpoints(instance_id, limit, offset),
        )
        .await
    }

    async fn get_tenant_metrics(
        &self,
        options: GetTenantMetricsOptions,
    ) -> Result<TenantMetricsResult, RuntimeError> {
        self.runtime()?.get_tenant_metrics(options).await
    }

    async fn operation_requests(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        key: &str,
        listing: &ListInstancesOptions,
        fields: &[String],
    ) -> Result<runtara_environment::operations::RequestPage, RuntimeError> {
        self.runtime()?
            .operation_requests(tenant_id, workflow_id, key, listing, fields)
            .await
    }

    async fn query_runs(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        query: runtara_environment::run_query::RunQuery,
    ) -> Result<runtara_environment::run_query::RunQueryResult, RuntimeError> {
        self.runtime()?
            .query_runs(tenant_id, workflow_id, query)
            .await
    }

    async fn workflow_record_summaries(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<runtara_environment::run_query::WorkflowRecordSummary>, RuntimeError> {
        self.runtime()?.workflow_record_summaries(tenant_id).await
    }

    async fn remove_records(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        labels: Vec<String>,
        purge: bool,
    ) -> Result<runtara_environment::record_removal::RemoveRecordsResult, RuntimeError> {
        self.runtime()?
            .remove_records(tenant_id, workflow_id, &labels, purge)
            .await
    }

    async fn submit_input_response(
        &self,
        tenant_id: &str,
        instance_id: &str,
        request: &str,
        operation: &str,
        payload: &Value,
    ) -> InputResult<InputReceipt> {
        self.inputs()?
            .submit_input_response(tenant_id, instance_id, request, operation, payload)
            .await
    }

    async fn submit_authenticated_input_response(
        &self,
        auth: &crate::auth::AuthContext,
        instance_id: &str,
        request: &str,
        operation: &str,
        payload: &Value,
    ) -> InputResult<InputReceipt> {
        self.inputs()?
            .submit_authenticated_input_response(auth, instance_id, request, operation, payload)
            .await
    }

    async fn pending_input_page(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> InputResult<PendingInputPage> {
        crate::api::services::pending_inputs::pending_input_page(
            self.inputs()?,
            tenant_id,
            instance_id,
        )
        .await
    }

    async fn open_conversation(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        key: &str,
        open: OpenConversation,
    ) -> ConversationResult<ConversationState> {
        self.conversations
            .open(tenant_id, workflow_id, key, open)
            .await
    }

    async fn conversation(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        key: &str,
    ) -> ConversationResult<ConversationState> {
        self.conversations.state(tenant_id, workflow_id, key).await
    }

    async fn send_conversation_message(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        key: &str,
        message: Message,
        wait_ms: u32,
    ) -> ConversationResult<Sent> {
        self.conversations
            .send_and_wait(
                tenant_id,
                workflow_id,
                key,
                message,
                std::time::Duration::from_millis(u64::from(wait_ms)),
            )
            .await
    }

    async fn conversation_events(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        key: &str,
        read: ReadEvents,
    ) -> ConversationResult<Vec<ConversationEvent>> {
        self.conversations
            .read(tenant_id, workflow_id, key, read)
            .await
    }

    async fn conversations_of(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        list: ListConversations,
    ) -> ConversationResult<ConversationList> {
        self.conversations.list(tenant_id, workflow_id, list).await
    }

    async fn stop_conversation(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        key: &str,
        clear_queue: bool,
    ) -> ConversationResult<Stopped> {
        self.conversations
            .stop(tenant_id, workflow_id, key, clear_queue)
            .await
    }

    async fn delete_conversation(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        key: &str,
    ) -> ConversationResult<bool> {
        self.conversations.delete(tenant_id, workflow_id, key).await
    }

    async fn list_instance_actions(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        instance_id: &str,
    ) -> Result<Vec<WorkflowRuntimeAction>, WorkflowRuntimeError> {
        crate::api::services::workflow_runtime::list_instance_actions(
            self.actions()?,
            tenant_id,
            workflow_id,
            instance_id,
        )
        .await
    }

    async fn list_workflow_actions(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        page: Option<i32>,
        size: Option<i32>,
    ) -> Result<WorkflowRuntimeActionPage, WorkflowRuntimeError> {
        crate::api::services::workflow_runtime::list_workflow_actions(
            &self.executions,
            self.actions()?,
            tenant_id,
            workflow_id,
            page,
            size,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn submit_workflow_action(
        &self,
        auth: &crate::auth::AuthContext,
        workflow_id: &str,
        instance_id: &str,
        request_id: &str,
        operation_id: &str,
        payload: &Value,
        note: Option<&str>,
    ) -> Result<WorkflowActionReceipt, WorkflowRuntimeError> {
        let receipt = crate::api::services::workflow_runtime::submit_workflow_action(
            &self.executions,
            self.actions()?,
            &self.pool,
            auth,
            workflow_id,
            instance_id,
            request_id,
            operation_id,
            payload,
            note,
        )
        .await?;
        if let Some(bus) = &self.live_bus {
            if let Some(ref decision) = receipt.decision {
                bus.publish(
                    &auth.org_id,
                    crate::valkey::live_bus::LiveBusEventPayload::DecisionAnswered {
                        decision: decision.clone(),
                    },
                )
                .await;
            } else {
                crate::api::services::live_events::publish_decision_by_id(
                    &self.pool,
                    self.runtime.as_deref(),
                    bus,
                    &auth.org_id,
                    request_id,
                    true,
                )
                .await;
            }
            crate::api::services::live_events::publish_waiting_count(
                &self.pool,
                self.runtime.as_deref(),
                bus,
                &auth.org_id,
            )
            .await;
            crate::api::services::live_events::publish_run_lifecycle(
                &self.pool,
                self.runtime.as_deref(),
                Some(self),
                bus,
                &auth.org_id,
                instance_id,
                false,
            )
            .await;
            crate::api::services::live_events::publish_run_step(
                &self.pool,
                self.runtime.as_deref(),
                Some(self),
                bus,
                &auth.org_id,
                instance_id,
                None,
            )
            .await;
        }
        Ok(receipt)
    }

    async fn submit_authenticated_input(
        &self,
        auth: &crate::auth::AuthContext,
        instance_id: &str,
        request_id: &str,
        operation_id: &str,
        payload: &Value,
        note: Option<&str>,
    ) -> Result<WorkflowActionReceipt, WorkflowRuntimeError> {
        let receipt = crate::api::services::workflow_runtime::submit_authenticated_input_with_note(
            self.actions()?,
            &self.pool,
            auth,
            None,
            instance_id,
            request_id,
            operation_id,
            payload,
            note,
        )
        .await?;
        if let Some(bus) = &self.live_bus {
            if let Some(ref decision) = receipt.decision {
                bus.publish(
                    &auth.org_id,
                    crate::valkey::live_bus::LiveBusEventPayload::DecisionAnswered {
                        decision: decision.clone(),
                    },
                )
                .await;
            } else {
                crate::api::services::live_events::publish_decision_by_id(
                    &self.pool,
                    self.runtime.as_deref(),
                    bus,
                    &auth.org_id,
                    request_id,
                    true,
                )
                .await;
            }
            crate::api::services::live_events::publish_waiting_count(
                &self.pool,
                self.runtime.as_deref(),
                bus,
                &auth.org_id,
            )
            .await;
            crate::api::services::live_events::publish_run_lifecycle(
                &self.pool,
                self.runtime.as_deref(),
                Some(self),
                bus,
                &auth.org_id,
                instance_id,
                false,
            )
            .await;
            crate::api::services::live_events::publish_run_step(
                &self.pool,
                self.runtime.as_deref(),
                Some(self),
                bus,
                &auth.org_id,
                instance_id,
                None,
            )
            .await;
        }
        Ok(receipt)
    }

    async fn operation_queues(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<OperationQueue>, WorkflowRuntimeError> {
        crate::api::services::operations::discover_queues(
            &crate::api::repositories::operations::OperationsRepository::new(self.pool.clone()),
            self.actions()?,
            tenant_id,
        )
        .await
    }

    async fn operation_decision_queues(
        &self,
        auth: &crate::auth::AuthContext,
        for_whom: &str,
    ) -> Result<DecisionQuestionsResponseDto, WorkflowRuntimeError> {
        crate::api::services::operations::discover_decision_questions(
            &self.pool,
            self.actions()?,
            auth,
            for_whom,
        )
        .await
    }

    async fn query_operation_decisions(
        &self,
        auth: &crate::auth::AuthContext,
        body: &QueryOperationRequests,
    ) -> Result<DecisionsResponseDto, WorkflowRuntimeError> {
        crate::api::services::operations::query_inbox_decisions(
            &self.pool,
            self.actions()?,
            auth,
            body,
        )
        .await
    }

    async fn get_operation_decision(
        &self,
        auth: &crate::auth::AuthContext,
        request_id: &str,
    ) -> Result<DecisionDto, WorkflowRuntimeError> {
        crate::api::services::operations::get_single_decision(
            &self.pool,
            self.actions()?,
            auth,
            request_id,
        )
        .await
    }

    async fn submit_operation_decisions_batch(
        &self,
        auth: &crate::auth::AuthContext,
        body: &SubmitBatchRequestDto,
    ) -> Result<AnswerManyResultDto, WorkflowRuntimeError> {
        let res = crate::api::services::operations::submit_decisions_batch(
            &self.pool,
            self.actions()?,
            auth,
            body,
        )
        .await?;
        if let Some(bus) = &self.live_bus
            && !res.answered.is_empty()
        {
            let mut seen_runs = std::collections::BTreeSet::new();
            for decision in &res.answered {
                bus.publish(
                    &auth.org_id,
                    crate::valkey::live_bus::LiveBusEventPayload::DecisionAnswered {
                        decision: decision.clone(),
                    },
                )
                .await;
                seen_runs.insert(decision.run_id.clone());
            }
            for run_id in seen_runs {
                crate::api::services::live_events::publish_run_lifecycle(
                    &self.pool,
                    self.runtime.as_deref(),
                    Some(self),
                    bus,
                    &auth.org_id,
                    &run_id,
                    false,
                )
                .await;
                crate::api::services::live_events::publish_run_step(
                    &self.pool,
                    self.runtime.as_deref(),
                    Some(self),
                    bus,
                    &auth.org_id,
                    &run_id,
                    None,
                )
                .await;
            }
            crate::api::services::live_events::publish_waiting_count(
                &self.pool,
                self.runtime.as_deref(),
                bus,
                &auth.org_id,
            )
            .await;
        }
        Ok(res)
    }

    async fn compile_workflow(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        force_recompile: bool,
    ) -> Result<CompilationResultDto, CompilationError> {
        approvals::approve_as_asked(tenant_id, workflow_id, version)
            .await
            .map_err(CompilationError::DatabaseError)?;
        self.compiler()
            .compile_workflow(tenant_id, workflow_id, version, force_recompile)
            .await
    }

    async fn publish_workflow_agent(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        slug: String,
    ) -> Result<Value, CompilationError> {
        approvals::approve_as_asked(tenant_id, workflow_id, version)
            .await
            .map_err(CompilationError::DatabaseError)?;
        self.compiler()
            .publish_workflow_agent(tenant_id, workflow_id, version, slug)
            .await
    }

    async fn get_image(
        &self,
        tenant_id: &str,
        image_id: &str,
    ) -> Result<Option<ImageSummary>, RuntimeError> {
        self.runtime()?.get_image(image_id, tenant_id).await
    }

    async fn validate_closure(
        &self,
        tenant_id: &str,
        root_workflow_id: &str,
        root: runtara_dsl::ExecutionGraph,
        children: Vec<runtara_workflows::ClosureChildGraph>,
        lisp: Option<runtara_workflows::LispClosureValidationInput>,
    ) -> Result<runtara_workflows::ClosureValidationReport, String> {
        // Published workflow-agents are visible to validation through the
        // tenant's overlay: a parent may target `agentId: <slug>`.
        let base = self.agent_catalog.clone().unwrap_or_default();
        let catalog = crate::workflow_agents::catalog_with_workflow_agents(&base, tenant_id);
        if crate::validation_placed::installed() {
            let request = runtara_workflows::ClosureValidationRequest {
                root_workflow_id: root_workflow_id.to_owned(),
                root,
                catalog: (*catalog).clone(),
                children,
                lisp,
            };
            return crate::validation_placed::validate(tenant_id, &request).await;
        }
        let root_workflow_id = root_workflow_id.to_owned();
        tokio::task::spawn_blocking(move || {
            if let Some(lisp_in) = lisp {
                crate::validation_sandbox::validate_lisp_workflow_closure(
                    &root_workflow_id,
                    &lisp_in.root_source,
                    &catalog,
                    &lisp_in.children,
                )
            } else {
                crate::validation_sandbox::validate_workflow_closure(
                    &root_workflow_id,
                    &root,
                    &catalog,
                    &children,
                )
            }
        })
        .await
        .map_err(|error| format!("validating: {error}"))
    }

    async fn workflow_agents(&self, tenant_id: &str) -> Vec<runtara_dsl::agent_meta::AgentInfo> {
        crate::workflow_agents::staged_tenant_agents(tenant_id)
    }

    async fn list_agents(&self, tenant_id: &str) -> Result<AgentListing, String> {
        Ok(AgentListing {
            built_in: self.agents.list_agents(),
            published: self.agents.published_agent_summaries(tenant_id),
        })
    }

    async fn agent(
        &self,
        tenant_id: &str,
        name: &str,
        published: bool,
    ) -> Result<Option<runtara_dsl::agent_meta::AgentInfo>, String> {
        Ok(if published {
            self.agents.published_agent(tenant_id, name)
        } else {
            self.agents.get_agent(name).ok()
        })
    }

    async fn agent_catalog(
        &self,
        tenant_id: &str,
    ) -> Result<crate::api::services::agent_catalog::CatalogSnapshot, String> {
        Ok(self.agents.catalog_snapshot(tenant_id))
    }

    async fn components_status(&self, _tenant_id: &str) -> Result<ComponentsStatus, String> {
        let (loaded, agent_ids, capability_count) = self.agents.components_status();
        Ok(ComponentsStatus {
            loaded,
            agent_ids,
            capability_count,
        })
    }

    async fn unstage_workflow_agent(&self, tenant_id: &str, slug: &str) -> Result<(), String> {
        crate::workflow_agents::unstage(tenant_id, slug)
            .await
            .map_err(|error| error.to_string())
    }

    async fn api_key_by_hash(
        &self,
        key_hash: &str,
    ) -> Result<crate::api::handlers::api_keys::ApiKey, String> {
        // Within a tenant already named, only that tenant's keys are found.
        runtara_store_postgres::tenant_scope::locating(
            crate::api::handlers::api_keys::validate_api_key_by_hash(&self.pool, key_hash),
        )
        .await
    }

    async fn invite_people(
        &self,
        auth: crate::auth::AuthContext,
        request: crate::api::dto::people::InviteRequest,
    ) -> Result<crate::api::dto::people::InviteResponse, crate::members::MembersError> {
        let tenant = auth.org_id.clone();
        let (mut response, made) =
            crate::members::invite(&self.pool, &tenant, Some(&auth), request).await?;
        let emailed = crate::members::email_invitations(&self.pool, &tenant, &made).await;
        for (invitation, emailed) in response.invitations.iter_mut().zip(emailed) {
            invitation.emailed = Some(emailed);
        }
        Ok(response)
    }

    async fn revoke_invitation(
        &self,
        auth: crate::auth::AuthContext,
        id: &str,
    ) -> Result<(), crate::members::MembersError> {
        crate::members::revoke_invitation(&self.pool, &auth.org_id.clone(), &auth, id).await
    }

    async fn renew_invitation(
        &self,
        auth: crate::auth::AuthContext,
        id: &str,
    ) -> Result<crate::api::dto::people::Invitation, crate::members::MembersError> {
        let tenant = auth.org_id.clone();
        let (mut invitation, token) =
            crate::members::renew_invitation(&self.pool, &tenant, &auth, id).await?;
        let emailed =
            crate::members::email_invitations(&self.pool, &tenant, &[(invitation.clone(), token)])
                .await;
        invitation.emailed = emailed.into_iter().next();
        Ok(invitation)
    }

    async fn set_member_role(
        &self,
        auth: crate::auth::AuthContext,
        user_id: &str,
        role: &str,
    ) -> Result<(), crate::members::MembersError> {
        crate::members::set_role(&self.pool, &auth.org_id.clone(), &auth, user_id, role).await
    }

    async fn remove_member(
        &self,
        auth: crate::auth::AuthContext,
        user_id: &str,
    ) -> Result<(), crate::members::MembersError> {
        crate::members::remove(&self.pool, &auth.org_id.clone(), &auth, user_id).await
    }

    async fn leave_workspace(
        &self,
        auth: crate::auth::AuthContext,
    ) -> Result<(), crate::members::MembersError> {
        crate::members::leave(&self.pool, &auth.org_id.clone(), &auth).await
    }

    async fn accept_invitation(
        &self,
        auth: crate::auth::AuthContext,
        token: &str,
    ) -> Result<crate::api::dto::people::AcceptedInvitation, crate::members::MembersError> {
        let vouched = crate::members::vouched().await?;
        let tenant = auth.org_id.clone();
        runtara_store_postgres::tenant_scope::scoped(
            tenant.clone(),
            crate::members::accept(&self.pool, &tenant, &auth, &vouched, token),
        )
        .await
    }

    async fn my_tenants(
        &self,
        auth: crate::auth::AuthContext,
    ) -> Result<Vec<crate::members::MyTenant>, String> {
        crate::members::tenants_of(&self.pool, &auth.user_id)
            .await
            .map_err(|error| error.to_string())
    }

    async fn conversation_token_by_hash(
        &self,
        token_hash: &str,
    ) -> Result<crate::api::services::conversation_tokens::TokenGrant, String> {
        runtara_store_postgres::tenant_scope::locating(
            crate::api::services::conversation_tokens::by_hash(&self.pool, token_hash),
        )
        .await
    }

    async fn issue_conversation_token(
        &self,
        auth: crate::auth::AuthContext,
        workflow_id: &str,
        key: &str,
        issue: crate::api::services::conversation_tokens::IssueToken,
    ) -> ConversationResult<crate::api::services::conversation_tokens::IssuedToken> {
        // A token holder makes none: it is held to its own conversation.
        if auth.conversation.is_some() {
            return Err(
                crate::api::services::conversations::ConversationError::Invalid(
                    "a conversation token makes no tokens".into(),
                ),
            );
        }
        self.conversations
            .open(&auth.org_id, workflow_id, key, OpenConversation::default())
            .await?;
        crate::api::services::conversation_tokens::issue(
            &self.pool,
            &auth.org_id,
            workflow_id,
            key,
            &auth.user_id,
            issue,
        )
        .await
    }

    async fn set_current_version(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<bool, String> {
        let repository =
            crate::api::repositories::workflows::WorkflowRepository::new(self.pool.clone());
        // The engine's record first: it is the one a run goes by. The server
        // database's is what the API shows.
        match repository
            .version_exists(tenant_id, workflow_id, version)
            .await
        {
            Ok(true) => {}
            Ok(false) => return Ok(false),
            Err(error) => return Err(error.to_string()),
        }
        if let Some(approvals) = approvals::installed() {
            let by = approvals::asker().unwrap_or_else(|| "unknown".to_owned());
            approvals
                .set_current(tenant_id, workflow_id, version, &by)
                .await?;
        }
        // Whoever chooses the version that runs asks for it to run.
        approvals::approve_as_asked(tenant_id, workflow_id, version).await?;
        match repository
            .set_current_version(tenant_id, workflow_id, version)
            .await
        {
            Ok(()) => Ok(true),
            Err(sqlx::Error::RowNotFound) => Ok(false),
            Err(error) => Err(error.to_string()),
        }
    }

    async fn invalidate_compilation(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<(), String> {
        crate::api::repositories::workflows::WorkflowRepository::new(self.pool.clone())
            .invalidate_compilation(tenant_id, workflow_id, version)
            .await
            .map_err(|error| error.to_string())?;
        // A caller who changed the definition, or asked for it to be built
        // again, approves it as it now stands: it is compiled when it next
        // runs, as it was before the engine kept a record.
        approvals::approve_as_asked(tenant_id, workflow_id, version).await
    }

    async fn tenant_connections(&self, tenant_id: &str) -> Result<Vec<ConnectionRef>, String> {
        let Some(connections) = &self.connections else {
            return Err("this engine holds no connections".to_owned());
        };
        Ok(connections
            .list_connections(tenant_id, None, None)
            .await
            .map_err(|error| error.to_string())?
            .into_iter()
            .map(|connection| ConnectionRef {
                id: connection.id,
                integration_id: connection.integration_id,
                title: connection.title,
            })
            .collect())
    }

    async fn space_connections(&self, tenant_id: &str) -> Result<Vec<SpaceConnectionInfo>, String> {
        let rows: Vec<(
            String,
            String,
            Option<String>,
            String,
            Option<String>,
            Value,
            Option<chrono::DateTime<chrono::Utc>>,
        )> = sqlx::query_as(
            "SELECT id, title, integration_id, status, space_id, \
                    COALESCE(tags, '[]'::jsonb), valid_until \
             FROM connection_data_entity \
             WHERE tenant_id = $1 \
             ORDER BY created_at DESC, id ASC",
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        Ok(rows
            .into_iter()
            .map(
                |(id, title, integration_id, status, space_id, tags_val, valid_until)| {
                    let tags = serde_json::from_value::<Vec<String>>(tags_val).unwrap_or_default();
                    SpaceConnectionInfo {
                        id,
                        title,
                        integration_id,
                        status,
                        space_id,
                        tags,
                        valid_until,
                    }
                },
            )
            .collect())
    }

    async fn space_tables(&self, tenant_id: &str) -> Result<Vec<SpaceTableInfo>, String> {
        use std::collections::HashMap;

        let placement_rows: Vec<(String, Option<String>, Value, chrono::DateTime<chrono::Utc>)> =
            sqlx::query_as(
                "SELECT schema_id, space_id, COALESCE(tags, '[]'::jsonb), updated_at \
                 FROM object_schema_placements \
                 WHERE tenant_id = $1",
            )
            .bind(tenant_id)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())?;

        let mut placements: HashMap<String, (Option<String>, Vec<String>)> = HashMap::new();
        for (schema_id, space_id, tags_val, _) in placement_rows {
            let tags = serde_json::from_value::<Vec<String>>(tags_val).unwrap_or_default();
            placements.insert(schema_id, (space_id, tags));
        }

        let legacy_rows: Vec<(
            String,
            String,
            String,
            Option<String>,
            Value,
            chrono::DateTime<chrono::Utc>,
        )> = sqlx::query_as(
            "SELECT id, name, table_name, space_id, COALESCE(tags, '[]'::jsonb), updated_at \
             FROM object_schema \
             WHERE tenant_id = $1 \
             ORDER BY name ASC, id ASC",
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        let mut tables_by_id: HashMap<String, SpaceTableInfo> = HashMap::new();
        for (id, name, table_name, legacy_space_id, tags_val, updated_at) in legacy_rows {
            let legacy_tags = serde_json::from_value::<Vec<String>>(tags_val).unwrap_or_default();
            let (placed_space_id, placed_tags) =
                placements.get(&id).cloned().unwrap_or((None, Vec::new()));
            tables_by_id.insert(
                id.clone(),
                SpaceTableInfo {
                    id,
                    name,
                    table_name,
                    space_id: placed_space_id.or(legacy_space_id),
                    tags: if placed_tags.is_empty() {
                        legacy_tags
                    } else {
                        placed_tags
                    },
                    updated_at,
                    rows: 0,
                    size_bytes: 0,
                    last_written_at: None,
                },
            );
        }

        if let (Some(manager), Some(connections)) = (&self.object_store_manager, &self.connections)
        {
            let schema_service = crate::api::services::object_model::SchemaService::new(
                manager.clone(),
                connections.clone(),
            );
            let stats_by_id = schema_service
                .list_table_stats(tenant_id, None)
                .await
                .unwrap_or_default();
            match schema_service
                .list_schemas(tenant_id, 0, i64::MAX, None)
                .await
            {
                Ok((schemas, _)) => {
                    for s in schemas {
                        let (placed_space_id, placed_tags) =
                            placements.get(&s.id).cloned().unwrap_or((None, Vec::new()));
                        let parsed_updated_at = chrono::DateTime::parse_from_rfc3339(&s.updated_at)
                            .map(|dt| dt.with_timezone(&chrono::Utc))
                            .unwrap_or_else(|_| chrono::Utc::now());
                        let stats = stats_by_id.get(&s.id);
                        let entry =
                            tables_by_id
                                .entry(s.id.clone())
                                .or_insert_with(|| SpaceTableInfo {
                                    id: s.id.clone(),
                                    name: s.name.clone(),
                                    table_name: s.table_name.clone(),
                                    space_id: None,
                                    tags: Vec::new(),
                                    updated_at: parsed_updated_at,
                                    rows: 0,
                                    size_bytes: 0,
                                    last_written_at: None,
                                });
                        entry.name = s.name;
                        entry.table_name = s.table_name;
                        entry.updated_at = parsed_updated_at;
                        if let Some(st) = stats {
                            entry.rows = st.rows;
                            entry.size_bytes = st.size_bytes;
                            entry.last_written_at = st.last_written_at;
                        }
                        if placed_space_id.is_some() {
                            entry.space_id = placed_space_id;
                        }
                        if !placed_tags.is_empty() {
                            entry.tags = placed_tags;
                        }
                    }
                }
                Err(crate::api::services::object_model::ServiceError::ValidationError(msg))
                    if msg.contains(
                        crate::api::repositories::object_model::NO_OBJECT_MODEL_DATABASE,
                    ) => {}
                Err(err) => {
                    tracing::warn!(tenant = %tenant_id, error = %err, "space_tables object store unavailable, falling back to legacy/empty");
                }
            }
        }

        let mut out: Vec<SpaceTableInfo> = tables_by_id.into_values().collect();
        out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        Ok(out)
    }

    async fn space_runtime_telemetry(
        &self,
        tenant_id: &str,
        window_start_utc: chrono::DateTime<chrono::Utc>,
        hour_buckets_utc: Vec<chrono::DateTime<chrono::Utc>>,
    ) -> Result<runtara_environment::operations::SpaceRuntimeTelemetry, String> {
        let Some(runtime) = &self.runtime else {
            return Ok(runtara_environment::operations::SpaceRuntimeTelemetry::default());
        };
        runtime
            .space_runtime_telemetry(tenant_id, window_start_utc, &hour_buckets_utc)
            .await
            .map_err(|e| e.to_string())
    }

    async fn assign_tables_space(
        &self,
        tenant_id: &str,
        expected_source_space_id: &str,
        top_space_id: &str,
        assignments: Vec<TableSpaceGroupAssignment>,
    ) -> Result<usize, TableAssignmentError> {
        if assignments.is_empty() {
            return Ok(0);
        }
        let known_tables = self
            .space_tables(tenant_id)
            .await
            .map_err(TableAssignmentError::Database)?;
        let table_space_map: std::collections::HashMap<&str, &str> = known_tables
            .iter()
            .map(|t| (t.id.as_str(), t.space_id.as_deref().unwrap_or(top_space_id)))
            .collect();

        let mut validated: Vec<(&str, &str)> = Vec::new();
        for group in &assignments {
            let mut group_valid = 0usize;
            for table_id in &group.table_ids {
                if let Some(&current_space) = table_space_map.get(table_id.as_str())
                    && current_space == expected_source_space_id
                {
                    validated.push((table_id.as_str(), group.target_space_id.as_str()));
                    group_valid += 1;
                }
            }
            if group_valid == 0 {
                return Err(TableAssignmentError::EmptyGroup(format!(
                    "{} has no tables.",
                    group.group_name
                )));
            }
        }

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| TableAssignmentError::Database(e.to_string()))?;
        for (table_id, target_space_id) in &validated {
            sqlx::query(
                "UPDATE object_schema SET space_id = $3 \
                 WHERE tenant_id = $1 AND id = $2",
            )
            .bind(tenant_id)
            .bind(*table_id)
            .bind(*target_space_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| TableAssignmentError::Database(e.to_string()))?;

            sqlx::query(
                "INSERT INTO object_schema_placements (tenant_id, schema_id, space_id, updated_at) \
                 VALUES ($1, $2, $3, NOW()) \
                 ON CONFLICT (tenant_id, schema_id) \
                 DO UPDATE SET space_id = EXCLUDED.space_id, updated_at = NOW()",
            )
            .bind(tenant_id)
            .bind(*table_id)
            .bind(*target_space_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| TableAssignmentError::Database(e.to_string()))?;
        }
        tx.commit()
            .await
            .map_err(|e| TableAssignmentError::Database(e.to_string()))?;
        if let Some(bus) = &self.live_bus {
            let mut prev_tags_by_id: std::collections::HashMap<&str, Vec<String>> =
                std::collections::HashMap::new();
            for t in &known_tables {
                prev_tags_by_id.insert(t.id.as_str(), t.tags.clone());
            }
            for (table_id, _) in &validated {
                let prev_tags = prev_tags_by_id
                    .get(table_id)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                crate::api::services::live_events::publish_table_changed(
                    &self.pool,
                    self,
                    bus,
                    tenant_id,
                    table_id,
                    Some(expected_source_space_id),
                    prev_tags,
                )
                .await;
            }
        }
        Ok(validated.len())
    }

    async fn vacate_space(
        &self,
        tenant_id: &str,
        space_id: &str,
        home_to: &str,
        tag_to: Option<&str>,
        dry_run: bool,
    ) -> Result<SpaceVacated, String> {
        use crate::api::repositories::spaces::{NAMES_SPACE as NAMES, VACATE_SPACE_SET};
        type Row = (String, Option<String>, Value);
        let placed = |rows: Vec<Row>| -> Vec<Placed> {
            rows.into_iter()
                .map(|(id, space_id, tags)| Placed {
                    id,
                    space_id,
                    tags: serde_json::from_value(tags).unwrap_or_default(),
                })
                .collect()
        };
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        let connections: Vec<Row> = sqlx::query_as(&format!(
            "SELECT id, space_id, COALESCE(tags, '[]'::jsonb) FROM connection_data_entity \
             WHERE tenant_id = $1 AND {NAMES} ORDER BY id FOR UPDATE"
        ))
        .bind(tenant_id)
        .bind(space_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        // A table may have a row in `object_schema` and a placement; the
        // placement is what it is shown by, so it wins.
        let tables: Vec<Row> = sqlx::query_as(&format!(
            "SELECT DISTINCT ON (id) id, space_id, tags FROM ( \
                SELECT schema_id AS id, space_id, COALESCE(tags, '[]'::jsonb) AS tags, 0 AS rank \
                  FROM object_schema_placements WHERE tenant_id = $1 AND {NAMES} \
                UNION ALL \
                SELECT id, space_id, COALESCE(tags, '[]'::jsonb), 1 \
                  FROM object_schema WHERE tenant_id = $1 AND {NAMES}) moved \
             ORDER BY id, rank"
        ))
        .bind(tenant_id)
        .bind(space_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        let triggers: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM invocation_trigger WHERE tenant_id = $1 AND {NAMES}"
        ))
        .bind(tenant_id)
        .bind(space_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        let vacated = SpaceVacated {
            connections: placed(connections),
            tables: placed(tables),
            triggers,
        };
        if dry_run {
            return Ok(vacated);
        }

        for table in [
            "connection_data_entity",
            "object_schema",
            "object_schema_placements",
            "invocation_trigger",
        ] {
            let sql =
                format!("UPDATE {table} SET {VACATE_SPACE_SET} WHERE tenant_id = $1 AND {NAMES}");
            sqlx::query(&sql)
                .bind(tenant_id)
                .bind(space_id)
                .bind(home_to)
                .bind(tag_to)
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
        }
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(vacated)
    }

    fn live_bus(&self) -> Option<Arc<crate::valkey::live_bus::LiveEventBus>> {
        self.live_bus.clone()
    }

    fn queues_compilations(&self) -> bool {
        self.compile_queue().is_some()
    }

    async fn enqueue_compilation(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        force_recompile: bool,
        compiled: Option<ProductEvent>,
    ) -> Result<bool, CompilationQueueError> {
        let queue = self.queued_compiles()?;
        approvals::approve_as_asked(tenant_id, workflow_id, version)
            .await
            .map_err(CompilationQueueError::ConnectionError)?;
        match compiled {
            Some(compiled) => {
                crate::workers::compilation_worker::enqueue_compilation_with_event(
                    &queue,
                    tenant_id,
                    workflow_id,
                    version,
                    force_recompile,
                    compiled,
                )
                .await
            }
            None => {
                crate::workers::compilation_worker::enqueue_compilation(
                    &queue,
                    tenant_id,
                    workflow_id,
                    version,
                    force_recompile,
                )
                .await
            }
        }
    }

    async fn wait_for_compilation(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
        timeout: std::time::Duration,
    ) -> Result<bool, CompilationQueueError> {
        crate::workers::compilation_worker::wait_for_compilation(
            &self.queued_compiles()?,
            tenant_id,
            workflow_id,
            version,
            timeout,
        )
        .await
    }

    async fn is_compilation_pending(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Result<bool, CompilationQueueError> {
        crate::workers::compilation_worker::is_compilation_pending(
            &self.queued_compiles()?,
            tenant_id,
            workflow_id,
            version,
        )
        .await
    }

    async fn mark_compilation_queued(&self, tenant_id: &str, workflow_id: &str, version: i32) {
        let Some(queue) = self.compile_queue() else {
            return;
        };
        if let Ok(manager) = crate::valkey::get_or_create_manager(&queue).await {
            crate::valkey::compilation_progress::mark_queued(
                &manager,
                tenant_id,
                workflow_id,
                version,
            )
            .await;
        }
    }

    async fn compilation_progress(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        version: i32,
    ) -> Option<CompilationProgress> {
        let manager = crate::valkey::get_or_create_manager(&self.compile_queue()?)
            .await
            .ok()?;
        crate::valkey::compilation_progress::read_progress(
            &manager,
            tenant_id,
            workflow_id,
            version,
        )
        .await
    }

    fn tests_agents(&self) -> bool {
        self.agent_testing.is_some()
    }

    async fn test_agent(
        &self,
        tenant_id: &str,
        agent_name: &str,
        capability_id: &str,
        input: Value,
        connection_id: Option<String>,
        engine: TestEngine,
    ) -> Result<TestResult, AgentTestError> {
        let Some(service) = &self.agent_testing else {
            return Err(AgentTestError::NotEnabled);
        };
        service
            .test_agent(
                tenant_id,
                agent_name,
                capability_id,
                input,
                connection_id,
                engine,
            )
            .await
    }

    async fn eval_lisp_repl(
        &self,
        tenant_id: &str,
        request: ReplEvalRequest,
    ) -> Result<ReplEvalResponse, ReplEvalError> {
        let base_catalog = self
            .agent_catalog
            .clone()
            .unwrap_or_else(|| Arc::new(runtara_dsl::agent_meta::AgentCatalog::new()));
        let catalog =
            crate::workflow_agents::catalog_with_workflow_agents(&base_catalog, tenant_id);
        let tenant_connections = self.tenant_connections(tenant_id).await.unwrap_or_default();
        crate::repl_placed::eval_lisp_repl(
            tenant_id,
            request,
            &self.pool,
            catalog,
            &tenant_connections,
        )
        .await
    }

    async fn evaluate_expression(
        &self,
        _tenant_id: &str,
        request: EvaluateExpressionRequest,
    ) -> Result<EvaluateExpressionResponse, ReplEvalError> {
        crate::expression_eval::evaluate(request).await
    }

    async fn dry_run(
        &self,
        tenant_id: &str,
        request: crate::api::dto::dry_run::DryRunRequest,
    ) -> Result<crate::api::dto::dry_run::DryRunResponse, ReplEvalError> {
        let base_catalog = self
            .agent_catalog
            .clone()
            .unwrap_or_else(|| Arc::new(runtara_dsl::agent_meta::AgentCatalog::new()));
        let catalog =
            crate::workflow_agents::catalog_with_workflow_agents(&base_catalog, tenant_id);
        let tenant_connections = self.tenant_connections(tenant_id).await.unwrap_or_default();
        crate::dry_run_placed::dry_run(tenant_id, request, &self.pool, catalog, &tenant_connections)
            .await
    }

    async fn serve(
        &self,
        part: Served,
        request: axum::extract::Request,
    ) -> axum::response::Response {
        use axum::response::IntoResponse;
        use tower::ServiceExt;
        let router = self
            .served
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&part)
            .cloned();
        // The engine's router routes the request as it arrived: by its whole
        // path, and with no trace of how the API routed it here, which its
        // own layers and handlers would otherwise take for their own.
        let mut request = request;
        if let Some(axum::extract::OriginalUri(uri)) = request
            .extensions_mut()
            .remove::<axum::extract::OriginalUri>()
        {
            *request.uri_mut() = uri;
        }
        request
            .extensions_mut()
            .remove::<axum::extract::MatchedPath>();
        request
            .extensions_mut()
            .remove::<axum::extract::NestedPath>();
        // The request is answered in the scope of the tenant it is for, as
        // every other call is. The scope is entered here, on the engine's
        // side, and not taken from whatever task handed it over.
        let tenant = tenant_of(part, &request, crate::config::is_served_tenant);
        let request_asker = request
            .extensions()
            .get::<crate::auth::AuthContext>()
            .map(|caller| caller.user_id.clone());
        let Some(router) = router else {
            return axum::http::StatusCode::NOT_FOUND.into_response();
        };
        let answered = async move {
            match router.oneshot(request).await {
                Ok(response) => response,
                Err(never) => match never {},
            }
        };
        // What a caller asks of a part the engine serves, it asks as itself.
        let asker = request_asker;
        let answered = async move {
            match asker {
                Some(asker) => approvals::asked_by(asker, answered).await,
                None => answered.await,
            }
        };
        match tenant {
            Some(tenant) => scoped(tenant, answered).await,
            None => answered.await,
        }
    }

    async fn finish_oauth_redirect(
        &self,
        path_and_query: String,
        cookie: Option<String>,
    ) -> Result<HandedBack, String> {
        use axum::http::header;
        if !is_an_oauth_redirect(&path_and_query) {
            return Err("not a redirect an OAuth flow is finished with".to_owned());
        }
        let cookie = a_browsers_cookie(cookie.as_deref());
        // Intake has no connection to finish a flow on: it asks the engine.
        if let Some(engine) = &self.runs_elsewhere {
            return engine
                .oauth_redirect_for_anyone(path_and_query, cookie)
                .await;
        }
        // Nothing of the sender's request but what it asked, a `GET` of this,
        // and the cookie that says which browser asks.
        let mut request = axum::http::Request::builder()
            .method(axum::http::Method::GET)
            .uri(&path_and_query)
            .body(axum::body::Body::empty())
            .map_err(|error| error.to_string())?;
        if let Some(cookie) = cookie.and_then(|cookie| cookie.parse().ok()) {
            request.headers_mut().insert(header::COOKIE, cookie);
        }
        let response = self.serve(Served::OAuthCallbacks, request).await;
        let (parts, body) = response.into_parts();
        let text = |name: header::HeaderName| {
            parts
                .headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        let body = axum::body::to_bytes(body, MAX_HANDED_BACK)
            .await
            .map_err(|_| "the answer to the redirect is too long".to_owned())?;
        Ok(HandedBack {
            status: parts.status.as_u16(),
            location: text(header::LOCATION),
            content_type: text(header::CONTENT_TYPE),
            set_cookies: parts
                .headers
                .get_all(header::SET_COOKIE)
                .iter()
                .filter_map(|value| value.to_str().ok().map(str::to_owned))
                .collect(),
            body: body.to_vec(),
        })
    }

    async fn record_pending_trigger_sample(
        &self,
        tenant_id: &str,
        trigger_id: &str,
        payload: Value,
    ) -> Result<bool, String> {
        if let Some(engine) = &self.runs_elsewhere {
            return engine
                .record_pending_trigger_sample(tenant_id, trigger_id, payload)
                .await;
        }
        let updated = crate::api::repositories::triggers::TriggerRepository::new(self.pool.clone())
            .record_sample(trigger_id, tenant_id, &payload, "real")
            .await
            .map_err(|e| e.to_string())?;
        if let Some(trigger) = updated {
            if let Some(bus) = &self.live_bus {
                let start = crate::api::handlers::triggers::pending_start_from_trigger(&trigger);
                crate::api::services::live_events::publish_start_received(bus, tenant_id, start)
                    .await;
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

/// The tenant a request for a part the engine serves is for: the one the API
/// authenticated its caller for, the one its path named to the API, or the
/// one an OAuth redirect names in its own path (`/api/oauth/{tenant}/…`,
/// whose segment stays in the path, so the API records none for it). A
/// request that names none (a webhook known only by an id) has its tenant
/// found by the part that serves it.
fn tenant_of(
    part: Served,
    request: &axum::extract::Request,
    is_served: impl Fn(&str) -> bool,
) -> Option<String> {
    request
        .extensions()
        .get::<crate::auth::AuthContext>()
        .map(|caller| caller.org_id.clone())
        .or_else(|| {
            request
                .extensions()
                .get::<crate::middleware::tenant_path::RequestedTenant>()
                .map(|named| named.0.clone())
        })
        .or_else(|| {
            (part == Served::OAuthCallbacks)
                .then(|| {
                    crate::middleware::tenant_path::oauth_tenant(request.uri().path(), is_served)
                })
                .flatten()
        })
}

/// The API's side of a part the engine serves, to be nested under the part's
/// path: every request under it goes to the engine, and the engine's answer
/// goes back. Authentication and the other request layers are put around this
/// router, as they were around the routes it stands for.
///
/// It is a fallback and not a route, so that it adds no path parameter of its
/// own to the request it hands over.
pub fn forwarded(engine: Arc<dyn Engine>, part: Served) -> axum::Router {
    axum::Router::new().fallback(move |request: axum::extract::Request| {
        let engine = engine.clone();
        async move { engine.serve(part, request).await }
    })
}

/// An engine with no runtime, for a test of code that holds one and asks it
/// nothing a runtime answers.
#[cfg(test)]
pub(crate) fn without_runtime() -> Arc<dyn Engine> {
    local_without_runtime()
}

#[cfg(test)]
fn local_without_runtime() -> Arc<LocalEngine> {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://unused/unused")
        .expect("a lazy pool connects to nothing");
    Arc::new(LocalEngine::without_runtime(pool))
}

#[cfg(test)]
mod boundary {
    //! Code that takes requests reaches the engine through [`super::Engine`]
    //! and nothing else. The server's state does not hand out the runtime
    //! client or the execution engine, so a handler cannot be given them; this
    //! keeps one from naming them some other way.

    use std::path::{Path, PathBuf};

    /// What only the engine's side may name: the engine's own types, and what
    /// reaches a connection's credentials or the engine's queues.
    const ENGINE_ONLY: &[&str] = &[
        "RuntimeClient",
        "ExecutionEngine",
        "EnvironmentClient",
        "ConnectionsFacade",
        "SealedCredentials",
        "WebhookManager",
        "webhook_verification::",
        "AgentTestingService",
        "AgentsService",
        "ComponentDispatcher",
        "compilation_worker::",
        "compilation_queue::",
        "compilation_progress::",
    ];

    /// Handlers of the parts of the API the engine serves ([`super::Served`]):
    /// they live beside the API's handlers and run on the engine's side.
    const SERVED_BY_THE_ENGINE: &[&str] = &[
        "api/handlers/events.rs",
        "api/handlers/workflows_sync.rs",
        "api/handlers/triggers.rs",
        "api/handlers/object_model.rs",
        "api/handlers/csv_import_export.rs",
    ];

    fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("a source directory") {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                sources(&path, found);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                found.push(path);
            }
        }
    }

    #[test]
    fn code_that_takes_requests_names_none_of_the_engines_own_types() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        for dir in ["api/handlers", "mcp"] {
            sources(&src.join(dir), &mut files);
        }
        assert!(files.len() > 20, "the handlers and MCP tools are read");
        let mut named = Vec::new();
        for file in files {
            let name = file.to_string_lossy().into_owned();
            if name.ends_with("_tests.rs")
                || name.ends_with("/tests.rs")
                || SERVED_BY_THE_ENGINE
                    .iter()
                    .any(|served| name.ends_with(served))
            {
                continue;
            }
            let text = std::fs::read_to_string(&file).expect("a source file");
            // A file's own tests may build an engine to test against.
            let code = text.split("#[cfg(test)]").next().unwrap_or_default();
            for (number, line) in code.lines().enumerate() {
                if line.trim_start().starts_with("//") {
                    continue;
                }
                for forbidden in ENGINE_ONLY {
                    if line.contains(forbidden) {
                        named.push(format!("{name}:{}: {forbidden}", number + 1));
                    }
                }
            }
        }
        assert!(
            named.is_empty(),
            "code that takes requests asks the engine through `Engine`, not:\n{}",
            named.join("\n")
        );
    }
}

#[cfg(test)]
mod serving {
    use super::*;
    use axum::body::Body;
    use axum::extract::{MatchedPath, Path};
    use axum::http::{Request, StatusCode};
    use axum::routing::get;
    use tower::ServiceExt;

    async fn text(response: axum::response::Response) -> (StatusCode, String) {
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    /// The API's router: everything under `/api/runtime` is the engine's.
    fn api(engine: Arc<dyn Engine>) -> axum::Router {
        axum::Router::new()
            .route("/api/runtime/own", get(|| async { "the API's own route" }))
            .nest("/api/runtime", forwarded(engine, Served::Connections))
    }

    #[tokio::test]
    async fn the_engine_routes_a_forwarded_request_as_it_arrived() {
        let engine = local_without_runtime();
        // What the engine's handler sees of the request: its own path
        // parameter and no other, and the route its own router matched, which
        // is what a layer that decides by route goes by.
        engine.serves(
            Served::Connections,
            axum::Router::new().nest(
                "/api/runtime",
                axum::Router::new().route(
                    "/things/{id}",
                    get(|Path(id): Path<String>, matched: MatchedPath| async move {
                        format!("{id} at {}", matched.as_str())
                    }),
                ),
            ),
        );
        let api = api(engine);

        let forwarded = api
            .clone()
            .oneshot(
                Request::get("/api/runtime/things/7")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            text(forwarded).await,
            (StatusCode::OK, "7 at /api/runtime/things/{id}".to_owned())
        );

        // What the engine does not have is not found there, by the engine.
        let unknown = api
            .clone()
            .oneshot(
                Request::get("/api/runtime/nothing")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unknown.status(), StatusCode::NOT_FOUND);

        // The API's own routes are still its own.
        let own = api
            .oneshot(
                Request::get("/api/runtime/own")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            text(own).await,
            (StatusCode::OK, "the API's own route".to_owned())
        );
    }

    /// The engine answers a forwarded request in the scope of the tenant the
    /// API authenticated its caller for, entered on the engine's side.
    #[tokio::test]
    async fn a_forwarded_request_is_answered_in_its_callers_tenant() {
        let engine = local_without_runtime();
        engine.serves(
            Served::Triggers,
            axum::Router::new().route(
                "/scope",
                get(|| async {
                    runtara_store_postgres::tenant_scope::current()
                        .unwrap_or_else(|| "no tenant".to_owned())
                }),
            ),
        );
        let engine: Arc<dyn Engine> = engine;
        let ask = |caller: Option<&str>| {
            let mut request = Request::get("/scope").body(Body::empty()).unwrap();
            if let Some(tenant) = caller {
                request
                    .extensions_mut()
                    .insert(crate::auth::AuthContext::new(
                        tenant.to_owned(),
                        "someone".to_owned(),
                        crate::auth::AuthMethod::Unauthenticated,
                    ));
            }
            let engine = engine.clone();
            async move { text(engine.serve(Served::Triggers, request).await).await.1 }
        };
        // Asked from a task in no scope at all, as a request from another
        // process would be.
        assert_eq!(ask(Some("acme")).await, "acme");
        assert_eq!(ask(None).await, "no tenant");
        // And not the scope of whoever handed it over.
        assert_eq!(scoped("other", ask(Some("acme"))).await, "acme");
    }

    /// An OAuth redirect names its tenant in its own path, which the API
    /// hands over as it is: the engine finds the tenant there, where it is
    /// one it serves, and answers in its scope. In one process the API's
    /// scope covered it; an engine in a process of its own had none, and
    /// row-level security refused the callback its rows.
    #[test]
    fn an_oauth_redirect_is_for_the_tenant_its_path_names() {
        let served = |tenant: &str| tenant == "acme";
        let to = |path: &str| Request::get(path).body(Body::empty()).unwrap();
        assert_eq!(
            super::tenant_of(
                Served::OAuthCallbacks,
                &to("/api/oauth/acme/callback?code=c"),
                served
            ),
            Some("acme".to_owned())
        );
        // Not a tenant this engine serves, and the redirect that names none.
        for path in ["/api/oauth/other/callback", "/api/oauth/callback"] {
            assert_eq!(
                super::tenant_of(Served::OAuthCallbacks, &to(path), served),
                None
            );
        }
        // Only an OAuth redirect's path is read this way.
        assert_eq!(
            super::tenant_of(Served::Events, &to("/api/oauth/acme/callback"), served),
            None
        );
    }

    #[tokio::test]
    async fn a_part_the_engine_does_not_serve_is_not_found() {
        let engine: Arc<dyn Engine> = local_without_runtime();
        let response = engine
            .serve(
                Served::Events,
                Request::post("/api/runtime/events/http/t-1/run")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}

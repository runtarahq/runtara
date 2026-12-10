use std::sync::Arc;

use axum::Router;
use dashmap::DashMap;
use rmcp::handler::server::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, Implementation, ListToolsResult, PaginatedRequestParams, ProtocolVersion,
    ServerCapabilities, ServerInfo,
};
use rmcp::transport::streamable_http_server::session::{SessionStore, local::LocalSessionManager};
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ServerHandler, tool, tool_handler, tool_router};
use sqlx::PgPool;

use super::tools;

/// MCP server state — holds references to runtara-server internals.
#[derive(Clone)]
#[allow(dead_code)]
pub struct SmoMcpServer {
    tool_router: ToolRouter<Self>,
    pub(crate) pool: PgPool,
    /// What tools ask of the engine beyond the API's own routes.
    pub(crate) engine: Arc<dyn crate::engine::Engine>,
    pub(crate) tenant_id: String,
    /// Internal router for in-process API calls (no network hop).
    /// MCP tools call this via Router::oneshot() with AuthContext pre-injected.
    pub(crate) internal_router: axum::Router,
    /// Serializes MCP graph read-modify-write mutations per tenant/workflow.
    pub(crate) workflow_mutation_locks: Arc<DashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// How MCP callers are authenticated, for what a tool call verifies
    /// itself (`list_workspaces`, a workspace named per call). `None` outside
    /// the HTTP transport.
    pub(crate) mcp_auth_state: Option<crate::auth::AuthState>,
    /// Where a tenant's console is told an AI tool connected. `None` outside
    /// the HTTP transport.
    pub(crate) live_bus: Option<Arc<crate::valkey::live_bus::LiveEventBus>>,
}

impl SmoMcpServer {
    /// Run a workspace tool in the workspace its call names, verified as a
    /// REST request naming that tenant is: the caller's credential, the
    /// tenant served and ready, the caller a member (a key: of its own tenant
    /// only), the tenant's quota and request slots, and its scope.
    async fn call_in_named_workspace(
        &self,
        mut request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
        presented: Option<crate::auth::presented::Presented>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        use super::per_call;

        let Some(workspace_id) = per_call::take_workspace_id(&mut request.arguments) else {
            return Ok(per_call::workspace_required());
        };
        let (Some(auth_state), Some(mut presented)) = (self.mcp_auth_state.as_ref(), presented)
        else {
            return Err(rmcp::ErrorData::invalid_request(
                "a tool call names no caller",
                None,
            ));
        };
        presented.requested_tenant = Some(workspace_id.clone());
        presented.as_a_member = true;
        let verified = match crate::middleware::auth::verify(auth_state, &presented).await {
            Ok(verified) => verified,
            Err(response) => return per_call::refused(&workspace_id, response.status()),
        };
        // The same gate a scoped key meets on a fixed connection.
        if verified.api_key_scope.is_narrowing()
            && !super::tool_permissions::scope_allows_tool(
                verified.api_key_scope,
                request.name.as_ref(),
            )
        {
            return Err(rmcp::ErrorData::invalid_request(
                format!(
                    "API key scope '{}' does not permit tool '{}'",
                    verified.api_key_scope.as_str(),
                    request.name
                ),
                None,
            ));
        }
        if let Err(retry_after_ms) =
            crate::tenant_quota::take(&workspace_id, crate::tenant_quota::Quota::Api).await
        {
            return Ok(per_call::refusal(
                "RATE_LIMITED",
                &format!(
                    "The workspace's request limit is reached; retry in {} s.",
                    retry_after_ms.div_ceil(1000).max(1)
                ),
            ));
        }
        let Ok(_slot) = crate::tenant_concurrency::enter(&workspace_id) else {
            return Ok(per_call::refusal(
                "TOO_MANY_REQUESTS",
                "The workspace has too many requests in flight; retry shortly.",
            ));
        };

        let asker = verified.user_id.clone();
        let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        let call = crate::auth::presented::presenting(presented, self.tool_router.call(tcc));
        let answered = runtara_store_postgres::tenant_scope::scoped(workspace_id.clone(), async {
            let answered = crate::engine::approvals::asked_by(
                asker,
                tools::internal_api::with_caller_auth(verified, call),
            )
            .await;
            if answered
                .as_ref()
                .is_ok_and(|result| result.is_error != Some(true))
                && let Some(live_bus) = &self.live_bus
            {
                crate::server::notify_ai_tool_connected(self.pool.clone(), live_bus, &workspace_id)
                    .await;
            }
            answered
        })
        .await;
        answered.map(|result| per_call::noting_workspace(result, &workspace_id))
    }

    /// The tenant a tool acts for: the calling request's, falling back to the
    /// tenant the server was built for when no caller is bound (non-HTTP
    /// transports, tests).
    pub(crate) fn tenant(&self) -> String {
        tools::internal_api::caller_tenant().unwrap_or_else(|| self.tenant_id.clone())
    }
}

#[tool_router]
impl SmoMcpServer {
    pub fn new(
        pool: PgPool,
        engine: Arc<dyn crate::engine::Engine>,
        tenant_id: String,
        internal_router: axum::Router,
    ) -> Self {
        Self {
            tool_router: Self::tool_router(),
            pool,
            engine,
            tenant_id,
            internal_router,
            workflow_mutation_locks: Arc::new(DashMap::new()),
            mcp_auth_state: None,
            live_bus: None,
        }
    }

    /// Tell a tenant's console when an AI tool first connects to it.
    pub fn with_live_bus(mut self, live_bus: Arc<crate::valkey::live_bus::LiveEventBus>) -> Self {
        self.live_bus = Some(live_bus);
        self
    }

    /// Verify MCP callers as `auth_state` does.
    pub fn with_mcp_auth_state(mut self, auth_state: crate::auth::AuthState) -> Self {
        self.mcp_auth_state = Some(auth_state);
        self
    }

    // ===== Workflow Lifecycle Tools =====

    #[tool(description = "List all workflows with pagination. Optional folder path filter.")]
    async fn list_workflows(
        &self,
        params: Parameters<tools::workflows::ListWorkflowsParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::workflows::list_workflows(self, params.0).await
    }

    #[tool(
        description = "Get a workflow's metadata, versions, current and latest version, compile state, and its source's version and checksum. The source itself is read_source."
    )]
    async fn get_workflow(
        &self,
        params: Parameters<tools::workflows::GetWorkflowParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::workflows::get_workflow(self, params.0).await
    }

    #[tool(
        description = "The workflow language reference: file shape, durable `wf/` primitives, `time/` and `math/`, the pure core, the agent `require` convention, an example workflow, runtime variables, and the control agent. Read it once before writing source."
    )]
    async fn get_workflow_authoring_schema(
        &self,
        params: Parameters<tools::workflows::GetWorkflowAuthoringSchemaParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::workflows::get_workflow_authoring_schema(self, params.0).await
    }

    #[tool(
        description = "Create a workflow with a name and description. With `source`, its Lisp source is saved as version 1 through the same validation as write_source."
    )]
    async fn create_workflow(
        &self,
        params: Parameters<tools::workflows::CreateWorkflowParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::workflows::create_workflow(self, params.0).await
    }

    #[tool(
        description = "Compile a workflow version to a native binary. Required after updates before execution. May take 20-60s for large workflows."
    )]
    async fn compile_workflow(
        &self,
        params: Parameters<tools::workflows::CompileWorkflowParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::workflows::compile_workflow(self, params.0).await
    }

    #[tool(
        description = "Execute a workflow asynchronously. Returns an instance_id for tracking. Use get_execution to check results."
    )]
    async fn execute_workflow(
        &self,
        params: Parameters<tools::workflows::ExecuteWorkflowParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::workflows::execute_workflow(self, params.0).await
    }

    #[tool(
        description = "Execute a workflow synchronously with low latency. Returns results directly. No database records."
    )]
    async fn execute_workflow_sync(
        &self,
        params: Parameters<tools::workflows::ExecuteWorkflowSyncParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::workflows::execute_workflow_sync(self, params.0).await
    }

    #[tool(
        description = "Read a workflow's Lisp source with line numbers (`{n:>6}\\t{line}`), plus the version and checksum every write takes as `base`. Defaults to the latest version; `offset`/`limit` page long sources."
    )]
    async fn read_source(
        &self,
        params: Parameters<tools::source::ReadSourceParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::source::read_source(self, params.0).await
    }

    #[tool(
        description = "Edit a workflow's source by exact text replacement: `edits` [{old, new, replace_all?}] apply in order, all or nothing; each `old` must occur exactly once (copy it from read_source without the line-number prefix). The result must validate (parse, references, agents and capability arguments, connections) or nothing is saved; diagnostics carry line, column, hint and an excerpt. `check_only` validates without saving. Saving makes a new version when the latest is the deployed one, else updates the latest draft in place. A stale `base` returns `conflict` with the current source."
    )]
    async fn edit_source(
        &self,
        params: Parameters<tools::source::EditSourceParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::source::edit_source(self, params.0).await
    }

    #[tool(
        description = "Replace a workflow's whole source. Same validation, versioning and `base` rules as edit_source; `base` may be omitted only for a workflow with no version yet."
    )]
    async fn write_source(
        &self,
        params: Parameters<tools::source::WriteSourceParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::source::write_source(self, params.0).await
    }

    #[tool(
        description = "Search the text of the tenant's workflow sources (latest or current versions): which workflows require an agent, call a capability, embed a child, use a connection. Literal by default; `regex` for a regular expression."
    )]
    async fn search_source(
        &self,
        params: Parameters<tools::source::SearchSourceParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::source::search_source(self, params.0).await
    }

    #[tool(
        description = "List every effect a dry run of a workflow must answer — agent and AI-agent calls (with capability, side-effect flag, input and output schemas, argument expressions), signals and actions, delays, embedded children, state and journal reads (`wf/now`, `wf/rand`) — in source order, keyed by the step id the run reports (`<child-id>/<id>` inside a child), with the loops each runs in. Returns `mocks`: an example answer per key, to edit and pass to dry_run. Static: nothing runs."
    )]
    async fn dry_run_prepare(
        &self,
        params: Parameters<tools::dry_run::DryRunPrepareParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::dry_run::dry_run_prepare(self, params.0).await
    }

    #[tool(
        description = "Run a workflow without its effects: compiled exactly as deploy would, every agent and AI-agent call answered by `mocks` (keys from dry_run_prepare), `wf/now` fixed to `clock` and random draws seeded by `seed` (reproducible), delays immediate, signals and wf/wait-for-instances answered by their mock. Nothing durable is written and no connection is opened unless `unmocked: real`. Returns the output or error (with line), and a trace of every effect with its evaluated input, input-schema check, answer and output-schema check."
    )]
    async fn dry_run(
        &self,
        params: Parameters<tools::dry_run::DryRunParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::dry_run::dry_run(self, params.0).await
    }

    #[tool(description = "Unified diff between two versions of a workflow's source.")]
    async fn diff_versions(
        &self,
        params: Parameters<tools::source::DiffVersionsParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::source::diff_versions(self, params.0).await
    }

    #[tool(
        description = "Evaluate a Runtara Lisp (DSL 4.0) expression, `(def name expr)`, `(defn- helper [...] ...)`, or inline `(ns ...)` workflow inside the tenant's isolated WASM sandbox (identical compilation, connection checks, seal proxy, and runtime isolation as production workflows; zero durable run or approval persisted)."
    )]
    async fn eval_repl(
        &self,
        params: Parameters<tools::repl::EvalReplParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::repl::eval_repl(self, params.0).await
    }

    #[tool(
        description = "Evaluate one pure Runtara Lisp expression on the server: compiled with no effects and run in a sandbox with limits on its time and memory. Give `data`, `variables`, `run` and `bindings` (locals) to read, or `form` to evaluate a schema field's `:visible-when` / `:required-when` against a form's values. Cheaper than eval_repl, which compiles a whole workflow."
    )]
    async fn evaluate_expression(
        &self,
        params: Parameters<tools::repl::EvaluateExpressionParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::repl::evaluate_expression(self, params.0).await
    }

    #[tool(
        description = "Save an old version's source as the latest (a new version, or over the latest draft), through the same validation and `base` check as write_source. Edits start from the latest version, failed drafts included: restore the last good version before editing again. The draft stays in the history."
    )]
    async fn restore_version(
        &self,
        params: Parameters<tools::workflows::RestoreVersionParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::workflows::restore_version(self, params.0).await
    }

    #[tool(description = "Set the active (current) version for a workflow. Use for rollback.")]
    async fn set_current_version(
        &self,
        params: Parameters<tools::workflows::SetCurrentVersionParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::workflows::set_current_version(self, params.0).await
    }

    #[tool(
        description = "Publish a workflow AS an agent: compiles the current version with the agent-capability ABI and stages it in the tenant catalog. Other workflows then call it as an agent: `(:require [<slug> :as x])` and `(x/run {...})` — its `:inputs` (connection-typed ones included) become the capability's inputs."
    )]
    async fn publish_workflow_agent(
        &self,
        params: Parameters<tools::workflows::PublishWorkflowAgentParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::workflows::publish_workflow_agent(self, params.0).await
    }

    #[tool(
        description = "Unpublish a workflow-agent: take the workflow's published agent out of the tenant catalog, so no workflow can be compiled with it any more. The workflow and its slug stay; workflows that already composed it keep their copy."
    )]
    async fn unpublish_workflow_agent(
        &self,
        params: Parameters<tools::workflows::PublishWorkflowAgentParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::workflows::unpublish_workflow_agent(self, params.0).await
    }

    #[tool(
        description = "Set a workflow's slug — the stable capability id a workflow-as-agent exports (runtara:agent-<slug>). Lowercase kebab, max 64 chars, per-tenant unique; 409 if taken or reserved by a native agent id."
    )]
    async fn set_workflow_slug(
        &self,
        params: Parameters<tools::workflows::SetWorkflowSlugParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::workflows::set_workflow_slug(self, params.0).await
    }

    #[tool(
        description = "Compile and deploy the latest (or specified) version of a workflow: validates its source through the save gate, compiles it (embedded children are compiled into the parent artifact) and sets it as current. Use after editing the source."
    )]
    async fn deploy_latest(
        &self,
        params: Parameters<tools::workflows::DeployLatestParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::workflows::deploy_latest(self, params.0).await
    }

    #[tool(
        description = "Pre-check a version's source for deploy: its diagnostics (with line, column and excerpt), warnings and embedded child workflows, without compiling."
    )]
    async fn preflight_compile(
        &self,
        params: Parameters<tools::workflows::PreflightCompileParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::workflows::preflight_compile(self, params.0).await
    }

    #[tool(
        description = "Move a workflow into a folder. The path must start and end with '/' (e.g. '/Sales/'); use '/' for the root folder. Use list_workflow_folders to discover existing folders."
    )]
    async fn move_workflow(
        &self,
        params: Parameters<tools::workflows::MoveWorkflowParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::workflows::move_workflow(self, params.0).await
    }

    #[tool(
        description = "Soft-delete a workflow and all its versions. Members may delete only workflows they created; deleted workflows are recoverable by an Owner/Admin."
    )]
    async fn delete_workflow(
        &self,
        params: Parameters<tools::workflows::DeleteWorkflowParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::workflows::delete_workflow(self, params.0).await
    }

    #[tool(
        description = "List all distinct workflow folder paths in the tenant. Use before move_workflow to discover valid folders."
    )]
    async fn list_workflow_folders(
        &self,
        params: Parameters<tools::workflows::ListWorkflowFoldersParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::workflows::list_workflow_folders(self, params.0).await
    }

    // ===== Execution Monitoring Tools =====

    #[tool(
        description = "List execution instances with workflow/status filters, case-insensitive literal substring search, and an exact case-sensitive run_label filter. Search and filters apply before pagination and total counting; duplicate labels are allowed. Results include optional immutable runLabel metadata supplied at start. Display runLabel when present, otherwise workflowName; use the execution ID to identify a unique run."
    )]
    async fn list_executions(
        &self,
        params: Parameters<tools::executions::ListExecutionsParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::executions::list_executions(self, params.0).await
    }

    #[tool(
        description = "Query one workflow's runs as records, without SQL: a workflow is a store, each run label a record, its state the record's data. Filter, group, aggregate and order by run columns (runId, label, status, version, createdAt, startedAt, finishedAt, updatedAt) and by paths into state: state.field, state.a.b, state.items.0.sku; in conditions state.items[*].sku means any element. Set latest_per_label for the current state of each label (one row per label: its latest run); leave it off for every run (history, e.g. the last completed run of a label: condition on label and status, order_by createdAt desc, limit 1). Comparisons compare values of the given JSON type; date-times are ISO strings. Run status is one of pending, running, suspended, completed, failed, cancelled. Use unnest to make an array's elements rows (item, item.<field>), e.g. to group order lines by SKU. With count, the total is returned. Call describe_run_state first for the workflows and their state fields. Returns columns, rows (arrays), total, hasMore."
    )]
    async fn query_runs(
        &self,
        params: Parameters<tools::run_query::QueryRunsParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::run_query::query_runs(self, params.0).await
    }

    #[tool(
        description = "List this tenant's workflows (id, slug, name, description) with the state schema their runs keep: each state field's type, label and description, nested properties and array items included. What to write query_runs from."
    )]
    async fn describe_run_state(
        &self,
        params: Parameters<tools::run_query::DescribeRunStateParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::run_query::describe_run_state(self, params.0).await
    }

    #[tool(
        description = "Remove records of one workflow: each named run label's record is gone from query_runs, get-latest-run and the label's history at once, and the next run started with the label begins a new record with no state carried. Runs of the label already started, running or waiting for it, are not stopped: they run to their end apart from the new record, and a new run with labelConcurrency queue waits for them as for any run of the label. A labelConcurrency once label can be used again. With purge, the runs that made the records are deleted as each ends instead of being kept until retention. Returns, per label, its new generation and how many of its runs are still draining."
    )]
    async fn remove_records(
        &self,
        params: Parameters<tools::run_query::RemoveRecordsParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::run_query::remove_records(self, params.0).await
    }

    #[tool(
        description = "Get execution result including status, outputs, timing, errors, and optional runLabel metadata. Supply run_label when starting an execution. Display runLabel when present, otherwise workflowName. Labels are preserved exactly; invalid or oversized start labels are rejected. Labels are not unique; identify executions by instance_id."
    )]
    async fn get_execution(
        &self,
        params: Parameters<tools::executions::GetExecutionParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::executions::get_execution(self, params.0).await
    }

    #[tool(
        description = "Get step-level events for a workflow execution. Shows inputs, outputs, and timings per step. Requires track-events mode enabled."
    )]
    async fn get_step_events(
        &self,
        params: Parameters<tools::executions::GetStepEventsParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::executions::get_step_events(self, params.0).await
    }

    #[tool(
        description = "Get paired step summary records for a workflow execution. Compact by default (omits inputs/outputs). Pass compact=false for full data."
    )]
    async fn get_step_summaries(
        &self,
        params: Parameters<tools::executions::GetStepSummariesParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::executions::get_step_summaries(self, params.0).await
    }

    #[tool(
        description = "Stop a running execution instance. data.outcome is applied (a waiting or queued run ended at once), requested (a running run stops at its next checkpoint, forced after 5 s) or already_terminal."
    )]
    async fn stop_execution(
        &self,
        params: Parameters<tools::executions::StopExecutionParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::executions::stop_execution(self, params.0).await
    }

    #[tool(
        description = "Pause an execution instance. data.outcome is applied (a waiting run, parked on a timer, a signal, its control children or a restart, pauses immediately and no timer, signal or child resumes it until resume_execution), requested (a running run pauses at its next checkpoint), unchanged (already paused) or already_terminal. A paused run reports suspensionReason paused."
    )]
    async fn pause_execution(
        &self,
        params: Parameters<tools::executions::PauseExecutionParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::executions::pause_execution(self, params.0).await
    }

    #[tool(
        description = "Resume a paused execution instance (suspensionReason paused). data.outcome is applied (relaunched) or unchanged (already running). A run suspended for another reason (waiting_signal, waiting_instances, sleeping, shutdown) wakes on its own; resuming it only relaunches it early and it parks again. Failed, cancelled and completed runs are not resumable (400 Instance not resumable); replay them instead."
    )]
    async fn resume_execution(
        &self,
        params: Parameters<tools::executions::ResumeExecutionParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::executions::resume_execution(self, params.0).await
    }

    #[tool(
        description = "Execute a workflow and wait for completion. Records execution in database (unlike execute_workflow_sync). Polls until done or timeout; with return_when_waiting, also returns when the run is suspended waiting for an answer."
    )]
    async fn execute_workflow_wait(
        &self,
        params: Parameters<tools::executions::ExecuteWorkflowWaitParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::executions::execute_workflow_wait(self, params.0).await
    }

    // ===== Debugging Tools =====

    #[tool(
        description = "Inspect a step's execution: shows status, resolved inputs with source values, outputs, and errors. One call replaces manual get_step_summaries + reference tracing."
    )]
    async fn inspect_step(
        &self,
        params: Parameters<tools::executions::InspectStepParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::executions::inspect_step(self, params.0).await
    }

    #[tool(
        description = "Diagnose why an execution failed. Returns the failing step, its resolved inputs, error details, and execution summary in one call."
    )]
    async fn why_execution_failed(
        &self,
        params: Parameters<tools::executions::WhyExecutionFailedParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::executions::why_execution_failed(self, params.0).await
    }

    // ===== Step & Agent Metadata Tools =====

    #[tool(
        description = "List agents (utils, transform, shopify, http, openai, etc.) as summaries: id, name, description, supportsConnections, integrationIds, capabilityCount. Paged: pass the answer's nextCursor as cursor for more (null on the last page). Pass q to filter by name, description or capability. Use search_capabilities to find a capability, get_agent for an agent's capabilities, get_capability for one capability's schema."
    )]
    async fn list_agents(
        &self,
        params: Parameters<tools::agents::ListAgentsParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::agents::list_agents(self, params.0).await
    }

    #[tool(
        description = "Search capabilities across every agent, grouped by agent: each group is an agent's summary, its best per_agent matching capabilities (id, name, displayName, description, tags, hasSideEffects; no schemas) and a nextCursor for more of that agent's (call again with agent_id and that cursor). Best matches first: exact id or name, then prefix, then word prefix, then substring, then description. Use get_capability for a capability's input and output schema."
    )]
    async fn search_capabilities(
        &self,
        params: Parameters<tools::agents::SearchCapabilitiesParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::agents::search_capabilities(self, params.0).await
    }

    #[tool(
        description = "Get agent details with capability summaries. Capabilities show `id` (hyphenated, e.g., 'http-request') — call it as `(alias/<id> {...})` after `(:require [<agent-id> :as alias])`. Use get_capability for full input/output schemas."
    )]
    async fn get_agent(
        &self,
        params: Parameters<tools::agents::GetAgentParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::agents::get_agent(self, params.0).await
    }

    #[tool(
        description = "Get a specific capability's full input fields, output fields, and examples. A nested object in the output names its type in `typeRef`; when it has no `fields` of its own, they are those of `output.definitions[typeRef]`."
    )]
    async fn get_capability(
        &self,
        params: Parameters<tools::agents::GetCapabilityParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::agents::get_capability(self, params.0).await
    }

    #[tool(
        description = "Test an agent capability with sample inputs. A capability tagged runtime:requires-run (control start, send-signal, cancel, pause and resume) only runs as a step of a workflow run and answers CONTROL_REQUIRES_INSTANCE without running; add it with add_agent_step and execute the workflow instead."
    )]
    async fn test_capability(
        &self,
        params: Parameters<tools::agents::TestCapabilityParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::agents::test_capability(self, params.0).await
    }

    // ===== Object Model Tools =====

    #[tool(
        description = "List all object model schemas. Pass connectionId to target a \
                       specific Object Model connection's database; omit for the default."
    )]
    async fn list_object_schemas(
        &self,
        params: Parameters<tools::object_model::ListObjectSchemasParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::object_model::list_object_schemas(self, params.0).await
    }

    #[tool(description = "Get an object model schema by name, including columns and indexes.")]
    async fn get_object_schema(
        &self,
        params: Parameters<tools::object_model::GetObjectSchemaParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::object_model::get_object_schema(self, params.0).await
    }

    #[tool(description = "Create a new object model schema with columns and indexes.")]
    async fn create_object_schema(
        &self,
        params: Parameters<tools::object_model::CreateObjectSchemaParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::object_model::create_object_schema(self, params.0).await
    }

    #[tool(
        description = "Update an existing object model schema by name. Supports rename, \
                       description change, and column/index changes. NOTE: `columns` and \
                       `indexes` are full replacements — the server diffs them against \
                       the current schema to emit ALTER TABLE statements. To add columns \
                       without dropping existing ones, fetch the current schema via \
                       get_object_schema first and pass the merged list."
    )]
    async fn update_object_schema(
        &self,
        params: Parameters<tools::object_model::UpdateObjectSchemaParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::object_model::update_object_schema(self, params.0).await
    }

    #[tool(
        description = "Delete an object model schema by name. Soft- vs hard-delete is \
                       governed by server configuration; the underlying table is dropped \
                       only in hard-delete mode."
    )]
    async fn delete_object_schema(
        &self,
        params: Parameters<tools::object_model::DeleteObjectSchemaParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::object_model::delete_object_schema(self, params.0).await
    }

    #[tool(description = "List all instances for an object model schema by name.")]
    async fn list_object_instances(
        &self,
        params: Parameters<tools::object_model::ListObjectInstancesParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::object_model::list_object_instances(self, params.0).await
    }

    #[tool(description = "Filter object model instances with conditions.")]
    async fn query_object_instances(
        &self,
        params: Parameters<tools::object_model::QueryObjectInstancesParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::object_model::query_object_instances(self, params.0).await
    }

    #[tool(
        description = "Aggregate object model instances with GROUP BY. Supports \
                       COUNT, SUM, AVG, MIN, MAX, FIRST_VALUE, LAST_VALUE, \
                       STDDEV_SAMP, VAR_SAMP, PERCENTILE_CONT, PERCENTILE_DISC, \
                       EXPR. Returns columnar {columns, rows, groupCount}. Prefer \
                       this over query_object_instances + client-side folding for \
                       any GROUP BY workload (e.g. first/last snapshot per SKU, \
                       median/p95 latency per endpoint, sample stddev per cohort)."
    )]
    async fn query_aggregate(
        &self,
        params: Parameters<tools::object_model::QueryAggregateParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::object_model::query_aggregate(self, params.0).await
    }

    #[tool(
        description = "Run a typed SQL SELECT against the tenant's object-model database through SQLx prepared statements. Use Postgres positional placeholders ($1, $2, ...); params are typed and bound in array order. Provide resultSchema (required: an array of {name, type} column defs, type one of string|integer|decimal|boolean|timestamp|json|enum|tsvector|vector) so rows are decoded and validated into JSON — for untyped/generic rows, use query_sql_raw instead. Include LIMIT/OFFSET in the SQL for large reads."
    )]
    async fn query_sql(
        &self,
        params: Parameters<tools::object_model::QuerySqlParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::object_model::query_sql(self, params.0).await
    }

    #[tool(
        description = "Run a typed SQL SELECT that must return exactly one row. Same parameters as query_sql: SQLx prepared statement with positional $1/$2 bindings plus the required resultSchema (array of {name, type} column defs). Returns an error if the query returns zero or multiple rows."
    )]
    async fn query_sql_one(
        &self,
        params: Parameters<tools::object_model::QuerySqlParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::object_model::query_sql_one(self, params.0).await
    }

    #[tool(
        description = "Run a raw SQL SELECT against the tenant's object-model database through SQLx prepared statements. Use Postgres positional placeholders ($1, $2, ...); params are typed and bound in array order. Returns generic JSON rows without a resultSchema. Include LIMIT/OFFSET in the SQL for large reads."
    )]
    async fn query_sql_raw(
        &self,
        params: Parameters<tools::object_model::QuerySqlRawParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::object_model::query_sql_raw(self, params.0).await
    }

    #[tool(
        description = "Execute one SQL command against the tenant's object-model database through a SQLx prepared statement. Use Postgres positional placeholders ($1, $2, ...); params are typed and bound in array order. Returns rowsAffected."
    )]
    async fn execute_sql(
        &self,
        params: Parameters<tools::object_model::ExecuteSqlParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::object_model::execute_sql(self, params.0).await
    }

    #[tool(description = "Create a new object model instance.")]
    async fn create_object_instance(
        &self,
        params: Parameters<tools::object_model::CreateObjectInstanceParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::object_model::create_object_instance(self, params.0).await
    }

    #[tool(description = "Update an existing object model instance.")]
    async fn update_object_instance(
        &self,
        params: Parameters<tools::object_model::UpdateObjectInstanceParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::object_model::update_object_instance(self, params.0).await
    }

    #[tool(
        description = "Create many instances in one request. Object form: pass `instances` \
                       (array of property objects). Columnar form: pass `columns` + `rows` \
                       (and optionally `constants`/`nullifyEmptyStrings`) for large uniform \
                       payloads. `onConflict`: error|skip|upsert (default error); for skip/\
                       upsert provide `conflictColumns`. `onError`: stop|skip (default stop). \
                       Returns {success, createdCount, skippedCount, errors[], message}."
    )]
    async fn bulk_create_instances(
        &self,
        params: Parameters<tools::object_model::BulkCreateInstancesParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::object_model::bulk_create_instances(self, params.0).await
    }

    #[tool(
        description = "Update many instances in one request. mode=byCondition: pass \
                       `condition` (same DSL as query_object_instances) and `properties` \
                       (flat column→value map applied to every match). Idempotent. \
                       mode=byIds: pass `updates` (array of {id, properties}) for per-row \
                       changes. Use this for column backfills (e.g. populate a new \
                       category_leaf_id on millions of rows after schema evolution) — \
                       single-row update_object_instance does not scale. Returns \
                       {success, updatedCount, message}."
    )]
    async fn bulk_update_instances(
        &self,
        params: Parameters<tools::object_model::BulkUpdateInstancesParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::object_model::bulk_update_instances(self, params.0).await
    }

    #[tool(
        description = "Delete many instances in one request by id list. Soft- vs \
                       hard-delete is governed by server configuration. Returns \
                       {success, deletedCount, message}."
    )]
    async fn bulk_delete_instances(
        &self,
        params: Parameters<tools::object_model::BulkDeleteInstancesParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::object_model::bulk_delete_instances(self, params.0).await
    }

    // ===== Graph Mutation Tools =====
    // Each mutation: fetches latest graph → mutates → saves in-place via PUT .../versions/{v}/graph.
    // First mutation on a workflow creates a new version; subsequent mutations update that same version.

    // ===== Conversations with a workflow =====

    #[tool(
        description = "Talk to a workflow: send a message into a conversation and wait for its turn. Returns what became of the message (state) and the turn's events: the workflow's replies (each with `text`, and `data` when it sends structured data), and what ended the turn: `waiting_for_input` (the run asks something; answer with another conversation_send, naming its requestId as in_reply_to, with a payload that conforms to its responseSchema), `run_ended`, or `message_failed`. `settled: false` means the time ran out first: read on with conversation_read from `lastSeq`. The key is yours: the same key continues the same conversation, a new key starts a new one."
    )]
    async fn conversation_send(
        &self,
        params: Parameters<tools::conversations::ConversationSendParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::conversations::conversation_send(self, params.0).await
    }

    #[tool(
        description = "Read a conversation with a workflow: its state (the run that carries it, what it waits for, how many messages wait their turn) and its events after a seq. With wait_seconds it waits for the next event. With newest_first it reads the last things said."
    )]
    async fn conversation_read(
        &self,
        params: Parameters<tools::conversations::ConversationReadParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::conversations::conversation_read(self, params.0).await
    }

    #[tool(
        description = "List a workflow's conversations, most recently active first, each with its key, title, whether a run carries it, and the last thing said."
    )]
    async fn conversation_list(
        &self,
        params: Parameters<tools::conversations::ConversationListParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::conversations::conversation_list(self, params.0).await
    }

    #[tool(
        description = "Stop the run that carries a conversation. It ends as stopped; the messages waiting their turn keep it unless clear_queue."
    )]
    async fn conversation_stop(
        &self,
        params: Parameters<tools::conversations::ConversationStopParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::conversations::conversation_stop(self, params.0).await
    }

    // ===== Signal / Human-in-the-Loop Tools =====

    #[tool(
        description = "List pending signals (WaitForSignal / human-in-the-loop requests) for an eligible running or suspended execution. Returns opaque request IDs, messages, and response schemas for each pending input."
    )]
    async fn list_pending_signals(
        &self,
        params: Parameters<tools::signals::ListPendingSignalsParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::signals::list_pending_signals(self, params.0).await
    }

    #[tool(
        description = "Get the response schema for a specific pending request by request_id. Shows what fields and types are expected in the response payload."
    )]
    async fn get_signal_schema(
        &self,
        params: Parameters<tools::signals::GetSignalSchemaParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::signals::get_signal_schema(self, params.0).await
    }

    #[tool(
        description = "Accept a response using request_id and a caller-generated operation_id. Reuse both IDs and the same payload on uncertain retries. Returns an acceptance receipt; explicit pauses are not resumed. The payload must match the pending input schema."
    )]
    async fn submit_signal_response(
        &self,
        params: Parameters<tools::signals::SubmitSignalResponseParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::signals::submit_signal_response(self, params.0).await
    }

    #[tool(
        description = "Submit a response to an open workflow action, identified by workflow_id and instance_id. Supply the opaque request ID as action_id and reuse operation_id on uncertain retries. Report buttons are submitted by the report viewer, not this tool."
    )]
    async fn submit_action_response(
        &self,
        params: Parameters<tools::signals::SubmitActionResponseParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::signals::submit_action_response(self, params.0).await
    }

    // ===== Reference Tools =====

    #[tool(
        description = "List configured connections for the tenant. Credentials are never exposed. Filter with `integration_id` to find connections compatible with a given agent — valid values come from each agent's `integrationIds` field (see list_agents). Use the returned `id` (UUID) as a step's `connectionId`; do NOT use `title` (human label) or `integrationId` (type)."
    )]
    async fn list_connections(
        &self,
        params: Parameters<tools::connections::ListConnectionsParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::connections::list_connections(self, params.0).await
    }

    #[tool(
        description = "List every available integration / connection type the platform supports — including their parameter schemas (which fields a tenant must provide to create a connection of that type). Pass summary=true for a slimmer {integrationId, displayName, description, category} list when you only need to discover ids. Use this to guide a user through creating a connection that does not yet exist for the tenant."
    )]
    async fn list_integrations(
        &self,
        params: Parameters<tools::connections::ListIntegrationsParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::connections::list_integrations(self, params.0).await
    }

    #[tool(
        description = "Get the parameter schema for a single integration (connection type), including required fields, secret fields, and OAuth config when applicable. Use to drive a 'create connection' form when the agent's required integration is not yet configured for the tenant."
    )]
    async fn get_integration(
        &self,
        params: Parameters<tools::connections::GetIntegrationParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::connections::get_integration(self, params.0).await
    }

    #[tool(
        description = "Describe one configured connection without exposing credentials. Returns its authoritative integrationId, status, and connection-local resources. Call this before resolve_connection_resource; use a returned resources[].name verbatim."
    )]
    async fn describe_connection(
        &self,
        params: Parameters<tools::connections::DescribeConnectionParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::connections::describe_connection(self, params.0).await
    }

    #[tool(
        description = "Start authorizing an OAuth connection at its provider without a browser. Returns authorizationUrl (valid 10 minutes) to hand the person who will sign in at the provider. Afterwards the connection is PENDING_CONFIRMATION and unusable until a member confirms it in the Runtara console within 15 minutes; this tool cannot confirm it."
    )]
    async fn start_connection_authorization(
        &self,
        params: Parameters<tools::connections::StartConnectionAuthorizationParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::connections::start_connection_authorization(self, params.0).await
    }

    #[tool(
        description = "List or search a dynamic resource advertised by a configured connection. resource_name must come from describe_connection. search is optional free text; cursor and limit provide generic pagination. Provider-specific arguments and credentials are neither accepted nor exposed."
    )]
    async fn resolve_connection_resource(
        &self,
        params: Parameters<tools::connections::ResolveConnectionResourceParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::connections::resolve_connection_resource(self, params.0).await
    }

    // ===== Invocation Trigger Tools =====

    #[tool(
        description = "List all invocation triggers (CRON, HTTP, EMAIL, APPLICATION) for the tenant."
    )]
    async fn list_triggers(
        &self,
        params: Parameters<tools::triggers::ListTriggersParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::triggers::list_triggers(self, params.0).await
    }

    #[tool(description = "Get a single invocation trigger by its UUID.")]
    async fn get_trigger(
        &self,
        params: Parameters<tools::triggers::GetTriggerParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::triggers::get_trigger(self, params.0).await
    }

    #[tool(
        description = "Create an invocation trigger. For CRON, set trigger_type=\"CRON\" and \
                       configuration={expression, timezone?, inputs?, debug?} where `inputs` is the \
                       workflow input payload (e.g., {\"data\": {...}, \"variables\": {...}})."
    )]
    async fn create_trigger(
        &self,
        params: Parameters<tools::triggers::CreateTriggerParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::triggers::create_trigger(self, params.0).await
    }

    #[tool(
        description = "Replace an invocation trigger's definition. All fields are required; \
                       configuration fully replaces the prior value."
    )]
    async fn update_trigger(
        &self,
        params: Parameters<tools::triggers::UpdateTriggerParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::triggers::update_trigger(self, params.0).await
    }

    #[tool(description = "Delete an invocation trigger by its UUID.")]
    async fn delete_trigger(
        &self,
        params: Parameters<tools::triggers::DeleteTriggerParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tools::triggers::delete_trigger(self, params.0).await
    }
}

#[tool_handler]
impl ServerHandler for SmoMcpServer {
    /// Dispatch a tool call, binding the authenticated caller's identity for the
    /// duration of the call.
    ///
    /// `#[tool_handler]` only generates `call_tool` when the impl doesn't define one,
    /// so this hand-written version replaces it. The auth middleware that wraps the MCP
    /// transport resolved the caller's [`AuthContext`] (identity + per-tenant Valkey
    /// role) and rmcp's streamable-http transport injected the HTTP request `Parts` into
    /// the request extensions. We recover the `AuthContext` from there and bind it via
    /// [`with_caller_auth`] so every in-process API call this tool makes runs as the
    /// real caller — applying role and ownership authorization instead of bypassing it.
    /// The call also runs in the caller's tenant scope, so row-level security confines
    /// the tool's own database work to that tenant.
    async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let caller = context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|parts| parts.extensions.get::<crate::auth::AuthContext>())
            .cloned();

        // Credential-scope gate on the tool itself (SYN-939): when the caller's API key is
        // scoped, fail fast with a clear message before dispatch if the scope does not permit
        // this tool. The in-process route gate on `internal_router` remains the authoritative
        // backstop, so this is an early, friendlier denial rather than the only check.
        if let Some(auth) = &caller
            && auth.api_key_scope.is_narrowing()
            && !super::tool_permissions::scope_allows_tool(
                auth.api_key_scope,
                request.name.as_ref(),
            )
        {
            return Err(rmcp::ErrorData::invalid_request(
                format!(
                    "API key scope '{}' does not permit tool '{}'",
                    auth.api_key_scope.as_str(),
                    request.name
                ),
                None,
            ));
        }

        // What the caller presented goes with the call too, for what a tool
        // asks of an engine in another process.
        let presented = context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|parts| parts.extensions.get::<crate::auth::presented::Presented>())
            .cloned();
        let tenancy = context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|parts| parts.extensions.get::<super::McpTenancy>())
            .cloned();

        if request.name == super::workspaces::LIST_WORKSPACES {
            return super::workspaces::list_workspaces(
                self.mcp_auth_state.as_ref(),
                self.engine.as_ref(),
                tenancy,
                caller,
                presented,
            )
            .await;
        }

        if tenancy == Some(super::McpTenancy::PerCall) {
            if super::per_call::takes_workspace(&request.name) {
                return self
                    .call_in_named_workspace(request, context, presented)
                    .await;
            }
            // A tool that touches no workspace's data: bound to no tenant,
            // never to the process's primary.
            let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
            return self.tool_router.call(tcc).await;
        }

        let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        let call = async {
            let call = self.tool_router.call(tcc);
            match presented {
                Some(presented) => crate::auth::presented::presenting(presented, call).await,
                None => call.await,
            }
        };
        match caller {
            // rmcp runs the call on a task of its own, outside the request's
            // tenant scope, so it is scoped again here: the tool's own
            // database reads see only the caller's tenant.
            Some(auth) => {
                let tenant = auth.org_id.clone();
                runtara_store_postgres::tenant_scope::scoped(
                    tenant,
                    crate::engine::approvals::asked_by(
                        auth.user_id.clone(),
                        tools::internal_api::with_caller_auth(auth, call),
                    ),
                )
                .await
            }
            // No HTTP-derived identity (non-HTTP transport / tests): dispatch without
            // binding; in-process calls fall back to their role-less synthetic context.
            // Where tenants share a process, no call goes unscoped (M7.16).
            None if crate::config::serves_several_tenants() => Err(
                rmcp::ErrorData::invalid_request("a tool call names no tenant", None),
            ),
            None => call.await,
        }
    }

    /// List the tools visible to this session, filtered by the caller's API-key scope
    /// (SYN-939). A `Full` scope (or a JWT / no bound credential) sees every tool; a scoped key
    /// is shown only the tools its scope permits, so the key's scope is also its MCP toolset.
    /// Metadata tools (static schemas/catalogs) are always visible. Enforcement does not depend
    /// on this filter — `call_tool` and the route gate still apply — it only hides what a
    /// session could not use anyway.
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<ListToolsResult, rmcp::ErrorData> {
        let scope = context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|parts| parts.extensions.get::<crate::auth::AuthContext>())
            .map(|auth| auth.api_key_scope)
            .unwrap_or(crate::authz::ApiKeyScope::Full);
        // Where each call names its workspace, the workspace tools say so.
        let per_call = context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|parts| parts.extensions.get::<super::McpTenancy>())
            == Some(&super::McpTenancy::PerCall);
        let tools = self
            .tool_router
            .list_all()
            .into_iter()
            .chain([super::workspaces::list_workspaces_tool()])
            .filter(|tool| super::tool_permissions::scope_allows_tool(scope, tool.name.as_ref()))
            .map(super::tool_permissions::annotated)
            .map(|tool| {
                if per_call {
                    super::per_call::with_workspace_id(tool)
                } else {
                    tool
                }
            })
            .collect();
        Ok(ListToolsResult {
            tools,
            ..Default::default()
        })
    }

    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
            .with_protocol_version(ProtocolVersion::V_2025_06_18)
            .with_server_info(
                Implementation::new("runtara-server", crate::release_version::version())
                    .with_title("Runtara Runtime")
                    .with_description(
                        "Workflow management, execution, object model, and agent discovery",
                    ),
            )
            .with_instructions(
                "Runtara Runtime MCP server.\n\n\
                ## Workspaces\n\n\
                Where workspace tools take a required `workspace_id` (a connection to `/mcp` that names no workspace), call `list_workspaces` once, then pass the same id to every workspace tool. To work in another workspace, pass its id: nothing is remembered between calls. A connection to `/mcp/{workspace}` acts in that workspace, and its tools take no `workspace_id`.\n\n\
                A workflow is one Lisp source file. Author it the way you edit code: read it with line numbers, change it by exact text replacement, let the compiler check it, dry-run it against mocks, deploy it, run it.\n\n\
                ## Authoring loop\n\n\
                1. `get_workflow_authoring_schema` once: the language reference (file shape, `wf/`, `time/`, `math/`, the pure core, agent requires, an example).\n\
                2. `read_source` (or `create_workflow` with `source` for a new one). Keep the returned `version` and `checksum`: every write takes them as `base`.\n\
                3. Try expressions and helpers with `eval_repl` (`workflow_id` + `source` evaluates in that workflow's namespace and helpers).\n\
                4. `edit_source` with `check_only: true` until it validates, then without it. Diagnostics carry `line`, `col`, `hint` and an `excerpt` numbered as read_source numbers lines. A `conflict` answer carries the current source: redo the edit against it.\n\
                5. `dry_run_prepare`, fill in its `mocks` skeleton, then `dry_run` until the trace shows the inputs and output you intend. Nothing leaves the sandbox and nothing is stored.\n\
                6. `deploy_latest`.\n\
                7. `execute_workflow_wait`.\n\
                8. On failure, `why_execution_failed`: each step names its `source` lines in the version that ran.\n\n\
                Comments (`;`) are notes on the construct below them; keep them.\n\n\
                ## Tool Groups\n\n\
                **Source**: read_source, edit_source, write_source, search_source (which workflows call an agent, embed a child, use a connection), diff_versions, restore_version (save an old version's source as the latest)\n\
                **Workflows**: get_workflow_authoring_schema, list_workflows, get_workflow, create_workflow, compile_workflow, deploy_latest, preflight_compile, set_current_version, set_workflow_slug, move_workflow, delete_workflow, list_workflow_folders, publish_workflow_agent, unpublish_workflow_agent\n\
                **Trying**: evaluate_expression (one pure expression), eval_repl, dry_run_prepare, dry_run\n\
                **Execution**: execute_workflow, execute_workflow_sync, execute_workflow_wait, list_executions, get_execution, query_runs (runs as records: filter, group, aggregate by state paths; describe_run_state first), remove_records (forget records by run label; their runs run on), get_step_summaries (supports compact mode), get_step_events, stop_execution, pause_execution, resume_execution\n\
                **Debugging**: why_execution_failed (one-call failure diagnosis), inspect_step (one-call step debugger)\n\
                **Object Model**: list_object_schemas, get_object_schema, create_object_schema, update_object_schema, delete_object_schema, list_object_instances, query_object_instances, query_aggregate, query_sql, query_sql_one, query_sql_raw, execute_sql, create_object_instance, update_object_instance, bulk_create_instances, bulk_update_instances, bulk_delete_instances. SQL tools use SQLx prepared statements with Postgres positional placeholders ($1, $2, ...), not named parameters; params are typed and bound in array order, and execute_sql returns rowsAffected.\n\
                **Agents**: list_agents (paged summaries; `q` filters), search_capabilities (find a capability across agents, grouped by agent), get_agent, get_capability (one capability's schema), test_capability\n\
                **Signals & Actions**: list_pending_signals, get_signal_schema, submit_signal_response, submit_action_response — answer `wf/wait-for-signal` and open workflow actions in running executions\n\
                **Connections**: list_connections, list_integrations, get_integration, describe_connection, resolve_connection_resource, start_connection_authorization (an OAuth link a member must then confirm in the console). To use a connection in an agent call:\n\
                  1. `list_agents` — each entry carries `supportsConnections` and `integrationIds`. Skip agents where `supportsConnections=false`.\n\
                  2. For an agent that needs credentials, call `list_connections(integration_id=<one of the agent's integrationIds>)` to find tenant connections of the right type.\n\
                  3. Put the returned connection's **`id` (UUID)** — NOT its `title` or `integrationId` — in the agent call's `:connection` option in source (`(alias/capability {...} {:connection \"<id>\"})`), or declare an input of `{:type :connection}` and pass `(:that-input data)`. Saving checks every literal connection id.\n\
                  4. If `list_connections` returns nothing for any of the agent's `integrationIds`, no compatible connection is configured. Use `list_integrations` (or `get_integration` for one type) to see the parameter schema and ask the user to create one — do not invent a connection id.\n\n\
                  To discover connection-backed resources, call `describe_connection(connection_id)` and choose an advertised `resources[].name`, then call `resolve_connection_resource` with that exact name. `search` is optional free text; never invent provider arguments or credentials.\n\n\
                **Execution labels**: Pass optional `run_label` to `execute_workflow`, `execute_workflow_sync` or `execute_workflow_wait` (HTTP `runLabel` alongside inputs). Accepts 1–1024 printable ASCII bytes, including underscores and spaces, with at least one non-space character. Labels are preserved exactly and immutable through all lifecycle transitions. Invalid or oversized labels are rejected. Finish cannot assign labels. Labels need not be unique. `list_executions` and `get_execution` return `runLabel`; display it when present, otherwise `workflowName`. Exact case-sensitive `run_label` and other filters apply before pagination and counting.\n\
                **Control agent** (`control`, every tier): reads and starts runs (`get`, `query`, `get-state`, `list-pending-signals`, `start`, `send-signal`, `cancel`, `pause`, `resume`). The complete reference (authorization, capacity, limits, replay, codes) is `controlAgent` in get_workflow_authoring_schema.",
            )
    }
}

/// What MCP tool calls verify callers with, and tell consoles through.
pub struct McpCallers {
    /// How MCP callers are authenticated.
    pub auth_state: crate::auth::AuthState,
    /// Where a tenant's console is told an AI tool connected.
    pub live_bus: Arc<crate::valkey::live_bus::LiveEventBus>,
}

/// Create an Axum router that serves the MCP Streamable HTTP endpoint.
pub fn create_mcp_router(
    pool: PgPool,
    engine: Arc<dyn crate::engine::Engine>,
    tenant_id: String,
    internal_router: axum::Router,
    mcp_allowed_hosts: Vec<String>,
    session_store: Option<Arc<dyn SessionStore>>,
    callers: McpCallers,
) -> Router {
    let mut config = if mcp_allowed_hosts.is_empty() {
        StreamableHttpServerConfig::default()
    } else {
        StreamableHttpServerConfig::default().with_allowed_hosts(mcp_allowed_hosts)
    };
    config.session_store = session_store;

    let service = StreamableHttpService::new(
        move || {
            Ok(SmoMcpServer::new(
                pool.clone(),
                engine.clone(),
                tenant_id.clone(),
                internal_router.clone(),
            )
            .with_mcp_auth_state(callers.auth_state.clone())
            .with_live_bus(callers.live_bus.clone()))
        },
        LocalSessionManager::default().into(),
        config,
    );

    Router::new().fallback_service(service)
}

/// The names of every tool, those of the router and those `call_tool`
/// answers itself.
#[cfg(test)]
pub(crate) fn registered_tool_names() -> Vec<String> {
    SmoMcpServer::tool_router()
        .list_all()
        .into_iter()
        .map(|tool| tool.name.to_string())
        .chain([super::workspaces::LIST_WORKSPACES.to_string()])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drives MCP over its HTTP transport as a client would: bare `/mcp` where
    /// each call names its workspace. The transport's auth is stood in for by
    /// a layer that marks the request `PerCall`, as `authenticate_mcp` does;
    /// each call is then verified by the server itself, by a provider that
    /// serves `acme` only. The API a tool calls answers with the tenant it ran
    /// for.
    mod per_call_over_http {
        use super::*;
        use crate::auth::presented::{Door, Presented};
        use crate::auth::{AuthContext, AuthMethod, AuthState};
        use axum::body::Body;
        use axum::http::Request;
        use serde_json::{Value, json};
        use tower::ServiceExt;

        fn app() -> Router {
            let pool = sqlx::postgres::PgPoolOptions::new()
                .acquire_timeout(std::time::Duration::from_millis(200))
                .connect_lazy("postgres://127.0.0.1:1/runtara_test_unused")
                .unwrap();
            let auth_state = AuthState {
                door: Door::Mcp,
                provider: Arc::new(crate::auth::providers::LocalProvider::new("acme".into())),
                pool: pool.clone(),
                valkey: None,
            };
            // The API a tool calls answers with the tenant it ran for, and
            // with what would cross to an engine in another process, which
            // verifies the caller again from it (`engine/listener.rs`).
            let internal_router = Router::new().fallback(
                |axum::Extension(auth): axum::Extension<AuthContext>| async move {
                    let presented = crate::auth::presented::presented();
                    axum::Json(json!({
                        "ranFor": auth.org_id,
                        "scope": runtara_store_postgres::tenant_scope::current(),
                        "presentedFor": presented.as_ref().and_then(|p| p.requested_tenant.clone()),
                        "presentedAsAMember": presented.as_ref().map(|p| p.as_a_member),
                        "workflows": [],
                    }))
                },
            );
            create_mcp_router(
                pool,
                crate::engine::without_runtime(),
                "primary".into(),
                internal_router,
                Vec::new(),
                None,
                McpCallers {
                    auth_state,
                    live_bus: crate::valkey::live_bus::LiveEventBus::new(None),
                },
            )
            .layer(axum::middleware::from_fn(
                |mut request: axum::extract::Request, next: axum::middleware::Next| async move {
                    let caller = AuthContext::new("primary".into(), "u".into(), AuthMethod::Jwt);
                    let presented = Presented::of(Door::Mcp, request.headers(), &[], None, false);
                    request.extensions_mut().insert(caller);
                    request.extensions_mut().insert(presented);
                    request
                        .extensions_mut()
                        .insert(crate::mcp::McpTenancy::PerCall);
                    next.run(request).await
                },
            ))
        }

        async fn post(app: &Router, session: Option<&str>, body: Value) -> (Option<String>, Value) {
            let mut request = Request::builder()
                .method("POST")
                .uri("/")
                .header("host", "localhost")
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream");
            if let Some(session) = session {
                request = request.header("mcp-session-id", session);
            }
            let response = app
                .clone()
                .oneshot(request.body(Body::from(body.to_string())).unwrap())
                .await
                .unwrap();
            let session = response
                .headers()
                .get("mcp-session-id")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap();
            let text = String::from_utf8_lossy(&bytes);
            // An SSE stream: the message is the last `data:` line that holds one.
            let message = text
                .lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
                .next_back()
                .or_else(|| serde_json::from_str(&text).ok())
                .unwrap_or(Value::Null);
            (session, message)
        }

        async fn session(app: &Router) -> String {
            let (session, _) = post(
                app,
                None,
                json!({
                    "jsonrpc": "2.0", "id": 1, "method": "initialize",
                    "params": {
                        "protocolVersion": "2025-06-18",
                        "capabilities": {},
                        "clientInfo": { "name": "test", "version": "0" }
                    }
                }),
            )
            .await;
            let session = session.expect("a session id");
            post(
                app,
                Some(&session),
                json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            )
            .await;
            session
        }

        async fn call(app: &Router, session: &str, name: &str, arguments: Value) -> Value {
            let (_, message) = post(
                app,
                Some(session),
                json!({
                    "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                    "params": { "name": name, "arguments": arguments }
                }),
            )
            .await;
            message
        }

        #[tokio::test]
        async fn workspace_tools_require_workspace_id_in_their_schema() {
            let app = app();
            let session = session(&app).await;
            let (_, listed) = post(
                &app,
                Some(&session),
                json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }),
            )
            .await;
            let tools = listed["result"]["tools"].as_array().expect("tools");
            let find = |name: &str| {
                tools
                    .iter()
                    .find(|tool| tool["name"] == name)
                    .unwrap_or_else(|| panic!("{name} listed"))
                    .clone()
            };
            // What a directory requires of every tool.
            for tool in tools {
                assert!(tool["title"].is_string(), "{tool}");
                assert!(tool["annotations"]["readOnlyHint"].is_boolean(), "{tool}");
                assert!(
                    tool["annotations"]["destructiveHint"].is_boolean(),
                    "{tool}"
                );
            }
            let workflows = find("list_workflows");
            assert!(
                workflows["inputSchema"]["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("workspace_id"))
            );
            assert!(find("list_workspaces")["inputSchema"]["properties"]["workspace_id"].is_null());
            assert!(
                find("get_workflow_authoring_schema")["inputSchema"]["properties"]["workspace_id"]
                    .is_null()
            );
        }

        #[tokio::test]
        async fn a_call_without_workspace_id_is_refused_as_a_tool_error() {
            let app = app();
            let session = session(&app).await;
            let answer = call(&app, &session, "list_workflows", json!({})).await;
            assert_eq!(answer["result"]["isError"], true, "{answer}");
            assert_eq!(
                answer["result"]["structuredContent"]["code"],
                "WORKSPACE_REQUIRED"
            );
        }

        #[tokio::test]
        async fn a_call_runs_in_the_workspace_it_names_and_says_so() {
            let app = app();
            let session = session(&app).await;
            let answer = call(
                &app,
                &session,
                "list_workflows",
                json!({ "workspace_id": "acme" }),
            )
            .await;
            assert_ne!(answer["result"]["isError"], true, "{answer}");
            let text = answer["result"]["content"][0]["text"]
                .as_str()
                .expect("text");
            let ran: Value = serde_json::from_str(text).expect("the API's answer");
            assert_eq!(ran["ranFor"], "acme", "{answer}");
            // Its database work is confined to the workspace named.
            assert_eq!(ran["scope"], "acme", "{answer}");
            // An engine in another process is asked for the workspace named,
            // with the caller held to be a member of it, and verifies that
            // itself: not the primary the transport's provider fell back to.
            assert_eq!(ran["presentedFor"], "acme", "{answer}");
            assert_eq!(ran["presentedAsAMember"], true, "{answer}");
            assert_eq!(answer["result"]["_meta"]["runtara/workspace_id"], "acme");
        }

        #[tokio::test]
        async fn a_workspace_the_caller_may_not_use_is_not_found() {
            let app = app();
            let session = session(&app).await;
            let answer = call(
                &app,
                &session,
                "list_workflows",
                json!({ "workspace_id": "other" }),
            )
            .await;
            assert_eq!(answer["result"]["isError"], true, "{answer}");
            assert_eq!(
                answer["result"]["structuredContent"]["code"],
                "WORKSPACE_NOT_FOUND"
            );
            assert!(!answer.to_string().contains("ranFor"));
        }
    }

    #[test]
    fn the_json_graph_tools_are_gone_and_the_source_tools_are_registered() {
        let router = SmoMcpServer::tool_router();
        for name in [
            "read_source",
            "edit_source",
            "write_source",
            "search_source",
            "diff_versions",
            "eval_repl",
            "evaluate_expression",
        ] {
            assert!(router.get(name).is_some(), "{name} is registered");
        }
        for name in [
            "add_step",
            "update_step",
            "apply_graph_mutations",
            "set_mapping",
            "list_steps",
            "validate_graph",
            "validate_mappings",
            "update_workflow",
            "deploy_workflow",
            "diff_workflow_versions",
            "list_step_types",
            "get_step_type_schema",
            "trace_reference",
        ] {
            assert!(router.get(name).is_none(), "{name} was removed");
        }
    }

    #[test]
    fn instructions_name_only_registered_tools_in_the_authoring_loop() {
        let router = SmoMcpServer::tool_router();
        let source = include_str!("server.rs");
        let start = source.find("## Authoring loop").expect("authoring loop");
        let end = source[start..].find("## Tool Groups").unwrap() + start;
        for word in source[start..end].split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
            if word.contains('_')
                && word.chars().all(|c| c.is_ascii_lowercase() || c == '_')
                && !["check_only", "workflow_id"].contains(&word)
            {
                assert!(router.get(word).is_some(), "instructions name `{word}`");
            }
        }
    }

    #[test]
    fn connection_resource_tools_are_registered_with_closed_generic_inputs() {
        let router = SmoMcpServer::tool_router();
        let describe = router
            .get("describe_connection")
            .expect("describe_connection tool is registered");
        assert!(describe.input_schema["properties"]["connection_id"].is_object());

        let resolve = router
            .get("resolve_connection_resource")
            .expect("resolve_connection_resource tool is registered");
        let properties = resolve.input_schema["properties"].as_object().unwrap();
        assert!(properties.contains_key("connection_id"));
        assert!(properties.contains_key("resource_name"));
        assert!(properties.contains_key("search"));
        assert!(!properties.contains_key("arguments"));
        assert!(!properties.contains_key("provider"));
        assert_eq!(resolve.input_schema["additionalProperties"], false);
    }

    /// A param schema is "stringify-prone" when it advertises no concrete JSON
    /// type — no `type`, `$ref`, `oneOf`/`anyOf`/`allOf`, `enum`, or `const`. MCP
    /// clients (Claude Code included) forward such description-only params as a
    /// JSON-encoded string, which the server then rejects or silently mishandles
    /// (SYN-447 class).
    fn schema_advertises_type(schema: &serde_json::Value) -> bool {
        ["type", "$ref", "oneOf", "anyOf", "allOf", "enum", "const"]
            .iter()
            .any(|k| schema.get(*k).is_some())
    }

    /// Check one `properties` map: every parameter schema must advertise a type.
    /// We deliberately do NOT recurse into a property's schema *body* — the
    /// internals of a hand-authored leaf schema (e.g. `workflow_inputs_schema`'s
    /// intentionally any-JSON `data`, or `json_object_schema`'s
    /// `additionalProperties`) are not "params we forgot to type". Nested *struct*
    /// params are covered instead by iterating `$defs` (every referenced struct
    /// definition lives there with its own `properties`).
    fn check_property_map(label: &str, props: Option<&serde_json::Value>, out: &mut Vec<String>) {
        let Some(props) = props.and_then(|p| p.as_object()) else {
            return;
        };
        for (prop_name, prop_schema) in props {
            if !schema_advertises_type(prop_schema) {
                out.push(format!("{label}\t{prop_name}"));
            }
        }
    }

    /// KEYSTONE GUARD (SYN-447): every parameter of every registered MCP tool —
    /// including parameters nested inside batch/struct params — must advertise a
    /// concrete JSON type so clients never stringify object/array arguments.
    ///
    /// To fix a violation, annotate the field with the matching helper:
    ///   object   -> `schema_with = "crate::mcp::tools::internal_api::json_object_schema"`
    ///              (or `optional_json_object_schema` for `Option<…>` fields)
    ///   array    -> `json_array_schema` / `optional_json_array_schema`
    ///   any-JSON -> `any_json_schema` (a scalar/string is a legitimate value)
    ///
    /// Coverage relies on schemars emitting every referenced struct flat under
    /// `$defs`/`definitions` with a `$ref` (verified for schemars 1.x). Revisit
    /// this walk if schemars starts inlining nested struct bodies, or if
    /// `#[serde(flatten)]` is introduced in an MCP param struct.
    #[test]
    fn every_tool_param_advertises_a_concrete_type() {
        let router = SmoMcpServer::tool_router();
        let mut violations: Vec<String> = Vec::new();

        for tool in router.list_all() {
            // Direct params.
            check_property_map(
                &tool.name,
                tool.input_schema.get("properties"),
                &mut violations,
            );
            // Nested struct params: schemars emits referenced structs (e.g.
            // BatchGraphMutation, PatchStepOp) under `$defs`/`definitions`.
            for defs_key in ["$defs", "definitions"] {
                if let Some(defs) = tool.input_schema.get(defs_key).and_then(|d| d.as_object()) {
                    for (def_name, def_schema) in defs {
                        let label = format!("{} ($defs.{def_name})", tool.name);
                        check_property_map(&label, def_schema.get("properties"), &mut violations);
                    }
                }
            }
        }

        violations.sort();
        violations.dedup();

        assert!(
            violations.is_empty(),
            "{} MCP param(s) advertise no concrete JSON type — clients will stringify \
             object/array args (SYN-447 class). Annotate each with the matching \
             schema_with helper (see this test's doc comment):\n{}",
            violations.len(),
            violations.join("\n"),
        );
    }

    /// Recursively collect the paths of every bare-boolean subschema in a tool
    /// `input_schema`.
    ///
    /// A bare `true` is always a violation: it is the "accept any instance" idiom
    /// that strict model-provider schema converters reject with
    /// "Unrecognized schema: true" (they only convert object subschemas), and it is
    /// always safely replaceable by the empty object schema `{}`. A bare `false` is
    /// a violation too, EXCEPT `additionalProperties: false`, which is the required
    /// closed-object idiom (from `#[serde(deny_unknown_fields)]`) that providers accept.
    ///
    /// Only JSON-Schema subschema positions are walked (a subschema only ever appears
    /// under these keywords), so scalar `default`/`enum`/`examples` values are never
    /// misread as schemas.
    fn bare_boolean_subschemas(schema: &serde_json::Value, path: &str, out: &mut Vec<String>) {
        match schema {
            serde_json::Value::Bool(b) => {
                let is_required_closed_object = !b && path.ends_with(".additionalProperties");
                if !is_required_closed_object {
                    out.push(format!("{path} = {b}"));
                }
            }
            serde_json::Value::Object(obj) => {
                for (key, val) in obj {
                    match key.as_str() {
                        // Single-schema positions.
                        "additionalProperties"
                        | "items"
                        | "not"
                        | "then"
                        | "else"
                        | "if"
                        | "propertyNames"
                        | "unevaluatedProperties"
                        | "unevaluatedItems"
                        | "contentSchema" => {
                            bare_boolean_subschemas(val, &format!("{path}.{key}"), out);
                        }
                        // Map-of-schema positions (name -> schema).
                        "properties" | "patternProperties" | "$defs" | "definitions" => {
                            if let Some(map) = val.as_object() {
                                for (name, sub) in map {
                                    bare_boolean_subschemas(
                                        sub,
                                        &format!("{path}.{key}.{name}"),
                                        out,
                                    );
                                }
                            }
                        }
                        // Array-of-schema positions.
                        "oneOf" | "anyOf" | "allOf" | "prefixItems" => {
                            if let Some(arr) = val.as_array() {
                                for (i, sub) in arr.iter().enumerate() {
                                    bare_boolean_subschemas(
                                        sub,
                                        &format!("{path}.{key}[{i}]"),
                                        out,
                                    );
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    /// KEYSTONE GUARD: no registered MCP tool may emit a bare-boolean subschema
    /// (`true` anywhere; `false` except the required `additionalProperties: false`).
    ///
    /// Strict model-provider schema converters reject a bare-boolean subschema with
    /// "JSON schema conversion failed: Unrecognized schema: true" and — because they
    /// validate the entire tool array up front — a single offending tool makes EVERY
    /// tool unavailable to that client. Fix by emitting an object schema instead:
    /// `additionalProperties: true` -> `additionalProperties: {}`, or annotate
    /// `Vec<serde_json::Value>` params with a `…_json_array_schema` helper (an
    /// unannotated `serde_json::Value`/`Vec<Value>` field otherwise serializes to
    /// schemars' `Schema::any()` = the bare boolean `true`).
    #[test]
    fn no_tool_schema_emits_a_bare_boolean_subschema() {
        let router = SmoMcpServer::tool_router();
        let mut violations: Vec<String> = Vec::new();

        for tool in router.list_all() {
            let root = serde_json::Value::Object((*tool.input_schema).clone());
            bare_boolean_subschemas(&root, &tool.name, &mut violations);
        }

        violations.sort();
        violations.dedup();

        assert!(
            violations.is_empty(),
            "{} MCP tool schema(s) emit a bare-boolean subschema — strict model providers \
             reject the whole tool array with \"Unrecognized schema: true\". Emit an object \
             schema instead (e.g. `additionalProperties: {{}}`, or annotate \
             `Vec<serde_json::Value>` params with a `…_json_array_schema` helper):\n{}",
            violations.len(),
            violations.join("\n"),
        );
    }

    /// Self-test for the keystone guard's machinery: a future refactor must not be
    /// able to make `every_tool_param_advertises_a_concrete_type` pass vacuously
    /// (e.g. by breaking `schema_advertises_type` or if `list_all()` returned no
    /// tools).
    #[test]
    fn type_predicate_distinguishes_typed_from_typeless() {
        // Description-only / bare-`serde_json::Value` shapes must be flagged.
        assert!(!schema_advertises_type(&serde_json::json!({})));
        assert!(!schema_advertises_type(&serde_json::json!(true)));
        assert!(!schema_advertises_type(
            &serde_json::json!({ "description": "x" })
        ));
        // Concrete-type shapes the schema_with helpers emit must pass.
        assert!(schema_advertises_type(
            &serde_json::json!({ "type": "object" })
        ));
        assert!(schema_advertises_type(
            &serde_json::json!({ "type": ["object", "null"] })
        ));
        assert!(schema_advertises_type(&serde_json::json!({ "oneOf": [] })));
        assert!(schema_advertises_type(
            &serde_json::json!({ "$ref": "#/$defs/X" })
        ));
        // The guard's walk can never pass vacuously: there must be tools to check.
        assert!(!SmoMcpServer::tool_router().list_all().is_empty());
    }

    /// Self-test for the bare-boolean walker: it must flag a bare `true`/`false`
    /// subschema, exempt the required `additionalProperties: false`, and pass clean
    /// object subschemas (including the empty `{}`) — so the guard above can never
    /// pass vacuously.
    #[test]
    fn bare_boolean_subschema_predicate_is_not_vacuous() {
        let mut found: Vec<String> = Vec::new();
        bare_boolean_subschemas(&serde_json::json!({"items": true}), "t", &mut found);
        assert_eq!(found, vec!["t.items = true"]);

        let mut found: Vec<String> = Vec::new();
        bare_boolean_subschemas(
            &serde_json::json!({"properties": {"x": {"type": "object", "additionalProperties": true}}}),
            "t",
            &mut found,
        );
        assert_eq!(found, vec!["t.properties.x.additionalProperties = true"]);

        // `additionalProperties: false` is the required closed-object idiom — allowed.
        let mut found: Vec<String> = Vec::new();
        bare_boolean_subschemas(
            &serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {"x": {"type": "string", "default": false}}
            }),
            "t",
            &mut found,
        );
        assert!(
            found.is_empty(),
            "closed-object `additionalProperties:false` and a `default:false` value are not bare-bool subschemas: {found:?}"
        );

        // A nested bare `false` outside `additionalProperties` is still flagged.
        let mut found: Vec<String> = Vec::new();
        bare_boolean_subschemas(&serde_json::json!({"not": false}), "t", &mut found);
        assert_eq!(found, vec!["t.not = false"]);
    }
}

use axum::{
    Router,
    extract::DefaultBodyLimit,
    middleware::{from_fn, from_fn_with_state},
    response::Json,
    routing::{delete, get, patch, post, put},
};
use rmcp::transport::streamable_http_server::session::SessionStore;
use runtara_store_postgres::tenant_scope::scoped;
use serde::Serialize;
use sqlx::PgPool;
use std::sync::Arc;
use tower_http::trace::TraceLayer;
use utoipa::OpenApi;

use crate::agent_release;
use crate::api;
use crate::auth;
use crate::config;
use crate::embedded_runtara;
use crate::mcp;
use crate::middleware;
use crate::observability;
use crate::product_events;
use crate::runtime_client;
use crate::valkey;
use crate::workers;
use crate::workflow_agents;

use api::services::agent_testing::AgentTestingService;

use runtime_client::RuntimeClient;

#[derive(OpenApi)]
#[openapi(
    paths(
        // Execution endpoints
        api::handlers::executions::list_all_executions_handler,
        api::handlers::executions::query_executions_handler,
        api::handlers::executions::execution_summary_handler,
        api::handlers::executions::search_handler,
        api::handlers::run_query::run_query_handler,
        api::handlers::run_query::run_state_handler,
        api::handlers::run_query::run_remove_handler,
        api::handlers::operations::operation_queues,
        api::handlers::operations::operation_processes,
        api::handlers::operations::list_operation_views,
        api::handlers::operations::create_operation_view,
        api::handlers::operations::update_operation_view,
        api::handlers::operations::delete_operation_view,
        api::handlers::operations::query_operation_requests,
        api::handlers::operations::get_operation_request,
        api::handlers::operations::submit_operation_requests_batch,
        // Workflow endpoints (refactored)
        api::handlers::workflows::create_workflow_handler,
        api::handlers::workflows::update_workflow_handler,
        api::handlers::workflow_source::read_workflow_source_handler,
        api::handlers::workflow_source::save_workflow_source_handler,
        api::handlers::workflow_source::search_workflow_source_handler,
        api::handlers::dry_run::dry_run_prepare_handler,
        api::handlers::dry_run::dry_run_handler,
        api::handlers::workflows::update_workflow_slug_handler,
        api::handlers::workflows::publish_workflow_agent_handler,
        api::handlers::workflows::unpublish_workflow_agent_handler,
        api::handlers::workflows::list_workflows_handler,
        api::handlers::workflows::get_workflow_handler,
        api::handlers::workflows::get_workflow_overview_handler,
        api::handlers::workflows::list_workflow_versions_handler,
        api::handlers::workflows::compile_workflow_handler,
        api::handlers::workflows::compilation_progress_handler,
        api::handlers::workflows::execute_workflow_handler,
        api::handlers::workflows_sync::run_workflow_sync_for_caller,
        api::handlers::workflows_sync::run_workflow_sync_for_caller_get,
        api::handlers::workflows_sync::run_workflow_sync_for_caller_put,
        api::handlers::workflows_sync::run_workflow_sync_for_caller_patch,
        api::handlers::workflows_sync::run_workflow_sync_for_caller_delete,
        api::handlers::workflows::get_execution_metrics_handler,
        api::handlers::workflows::get_instance_handler,
        api::handlers::workflows::list_instances_handler,
        api::handlers::workflows::list_instance_checkpoints_handler,
        api::handlers::workflows::delete_workflow_handler,
        api::handlers::workflows::clone_workflow_handler,
        api::handlers::workflows::set_current_version_handler,
        api::handlers::workflows::stop_instance_handler,
        api::handlers::workflows::pause_instance_handler,
        api::handlers::workflows::resume_instance_handler,
        api::handlers::workflows::check_upgrade_handler,
        api::handlers::workflows::apply_upgrade_handler,
        api::handlers::workflows::start_run_upgrades_handler,
        api::handlers::workflows::list_run_upgrades_handler,
        api::handlers::workflows::upgradable_runs_handler,
        api::handlers::workflows::get_run_upgrades_handler,
        api::handlers::workflows::cancel_run_upgrades_handler,
        api::handlers::workflows::replay_instance_handler,
        api::handlers::workflows::retry_instance_handler,
        api::handlers::workflows::validate_graph_handler,
        api::handlers::workflows::patch_version_graph_handler,
        api::handlers::workflows::get_workflow_dependencies_handler,
        api::handlers::workflows::get_workflow_dependents_handler,
        api::handlers::workflows::get_version_schemas_handler,
        // Folder management endpoints
        api::handlers::workflows::move_workflow_handler,
        api::handlers::workflows::update_workflow_placement_handler,
        api::handlers::workflows::list_folders_handler,
        api::handlers::workflows::rename_folder_handler,
        api::handlers::step_events::get_step_events,
        api::handlers::step_events::get_scope_ancestors,
        api::handlers::step_events::get_pending_input,
        api::handlers::step_events::submit_signal,
        api::handlers::step_events::list_workflow_open_actions,
        api::handlers::step_events::list_workflow_instance_open_actions,
        api::handlers::step_events::submit_workflow_action,
        api::handlers::step_summaries::get_step_summaries,
        // Agent endpoints
        api::handlers::operators::list_agents_handler,
        api::handlers::operators::get_agent_handler,
        api::handlers::operators::get_capability_handler,
        api::handlers::operators::list_agent_capabilities_handler,
        api::handlers::operators::search_capabilities_handler,
        api::handlers::operators::capability_schemas_handler,
        // Agent testing endpoint
        api::handlers::agent_testing::test_agent_handler,
        // Ephemeral WASM Lisp REPL endpoint
        api::handlers::repl::eval_repl_handler,
        // Object Model Schema endpoints
        // Object Model Instance endpoints
        // Connection endpoints (served by runtara-connections crate)
        runtara_connections::handler::connections::create_connection_handler,
        runtara_connections::handler::connections::offer_for_create_handler,
        runtara_connections::handler::connections::offer_for_update_handler,
        api::handlers::ssh_keyscan::ssh_keyscan_handler,
        api::handlers::connection_test::test_connection_handler,
        api::handlers::connection_test::test_unsaved_connection_handler,
        runtara_connections::handler::connections::list_connections_handler,
        runtara_connections::handler::connections::get_connection_handler,
        runtara_connections::handler::connections::get_connection_overview_handler,
        runtara_connections::handler::connections::get_connection_metadata_handler,
        runtara_connections::handler::connections::resolve_connection_resource_handler,
        runtara_connections::handler::connections::update_connection_handler,
        runtara_connections::handler::connections::delete_connection_handler,
        runtara_connections::handler::connections::get_connections_by_operator_handler,
        runtara_connections::handler::connections::list_connection_types_handler,
        runtara_connections::handler::connections::get_connection_type_handler,
        runtara_connections::handler::connections::list_connection_categories_handler,
        runtara_connections::handler::connections::list_connection_auth_types_handler,
        runtara_connections::handler::oauth::authorize_handler,
        runtara_connections::handler::oauth::callback_handler,
        runtara_connections::handler::oauth::tenantless_callback_handler,
        runtara_connections::handler::oauth::link_handler,
        runtara_connections::handler::oauth::pending_handler,
        runtara_connections::handler::oauth::confirm_handler,
        runtara_connections::handler::oauth::reject_handler,
        // Invocation Trigger endpoints
        api::handlers::triggers::create_invocation_trigger,
        api::handlers::triggers::list_invocation_triggers,
        api::handlers::triggers::get_invocation_trigger,
        api::handlers::triggers::update_invocation_trigger,
        api::handlers::triggers::delete_invocation_trigger,
        api::handlers::triggers::sample_invocation_trigger,
        api::handlers::triggers::replace_trigger_address,
        api::handlers::triggers::create_workflow_from_trigger,
        // API Key endpoints
        api::handlers::api_keys::create_api_key,
        api::handlers::api_keys::list_api_keys,
        api::handlers::api_keys::revoke_api_key,
        api::handlers::api_keys::revoke_user_keys,
        // Event Capture endpoints
        api::handlers::events::capture_http_event,
        api::handlers::events::capture_http_event_get,
        api::handlers::events::capture_http_event_put,
        api::handlers::events::capture_http_event_patch,
        api::handlers::events::capture_http_event_delete,
        // Blobs & Storage endpoints
        api::handlers::blobs::init_blob_upload_handler,
        api::handlers::blobs::upload_blob_content_handler,
        api::handlers::blobs::commit_blob_upload_handler,
        api::handlers::blobs::get_blob_meta_handler,
        api::handlers::blobs::get_blob_preview_url_handler,
        api::handlers::blobs::preview_blob_handler,
        api::handlers::blobs::get_tenant_blob_config_handler,
        api::handlers::blobs::put_tenant_blob_config_handler,
        // Access & Health endpoints
        health_handler,
        readiness_handler,
        permissions_handler,
        me_handler,
        my_tenants_handler,
        // Workspace, spaces, dimensions, people & onboarding
        api::handlers::workspace::get_workspace,
        api::handlers::workspace::update_workspace,
        api::handlers::workspace::get_workspace_limits,
        api::handlers::workspace::get_platform_oauth_apps,
        api::handlers::workspace::get_user_preferences,
        api::handlers::workspace::update_user_preferences,
        api::handlers::spaces::list_spaces,
        api::handlers::spaces::create_space,
        api::handlers::spaces::update_space,
        api::handlers::spaces::delete_space,
        api::handlers::spaces::create_dimension,
        api::handlers::spaces::batch_create_spaces,
        api::handlers::spaces::get_space_overview,
        api::handlers::spaces::get_space_rollup,
        api::handlers::spaces::get_space_groups,
        api::handlers::ai_usage::get_space_ai_usage,
        api::metadata::get_llm_models_handler,
        api::handlers::people::get_people,
        api::handlers::people::create_invitations,
        api::handlers::people::delete_invitation,
        api::handlers::people::renew_invitation,
        api::handlers::people::set_member_role,
        api::handlers::people::remove_member,
        api::handlers::people::leave_workspace,
        api::handlers::people::accept_invitation,
        api::handlers::onboarding::get_setup,
        api::handlers::onboarding::patch_setup,
        api::handlers::onboarding::finish_setup,
        api::handlers::onboarding::skip_setup,
        api::handlers::onboarding::get_organisation_suggestion,
        api::handlers::onboarding::create_organisation,
        api::handlers::onboarding::get_ai_tool,
        api::handlers::onboarding::put_ai_tool,
        api::handlers::onboarding::get_getting_started,
        api::handlers::onboarding::dismiss_getting_started,
        api::handlers::onboarding::get_suggestions,
        api::handlers::onboarding::list_templates_handler,
        api::handlers::live::get_live_stream,
        api::handlers::live::put_client_topics,
    ),
    components(
        schemas(
            // Common DTOs
            api::dto::common::ErrorResponse,
            api::services::workflow_runtime::WorkflowRuntimeAction,
            api::services::workflow_runtime::WorkflowRuntimeActionPage,
            api::services::workflow_runtime::WorkflowActionReceipt,
            api::services::workflow_runtime::SubmitWorkflowActionRequest,
            api::services::workflow_runtime::InputSubmissionErrorResponse,
            api::services::workflow_runtime::DecisionDto,
            api::services::workflow_runtime::DecisionAnswerDto,
            api::services::workflow_runtime::DecisionAnswerOptionDto,
            api::services::workflow_runtime::DecisionFactDto,
            api::services::workflow_runtime::DecisionAssigneeDto,
            api::services::workflow_runtime::DecisionDeadlineDto,
            api::services::workflow_runtime::DecisionAnsweredDto,
            // API Key DTOs
            api::handlers::api_keys::ApiKey,
            api::handlers::api_keys::CreateApiKeyRequest,
            api::handlers::api_keys::CreateApiKeyResponse,
            api::handlers::api_keys::RevokeUserKeysResponse,
            crate::authz::ApiKeyScope,
            // Workflow DTOs (refactored)
            api::dto::workflows::WorkflowDto,
            api::dto::workflows::PublishedWorkflowAgentDto,
            api::dto::workflows::WorkflowVersionInfoDto,
            api::dto::workflows::WorkflowInstanceDto,
            api::dto::workflows::LegacyWorkflowInstanceDto,
            api::dto::workflows::CompileWorkflowResponse,
            api::handlers::workflows::CompilationProgressResponse,
            api::dto::workflows::ExecuteWorkflowRequest,
            api::dto::workflows::ExecuteWorkflowResponse,
            api::dto::workflows::ReplayInstanceResponse,
            api::dto::workflows::InstanceCommandEffect,
            api::dto::workflows::InstanceCommandOutcomeDto,
            api::dto::workflows::PageWorkflowDto,
            api::dto::workflows::PageWorkflowInstanceHistoryDto,
            api::dto::workflows::CheckpointMetadataDto,
            api::dto::workflows::ListCheckpointsQuery,
            api::dto::workflows::ListCheckpointsResponse,
            api::dto::workflows::GetDependenciesResponse,
            api::dto::workflows::WorkflowDependency,
            api::dto::workflows::GetDependentsResponse,
            api::dto::workflows::WorkflowDependent,
            api::handlers::step_events::ScopeAncestorsResponse,
            api::handlers::step_events::ScopeAncestorsResponseData,
            api::handlers::step_events::ScopeAncestorResponse,
            api::dto::workflows::VersionSchemasResponse,
            api::dto::workflows::ValidationErrorDto,
            api::dto::workflows::WorkflowValidationErrorResponse,
            api::dto::executions::ListAllExecutionsResponse,
            api::dto::executions::QueryExecutionsRequest,
            api::dto::executions::RunRange,
            api::dto::executions::ExecutionSummaryRequest,
            api::dto::executions::ExecutionSummary,
            api::dto::executions::RunStatus,
            api::dto::executions::RunSummary,
            api::dto::executions::SearchResponse,
            api::dto::workflows::RetryInstanceRequest,
            api::handlers::step_summaries::RunStepConnection,
            api::handlers::step_summaries::RunStepAttempt,
            api::handlers::step_summaries::RunStepDecision,
            api::handlers::run_query::RunQueryRequest,
            api::handlers::run_query::RunQueryResultDto,
            api::handlers::run_query::RemoveRecordsRequest,
            api::handlers::run_query::RemovedRecordDto,
            api::handlers::run_query::RemoveRecordsResultDto,
            api::services::run_query::WorkflowState,
            api::dto::executions::ExecutionSummaryResponse,
            api::dto::executions::StateFilterDto,
            api::dto::executions::StateSortDto,
            api::dto::operations::OperationsQueuesQuery,
            api::dto::operations::QueryOperationRequests,
            api::dto::operations::OperationRequest,
            api::dto::operations::OperationRequestPage,
            api::dto::operations::OperationQueue,
            api::dto::operations::DecisionFactSchemaDto,
            api::dto::operations::DecisionQuestionDto,
            api::dto::operations::DecisionQuestionsResponseDto,
            api::dto::operations::InboxCountsDto,
            api::dto::operations::DecisionsResponseDto,
            api::dto::operations::AnswerManyItemDto,
            api::dto::operations::SubmitBatchRequestDto,
            api::dto::operations::BatchInvalidItemDto,
            api::dto::operations::AnswerManyResultDto,
            api::services::workflow_runtime::DecisionAnswerOptionDto,
            api::services::workflow_runtime::DecisionAnswerDto,
            api::services::workflow_runtime::DecisionFactDto,
            api::services::workflow_runtime::DecisionAssigneeDto,
            api::services::workflow_runtime::DecisionDeadlineDto,
            api::services::workflow_runtime::DecisionAnsweredDto,
            api::services::workflow_runtime::DecisionDto,
            api::dto::operations::OperationProcess,
            api::dto::operations::OperationErrorSummary,
            api::dto::operations::OperationViewConfig,
            api::dto::operations::OperationViewFilter,
            api::dto::operations::OperationViewRoles,
            api::dto::operations::OperationViewAnswers,
            api::dto::operations::OperationDisplayFormat,
            api::dto::operations::OperationDisplayKind,
            api::dto::operations::SaveOperationView,
            api::dto::operations::SavedOperationView,
            api::dto::operators::ListAgentsResponse,
            api::dto::operators::ListAgentsAnswer,
            api::dto::operators::AgentsPage,
            api::dto::operators::CatalogAgentSummary,
            api::dto::operators::CapabilitySummary,
            api::dto::operators::ConnectionTypeRef,
            api::dto::operators::AgentCapabilitiesPage,
            api::dto::operators::CapabilitySearchGroup,
            api::dto::operators::CapabilitySearchResponse,
            api::dto::operators::CapabilityRef,
            api::dto::operators::CapabilitySchemasRequest,
            api::dto::operators::CapabilitySchemasResponse,
            // DSL types from runtara-dsl (with utoipa feature enabled)
            runtara_dsl::MemoryTier,

            runtara_dsl::MappingValue,
            runtara_dsl::ReferenceValue,
            runtara_dsl::ImmediateValue,
            runtara_dsl::ConditionOperator,
            runtara_dsl::ConditionExpression,
            runtara_dsl::ConditionOperation,
            runtara_dsl::ConditionArgument,
            runtara_dsl::ValueType,
            runtara_dsl::SchemaField,
            runtara_dsl::EnumOption,
            runtara_dsl::ActionTimeoutBehavior,
            // Agent metadata types from runtara-dsl
            runtara_dsl::agent_meta::AgentInfo,
            runtara_dsl::agent_meta::CapabilityInfo,
            runtara_dsl::agent_meta::CapabilityField,
            runtara_dsl::agent_meta::FieldTypeInfo,
            runtara_dsl::agent_meta::OutputField,
            api::dto::agent_testing::TestAgentRequest,
            api::dto::agent_testing::TestAgentResponse,
            api::dto::agent_testing::TestAgentErrorResponse,
            api::dto::repl::ReplEvalRequest,
            api::dto::repl::ReplBindingUpdate,
            api::dto::repl::ReplTraceEvent,
            api::dto::repl::ReplEvalResponse,
            // Connection DTOs (re-exported from runtara-connections crate)
            runtara_connections::types::ErrorResponse,
            runtara_connections::types::ConnectionDto,
            runtara_connections::ConnectionDescriptor,
            runtara_connections::ConnectionResourceDefinition,
            runtara_connections::ConnectionResourceRequest,
            runtara_connections::ConnectionResourceItem,
            runtara_connections::ConnectionResourcePage,
            runtara_connections::types::ConnectionGrantState,
            runtara_connections::types::ConnectionStatus,
            runtara_connections::types::ConnectionResponse,
            runtara_connections::types::ListConnectionsResponse,
            runtara_connections::types::CreateConnectionRequest,
            runtara_connections::types::CreateConnectionResponse,
            runtara_connections::types::ConnectionOfferResponse,
            api::handlers::ssh_keyscan::SshKeyscanRequest,
            api::handlers::ssh_keyscan::SshKeyscanKeyDto,
            api::handlers::ssh_keyscan::SshKeyscanResponse,
            api::services::connection_test::ConnectionTestResult,
            api::services::connection_test::TestResult,
            runtara_connections::types::UpdateConnectionRequest,
            runtara_connections::types::DeleteConnectionResponse,
            runtara_connections::types::ConnectionCategory,
            runtara_connections::types::ConnectionCategoryDto,
            runtara_connections::types::ListConnectionCategoriesResponse,
            runtara_connections::types::ConnectionAuthType,
            runtara_connections::types::ConnectionAuthTypeDto,
            runtara_connections::types::ListConnectionAuthTypesResponse,
            runtara_connections::types::ConnectionTypeDto,
            runtara_dsl::agent_meta::ConnectionFieldBehavior,
            runtara_connections::types::OAuthConfigDto,
            runtara_connections::types::ConnectionTypeResponse,
            runtara_connections::types::ListConnectionTypesResponse,
            runtara_connections::handler::oauth::OAuthAuthorizeResponse,
            runtara_connections::handler::oauth::OAuthLinkResponse,
            runtara_connections::handler::oauth::OAuthPendingDecision,
            runtara_connections::handler::oauth::OAuthPendingResponse,
            runtara_connections::service::oauth::PendingConfirmation,
            runtara_connections::OAuthAppSummary,
            api::dto::triggers::InvocationTrigger,
            api::dto::triggers::TriggerType,
            api::dto::triggers::CreateInvocationTriggerRequest,
            api::dto::triggers::CreateInvocationTriggerBody,
            api::dto::triggers::CreateInvocationTriggerResult,
            api::dto::triggers::UpdateInvocationTriggerRequest,
            api::dto::triggers::IssueStartRequest,
            api::dto::triggers::PendingStart,
            api::dto::triggers::CreateWorkflowFromTriggerRequest,
            api::dto::triggers::WorkflowFromTriggerResponse,
            // Rate limit DTOs (re-exported from runtara-connections crate)
            runtara_connections::types::RateLimitConfigDto,
            runtara_connections::types::PeriodStatsDto,
            runtara_connections::types::RateLimitEventType,
            // Workspace, spaces, people & onboarding DTOs
            api::dto::workspace::Workspace,
            api::dto::workspace::WorkspaceMe,
            api::dto::workspace::UpdateWorkspaceRequest,
            api::dto::workspace::WorkspaceLimitsDto,
            api::dto::workspace::WorkspaceUsageDto,
            api::dto::workspace::WorkspaceLimitsResponse,
            api::dto::workspace::PlatformOAuthAppsResponse,
            api::dto::workspace::UserPreferences,
            api::dto::workspace::UpdateUserPreferencesRequest,
            runtara_connections::oauth_apps::OAuthAppSummary,
            api::dto::spaces::Tone,
            api::dto::spaces::StatusLabel,
            api::dto::spaces::Scope,
            api::dto::spaces::Dimension,
            api::dto::spaces::CreateDimensionRequest,
            api::dto::spaces::SpaceRef,
            api::dto::spaces::Space,
            api::dto::spaces::SpacesResponse,
            api::dto::spaces::CreateSpaceRequest,
            api::dto::spaces::UpdateSpaceRequest,
            api::dto::spaces::SpaceRemoval,
            api::dto::spaces::BatchCreateSpaceItem,
            api::dto::spaces::BatchCreateSpacesRequest,
            api::dto::spaces::BatchCreateSpacesResponse,
            api::dto::spaces::Handoff,
            api::dto::spaces::Rollup,
            api::dto::spaces::SpaceRow,
            api::dto::spaces::RollupResponse,
            api::dto::spaces::GroupRow,
            api::dto::spaces::GroupsResponse,
            api::dto::spaces::AttentionItem,
            api::dto::spaces::StartType,
            api::dto::spaces::Start,
            api::dto::spaces::OwnerRef,
            api::dto::spaces::LastRunSummary,
            api::dto::spaces::WorkflowSummary,
            api::dto::spaces::ConnectionSummary,
            api::dto::spaces::ConnectionOverviewData,
            api::dto::spaces::WorkflowStepSummary,
            api::dto::spaces::WorkflowOverviewData,
            api::dto::spaces::SpaceOverview,
            api::dto::ai_usage::TokenUsageTotalsDto,
            api::dto::ai_usage::ModelUsageBreakdownDto,
            api::dto::ai_usage::WorkflowUsageBreakdownDto,
            api::dto::ai_usage::AiUsageRollupResponse,
            api::metadata::LlmModelInfo,
            api::metadata::LlmModelsCatalogResponse,
            api::metadata::LlmModelsErrorResponse,
            api::dto::onboarding::StarterTemplateDto,
            api::dto::onboarding::StarterTemplatesResponse,
            api::dto::people::MemberRole,
            api::dto::people::Member,
            api::dto::people::People,
            api::dto::people::Invitation,
            api::dto::people::InviteRequest,
            api::dto::people::InviteResponse,
            api::dto::people::SkippedInvite,
            api::dto::people::SkippedReason,
            api::dto::people::SetRoleRequest,
            api::dto::people::AcceptInvitationRequest,
            api::dto::people::AcceptedInvitation,
            api::dto::people::PlainErrorResponse,
            api::dto::onboarding::HelpArea,
            api::dto::onboarding::Structure,
            api::dto::onboarding::AiTool,
            api::dto::onboarding::AiToolStatus,
            api::dto::onboarding::SetupCompany,
            api::dto::onboarding::SetupCompanyPatch,
            api::dto::onboarding::SetupState,
            api::dto::onboarding::SetupPatch,
            api::dto::onboarding::SuggestedDimension,
            api::dto::onboarding::OrganisationSuggestion,
            api::dto::onboarding::CreateOrganisationDimension,
            api::dto::onboarding::CreateOrganisationRequest,
            api::dto::onboarding::CreateOrganisationResponse,
            api::dto::onboarding::AiToolState,
            api::dto::onboarding::SetAiToolRequest,
            api::dto::onboarding::GettingStartedKey,
            api::dto::onboarding::GettingStartedItemState,
            api::dto::onboarding::GettingStartedItem,
            api::dto::onboarding::GettingStarted,
            api::dto::onboarding::StartSource,
            api::dto::onboarding::Suggestion,
            api::dto::onboarding::SuggestionsResponse,
            api::dto::live::SetTopicsRequest,
            api::dto::live::TopicsResponse,
            // Blobs & Storage DTOs
            api::services::blob_host::BlobUploadInitRequest,
            api::services::blob_host::BlobUploadInitResponse,
            api::services::blob_host::BlobPreviewUrlResponse,
            api::services::blob_host::TenantBlobConfigDto,
            crate::engine::BlobUploadWritten,
            runtara_dsl::blob_ref::BlobRef,
            // Access & Health DTOs
            HealthResponse,
            ReadinessResponse,
            PermissionsMatrixResponse,
            MeResponse,
            MyTenantsResponse,
            crate::members::MyTenant,
        )
    ),
    tags(
        (name = "executions-controller", description = "Execution history and listing API endpoints"),
        (name = "workflow-controller", description = "Workflow management API endpoints"),
        (name = "steps-controller", description = "Step type discovery API endpoints"),
        (name = "agents-controller", description = "Agent discovery API endpoints"),
        (name = "workflow-step-type-api", description = "Workflow step type metadata endpoints"),
        (name = "connections-controller", description = "Connection management API endpoints (credentials never exposed in responses)"),
        (name = "oauth-callback", description = "Public OAuth2 provider callback endpoint (no JWT)"),
        (name = "Invocation Triggers", description = "Invocation trigger management API endpoints"),
        (name = "Event Capture", description = "Fast HTTP event capture API endpoints"),
        (name = "blobs-controller", description = "Blob upload, metadata, preview, and storage configuration API endpoints"),
        (name = "workspace-controller", description = "Workspace settings and identity API endpoints"),
        (name = "spaces-controller", description = "Spaces, dimensions, cuts, rollups, and table auto-grouping API endpoints"),
        (name = "people-controller", description = "Workspace members, roles and invitations API endpoints"),
        (name = "onboarding-controller", description = "Workspace onboarding and AI tool setup API endpoints"),
        (name = "live-controller", description = "Live SSE stream and client topic subscriptions API endpoints"),
        (name = "metadata", description = "Static runtime metadata endpoints")
    ),
    info(
        title = "Runtara API",
        version = "1",
        description = "API for managing workflow definitions with versioning support",
    )
)]
pub struct ApiDoc;

/// Application state shared across all handlers
/// What the API's own routes are answered from. Nothing here reaches a
/// connection's credentials or a run: what a handler needs of those, it asks
/// of `engine`.
#[derive(Clone)]
struct AppState {
    pool: PgPool,
    valkey_conn: Option<redis::aio::ConnectionManager>,
    engine: Arc<dyn crate::engine::Engine>,
    agent_catalog: Arc<runtara_dsl::agent_meta::AgentCatalog>,
    events: product_events::ProductEventSink,
    live_bus: Arc<crate::valkey::live_bus::LiveEventBus>,
    shutdown: crate::shutdown::ShutdownSignal,
    auth_caps: crate::auth::AuthCapabilities,
}

impl axum::extract::FromRef<AppState> for crate::auth::AuthCapabilities {
    fn from_ref(state: &AppState) -> Self {
        state.auth_caps
    }
}

impl axum::extract::FromRef<AppState> for crate::shutdown::ShutdownSignal {
    fn from_ref(state: &AppState) -> Self {
        state.shutdown.clone()
    }
}

impl axum::extract::FromRef<AppState> for Arc<crate::valkey::live_bus::LiveEventBus> {
    fn from_ref(state: &AppState) -> Self {
        state.live_bus.clone()
    }
}

impl axum::extract::FromRef<AppState> for Arc<dyn crate::engine::Engine> {
    fn from_ref(state: &AppState) -> Self {
        state.engine.clone()
    }
}

impl axum::extract::FromRef<AppState> for PgPool {
    fn from_ref(state: &AppState) -> PgPool {
        state.pool.clone()
    }
}

impl axum::extract::FromRef<AppState> for Arc<runtara_dsl::agent_meta::AgentCatalog> {
    fn from_ref(state: &AppState) -> Arc<runtara_dsl::agent_meta::AgentCatalog> {
        state.agent_catalog.clone()
    }
}

impl axum::extract::FromRef<AppState> for product_events::ProductEventSink {
    fn from_ref(state: &AppState) -> product_events::ProductEventSink {
        state.events.clone()
    }
}

impl axum::extract::FromRef<AppState> for Option<redis::aio::ConnectionManager> {
    fn from_ref(state: &AppState) -> Option<redis::aio::ConnectionManager> {
        state.valkey_conn.clone()
    }
}

/// What the routes the engine serves are answered from: the engine's own
/// holdings, which the API's routes are given none of.
#[derive(Clone)]
struct ServedState {
    pool: PgPool,
    /// Trigger stream publisher for async executions (None if Valkey not configured)
    trigger_stream: Option<Arc<api::repositories::trigger_stream::TriggerStreamPublisher>>,
    /// Valkey connection manager for session queue operations (None if Valkey not configured)
    valkey_conn: Option<redis::aio::ConnectionManager>,
    /// Connections facade for unified connection operations
    connections: Arc<runtara_connections::ConnectionsFacade>,
    /// What code that takes requests may ask of the engine, and all it is
    /// given of it: the state holds neither the runtime client nor the
    /// execution engine, so a handler cannot take them.
    engine: Arc<dyn crate::engine::Engine>,
    /// Metadata service for agent listings — pre-built with the component
    /// dispatcher so component-backed agents override the legacy registry.
    /// Shared snapshot of every agent the runtime can route to. Validators
    /// consume this instead of `runtara_connections::registry` so the
    /// server-side view matches what the dispatcher actually loaded.
    agent_catalog: Arc<runtara_dsl::agent_meta::AgentCatalog>,
    /// Non-blocking sink for product-analytics events. Handlers `emit` onto it; a
    /// background drain batches the events and ships them to Valkey for smo-management's
    /// per-tenant consumer to persist into its `product_events` table.
    events: product_events::ProductEventSink,
    live_bus: Arc<crate::valkey::live_bus::LiveEventBus>,
}

impl axum::extract::FromRef<ServedState> for Arc<crate::valkey::live_bus::LiveEventBus> {
    fn from_ref(state: &ServedState) -> Self {
        state.live_bus.clone()
    }
}

impl axum::extract::FromRef<ServedState> for Arc<dyn crate::engine::Engine> {
    fn from_ref(state: &ServedState) -> Self {
        state.engine.clone()
    }
}

// Implement FromRef to allow extracting PgPool from ServedState
impl axum::extract::FromRef<ServedState> for PgPool {
    fn from_ref(state: &ServedState) -> PgPool {
        state.pool.clone()
    }
}

// Implement FromRef to allow extracting the agent catalog from ServedState.
impl axum::extract::FromRef<ServedState> for Arc<runtara_dsl::agent_meta::AgentCatalog> {
    fn from_ref(state: &ServedState) -> Arc<runtara_dsl::agent_meta::AgentCatalog> {
        state.agent_catalog.clone()
    }
}

// Implement FromRef to allow extracting the product-event sink from ServedState.
impl axum::extract::FromRef<ServedState> for product_events::ProductEventSink {
    fn from_ref(state: &ServedState) -> product_events::ProductEventSink {
        state.events.clone()
    }
}

// Implement FromRef to allow extracting runtime_client from ServedState
// Implement FromRef to allow extracting trigger_stream from ServedState
impl axum::extract::FromRef<ServedState>
    for Option<Arc<api::repositories::trigger_stream::TriggerStreamPublisher>>
{
    fn from_ref(
        state: &ServedState,
    ) -> Option<Arc<api::repositories::trigger_stream::TriggerStreamPublisher>> {
        state.trigger_stream.clone()
    }
}

// Implement FromRef to allow extracting valkey_conn from ServedState
impl axum::extract::FromRef<ServedState> for Option<redis::aio::ConnectionManager> {
    fn from_ref(state: &ServedState) -> Option<redis::aio::ConnectionManager> {
        state.valkey_conn.clone()
    }
}

// Implement FromRef to allow extracting connections facade from ServedState
impl axum::extract::FromRef<ServedState> for Arc<runtara_connections::ConnectionsFacade> {
    fn from_ref(state: &ServedState) -> Arc<runtara_connections::ConnectionsFacade> {
        state.connections.clone()
    }
}

// The engine checks a webhook against the trigger's connection, read as it is.
impl axum::extract::FromRef<ServedState>
    for Arc<dyn api::services::webhook_verification::WebhookCheck>
{
    fn from_ref(state: &ServedState) -> Self {
        Arc::new(api::services::webhook_verification::ByConnection(
            state.connections.clone(),
        ))
    }
}

#[derive(Serialize, utoipa::ToSchema)]
struct HealthResponse {
    status: String,
    version: String,
    commit: String,
}

#[derive(Serialize, utoipa::ToSchema)]
struct ReadinessResponse {
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
struct PermissionsMatrixResponse {
    version: u32,
    roles: Vec<String>,
    permissions: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
}

#[derive(Serialize, utoipa::ToSchema)]
struct MeResponse {
    org_id: String,
    user_id: String,
    email: Option<String>,
    name: Option<String>,
    role: Option<String>,
    scope: String,
    permissions: std::collections::BTreeMap<String, String>,
    auth_provider: String,
    invitations_supported: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
struct MyTenantsResponse {
    tenants: Vec<crate::members::MyTenant>,
}

/// Liveness. Public and unauthenticated, so it must not describe how the
/// deployment is configured.
#[utoipa::path(
    get,
    path = "/health",
    responses((status = 200, description = "Service is healthy", body = HealthResponse)),
    tag = "metadata"
)]
async fn health_handler() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "healthy".to_string(),
        version: crate::release_version::version().to_string(),
        commit: env!("BUILD_COMMIT").to_string(),
    })
}

/// Readiness, as distinct from liveness: can this process actually validate the tokens it is
/// about to be presented?
///
/// `/health` answers "the port is open", which stays true while the JWKS cache is empty and
/// every authenticated request is being rejected — a server that looks healthy to anything
/// probing it while serving nothing. This endpoint separates the two, so a monitor can tell
/// the difference. Unauthenticated by construction: it lives on the public router, and a probe
/// that needed a valid token could never report that tokens cannot be validated.
#[utoipa::path(
    get,
    path = "/ready",
    responses(
        (status = 200, description = "Service is ready", body = ReadinessResponse),
        (status = 503, description = "Service is not ready", body = ReadinessResponse)
    ),
    tag = "metadata"
)]
async fn readiness_handler(providers: auth::AuthProviders) -> impl axum::response::IntoResponse {
    if providers.is_ready().await {
        (
            axum::http::StatusCode::OK,
            Json(ReadinessResponse {
                status: "ready".to_string(),
                reason: None,
                detail: None,
            }),
        )
    } else {
        (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(ReadinessResponse {
                status: "not_ready".to_string(),
                reason: Some("jwks_cache_empty".to_string()),
                detail: Some(
                    "no signing keys loaded; every token will be rejected until a refresh succeeds"
                        .to_string(),
                ),
            }),
        )
    }
}

/// The static role → permission map runtara enforces, as JSON. Unauthenticated and
/// tenant-independent, so a console renders exactly what runtara enforces (see `docs/users.md`).
#[utoipa::path(
    get,
    path = "/api/runtime/permissions",
    responses((status = 200, description = "Static role-to-permission matrix", body = PermissionsMatrixResponse)),
    tag = "workspace-controller"
)]
async fn permissions_handler() -> Json<serde_json::Value> {
    Json(crate::authz::permission_map_json())
}

/// The authenticated caller's identity + effective permissions for this tenant.
///
/// The role is read from the tenant's members (attached to [`AuthContext`] by the auth
/// middleware) — **never** from the token, which doesn't carry it.
/// `permissions` lists only what the caller may do (its role's non-`Deny` grants), with the
/// access level (`allow`/`own`) so the SPA can show/hide controls. In `local`/`trust_proxy`
/// modes the caller acts as Owner, minus `user_management:access`: without an identity
/// provider there are no people to manage.
///
/// A scoped API key reports the *intersection* of its role's grants and its scope, so what
/// `/me` advertises is what the credential can actually do rather than what its issuing user
/// could. `scope` is echoed alongside so a client can tell a narrowed key from a demoted user.
/// See `docs/users.md`.
#[utoipa::path(
    get,
    path = "/api/runtime/me",
    responses((status = 200, description = "Authenticated caller identity and effective permissions", body = MeResponse)),
    tag = "workspace-controller"
)]
async fn me_handler(
    auth_caps: crate::auth::AuthCapabilities,
    axum::Extension(auth): axum::Extension<crate::auth::AuthContext>,
) -> Json<serde_json::Value> {
    let permissions = match auth.role {
        Some(role) => {
            // `local` and `trust_proxy` authenticate outside runtara (or not at all) and
            // report `Unauthenticated`; only real JWT/API-key callers can reach the
            // user-management surface behind the gateway.
            let self_hosted = auth.auth_method == crate::auth::AuthMethod::Unauthenticated;
            let mut m = serde_json::Map::new();
            for (perm, access) in crate::authz::grants(role) {
                if self_hosted && *perm == crate::authz::Permission::UserManagementAccess {
                    continue;
                }
                // The gate would refuse these anyway; hiding them keeps the SPA's controls and
                // the enforcement in agreement for a scoped key. The method argument is inert
                // here — it only decides ungated routes, and every permission is `Some`.
                if !auth
                    .api_key_scope
                    .permits(Some(*perm), &axum::http::Method::POST)
                {
                    continue;
                }
                if !matches!(access, crate::authz::Access::Deny) {
                    m.insert(
                        perm.as_str().to_string(),
                        serde_json::to_value(access).expect("Access serializes to a string"),
                    );
                }
            }
            serde_json::Value::Object(m)
        }
        None => serde_json::Value::Object(serde_json::Map::new()),
    };

    Json(serde_json::json!({
        "org_id": auth.org_id,
        "user_id": auth.user_id,
        "email": auth.email,
        "name": auth.name,
        "role": auth.role.map(|r| r.as_str()),
        "scope": auth.api_key_scope.as_str(),
        "permissions": permissions,
        "auth_provider": auth_caps.kind.as_str(),
        "invitations_supported": auth_caps.invitations_supported,
    }))
}

/// The tenants the caller may act in, with their name and role in each: their memberships,
/// read by the engine. The console picks and switches tenants by this. Without an identity
/// provider a caller has one tenant, the one it authenticated for.
#[utoipa::path(
    get,
    path = "/api/runtime/me/tenants",
    responses(
        (status = 200, description = "Tenants the caller belongs to", body = MyTenantsResponse),
        (status = 503, description = "Membership unavailable", body = serde_json::Value)
    ),
    tag = "workspace-controller"
)]
async fn my_tenants_handler(
    auth_state: crate::auth::AuthState,
    engine: Arc<dyn crate::engine::Engine>,
    auth: crate::auth::AuthContext,
) -> axum::response::Response {
    use axum::response::IntoResponse;

    match api::services::my_tenants::of_caller(&auth_state, engine.as_ref(), auth).await {
        Ok(tenants) => Json(serde_json::json!({ "tenants": tenants })).into_response(),
        Err(api::services::my_tenants::MembershipUnavailable) => (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": "Membership unavailable" })),
        )
            .into_response(),
    }
}

/// Maximum request body size for tenant-scoped API routes.
///
/// File inputs (workflow `file` fields, CSV imports) travel as base64-encoded
/// JSON. The UI caps a raw upload at 50 MB (`MAX_FILE_SIZE_BYTES`); base64
/// inflates that by ~4/3 to ~67 MB, and the JSON envelope adds a little more.
/// Axum's default body limit is only 2 MB, so a file-input workflow execution
/// or CSV import larger than ~1.5 MB was rejected with 413 before the handler
/// ran (SYN-457), even though the product intends to accept ~50 MB files.
/// 96 MB leaves headroom above the base64-encoded size of a 50 MB file.
pub(crate) const TENANT_REQUEST_BODY_LIMIT_BYTES: usize = 96 * 1024 * 1024;

/// What the API's routes are built from. None of it is the engine's but the
/// interface to it.
struct ApiParts {
    pool: PgPool,
    engine: Arc<dyn crate::engine::Engine>,
    /// Intake, where it is a process of its own: what anyone may send is
    /// handed to it and not to the engine.
    intake: Option<Arc<dyn crate::engine::Engine>>,
    /// Whether the engine is another process. It receives nothing anyone may
    /// send, so without intake such an API has nowhere to hand that.
    engine_is_elsewhere: bool,
    agent_catalog: Arc<runtara_dsl::agent_meta::AgentCatalog>,
    events: product_events::ProductEventSink,
    valkey_conn: Option<redis::aio::ConnectionManager>,
    auth_state: auth::AuthState,
    mcp_auth_state: auth::AuthState,
    auth_providers: auth::AuthProviders,
    oidc_cache: Arc<api::handlers::oidc_discovery::OidcDiscoveryCache>,
    mcp_session_store: Option<Arc<dyn SessionStore>>,
    tenant_id: Option<String>,
    live_bus: Arc<crate::valkey::live_bus::LiveEventBus>,
    shutdown: crate::shutdown::ShutdownSignal,
}

/// Everything the public listener answers: the API's own routes, the routes
/// that hand the engine what it serves, and MCP.
fn api_app(parts: ApiParts) -> Router {
    let ApiParts {
        pool,
        engine: engine_api,
        intake,
        engine_is_elsewhere,
        agent_catalog,
        events: product_event_sink,
        valkey_conn,
        auth_state,
        mcp_auth_state,
        auth_providers,
        oidc_cache,
        mcp_session_store,
        tenant_id,
        live_bus,
        shutdown,
    } = parts;

    // CORS — configured via CORS_ALLOWED_ORIGINS env var.
    // Supports: "*" (any origin), comma-separated origins, or defaults to localhost for dev.
    let cors = middleware::cors::build_cors_layer();

    // API key management, merged into tenant_routes below so it picks up
    // the same JWT auth layer and AppState.
    let api_keys_router: Router<AppState> = Router::new()
        .route(
            "/api/runtime/api-keys",
            post(api::handlers::api_keys::create_api_key)
                .get(api::handlers::api_keys::list_api_keys),
        )
        .route(
            "/api/runtime/api-keys/{id}",
            delete(api::handlers::api_keys::revoke_api_key),
        )
        .route(
            "/api/runtime/api-keys/users/{user_id}/revoke",
            post(api::handlers::api_keys::revoke_user_keys),
        );

    // Create router for tenant-scoped endpoints (requires JWT authentication)
    let tenant_routes = Router::new()
        // Execution listing endpoint
        .route(
            "/api/runtime/executions",
            get(api::handlers::executions::list_all_executions_handler),
        )
        .route(
            "/api/runtime/operations/views",
            get(api::handlers::operations::list_operation_views)
                .post(api::handlers::operations::create_operation_view),
        )
        .route(
            "/api/runtime/operations/views/{id}",
            put(api::handlers::operations::update_operation_view)
                .delete(api::handlers::operations::delete_operation_view),
        )
        .route(
            "/api/runtime/operations/processes",
            get(api::handlers::operations::operation_processes),
        )
        .route(
            "/api/runtime/operations/queues",
            get(api::handlers::operations::operation_queues),
        )
        .route(
            "/api/runtime/operations/requests/query",
            post(api::handlers::operations::query_operation_requests),
        )
        .route(
            "/api/runtime/operations/requests/submit-batch",
            post(api::handlers::operations::submit_operation_requests_batch),
        )
        .route(
            "/api/runtime/operations/requests/{requestId}",
            get(api::handlers::operations::get_operation_request),
        )
        .route(
            "/api/runtime/executions/query",
            post(api::handlers::executions::query_executions_handler),
        )
        .route(
            "/api/runtime/executions/summary",
            post(api::handlers::executions::execution_summary_handler),
        )
        .route(
            "/api/runtime/search",
            get(api::handlers::executions::search_handler),
        )
        .route(
            "/api/runtime/runs/query",
            post(api::handlers::run_query::run_query_handler),
        )
        .route(
            "/api/runtime/runs/state",
            get(api::handlers::run_query::run_state_handler),
        )
        .route(
            "/api/runtime/runs/remove",
            post(api::handlers::run_query::run_remove_handler),
        )
        // Workflow endpoints (refactored - using 3-layer architecture)
        .route(
            "/api/runtime/workflows/create",
            post(api::handlers::workflows::create_workflow_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/update",
            post(api::handlers::workflows::update_workflow_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/versions/{version}/graph",
            put(api::handlers::workflows::patch_version_graph_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/source",
            get(api::handlers::workflow_source::read_workflow_source_handler)
                .put(api::handlers::workflow_source::save_workflow_source_handler),
        )
        .route(
            "/api/runtime/workflows/source/search",
            get(api::handlers::workflow_source::search_workflow_source_handler),
        )
        .route(
            "/api/runtime/workflows/dry-run/prepare",
            post(api::handlers::dry_run::dry_run_prepare_handler),
        )
        .route(
            "/api/runtime/workflows/dry-run",
            post(api::handlers::dry_run::dry_run_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/slug",
            put(api::handlers::workflows::update_workflow_slug_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/publish-agent",
            post(api::handlers::workflows::publish_workflow_agent_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/unpublish-agent",
            post(api::handlers::workflows::unpublish_workflow_agent_handler),
        )
        .route(
            "/api/runtime/workflows",
            get(api::handlers::workflows::list_workflows_handler),
        )
        .route(
            "/api/runtime/workflows/{id}",
            get(api::handlers::workflows::get_workflow_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/overview",
            get(api::handlers::workflows::get_workflow_overview_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/versions",
            get(api::handlers::workflows::list_workflow_versions_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/versions/{version}/compile",
            post(api::handlers::workflows::compile_workflow_handler)
                .route_layer(from_fn(crate::tenant_quota::limit_compilations)),
        )
        .route(
            "/api/runtime/workflows/{id}/versions/{version}/compilation-progress",
            get(api::handlers::workflows::compilation_progress_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/execute",
            post(api::handlers::workflows::execute_workflow_handler),
        )
        .route(
            "/api/runtime/events/http-sync/{workflow_id}",
            post(api::handlers::workflows_sync::run_workflow_sync_for_caller)
                .get(api::handlers::workflows_sync::run_workflow_sync_for_caller)
                .put(api::handlers::workflows_sync::run_workflow_sync_for_caller)
                .delete(api::handlers::workflows_sync::run_workflow_sync_for_caller)
                .patch(api::handlers::workflows_sync::run_workflow_sync_for_caller),
        )
        .route(
            "/api/runtime/workflows/{id}/instances",
            get(api::handlers::workflows::list_instances_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/instances/{instanceId}",
            get(api::handlers::workflows::get_instance_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/instances/{instanceId}/checkpoints",
            get(api::handlers::workflows::list_instance_checkpoints_handler),
        )
        .route(
            "/api/runtime/workflows/instances/{instanceId}",
            get(api::handlers::workflows::get_execution_metrics_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/delete",
            post(api::handlers::workflows::delete_workflow_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/clone",
            post(api::handlers::workflows::clone_workflow_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/versions/{versionNumber}/set-current",
            post(api::handlers::workflows::set_current_version_handler),
        )
        .route(
            "/api/runtime/workflows/instances/{instanceId}/stop",
            post(api::handlers::workflows::stop_instance_handler),
        )
        .route(
            "/api/runtime/workflows/instances/{instanceId}/pause",
            post(api::handlers::workflows::pause_instance_handler),
        )
        .route(
            "/api/runtime/workflows/instances/{instanceId}/resume",
            post(api::handlers::workflows::resume_instance_handler),
        )
        .route(
            "/api/runtime/workflows/instances/{instanceId}/upgrade/check",
            post(api::handlers::workflows::check_upgrade_handler),
        )
        .route(
            "/api/runtime/workflows/instances/{instanceId}/upgrade",
            post(api::handlers::workflows::apply_upgrade_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/upgrade-runs",
            post(api::handlers::workflows::start_run_upgrades_handler)
                .get(api::handlers::workflows::list_run_upgrades_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/upgradable-runs",
            get(api::handlers::workflows::upgradable_runs_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/upgrade-runs/{jobId}",
            get(api::handlers::workflows::get_run_upgrades_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/upgrade-runs/{jobId}/cancel",
            post(api::handlers::workflows::cancel_run_upgrades_handler),
        )
        .route(
            "/api/runtime/workflows/instances/{instanceId}/replay",
            post(api::handlers::workflows::replay_instance_handler),
        )
        .route(
            "/api/runtime/workflows/instances/{instanceId}/retry",
            post(api::handlers::workflows::retry_instance_handler),
        )
        .route(
            "/api/runtime/workflows/graph/validate",
            post(api::handlers::workflows::validate_graph_handler),
        )
        // Step Events endpoint (raw events)
        .route(
            "/api/runtime/workflows/{workflowId}/instances/{instanceId}/step-events",
            get(api::handlers::step_events::get_step_events),
        )
        // Step Summaries endpoint (paired step records)
        .route(
            "/api/runtime/workflows/{workflowId}/instances/{instanceId}/steps",
            get(api::handlers::step_summaries::get_step_summaries),
        )
        // Scope ancestors endpoint (for hierarchical step execution call stack)
        .route(
            "/api/runtime/workflows/{workflowId}/instances/{instanceId}/scopes/{scopeId}/ancestors",
            get(api::handlers::step_events::get_scope_ancestors),
        )
        // Pending human input endpoint (the open requests of waits for a signal)
        .route(
            "/api/runtime/workflows/{workflowId}/instances/{instanceId}/pending-input",
            get(api::handlers::step_events::get_pending_input),
        )
        // Workflow runtime actions (generic action surface; currently backed by signals)
        .route(
            "/api/runtime/workflows/{workflowId}/actions",
            get(api::handlers::step_events::list_workflow_open_actions),
        )
        .route(
            "/api/runtime/workflows/{workflowId}/instances/{instanceId}/actions",
            get(api::handlers::step_events::list_workflow_instance_open_actions),
        )
        .route(
            "/api/runtime/workflows/{workflowId}/instances/{instanceId}/actions/{actionId}/submit",
            post(api::handlers::step_events::submit_workflow_action),
        )
        // Signal delivery endpoint (submit human input to a waiting run)
        .route(
            "/api/runtime/signals/{instanceId}",
            post(api::handlers::step_events::submit_signal),
        )
        // Dependency tracking endpoints
        .route(
            "/api/runtime/workflows/{id}/dependencies",
            get(api::handlers::workflows::get_workflow_dependencies_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/dependents",
            get(api::handlers::workflows::get_workflow_dependents_handler),
        )
        // Version-aware schema endpoint (reads from execution_graph)
        .route(
            "/api/runtime/workflows/{id}/versions/{version}/schemas",
            get(api::handlers::workflows::get_version_schemas_handler),
        )
        // Folder management endpoints
        .route(
            "/api/runtime/workflows/folders",
            get(api::handlers::workflows::list_folders_handler),
        )
        .route(
            "/api/runtime/workflows/folders/rename",
            put(api::handlers::workflows::rename_folder_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/move",
            put(api::handlers::workflows::move_workflow_handler),
        )
        .route(
            "/api/runtime/workflows/{id}/placement",
            patch(api::handlers::workflows::update_workflow_placement_handler),
        )
        // NOTE: Connection CRUD, OAuth authorize, and type discovery routes are now
        // served by runtara-connections crate — see connections_tenant_routes below.
        // Triggers are served by the engine: see `triggers_served` below.
        // API Key management endpoints — defined in `api_keys_router` above and merged below.
        // Agents: what there are and what each can do is asked of the engine,
        // which loaded them, and so is running one on request.
        .route(
            "/api/runtime/agents",
            get(api::handlers::operators::list_agents_handler),
        )
        .route(
            "/api/runtime/agents/{name}",
            get(api::handlers::operators::get_agent_handler),
        )
        .route(
            "/api/runtime/agents/{name}/capabilities",
            get(api::handlers::operators::list_agent_capabilities_handler),
        )
        .route(
            "/api/runtime/agents/{name}/capabilities/{capability_id}",
            get(api::handlers::operators::get_capability_handler),
        )
        .route(
            "/api/runtime/capabilities/search",
            get(api::handlers::operators::search_capabilities_handler),
        )
        .route(
            "/api/runtime/capabilities/schemas",
            post(api::handlers::operators::capability_schemas_handler),
        )
        .route(
            "/api/runtime/_internal/components/status",
            get(api::handlers::operators::components_status_handler),
        )
        .route(
            "/api/runtime/agents/{name}/capabilities/{capability_id}/test",
            post(api::handlers::agent_testing::test_agent_handler),
        )
        .route(
            "/api/runtime/repl/eval",
            post(api::handlers::repl::eval_repl_handler),
        )
        // Metadata endpoints
        .route(
            "/api/runtime/metadata/llm-models",
            get(api::metadata::get_llm_models_handler),
        )
        .route(
            "/api/runtime/templates",
            get(api::handlers::onboarding::list_templates_handler),
        )
        // Workspace, spaces, dimensions & people
        .route(
            "/api/runtime/workspace",
            get(api::handlers::workspace::get_workspace)
                .patch(api::handlers::workspace::update_workspace),
        )
        .route(
            "/api/runtime/workspace/limits",
            get(api::handlers::workspace::get_workspace_limits),
        )
        .route(
            "/api/runtime/workspace/oauth-apps",
            get(api::handlers::workspace::get_platform_oauth_apps),
        )
        .route(
            "/api/runtime/me/preferences",
            get(api::handlers::workspace::get_user_preferences)
                .patch(api::handlers::workspace::update_user_preferences),
        )
        .route(
            "/api/runtime/workspace/blob-storage",
            get(api::handlers::blobs::get_tenant_blob_config_handler)
                .put(api::handlers::blobs::put_tenant_blob_config_handler),
        )
        // BlobRef direct upload, metadata & preview token endpoints
        .route(
            "/api/runtime/blobs/upload-init",
            post(api::handlers::blobs::init_blob_upload_handler),
        )
        .route(
            "/api/runtime/blobs/{blobId}/commit",
            post(api::handlers::blobs::commit_blob_upload_handler),
        )
        .route(
            "/api/runtime/blobs/{blobId}/meta",
            get(api::handlers::blobs::get_blob_meta_handler),
        )
        .route(
            "/api/runtime/blobs/{blobId}/preview-url",
            get(api::handlers::blobs::get_blob_preview_url_handler),
        )
        .route(
            "/api/runtime/spaces",
            get(api::handlers::spaces::list_spaces).post(api::handlers::spaces::create_space),
        )
        .route(
            "/api/runtime/spaces/{spaceId}",
            patch(api::handlers::spaces::update_space).delete(api::handlers::spaces::delete_space),
        )
        .route(
            "/api/runtime/dimensions",
            post(api::handlers::spaces::create_dimension),
        )
        .route(
            "/api/runtime/spaces:batch",
            post(api::handlers::spaces::batch_create_spaces),
        )
        .route(
            "/api/runtime/spaces/{spaceId}/overview",
            get(api::handlers::spaces::get_space_overview),
        )
        .route(
            "/api/runtime/spaces/{spaceId}/rollup",
            get(api::handlers::spaces::get_space_rollup),
        )
        .route(
            "/api/runtime/spaces/{spaceId}/groups",
            get(api::handlers::spaces::get_space_groups),
        )
        .route(
            "/api/runtime/spaces/{spaceId}/ai-usage",
            get(api::handlers::ai_usage::get_space_ai_usage),
        )
        .route(
            "/api/runtime/people",
            get(api::handlers::people::get_people),
        )
        .route(
            "/api/runtime/people/invitations",
            post(api::handlers::people::create_invitations),
        )
        .route(
            "/api/runtime/people/invitations/{id}",
            delete(api::handlers::people::delete_invitation),
        )
        .route(
            "/api/runtime/people/invitations/{id}/renew",
            post(api::handlers::people::renew_invitation),
        )
        .route(
            "/api/runtime/people/leave",
            post(api::handlers::people::leave_workspace),
        )
        .route(
            "/api/runtime/people/{userId}",
            patch(api::handlers::people::set_member_role)
                .delete(api::handlers::people::remove_member),
        )
        .merge(api_keys_router)
        .with_state(AppState {
            pool: pool.clone(),
            valkey_conn: valkey_conn.clone(),
            engine: engine_api.clone(),
            agent_catalog: agent_catalog.clone(),
            events: product_event_sink.clone(),
            live_bus: live_bus.clone(),
            shutdown: shutdown.clone(),
            auth_caps: auth_state.provider.capabilities(),
        })
        // Emit 12-digit zero-padded Live-Cursor on non-SSE 2xx GET responses inside
        // tenant scope (inside authenticate so tenant_scope::current() is active).
        .route_layer(from_fn_with_state(
            live_bus.clone(),
            crate::middleware::live_cursor::live_cursor_middleware_with_bus,
        ))
        // Enforce the per-route role permission map (no-op unless membership is Required).
        // Inside auth so AuthContext (role) and the matched route are populated when it runs.
        .route_layer(from_fn(crate::middleware::authorization::authorize()))
        // Apply JWT authentication middleware to all tenant-scoped routes
        .route_layer(from_fn_with_state(
            auth_state.clone(),
            crate::middleware::auth::authenticate,
        ))
        // Raise the body limit above Axum's 2 MB default so base64-encoded
        // file inputs (workflow `file` fields) are not rejected with 413
        // (SYN-457). See TENANT_REQUEST_BODY_LIMIT_BYTES.
        .layer(DefaultBodyLimit::max(TENANT_REQUEST_BODY_LIMIT_BYTES));

    let onboarding_routes = Router::new()
        .route(
            "/api/onboarding/setup",
            get(api::handlers::onboarding::get_setup).patch(api::handlers::onboarding::patch_setup),
        )
        .route(
            "/api/onboarding/setup/finish",
            post(api::handlers::onboarding::finish_setup),
        )
        .route(
            "/api/onboarding/setup/skip",
            post(api::handlers::onboarding::skip_setup),
        )
        .route(
            "/api/onboarding/structures/{structure}/suggestion",
            get(api::handlers::onboarding::get_organisation_suggestion),
        )
        .route(
            "/api/onboarding/organisation",
            post(api::handlers::onboarding::create_organisation),
        )
        .route(
            "/api/onboarding/ai-tool",
            get(api::handlers::onboarding::get_ai_tool).put(api::handlers::onboarding::put_ai_tool),
        )
        .route(
            "/api/onboarding/getting-started",
            get(api::handlers::onboarding::get_getting_started),
        )
        .route(
            "/api/onboarding/getting-started/dismiss",
            post(api::handlers::onboarding::dismiss_getting_started),
        )
        .route(
            "/api/onboarding/suggestions",
            get(api::handlers::onboarding::get_suggestions),
        )
        .with_state(AppState {
            pool: pool.clone(),
            valkey_conn: valkey_conn.clone(),
            engine: engine_api.clone(),
            agent_catalog: agent_catalog.clone(),
            events: product_event_sink.clone(),
            live_bus: live_bus.clone(),
            shutdown: shutdown.clone(),
            auth_caps: auth_state.provider.capabilities(),
        })
        .route_layer(from_fn_with_state(
            live_bus.clone(),
            crate::middleware::live_cursor::live_cursor_middleware_with_bus,
        ))
        .route_layer(from_fn(crate::middleware::authorization::authorize()))
        .route_layer(from_fn_with_state(
            auth_state.clone(),
            crate::middleware::auth::authenticate,
        ))
        .layer(DefaultBodyLimit::max(TENANT_REQUEST_BODY_LIMIT_BYTES));

    // Streaming blob upload route: explicitly disables Axum's 96 MiB body
    // limit so large documents stream directly to the engine under explicit
    // per-file and per-tenant streaming byte caps.
    let blob_stream_routes = Router::new()
        .route(
            "/api/runtime/blobs/{blobId}/content",
            put(api::handlers::blobs::upload_blob_content_handler),
        )
        .with_state(AppState {
            pool: pool.clone(),
            valkey_conn: valkey_conn.clone(),
            engine: engine_api.clone(),
            agent_catalog: agent_catalog.clone(),
            events: product_event_sink.clone(),
            live_bus: live_bus.clone(),
            shutdown: shutdown.clone(),
            auth_caps: auth_state.provider.capabilities(),
        })
        .route_layer(from_fn(crate::middleware::authorization::authorize()))
        .route_layer(from_fn_with_state(
            auth_state.clone(),
            crate::middleware::auth::authenticate,
        ))
        .layer(DefaultBodyLimit::disable());

    // Safe separate-origin preview endpoint (`RUNTARA_BLOB_PREVIEW_ORIGIN`):
    // authenticated strictly via engine-signed HMAC capability tokens, no cookies.
    let blob_preview_routes = Router::new()
        .route(
            "/blobs/preview/{token}",
            get(api::handlers::blobs::preview_blob_handler),
        )
        .with_state(AppState {
            pool: pool.clone(),
            valkey_conn: valkey_conn.clone(),
            engine: engine_api.clone(),
            agent_catalog: agent_catalog.clone(),
            events: product_event_sink.clone(),
            live_bus: live_bus.clone(),
            shutdown: shutdown.clone(),
            auth_caps: auth_state.provider.capabilities(),
        });

    let live_routes = Router::new()
        .route(
            "/api/live/stream",
            get(api::handlers::live::get_live_stream),
        )
        .route(
            "/api/live/clients/{clientId}/topics",
            put(api::handlers::live::put_client_topics),
        )
        .with_state(AppState {
            pool: pool.clone(),
            valkey_conn: valkey_conn.clone(),
            engine: engine_api.clone(),
            agent_catalog: agent_catalog.clone(),
            events: product_event_sink.clone(),
            live_bus: live_bus.clone(),
            shutdown: shutdown.clone(),
            auth_caps: auth_state.provider.capabilities(),
        })
        .route_layer(from_fn_with_state(
            live_bus.clone(),
            crate::middleware::live_cursor::live_cursor_middleware_with_bus,
        ))
        .route_layer(from_fn(crate::middleware::authorization::authorize()))
        .route_layer(from_fn_with_state(
            auth_state.clone(),
            crate::middleware::auth::authenticate,
        ));

    let trigger_routes = Router::new()
        .nest(
            "/api/runtime/triggers",
            crate::engine::forwarded(engine_api.clone(), crate::engine::Served::Triggers),
        )
        .layer(from_fn_with_state(
            live_bus.clone(),
            crate::middleware::live_cursor::live_cursor_middleware_with_bus,
        ))
        .layer(from_fn_with_state(
            auth_state.clone(),
            crate::middleware::auth::authenticate,
        ));

    // Whatever under `/api/runtime` is not one of the API's own routes.
    let connections_tenant_routes = Router::new()
        .nest(
            "/api/runtime",
            crate::engine::forwarded(engine_api.clone(), crate::engine::Served::Connections),
        )
        .layer(from_fn_with_state(
            live_bus.clone(),
            crate::middleware::live_cursor::live_cursor_middleware_with_bus,
        ))
        .layer(from_fn_with_state(
            auth_state.clone(),
            crate::middleware::auth::authenticate,
        ));

    // Create router for public/global endpoints (no tenant auth required)
    let readiness_providers = auth_providers.clone();

    let public_routes = Router::new()
        .route("/health", get(health_handler))
        .route(
            "/ready",
            get(move || {
                let providers = readiness_providers.clone();
                async move { readiness_handler(providers).await }
            }),
        )
        // Unauthenticated: the permission map is static and the same for every tenant.
        .route("/api/runtime/permissions", get(permissions_handler));

    // What anyone may send (a webhook, a provider's redirect) goes to
    // intake, where it is a process of its own, or is received here where
    // the engine is this process. An engine in a process of its own receives
    // none of it, so an API in front of one with no intake has nowhere to
    // hand it, and says so.
    let receives_anyone: Option<Arc<dyn crate::engine::Engine>> = intake
        .clone()
        .or_else(|| (!engine_is_elsewhere).then(|| engine_api.clone()));
    let for_anyone = |part: crate::engine::Served| match &receives_anyone {
        Some(receiver) => crate::engine::forwarded(receiver.clone(), part),
        None => Router::new().fallback(|| async {
            (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                axum::Json(serde_json::json!({
                    "error": "NO_INTAKE",
                    "message": "this deployment has no intake to receive what anyone may \
                                send (RUNTARA_INTAKE_URL, docs/roles.md)",
                })),
            )
        }),
    };
    // Only trigger-based HTTP webhooks (`/api/runtime/events/http/{trigger_id}/{action}`)
    // are unauthenticated public ingest routes. Synchronous workflow execution
    // (`/api/runtime/events/http-sync/{workflow_id}`) is mounted on `tenant_routes`
    // above, requiring caller authentication and `workflow:execute`.
    let event_routes = Router::new().nest(
        "/api/runtime/events/http",
        for_anyone(crate::engine::Served::Events),
    );

    // Build internal router for MCP in-process calls (no network hop).
    // MCP tools pre-inject AuthContext into extensions, so auth middleware
    // detects it and skips JWT validation.
    //
    // The connections routes must be nested under `/api/runtime` here exactly
    // as they are in `public_app` below — otherwise MCP connection-discovery
    // tools (list_connections, list_integrations, get_integration) 404 because
    // their `/api/runtime/connections*` targets exist only on the public app.
    //
    // `/api/runtime/events/http-sync/{workflow_id}` (called by MCP's
    // `execute_workflow_sync` tool and by external authenticated callers) is on
    // `tenant_routes`, so both `internal_router` and `public_app` enforce
    // `authenticate` + `authorize()` (`WorkflowExecute`) and dispatch through
    // `Engine::run_sync`.
    let _ = shutdown;
    let internal_router = Router::new()
        .merge(tenant_routes.clone())
        .merge(onboarding_routes.clone())
        .merge(connections_tenant_routes.clone())
        .merge(trigger_routes.clone())
        .merge(public_routes.clone());

    // Build MCP (Model Context Protocol) router with JWT authentication.
    // Uses .layer() (not .route_layer()) because the MCP transport is a
    // fallback_service, which route_layer would skip.
    let mcp_router = mcp::create_mcp_router(
        pool.clone(),
        engine_api.clone(),
        tenant_id.clone(),
        internal_router,
        config::mcp_allowed_hosts().to_vec(),
        mcp_session_store,
        mcp::server::McpCallers {
            auth_state: mcp_auth_state.clone(),
            live_bus: live_bus.clone(),
        },
    )
    .layer(from_fn_with_state(
        (pool.clone(), live_bus.clone()),
        mcp_ai_tool_hook,
    ))
    // Innermost, after auth: MCP session state is kept under the caller's
    // tenant (see `mcp::scope_session_tenant`).
    .layer(from_fn(crate::mcp::scope_session_tenant))
    .layer(from_fn_with_state(
        mcp_auth_state,
        crate::middleware::auth::authenticate_mcp,
    ));

    let oauth_callback_routes = Router::new().nest(
        "/api/oauth",
        for_anyone(crate::engine::Served::OAuthCallbacks),
    );

    // =========================================================================
    // Public API server — accessible externally / via API gateway
    // =========================================================================
    // OIDC discovery routes (public, no auth) — serves OAuth/OIDC metadata for MCP clients
    let oidc_routes = Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            get(api::handlers::oidc_discovery::oauth_protected_resource_handler),
        )
        // RFC 9728 §3.1: the metadata of `/mcp`, the resource that names no
        // tenant.
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(api::handlers::oidc_discovery::oauth_protected_resource_handler),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp/{tenant}",
            get(api::handlers::oidc_discovery::oauth_protected_resource_tenant_handler),
        )
        .route(
            "/.well-known/openid-configuration",
            get(api::handlers::oidc_discovery::openid_configuration_handler),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(api::handlers::oidc_discovery::openid_configuration_handler),
        )
        .with_state(oidc_cache);

    // `/me` — authenticated identity/role view for the SPA. Only the auth middleware
    // (which attaches AuthContext incl. the Valkey role); no per-resource authorization
    // gate, since every authenticated caller may read their own identity.
    let me_auth_caps = auth_state.provider.capabilities();
    let me_routes = Router::new()
        .route(
            "/api/runtime/me",
            get(move |auth: axum::Extension<crate::auth::AuthContext>| {
                me_handler(me_auth_caps, auth)
            }),
        )
        .route_layer(from_fn_with_state(
            auth_state.clone(),
            crate::middleware::auth::authenticate,
        ));

    // Accepting an invitation: the caller is not a member of the tenant yet,
    // so membership is skipped, but the request must still resolve to a served
    // tenant (via `{tenant}` in the path or primary `TENANT_ID`).
    let invitation_accept_routes = Router::new()
        .route(
            "/api/runtime/invitations/accept",
            post({
                let engine = engine_api.clone();
                move |auth: axum::Extension<crate::auth::AuthContext>,
                      body: Json<crate::api::dto::people::AcceptInvitationRequest>| {
                    api::handlers::people::accept_invitation(engine.clone(), auth, body)
                }
            }),
        )
        .route_layer(from_fn_with_state(
            auth_state.clone(),
            crate::middleware::auth::authenticate_for_tenant_join,
        ));

    // `/me/tenants` — where the caller may act across all served tenants.
    // Authenticated without a tenant or membership check: it checks every served
    // tenant itself.
    let my_tenants_routes = Router::new()
        .route(
            "/api/runtime/me/tenants",
            get({
                let auth_state = auth_state.clone();
                let engine = engine_api.clone();
                move |axum::Extension(auth): axum::Extension<crate::auth::AuthContext>| {
                    my_tenants_handler(auth_state.clone(), engine.clone(), auth)
                }
            }),
        )
        .route_layer(from_fn_with_state(
            auth_state.clone(),
            crate::middleware::auth::authenticate_identity,
        ));

    let public_app = Router::new()
        .merge(tenant_routes)
        .merge(blob_stream_routes)
        .merge(blob_preview_routes)
        .merge(onboarding_routes)
        .merge(live_routes)
        .merge(connections_tenant_routes)
        .merge(trigger_routes)
        .merge(oauth_callback_routes)
        .merge(me_routes)
        .merge(invitation_accept_routes)
        .merge(my_tenants_routes)
        .merge(public_routes)
        .merge(event_routes)
        .merge(oidc_routes)
        .nest("/mcp", mcp_router);

    // Only expose OpenAPI docs when explicitly enabled (disabled in production)
    let public_app = if std::env::var("ENABLE_OPENAPI_DOCS").is_ok() {
        public_app.route(
            "/api/runtime/openapi/docs.json",
            get(|| async { Json(ApiDoc::openapi()) }),
        )
    } else {
        public_app
    };

    let public_app =
        attach_optional_ui_dir(public_app, std::env::var("RUNTARA_UI_DIR").ok().as_deref());

    public_app
        .layer(from_fn(
            middleware::security_headers::security_headers_middleware,
        ))
        .layer(cors)
        .layer(TraceLayer::new_for_http())
        .layer(from_fn(middleware::http_metrics::http_metrics_middleware))
        // Outermost: credential headers (including any custom OAUTH2_TOKEN_HEADER)
        // are marked sensitive before any layer or handler can log them.
        .layer(middleware::sensitive_headers::layer_with(
            auth_providers.sensitive_headers(),
        ))
}

const STUDIO_UI_CSP: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self' https:; frame-src 'self' https:; worker-src 'self' blob:; frame-ancestors 'none'; base-uri 'self'; object-src 'none'";
const STUDIO_SILENT_CALLBACK_CSP: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self' https:; frame-src 'self' https:; worker-src 'self' blob:; frame-ancestors 'self'; base-uri 'self'; object-src 'none'";

fn attach_optional_ui_dir(router: Router, ui_dir: Option<&str>) -> Router {
    let Some(dir) = ui_dir.map(str::trim).filter(|s| !s.is_empty()) else {
        return router;
    };
    let ui_path = std::path::PathBuf::from(dir);
    if !ui_path.is_dir() {
        tracing::warn!(ui_dir = %ui_path.display(), "RUNTARA_UI_DIR does not exist or is not a directory; skipping static UI serving");
        return router;
    }
    tracing::info!(ui_dir = %ui_path.display(), "Serving opt-in static UI bundle");
    router.fallback(move |req: axum::extract::Request| {
        let ui_path = ui_path.clone();
        async move { serve_ui_fallback(ui_path, req).await }
    })
}

async fn serve_ui_fallback(
    ui_dir: std::path::PathBuf,
    req: axum::extract::Request,
) -> axum::response::Response {
    use axum::http::{
        HeaderValue, Method, StatusCode,
        header::{CONTENT_SECURITY_POLICY, HeaderName},
    };
    use axum::response::IntoResponse;
    use tower::ServiceExt;
    use tower_http::services::{ServeDir, ServeFile};

    const X_FRAME_OPTIONS: HeaderName = HeaderName::from_static("x-frame-options");

    let path = req.uri().path();
    if path == "/api"
        || path.starts_with("/api/")
        || path == "/mcp"
        || path.starts_with("/mcp/")
        || path == "/health"
        || path == "/ready"
        || path.starts_with("/.well-known/")
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    if req.method() != Method::GET && req.method() != Method::HEAD {
        return StatusCode::NOT_FOUND.into_response();
    }

    let is_immutable_asset = path.starts_with("/_app/");
    let is_silent_callback = path == "/silent-callback.html";
    let response = if is_immutable_asset {
        ServeDir::new(&ui_dir)
            .oneshot(req)
            .await
            .map(|r| r.map(axum::body::Body::new))
    } else {
        let index_file = ui_dir.join("index.html");
        ServeDir::new(&ui_dir)
            .fallback(ServeFile::new(index_file))
            .oneshot(req)
            .await
            .map(|r| r.map(axum::body::Body::new))
    };

    match response {
        Ok(mut resp) => {
            if resp.status() != StatusCode::NOT_FOUND {
                let (csp, x_frame_options) = if is_silent_callback {
                    (STUDIO_SILENT_CALLBACK_CSP, "SAMEORIGIN")
                } else {
                    (STUDIO_UI_CSP, "DENY")
                };
                resp.headers_mut()
                    .insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(csp));
                resp.headers_mut()
                    .insert(X_FRAME_OPTIONS, HeaderValue::from_static(x_frame_options));
            }
            resp
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn mcp_ai_tool_hook(
    axum::extract::State((pool, live_bus)): axum::extract::State<(
        PgPool,
        Arc<crate::valkey::live_bus::LiveEventBus>,
    )>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    // Only a connection fixed to one tenant connects that tenant: one that
    // names its workspace per call connects each as it is called
    // (`SmoMcpServer::call_tool`).
    let tenant_id = match request.extensions().get::<crate::mcp::McpTenancy>() {
        Some(crate::mcp::McpTenancy::Fixed(tenant)) => Some(tenant.clone()),
        _ => None,
    };
    let response = next.run(request).await;
    if response.status().is_success()
        && let Some(tenant_id) = tenant_id
    {
        notify_ai_tool_connected(pool, &live_bus, &tenant_id).await;
    }
    response
}

/// Record that an AI tool reached `tenant_id` over MCP, and tell its console
/// the first time.
pub(crate) async fn notify_ai_tool_connected(
    pool: PgPool,
    live_bus: &crate::valkey::live_bus::LiveEventBus,
    tenant_id: &str,
) {
    let onboarding = crate::api::services::onboarding::OnboardingService::new(
        crate::api::repositories::spaces::SpaceRepository::new(pool),
    );
    if let Ok((true, state)) = onboarding.notify_mcp_connected(tenant_id).await {
        crate::api::services::live_events::publish_ai_tool_connected(live_bus, tenant_id, state)
            .await;
    }
}

/// What every role's start-up establishes first: configuration, telemetry,
/// who authenticates callers, and the shared Valkey connection.
struct Common {
    tenant_id: Option<String>,
    execution_timeout_policy: runtara_environment::execution_timeout::ExecutionTimeoutPolicy,
    root_span: tracing::Span,
    auth_providers: auth::AuthProviders,
    auth_kind: auth::provider::AuthProviderKind,
    oidc_cache: Arc<api::handlers::oidc_discovery::OidcDiscoveryCache>,
    redis_manager: Option<redis::aio::ConnectionManager>,
    auth_state: auth::AuthState,
    mcp_auth_state: auth::AuthState,
    mcp_session_store: Option<Arc<dyn SessionStore>>,
}

async fn common_start(pool: &PgPool) -> Result<Common, Box<dyn std::error::Error>> {
    // Load all env-derived configuration up front; fails fast on missing/invalid.
    let server_config = config::Config::from_env()?;
    // The tenants to serve, from the server database (`runtara-server
    // tenants`): read now, and followed as they change once the limits are.
    crate::tenants::install(pool, server_config.tenant_id.as_deref()).await?;

    // Initialize OpenTelemetry with Datadog integration
    // Must be called BEFORE any tracing macros are used
    observability::init_telemetry()?;

    // The agent catalog is now sourced from the component dispatcher's
    // `<agent>.meta.json` sidecars at boot — the bundle-emit step generates
    // those from the macro derives, so any inconsistency surfaces at build
    // time. The boot-time `validate_agent_metadata_or_panic()` checked
    // self-consistency of the compile-time aggregator in `runtara-connections`,
    // which is now vestigial; the check is removed.
    match &server_config.tenant_id {
        Some(primary) => println!("✓ Configured for tenant: {primary}"),
        None => println!(
            "✓ Configured for multi-tenant mode (no primary tenant; serving {} tenant(s))",
            config::served_tenants().len()
        ),
    }
    println!("✓ Direct workflow compiler: direct-only");
    println!(
        "Max concurrent executions: {} (CPU cores: {})",
        server_config.max_concurrent_executions,
        num_cpus::get()
    );

    // Get version for logging context
    let version = crate::release_version::version();
    let commit = env!("BUILD_COMMIT");

    let tenant_id = server_config.tenant_id.clone();
    let execution_timeout_policy = server_config.execution_timeout_policy;
    config::init(server_config);

    // Create a root span with global context that will be included in all logs
    let root_span = tracing::info_span!(
        "runtime",
        tenant_id = tenant_id.as_deref().unwrap_or("multi-tenant"),
        version = %version,
        commit = %commit,
        service = "runtara-server"
    );
    let _guard = root_span.clone().entered();

    // Each served tenant's limits, from its row (`runtara-server tenants
    // set`) or the server's defaults (`RUNTARA_DEFAULT_*`), kept as they
    // change, with the served tenants, by one listener on the table.
    if let Err(error) = crate::limits::install(pool).await {
        eprintln!("❌ Configuration error: {error}");
        std::process::exit(1);
    }
    crate::tenants::follow(pool.clone());
    for tenant in config::served_tenants().iter() {
        let limits = crate::limits::for_tenant(tenant);
        let settings: Vec<String> = limits
            .settings()
            .into_iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect();
        tracing::info!(tenant_id = %tenant, limits = %settings.join(" "), "tenant limits");
    }

    // Validate Redis configuration (required for checkpoints)
    if let Err(e) = config::validate_checkpoint_config() {
        eprintln!("❌ Configuration error: {}", e);
        eprintln!("   Redis/Valkey is required for checkpoint storage.");
        eprintln!("   Please set VALKEY_HOST environment variable.");
        std::process::exit(1);
    }
    println!("✓ Redis configuration validated");

    // Build the auth providers selected by AUTH_PROVIDER (default: oidc).
    let auth_providers = auth::AuthProviders::from_env(tenant_id.clone()).await;
    println!(
        "✓ Auth provider: {} (API + MCP)",
        auth_providers.kind.as_str()
    );

    // Read the OIDC issuer for the OIDC discovery cache. In non-oidc modes we still
    // expose the `.well-known/*` endpoints when an issuer is configured, so MCP clients
    // that rely on upstream discovery keep working; if unset we fall back to the
    // configured tenant's public base URL.
    let oidc_issuer = std::env::var("OAUTH2_ISSUER").unwrap_or_else(|_| {
        std::env::var("PUBLIC_BASE_URL").unwrap_or_else(|_| "http://localhost".to_string())
    });
    let oidc_cache = Arc::new(api::handlers::oidc_discovery::OidcDiscoveryCache::new(
        oidc_issuer,
    ));
    println!("✓ OIDC discovery cache initialized");

    println!("✓ Database connected successfully");

    let auth_kind = auth_providers.kind;

    // Build the single, process-wide Valkey/Redis connection manager. Every
    // subsystem that needs Redis — connections facade rate limiting, trigger
    // stream publisher, compilation worker, cron scheduler, MCP/handler
    // utility calls — clones this manager instead of opening its own TCP
    // connection per call.
    let redis_url = crate::valkey::build_redis_url();
    let redis_manager: Option<redis::aio::ConnectionManager> = match redis_url {
        Some(url) => match crate::valkey::init_shared_manager(&url).await {
            Ok(m) => {
                println!("✓ Shared Valkey connection manager initialized");
                Some(m)
            }
            Err(e) => {
                if config::mcp_session_store() == config::McpSessionStore::Valkey {
                    eprintln!(
                        "❌ Configuration error: failed to initialize shared Valkey connection manager: {}",
                        e
                    );
                    eprintln!(
                        "   RUNTARA_MCP_SESSION_STORE=valkey requires a working Valkey connection."
                    );
                    std::process::exit(1);
                }
                eprintln!(
                    "⚠ Failed to initialize shared Valkey connection manager: {}",
                    e
                );
                None
            }
        },
        None => {
            if config::mcp_session_store() == config::McpSessionStore::Valkey {
                eprintln!(
                    "❌ Configuration error: RUNTARA_MCP_SESSION_STORE=valkey requires VALKEY_HOST."
                );
                std::process::exit(1);
            }
            None
        }
    };

    // Per-tenant rate limits share their buckets through Valkey.
    if let Some(manager) = redis_manager.clone() {
        crate::tenant_quota::install(manager.clone());
        crate::tenant_status::install(manager);
    }
    // Per-tenant Valkey membership enforcement policy. Built here, after the
    // shared manager, so the policy default can see whether Valkey is actually configured.
    // The auth middleware consumes both; they ride on AuthState.
    // Publish to the process-wide accessor so handler-level ownership checks see the same
    // policy the route gate enforces.

    let auth_state = auth::AuthState {
        door: auth::presented::Door::Api,
        provider: auth_providers.api.clone(),
        pool: pool.clone(),
        valkey: redis_manager.clone(),
    };
    let mcp_auth_state = auth::AuthState {
        door: auth::presented::Door::Mcp,
        provider: auth_providers.mcp.clone(),
        pool: pool.clone(),
        valkey: redis_manager.clone(),
    };

    let mcp_session_store: Option<Arc<dyn SessionStore>> = match config::mcp_session_store() {
        config::McpSessionStore::Local => {
            println!("✓ MCP session recovery store: local");
            None
        }
        config::McpSessionStore::Valkey => {
            let Some(manager) = redis_manager.clone() else {
                eprintln!(
                    "❌ Configuration error: RUNTARA_MCP_SESSION_STORE=valkey requires a shared Valkey connection manager."
                );
                std::process::exit(1);
            };
            println!(
                "✓ MCP session recovery store: valkey (ttl={}s)",
                config::mcp_session_ttl_seconds()
            );
            Some(Arc::new(mcp::ValkeyMcpSessionStore::new(
                manager,
                tenant_id.clone(),
                config::mcp_session_ttl_seconds(),
            )))
        }
    };

    drop(_guard);
    let _ = (version, commit);
    Ok(Common {
        tenant_id,
        execution_timeout_policy,
        root_span,
        auth_providers,
        auth_kind,
        oidc_cache,
        redis_manager,
        auth_state,
        mcp_auth_state,
        mcp_session_store,
    })
}

/// Starts what a server process runs for itself, whatever its role: a watch
/// on its database pool, the drain of the product events it emits, and its
/// heartbeat in the log.
fn start_own_work(
    workers: &crate::roles::Workers,
    own: crate::roles::Role,
    shutdown_coordinator: &Arc<crate::shutdown::ShutdownCoordinator>,
    pool: &PgPool,
    redis_manager: Option<redis::aio::ConnectionManager>,
    product_event_rx: tokio::sync::mpsc::Receiver<product_events::ProductEvent>,
    product_events_config: product_events::ProductEventConfig,
) {
    // Spawn background task to warn when pool usage is high
    let pool_monitor = pool.clone();
    workers.detached(own, "database pool monitor", async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(5));
        loop {
            interval.tick().await;
            let size = pool_monitor.size();
            let idle = pool_monitor.num_idle();
            let active = size as usize - idle;
            let usage_pct = if size > 0 {
                (active * 100) / size as usize
            } else {
                0
            };
            if usage_pct >= 75 {
                tracing::warn!(
                    pool_size = size,
                    pool_idle = idle,
                    pool_active = active,
                    usage_pct,
                    "Database pool under pressure"
                );
            }
        }
    });

    // Product-analytics pipeline: spawn the single drain (consumer) now that the shutdown
    // signal exists. The channel + sink were built earlier (so the sink could be injected
    // into the connections crate); the drain owns `product_event_rx` and ships batches to
    // Valkey (`XADD`) for smo-management's per-tenant consumer to persist. `XADD` is
    // non-blocking, so the drain reuses the shared connection manager rather than needing a
    // dedicated one. Retention now lives in smo-management, next to the table it sweeps.
    match redis_manager {
        Some(manager) => {
            let drain = product_events::ProductEventDrain::new(
                manager,
                product_event_rx,
                product_events_config,
                shutdown_coordinator.signal(),
            );
            workers.intake(
                own,
                "product events drain",
                shutdown_coordinator,
                drain.run(),
            );
        }
        None => {
            println!(
                "⚠ Valkey not configured, skipping product events drain; \
                 emitted events will fill the in-memory channel and then be dropped"
            );
        }
    }

    // Spawn heartbeat task for log pipeline monitoring
    workers.detached(own, "heartbeat log", async {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(3600)); // 1 hour
        loop {
            interval.tick().await;
            tracing::info!(heartbeat = true, "ping");
        }
    });
}

/// Binds the public listener and serves `public_app` on it until the
/// shutdown flag is set.
async fn serve_public(
    public_app: Router,
    auth_kind: auth::provider::AuthProviderKind,
    shutdown_signal: crate::shutdown::ShutdownSignal,
) -> Result<(), Box<dyn std::error::Error>> {
    // Get port/host from environment variables or use defaults
    let port = std::env::var("SERVER_PORT")
        .unwrap_or_else(|_| "7001".to_string())
        .parse::<u16>()
        .unwrap_or(7001);
    let host = std::env::var("SERVER_HOST").unwrap_or_else(|_| "0.0.0.0".to_string());
    let public_addr = format!("{}:{}", host, port);

    // Safety: refuse to boot in a non-OIDC provider mode on a non-loopback public bind.
    // Matches the valkey validation pattern above: print the error and exit with a
    // non-zero status so container orchestrators and systemd surface a clean failure.
    if let Err(msg) = crate::bind::enforce_loopback_for_unauthenticated(auth_kind, &host) {
        eprintln!("❌ Configuration error: {msg}");
        std::process::exit(1);
    }

    // Cap concurrent TCP connections so a slow-loris attack or a connection
    // storm can't exhaust file descriptors and take the whole server down.
    // Configurable via MAX_CONNECTIONS; see `conn_limit`.
    let max_connections = crate::conn_limit::max_connections_from_env();

    // Start public API server
    let public_listener = crate::conn_limit::LimitedListener::new(
        tokio::net::TcpListener::bind(&public_addr).await?,
        max_connections,
    );
    tracing::info!(
        port = port,
        address = %public_addr,
        max_connections = max_connections,
        "Public API server started"
    );

    // Ready banner with a clickable UI link. Printed to stdout (not via
    // tracing) so it shows regardless of RUST_LOG — the first thing a local
    // or `docker compose up` user looks for once the listeners are bound.
    {
        // Wildcard / loopback binds aren't useful as clickable links; show
        // localhost instead so the printed URL is something you can open.
        let shown_host = if host == "0.0.0.0" || host == "::" || crate::bind::is_loopback(&host) {
            "localhost"
        } else {
            host.as_str()
        };
        let origin = format!("http://{shown_host}:{port}");
        println!(
            "\n  Runtara {} is ready.\n",
            crate::release_version::version()
        );
        println!("    API:     {origin}");
        println!("    Health:  {origin}/health\n");
    }

    // The public API server stops accepting as soon as SIGTERM flips
    // `shutdown_signal` (no new external intake). Running guests don't call
    // this listener: they reach the workflow API over the run channel, and
    // the embedded core stays up until the drain below finishes.
    const PUBLIC_HTTP_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
    let public_shutdown = shutdown_signal.clone();
    // A served tenant's path segment is stripped before routing (see
    // `middleware::tenant_path`), so it wraps the finished router. The tenant
    // it names scopes the request's database work, authenticated or not.
    let public_app = public_app.layer(from_fn(
        crate::middleware::tenant_path::scope_requested_tenant,
    ));
    let public_app = tower::Layer::layer(
        &tower::util::MapRequestLayer::new(
            crate::middleware::tenant_path::strip_tenant_segment::<axum::body::Body>,
        ),
        public_app,
    );
    let public_server = std::future::IntoFuture::into_future(
        axum::serve(
            public_listener,
            axum::ServiceExt::<axum::extract::Request>::into_make_service(public_app),
        )
        .with_graceful_shutdown(async move { public_shutdown.wait().await }),
    );
    tokio::pin!(public_server);

    tokio::select! {
        res = &mut public_server => {
            if let Err(e) = res {
                tracing::error!(error = %e, "Public API server error");
            }
        }
        _ = shutdown_signal.wait() => {
            match tokio::time::timeout(PUBLIC_HTTP_DRAIN_TIMEOUT, public_server.as_mut()).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    tracing::error!(error = %e, "Public API server error");
                }
                Err(_) => {
                    tracing::warn!(
                        timeout_secs = PUBLIC_HTTP_DRAIN_TIMEOUT.as_secs(),
                        "Public API server did not finish draining HTTP connections within timeout; continuing shutdown"
                    );
                }
            }
        }
    }
    Ok(())
}

/// How a host composes the server beyond its environment configuration.
#[derive(Default, Clone)]
pub struct ServerOptions {
    /// Builds the workflow runner; `None` is the executors that register
    /// over the run channel (`RUNTARA_EXECUTOR_TLS_DIR`,
    /// `RUNTARA_RUN_CHANNEL_ENDPOINT`, ...), without which the server does
    /// not start. No workflow runs in the server's process either way.
    pub runner_factory: Option<runtara_environment::runner::RunnerFactory>,
    /// Where workflow artifacts are kept; `None` keeps them as files under
    /// `<DATA_DIR>/artifacts`.
    pub artifacts: Option<Arc<dyn runtara_environment::artifacts::ArtifactStore>>,
}

pub async fn start(pool: PgPool) -> Result<(), Box<dyn std::error::Error>> {
    start_with(pool, ServerOptions::default()).await
}

/// `RUNTARA_ARTIFACT_STORE_URL`, when set: where artifacts live instead of
/// `<DATA_DIR>/artifacts`.
fn artifact_store_url() -> Option<String> {
    std::env::var("RUNTARA_ARTIFACT_STORE_URL")
        .ok()
        .map(|url| url.trim().to_owned())
        .filter(|url| !url.is_empty())
}

/// The store URL without any userinfo or query, for the boot log.
fn redact_store_url(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(mut parsed) => {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.set_query(None);
            parsed.to_string()
        }
        Err(_) => "<unparseable URL>".to_owned(),
    }
}

/// [`start`], composed with `options`.
pub async fn start_with(
    pool: PgPool,
    options: ServerOptions,
) -> Result<(), Box<dyn std::error::Error>> {
    // Starting, and every worker started here, is the platform's own work:
    // it reaches every tenant's rows, and says so. A worker for one tenant
    // enters that tenant's scope; a request starts in none.
    let roles = match crate::roles::Roles::from_env() {
        Ok(roles) => roles,
        Err(msg) => {
            eprintln!("❌ Configuration error: {msg}");
            std::process::exit(1);
        }
    };
    if roles.runs(crate::roles::Role::Engine) {
        runtara_store_postgres::tenant_scope::system(start_as_platform(pool, options, roles)).await
    } else if roles.runs(crate::roles::Role::Intake) {
        // Intake is not the platform: it looks across no tenants, and each
        // request it receives enters the scope of the tenant it is for.
        start_as_intake(pool).await
    } else {
        runtara_store_postgres::tenant_scope::system(start_as_api(pool)).await
    }
}

/// What intake's routes are built from: the server database, what queues a
/// run and asks the engine to run one, and what checks a webhook from its
/// trigger. No connection, no runtime.
#[derive(Clone)]
struct IntakeState {
    pool: PgPool,
    engine: Arc<dyn crate::engine::Engine>,
    check: Arc<dyn api::services::webhook_verification::WebhookCheck>,
}

impl axum::extract::FromRef<IntakeState> for PgPool {
    fn from_ref(state: &IntakeState) -> PgPool {
        state.pool.clone()
    }
}

impl axum::extract::FromRef<IntakeState> for Arc<dyn crate::engine::Engine> {
    fn from_ref(state: &IntakeState) -> Self {
        state.engine.clone()
    }
}

impl axum::extract::FromRef<IntakeState>
    for Arc<dyn api::services::webhook_verification::WebhookCheck>
{
    fn from_ref(state: &IntakeState) -> Self {
        state.check.clone()
    }
}

/// A trigger's HTTP events: what anyone may send. The same route whether
/// the engine serves it or intake does.
fn event_routes<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
    PgPool: axum::extract::FromRef<S>,
    Arc<dyn crate::engine::Engine>: axum::extract::FromRef<S>,
    Arc<dyn api::services::webhook_verification::WebhookCheck>: axum::extract::FromRef<S>,
{
    let event = api::handlers::events::capture_http_event;
    Router::new().route(
        "/api/runtime/events/http/{trigger_id}/{action}",
        post(event).get(event).put(event).delete(event).patch(event),
    )
}

/// Starts the intake role alone: it receives what anyone may send, checks
/// it, and queues the run it asks for. It holds no runtime database and no
/// key, is given the way to neither, and asks seal only whether a signature
/// is good. See docs/splitting-the-engine.md.
/// Registers the connection types of the release in `dir` (a components
/// directory): those its agents declare, and those it declares whole. For a
/// command that needs them and starts no server (`oauth-apps put`).
/// Registers the connection types a release declares whole
/// ([`runtara_connections::declared`]).
fn register_declared_types(
    types: Vec<runtara_component_host::agent_metadata::DeclaredTypeFile>,
) -> Result<usize, String> {
    runtara_connections::declared::register(
        types
            .into_iter()
            .map(|file| runtara_connections::declared::Registration {
                declaration: file.declaration,
                component: file.component,
            })
            .collect(),
    )
}

async fn start_as_intake(pool: PgPool) -> Result<(), Box<dyn std::error::Error>> {
    use crate::roles::Role;
    let workers = crate::roles::Workers::new(crate::roles::Roles::only(Role::Intake));
    let given = crate::roles::given_to_the_intake_role();
    if !given.is_empty() {
        eprintln!(
            "❌ RUNTARA_ROLE=intake was given {}. Intake holds nothing a run is made of: \
             unset {} for this process.",
            given.join(", "),
            if given.len() == 1 { "it" } else { "them" },
        );
        std::process::exit(1);
    }
    if !runtara_connections::sealed::mode::SealMode::from_env().is_ok_and(|mode| mode.is_remote()) {
        eprintln!(
            "❌ RUNTARA_ROLE=intake needs a seal of its own (RUNTARA_SEAL_MODE=unix or mtls, \
             docs/seal.md), as a caller that may only verify: intake holds no key"
        );
        std::process::exit(1);
    }
    let intake_at = match crate::roles::intake_at() {
        Ok(intake_at) => intake_at,
        Err(msg) => {
            eprintln!("❌ Configuration error: {msg}");
            std::process::exit(1);
        }
    };

    let Common {
        root_span,
        redis_manager,
        ..
    } = common_start(&pool).await?;
    let _guard = root_span.enter();

    // A run intake queues is counted where every other is.
    if let Some(manager) = redis_manager
        .clone()
        .filter(|_| config::valkey_admission_enabled())
    {
        // Counting only: the engine seeds the counter from its reservations
        // and reconciles it.
        workers::admission_counter::install_without_seeding(manager);
        println!("✓ Valkey admission counter installed");
    }

    let sealed =
        match runtara_connections::sealed::ready_from_env(pool.clone(), crate::seal_allowances())
            .await
        {
            Ok(sealed) => sealed,
            Err(msg) => {
                eprintln!("❌ Configuration error: {msg}");
                std::process::exit(1);
            }
        };

    let product_events_config = product_events::ProductEventConfig::from_env();
    let (product_event_tx, product_event_rx) =
        tokio::sync::mpsc::channel(product_events_config.channel_capacity());
    let product_event_sink = product_events::ProductEventSink::new(product_event_tx);

    let runner = match crate::engine::remote::RemoteEngine::connect_as_intake(
        &intake_at.engine_url,
        &intake_at.tls_dir,
    ) {
        Ok(runner) => runner,
        Err(msg) => {
            eprintln!(
                "❌ The engine at {} cannot be called: {msg}",
                intake_at.engine_url
            );
            std::process::exit(1);
        }
    };

    // What queues a run: the outbox, with no runtime behind it. What runs a
    // workflow and waits is the engine's, asked for.
    let executions = Arc::new(workers::execution_engine::ExecutionEngine::new(
        pool.clone(),
        Arc::new(api::repositories::workflows::WorkflowRepository::new(
            pool.clone(),
        )),
        None,
        None,
        product_event_sink,
    ));
    let local = Arc::new(
        crate::engine::LocalEngine::new(None, executions, pool.clone()).with_runs_elsewhere(runner),
    );
    let engine: Arc<dyn crate::engine::Engine> = local.clone();
    local.serves(
        crate::engine::Served::Events,
        event_routes()
            .with_state(IntakeState {
                pool: pool.clone(),
                engine,
                check: Arc::new(api::services::webhook_verification::ByTrigger {
                    pool: pool.clone(),
                    sealed,
                }),
            })
            .layer(DefaultBodyLimit::max(
                api::handlers::events::webhook_max_body_bytes(),
            )),
    );

    // A provider's redirect, which finishes an OAuth flow: intake receives it
    // and holds nothing to finish one with (no connection, no key). It hands
    // the engine what was asked, a path and its query, and answers the
    // browser with what the engine says.
    let asks: Arc<dyn crate::engine::Engine> = local.clone();
    local.serves(
        crate::engine::Served::OAuthCallbacks,
        Router::new().fallback(move |request: axum::extract::Request| {
            use axum::http::StatusCode;
            use axum::response::IntoResponse;
            let engine = asks.clone();
            async move {
                if request.method() != axum::http::Method::GET {
                    return StatusCode::METHOD_NOT_ALLOWED.into_response();
                }
                let asked = request
                    .uri()
                    .path_and_query()
                    .map(|asked| asked.as_str().to_owned())
                    .unwrap_or_default();
                if !crate::engine::is_an_oauth_redirect(&asked) {
                    return StatusCode::NOT_FOUND.into_response();
                }
                let cookie = crate::engine::a_browsers_cookie(
                    request
                        .headers()
                        .get(axum::http::header::COOKIE)
                        .and_then(|cookie| cookie.to_str().ok()),
                );
                match engine.finish_oauth_redirect(asked, cookie).await {
                    Ok(back) => back.into_response(),
                    Err(reason) => {
                        tracing::warn!(%reason, "An OAuth redirect was not finished");
                        StatusCode::SERVICE_UNAVAILABLE.into_response()
                    }
                }
            }
        }),
    );

    const SERVES: &[crate::engine::Served] = &[
        crate::engine::Served::Events,
        crate::engine::Served::OAuthCallbacks,
    ];
    if let Some(address) = intake_at.listen {
        let identity = runtara_executor::tls::Identity::load(&intake_at.tls_dir)?;
        let listener = runtara_executor::tls::bind(address).await?;
        let address = listener.local_addr()?;
        tokio::spawn(runtara_executor::tls::serve(
            listener,
            identity.server_config()?,
            crate::engine::remote::API_NAME,
            crate::engine::listener::router_for_intake(local.clone(), SERVES),
        ));
        println!("✓ Intake listening for the API role on {address} (mutual TLS)");
    }

    let shutdown_coordinator = Arc::new(crate::shutdown::ShutdownCoordinator::new(
        config::shutdown_grace(),
    ));
    let shutdown_signal = shutdown_coordinator.signal();
    start_own_work(
        &workers,
        Role::Intake,
        &shutdown_coordinator,
        &pool,
        redis_manager,
        product_event_rx,
        product_events_config,
    );
    workers.log_started();
    let signal_coordinator = shutdown_coordinator.clone();
    let signal_task = tokio::spawn(async move {
        if let Err(e) = wait_for_shutdown_signal().await {
            tracing::error!(error = %e, "Signal handler failed");
        }
        tracing::info!("Shutdown signal received");
        signal_coordinator.request_shutdown();
    });

    if let Some(address) = intake_at.health {
        let listener = tokio::net::TcpListener::bind(address)
            .await
            .map_err(|error| {
                format!("RUNTARA_INTAKE_HEALTH_LISTEN: cannot listen on {address}: {error}")
            })?;
        let health = Router::new().route("/health", get(health_handler));
        tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, health).await {
                tracing::error!(%error, "Intake's health listener stopped");
            }
        });
        println!("✓ Intake health on http://{address}/health");
    }
    // A listener of intake's own for what anyone may send: a deployment
    // routes those paths here at its edge, and none of it passes through the
    // API. Plain HTTP, behind whatever terminates TLS, as the API's is.
    if let Some(address) = intake_at.public {
        let listener = crate::conn_limit::LimitedListener::new(
            tokio::net::TcpListener::bind(address)
                .await
                .map_err(|error| {
                    format!("RUNTARA_INTAKE_PUBLIC_LISTEN: cannot listen on {address}: {error}")
                })?,
            crate::conn_limit::max_connections_from_env(),
        );
        let app = crate::engine::listener::router_for_anyone(local.clone(), SERVES)
            .route("/health", get(health_handler))
            .layer(from_fn(
                middleware::security_headers::security_headers_middleware,
            ))
            .layer(middleware::cors::build_cors_layer())
            .layer(TraceLayer::new_for_http())
            .layer(from_fn(middleware::http_metrics::http_metrics_middleware))
            .layer(middleware::sensitive_headers::layer());
        let stop = shutdown_signal.clone();
        tokio::spawn(async move {
            let served = axum::serve(listener, app.into_make_service())
                .with_graceful_shutdown(async move { stop.wait().await });
            if let Err(error) = served.await {
                tracing::error!(%error, "Intake's public listener stopped");
            }
        });
        println!("✓ Intake listening for anyone on http://{address}");
    }
    println!(
        "\n  Runtara {} intake is ready.\n",
        crate::release_version::version()
    );
    shutdown_signal.clone().wait().await;
    signal_task.abort();
    shutdown_coordinator.drain_intake().await;
    observability::shutdown_telemetry().await;
    Ok(())
}

/// Starts the API role alone: it takes requests, and asks an engine in
/// another process for everything that is the engine's. It holds no runtime
/// database, no key, no way to seal and no component, and is given the way
/// to none of them.
async fn start_as_api(pool: PgPool) -> Result<(), Box<dyn std::error::Error>> {
    use crate::roles::Role;
    let workers = crate::roles::Workers::new(crate::roles::Roles::only(Role::Api));
    let given = crate::roles::given_to_the_api_role();
    if !given.is_empty() {
        eprintln!(
            "❌ RUNTARA_ROLE=api was given {}. The API role holds none of the engine's: \
             unset {} for this process.",
            given.join(", "),
            if given.len() == 1 { "it" } else { "them" },
        );
        std::process::exit(1);
    }
    let engine_at = match crate::roles::engine_at() {
        Ok(engine_at) => engine_at,
        Err(msg) => {
            eprintln!("❌ Configuration error: {msg}");
            std::process::exit(1);
        }
    };

    // What agents there are, read from their descriptions alone. The engine
    // loads the components; this process describes them to whoever edits a
    // workflow, and runs none.
    let Some(components_dir) = std::env::var_os("RUNTARA_AGENT_COMPONENTS_DIR")
        .filter(|dir| !dir.to_string_lossy().trim().is_empty())
        .map(std::path::PathBuf::from)
    else {
        eprintln!(
            "❌ RUNTARA_ROLE=api needs RUNTARA_AGENT_COMPONENTS_DIR: the directory of the \
             runtara_agent_*.meta.json files of the release the engine runs"
        );
        std::process::exit(1);
    };
    let described = match runtara_component_host::agent_metadata::metadata_from_dir(&components_dir)
    {
        Ok(described) if !described.catalog.agents().is_empty() => described,
        Ok(_) => {
            eprintln!(
                "❌ {} holds no runtara_agent_*.meta.json file",
                components_dir.display()
            );
            std::process::exit(1);
        }
        Err(error) => {
            eprintln!("❌ Agents' descriptions could not be read: {error:#}");
            std::process::exit(1);
        }
    };
    let Common {
        tenant_id,
        execution_timeout_policy: _,
        root_span,
        auth_providers,
        auth_kind,
        oidc_cache,
        redis_manager,
        auth_state,
        mcp_auth_state,
        mcp_session_store,
    } = common_start(&pool).await?;
    let _guard = root_span.enter();

    println!(
        "✓ {} agent(s) described from {}",
        described.catalog.agents().len(),
        components_dir.display()
    );
    // Connection types first: the generic http agent's integration list,
    // which `augment_catalog` resolves, takes in the declared ones.
    if let Err(error) = runtara_connections::derived::register(described.declared_connection_types)
    {
        eprintln!("❌ Connection types declared by agents: {error}");
        std::process::exit(1);
    }
    if let Err(error) = register_declared_types(described.connection_types) {
        eprintln!("❌ Connection types of the release: {error}");
        std::process::exit(1);
    }
    let agent_catalog = Arc::new(runtara_connections::extractors::augment_catalog(
        &described.catalog,
    ));

    let product_events_config = product_events::ProductEventConfig::from_env();
    let (product_event_tx, product_event_rx) =
        tokio::sync::mpsc::channel(product_events_config.channel_capacity());
    let product_event_sink = product_events::ProductEventSink::new(product_event_tx);

    let engine =
        match crate::engine::remote::RemoteEngine::connect(&engine_at.url, &engine_at.tls_dir) {
            Ok(engine) => engine,
            Err(msg) => {
                eprintln!("❌ The engine at {} cannot be called: {msg}", engine_at.url);
                std::process::exit(1);
            }
        };
    // The API starts whether or not the engine answers yet: what it is asked
    // that is the engine's says so until it does.
    if engine.learn().await {
        println!("✓ Engine at {} answers", engine_at.url);
    } else {
        println!("⚠ Engine at {} does not answer yet", engine_at.url);
    }
    workers.detached(
        Role::Api,
        "watch on the engine",
        engine.keep_asking_what_it_is(),
    );
    let engine_api: Arc<dyn crate::engine::Engine> = engine;
    // A tenant's published workflow-agents are staged where the engine is.
    workflow_agents::ask_engine_elsewhere(engine_api.clone());
    // Whose an API key is, too: looking across tenants is the engine's.
    crate::middleware::auth::ask_engine_elsewhere(engine_api.clone());

    let shutdown_coordinator = Arc::new(crate::shutdown::ShutdownCoordinator::new(
        config::shutdown_grace(),
    ));
    let shutdown_signal = shutdown_coordinator.signal();
    start_own_work(
        &workers,
        Role::Api,
        &shutdown_coordinator,
        &pool,
        redis_manager.clone(),
        product_event_rx,
        product_events_config,
    );

    // What anyone may send goes to intake, where it is a process of its own
    // (`RUNTARA_INTAKE_URL`), with the certificate the engine is called with.
    let intake: Option<Arc<dyn crate::engine::Engine>> = match crate::roles::intake_url() {
        None => None,
        Some(url) => {
            match crate::engine::remote::RemoteEngine::connect_to_intake(&url, &engine_at.tls_dir) {
                Ok(intake) => {
                    println!("✓ Webhooks are handed to intake at {url}");
                    Some(intake)
                }
                Err(msg) => {
                    eprintln!("❌ Intake at {url} cannot be called: {msg}");
                    std::process::exit(1);
                }
            }
        }
    };
    let live_bus = crate::valkey::live_bus::LiveEventBus::new(redis_manager.clone());
    if redis_manager.is_some()
        && let Some(redis_url) = crate::valkey::build_redis_url()
    {
        live_bus.spawn_served_subscriber(redis_url, shutdown_signal.clone());
    }
    let public_app = api_app(ApiParts {
        pool: pool.clone(),
        engine: engine_api,
        intake,
        engine_is_elsewhere: true,
        agent_catalog,
        events: product_event_sink,
        valkey_conn: redis_manager,
        auth_state,
        mcp_auth_state,
        auth_providers,
        oidc_cache,
        mcp_session_store,
        tenant_id,
        live_bus,
        shutdown: shutdown_signal.clone(),
    });

    workers.log_started();
    let signal_coordinator = shutdown_coordinator.clone();
    let signal_task = runtara_store_postgres::tenant_scope::spawn(async move {
        if let Err(e) = wait_for_shutdown_signal().await {
            tracing::error!(error = %e, "Signal handler failed");
        }
        tracing::info!("Shutdown signal received");
        signal_coordinator.request_shutdown();
    });
    serve_public(public_app, auth_kind, shutdown_signal).await?;
    shutdown_coordinator.request_shutdown();
    signal_task.abort();
    shutdown_coordinator.drain_intake().await;
    observability::shutdown_telemetry().await;
    Ok(())
}

async fn start_as_platform(
    pool: PgPool,
    mut options: ServerOptions,
    roles: crate::roles::Roles,
) -> Result<(), Box<dyn std::error::Error>> {
    // This process runs the engine, and the API too unless another process
    // does. Each piece of background work below is started for the role it
    // belongs to.
    let workers = crate::roles::Workers::new(roles);
    // An engine that is a process of its own does not hold the keys that open
    // connections' secrets either: it is given a seal of its own.
    if !roles.runs(crate::roles::Role::Api)
        && !runtara_connections::sealed::mode::SealMode::from_env()
            .is_ok_and(|mode| mode.is_remote())
    {
        eprintln!(
            "❌ RUNTARA_ROLE=engine needs a seal of its own (RUNTARA_SEAL_MODE=unix or mtls, \
             docs/seal.md): an engine split from its API is not where the keys that open \
             connections' secrets are kept"
        );
        std::process::exit(1);
    }
    // Workflows run on runners, none in this process: the executors that
    // register over the run channel, unless the host supplied a runner of its
    // own. Without the settings that say where runners reach this server it
    // does not start: there is nothing to fall back to.
    if options.runner_factory.is_none() {
        match runtara_runner_executor::from_env().await {
            Ok(factory) => options.runner_factory = Some(factory),
            Err(error) => {
                eprintln!(
                    "❌ No runner to place work on: {error}.\n\
                     The server runs no workflow, compile, validation or agent test in its own \
                     process; it places them on runners (runtara-executor). Set {} (the \
                     server's certificate from `runtara-executor init-pki`, and the https:// \
                     address runners reach its run channel at) and start a runner beside it, \
                     as docker-compose.yml and start.sh do.",
                    runtara_runner_executor::REQUIRED_SETTINGS.join(" and ")
                );
                std::process::exit(1);
            }
        }
    }
    // Workflows are compiled on a runner: the compiler is placed as a guest
    // there, and this process does not load it. There is no compiling
    // anywhere else instead, so the compiler to place has to be here. A host
    // that set a compile executor of its own keeps it.
    if crate::compile_executor::executor().is_none() {
        match crate::compile_placed::configured().filter(|path| path.is_file()) {
            Some(path) => {
                crate::compile_executor::set_compile_executor(crate::compile_placed::install());
                println!("✓ Workflows are compiled on a runner ({})", path.display());
            }
            None => {
                eprintln!(
                    "❌ The server needs the compiler that is placed on a runner: {} beside \
                     the components (RUNTARA_AGENT_COMPONENTS_DIR), or where {} names it. \
                     Workflows are compiled where they run, and nowhere else instead",
                    crate::compile_placed::COMPILE_GUEST,
                    crate::compile_placed::COMPILE_GUEST_ENV
                );
                std::process::exit(1);
            }
        }
    }
    // And where a workflow's closure is validated when it is saved: on a
    // runner too, for the same reason and by the same rule.
    match crate::validation_placed::configured().filter(|path| path.is_file()) {
        Some(path) => {
            crate::validation_placed::install();
            println!("✓ Workflows are validated on a runner ({})", path.display());
        }
        None => {
            eprintln!(
                "❌ The server needs the validator that is placed on a runner: {} beside the \
                 components (RUNTARA_AGENT_COMPONENTS_DIR), or where {} names it. Workflows \
                 are validated where they run, and nowhere else instead",
                crate::validation_placed::VALIDATE_GUEST,
                crate::validation_placed::VALIDATE_GUEST_ENV
            );
            std::process::exit(1);
        }
    }
    // And where a test of one agent's capability is run, which runs an
    // agent's code with input its caller wrote: on a runner, as a guest with
    // no run behind it.
    crate::agent_test_placed::install();
    let listen = match crate::roles::engine_listen() {
        Ok(Some(listen)) => Some(listen),
        Ok(None) if roles.runs(crate::roles::Role::Api) => None,
        Ok(None) => {
            eprintln!(
                "❌ RUNTARA_ROLE=engine needs RUNTARA_ENGINE_LISTEN: the address the API \
                 role reaches the engine at"
            );
            std::process::exit(1);
        }
        Err(msg) => {
            eprintln!("❌ Configuration error: {msg}");
            std::process::exit(1);
        }
    };

    // Every artifact lives in one store, shared with Environment and its
    // runner. The platform components this server runs are a release in it:
    // published from the components directory when one is set.
    // Whether every engine reads the same artifacts: a store the host
    // supplied, or one named by URL, and not this engine's own disk.
    let artifacts_shared = options.artifacts.is_some() || artifact_store_url().is_some();
    let artifacts: Arc<dyn runtara_environment::artifacts::ArtifactStore> =
        match options.artifacts.clone() {
            Some(artifacts) => artifacts,
            None => match artifact_store_url() {
                // An object store (`s3://bucket/prefix`, `gs://`, `az://`),
                // configured from the provider's standard environment
                // variables; content local readers need is cached under
                // DATA_DIR.
                Some(url) => {
                    let cache = embedded_runtara::data_dir().join("artifact-cache");
                    match runtara_artifact_store::object::ObjectArtifactStore::from_url(&url, cache)
                    {
                        Ok(store) => {
                            println!("✓ Artifact store: {}", redact_store_url(&url));
                            Arc::new(store)
                        }
                        Err(error) => {
                            eprintln!("❌ RUNTARA_ARTIFACT_STORE_URL: {error}");
                            std::process::exit(1);
                        }
                    }
                }
                None => Arc::new(runtara_environment::image_registry::default_artifact_store(
                    &embedded_runtara::data_dir(),
                )),
            },
        };
    let options = ServerOptions {
        artifacts: Some(artifacts.clone()),
        ..options
    };
    // Published workflow-agents are records in the store; their staging dirs
    // are a cache, rebuilt here before anything reads them.
    workflow_agents::install_store(artifacts.clone());
    match workflow_agents::sync_from_store().await {
        Ok((imported, staged)) => println!(
            "✓ Workflow-agents: {staged} staged from the artifact store ({imported} recorded from staging dirs)"
        ),
        Err(error) => {
            eprintln!("❌ Restore published workflow-agents from the artifact store: {error}");
            std::process::exit(1);
        }
    }
    let release_name = agent_release::release_name();
    let components_dir = std::env::var_os("RUNTARA_AGENT_COMPONENTS_DIR")
        .filter(|dir| !dir.to_string_lossy().trim().is_empty())
        .map(std::path::PathBuf::from);
    let release =
        match agent_release::prepare(artifacts.as_ref(), components_dir.as_deref(), &release_name)
            .await
        {
            Ok(release) => release,
            Err(error) => {
                eprintln!(
                    "❌ {error}\n\
                 The server has NO runnable agents until this is resolved."
                );
                std::process::exit(1);
            }
        };
    if let Some(release) = &release {
        // Compilation composes from files: the release, materialized under
        // the digest of its index, holds exactly the bytes the release pins.
        let index = release.digest();
        let dir = embedded_runtara::data_dir()
            .join("releases")
            .join(index.as_str());
        if let Err(error) =
            runtara_environment::artifacts::release::materialize(artifacts.as_ref(), release, &dir)
                .await
        {
            eprintln!(
                "❌ Materialize release {release_name} for compilation at {}: {error}",
                dir.display()
            );
            std::process::exit(1);
        }
        config::install_component_release(config::ComponentRelease {
            release: release_name.clone(),
            index: index.to_string(),
            dir,
        });
    }

    let Common {
        tenant_id,
        execution_timeout_policy,
        root_span,
        auth_providers,
        auth_kind,
        oidc_cache,
        redis_manager,
        auth_state,
        mcp_auth_state,
        mcp_session_store,
    } = common_start(&pool).await?;
    let _guard = root_span.enter();

    // Source admission counting moves to Valkey when one is configured and
    // `RUNTARA_VALKEY_ADMISSION` allows it. Installed here, before any worker
    // or route can take a reservation, and seeded from the durable
    // reservation rows so a cold Valkey starts from real state.
    if let Some(manager) = redis_manager
        .clone()
        .filter(|_| config::valkey_admission_enabled())
    {
        match workers::admission_counter::install(manager, &pool, config::served_tenants().to_vec())
            .await
        {
            Ok(()) => println!("✓ Valkey admission counter installed"),
            Err(error) => eprintln!(
                "⚠ Failed to install Valkey admission counter, using the database counter: {error}"
            ),
        }
    }

    // A tenant not served now keeps its parked runs parked.
    runtara_environment::wake_scheduler::set_wake_gate(Arc::new(
        crate::tenant_status::TenantWakeGate,
    ));
    // RUNTARA_CLAIM_ONLY_SERVED_TENANTS: wake and launch only the served
    // tenants' runs, where processes serving other tenants share the store.
    if std::env::var("RUNTARA_CLAIM_ONLY_SERVED_TENANTS").is_ok_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes"
        )
    }) {
        // As the served tenants change, so do whose runs are claimed.
        let mut served = crate::tenants::watch();
        runtara_environment::claim_scope::set_claim_tenants(served.borrow_and_update().to_vec());
        runtara_store_postgres::tenant_scope::spawn(async move {
            while served.changed().await.is_ok() {
                let now = served.borrow_and_update().to_vec();
                runtara_environment::claim_scope::set_claim_tenants(now);
            }
        });
    }
    // Runs' calls that start external work wait for their tenant's tokens.
    runtara_component_host::api_launches::set_default_call_limiter(Arc::new(
        crate::tenant_quota::WorkflowCallLimiter,
    ));

    // The agents of the release, as their manifests describe them: what
    // workflows are compiled and validated against, and what the agents API
    // lists. This process never instantiates an agent's component: agents
    // run on runners.
    let (raw_agent_catalog, declared_connection_types, connection_types) = {
        let Some(release) = &release else {
            eprintln!(
                "❌ RUNTARA_AGENT_COMPONENTS_DIR is not set and the artifact store holds no \
                 release {release_name} — the server has NO runnable agents without one.\n\
                 Set it to a directory of runtara_agent_*.wasm components, or publish \
                 release {release_name} into the store."
            );
            std::process::exit(1);
        };
        match runtara_component_host::agent_metadata::metadata_from_release(
            artifacts.as_ref(),
            release,
        )
        .await
        {
            Ok(meta) => {
                let loaded: Vec<&str> = meta
                    .catalog
                    .agents()
                    .iter()
                    .map(|a| a.id.as_str())
                    .collect();
                if loaded.is_empty() {
                    eprintln!(
                        "❌ Release {release_name} holds 0 agent manifests — the server has NO \
                         runnable agents.\n\
                         Rebuild them (scripts/build-agent-components.sh) or point \
                         RUNTARA_AGENT_COMPONENTS_DIR at a populated bundle."
                    );
                    std::process::exit(1);
                }
                println!(
                    "✓ Loaded metadata for {} agent(s) from release {release_name}: {}",
                    loaded.len(),
                    loaded.join(", ")
                );
                (
                    meta.catalog,
                    meta.declared_connection_types,
                    meta.connection_types,
                )
            }
            Err(e) => {
                eprintln!(
                    "❌ Failed to load agent metadata of release {release_name}: {e:#}\n\
                     The server has NO runnable agents until this is resolved."
                );
                std::process::exit(1);
            }
        }
    };

    // Connection types the loaded agents declare (presets of generic types,
    // e.g. a vendor's branded connection over http_basic). Registered before
    // anything lists or resolves connection types; a declaration that does
    // not validate fails boot, as a malformed agent does.
    match runtara_connections::derived::register(declared_connection_types) {
        Ok(0) => {}
        Ok(count) => println!("✓ Connection types declared by agents: {count}"),
        Err(error) => {
            eprintln!("❌ Connection types declared by agents: {error}");
            std::process::exit(1);
        }
    }
    // Connection types the release declares whole, beside their hooks'
    // components. A declaration that does not validate fails boot.
    match register_declared_types(connection_types) {
        Ok(0) => {}
        Ok(count) => println!("✓ Connection types of the release: {count}"),
        Err(error) => {
            eprintln!("❌ Connection types of the release: {error}");
            std::process::exit(1);
        }
    }

    // Snapshot the runtime agent catalog once at boot. Validators in app state
    // read this — sourced from component `meta.json` — never a statically-linked
    // agent registry.
    //
    // `augment_catalog` resolves the integration ids a component can't declare
    // for itself (the generic http agent's list IS the host's extractor
    // registry). Doing it here, at the one place the catalog is snapshotted,
    // is what keeps the connection picker, `IntegrationCompatibility`, graph
    // validation and the agents API answering the same question the same way.
    // After the connection types are registered: the declared ones are among
    // what the http agent accepts.
    let agent_catalog: Arc<runtara_dsl::agent_meta::AgentCatalog> = Arc::new(
        runtara_connections::extractors::augment_catalog(&raw_agent_catalog),
    );

    // Derive the connection-defaults compatibility map from the runtime
    // agent catalog: the `default_for → integration_ids` view the
    // connection service uses for validation.
    let integration_compatibility = Arc::new(
        runtara_connections::IntegrationCompatibility::from_catalog(&agent_catalog),
    );

    // Product-analytics: build the channel + sink up front so it can be injected into the
    // connections crate (constructed just below). The drain (single consumer) is spawned
    // later, once the shutdown signal exists — it holds `product_event_rx`.
    let product_events_config = product_events::ProductEventConfig::from_env();
    let (product_event_tx, product_event_rx) =
        tokio::sync::mpsc::channel(product_events_config.channel_capacity());
    let product_event_sink = product_events::ProductEventSink::new(product_event_tx);

    // Triggers from before every trigger named its tenant ran as the primary
    // tenant; they become its own, so row-level security covers them too.
    // Only where a primary tenant is configured and served alone: in a shared
    // store whose tenant an untenanted trigger was is unknown.
    if let Some(primary) = tenant_id.as_deref()
        && config::served_tenants().len() == 1
    {
        match api::repositories::triggers::TriggerRepository::new(pool.clone())
            .claim_untenanted(primary)
            .await
        {
            Ok(0) => {}
            Ok(claimed) => {
                tracing::info!(claimed, tenant_id = %primary, "Gave untenanted triggers to the primary tenant")
            }
            Err(e) => {
                tracing::error!(error = %e, "Failed to give untenanted triggers to the primary tenant")
            }
        }
    }

    // Used to build the OAuth callback redirect_uri. Production sets this
    // explicitly; for local dev, default it to the port THIS server actually
    // binds (SERVER_PORT, default 7001) so the callback lands here instead of
    // a stale hardcoded port. `localhost` (not SERVER_HOST, which may be
    // 0.0.0.0) — it's a browser-facing URL.
    let public_base_url = std::env::var("PUBLIC_BASE_URL").unwrap_or_else(|_| {
        let port = std::env::var("SERVER_PORT").unwrap_or_else(|_| "7001".to_string());
        format!("http://localhost:{port}")
    });
    // Where the OAuth callback sends the consent popup: the console's landing
    // page, on whichever host serves the console.
    let oauth_complete_url = match crate::api::handlers::console::oauth_complete_url() {
        Ok(url) => url,
        Err(msg) => {
            eprintln!("❌ Configuration error: RUNTARA_UI_PUBLIC_URL: {msg}");
            std::process::exit(1);
        }
    };

    // seal holds every connection's secrets, and sends their requests. The
    // proxy's development allowances are seal's too.
    // A seal of its own is asked before anything depends on it.
    let sealed_credentials =
        match runtara_connections::sealed::ready_from_env(pool.clone(), crate::seal_allowances())
            .await
        {
            Ok(sealed) => sealed,
            Err(msg) => {
                eprintln!("❌ Configuration error: {msg}");
                std::process::exit(1);
            }
        };
    // A deployment that ran seal in this server has its tenants' keys in
    // this database. A seal of its own that was not given them would make new
    // ones, and everything sealed so far would stop opening: refuse to start
    // until they are handed over.
    if sealed_credentials.mode() != "in_process" {
        use runtara_connections::sealed::KeysHandedOver;
        match runtara_connections::sealed::keys_handed_over(&pool, &sealed_credentials).await {
            Ok(KeysHandedOver::NoneKept) => {}
            Ok(KeysHandedOver::All(count)) => tracing::warn!(
                count,
                "This database still holds seal keys that seal holds too: delete its copy \
                 with `runtara-server seal-keys forget --confirm`"
            ),
            Ok(KeysHandedOver::Missing { keyset, kid }) => {
                eprintln!(
                    "❌ This database holds seal key `{kid}` of keyset `{keyset}`, and seal \
                     ({}) does not: what was sealed to it would no longer open. Hand the keys \
                     over first (`runtara-server seal-keys export`, see docs/seal.md).",
                    sealed_credentials.mode()
                );
                std::process::exit(1);
            }
            Err(error) => {
                eprintln!(
                    "❌ Could not tell whether seal holds this database's seal keys: {error}"
                );
                std::process::exit(1);
            }
        }
    }
    tracing::info!(
        mode = sealed_credentials.mode(),
        "Connection secrets are held by seal"
    );
    // The platform's OAuth apps, stored here, each with its client secret
    // sealed, and each tenant offered those its row allows.
    let stored =
        match runtara_connections::StoredOAuthApps::load(pool.clone(), &sealed_credentials).await {
            Ok(stored) => Arc::new(stored),
            Err(msg) => {
                eprintln!("❌ {msg}");
                std::process::exit(1);
            }
        };
    // An app entered, changed or removed (`runtara-server oauth-apps`)
    // is seen by every instance within a minute.
    let (apps, sealed) = (stored.clone(), sealed_credentials.clone());
    workers.detached(
        crate::roles::Role::Engine,
        "platform OAuth apps reload",
        async move {
            let mut every = tokio::time::interval(std::time::Duration::from_secs(60));
            every.tick().await;
            loop {
                every.tick().await;
                if let Err(error) = apps.reload(&sealed).await {
                    tracing::warn!(%error, "The platform's OAuth apps were not read again");
                }
            }
        },
    );
    let oauth_apps: Option<Arc<dyn runtara_connections::OAuthApps>> =
        Some(Arc::new(crate::oauth_apps::TenantOAuthApps::new(stored)));

    let live_bus = crate::valkey::live_bus::LiveEventBus::new(redis_manager.clone());
    let connection_host_hooks =
        Arc::new(api::services::connections_host::ServerConnectionHostHooks::new(pool.clone()));
    connection_host_hooks.set_live_bus(live_bus.clone());

    // Construct connections crate config and facade.
    let connections_config = runtara_connections::ConnectionsConfig {
        sealed: sealed_credentials,
        db_pool: pool.clone(),
        redis_manager: redis_manager.clone(),
        public_base_url,
        oauth_complete_url,
        // Hardened: no-redirect + DNS-guarded — this client performs the OAuth
        // refresh POSTs (token_cache) and other credentialed connection egress.
        http_client: runtara_connections::net::build_hardened_client(),
        compatibility: integration_compatibility.clone(),
        agent_catalog: agent_catalog.clone(),
        // Connection lifecycle analytics → the product-events pipeline (dependency inversion;
        // the crate calls this trait, we translate to `ProductEvent` and emit onto the sink).
        connection_events: Some(Arc::new(product_events::ConnectionEventBridge::new(
            product_event_sink.clone(),
        ))),
        oauth: runtara_connections::OAuthOptions {
            tenantless_callback: config::get().oauth_tenantless_callback,
            browser_binding: config::get().oauth_browser_binding,
            tenants: Arc::new(crate::middleware::tenant_path::ServedTenants),
            apps: oauth_apps,
        },
        host_hooks: Some(connection_host_hooks.clone()),
    };
    let connections_state =
        runtara_connections::ConnectionsState::from_config(connections_config.clone());
    let connections_facade = Arc::new(runtara_connections::ConnectionsFacade::new(
        connections_state,
    ));

    // Slug backfill: rows created before `workflows.slug` existed get a slug
    // derived from their current definition's name (WIT-safe transform +
    // reserved-native-agent-id + per-tenant collision handling live in Rust,
    // not SQL — hence a startup pass, guarded by `slug IS NULL`, idempotent).
    {
        let slug_repo = Arc::new(api::repositories::workflows::WorkflowRepository::new(
            pool.clone(),
        ));
        let slug_service = api::services::workflows::WorkflowService::without_engine(
            slug_repo,
            agent_catalog.clone(),
        );
        match slug_service.backfill_workflow_slugs().await {
            Ok(0) => {}
            Ok(filled) => println!("   \u{2713} Backfilled slugs for {filled} workflow(s)"),
            Err(e) => eprintln!("   \u{26a0} Workflow slug backfill failed (continuing): {e}"),
        }
        match slug_service.warn_reserved_slug_collisions().await {
            Ok(0) => {}
            Ok(found) => eprintln!(
                "   \u{26a0} {found} workflow slug(s) collide with a reserved agent id (`control`); their workflow-agents are excluded"
            ),
            Err(e) => eprintln!("   \u{26a0} Reserved slug check failed (continuing): {e}"),
        }
    }

    let database_pool_config = config::database_pool_config();

    // Run server migrations (workflows, api_keys, etc.) against the main pool
    run_server_migrations(&pool).await?;

    // There is no database the platform supplies: workflow SQL steps use each
    // tenant's own sealed Postgres connections, which seal logs in to.
    if config::database_connection_guard() {
        println!(
            "✓ Database connections must reach public addresses \
             (RUNTARA_DATABASE_CONNECTION_GUARD; allowlist RUNTARA_PROXY_ALLOWED_HOSTS)"
        );
    }
    let database_pool_manager = Arc::new(
        runtara_database::DatabasePoolManager::new()
            .with_pool_config(database_pool_config)
            .with_cache_config(
                config::database_pool_cache_max(),
                config::database_pool_cache_ttl(),
            )
            .with_tenant_pool_max(config::database_tenant_pool_max()),
    );

    // Spawn background task to report tenant database pool stats / warn on pressure.
    let database_pool_monitor = database_pool_manager.clone();
    workers.detached(
        crate::roles::Role::Engine,
        "database pool monitor",
        async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
            loop {
                interval.tick().await;
                let stats = database_pool_monitor.pool_stats();
                if stats.pools == 0 {
                    continue;
                }
                let usage_pct = (stats.active * 100)
                    .checked_div(stats.capacity)
                    .unwrap_or(0);
                if usage_pct >= 75 {
                    tracing::warn!(
                        pools = stats.pools,
                        connections = stats.connections,
                        idle = stats.idle,
                        active = stats.active,
                        capacity = stats.capacity,
                        usage_pct,
                        "Tenant database pools under pressure"
                    );
                } else {
                    tracing::debug!(
                        pools = stats.pools,
                        connections = stats.connections,
                        idle = stats.idle,
                        active = stats.active,
                        capacity = stats.capacity,
                        usage_pct,
                        "Tenant database pool stats"
                    );
                }
            }
        },
    );

    // NOTE: Compilation records are now preserved across restarts.
    // Auto-recompilation happens on-demand when:
    // - Workflow is saved (queued via compilation worker)
    // - Execution is triggered but workflow is not compiled (auto-queued)

    // NOTE: Native library pre-compilation is now handled by runtara-workflows.
    // The runtara-environment server manages the compilation pipeline.

    // =========================================================================
    // Embedded Runtara Environment Server
    // =========================================================================
    // Handles durable workflow execution using a dedicated database (RUNTARA_DATABASE_URL):
    // - Management protocol (images, instances) in-process, via runtara-environment's library
    // - Core functionality (checkpoints, signals) in-process, through the workflow API runs reach
    // - Core's HTTP instance API (a test surface) on loopback port 8003 only with
    // Migrations are run automatically via runtara_environment::migrations::run()

    let database: Arc<dyn runtara_component_host::DatabaseHost> =
        Arc::new(api::services::database::NativeDatabase {
            manager: database_pool_manager.clone(),
            connections: connections_facade.clone(),
        });
    let connection_resolver: Arc<dyn runtara_component_host::ConnectionResolverHost> = Arc::new(
        runtara_environment::outbound_http::NativeConnectionResolver(connections_facade.clone()),
    );
    let native_outbound_http = Arc::new(runtara_environment::outbound_http::NativeOutboundHttp {
        stand_in_api_bases: crate::stand_in_api_bases().clone(),
        adaptive_rate_limiting: config::adaptive_rate_limiting_enabled(),
        ..runtara_environment::outbound_http::NativeOutboundHttp::new(
            connections_facade.clone(),
            crate::egress_client::build_proxy_client(),
        )
    });
    let outbound_http: Arc<dyn runtara_component_host::OutboundHttpHost> =
        native_outbound_http.clone();
    let presign_host: Arc<dyn runtara_component_host::PresignHost> = Arc::new(
        runtara_environment::outbound_http::PresignService(connections_facade.clone()),
    );
    let scratch_blob_store =
        api::services::blob_host::open_scratch_blob_store(&embedded_runtara::data_dir())
            .expect("initialize Tier 1 scratch blob store");
    let blob_service = Arc::new(api::services::blob_host::NativeBlobService::new(
        scratch_blob_store,
        Some(pool.clone()),
        connections_facade.clone(),
        outbound_http.clone(),
        api::services::blob_host::quota_config_from_env(),
    ));
    let sftp_host: Arc<dyn runtara_component_host::SftpHost> = Arc::new(
        api::services::sftp_host::NativeSftp::new(
            connections_facade.clone(),
            outbound_http.clone(),
        )
        .with_blobs(blob_service.clone()),
    );

    // The control service behind every run's `/v1/instances` calls and the
    // control agent's test invocations, on every tier (decision D5). It binds
    // to the runtime once it exists.
    let native_control = Arc::new(
        api::services::control::NativeControl::for_served(tenant_id.clone())
            .with_audit(pool.clone()),
    );

    // Start embedded Runtara servers (using dedicated database)
    // Every run's durable instance waits; bound to the runtime and the
    // engine with the control service.
    let instance_waits: Arc<dyn runtara_component_host::InstanceWaitHost> =
        native_control.instance_waits();
    let (live_instance_observer, live_instance_rx) =
        workers::live_observer::LiveInstanceObserver::new(
            observability::metrics()
                .map(|metrics| workers::step_counter::StepCounter::new(metrics.meter().clone())),
        );
    let connection_scope_host: Arc<dyn runtara_component_host::ConnectionScopeHost> = Arc::new(
        api::services::connections_host::ServerConnectionScopeHost::new(
            pool.clone(),
            Arc::clone(&connections_facade),
        ),
    );
    let embedded_runtara = match embedded_runtara::maybe_start_embedded(
        Some(presign_host),
        Some(instance_waits),
        Some(native_control.clone() as Arc<dyn runtara_component_host::control_host::ControlHost>),
        connection_resolver,
        Some(connection_scope_host),
        database.clone(),
        sftp_host.clone(),
        Some(blob_service.clone() as Arc<dyn runtara_component_host::BlobHost>),
        outbound_http,
        execution_timeout_policy,
        Some(
            live_instance_observer
                as Arc<dyn runtara_core::instance_handlers::InstanceEventObserver>,
        ),
        options.clone(),
    )
    .await
    {
        Ok(Some(runtara)) => {
            println!("✓ Embedded runtara-environment started (in-process)");
            blob_service.bind_ledger(Arc::new(runtara_store_postgres::PostgresPersistence::new(
                runtara.pool().clone(),
            )));
            // What makes a workflow runnable is the engine's own record, in
            // the runtime database (`engine::approvals`). What was compiled
            // and chosen before the engine kept one is carried over once.
            let approvals = crate::engine::approvals::install(
                crate::engine::approvals::Approvals::new(runtara.pool().clone(), pool.clone()),
            );
            match approvals.carry_over_once().await {
                Ok(Some((approved, chosen))) => println!(
                    "✓ Carried over what ran before: {approved} compiled versions approved, \
                     {chosen} current versions"
                ),
                Ok(None) => {}
                Err(error) => {
                    return Err(format!(
                        "what ran before could not be carried over to the engine's record: {error}"
                    )
                    .into());
                }
            }
            Some(runtara)
        }
        Ok(None) => {
            println!(
                "⚠ Embedded Runtara servers disabled (RUNTARA_DATABASE_URL not set or RUNTARA_EMBEDDED=false)"
            );
            None
        }
        Err(e) => {
            eprintln!("❌ Failed to start embedded Runtara servers: {}", e);
            eprintln!("   Workflow execution will not be available");
            None
        }
    };

    // Initialize the runtime client for workflow execution via Management SDK
    // If embedded servers are running, connect to localhost; otherwise use env config
    println!("Initializing runtime client...");
    // The runtime client is a direct handle on the embedded environment — there
    // is no address to dial and nothing to connect to, so it exists exactly when
    // the embedded runtime does.
    println!("Initializing runtime client...");
    let runtime_client: Option<Arc<RuntimeClient>> = match embedded_runtara.as_ref() {
        Some(runtara) => Some(Arc::new(RuntimeClient::new(
            runtara.environment_state(),
            runtime_client::RuntimeClientConfig::new(execution_timeout_policy),
        ))),
        None => {
            println!("⚠ Embedded Runtara disabled - runtime client disabled");
            println!("  (workflow execution will not be available)");
            None
        }
    };
    println!("✓ Runtime client initialized");
    if let Some(runtime_client) = &runtime_client {
        native_control.install(runtime_client.clone());
    }

    // Workflow artifacts missing from the store (a restore: the store is not
    // backed up) are rebuilt from their versions, and workflow-agents staged
    // by another lowering (an upgrade changed how they compile) republished,
    // off the boot path. Launches that find no artifact wait for it.
    {
        let service = api::services::compilation::CompilationService::new(
            Arc::new(api::repositories::workflows::WorkflowRepository::new(
                pool.clone(),
            )),
            runtime_client.clone(),
        )
        .with_agent_catalog(agent_catalog.clone())
        .with_direct_compilation(
            api::services::compilation::direct_compilation_settings_from_config(),
        );
        // For each tenant as it is served: at boot, and as one is added; one
        // tenant at a time, as at boot before tenants were followed.
        let service = Arc::new(service);
        let one_at_a_time = Arc::new(tokio::sync::Semaphore::new(1));
        workers.per_tenant_detached(
            crate::roles::Role::Engine,
            "artifact restaging",
            // Until the process ends, as before tenants were followed.
            crate::shutdown::ShutdownSignal::new(),
            move |tenant_id, _| {
                let service = service.clone();
                let one_at_a_time = one_at_a_time.clone();
                async move {
                    let _turn = one_at_a_time.acquire().await;
                    let tenant_id = &tenant_id;
                    let (rebuilt, failed) = service.restage_missing_artifacts(tenant_id).await;
                    if rebuilt + failed > 0 {
                        tracing::info!(
                            %tenant_id,
                            rebuilt,
                            failed,
                            "rebuilt missing workflow artifacts"
                        );
                    }
                    let (restaged, failed) = service.restage_stale_workflow_agents(tenant_id).await;
                    if restaged + failed > 0 {
                        tracing::info!(
                            %tenant_id,
                            restaged,
                            failed,
                            "restaged workflow-agents for this lowering"
                        );
                    }
                }
            },
        );
    }

    // Install before any Valkey worker is started. Environment commits its
    // launch lifecycle transitions in a separate database, so the adapter
    // owns only the matching server-side outbox reservation; failed callbacks
    // are repaired by the bounded reconciler started below.
    let admission_lifecycle_observer = if let Some(runtara) = embedded_runtara.as_ref() {
        let observer = Arc::new(
            workers::execution_outbox::ExecutionAdmissionLifecycleObserver::new(
                workers::execution_outbox::ExecutionOutbox::new(pool.clone()),
            ),
        );
        runtara
            .launch_lifecycle_observers()
            .install(observer.clone())
            .await;
        println!("✓ Execution admission lifecycle observer installed");
        Some(observer)
    } else {
        None
    };

    // Coordinate intake shutdown and retain the grace period used by the
    // embedded runtime to drain active instances.
    let shutdown_coordinator = Arc::new(crate::shutdown::ShutdownCoordinator::new(
        config::shutdown_grace(),
    ));
    let shutdown_signal = shutdown_coordinator.signal();

    // Install SIGINT / SIGTERM handlers immediately so startup waits (such as
    // waiting for an expiring engine lease) and the running server both exit
    // cleanly on signal.
    struct AbortOnDrop(tokio::task::JoinHandle<()>);
    impl AbortOnDrop {
        fn abort(&self) {
            self.0.abort();
        }
    }
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let signal_coordinator = shutdown_coordinator.clone();
    let signal_task = AbortOnDrop(runtara_store_postgres::tenant_scope::spawn(async move {
        if let Err(e) = wait_for_shutdown_signal().await {
            tracing::error!(error = %e, "Signal handler failed");
        }
        tracing::info!("Shutdown signal received");
        signal_coordinator.request_shutdown();
    }));

    // The engines on this runtime database know each other
    // (docs/multiple-engines-plan.md). One that cannot share with a live
    // peer does not start beside it.
    if let Some(runtara) = embedded_runtara
        .as_ref()
        .filter(|_| roles.runs(crate::roles::Role::Engine))
    {
        let runtime_pool = runtara.pool().clone();
        let me = crate::peers::members::Me::this_engine();
        let sharing = crate::peers::members::Sharing::from_env(artifacts_shared);
        let max_wait = crate::peers::members::LEASE + std::time::Duration::from_secs(5);
        let poll_interval = std::time::Duration::from_secs(1);
        if let Err(why) = crate::peers::members::wait_to_join(
            &runtime_pool,
            &me,
            sharing,
            max_wait,
            poll_interval,
            shutdown_signal.clone(),
        )
        .await
        {
            signal_task.abort();
            if shutdown_signal.is_shutting_down() {
                tracing::info!("Shutdown requested while waiting to join engine cluster; exiting");
                if let Some(runtara) = embedded_runtara
                    && let Err(e) = runtara.shutdown().await
                {
                    eprintln!("Error shutting down embedded Runtara: {}", e);
                }
                observability::shutdown_telemetry().await;
                return Ok(());
            }
            eprintln!("❌ This engine does not start: {why}");
            std::process::exit(1);
        }
        println!("✓ Engine {} joined", me.id);
        // A workflow-agent published or removed through one engine is
        // staged or unstaged by every other.
        workflow_agents::install_notices(pool.clone());
        workers.intake(
            crate::roles::Role::Engine,
            "workflow-agent sync",
            &shutdown_coordinator,
            workflow_agents::keep_in_sync(pool.clone(), shutdown_signal.clone()),
        );
        // A run waiting in process on this engine is shown so by every
        // other, and theirs by this one.
        let stop_sharing = Arc::new(tokio::sync::Notify::new());
        let sharing_waits = runtara_environment::in_process_waits::share(
            runtime_pool.clone(),
            me.id.clone(),
            stop_sharing.clone(),
        );
        let waits_shutdown = shutdown_signal.clone();
        workers.intake(
            crate::roles::Role::Engine,
            "in-process waits",
            &shutdown_coordinator,
            async move {
                tokio::pin!(sharing_waits);
                tokio::select! {
                    _ = &mut sharing_waits => {}
                    _ = waits_shutdown.wait() => {
                        stop_sharing.notify_one();
                        sharing_waits.await;
                    }
                }
            },
        );
        let members_shutdown = shutdown_signal.clone();
        workers.intake(
            crate::roles::Role::Engine,
            "engine membership",
            &shutdown_coordinator,
            crate::peers::members::run(runtime_pool, me, members_shutdown),
        );
    }

    // A lifecycle callback can commit an Environment transition and then lose
    // this process before it releases the matching server-side source
    // reservation. Reconcile only those bounded reservations through the
    // runtime client; do not turn this into a broad instance-table scan.
    if let Some(runtime_client) = runtime_client.clone() {
        let reconciler = workers::execution_outbox::ExecutionAdmissionReconciler::new(
            workers::execution_outbox::ExecutionOutbox::new(pool.clone())
                .with_live_bus(live_bus.clone()),
            runtime_client,
        )
        .with_live_bus(live_bus.clone());
        let reconcile_shutdown = shutdown_signal.clone();
        workers.intake(
            crate::roles::Role::Engine,
            "execution admission reconciler",
            &shutdown_coordinator,
            async move { reconciler.run(reconcile_shutdown).await },
        );
        println!("✓ Execution admission reconciler started");
    }

    // Children admitted by control:start that never launched get one fenced
    // outcome, cancels stored mid-launch are applied once the launch is
    // accepted, and `cancel` children still in admission follow their ended
    // parent (decision D3). Environment's wake scheduler cascades to the
    // children that did launch.
    if let Some(runtime_client) = runtime_client.clone() {
        let publisher = workers::control_children::ControlChildrenPublisher::new(
            workers::execution_outbox::ExecutionOutbox::new(pool.clone()),
            runtime_client,
        );
        let publisher_shutdown = shutdown_signal.clone();
        workers.intake(
            crate::roles::Role::Engine,
            "control children publisher",
            &shutdown_coordinator,
            async move { publisher.run(publisher_shutdown).await },
        );
        println!("✓ Control children publisher started");
    }

    // Invocation cleanup worker (server DB retention).
    // Does not require Valkey — runs independently.
    {
        let cleanup_pool = pool.clone();
        let cleanup_shutdown = shutdown_signal.clone();
        let cleanup_valkey = redis_manager.clone();
        workers.intake(
            crate::roles::Role::Engine,
            "invocation cleanup",
            &shutdown_coordinator,
            async move {
                let cfg =
                    workers::invocation_cleanup_worker::InvocationCleanupWorkerConfig::from_env();
                let job = crate::peers::singleton::Job::new(
                    cleanup_valkey,
                    "invocation-cleanup",
                    cleanup_shutdown.clone(),
                )
                .await;
                let worker = workers::invocation_cleanup_worker::InvocationCleanupWorker::new(
                    cleanup_pool,
                    cfg,
                    cleanup_shutdown,
                )
                .with_job(job);
                worker.run().await;
            },
        );
    }

    // Unconfirmed OAuth authorizations: a flow started without a browser whose
    // connection no member confirmed within 15 minutes has its tokens dropped
    // and revoked. Confirming checks the deadline itself, so a late sweep only
    // delays the revocation.
    {
        let state = runtara_connections::ConnectionsState::from_config(connections_config.clone());
        let pending_shutdown = shutdown_signal.clone();
        let pending_valkey = redis_manager.clone();
        workers.intake(
            crate::roles::Role::Engine,
            "unconfirmed OAuth sweep",
            &shutdown_coordinator,
            async move {
                let service = runtara_connections::service::oauth::OAuthService::from_state(&state);
                // One engine at a time: a provider is asked to revoke once.
                let job = crate::peers::singleton::Job::new(
                    pending_valkey,
                    "unconfirmed-oauth-sweep",
                    pending_shutdown.clone(),
                )
                .await;
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
                loop {
                    tokio::select! {
                        biased;
                        _ = pending_shutdown.clone().wait() => return,
                        _ = interval.tick() => {}
                    }
                    if !job.is_mine() {
                        continue;
                    }
                    match service.expire_pending(&config::served_tenants()).await {
                        Ok(0) => {}
                        Ok(dropped) => tracing::info!(
                            dropped,
                            "dropped OAuth authorizations no member confirmed in time"
                        ),
                        Err(error) => tracing::warn!(
                            %error,
                            "sweeping unconfirmed OAuth authorizations failed"
                        ),
                    }
                }
            },
        );
    }

    // What this process runs for itself, and the API's consumer of member
    // control events when it runs the API.
    start_own_work(
        &workers,
        crate::roles::Role::Engine,
        &shutdown_coordinator,
        &pool,
        redis_manager.clone(),
        product_event_rx,
        product_events_config,
    );

    // Initialize Valkey-based workers (optional but recommended)
    let valkey_config = valkey::ValkeyConfig::from_env();

    // Reuse the shared connection manager built above (no second TCP).
    let valkey_conn = redis_manager.clone();

    // Create trigger stream publisher backed by the shared manager. Handing it
    // the whole ValkeyConfig (rather than copying out individual fields) keeps
    // its stream-key format and maxlen in lock-step with whatever the trigger
    // worker and cleanup task use, with no per-field threading to keep in sync.
    // `redis_manager` and `valkey_config` are both derived from the same
    // deterministic `ValkeyConfig::from_env()`, so they agree on Some/None.
    let trigger_stream: Option<Arc<api::repositories::trigger_stream::TriggerStreamPublisher>> =
        valkey_config
            .clone()
            .zip(redis_manager.clone())
            .map(|(config, m)| {
                tracing::info!(
                    trigger_stream_prefix = %config.trigger_stream_prefix,
                    trigger_stream_maxlen = config.trigger_stream_maxlen,
                    "Trigger stream publisher initialized"
                );
                Arc::new(api::repositories::trigger_stream::TriggerStreamPublisher::new(m, config))
            });

    if let Some(ref config) = valkey_config {
        println!("Valkey configuration detected, starting workers...");

        // Clone config for different workers
        let trigger_worker_config = config.clone();
        let compilation_worker_config = config.clone();
        let cleanup_config = config.clone();

        // Clone resources for trigger worker
        let trigger_pool = pool.clone();
        let trigger_runtime_client = runtime_client.clone();

        // Start trigger worker (replaces native_worker for stream-based execution)
        // NOTE: Trigger worker does NOT compile - it only executes pre-compiled workflows.
        // Compilation is handled by the compilation worker.
        // A trigger worker processes its batch one await at a time, so a single
        // one caps instance starts at whatever one sequential consumer can do —
        // measured around 100/s with the host less than a third busy. The
        // stream is a consumer group and each worker claims a distinct consumer
        // name, so more of them is the natural way to scale intake.
        //
        // Defaulting to one anyway: with several workers the pending-entry
        // autoclaim in PHASE 1 keeps re-examining entries owned by the other
        // consumers, and that showed up as a constant ~12.5 instance-list
        // queries per second on a completely idle system — a two-join scan of
        // the whole instances table whose cost grows with the table. One worker
        // measured 0/s idle. Raise this once the autoclaim path is scoped to a
        // worker's own pending entries; until then it trades a real background
        // load for intake that is not the current bottleneck.
        let trigger_workers: usize = std::env::var("RUNTARA_TRIGGER_WORKERS")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|n| *n > 0)
            .unwrap_or(1);
        let trigger_batch_size: usize = std::env::var("TRIGGER_BATCH_SIZE")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|n| *n > 0)
            .unwrap_or(50);
        println!("  Trigger intake: {trigger_workers} worker(s), batch {trigger_batch_size}");
        // Keep per-worker bounds and export their aggregate capacity through OTEL.
        let trigger_permits = workers::trigger_worker::TriggerPermits::new(
            workers::trigger_worker::trigger_concurrency(),
        );
        // Each served tenant's trigger stream gets its own consumers, started
        // as the tenant is served and stopped as it is removed.
        {
            let trigger_events = product_event_sink.clone();
            let pool_for_tenant = trigger_pool.clone();
            let client_for_tenant = trigger_runtime_client.clone();
            let cfg_for_tenant = trigger_worker_config.clone();
            workers.per_tenant(
                crate::roles::Role::Engine,
                "trigger worker",
                &shutdown_coordinator,
                move |tenant_id, tenant_shutdown| {
                    let consumers: Vec<_> = (0..trigger_workers)
                        .map(|_| {
                            let worker_config = workers::trigger_worker::TriggerWorkerConfig {
                                tenant_id: tenant_id.clone(),
                                batch_size: trigger_batch_size,
                                block_timeout_ms: 5000,
                                ..Default::default()
                            };
                            workers::trigger_worker::run(
                                pool_for_tenant.clone(),
                                client_for_tenant.clone(),
                                cfg_for_tenant.clone(),
                                worker_config,
                                tenant_shutdown.clone(),
                                trigger_events.clone(),
                                trigger_permits.add(),
                            )
                        })
                        .collect();
                    // A tenant's consumers act for it alone: row level
                    // security keeps their database work to its rows, as a
                    // request's is. Each is a task of its own.
                    scoped(tenant_id, async move {
                        let running: Vec<_> = consumers
                            .into_iter()
                            .map(runtara_store_postgres::tenant_scope::spawn)
                            .collect();
                        for consumer in running {
                            let _ = consumer.await;
                        }
                    })
                },
            );
        }

        // The consumers of workers that stopped are removed from the
        // groups, by one engine at a time.
        if let (Some(manager), Some(valkey_config)) = (redis_manager.clone(), valkey_config.clone())
        {
            workers.per_tenant(
                crate::roles::Role::Engine,
                "trigger consumer cleanup",
                &shutdown_coordinator,
                move |tenant, tenant_shutdown| {
                    let stream = valkey_config.trigger_stream_key(&tenant);
                    workers::trigger_worker::keep_consumers_tidy(
                        manager.clone(),
                        vec![(tenant, stream)],
                        valkey_config.trigger_consumer_group.clone(),
                        tenant_shutdown,
                    )
                },
            );
        }

        // Start compilation worker (processes compilation queue)
        // This worker handles async compilation requests queued by save operations.
        // We hand it the runtime agent catalog so compiled workflows see the
        // same agent set the dispatcher can route to.
        let compilation_pool = pool.clone();
        let compilation_runtime_client = runtime_client.clone();
        let compilation_shutdown = shutdown_signal.clone();
        let compilation_agent_catalog = Some(agent_catalog.clone());
        let compilation_events = product_event_sink.clone();
        workers.intake(
            crate::roles::Role::Engine,
            "compilation worker",
            &shutdown_coordinator,
            async move {
                let worker_config = workers::compilation_worker::CompilationWorkerConfig::from_env(
                    compilation_worker_config.connection_url(),
                );

                workers::compilation_worker::run(
                    compilation_pool,
                    compilation_runtime_client,
                    compilation_agent_catalog,
                    worker_config,
                    compilation_shutdown,
                    compilation_events,
                )
                .await;
            },
        );

        // Keep the admission counter honest against the durable rows while the
        // process runs. Startup seeding alone left a slot leaked by a crash
        // between a reservation's increment and its row's commit stranded for
        // the whole life of the process.
        {
            let reconcile_pool = pool.clone();
            let reconcile_shutdown = shutdown_signal.clone();
            workers.intake(
                crate::roles::Role::Engine,
                "admission counter reconciler",
                &shutdown_coordinator,
                async move {
                    workers::admission_counter::run_reconciler(reconcile_pool, reconcile_shutdown)
                        .await
                },
            );
        }

        // Relay source requests after their transaction commits. A publish
        // failure is retried from `execution_outbox`; it never makes an intake
        // source lose an accepted execution.
        if let Some(publisher) = trigger_stream.clone() {
            let relay = workers::execution_outbox::ExecutionOutboxRelay::new(
                workers::execution_outbox::ExecutionOutbox::new(pool.clone())
                    .with_live_bus(live_bus.clone()),
                publisher,
            );
            let relay_shutdown = shutdown_signal.clone();
            workers.intake(
                crate::roles::Role::Engine,
                "execution outbox relay",
                &shutdown_coordinator,
                async move { relay.run(relay_shutdown).await },
            );
        } else {
            tracing::warn!("Execution outbox relay not started: Valkey publisher unavailable");
        }

        // NOTE: Container monitoring is now handled directly by runtara-environment.
        // Instance status queries are proxied to Runtara via the Management SDK.

        // Start cleanup task for Redis streams. Deliberately a plain spawn and
        // not `spawn_intake`: it trims streams on its own interval and never
        // reads the shutdown flag, so waiting for it would spend the whole
        // intake grace on every shutdown for a task that cannot exit.
        let stream_cleanup_valkey = redis_manager.clone();
        let stream_cleanup_shutdown = shutdown_signal.clone();
        workers.detached(
            crate::roles::Role::Engine,
            "trigger stream cleanup",
            async move {
                let redis_url = cleanup_config.connection_url();
                match valkey::open_client(redis_url.as_str()) {
                    Ok(redis_client) => {
                        let job = crate::peers::singleton::Job::new(
                            stream_cleanup_valkey,
                            "trigger-stream-cleanup",
                            stream_cleanup_shutdown,
                        )
                        .await;
                        valkey::cleanup::start_cleanup_task(redis_client, cleanup_config, job)
                            .await;
                    }
                    Err(e) => {
                        eprintln!("Failed to create Redis client for cleanup task: {}", e);
                    }
                }
            },
        );

        println!("✓ Trigger worker started (stream-based execution)");
        println!("✓ Compilation worker started (async compilation queue)");
        println!("✓ Execution outbox relay started");
    } else {
        println!(
            "Valkey not configured, skipping trigger worker, compilation worker, and outbox relay"
        );
        println!(
            "  (cron continues to commit durable requests; they relay when Valkey is restored)"
        );
    }

    // Initialize agent testing service (enabled by default)
    // Can be disabled via ENABLE_OPERATOR_TESTING=false
    let enable_operator_testing = std::env::var("ENABLE_OPERATOR_TESTING")
        .map(|v| v.to_lowercase() != "false" && v != "0")
        .unwrap_or(true);

    let agent_testing: Option<AgentTestingService> = if enable_operator_testing {
        println!("✓ Agent tests are placed on runners");
        Some(AgentTestingService::new(true).with_agent_catalog(agent_catalog.clone()))
    } else {
        println!("Agent testing disabled (ENABLE_OPERATOR_TESTING=false)");
        None
    };

    // Build the AgentsService once from the boot-time agent catalog so every
    // handler reads the same augmented metadata view.
    let agents_service = {
        use crate::api::services::operators::AgentsService;
        AgentsService::new().with_agent_catalog(agent_catalog.clone())
    };

    // Build the unified execution engine shared by handlers and workers.
    // Handlers use it directly via AppState / FromRef; the trigger worker
    // constructs its own instance (no trigger_stream) for the detached path.
    let workflow_repo_for_engine = Arc::new(api::repositories::workflows::WorkflowRepository::new(
        pool.clone(),
    ));
    let execution_engine = Arc::new(workers::execution_engine::ExecutionEngine::new(
        pool.clone(),
        workflow_repo_for_engine,
        runtime_client.clone(),
        trigger_stream.clone(),
        product_event_sink.clone(),
    ));
    println!("✓ Execution engine initialized");
    // The whole of what code that takes requests may ask of the engine.
    let local_engine = Arc::new(
        crate::engine::LocalEngine::new(
            runtime_client.clone(),
            execution_engine.clone(),
            pool.clone(),
        )
        .with_agent_catalog(agent_catalog.clone())
        .with_agent_testing(agent_testing.clone())
        .with_agents(agents_service.clone())
        .with_connections(connections_facade.clone())
        .with_blobs(blob_service.clone())
        .with_live_bus(live_bus.clone())
        .with_vouch_policy(auth_providers.capabilities().vouch_policy),
    );
    let engine_api: Arc<dyn crate::engine::Engine> = local_engine.clone();
    connection_host_hooks.set_engine(engine_api.clone());
    execution_engine.install_live(Arc::downgrade(&engine_api), live_bus.clone());
    if let (Some(observer), Some(rt)) = (&admission_lifecycle_observer, &runtime_client) {
        observer.install_live(Arc::downgrade(&engine_api), live_bus.clone(), rt.clone());
    }
    if let Some(rt) = &runtime_client {
        workers::live_observer::spawn_live_instance_consumer(
            live_instance_rx,
            pool.clone(),
            rt.clone(),
            Arc::downgrade(&engine_api),
            live_bus.clone(),
            shutdown_signal.clone(),
        );
    }
    if let Some(ledger) = blob_service.ledger_arc() {
        let gc_worker = Arc::new(runtara_environment::blob_gc_worker::BlobGcWorker::new(
            ledger,
            blob_service.scratch_store().clone(),
            Some(blob_service.clone()),
            runtara_environment::blob_gc_worker::BlobGcWorkerConfig::from_env(),
        ));
        let gc_shutdown = shutdown_signal.clone();
        workers.detached(crate::roles::Role::Engine, "blob gc worker", async move {
            let (tx, rx) = tokio::sync::watch::channel(false);
            let forward = tokio::spawn(async move {
                gc_shutdown.wait().await;
                let _ = tx.send(true);
            });
            gc_worker.run(rx).await;
            forward.abort();
        });
    }
    native_control.install_engine(execution_engine.clone());
    // Each served tenant's bulk upgrades (a workflow's parked runs moved
    // onto a newer version) poll PostgreSQL only and do not depend on Valkey;
    // live views of each run moved are told through the execution engine.
    if let Some(upgrade_runtime) = runtime_client.clone() {
        let upgrade_catalog = agent_catalog.clone();
        let upgrade_executions = execution_engine.clone();
        workers.per_tenant(
            crate::roles::Role::Engine,
            "run upgrade worker",
            &shutdown_coordinator,
            move |tenant_id, tenant_shutdown| {
                scoped(
                    tenant_id.clone(),
                    crate::engine::run_upgrades::work_jobs(
                        upgrade_runtime.clone(),
                        upgrade_catalog.clone(),
                        upgrade_executions.clone(),
                        tenant_id,
                        tenant_shutdown,
                    ),
                )
            },
        );
    }
    {
        let limit = config::max_concurrent_executions();
        if !runtara_control_contract::capacity_satisfiable(u32::try_from(limit).unwrap_or(u32::MAX))
        {
            tracing::warn!(
                max_concurrent_executions = limit,
                "the concurrency limit is at most 1, so control:start can never admit a child \
                 (the calling run holds the only slot); starts fail with \
                 CONTROL_CAPACITY_UNSATISFIABLE"
            );
        }
    }
    // Cron does not publish to Valkey directly. Its durable enqueue remains
    // available during an outage, and the relay delivers it when connectivity
    // returns. Start after the shared engine exists so it uses the exact same
    // admission policy as HTTP, sessions, chat, and webhook sources.
    // One scheduler for each served tenant, started as it is served and
    // stopped as it is removed.
    {
        let cron_pool = pool.clone();
        let cron_engine = Arc::clone(&execution_engine);
        workers.per_tenant(
            crate::roles::Role::Engine,
            "cron scheduler",
            &shutdown_coordinator,
            move |cron_tenant_id, cron_shutdown| {
                let scheduler_config = workers::cron_scheduler::CronSchedulerConfig {
                    tenant_id: cron_tenant_id.clone(),
                    check_interval_secs: 60,
                };
                scoped(
                    cron_tenant_id,
                    workers::cron_scheduler::run(
                        cron_pool.clone(),
                        Arc::clone(&cron_engine),
                        scheduler_config,
                        cron_shutdown,
                    ),
                )
            },
        );
    }
    println!("✓ Cron scheduler started (durable outbox)");

    // Triggers are the engine's: making or changing one may register a webhook
    // at its provider, with the connection's sealed secret. The API
    // authenticates the caller and hands the request over; the caller's role
    // is held to the route on the engine's side.
    local_engine.serves(
        crate::engine::Served::Triggers,
        Router::new()
            .route(
                "/api/runtime/triggers",
                post(api::handlers::triggers::create_invocation_trigger)
                    .get(api::handlers::triggers::list_invocation_triggers),
            )
            .route(
                "/api/runtime/triggers/{id}",
                get(api::handlers::triggers::get_invocation_trigger)
                    .put(api::handlers::triggers::update_invocation_trigger)
                    .delete(api::handlers::triggers::delete_invocation_trigger),
            )
            .route(
                "/api/runtime/triggers/{id}/sample",
                post(api::handlers::triggers::sample_invocation_trigger),
            )
            .route(
                "/api/runtime/triggers/{id}/address",
                post(api::handlers::triggers::replace_trigger_address),
            )
            .route(
                "/api/runtime/triggers/{id}/workflow",
                post(api::handlers::triggers::create_workflow_from_trigger),
            )
            .with_state(ServedState {
                pool: pool.clone(),
                trigger_stream: trigger_stream.clone(),
                valkey_conn: valkey_conn.clone(),
                connections: connections_facade.clone(),
                engine: engine_api.clone(),
                agent_catalog: agent_catalog.clone(),
                events: product_event_sink.clone(),
                live_bus: live_bus.clone(),
            })
            .route_layer(from_fn(crate::middleware::authorization::authorize()))
            .layer(DefaultBodyLimit::max(TENANT_REQUEST_BODY_LIMIT_BYTES)),
    );

    // Connections crate routes (CRUD, OAuth authorize, type discovery, rate limit analytics)
    // Mounted as a separate router with tenant bridge middleware.
    //
    // Layer order matters — the last `.layer` is the outermost / first to run.
    // Execution per request: authenticate → authorize → inject_tenant → handler.
    //
    // The engine serves these routes, because a connection's secrets are
    // sealed and used there. The API authenticates the caller and hands the
    // request over; what the caller's role may do is decided on the engine's
    // side, where the route it asked for is known.
    local_engine.serves(
        crate::engine::Served::Connections,
        Router::new().nest(
            "/api/runtime",
            runtara_connections::connections_router(connections_config.clone())
                .route(
                    "/connections/ssh-keyscan",
                    post(api::handlers::ssh_keyscan::ssh_keyscan_handler),
                )
                .route(
                    "/connections/test",
                    post(api::handlers::connection_test::test_unsaved_connection_handler),
                )
                .route(
                    "/connections/{id}/test",
                    post(api::handlers::connection_test::test_connection_handler),
                )
                .layer(axum::Extension(Arc::new(
                    api::services::connection_test::ConnectionTester {
                        facade: connections_facade.clone(),
                        outbound: native_outbound_http.clone(),
                        database: database.clone(),
                        sftp: sftp_host.clone(),
                        connections: runtara_connections::config::ConnectionsState::from_config(
                            connections_config.clone(),
                        ),
                    },
                )))
                .layer(axum::middleware::from_fn(
                    crate::middleware::tenant_auth::inject_connections_tenant_id,
                ))
                // Enforce the per-route role permission map (no-op unless membership is Required).
                .layer(from_fn(crate::middleware::authorization::authorize())),
        ),
    );

    // Event capture routes (trigger webhook endpoints — no JWT auth required).
    // These are called by external services (Shopify, Slack, etc.) and verified
    // by the trigger's own configuration/signature check.
    let events_served = Router::new()
        .route(
            "/api/runtime/events/http/{trigger_id}/{action}",
            post(api::handlers::events::capture_http_event)
                .get(api::handlers::events::capture_http_event)
                .put(api::handlers::events::capture_http_event)
                .delete(api::handlers::events::capture_http_event)
                .patch(api::handlers::events::capture_http_event),
        )
        .with_state(ServedState {
            pool: pool.clone(),
            trigger_stream: trigger_stream.clone(),
            valkey_conn: valkey_conn.clone(),
            connections: connections_facade.clone(),
            engine: engine_api.clone(),
            agent_catalog: agent_catalog.clone(),
            events: product_event_sink.clone(),
            live_bus: live_bus.clone(),
        })
        // Defense in depth: cap the request body on these public,
        // unauthenticated webhook ingest routes. events.rs also enforces this
        // explicitly (it reads the raw body and bypasses extractor limits);
        // this layer covers the Bytes-extractor sync handler.
        .layer(DefaultBodyLimit::max(
            api::handlers::events::webhook_max_body_bytes(),
        ));

    // A trigger's HTTP events are the engine's: each is checked against its
    // connection's sealed secret before a run is accepted. Whoever sends one
    // is not authenticated, so the API hands it over as it arrived. A caller
    // the API authenticated asks for a synchronous run as an operation
    // (`Engine::run_sync`), not through these routes.
    local_engine.serves(crate::engine::Served::Events, events_served);

    // What checking a trigger's webhook needs is kept with the trigger, for
    // a process that receives webhooks and holds no connection
    // (`api::services::webhook_verification`). The engine writes it from the
    // connection when a trigger is saved, and here every little while, so a
    // connection whose secret is entered again is followed.
    {
        let (pool, connections) = (pool.clone(), connections_facade.clone());
        workers.detached(
            crate::roles::Role::Engine,
            "webhook verification material",
            async move {
                loop {
                    for tenant in config::served_tenants().iter() {
                        let kept = runtara_store_postgres::tenant_scope::scoped(
                            tenant.clone(),
                            api::services::webhook_verification::keep_material_current(
                                &pool,
                                &connections,
                                tenant,
                            ),
                        )
                        .await;
                        match kept {
                            Ok(0) => {}
                            Ok(written) => tracing::info!(
                                tenant_id = %tenant,
                                written,
                                "Wrote what checks triggers' webhooks"
                            ),
                            Err(error) => tracing::warn!(
                                tenant_id = %tenant,
                                %error,
                                "What checks triggers' webhooks could not be written"
                            ),
                        }
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                }
            },
        );
    }

    // OAuth2 callback route (public, no JWT — called by OAuth provider redirect)
    // Now served by the runtara-connections crate
    local_engine.serves(
        crate::engine::Served::OAuthCallbacks,
        Router::new().nest(
            "/api/oauth",
            runtara_connections::oauth_callback_router(connections_config.clone()),
        ),
    );

    // Where the engine listens for an API role in another process. A request
    // that arrives there is answered in the scope of the tenant it is for, and
    // not in this start-up's: the listener's tasks are started in no scope.
    // Who it is for the engine verifies itself, as the API's middleware does.
    if let Some(listen) = listen {
        match crate::engine::remote::serve_api_role(
            listen.address,
            &listen.tls_dir,
            crate::engine::listener::router(
                engine_api.clone(),
                Arc::new(crate::engine::listener::Verification {
                    api: auth_state.clone(),
                    mcp: mcp_auth_state.clone(),
                }),
            ),
        )
        .await
        {
            Ok((address, serving)) => {
                tokio::spawn(serving);
                println!("✓ Engine listening for the API role on {address} (mutual TLS)");
            }
            Err(msg) => {
                signal_task.abort();
                eprintln!("❌ RUNTARA_ENGINE_LISTEN: {msg}");
                std::process::exit(1);
            }
        }
    }

    // The API's routes: its own, and the mounts that hand the engine what it
    // serves.
    if roles.runs(crate::roles::Role::Api)
        && valkey_conn.is_some()
        && let Some(redis_url) = crate::valkey::build_redis_url()
    {
        live_bus.spawn_served_subscriber(redis_url, shutdown_signal.clone());
    }
    let public_app = roles.runs(crate::roles::Role::Api).then(|| {
        api_app(ApiParts {
            pool: pool.clone(),
            engine: engine_api.clone(),
            // This process receives what anyone may send itself.
            intake: None,
            engine_is_elsewhere: false,
            agent_catalog: agent_catalog.clone(),
            events: product_event_sink.clone(),
            valkey_conn: valkey_conn.clone(),
            auth_state,
            mcp_auth_state,
            auth_providers: auth_providers.clone(),
            oidc_cache,
            mcp_session_store,
            tenant_id: tenant_id.clone(),
            live_bus,
            shutdown: shutdown_signal.clone(),
        })
    });

    // Which background work this process started, by role.
    workers.log_started();

    match public_app {
        Some(public_app) => serve_public(public_app, auth_kind, shutdown_signal.clone()).await?,
        None => {
            // An engine with no public listener says it is up where it is
            // told to, once it is: `/health` and nothing else.
            if let Some(address) = crate::roles::engine_health_listen()? {
                let listener = tokio::net::TcpListener::bind(address)
                    .await
                    .map_err(|error| {
                        format!("RUNTARA_ENGINE_HEALTH_LISTEN: cannot listen on {address}: {error}")
                    })?;
                let health = Router::new().route("/health", get(health_handler));
                tokio::spawn(async move {
                    if let Err(error) = axum::serve(listener, health).await {
                        tracing::error!(%error, "The engine's health listener stopped");
                    }
                });
                println!("✓ Engine health on http://{address}/health");
            }
            println!(
                "\n  Runtara {} engine is ready.\n",
                crate::release_version::version()
            );
            shutdown_signal.clone().wait().await;
        }
    }

    // Make sure the flag is set even if the public server stopped for
    // another reason (e.g. a bind error).
    shutdown_coordinator.request_shutdown();
    signal_task.abort();

    // Let the intake workers finish the unit of work they are holding,
    // bounded by RUNTARA_SHUTDOWN_INTAKE_GRACE_MS. This runs in dev mode
    // too: it is what makes the dev-mode message below true, and workers
    // that park on the signal return immediately, so Ctrl+C stays prompt
    // unless something is genuinely mid-task.
    //
    // Before the Environment drain, so intake workers can finish handing
    // off launches before the runtime stops dispatch and snapshots its
    // active instances.
    shutdown_coordinator.drain_intake().await;

    // Drain running executions and embedded instances unless we're in dev
    // mode — local `cargo run` users want Ctrl+C to exit promptly instead
    // of waiting up to RUNTARA_SHUTDOWN_GRACE_MS for each in-flight
    // workflow to checkpoint. Release builds and explicit
    // RUNTARA_DEV_MODE=false keep the full graceful drain. Guests reach core
    // in-process, so throughout this drain they can finish in-flight agent
    // calls and write their suspend checkpoint.
    if config::dev_mode() {
        tracing::warn!(
            "Dev mode: skipping graceful drain of executions and instances. \
             Set RUNTARA_DEV_MODE=false (or run a release build) to enable. \
             In-flight workers will finish their current task before exiting."
        );
    } else if let Some(runtara) = embedded_runtara.as_ref() {
        println!("Draining embedded Runtara environment...");
        match runtara.drain(shutdown_coordinator.grace()).await {
            // A drain that could not enumerate what to park leaves every
            // guest to die with the process, so say so rather than let
            // shutdown read as orderly.
            Err(e) => eprintln!("Error draining embedded Runtara: {e}"),
            Ok(report) if report.is_clean() => {
                println!("Drained {} instance(s) cleanly", report.settled);
            }
            Ok(report) => {
                eprintln!(
                    "Drain finished with {} of {} instance(s) parked on their own, \
                     {} force-stopped, {} operation(s) failed",
                    report.settled, report.active, report.force_stopped, report.failures
                );
            }
        }
    }

    // Always tear down the embedded runtime so pools and listeners close
    // cleanly. `shutdown()` stops the environment's workers, each finishing its
    // current task. Only when core's test-only HTTP instance API is served
    // (RUNTARA_CORE_INSTANCE_API) does it then drain that API's in-flight
    // requests, bounded by core's own shutdown grace, adding up to that grace
    // on top of the drain above.
    if let Some(runtara) = embedded_runtara {
        println!("Shutting down embedded Runtara server...");
        if let Err(e) = runtara.shutdown().await {
            eprintln!("Error shutting down embedded Runtara: {}", e);
        }
    }

    // Gracefully shutdown OpenTelemetry
    observability::shutdown_telemetry().await;

    Ok(())
}

/// Wait for either SIGINT (Ctrl+C) or SIGTERM on Unix; non-Unix falls back to
/// SIGINT only.
#[cfg(unix)]
async fn wait_for_shutdown_signal() -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut sigterm = signal(SignalKind::terminate())?;
    tokio::select! {
        r = tokio::signal::ctrl_c() => r,
        _ = sigterm.recv() => Ok(()),
    }
}

#[cfg(not(unix))]
async fn wait_for_shutdown_signal() -> std::io::Result<()> {
    tokio::signal::ctrl_c().await
}

/// Whether `SKIP_MIGRATIONS` asks this process to start without migrating.
///
/// Anything that is not a parseable `true` means "migrate", so a typo cannot
/// silently disable migrations.
pub fn skip_migrations() -> bool {
    std::env::var("SKIP_MIGRATIONS")
        .ok()
        .and_then(|v| v.trim().parse::<bool>().ok())
        .unwrap_or(false)
}

/// Run server-specific database migrations (workflows, api_keys, triggers, connections).
///
/// These run against the main server pool (`RUNTARA_SERVER_DATABASE_URL`, opened
/// in `main`), which holds all server-managed tables — never the object-model
/// pool. Uses ignore_missing since this pool may share the _sqlx_migrations
/// table with other migrators.
pub(crate) async fn run_server_migrations(pool: &PgPool) -> Result<(), Box<dyn std::error::Error>> {
    #[derive(Debug)]
    struct Migrations(Vec<sqlx::migrate::Migration>);

    impl<'s> sqlx::migrate::MigrationSource<'s> for Migrations {
        fn resolve(
            self,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<
                            Vec<sqlx::migrate::Migration>,
                            Box<dyn std::error::Error + Send + Sync>,
                        >,
                    > + Send
                    + 's,
            >,
        > {
            Box::pin(async move { Ok(self.0) })
        }
    }

    // Both migration paths are fatal, so both must honour the same escape
    // hatch. This one did not, and during an incident `SKIP_MIGRATIONS=true`
    // left the server still refusing to start here -- the documented way out
    // of a bad migration did not actually get you out.
    if skip_migrations() {
        println!("Skipping server migrations (SKIP_MIGRATIONS=true)");
        return Ok(());
    }

    println!("Running server migrations...");
    let source = sqlx::migrate!("./migrations");
    let migrations: Vec<sqlx::migrate::Migration> = source.iter().cloned().collect();
    let mut migrator = sqlx::migrate::Migrator::new(Migrations(migrations))
        .await
        .map_err(|e| format!("failed to initialize the server migrator: {e}"))?;
    migrator.set_ignore_missing(true);
    migrator.run(pool).await.map_err(|e| {
        format!(
            "server migrations failed: {e}. The schema is not what this build \
             expects, so starting would leave features silently broken rather \
             than visibly down. If a migration was edited after being applied, \
             restore its original bytes -- an applied migration is immutable, \
             comments included."
        )
    })?;
    println!("✓ Server migrations completed");
    Ok(())
}

#[cfg(test)]
mod health_handler_tests {
    use super::*;

    /// `/health` is unauthenticated: it says the process is up and which
    /// build it is, and nothing about how the deployment is configured.
    #[tokio::test]
    async fn reports_liveness_and_build_only() {
        let Json(resp) = health_handler().await;
        let body = serde_json::to_value(&resp).expect("serializes");
        let mut keys: Vec<_> = body.as_object().expect("object").keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["commit", "status", "version"]);
        assert_eq!(body["status"], "healthy");
    }
}

#[cfg(test)]
mod ui_static_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header::CONTENT_SECURITY_POLICY};
    use tower::ServiceExt;

    #[tokio::test]
    async fn headless_default_omits_ui_fallback() {
        let app =
            attach_optional_ui_dir(Router::new().route("/health", get(|| async { "ok" })), None)
                .layer(from_fn(
                    middleware::security_headers::security_headers_middleware,
                ));
        let res = app
            .oneshot(Request::get("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            res.headers().get(CONTENT_SECURITY_POLICY).unwrap(),
            "default-src 'none'; frame-ancestors 'none'"
        );
    }

    #[tokio::test]
    async fn opt_in_ui_dir_serves_spa_with_studio_csp_and_keeps_api_404_strict() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("index.html"), "<html>studio</html>").unwrap();
        std::fs::write(
            dir.path().join("silent-callback.html"),
            "<html>silent</html>",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("_app")).unwrap();
        std::fs::write(dir.path().join("_app/app.js"), "console.log(1);").unwrap();

        let app = attach_optional_ui_dir(
            Router::new().route("/health", get(|| async { "ok" })),
            dir.path().to_str(),
        )
        .layer(from_fn(
            middleware::security_headers::security_headers_middleware,
        ));

        // API 404 stays 404 with strict default-src 'none' CSP and DENY X-Frame-Options
        let api_res = app
            .clone()
            .oneshot(
                Request::get("/api/runtime/workspace")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(api_res.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            api_res.headers().get(CONTENT_SECURITY_POLICY).unwrap(),
            "default-src 'none'; frame-ancestors 'none'"
        );
        assert_eq!(api_res.headers().get("x-frame-options").unwrap(), "DENY");

        // Missing _app asset returns 404 instead of index.html
        let missing_asset = app
            .clone()
            .oneshot(
                Request::get("/_app/missing.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing_asset.status(), StatusCode::NOT_FOUND);

        // Static asset gets Studio CSP (with worker-src 'self' blob: and frame-ancestors 'none') and X-Frame-Options: DENY
        let asset_res = app
            .clone()
            .oneshot(Request::get("/_app/app.js").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(asset_res.status(), StatusCode::OK);
        let csp = asset_res
            .headers()
            .get(CONTENT_SECURITY_POLICY)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(csp.contains("'wasm-unsafe-eval'"), "{csp}");
        assert!(csp.contains("worker-src 'self' blob:"), "{csp}");
        assert!(csp.contains("frame-ancestors 'none'"), "{csp}");
        assert_eq!(asset_res.headers().get("x-frame-options").unwrap(), "DENY");

        // /silent-callback.html allows same-origin framing (SAMEORIGIN + frame-ancestors 'self') and blob workers
        let silent_res = app
            .clone()
            .oneshot(
                Request::get("/silent-callback.html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(silent_res.status(), StatusCode::OK);
        let silent_csp = silent_res
            .headers()
            .get(CONTENT_SECURITY_POLICY)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(
            silent_csp.contains("frame-ancestors 'self'"),
            "{silent_csp}"
        );
        assert!(
            silent_csp.contains("worker-src 'self' blob:"),
            "{silent_csp}"
        );
        assert!(silent_csp.contains("'wasm-unsafe-eval'"), "{silent_csp}");
        assert_eq!(
            silent_res.headers().get("x-frame-options").unwrap(),
            "SAMEORIGIN"
        );

        // Client-side SPA route falls back to index.html with Studio CSP and DENY X-Frame-Options
        let spa_res = app
            .oneshot(
                Request::get("/workflows/wf_123")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(spa_res.status(), StatusCode::OK);
        let spa_csp = spa_res
            .headers()
            .get(CONTENT_SECURITY_POLICY)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(spa_csp.contains("'wasm-unsafe-eval'"), "{spa_csp}");
        assert!(spa_csp.contains("font-src 'self' data:"), "{spa_csp}");
        assert!(spa_csp.contains("worker-src 'self' blob:"), "{spa_csp}");
        assert!(spa_csp.contains("frame-ancestors 'none'"), "{spa_csp}");
        assert_eq!(spa_res.headers().get("x-frame-options").unwrap(), "DENY");
    }
}

#[cfg(test)]
mod openapi_doc_tests {
    use super::*;

    #[test]
    fn openapi_contains_fixed_wrappers_and_m1_schemas() {
        let doc = std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(|| serde_json::to_value(ApiDoc::openapi()).expect("openapi serializes"))
            .expect("spawn openapi thread")
            .join()
            .expect("openapi thread completes");

        let paths = doc["paths"].as_object().expect("paths object");
        let schemas = doc["components"]["schemas"]
            .as_object()
            .expect("schemas object");

        // All 7 target endpoints have ApiResponse wrappers on 200 and ErrorResponse on errors.
        let instance_get = &paths["/api/runtime/workflows/instances/{instance_id}"]["get"];
        assert_eq!(
            instance_get["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/ApiResponse_WorkflowInstanceDto"
        );

        let replay_post = &paths["/api/runtime/workflows/instances/{instance_id}/replay"]["post"];
        assert_eq!(
            replay_post["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/ApiResponse_ReplayInstanceResponse"
        );

        for action in ["stop", "pause", "resume"] {
            let p = format!("/api/runtime/workflows/instances/{{instance_id}}/{action}");
            assert_eq!(
                paths[&p]["post"]["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
                "#/components/schemas/ApiResponse_InstanceCommandOutcomeDto",
                "missing ApiResponse<InstanceCommandOutcomeDto> on {p}"
            );
            assert_eq!(
                paths[&p]["post"]["responses"]["409"]["content"]["application/json"]["schema"]["$ref"],
                "#/components/schemas/ErrorResponse",
                "missing 409 ErrorResponse on {p}"
            );
        }

        assert_eq!(
            schemas["WorkflowInstanceDto"]["properties"]["status"]["$ref"],
            "#/components/schemas/RunStatus"
        );
        assert_eq!(
            schemas["LegacyWorkflowInstanceDto"]["properties"]["status"]["$ref"],
            "#/components/schemas/ExecutionStatus"
        );
        let attempt_props = schemas["RunStepAttempt"]["properties"].as_object().unwrap();
        assert!(attempt_props.contains_key("at"));
        assert!(attempt_props.contains_key("text"));
        let attempt_req = schemas["RunStepAttempt"]["required"].as_array().unwrap();
        assert!(attempt_req.iter().any(|v| v == "at"));
        assert!(attempt_req.iter().any(|v| v == "text"));
        assert!(
            schemas["ExecutionSummary"]["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "byDisplayStatus")
        );

        let runs_state = &paths["/api/runtime/runs/state"]["get"];
        assert_eq!(
            runs_state["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/ApiResponse_Vec_WorkflowState"
        );
        assert_eq!(
            runs_state["responses"]["500"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/ErrorResponse"
        );

        let runs_query = &paths["/api/runtime/runs/query"]["post"];
        assert_eq!(
            runs_query["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/ApiResponse_RunQueryResultDto"
        );
        assert_eq!(
            runs_query["responses"]["400"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/ErrorResponse"
        );

        for required in [
            "ReplayInstanceResponse",
            "InstanceCommandEffect",
            "InstanceCommandOutcomeDto",
            "RunQueryResultDto",
            "RunRange",
            "DecisionDto",
            "EnumOption",
        ] {
            assert!(
                schemas.contains_key(required),
                "missing component schema {required}"
            );
        }
        assert!(
            schemas["SchemaField"]["properties"]
                .as_object()
                .unwrap()
                .contains_key("enumOptions")
        );
    }

    fn collect_json_refs(value: &serde_json::Value, path: &str, out: &mut Vec<(String, String)>) {
        match value {
            serde_json::Value::Object(map) => {
                if let Some(ref_val) = map.get("$ref") {
                    let ref_str = ref_val
                        .as_str()
                        .unwrap_or_else(|| panic!("non-string $ref at {path}: {ref_val}"));
                    out.push((path.to_string(), ref_str.to_string()));
                }
                for (k, v) in map {
                    collect_json_refs(v, &format!("{path}.{k}"), out);
                }
            }
            serde_json::Value::Array(items) => {
                for (idx, item) in items.iter().enumerate() {
                    collect_json_refs(item, &format!("{path}[{idx}]"), out);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn openapi_has_no_dangling_refs_and_error_response_requires_code() {
        let doc = std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(|| serde_json::to_value(ApiDoc::openapi()).expect("openapi serializes"))
            .expect("spawn openapi thread")
            .join()
            .expect("openapi thread completes");

        let schemas = doc["components"]["schemas"]
            .as_object()
            .expect("schemas object");

        let mut refs = Vec::new();
        collect_json_refs(&doc, "", &mut refs);
        assert!(
            !refs.is_empty(),
            "expected OpenAPI document to contain $refs"
        );

        let mut dangling = Vec::new();
        for (path, target) in &refs {
            let Some(name) = target.strip_prefix("#/components/schemas/") else {
                dangling.push((path.clone(), target.clone()));
                continue;
            };
            if !schemas.contains_key(name) {
                dangling.push((path.clone(), target.clone()));
            }
        }
        assert!(
            dangling.is_empty(),
            "found dangling OpenAPI $refs: {dangling:?}"
        );

        let err_schema = &schemas["ErrorResponse"];
        let err_props = err_schema["properties"]
            .as_object()
            .expect("ErrorResponse.properties object");
        for prop in ["success", "error", "code", "message"] {
            assert!(
                err_props.contains_key(prop),
                "missing ErrorResponse.properties.{prop}"
            );
        }
        let err_required: Vec<&str> = err_schema["required"]
            .as_array()
            .expect("ErrorResponse.required array")
            .iter()
            .map(|v| v.as_str().expect("required field name string"))
            .collect();
        for req in ["success", "error", "code"] {
            assert!(
                err_required.contains(&req),
                "missing {req} in ErrorResponse.required: {err_required:?}"
            );
        }

        for expected in [
            "ConnectionErrorResponse",
            "Workspace",
            "Space",
            "Dimension",
            "SpacesResponse",
            "Rollup",
            "RollupResponse",
            "SpaceOverview",
            "GroupsResponse",
            "GroupRow",
            "AiUsageRollupResponse",
            "LlmModelsCatalogResponse",
            "StarterTemplatesResponse",
            "PublishedWorkflowAgentDto",
            "RunStepDecision",
            "People",
            "PlainErrorResponse",
            "SetupState",
            "OrganisationSuggestion",
            "CreateOrganisationResponse",
            "AiToolState",
            "GettingStarted",
            "SuggestionsResponse",
        ] {
            assert!(
                schemas.contains_key(expected),
                "missing component schema {expected}"
            );
        }

        let paths = doc["paths"].as_object().expect("paths object");
        for path in [
            "/api/runtime/workspace",
            "/api/runtime/spaces",
            "/api/runtime/spaces/{spaceId}",
            "/api/runtime/dimensions",
            "/api/runtime/spaces:batch",
            "/api/runtime/spaces/{spaceId}/overview",
            "/api/runtime/spaces/{spaceId}/rollup",
            "/api/runtime/spaces/{spaceId}/groups",
            "/api/runtime/spaces/{spaceId}/ai-usage",
            "/api/runtime/metadata/llm-models",
            "/api/runtime/templates",
            "/api/runtime/people",
            "/api/onboarding/setup",
            "/api/onboarding/setup/finish",
            "/api/onboarding/setup/skip",
            "/api/onboarding/structures/{structure}/suggestion",
            "/api/onboarding/organisation",
            "/api/onboarding/ai-tool",
            "/api/onboarding/getting-started",
            "/api/onboarding/getting-started/dismiss",
            "/api/onboarding/suggestions",
            "/api/runtime/blobs/upload-init",
            "/api/runtime/blobs/{blobId}/content",
            "/api/runtime/blobs/{blobId}/commit",
            "/api/runtime/blobs/{blobId}/meta",
            "/api/runtime/blobs/{blobId}/preview-url",
            "/blobs/preview/{token}",
            "/api/runtime/workspace/blob-storage",
            "/api/runtime/me",
            "/api/runtime/me/tenants",
            "/api/runtime/permissions",
            "/health",
            "/ready",
            "/api/runtime/workflows/{id}/dependencies",
            "/api/runtime/workflows/{id}/dependents",
            "/api/runtime/workflows/{workflowId}/instances/{instanceId}/scopes/{scopeId}/ancestors",
            "/api/runtime/workflows/{id}/versions/{version}/graph",
            "/api/runtime/events/http/{trigger_id}/{action}",
            "/api/runtime/events/http-sync/{workflow_id}",
        ] {
            assert!(paths.contains_key(path), "missing OpenAPI path {path}");
        }

        for excluded in [
            "/.well-known/oauth-protected-resource",
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-protected-resource/mcp/{tenant}",
            "/.well-known/openid-configuration",
            "/.well-known/oauth-authorization-server",
            "/api/runtime/_internal/components/status",
            "/api/runtime/openapi/docs.json",
        ] {
            assert!(
                !paths.contains_key(excluded),
                "internal/OIDC path {excluded} must remain excluded from OpenAPI"
            );
        }

        for method in ["get", "post", "put", "patch", "delete"] {
            assert!(
                paths["/api/runtime/events/http/{trigger_id}/{action}"]
                    .get(method)
                    .is_some(),
                "missing method {method} on /api/runtime/events/http/{{trigger_id}}/{{action}}"
            );
            let sync_op = &paths["/api/runtime/events/http-sync/{workflow_id}"][method];
            assert!(
                sync_op.is_object(),
                "missing method {method} on /api/runtime/events/http-sync/{{workflow_id}}"
            );
            let has_run_label = sync_op["parameters"]
                .as_array()
                .expect("http-sync parameters")
                .iter()
                .any(|p| p["name"] == "runLabel");
            assert!(
                has_run_label,
                "missing runLabel param on http-sync {method}"
            );
        }
        assert_eq!(
            paths["/api/runtime/events/http/{trigger_id}/{action}"]["post"]["operationId"],
            "capture_http_event"
        );
        assert_eq!(
            paths["/api/runtime/events/http-sync/{workflow_id}"]["post"]["operationId"],
            "run_workflow_sync_for_caller"
        );
        assert!(
            paths["/api/runtime/events/http/{trigger_id}/{action}"]["get"]
                .get("requestBody")
                .is_none()
        );
        assert!(
            paths["/api/runtime/events/http/{trigger_id}/{action}"]["delete"]
                .get("requestBody")
                .is_none()
        );
        assert!(
            paths["/api/runtime/events/http-sync/{workflow_id}"]["get"]
                .get("requestBody")
                .is_none()
        );
        assert!(
            paths["/api/runtime/events/http-sync/{workflow_id}"]["delete"]
                .get("requestBody")
                .is_none()
        );
        assert!(
            paths["/api/live/clients/{clientId}/topics"]["put"]["responses"]
                .get("400")
                .is_some(),
            "missing 400 response on put_client_topics"
        );
        let compile_params =
            paths["/api/runtime/workflows/{id}/versions/{version}/compile"]["post"]["parameters"]
                .as_array()
                .expect("compile params");
        assert!(compile_params.iter().any(|p| p["name"] == "id"));
        assert!(!compile_params.iter().any(|p| p["name"] == "workflow_id"));
        assert!(compile_params.iter().any(|p| p["name"] == "forceRecompile"));
        assert!(
            paths["/api/runtime/workflows/instances/{instance_id}"]["get"]["parameters"]
                .as_array()
                .expect("instance metrics params")
                .iter()
                .any(|p| p["name"] == "full")
        );
        assert!(
            paths["/api/runtime/workflows/{workflow_id}/instances/{instance_id}"]["get"]
                ["parameters"]
                .as_array()
                .expect("instance detail params")
                .iter()
                .any(|p| p["name"] == "full")
        );
    }

    #[tokio::test]
    async fn m2_onboarding_and_authz_router_contract() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;

        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused/unused")
            .expect("lazy pool");
        let engine = crate::engine::without_runtime();
        let (event_tx, _event_rx) = tokio::sync::mpsc::channel(1);
        let live_bus = crate::valkey::live_bus::LiveEventBus::new(None);
        let state = AppState {
            pool,
            valkey_conn: None,
            engine,
            agent_catalog: Arc::new(runtara_dsl::agent_meta::AgentCatalog::new()),
            events: product_events::ProductEventSink::new(event_tx),
            live_bus: live_bus.clone(),
            shutdown: crate::shutdown::ShutdownSignal::new(),
            auth_caps: crate::auth::AuthCapabilities::for_kind(crate::auth::AuthProviderKind::Oidc),
        };

        let inject_auth = |role: crate::authz::Role| {
            move |mut req: axum::extract::Request, next: axum::middleware::Next| {
                let mut auth_ctx = crate::auth::AuthContext::new(
                    "acme".to_string(),
                    "user-1".to_string(),
                    crate::auth::AuthMethod::Jwt,
                );
                auth_ctx.role = Some(role);
                req.extensions_mut().insert(auth_ctx);
                async move { runtara_store_postgres::tenant_scope::scoped("acme", next.run(req)).await }
            }
        };

        let build_router = |role: crate::authz::Role| {
            Router::new()
                .route(
                    "/api/onboarding/setup",
                    get(api::handlers::onboarding::get_setup)
                        .patch(api::handlers::onboarding::patch_setup),
                )
                .route(
                    "/api/onboarding/setup/finish",
                    post(api::handlers::onboarding::finish_setup),
                )
                .route(
                    "/api/onboarding/structures/{structure}/suggestion",
                    get(api::handlers::onboarding::get_organisation_suggestion),
                )
                .route(
                    "/api/onboarding/organisation",
                    post(api::handlers::onboarding::create_organisation),
                )
                .with_state(state.clone())
                .route_layer(from_fn(
                    crate::middleware::live_cursor::live_cursor_middleware,
                ))
                .route_layer(from_fn(crate::middleware::authorization::authorize()))
                .route_layer(from_fn(inject_auth(role)))
        };

        // 1. GET /api/onboarding/structures/team/suggestion emits Live-Cursor + ApiResponse<OrganisationSuggestion>
        let res = build_router(crate::authz::Role::Viewer)
            .oneshot(
                Request::get("/api/onboarding/structures/team/suggestion")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers()
                .get("Live-Cursor")
                .and_then(|v| v.to_str().ok()),
            Some("000000000000")
        );
        let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["success"], true);
        assert_eq!(json["data"]["structure"], "team");
        assert_eq!(json["data"]["dimensions"][0]["key"], "function");

        // 2. GET /api/onboarding/structures/clean/suggestion returns 404 with error + code + message
        let res = build_router(crate::authz::Role::Viewer)
            .oneshot(
                Request::get("/api/onboarding/structures/clean/suggestion")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024)
            .await
            .unwrap();
        let err_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(err_json["success"], false);
        assert_eq!(err_json["error"], "not_found");
        assert_eq!(err_json["code"], "not_found");
        assert!(err_json["message"].is_string());

        // 3. Member is denied 403 PERMISSION_DENIED on organisation and grouping:dismiss
        for (path, body) in [(
            "/api/onboarding/organisation",
            r#"{"structure":"clean","dimensions":[]}"#,
        )] {
            let res = build_router(crate::authz::Role::Member)
                .oneshot(
                    Request::post(path)
                        .header("content-type", "application/json")
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                res.status(),
                StatusCode::FORBIDDEN,
                "expected 403 on {path}"
            );
            let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024)
                .await
                .unwrap();
            let err_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(err_json["error"], "PERMISSION_DENIED");
            assert_eq!(err_json["code"], "PERMISSION_DENIED");
        }

        // 4. Member and Viewer are denied 403 PERMISSION_DENIED (with both error & code) when
        // patching company on PATCH /api/onboarding/setup.
        for role in [crate::authz::Role::Member, crate::authz::Role::Viewer] {
            for body in [r#"{"company":{"name":"Acme"}}"#] {
                let res = build_router(role)
                    .oneshot(
                        Request::patch("/api/onboarding/setup")
                            .header("content-type", "application/json")
                            .body(Body::from(body))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    res.status(),
                    StatusCode::FORBIDDEN,
                    "expected 403 for {role:?} on PATCH /api/onboarding/setup with {body}"
                );
                let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024)
                    .await
                    .unwrap();
                let err_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(err_json["success"], false);
                assert_eq!(err_json["error"], "PERMISSION_DENIED");
                assert_eq!(err_json["code"], "PERMISSION_DENIED");
                assert!(err_json["message"].is_string());
            }
        }

        // 5. Viewer clears the authorize gate (200) on PATCH /api/onboarding/setup (no company)
        // and POST /api/onboarding/setup/finish, while ReadOnly key
        // is still blocked 403 API_KEY_SCOPE_DENIED.
        let gate_app = |role: crate::authz::Role, scope: crate::authz::ApiKeyScope| {
            Router::new()
                .route(
                    "/api/onboarding/setup",
                    axum::routing::patch(|| async { StatusCode::OK }),
                )
                .route(
                    "/api/onboarding/setup/finish",
                    post(|| async { StatusCode::OK }),
                )
                .route_layer(from_fn(crate::middleware::authorization::authorize()))
                .route_layer(from_fn(
                    move |mut req: axum::extract::Request, next: axum::middleware::Next| {
                        let mut auth_ctx = crate::auth::AuthContext::new(
                            "acme".to_string(),
                            "user-1".to_string(),
                            crate::auth::AuthMethod::Jwt,
                        );
                        auth_ctx.role = Some(role);
                        auth_ctx.api_key_scope = scope;
                        req.extensions_mut().insert(auth_ctx);
                        next.run(req)
                    },
                ))
        };

        let res = gate_app(crate::authz::Role::Viewer, crate::authz::ApiKeyScope::Full)
            .oneshot(
                Request::patch("/api/onboarding/setup")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"page":2}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        let res = gate_app(crate::authz::Role::Viewer, crate::authz::ApiKeyScope::Full)
            .oneshot(
                Request::post("/api/onboarding/setup/finish")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        let res = gate_app(
            crate::authz::Role::Owner,
            crate::authz::ApiKeyScope::ReadOnly,
        )
        .oneshot(
            Request::patch("/api/onboarding/setup")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"page":2}"#))
                .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024)
            .await
            .unwrap();
        let err_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(err_json["error"], "API_KEY_SCOPE_DENIED");
        assert_eq!(err_json["code"], "API_KEY_SCOPE_DENIED");
    }

    /// Regression test for HF-1: `/api/runtime/events/http-sync/{workflow_id}` is
    /// mounted on the authenticated, `workflow:execute`-gated `tenant_routes` of
    /// `api_app` — never on the unauthenticated `event_routes` webhook router.
    #[tokio::test]
    async fn http_sync_on_public_api_app_requires_auth_and_workflow_execute() {
        use axum::body::Body;
        use axum::http::{Method, Request, StatusCode};
        use tower::ServiceExt;

        crate::config::init_for_test();

        struct RejectAllProvider;

        #[async_trait::async_trait]
        impl auth::AuthProvider for RejectAllProvider {
            async fn authenticate(
                &self,
                _headers: &axum::http::HeaderMap,
                _requested_tenant: Option<&str>,
            ) -> Result<auth::AuthContext, auth::AuthError> {
                Err(auth::AuthError::MissingToken)
            }

            fn kind(&self) -> auth::AuthProviderKind {
                auth::AuthProviderKind::Oidc
            }
        }

        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused/unused")
            .expect("lazy pool");
        let provider: Arc<dyn auth::AuthProvider> = Arc::new(RejectAllProvider);
        let auth_providers =
            auth::AuthProviders::for_test(provider.clone(), auth::AuthProviderKind::Oidc);
        let auth_state = auth::AuthState {
            door: auth::presented::Door::Api,
            provider: provider.clone(),
            pool: pool.clone(),
            valkey: None,
        };
        let mcp_auth_state = auth::AuthState {
            door: auth::presented::Door::Mcp,
            provider,
            pool: pool.clone(),
            valkey: None,
        };
        let (event_tx, _event_rx) = tokio::sync::mpsc::channel(1);
        let app = api_app(ApiParts {
            pool,
            engine: crate::engine::without_runtime(),
            intake: None,
            engine_is_elsewhere: true,
            agent_catalog: Arc::new(runtara_dsl::agent_meta::AgentCatalog::new()),
            events: product_events::ProductEventSink::new(event_tx),
            valkey_conn: None,
            auth_state,
            mcp_auth_state,
            auth_providers,
            oidc_cache: Arc::new(api::handlers::oidc_discovery::OidcDiscoveryCache::new(
                "https://issuer.example".to_string(),
            )),
            mcp_session_store: None,
            tenant_id: Some("acme".to_string()),
            live_bus: crate::valkey::live_bus::LiveEventBus::new(None),
            shutdown: crate::shutdown::ShutdownSignal::new(),
        });

        // 1. Unauthenticated requests to http-sync are rejected 401 (never fall
        //    through to `event_routes` / 503 NO_INTAKE) across all methods.
        for method in [
            Method::POST,
            Method::GET,
            Method::PUT,
            Method::DELETE,
            Method::PATCH,
        ] {
            let res = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method.clone())
                        .uri("/api/runtime/events/http-sync/wf-1")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                res.status(),
                StatusCode::UNAUTHORIZED,
                "unauthenticated {method} http-sync must be 401"
            );
        }

        // 2. Public trigger webhooks STILL route to `event_routes` (here 503 NO_INTAKE,
        //    not 401), confirming `/api/runtime/events/http/*` remains unauthenticated.
        let webhook_res = app
            .clone()
            .oneshot(
                Request::post("/api/runtime/events/http/trig-1/run")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(webhook_res.status(), StatusCode::SERVICE_UNAVAILABLE);

        // 3. Authenticated Viewer is denied 403 PERMISSION_DENIED on POST and GET.
        for method in [Method::POST, Method::GET] {
            let mut ctx = auth::AuthContext::new(
                "acme".to_string(),
                "viewer-1".to_string(),
                auth::AuthMethod::Jwt,
            );
            ctx.role = Some(crate::authz::Role::Viewer);
            let mut req = Request::builder()
                .method(method.clone())
                .uri("/api/runtime/events/http-sync/wf-1")
                .body(Body::empty())
                .unwrap();
            req.extensions_mut().insert(ctx);
            let res = app.clone().oneshot(req).await.unwrap();
            assert_eq!(
                res.status(),
                StatusCode::FORBIDDEN,
                "viewer {method} http-sync must be 403"
            );
            let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024)
                .await
                .unwrap();
            let err_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(err_json["code"], "PERMISSION_DENIED");
        }

        // 4. Owner with ReadOnly API key is denied 403 API_KEY_SCOPE_DENIED on POST and GET.
        for method in [Method::POST, Method::GET] {
            let mut ctx = auth::AuthContext::new(
                "acme".to_string(),
                "owner-1".to_string(),
                auth::AuthMethod::ApiKey,
            );
            ctx.role = Some(crate::authz::Role::Owner);
            ctx.api_key_scope = crate::authz::ApiKeyScope::ReadOnly;
            let mut req = Request::builder()
                .method(method.clone())
                .uri("/api/runtime/events/http-sync/wf-1")
                .body(Body::empty())
                .unwrap();
            req.extensions_mut().insert(ctx);
            let res = app.clone().oneshot(req).await.unwrap();
            assert_eq!(
                res.status(),
                StatusCode::FORBIDDEN,
                "read-only key {method} http-sync must be 403"
            );
            let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024)
                .await
                .unwrap();
            let err_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(err_json["code"], "API_KEY_SCOPE_DENIED");
        }

        // 5. Member with Full scope passes auth + authz and reaches Engine::run_sync
        //    (without_runtime() answers 503 NotConnected, distinct from 401/403/NO_INTAKE).
        let mut member = auth::AuthContext::new(
            "acme".to_string(),
            "member-1".to_string(),
            auth::AuthMethod::Jwt,
        );
        member.role = Some(crate::authz::Role::Member);
        let mut req = Request::post("/api/runtime/events/http-sync/wf-1")
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(member);
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
        let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024)
            .await
            .unwrap();
        let body_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_ne!(body_json["error"], "NO_INTAKE");
        assert!(
            body_json["message"]
                .as_str()
                .unwrap_or_default()
                .contains("Runtime client not configured"),
            "unexpected body: {body_json}"
        );
    }
}

#[cfg(test)]
mod release_components_tests {
    /// A components directory with runtara-integrations staged in
    /// (`RUNTARA_TEST_MERGED_COMPONENTS_DIR`) is one a server boots with: its
    /// agents are described, its connection types register, and every
    /// connection type an agent names is one the server knows.
    #[test]
    fn a_merged_components_directory_boots_its_registries() {
        let Some(dir) = std::env::var_os("RUNTARA_TEST_MERGED_COMPONENTS_DIR") else {
            eprintln!("skipped: RUNTARA_TEST_MERGED_COMPONENTS_DIR names no directory");
            return;
        };
        let described =
            runtara_component_host::agent_metadata::metadata_from_dir(std::path::Path::new(&dir))
                .expect("the directory's descriptions");
        runtara_connections::derived::register(described.declared_connection_types)
            .expect("connection types agents declare");
        let declared = super::register_declared_types(described.connection_types)
            .expect("connection types the release declares");
        assert!(declared > 0, "the directory declares no connection types");
        let catalog = runtara_connections::extractors::augment_catalog(&described.catalog);
        let mut unknown = Vec::new();
        for agent in catalog.agents() {
            for id in &agent.integration_ids {
                if runtara_connections::registry::find_connection_type(id).is_none() {
                    unknown.push(format!("{} names {id}", agent.id));
                }
            }
        }
        assert!(unknown.is_empty(), "{unknown:?}");
        // A platform OAuth app for a declared type is checked as one for a
        // compiled type was (`oauth-apps put`).
        if runtara_connections::declared::find("hubspot_private_app").is_some() {
            runtara_connections::oauth_apps::check_app(
                &runtara_connections::oauth_apps::NewOAuthApp {
                    id: "hubspot".into(),
                    integration_id: "hubspot_private_app".into(),
                    display_name: "HubSpot".into(),
                    client_id: "client".into(),
                    scopes: "oauth".into(),
                    required_scopes: String::new(),
                    parameters: serde_json::json!({}),
                },
            )
            .expect("a platform app for a declared type");
        }
        // The generic http agent accepts every declared type.
        let http = catalog
            .agents()
            .iter()
            .find(|agent| agent.id == "http")
            .expect("the http agent");
        for declared in runtara_connections::declared::all() {
            assert!(
                http.integration_ids.iter().any(|id| id == declared.id()),
                "http does not accept {}",
                declared.id()
            );
        }
        eprintln!(
            "{} agents, {declared} declared connection types",
            catalog.agents().len()
        );
    }
}

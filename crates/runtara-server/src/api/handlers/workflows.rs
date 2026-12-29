//! Workflow HTTP Handlers
//!
//! Thin HTTP layer that:
//! - Extracts HTTP parameters (path, query, body, headers)
//! - Validates tenant authentication
//! - Delegates business logic to WorkflowService
//! - Maps service errors to HTTP status codes
//! - Returns standardized API responses

use crate::engine::Engine;
use axum::{
    extract::{Extension, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;
use tracing::instrument;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::api::dto::common::{ApiResponse, ErrorResponse};
use crate::api::dto::workflows::{
    CheckpointMetadataDto, CompileWorkflowResponse, ExecuteWorkflowRequest,
    ExecuteWorkflowResponse, FoldersResponse, GetDependenciesResponse, GetDependentsResponse,
    InstanceCommandOutcomeDto, ListCheckpointsQuery, ListCheckpointsResponse, ListInstancesQuery,
    MoveWorkflowRequest, MoveWorkflowResponse, PageWorkflowDto, PageWorkflowInstanceHistoryDto,
    RenameFolderRequest, RenameFolderResponse, ReplayInstanceResponse,
    UpdateWorkflowPlacementRequest, VersionSchemasResponse, WorkflowDependency, WorkflowDependent,
    WorkflowDto, WorkflowInstanceDto, WorkflowValidationErrorResponse, WorkflowVersionInfoDto,
    validate_workflow_inputs,
};
use crate::api::handlers::common::{execution_error_response, execution_error_response_with};
use crate::api::repositories::workflows::WorkflowRepository;
use crate::api::services::live_events;
use crate::api::services::workflows::{ServiceError, WorkflowService};
use crate::auth::AuthContext;
use crate::middleware::tenant_auth::Source;
use crate::product_events::{EventType, ProductEvent, ProductEventSink};
use crate::valkey::live_bus::LiveEventBus;
use crate::workers::execution_engine::{
    CommandEffect, PauseOutcome, QueueRequest, ResumeOutcome, StopOutcome, TriggerSource,
};

use crate::types::MemoryTier;

// ============================================================================
// Request/Response Types
// ============================================================================

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct CreateWorkflowRequest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Linear memory a run may use, in MiB (default 256).
    #[serde(default)]
    #[serde(rename = "memoryMb")]
    pub memory_mb: Option<u32>,
    /// Deprecated: a memory preset (S 8, M 64, L 128, XL 256 MiB). Use `memoryMb`.
    #[serde(default)]
    #[serde(rename = "memoryTier")]
    pub memory_tier: Option<MemoryTier>,
    /// Capability id override (lowercase kebab, ≤64 chars). Auto-derived from
    /// the name when absent; a supplied slug that is taken or reserved is a 409.
    #[serde(default)]
    pub slug: Option<String>,
    /// Folder to create the workflow in. Must start and end with '/'
    /// (e.g. "/Sales/Q3/"); defaults to the root folder when absent.
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default, rename = "spaceId")]
    pub space_id: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// Lisp source for the first version, validated as an update's is. Without it the first
    /// version is empty.
    #[serde(default, rename = "lispSource")]
    pub lisp_source: Option<String>,
    /// Canvas layout sidecar for `lispSource`.
    #[serde(default, rename = "layoutSidecar")]
    pub layout_sidecar: Option<Value>,
}

#[derive(Debug, Deserialize, Default, ToSchema)]
pub struct CreateWorkflowQuery {
    pub view: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct UpdateWorkflowSlugRequest {
    /// The new slug (lowercase kebab, ≤64 chars, per-tenant unique).
    pub slug: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct UpdateWorkflowRequest {
    /// Refused: a workflow version is Lisp source (`lispSource`). Kept only
    /// so a client that still sends it is told so.
    #[serde(default, rename = "executionGraph")]
    pub execution_graph: Option<Value>,
    /// Native DSL 4.0 Lisp workflow source. When provided, `executionGraph` is ignored
    /// and metadata/validation/compilation run directly on the Lisp AST.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "lispSource"
    )]
    pub lisp_source: Option<String>,
    /// Optional visual canvas layout sidecar decoupled from `lispSource`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "layoutSidecar"
    )]
    pub layout_sidecar: Option<Value>,
    /// Linear memory a run may use, in MiB (optional, keeps existing if not provided).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "memoryMb")]
    pub memory_mb: Option<u32>,
    /// Deprecated: a memory preset (S 8, M 64, L 128, XL 256 MiB). Use `memoryMb`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "memoryTier")]
    pub memory_tier: Option<MemoryTier>,
    /// With `lispSource`: the version and checksum the caller last read. The
    /// write is refused with `409 source_conflict` (and the current source)
    /// when the version it would replace or follow no longer matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<crate::api::repositories::workflows::SourceBase>,
}

/// A workflow version is Lisp source: `executionGraph` is refused, and
/// `lispSource` is required.
fn lisp_source_only(request: &UpdateWorkflowRequest) -> Result<String, (StatusCode, Json<Value>)> {
    let refuse = |message: &str| {
        Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "success": false,
                "error": "validation_error",
                "code": "validation_error",
                "message": message,
            })),
        ))
    };
    if request.execution_graph.is_some() {
        return refuse(
            "executionGraph is not accepted: a workflow version is Lisp source. Send lispSource.",
        );
    }
    match &request.lisp_source {
        Some(source) => Ok(source.clone()),
        None => refuse("lispSource is required"),
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ListWorkflowsQuery {
    /// Page number (0-based, default: 0)
    pub page: Option<i32>,
    #[serde(rename = "pageSize")]
    pub page_size: Option<i32>,
    /// Alias for `pageSize` (clamped 1..=200)
    pub size: Option<i32>,
    /// Filter by folder path (e.g., "/Sales/")
    /// If not provided, returns all workflows (backward compatible)
    pub path: Option<String>,
    /// If true and path is provided, includes workflows in subfolders
    #[serde(default)]
    pub recursive: bool,
    /// Search workflows by name (case-insensitive substring match)
    pub search: Option<String>,
    /// Alias for `search`
    pub q: Option<String>,
    /// Optional view mode (`summary` returns `Page<WorkflowSummary>`)
    pub view: Option<String>,
    /// Space filter when `view=summary`
    #[serde(rename = "spaceId")]
    pub space_id: Option<String>,
    /// Cut filter when `view=summary`
    pub cut: Option<String>,
    /// Include descendant spaces when `spaceId` is set
    pub deep: Option<bool>,
    /// Optional flag filter (`attention`)
    pub flag: Option<String>,
    /// Optional sort (`lastRun` | `name`)
    pub sort: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct GetWorkflowQuery {
    #[serde(rename = "versionNumber")]
    pub version_number: Option<i32>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CloneWorkflowRequest {
    pub name: String,
    #[serde(default)]
    pub space_id: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ExecuteWorkflowQuery {
    /// Specific version number to execute (defaults to active version)
    #[serde(default)]
    #[schema(value_type = Option<i32>)]
    pub version: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CompileWorkflowQuery {
    /// Force deleting any existing compiled artifact before compiling.
    #[serde(default, rename = "forceRecompile")]
    pub force_recompile: Option<bool>,
}

// ============================================================================
// HTTP Handlers
// ============================================================================

/// Create a new workflow with auto-generated ID
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/create",
    request_body = CreateWorkflowRequest,
    responses(
        (status = 200, description = "Workflow created successfully", body = ApiResponse<WorkflowDto>),
        (status = 400, description = "Validation error", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(pool, engine, request, agent_catalog, events, ctx, source), fields(workflow_name = %request.name))]
#[allow(clippy::too_many_arguments)]
pub async fn create_workflow_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    crate::middleware::tenant_auth::CallerId(user_id): crate::middleware::tenant_auth::CallerId,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(agent_catalog): State<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
    State(events): State<ProductEventSink>,
    State(live_bus): State<Arc<LiveEventBus>>,
    Extension(ctx): Extension<AuthContext>,
    Source(source): Source,
    Query(query): Query<CreateWorkflowQuery>,
    Json(request): Json<CreateWorkflowRequest>,
) -> (StatusCode, Json<Value>) {
    let space_service = crate::api::services::spaces::SpaceService::new(
        crate::api::repositories::spaces::SpaceRepository::new(pool.clone()),
    );
    let (resolved_space, resolved_tags) = match space_service
        .validate_space_and_tags(
            &tenant_id,
            request.space_id.as_deref(),
            request.tags.as_deref(),
            true,
        )
        .await
    {
        Ok(pair) => pair,
        Err(err) => return err.into_http_response(),
    };

    // Create repository and service
    let repository = Arc::new(WorkflowRepository::new(pool.clone()));
    let service = WorkflowService::new(repository, engine.clone(), agent_catalog.clone());

    // Delegate to service
    match service
        .create_workflow(
            &tenant_id,
            request.name,
            request.description,
            crate::types::requested_memory_mb(request.memory_mb, request.memory_tier),
            &user_id,
            request.slug,
            request.path,
            resolved_space,
            resolved_tags,
            request.lisp_source,
            request.layout_sidecar,
        )
        .await
    {
        Ok(workflow_dto) => {
            events.emit(
                ProductEvent::from_auth(EventType::WorkflowCreated, &ctx)
                    .resource(workflow_dto.id.as_str(), "workflow")
                    .source(source),
            );
            // Creating a workflow also creates its first immutable version row — the same
            // "a new workflow version was created" transition `update_workflow_handler` reports
            // for every subsequent version.
            events.emit(
                ProductEvent::from_auth(EventType::WorkflowVersionRegistered, &ctx)
                    .resource(workflow_dto.id.as_str(), "workflow")
                    .properties(json!({ "version": workflow_dto.last_version_number }))
                    .source(source),
            );
            live_events::publish_workflow_changed(
                &pool,
                engine.as_ref(),
                live_bus.as_ref(),
                &tenant_id,
                &workflow_dto.id,
                None,
                &[],
            )
            .await;
            if query.view.as_deref() == Some("summary")
                && let Ok(Some(summary)) = space_service
                    .get_workflow_summary(&tenant_id, engine.as_ref(), &workflow_dto.id)
                    .await
            {
                let response =
                    ApiResponse::success_with_message("Workflow created successfully", summary);
                return (
                    StatusCode::OK,
                    Json(serde_json::to_value(response).unwrap()),
                );
            }
            let response =
                ApiResponse::success_with_message("Workflow created successfully", workflow_dto);
            (
                StatusCode::OK,
                Json(serde_json::to_value(response).unwrap()),
            )
        }
        Err(e) => map_service_error_to_response(e),
    }
}

/// What an update answers: the version it stored, as a number, as compiling and
/// setting the current version take it.
fn saved_version_response(
    workflow_id: &str,
    version: i32,
    warnings: &[String],
    compilation_status: &str,
) -> Value {
    json!({
        "success": true,
        "message": "Workflow saved successfully",
        "workflowId": workflow_id,
        "version": version,
        "timestamp": chrono::Utc::now().to_rfc3339(),
        "warnings": warnings,
        "compilation": {
            "status": compilation_status
        }
    })
}

/// Update a workflow by creating a new version
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/{id}/update",
    request_body = UpdateWorkflowRequest,
    params(
        ("id" = String, Path, description = "Workflow identifier")
    ),
    responses(
        (status = 200, description = "Workflow version stored successfully", body = Value),
        (status = 400, description = "Workflow validation error with step context", body = WorkflowValidationErrorResponse),
        (status = 404, description = "Workflow not found", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
#[allow(clippy::too_many_arguments)]
pub async fn update_workflow_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    crate::middleware::tenant_auth::Caller { user_id, role }: crate::middleware::tenant_auth::Caller,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(agent_catalog): State<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
    Path(workflow_id): Path<String>,
    State(events): State<ProductEventSink>,
    State(live_bus): State<Arc<LiveEventBus>>,
    Extension(ctx): Extension<AuthContext>,
    Source(source): Source,
    Json(request): Json<UpdateWorkflowRequest>,
) -> (StatusCode, Json<Value>) {
    // Create repositories and service
    let repository = Arc::new(WorkflowRepository::new(pool.clone()));

    // Own-scoped authorization: a Member may update only workflows they created. Dormant
    // unless membership enforcement is Required (Owner/Admin and non-SaaS modes pass).
    let owner = repository
        .owner(&tenant_id, &workflow_id)
        .await
        .ok()
        .flatten();
    if let Err(denial) = crate::middleware::authorization::require_ownership(
        &tenant_id,
        role,
        crate::authz::Permission::WorkflowUpdate,
        owner.as_deref(),
        &user_id,
    ) {
        return (StatusCode::FORBIDDEN, Json(denial.json_body()));
    }

    let service = WorkflowService::new(repository.clone(), engine.clone(), agent_catalog.clone());

    let memory_mb = crate::types::requested_memory_mb(request.memory_mb, request.memory_tier);
    let lisp_source = match lisp_source_only(&request) {
        Ok(source) => source,
        Err(refusal) => return refusal,
    };
    let update_res = service
        .update_lisp_workflow(
            &tenant_id,
            &workflow_id,
            lisp_source,
            request.layout_sidecar,
            memory_mb,
            request.base,
        )
        .await;

    let (version_num, warnings) = match update_res {
        Ok(result) => {
            events.emit(
                ProductEvent::from_auth(EventType::WorkflowUpdated, &ctx)
                    .resource(&workflow_id, "workflow")
                    .source(source),
            );
            // Distinct from `workflow.updated`: this handler always creates a new immutable
            // version row (unlike `patch_version_graph_handler`, which mutates one in place and
            // does not create a version), so this is the one place that genuinely reports
            // "a new workflow version was created".
            events.emit(
                ProductEvent::from_auth(EventType::WorkflowVersionRegistered, &ctx)
                    .resource(&workflow_id, "workflow")
                    .properties(json!({ "version": result.0 }))
                    .source(source),
            );
            result
        }
        Err(e) => return map_service_error_to_response(e),
    };

    // Queue compilation asynchronously instead of blocking
    // The compilation worker will process this in the background
    let compilation_status = if engine.queues_compilations() {
        // This compile is a side effect of the update — hand the worker a pre-built event
        // attributed to the updating caller/surface, so the resulting `workflow.compiled` is
        // not an anonymous worker event.
        let compiled_event = ProductEvent::from_auth(EventType::WorkflowCompiled, &ctx)
            .resource(&workflow_id, "workflow")
            .source(source);
        match engine
            .enqueue_compilation(
                &tenant_id,
                &workflow_id,
                version_num,
                false,
                Some(compiled_event),
            )
            .await
        {
            Ok(enqueued) => {
                // Stamp a "queued" progress entry so the frontend's first
                // poll sees a real stage instead of `unknown`.
                engine
                    .mark_compilation_queued(&tenant_id, &workflow_id, version_num)
                    .await;
                if enqueued {
                    "queued"
                } else {
                    "already_pending"
                }
            }
            Err(e) => {
                tracing::warn!(
                    tenant_id = %tenant_id,
                    workflow_id = %workflow_id,
                    version = version_num,
                    error = %e,
                    "Failed to queue compilation, it will need to be triggered manually"
                );
                "queue_failed"
            }
        }
    } else {
        // Valkey not configured - compilation must be triggered manually
        tracing::warn!(
            tenant_id = %tenant_id,
            workflow_id = %workflow_id,
            version = version_num,
            "Valkey not configured, compilation must be triggered manually"
        );
        "manual_required"
    };

    let response = saved_version_response(&workflow_id, version_num, &warnings, compilation_status);
    live_events::publish_workflow_changed(
        &pool,
        engine.as_ref(),
        live_bus.as_ref(),
        &tenant_id,
        &workflow_id,
        None,
        &[],
    )
    .await;
    (StatusCode::OK, Json(response))
}

/// Patch a workflow version's execution graph in-place (no new version created)
#[utoipa::path(
    put,
    path = "/api/runtime/workflows/{id}/versions/{version}/graph",
    request_body = UpdateWorkflowRequest,
    params(
        ("id" = String, Path, description = "Workflow identifier"),
        ("version" = i32, Path, description = "Version number to patch")
    ),
    responses(
        (status = 200, description = "Version graph updated in-place", body = Value),
        (status = 400, description = "Validation error", body = Value),
        (status = 404, description = "Version not found", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
#[allow(clippy::too_many_arguments)]
pub async fn patch_version_graph_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    crate::middleware::tenant_auth::Caller { user_id, role }: crate::middleware::tenant_auth::Caller,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(agent_catalog): State<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
    State(events): State<ProductEventSink>,
    State(live_bus): State<Arc<LiveEventBus>>,
    Extension(ctx): Extension<AuthContext>,
    Source(source): Source,
    Path((workflow_id, version)): Path<(String, i32)>,
    Json(request): Json<UpdateWorkflowRequest>,
) -> (StatusCode, Json<Value>) {
    let repository = Arc::new(WorkflowRepository::new(pool.clone()));

    // Own-scoped authorization: a Member may edit only workflows they created.
    let owner = repository
        .owner(&tenant_id, &workflow_id)
        .await
        .ok()
        .flatten();
    if let Err(denial) = crate::middleware::authorization::require_ownership(
        &tenant_id,
        role,
        crate::authz::Permission::WorkflowUpdate,
        owner.as_deref(),
        &user_id,
    ) {
        return (StatusCode::FORBIDDEN, Json(denial.json_body()));
    }

    let service = WorkflowService::new(repository, engine.clone(), agent_catalog.clone());

    let lisp_source = match lisp_source_only(&request) {
        Ok(source) => source,
        Err(refusal) => return refusal,
    };
    let patch_res = service
        .patch_version_lisp(
            &tenant_id,
            &workflow_id,
            version,
            lisp_source,
            request.layout_sidecar,
            request.base,
        )
        .await;

    let warnings = match patch_res {
        Ok(warnings) => warnings,
        Err(e) => return map_service_error_to_response(e),
    };

    events.emit(
        ProductEvent::from_auth(EventType::WorkflowUpdated, &ctx)
            .resource(&workflow_id, "workflow")
            .source(source)
            .properties(json!({ "version": version })),
    );
    live_events::publish_workflow_changed(
        &pool,
        engine.as_ref(),
        live_bus.as_ref(),
        &tenant_id,
        &workflow_id,
        None,
        &[],
    )
    .await;

    let response = json!({
        "success": true,
        "message": "Version graph updated in-place",
        "workflowId": workflow_id,
        "version": version,
        "timestamp": chrono::Utc::now().to_rfc3339(),
        "warnings": warnings,
    });
    (StatusCode::OK, Json(response))
}

/// Update a workflow's slug — the stable capability id a workflow-as-agent
/// exports. Identity-level write (never rides the graph-JSON path); always
/// allowed — a parent that composed `agent-<oldslug>` keeps that pin until it
/// recompiles.
#[utoipa::path(
    put,
    path = "/api/runtime/workflows/{id}/slug",
    request_body = UpdateWorkflowSlugRequest,
    params(
        ("id" = String, Path, description = "Workflow identifier")
    ),
    responses(
        (status = 200, description = "Slug updated successfully", body = Value),
        (status = 400, description = "Invalid slug", body = Value),
        (status = 404, description = "Workflow not found", body = Value),
        (status = 409, description = "Slug already taken or reserved", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
#[allow(clippy::too_many_arguments)]
#[instrument(skip(pool, engine, request, agent_catalog, live_bus, user_id, role), fields(workflow_id = %workflow_id))]
pub async fn update_workflow_slug_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    crate::middleware::tenant_auth::Caller { user_id, role }: crate::middleware::tenant_auth::Caller,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(agent_catalog): State<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
    State(live_bus): State<Arc<LiveEventBus>>,
    Path(workflow_id): Path<String>,
    Json(request): Json<UpdateWorkflowSlugRequest>,
) -> (StatusCode, Json<Value>) {
    let repository = Arc::new(WorkflowRepository::new(pool.clone()));

    // Own-scoped authorization: a Member may edit only workflows they created.
    let owner = repository
        .owner(&tenant_id, &workflow_id)
        .await
        .ok()
        .flatten();
    if let Err(denial) = crate::middleware::authorization::require_ownership(
        &tenant_id,
        role,
        crate::authz::Permission::WorkflowUpdate,
        owner.as_deref(),
        &user_id,
    ) {
        return (StatusCode::FORBIDDEN, Json(denial.json_body()));
    }

    let service = WorkflowService::new(repository, engine.clone(), agent_catalog.clone());
    match service
        .update_workflow_slug(&tenant_id, &workflow_id, &request.slug)
        .await
    {
        Ok(slug) => {
            live_events::publish_workflow_changed(
                &pool,
                engine.as_ref(),
                live_bus.as_ref(),
                &tenant_id,
                &workflow_id,
                None,
                &[],
            )
            .await;
            (
                StatusCode::OK,
                Json(json!({
                    "success": true,
                    "message": "Slug updated successfully",
                    "data": { "slug": slug }
                })),
            )
        }
        Err(e) => map_service_error_to_response(e),
    }
}

/// Publish a workflow AS an agent: compile the current (or latest) version
/// with the PublishedAgent ABI, synthesize catalog metadata from its
/// input/output schemas, and stage both into the tenant's workflow-agent dir.
/// Any parent workflow can then target it as `agentId: <slug>,
/// capabilityId: "run"`.
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/{id}/publish-agent",
    params(
        ("id" = String, Path, description = "Workflow identifier")
    ),
    responses(
        (status = 200, description = "Workflow published as agent", body = Value),
        (status = 404, description = "Workflow not found", body = Value),
        (status = 409, description = "Workflow has no slug", body = Value),
        (status = 422, description = "The workflow cannot be published as an agent as authored (code WORKFLOW_AGENT_NOT_PUBLISHABLE)", body = Value),
        (status = 500, description = "Compilation or staging failed", body = Value)
    ),
    tag = "workflow-controller"
)]
#[allow(clippy::too_many_arguments)]
#[instrument(skip(pool, engine, live_bus, user_id, role), fields(workflow_id = %workflow_id))]
pub async fn publish_workflow_agent_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    crate::middleware::tenant_auth::Caller { user_id, role }: crate::middleware::tenant_auth::Caller,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(live_bus): State<Arc<LiveEventBus>>,
    Path(workflow_id): Path<String>,
) -> (StatusCode, Json<Value>) {
    let repository = Arc::new(WorkflowRepository::new(pool.clone()));

    // Own-scoped authorization, like every other workflow mutation.
    let owner = repository
        .owner(&tenant_id, &workflow_id)
        .await
        .ok()
        .flatten();
    if let Err(denial) = crate::middleware::authorization::require_ownership(
        &tenant_id,
        role,
        crate::authz::Permission::WorkflowUpdate,
        owner.as_deref(),
        &user_id,
    ) {
        return (StatusCode::FORBIDDEN, Json(denial.json_body()));
    }

    // The slug is the capability id — a publish without one is ambiguous.
    let slug = match repository.get_slug(&tenant_id, &workflow_id).await {
        Ok(Some(slug)) => slug,
        Ok(None) => {
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "success": false,
                    "error": "missing_slug",
                    "code": "missing_slug",
                    "message": "Workflow has no slug; set one via PUT /api/runtime/workflows/{id}/slug before publishing"
                })),
            );
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "success": false,
                    "error": "internal_error",
                    "code": "internal_error",
                    "message": format!("Failed to load slug: {e}")
                })),
            );
        }
    };

    // Publish the CURRENT (or latest) version — the same resolution execute uses.
    let version = match repository
        .get_current_or_latest_version(&tenant_id, &workflow_id)
        .await
    {
        Ok(Some(version)) => version,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "success": false,
                    "error": "not_found",
                    "code": "not_found",
                    "message": "Workflow not found"
                })),
            );
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "success": false,
                    "error": "internal_error",
                    "code": "internal_error",
                    "message": format!("Failed to resolve version: {e}")
                })),
            );
        }
    };

    match engine
        .publish_workflow_agent(&tenant_id, &workflow_id, version, slug)
        .await
    {
        Ok(result) => {
            live_events::publish_workflow_changed(
                &pool,
                engine.as_ref(),
                live_bus.as_ref(),
                &tenant_id,
                &workflow_id,
                None,
                &[],
            )
            .await;
            (
                StatusCode::OK,
                Json(json!({
                    "success": true,
                    "message": "Workflow published as agent",
                    "data": result
                })),
            )
        }
        Err(e) => {
            use crate::api::services::compilation::ServiceError as CompilationServiceError;
            match &e {
                CompilationServiceError::NotFound(_) => (
                    StatusCode::NOT_FOUND,
                    Json(json!({
                        "success": false,
                        "error": "not_found",
                        "code": "not_found",
                        "message": e.to_string()
                    })),
                ),
                // The graph or slug is the problem, not the server.
                CompilationServiceError::WorkflowAuthoringError(_) => (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({
                        "success": false,
                        "error": "WORKFLOW_AGENT_NOT_PUBLISHABLE",
                        "code": "WORKFLOW_AGENT_NOT_PUBLISHABLE",
                        "message": e.to_string()
                    })),
                ),
                _ => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({
                        "success": false,
                        "error": "internal_error",
                        "code": "internal_error",
                        "message": e.to_string()
                    })),
                ),
            }
        }
    }
}

/// Unpublish a workflow-agent: take the workflow's published agent out of the
/// tenant's catalog, so no workflow can be compiled with it any more. The
/// workflow stays, with its slug; parents that already composed the agent keep
/// their copy, as when the workflow is deleted. Unpublishing what is not
/// published does nothing.
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/{id}/unpublish-agent",
    params(("id" = String, Path, description = "Workflow ID")),
    responses(
        (status = 200, description = "Not published as an agent any more", body = Value),
        (status = 403, description = "Not allowed to change this workflow", body = Value),
        (status = 409, description = "Workflow has no slug", body = Value),
        (status = 500, description = "Unstaging failed", body = Value)
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(pool, engine, live_bus, user_id, role), fields(workflow_id = %workflow_id))]
pub async fn unpublish_workflow_agent_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    crate::middleware::tenant_auth::Caller { user_id, role }: crate::middleware::tenant_auth::Caller,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(live_bus): State<Arc<LiveEventBus>>,
    Path(workflow_id): Path<String>,
) -> (StatusCode, Json<Value>) {
    let repository = Arc::new(WorkflowRepository::new(pool.clone()));
    let owner = repository
        .owner(&tenant_id, &workflow_id)
        .await
        .ok()
        .flatten();
    if let Err(denial) = crate::middleware::authorization::require_ownership(
        &tenant_id,
        role,
        crate::authz::Permission::WorkflowUpdate,
        owner.as_deref(),
        &user_id,
    ) {
        return (StatusCode::FORBIDDEN, Json(denial.json_body()));
    }
    let slug = match repository.get_slug(&tenant_id, &workflow_id).await {
        Ok(Some(slug)) => slug,
        Ok(None) => {
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "success": false,
                    "error": "missing_slug",
                    "code": "missing_slug",
                    "message": "Workflow has no slug, so it is not published as an agent"
                })),
            );
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "success": false,
                    "error": "internal_error",
                    "code": "internal_error",
                    "message": format!("Failed to load slug: {e}")
                })),
            );
        }
    };
    match engine.unstage_workflow_agent(&tenant_id, &slug).await {
        Ok(()) => {
            live_events::publish_workflow_changed(
                &pool,
                engine.as_ref(),
                live_bus.as_ref(),
                &tenant_id,
                &workflow_id,
                None,
                &[],
            )
            .await;
            (
                StatusCode::OK,
                Json(json!({
                    "success": true,
                    "message": "Workflow is not published as an agent",
                    "data": {"slug": slug}
                })),
            )
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "success": false,
                "error": "internal_error",
                "code": "internal_error",
                "message": format!("Failed to unpublish: {e}")
            })),
        ),
    }
}

/// List all workflows for a tenant with pagination and optional folder filtering
#[utoipa::path(
    get,
    path = "/api/runtime/workflows",
    params(
        ("page" = Option<i32>, Query, description = "Page number (0-based, default: 0)"),
        ("pageSize" = Option<i32>, Query, description = "Page size (default: 20, max: 100)"),
        ("size" = Option<i32>, Query, description = "Alias for pageSize (clamped 1..=200)"),
        ("path" = Option<String>, Query, description = "Filter by folder path (e.g., '/Sales/'). If not provided, returns all workflows."),
        ("recursive" = Option<bool>, Query, description = "If true and path is provided, includes workflows in subfolders (default: false)"),
        ("search" = Option<String>, Query, description = "Search workflows by name (case-insensitive substring match)"),
        ("q" = Option<String>, Query, description = "Alias for search"),
        ("view" = Option<String>, Query, description = "Optional view mode (`summary` returns `Page<WorkflowSummary>`)"),
        ("spaceId" = Option<String>, Query, description = "Space filter when `view=summary`"),
        ("cut" = Option<String>, Query, description = "Cut filter when `view=summary`"),
        ("deep" = Option<bool>, Query, description = "Include descendant spaces when `spaceId` is set"),
        ("flag" = Option<String>, Query, description = "Optional flag filter (`attention`)"),
        ("sort" = Option<String>, Query, description = "Optional sort (`lastRun` | `name`)")
    ),
    responses(
        (status = 200, description = "List of workflows retrieved successfully", body = ApiResponse<PageWorkflowDto>),
        (status = 400, description = "Invalid path format", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
pub async fn list_workflows_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(agent_catalog): State<Arc<runtara_dsl::agent_meta::AgentCatalog>>,

    Query(query): Query<ListWorkflowsQuery>,
) -> (StatusCode, Json<Value>) {
    if query.view.as_deref() == Some("summary") {
        let space_service = crate::api::services::spaces::SpaceService::new(
            crate::api::repositories::spaces::SpaceRepository::new(pool.clone()),
        );
        let page = query.page.and_then(|p| u32::try_from(p).ok());
        let size = query
            .size
            .or(query.page_size)
            .map(|s| s.clamp(1, 200) as u32);
        let q = query.q.as_deref().or(query.search.as_deref());
        return match space_service
            .list_workflow_summaries(
                &tenant_id,
                engine.as_ref(),
                query.space_id.as_deref(),
                query.cut.as_deref(),
                query.deep,
                q,
                query.flag.as_deref(),
                query.sort.as_deref(),
                page,
                size,
            )
            .await
        {
            Ok(page_dto) => {
                let response = ApiResponse::success(page_dto);
                (
                    StatusCode::OK,
                    Json(serde_json::to_value(response).unwrap()),
                )
            }
            Err(err) => err.into_http_response(),
        };
    }

    let handler_start = std::time::Instant::now();

    // Create repository and service
    let repository = Arc::new(WorkflowRepository::new(pool.clone()));
    let service = WorkflowService::new(repository, engine.clone(), agent_catalog.clone());

    // Delegate to service with pagination (0-based pages; the service normalizes)
    let page = query.page.unwrap_or(0);
    let page_size = query.size.or(query.page_size).unwrap_or(20);
    let search = query.q.as_deref().or(query.search.as_deref());

    let query_start = std::time::Instant::now();

    match service
        .list_workflows(
            &tenant_id,
            page,
            page_size,
            query.path.as_deref(),
            query.recursive,
            search,
        )
        .await
    {
        Ok((mut workflows, total, current_page, current_page_size)) => {
            let agents = engine.workflow_agents(&tenant_id).await;
            let published_by_wf =
                crate::api::services::spaces::published_agents_by_workflow(&agents);
            for dto in &mut workflows {
                dto.published_agent = published_by_wf.get(&dto.id).cloned();
            }
            let query_duration = query_start.elapsed();
            let total_duration = handler_start.elapsed();
            tracing::debug!(
                query_ms = query_duration.as_millis(),
                total_ms = total_duration.as_millis(),
                workflow_count = workflows.len(),
                total_count = total,
                "list_workflows: completed"
            );
            let page_dto = PageWorkflowDto::new(workflows, total, current_page, current_page_size);
            let response = ApiResponse::success(page_dto);
            (
                StatusCode::OK,
                Json(serde_json::to_value(response).unwrap()),
            )
        }
        Err(e) => {
            let query_duration = query_start.elapsed();
            let total_duration = handler_start.elapsed();
            tracing::error!(
                query_ms = query_duration.as_millis(),
                total_ms = total_duration.as_millis(),
                error = %e,
                "list_workflows: failed"
            );
            map_service_error_to_response(e)
        }
    }
}

/// Get workflow overview (`GET /api/runtime/workflows/{id}/overview`, R4 compat)
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/{id}/overview",
    params(
        ("id" = String, Path, description = "Workflow identifier")
    ),
    responses(
        (status = 200, description = "Workflow overview retrieved successfully", body = ApiResponse<crate::api::dto::spaces::WorkflowOverviewData>),
        (status = 404, description = "Workflow not found", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
pub async fn get_workflow_overview_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    Path(id): Path<String>,
) -> (StatusCode, Json<Value>) {
    let space_service = crate::api::services::spaces::SpaceService::new(
        crate::api::repositories::spaces::SpaceRepository::new(pool),
    );
    match space_service
        .workflow_overview(&tenant_id, engine.as_ref(), &id)
        .await
    {
        Ok(Some(overview)) => (
            StatusCode::OK,
            Json(serde_json::to_value(ApiResponse::success(overview)).unwrap()),
        ),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "success": false,
                "error": "not_found",
                "code": "not_found",
                "message": "Workflow not found"
            })),
        ),
        Err(err) => err.into_http_response(),
    }
}

/// Get a specific workflow by ID and optional version
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/{id}",
    params(
        ("id" = String, Path, description = "Workflow identifier"),
        ("versionNumber" = Option<i32>, Query, description = "Version number (defaults to latest)")
    ),
    responses(
        (status = 200, description = "Workflow retrieved successfully", body = ApiResponse<WorkflowDto>),
        (status = 404, description = "Workflow not found", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
pub async fn get_workflow_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(agent_catalog): State<Arc<runtara_dsl::agent_meta::AgentCatalog>>,

    Path(workflow_id): Path<String>,
    Query(query): Query<GetWorkflowQuery>,
) -> (StatusCode, Json<Value>) {
    // Create repository and service
    let repository = Arc::new(WorkflowRepository::new(pool.clone()));
    let service = WorkflowService::new(repository, engine.clone(), agent_catalog.clone());

    // Delegate to service
    match service
        .get_workflow(&tenant_id, &workflow_id, query.version_number)
        .await
    {
        Ok(mut workflow_dto) => {
            let agents = engine.workflow_agents(&tenant_id).await;
            workflow_dto.published_agent =
                crate::api::services::spaces::published_agents_by_workflow(&agents)
                    .get(&workflow_dto.id)
                    .cloned();
            let response = ApiResponse::success(workflow_dto);
            (
                StatusCode::OK,
                Json(serde_json::to_value(response).unwrap()),
            )
        }
        Err(e) => map_service_error_to_response(e),
    }
}

/// Get all versions of a specific workflow
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/{id}/versions",
    params(
        ("id" = String, Path, description = "Workflow identifier")
    ),
    responses(
        (status = 200, description = "Workflow versions retrieved successfully", body = ApiResponse<Vec<WorkflowVersionInfoDto>>),
        (status = 404, description = "Workflow not found", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
pub async fn list_workflow_versions_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(agent_catalog): State<Arc<runtara_dsl::agent_meta::AgentCatalog>>,

    Path(workflow_id): Path<String>,
) -> (StatusCode, Json<Value>) {
    // Create repository and service
    let repository = Arc::new(WorkflowRepository::new(pool.clone()));
    let service = WorkflowService::new(repository, engine.clone(), agent_catalog.clone());

    // Delegate to service
    match service.list_versions(&tenant_id, &workflow_id).await {
        Ok(versions) => {
            let response = ApiResponse::success(versions);
            (
                StatusCode::OK,
                Json(serde_json::to_value(response).unwrap()),
            )
        }
        Err(e) => map_service_error_to_response(e),
    }
}

/// Delete a workflow and all its versions (soft delete)
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/{id}/delete",
    params(
        ("id" = String, Path, description = "Workflow identifier")
    ),
    responses(
        (status = 200, description = "Workflow deleted successfully", body = Value),
        (status = 404, description = "Workflow not found", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
#[allow(clippy::too_many_arguments)]
pub async fn delete_workflow_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    crate::middleware::tenant_auth::Caller { user_id, role }: crate::middleware::tenant_auth::Caller,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(agent_catalog): State<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
    State(events): State<ProductEventSink>,
    State(live_bus): State<Arc<LiveEventBus>>,
    Extension(ctx): Extension<AuthContext>,
    Source(source): Source,
    Path(workflow_id): Path<String>,
) -> (StatusCode, Json<Value>) {
    // Create repository and service
    let repository = Arc::new(WorkflowRepository::new(pool.clone()));

    // Own-scoped authorization: a Member may delete only workflows they created.
    let owner = repository
        .owner(&tenant_id, &workflow_id)
        .await
        .ok()
        .flatten();
    if let Err(denial) = crate::middleware::authorization::require_ownership(
        &tenant_id,
        role,
        crate::authz::Permission::WorkflowDelete,
        owner.as_deref(),
        &user_id,
    ) {
        return (StatusCode::FORBIDDEN, Json(denial.json_body()));
    }

    let service = WorkflowService::new(repository, engine.clone(), agent_catalog.clone());
    let space_service = crate::api::services::spaces::SpaceService::new(
        crate::api::repositories::spaces::SpaceRepository::new(pool.clone()),
    );
    let (prev_space_id, prev_tags) = space_service
        .workflow_placement(&tenant_id, &workflow_id)
        .await;

    // Delegate to service
    match service.delete_workflow(&tenant_id, &workflow_id).await {
        Ok(rows_affected) => {
            events.emit(
                ProductEvent::from_auth(EventType::WorkflowDeleted, &ctx)
                    .resource(&workflow_id, "workflow")
                    .source(source),
            );
            live_events::publish_workflow_deleted(
                &pool,
                engine.as_ref(),
                live_bus.as_ref(),
                &tenant_id,
                &workflow_id,
                prev_space_id.as_deref(),
                &prev_tags,
            )
            .await;
            let response = json!({
                "success": true,
                "message": format!("Workflow '{}' marked as deleted ({} definitions deleted)", workflow_id, rows_affected),
                "workflowId": workflow_id,
                "definitionsDeleted": rows_affected,
                "timestamp": chrono::Utc::now().to_rfc3339()
            });
            (StatusCode::OK, Json(response))
        }
        Err(e) => map_service_error_to_response(e),
    }
}

/// Clone a workflow with all its versions
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/{id}/clone",
    request_body = CloneWorkflowRequest,
    params(
        ("id" = String, Path, description = "Source workflow identifier")
    ),
    responses(
        (status = 200, description = "Workflow cloned successfully", body = Value),
        (status = 400, description = "Validation error", body = Value),
        (status = 404, description = "Source workflow not found", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
#[allow(clippy::too_many_arguments)]
pub async fn clone_workflow_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    crate::middleware::tenant_auth::CallerId(user_id): crate::middleware::tenant_auth::CallerId,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(agent_catalog): State<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
    State(events): State<ProductEventSink>,
    State(live_bus): State<Arc<LiveEventBus>>,
    Extension(ctx): Extension<AuthContext>,
    Source(source): Source,
    Path(workflow_id): Path<String>,
    Json(request): Json<CloneWorkflowRequest>,
) -> (StatusCode, Json<Value>) {
    // Create repository and service
    let repository = Arc::new(WorkflowRepository::new(pool.clone()));
    let service = WorkflowService::new(repository, engine.clone(), agent_catalog.clone());

    // Delegate to service
    match service
        .clone_workflow(
            &tenant_id,
            &workflow_id,
            &request.name,
            request.space_id.as_deref(),
            &user_id,
        )
        .await
    {
        Ok(cloned) => {
            // A clone produces a brand-new workflow — record it as a creation, keyed on the
            // *new* workflow id.
            events.emit(
                ProductEvent::from_auth(EventType::WorkflowCreated, &ctx)
                    .resource(&cloned.workflow_id, "workflow")
                    .source(source),
            );
            live_events::publish_workflow_changed(
                &pool,
                engine.as_ref(),
                live_bus.as_ref(),
                &tenant_id,
                &cloned.workflow_id,
                None,
                &[],
            )
            .await;
            let response = json!({
                "success": true,
                "message": format!("Workflow '{}' cloned successfully", workflow_id),
                "sourceWorkflowId": workflow_id,
                "workflowId": cloned.workflow_id,
                "newWorkflowId": cloned.workflow_id,
                "slug": cloned.slug,
                "spaceId": cloned.space_id,
                "newName": request.name.trim(),
                "version": 1,
                "versionsCloned": cloned.versions_cloned,
                "timestamp": chrono::Utc::now().to_rfc3339()
            });
            (StatusCode::OK, Json(response))
        }
        Err(e) => map_service_error_to_response(e),
    }
}

// ============================================================================
// Compilation Handlers
// ============================================================================

/// Compile a specific workflow by tenant ID, workflow ID, and version
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/{id}/versions/{version}/compile",
    params(
        ("id" = String, Path, description = "Workflow identifier"),
        ("version" = String, Path, description = "Version number (positive integer)"),
        CompileWorkflowQuery
    ),
    responses(
        (status = 200, description = "Workflow compiled successfully", body = CompileWorkflowResponse),
        (status = 400, description = "Invalid version format", body = ErrorResponse),
        (status = 409, description = "Compilation was superseded by a newer workflow definition", body = ErrorResponse),
        (status = 404, description = "Workflow not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(pool, engine, _agent_catalog, ctx, source, events), fields(workflow_id = %workflow_id, version = %version))]
#[allow(clippy::too_many_arguments)]
pub async fn compile_workflow_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(_agent_catalog): State<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
    State(events): State<ProductEventSink>,
    Path((workflow_id, version)): Path<(String, String)>,
    Extension(ctx): Extension<AuthContext>,
    Source(source): Source,
    Query(query): Query<CompileWorkflowQuery>,
) -> (StatusCode, Json<Value>) {
    // Validate version is a positive integer
    let version_num = match version.parse::<i32>() {
        Err(_) | Ok(0) | Ok(i32::MIN..=0) => {
            let error_response = json!({
                "success": false,
                "error": "invalid_version",
                "code": "invalid_version",
                "message": "Version must be a positive integer (greater than 0).",
                "workflowId": workflow_id,
                "version": version
            });
            return (StatusCode::BAD_REQUEST, Json(error_response));
        }
        Ok(v) => v,
    };

    let force_recompile = query.force_recompile.unwrap_or(false);
    if force_recompile {
        // Stamp `queued` in Redis BEFORE invalidating the DB row. Without
        // this, the frontend's first compilation-progress poll can race
        // the handler: Redis is empty (worker hasn't started yet) and the
        // DB still holds the previous `success` row, so the endpoint
        // returns the stale terminal state — the rebuild's toolbar lights
        // up green instantly even though a real rebuild is starting. The
        // mark_queued write is a no-op if Valkey isn't configured.
        engine
            .mark_compilation_queued(&tenant_id, &workflow_id, version_num)
            .await;
        if let Err(e) = engine
            .invalidate_compilation(&tenant_id, &workflow_id, version_num)
            .await
        {
            let error_response = json!({
                "success": false,
                "error": "compilation_invalidation_failed",
                "code": "compilation_invalidation_failed",
                "message": format!("Failed to invalidate existing compiled artifact: {}", e),
                "workflowId": workflow_id,
                "version": version
            });
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(error_response));
        }
    }

    // Route compilation through the queue if Valkey is available.
    // This ensures all compilations are serialized through the compilation worker,
    // preventing OOM from concurrent compiler processes.
    if engine.queues_compilations() {
        // Direct WASM is the only compile path now; defer the cache decision
        // to CompilationService so it can evaluate the desired compiler mode
        // before deciding whether the cache is fresh.
        tracing::debug!(
            workflow_id = %workflow_id,
            version = version_num,
            "Deferring cache decision to compilation service"
        );

        // Enqueue with a pre-built event attributed to this caller and surface. The compilation
        // worker emits it on completion, so `workflow.compiled` lands exactly once — even if the
        // wait below times out.
        let compiled_event = ProductEvent::from_auth(EventType::WorkflowCompiled, &ctx)
            .resource(&workflow_id, "workflow")
            .source(source);
        match engine
            .enqueue_compilation(
                &tenant_id,
                &workflow_id,
                version_num,
                force_recompile,
                Some(compiled_event),
            )
            .await
        {
            Ok(_) => {
                tracing::info!(
                    tenant_id = %tenant_id,
                    workflow_id = %workflow_id,
                    version = version_num,
                    "Compilation request queued via API"
                );
            }
            Err(e) => {
                let error_response = json!({
                    "success": false,
                    "error": "compilation_enqueue_failed",
                    "code": "compilation_enqueue_failed",
                    "message": format!("Failed to enqueue compilation: {}", e),
                    "workflowId": workflow_id,
                    "version": version
                });
                return (StatusCode::INTERNAL_SERVER_ERROR, Json(error_response));
            }
        }

        // Wait for the compilation worker to process the request (up to 5 minutes)
        let timeout = std::time::Duration::from_secs(300);
        let completed = engine
            .wait_for_compilation(&tenant_id, &workflow_id, version_num, timeout)
            .await
            .unwrap_or(false);

        if !completed {
            let error_response = json!({
                "success": false,
                "error": "compilation_timeout",
                "code": "compilation_timeout",
                "message": format!(
                    "Compilation for workflow '{}' version {} timed out after 5 minutes",
                    workflow_id, version_num
                ),
                "workflowId": workflow_id,
                "version": version
            });
            return (StatusCode::GATEWAY_TIMEOUT, Json(error_response));
        }

        // Query DB for the compilation result
        return match query_compilation_result(&pool, &tenant_id, &workflow_id, version_num).await {
            Ok(result) => {
                // `workflow.compiled` is emitted by the compilation worker (see enqueue above),
                // so this handler does not emit it.
                if result.success {
                    let mut response = json!({
                        "success": true,
                        "message": "Workflow compiled successfully",
                        "workflowId": workflow_id,
                        "version": version,
                        "recompiled": true,
                        "timestamp": chrono::Utc::now().to_rfc3339()
                    });
                    if let Some(image_id) = result.image_id {
                        response["imageId"] = json!(image_id);
                        response["registered"] = json!(true);
                    }
                    if let Some(size) = result.wasm_size {
                        response["binarySize"] = json!(size);
                    }
                    (StatusCode::OK, Json(response))
                } else {
                    let error_response = json!({
                        "success": false,
                        "error": "compilation_failed",
                        "code": "compilation_failed",
                        "message": result.error_message.unwrap_or_else(|| "Unknown compilation error".to_string()),
                        "workflowId": workflow_id,
                        "version": version
                    });
                    (StatusCode::INTERNAL_SERVER_ERROR, Json(error_response))
                }
            }
            Err(e) => {
                let error_response = json!({
                    "success": false,
                    "error": "database_error",
                    "code": "database_error",
                    "message": format!("Failed to query compilation result: {}", e),
                    "workflowId": workflow_id,
                    "version": version
                });
                (StatusCode::INTERNAL_SERVER_ERROR, Json(error_response))
            }
        };
    }

    // Fallback: Valkey not configured, compile directly (still protected by semaphore)
    tracing::warn!("Valkey not configured, compiling directly (no queue)");
    // The engine compiles with the same catalog as the queued path:
    // rate-limited retry defaults, suspends and workflow-agent classification
    // all come from it.
    match engine
        .compile_workflow(&tenant_id, &workflow_id, version_num, force_recompile)
        .await
    {
        Ok(result) => {
            // Synchronous (no-queue) compile: the worker isn't involved, so this handler is the
            // emit point for `workflow.compiled` on this path.
            events.emit(
                ProductEvent::from_auth(EventType::WorkflowCompiled, &ctx)
                    .resource(&workflow_id, "workflow")
                    .source(source)
                    .properties(json!({ "success": true })),
            );
            let mut response = json!({
                "success": true,
                "message": "Workflow compiled successfully",
                "workflowId": result.workflow_id,
                "version": result.version,
                "buildDir": result.build_dir,
                "binarySize": result.binary_size,
                "binaryChecksum": result.binary_checksum,
                "recompiled": true,
                "timestamp": chrono::Utc::now().to_rfc3339()
            });
            if let Some(image_id) = result.image_id {
                response["imageId"] = json!(image_id);
                response["registered"] = json!(true);
            }
            (StatusCode::OK, Json(response))
        }
        Err(crate::api::services::compilation::ServiceError::NotFound(msg)) => {
            let error_response = json!({
                "success": false,
                "error": "not_found",
                "code": "not_found",
                "message": msg,
                "workflowId": workflow_id,
                "version": version
            });
            (StatusCode::NOT_FOUND, Json(error_response))
        }
        Err(crate::api::services::compilation::ServiceError::CompilationError(msg)) => {
            // The compile actually ran and failed (vs. NotFound/DatabaseError, which are
            // pre-compile failures) — record it as a failed compile on the synchronous path.
            events.emit(
                ProductEvent::from_auth(EventType::WorkflowCompiled, &ctx)
                    .resource(&workflow_id, "workflow")
                    .source(source)
                    .properties(json!({ "success": false })),
            );
            let error_response = json!({
                "success": false,
                "error": "compilation_failed",
                "code": "compilation_failed",
                "message": msg,
                "workflowId": workflow_id,
                "version": version
            });
            (StatusCode::INTERNAL_SERVER_ERROR, Json(error_response))
        }
        Err(crate::api::services::compilation::ServiceError::WorkflowAuthoringError(msg)) => {
            // The graph itself is the problem, so this is the author's to fix -
            // a 4xx with the validation message, not a server error.
            events.emit(
                ProductEvent::from_auth(EventType::WorkflowCompiled, &ctx)
                    .resource(&workflow_id, "workflow")
                    .source(source)
                    .properties(json!({ "success": false })),
            );
            let error_response = json!({
                "success": false,
                "error": "workflow_authoring_error",
                "code": "workflow_authoring_error",
                "message": msg,
                "workflowId": workflow_id,
                "version": version
            });
            (StatusCode::UNPROCESSABLE_ENTITY, Json(error_response))
        }
        Err(crate::api::services::compilation::ServiceError::Superseded(msg)) => {
            // The source changed while this direct compile was in flight. Its
            // result was deliberately not persisted, so tell the caller to
            // retry against the current definition rather than presenting it
            // as a server-side compilation failure.
            let error_response = json!({
                "success": false,
                "error": "compilation_superseded",
                "code": "compilation_superseded",
                "message": msg,
                "workflowId": workflow_id,
                "version": version
            });
            (StatusCode::CONFLICT, Json(error_response))
        }
        Err(crate::api::services::compilation::ServiceError::DatabaseError(msg)) => {
            let error_response = json!({
                "success": false,
                "error": "database_error",
                "code": "database_error",
                "message": msg,
                "workflowId": workflow_id,
                "version": version
            });
            (StatusCode::INTERNAL_SERVER_ERROR, Json(error_response))
        }
        Err(crate::api::services::compilation::ServiceError::RegistrationError(msg)) => {
            let error_response = json!({
                "success": false,
                "error": "registration_failed",
                "code": "registration_failed",
                "message": msg,
                "workflowId": workflow_id,
                "version": version
            });
            (StatusCode::INTERNAL_SERVER_ERROR, Json(error_response))
        }
    }
}

/// Response body for the compilation-progress endpoint. Mirrors the Redis
/// hash plus terminal state from `workflow_compilations`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CompilationProgressResponse {
    /// One of `queued`, `in_progress`, `success`, `failed`, `unknown`.
    pub status: String,
    /// Stage name when status is `queued` or `in_progress`, else `null`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    /// 1-based stage index when in progress.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage_index: Option<u8>,
    /// Total number of stages (constant for now).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_stages: Option<u8>,
    /// Free-text message ("Compiling agent-foo", "Linking workflow components", …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Epoch millis when this compilation entered the queue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    /// Epoch millis of the last stage update.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
    /// Image ID after successful registration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_id: Option<String>,
    /// Error message when status is `failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

/// Get current compilation progress for a workflow version. Reads Redis for
/// intermediate state (queued, preparing, generating, building, composing,
/// registering); falls through to the DB for terminal state (success or
/// failed); returns `unknown` if neither has it. Designed for polling
/// (~1s) from the frontend save flow.
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/{id}/versions/{version}/compilation-progress",
    params(
        ("id" = String, Path, description = "Workflow identifier"),
        ("version" = i32, Path, description = "Version number")
    ),
    responses(
        (status = 200, description = "Current compilation state", body = CompilationProgressResponse),
        (status = 400, description = "Invalid version format", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workflow-controller"
)]
pub async fn compilation_progress_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    Path((workflow_id, version)): Path<(String, String)>,
) -> (StatusCode, Json<Value>) {
    let version_num = match version.parse::<i32>() {
        Ok(v) if v > 0 => v,
        _ => {
            let error_response = json!({
                "success": false,
                "error": "invalid_version",
                "code": "invalid_version",
                "message": "Version must be a positive integer",
            });
            return (StatusCode::BAD_REQUEST, Json(error_response));
        }
    };

    // Redis first — covers every state from `queued` through `registering`.
    {
        if let Some(p) = engine
            .compilation_progress(&tenant_id, &workflow_id, version_num)
            .await
        {
            let status = if p.stage == "queued" {
                "queued"
            } else {
                "in_progress"
            };
            let response = CompilationProgressResponse {
                status: status.to_string(),
                stage: Some(p.stage),
                stage_index: Some(p.stage_index),
                total_stages: Some(p.total_stages),
                message: Some(p.message),
                started_at: Some(p.started_at),
                updated_at: Some(p.updated_at),
                image_id: None,
                error_message: None,
            };
            return (
                StatusCode::OK,
                Json(serde_json::to_value(response).unwrap()),
            );
        }
    }

    // Fall through to the DB for terminal state. `query_compilation_result`
    // synthesizes a fake error for the no-row case, which would look like a
    // real failure here — so we query the row directly to keep the three
    // outcomes (success / failed / unknown) distinct.
    let row: Result<Option<CompilationRow>, sqlx::Error> = sqlx::query_as(
        "SELECT compilation_status, registered_image_id, wasm_size, error_message \
         FROM workflow_compilations \
         WHERE tenant_id = $1 AND workflow_id = $2 AND version = $3",
    )
    .bind(&tenant_id)
    .bind(&workflow_id)
    .bind(version_num)
    .fetch_optional(&pool)
    .await;

    // A raw `success` row can belong to a compile that started before a
    // definition change. The progress API must not stop the
    // frontend's polling with a green result for an artifact execution would
    // reject.
    let fresh_image_id = match row.as_ref() {
        Ok(Some(row))
            if row.compilation_status == "success" && row.registered_image_id.is_some() =>
        {
            match WorkflowRepository::new(pool.clone())
                .get_fresh_registered_image_id(&tenant_id, &workflow_id, version_num)
                .await
            {
                Ok(image_id) => image_id,
                Err(e) => {
                    let error_response = json!({
                        "success": false,
                        "error": "database_error",
                        "code": "database_error",
                        "message": format!("Failed to check compilation freshness: {}", e),
                    });
                    return (StatusCode::INTERNAL_SERVER_ERROR, Json(error_response));
                }
            }
        }
        _ => None,
    };

    match row {
        Ok(Some(_)) if fresh_image_id.is_some() => {
            let response = CompilationProgressResponse {
                status: "success".to_string(),
                stage: None,
                stage_index: None,
                total_stages: None,
                message: None,
                started_at: None,
                updated_at: None,
                image_id: fresh_image_id,
                error_message: None,
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(response).unwrap()),
            )
        }
        // The worker completed, but an overlapping definition change made its
        // artifact stale before this read. Treat that as a terminal retryable
        // failure: returning `unknown` would make the frontend poll forever
        // because it only stops on success or failure.
        Ok(Some(row))
            if row.compilation_status == "success" && row.registered_image_id.is_some() =>
        {
            let response = CompilationProgressResponse {
                status: "failed".to_string(),
                stage: None,
                stage_index: None,
                total_stages: None,
                message: None,
                started_at: None,
                updated_at: None,
                image_id: None,
                error_message: Some(
                    crate::api::repositories::workflows::stale_artifact_message().to_string(),
                ),
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(response).unwrap()),
            )
        }
        Ok(Some(row)) if row.compilation_status == "failed" => {
            let response = CompilationProgressResponse {
                status: "failed".to_string(),
                stage: None,
                stage_index: None,
                total_stages: None,
                message: None,
                started_at: None,
                updated_at: None,
                image_id: None,
                error_message: row
                    .error_message
                    .or_else(|| Some("Compilation failed".to_string())),
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(response).unwrap()),
            )
        }
        Ok(_) => {
            // Either no row at all, or a partial row (no image yet, no
            // failure recorded). From the frontend's perspective, no
            // useful state — keep polling.
            let response = CompilationProgressResponse {
                status: "unknown".to_string(),
                stage: None,
                stage_index: None,
                total_stages: None,
                message: None,
                started_at: None,
                updated_at: None,
                image_id: None,
                error_message: None,
            };
            (
                StatusCode::OK,
                Json(serde_json::to_value(response).unwrap()),
            )
        }
        Err(e) => {
            let error_response = json!({
                "success": false,
                "error": "database_error",
                "code": "database_error",
                "message": format!("Failed to read compilation status: {}", e),
            });
            (StatusCode::INTERNAL_SERVER_ERROR, Json(error_response))
        }
    }
}

/// Result of querying compilation status from the database after queue processing
struct CompilationQueryResult {
    success: bool,
    image_id: Option<String>,
    wasm_size: Option<i32>,
    error_message: Option<String>,
}

/// Raw row from workflow_compilations (avoids sqlx::query! macro which requires offline cache update)
#[derive(sqlx::FromRow)]
struct CompilationRow {
    compilation_status: String,
    registered_image_id: Option<String>,
    wasm_size: Option<i32>,
    error_message: Option<String>,
}

/// Query the compilation result from the database after the compilation worker has processed it
async fn query_compilation_result(
    pool: &PgPool,
    tenant_id: &str,
    workflow_id: &str,
    version: i32,
) -> Result<CompilationQueryResult, sqlx::Error> {
    let result: Option<CompilationRow> = sqlx::query_as(
        "SELECT compilation_status, registered_image_id, wasm_size, error_message \
         FROM workflow_compilations \
         WHERE tenant_id = $1 AND workflow_id = $2 AND version = $3",
    )
    .bind(tenant_id)
    .bind(workflow_id)
    .bind(version)
    .fetch_optional(pool)
    .await?;

    let fresh_image_id = match result.as_ref() {
        Some(record)
            if record.compilation_status == "success" && record.registered_image_id.is_some() =>
        {
            WorkflowRepository::new(pool.clone())
                .get_fresh_registered_image_id(tenant_id, workflow_id, version)
                .await?
        }
        _ => None,
    };

    match result {
        Some(record) => {
            let raw_success = record.compilation_status == "success";
            let success = fresh_image_id.is_some();
            Ok(CompilationQueryResult {
                success,
                image_id: fresh_image_id,
                wasm_size: if success { record.wasm_size } else { None },
                error_message: if raw_success && !success {
                    Some(crate::api::repositories::workflows::stale_artifact_message().to_string())
                } else {
                    record.error_message
                },
            })
        }
        None => Ok(CompilationQueryResult {
            success: false,
            image_id: None,
            wasm_size: None,
            error_message: Some("No compilation record found after queue processing".to_string()),
        }),
    }
}

// ============================================================================
// Execution Handlers
// ============================================================================

/// Execute a workflow by scheduling it with inputs (defaults to active version)
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/{id}/execute",
    request_body = ExecuteWorkflowRequest,
    params(
        ("id" = String, Path, description = "Workflow identifier"),
        ("version" = Option<i32>, Query, description = "Specific version to execute (defaults to current)")
    ),
    responses(
        (status = 400, description = "Validation error", body = ErrorResponse),
        (status = 200, description = "Workflow scheduled successfully", body = ExecuteWorkflowResponse),
        (status = 404, description = "Workflow not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workflow-controller"
)]
// `headers` carries the caller's `Authorization` bearer: never a span field.
#[instrument(skip(engine, request, headers), fields(workflow_id = %workflow_id))]
pub async fn execute_workflow_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    Path(workflow_id): Path<String>,
    Query(query): Query<ExecuteWorkflowQuery>,
    headers: HeaderMap,
    Json(request): Json<ExecuteWorkflowRequest>,
) -> (StatusCode, Json<Value>) {
    // Parse and validate optional version query parameter
    let version = match query.version.as_deref().filter(|v| !v.is_empty()) {
        Some(v) => match v.parse::<i32>() {
            Ok(v) => Some(v),
            Err(_) => {
                let error_response = json!({
                    "success": false,
                    "error": "invalid_version",
                    "code": "invalid_version",
                    "message": "Invalid version parameter. Must be an integer.",
                    "data": serde_json::Value::Null
                });
                return (StatusCode::BAD_REQUEST, Json(error_response));
            }
        },
        None => None,
    };

    // Validate inputs match canonical format: {"data": {...}, "variables": {...}}
    let validated_inputs = match validate_workflow_inputs(request.inputs) {
        Ok(inputs) => inputs,
        Err(e) => {
            let error_response = json!({
                "success": false,
                "error": "INVALID_INPUT_FORMAT",
                "code": "INVALID_INPUT_FORMAT",
                "message": e.message
            });
            return (StatusCode::BAD_REQUEST, Json(error_response));
        }
    };

    let debug = request.debug.unwrap_or(false);
    let idempotency_key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| format!("http-api:{workflow_id}:{value}"));

    match engine
        .queue(QueueRequest {
            run_label: request.run_label,
            tenant_id: &tenant_id,
            workflow_id: &workflow_id,
            version,
            inputs: validated_inputs,
            debug,
            correlation_id: None,
            idempotency_key,
            trigger_source: TriggerSource::HttpApi,
            instance_id: None,
            permissions: request.permissions,
        })
        .await
    {
        Ok(result) => {
            let response_data = json!({
                "instanceId": result.instance_id.to_string(),
                "status": result.status
            });
            let response = ApiResponse::success_with_message(
                "Workflow execution queued successfully",
                response_data,
            );
            (
                StatusCode::OK,
                Json(serde_json::to_value(response).unwrap()),
            )
        }
        Err(e) => execution_error_response(&e),
    }
}

/// Query for the instance-detail endpoints. `full=true` returns the complete
/// input/output payload (including inlined base64 file uploads); omitted or any
/// other value elides large strings for a lean default fetch — the full value
/// stays retrievable via `?full=true` (used by copy-to-clipboard / MCP trace).
#[derive(Debug, Default, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct InstanceDetailQuery {
    #[serde(default)]
    pub full: Option<String>,
}

impl InstanceDetailQuery {
    fn want_full(&self) -> bool {
        matches!(self.full.as_deref(), Some("true") | Some("1") | Some("yes"))
    }
}

fn enrich_and_serialize_run_detail(
    mut instance: WorkflowInstanceDto,
    scope_data: Option<&crate::api::services::spaces::RunScopeData>,
) -> Value {
    if let Some(scope_data) = scope_data
        && let Some(wf) = scope_data.workflows.get(&instance.workflow_id)
    {
        if instance.workflow_name.as_deref().is_none_or(str::is_empty) {
            instance.workflow_name = Some(wf.name.clone());
        }
        if instance.space_id.is_none() {
            instance.space_id = wf.space_id.clone();
        }
        instance.space_path = Some(
            scope_data
                .tree
                .path_below(&wf.effective_space_id, &scope_data.tree.top.id),
        );
    }
    let display_status = crate::workers::runtara_dto::workflow_instance_display_status(&instance);
    let mut val = serde_json::to_value(ApiResponse::success(instance)).unwrap();
    if let Some(data) = val.get_mut("data").and_then(Value::as_object_mut) {
        data.insert(
            "status".to_string(),
            serde_json::to_value(display_status).unwrap(),
        );
    }
    val
}

/// Get execution results for a workflow instance
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/instances/{instance_id}",
    params(
        ("instance_id" = String, Path, description = "Instance identifier (UUID)"),
        InstanceDetailQuery
    ),
    responses(
        (status = 200, description = "Execution results retrieved successfully", body = ApiResponse<WorkflowInstanceDto>),
        (status = 400, description = "Invalid instance ID format", body = ErrorResponse),
        (status = 404, description = "Instance not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(engine, pool), fields(instance_id = %instance_id))]
pub async fn get_execution_metrics_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    State(pool): State<sqlx::PgPool>,
    Path(instance_id): Path<String>,
    Query(query): Query<InstanceDetailQuery>,
) -> (StatusCode, Json<Value>) {
    if uuid::Uuid::parse_str(&instance_id).is_err() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "success": false,
                "error": "invalid_id",
                "code": "invalid_id",
                "message": "Invalid instance ID. Instance ID must be a valid UUID"
            })),
        );
    }
    match engine.get_execution(&tenant_id, &instance_id).await {
        Ok(mut instance) => {
            if !query.want_full() {
                crate::workers::runtara_dto::elide_instance_io(&mut instance);
            }
            let spaces = crate::api::services::spaces::SpaceService::new(
                crate::api::repositories::spaces::SpaceRepository::new(pool),
            );
            let scope_data = spaces.load_run_scope_data(&tenant_id).await.ok();
            let val = enrich_and_serialize_run_detail(instance, scope_data.as_ref());
            (StatusCode::OK, Json(val))
        }
        Err(e) => execution_error_response(&e),
    }
}

/// Get a workflow instance by workflow_id and instance_id with all available data
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/{workflow_id}/instances/{instance_id}",
    params(
        ("workflow_id" = String, Path, description = "Workflow identifier"),
        ("instance_id" = String, Path, description = "Instance identifier (UUID)"),
        InstanceDetailQuery
    ),
    responses(
        (status = 200, description = "Workflow instance retrieved successfully", body = crate::api::dto::workflows::LegacyWorkflowInstanceDto),
        (status = 400, description = "Invalid instance ID format", body = ErrorResponse),
        (status = 404, description = "Instance not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(engine), fields(workflow_id = %workflow_id, instance_id = %instance_id))]
pub async fn get_instance_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    Path((workflow_id, instance_id)): Path<(String, String)>,
    Query(query): Query<InstanceDetailQuery>,
) -> (StatusCode, Json<Value>) {
    match engine
        .get_execution_with_metadata(&workflow_id, &instance_id, &tenant_id)
        .await
    {
        Ok(mut execution_data) => {
            if !query.want_full() {
                crate::workers::runtara_dto::elide_instance_io(&mut execution_data.instance);
            }
            // Build extended response with metadata
            let response_data = json!({
                "instance": execution_data.instance,
                "metadata": {
                    "workflowName": execution_data.workflow_name,
                    "workflowDescription": execution_data.workflow_description,
                    "workerId": execution_data.worker_id,
                    "retryCount": execution_data.retry_count,
                    "maxRetries": execution_data.max_retries,
                    "additionalMetadata": execution_data.additional_metadata,
                    "errorMessage": execution_data.error_message,
                    "startedAt": execution_data.started_at.map(|t| t.to_rfc3339()),
                    "completedAt": execution_data.completed_at.map(|t| t.to_rfc3339()),
                }
            });
            let response = ApiResponse::success(response_data);
            (
                StatusCode::OK,
                Json(serde_json::to_value(response).unwrap()),
            )
        }
        Err(e) => execution_error_response(&e),
    }
}

/// List all workflow instances for a given tenant and workflow
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/{workflow_id}/instances",
    params(
        ("workflow_id" = String, Path, description = "Workflow identifier"),
        ("page" = Option<i32>, Query, description = "Page number (default: 0)"),
        ("size" = Option<i32>, Query, description = "Page size (default: 10)")
    ),
    responses(
        (status = 200, description = "Workflow instances retrieved successfully", body = PageWorkflowInstanceHistoryDto),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(engine), fields(workflow_id = %workflow_id))]
pub async fn list_instances_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    Path(workflow_id): Path<String>,
    Query(query): Query<ListInstancesQuery>,
) -> (StatusCode, Json<Value>) {
    match engine
        .list_executions(&tenant_id, &workflow_id, query.page, query.size)
        .await
    {
        Ok(page_dto) => {
            let response = ApiResponse::success(page_dto);
            (StatusCode::OK, Json(json!(response)))
        }
        Err(e) => execution_error_response_with(&e, json!({ "workflowId": workflow_id })),
    }
}

// ============================================================================
// Checkpoint Handlers
// ============================================================================

/// List checkpoints for a workflow instance via runtara management SDK
///
/// Checkpoints come back in the store's order — `(created_at, checkpoint_id)`
/// descending, so newest first — and `page` walks that one order rather than
/// re-ordering the rows on the way out. Each row's `seq` is its position in
/// that full ordered list, not in the page it happened to arrive on.
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/{workflow_id}/instances/{instance_id}/checkpoints",
    params(
        ("workflow_id" = String, Path, description = "Workflow identifier"),
        ("instance_id" = String, Path, description = "Instance identifier (UUID)"),
        ("page" = Option<i32>, Query, description = "Page number (default: 0)"),
        ("size" = Option<i32>, Query, description = "Page size (default: 20, max: 100)")
    ),
    responses(
        (status = 200, description = "Checkpoints retrieved successfully", body = ListCheckpointsResponse),
        (status = 400, description = "Invalid instance ID format", body = ErrorResponse),
        (status = 503, description = "Runtime client not configured", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(_pool, client), fields(instance_id = %instance_id))]
pub async fn list_instance_checkpoints_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(_pool): State<PgPool>,
    State(client): State<Arc<dyn Engine>>,
    Path((_workflow_id, instance_id)): Path<(String, String)>,
    Query(query): Query<ListCheckpointsQuery>,
) -> (StatusCode, Json<Value>) {
    // Validate instance_id is a valid UUID
    if Uuid::parse_str(&instance_id).is_err() {
        let error_response = json!({
            "success": false,
            "error": "invalid_request",
            "code": "invalid_request",
            "message": "Instance ID must be a valid UUID",
        });
        return (StatusCode::BAD_REQUEST, Json(error_response));
    }

    // Check if the runtime is available
    if !client.available() {
        let error_response = json!({
            "success": false,
            "error": "service_unavailable",
            "code": "service_unavailable",
            "message": "Checkpoints require runtara-environment connection",
        });
        return (StatusCode::SERVICE_UNAVAILABLE, Json(error_response));
    }

    // Normalize pagination. The offset is what makes `page` mean anything:
    // a limit on its own re-reads rows `0..size` for every page asked for.
    // Saturating because `page` is bounded only by `i32::MAX`, and `size` by
    // 100 — the product does not fit a `u32` at the top of that range.
    let page = crate::api::utils::pagination::normalize_page(query.page);
    let size = query.size.unwrap_or(20).clamp(1, 100) as u32;
    let offset = (page as u32).saturating_mul(size);

    // Fetch checkpoints via runtara management SDK
    match client
        .list_checkpoints(&tenant_id, &instance_id, Some(size), Some(offset))
        .await
    {
        Ok(result) => {
            // The page arrives in the store's order, and that is the order
            // `offset` pages over. Re-sorting here would reorder rows inside a
            // page while the pages themselves stayed in the store's order, so
            // the sequence read across pages would follow neither — which is
            // what sorting by checkpoint id used to do. `seq` numbers the row
            // within the whole ordered list rather than within its page, so it
            // keeps counting where the previous page left off.
            let checkpoints: Vec<CheckpointMetadataDto> = result
                .checkpoints
                .into_iter()
                .enumerate()
                .map(|(idx, cp)| CheckpointMetadataDto {
                    seq: u64::from(offset) + idx as u64,
                    step_id: Some(cp.checkpoint_id),
                    operation: "checkpoint".to_string(),
                    result_type: "Inline".to_string(),
                    result_size: cp.data_size_bytes,
                })
                .collect();

            let total_count = result.total_count as usize;
            let total_pages = ((total_count as f64) / (size as f64)).ceil() as i32;

            // The store applied `size`/`offset`; echo back the page that was
            // asked for so a caller can walk to the next one.
            let response = ListCheckpointsResponse {
                success: true,
                instance_id: instance_id.clone(),
                checkpoints,
                total_count,
                page,
                size: size as i32,
                total_pages: total_pages.max(0),
            };

            (
                StatusCode::OK,
                Json(serde_json::to_value(response).unwrap()),
            )
        }
        Err(e) => {
            let error_response = json!({
                "success": false,
                "error": "internal_error",
                "code": "internal_error",
                "message": format!("Failed to retrieve checkpoints: {}", e),
            });
            (StatusCode::INTERNAL_SERVER_ERROR, Json(error_response))
        }
    }
}

/// Replay a workflow instance with the same inputs
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/instances/{instance_id}/replay",
    params(
        ("instance_id" = String, Path, description = "Instance identifier (UUID)")
    ),
    responses(
        (status = 200, description = "Workflow replay scheduled successfully", body = ApiResponse<ReplayInstanceResponse>),
        (status = 400, description = "Invalid instance ID", body = ErrorResponse),
        (status = 404, description = "Instance not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(engine), fields(instance_id = %instance_id))]
pub async fn replay_instance_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    Path(instance_id): Path<String>,
) -> (StatusCode, Json<Value>) {
    match engine.replay(&tenant_id, &instance_id).await {
        Ok(result) => {
            let response_data = json!({
                "instanceId": result.instance_id.to_string(),
                "status": result.status,
                "workflowId": result.workflow_id,
                "version": result.version,
            });
            let response = ApiResponse::success_with_message(
                "Workflow replay queued successfully",
                response_data,
            );
            (
                StatusCode::OK,
                Json(serde_json::to_value(response).unwrap()),
            )
        }
        Err(e) => execution_error_response_with(&e, json!({ "instanceId": instance_id })),
    }
}

// ============================================================================
// Control Handlers
// ============================================================================

/// The `data` of a lifecycle response: what the command did.
fn outcome_data(effect: CommandEffect) -> Value {
    json!({ "outcome": effect.as_str() })
}

/// Stop a running workflow instance
///
/// `data.outcome` is `applied` when the run ended at once (a parked or
/// queued run), `requested` when a running run stops cooperatively (forced
/// after 5 s), and `already_terminal` when it had already finished.
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/instances/{instance_id}/stop",
    params(
        ("instance_id" = String, Path, description = "Instance identifier (UUID)")
    ),
    responses(
        (status = 200, description = "Cancellation requested for the instance; `data.outcome` says what it did", body = ApiResponse<InstanceCommandOutcomeDto>),
        (status = 400, description = "Invalid instance ID", body = ErrorResponse),
        (status = 404, description = "Instance not found", body = ErrorResponse),
        (status = 409, description = "Instance is not live (not_live)", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(engine), fields(instance_id = %instance_id))]
pub async fn stop_instance_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    Path(instance_id): Path<String>,
) -> (StatusCode, Json<Value>) {
    match engine.stop(&tenant_id, &instance_id).await {
        Ok(StopOutcome::AlreadyStopped { status }) => {
            let error_response = json!({
                "success": false,
                "error": "not_live",
                "code": "not_live",
                "message": format!("Instance {} is not live (status: {})", instance_id, status),
                "instanceId": instance_id,
                "currentStatus": status
            });
            (StatusCode::CONFLICT, Json(error_response))
        }
        Ok(StopOutcome::Stopped {
            previous_status,
            effect,
        }) => {
            let response = ApiResponse::success_with_message(
                format!(
                    "Cancellation requested for instance {} (was: {}).",
                    instance_id, previous_status
                ),
                outcome_data(effect),
            );
            (StatusCode::OK, Json(json!(response)))
        }
        Err(e) => execution_error_response_with(&e, json!({ "instanceId": instance_id })),
    }
}

/// Pause a workflow instance
///
/// A waiting run (parked on a timer, a signal or a restart) pauses
/// immediately: `data.outcome` is `applied` and no timer or signal resumes it
/// until an explicit resume. A running run pauses at its next checkpoint
/// (`requested`). An already paused run is `unchanged`.
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/instances/{instance_id}/pause",
    params(
        ("instance_id" = String, Path, description = "Instance UUID to pause")
    ),
    responses(
        (status = 200, description = "Pause applied or requested; `data.outcome` says which", body = ApiResponse<InstanceCommandOutcomeDto>),
        (status = 400, description = "Invalid instance ID", body = ErrorResponse),
        (status = 404, description = "Instance not found", body = ErrorResponse),
        (status = 409, description = "Instance is not live (not_live)", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(engine), fields(instance_id = %instance_id))]
pub async fn pause_instance_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    Path(instance_id): Path<String>,
) -> (StatusCode, Json<Value>) {
    match engine.pause(&tenant_id, &instance_id).await {
        Ok(PauseOutcome::AlreadyPaused) => {
            let response = ApiResponse::success_with_message(
                format!("Instance {} is already paused", instance_id),
                outcome_data(CommandEffect::Unchanged),
            );
            (StatusCode::OK, Json(json!(response)))
        }
        Ok(PauseOutcome::Paused {
            previous_status,
            effect,
        }) => {
            let message = match effect {
                CommandEffect::Applied => {
                    format!("Instance {} paused (was: {})", instance_id, previous_status)
                }
                _ => format!(
                    "Pause requested for instance {} (was: {}); it pauses at its next checkpoint",
                    instance_id, previous_status
                ),
            };
            let response = ApiResponse::success_with_message(message, outcome_data(effect));
            (StatusCode::OK, Json(json!(response)))
        }
        Ok(PauseOutcome::NotPausable { status }) => {
            let error_response = json!({
                "success": false,
                "error": "not_live",
                "code": "not_live",
                "message": format!("Instance is in '{}' state and is not live. Only running or waiting instances can be paused.", status),
                "instanceId": instance_id,
                "currentStatus": status
            });
            (StatusCode::CONFLICT, Json(error_response))
        }
        Err(e) => execution_error_response_with(&e, json!({ "instanceId": instance_id })),
    }
}

/// Resume a paused workflow instance
///
/// Relaunches a suspended instance from its last checkpoint (`data.outcome`
/// `applied`). Failed, cancelled and completed runs are not resumable (400
/// `Instance not resumable`); use replay to run them again.
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/instances/{instance_id}/resume",
    params(
        ("instance_id" = String, Path, description = "Instance UUID to resume")
    ),
    responses(
        (status = 200, description = "Instance resumed; `data.outcome` says what it did", body = ApiResponse<InstanceCommandOutcomeDto>),
        (status = 400, description = "Invalid instance ID", body = ErrorResponse),
        (status = 404, description = "Instance not found", body = ErrorResponse),
        (status = 409, description = "Instance is not paused (not_paused)", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(engine), fields(instance_id = %instance_id))]
pub async fn resume_instance_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    Path(instance_id): Path<String>,
) -> (StatusCode, Json<Value>) {
    let not_paused = |status: &str| {
        let error_response = json!({
            "success": false,
            "error": "not_paused",
            "code": "not_paused",
            "message": format!("Instance is in '{}' state and is not paused.", status),
            "instanceId": instance_id,
            "currentStatus": status
        });
        (StatusCode::CONFLICT, Json(error_response))
    };
    match engine.resume(&tenant_id, &instance_id).await {
        Ok(ResumeOutcome::AlreadyRunning) => not_paused("running"),
        Ok(ResumeOutcome::Resumed { previous_status }) => {
            let response = ApiResponse::success_with_message(
                format!(
                    "Instance {} resumed successfully (was: {})",
                    instance_id, previous_status
                ),
                outcome_data(CommandEffect::Applied),
            );
            (StatusCode::OK, Json(json!(response)))
        }
        Ok(ResumeOutcome::NotResumable { status }) => not_paused(&status),
        Ok(ResumeOutcome::NotPaused) => not_paused("suspended"),
        Err(e) => execution_error_response_with(&e, json!({ "instanceId": instance_id })),
    }
}

/// Check whether a parked run can move onto another version of its workflow
///
/// Replays the run's own version and the target version (the one named, or
/// the workflow's current one) against a copy of the run's records, with the
/// clock pinned before its next wake, and compares where each parks.
/// Nothing of the run changes. `data.verdict` is `pass`, `warn`, `decision`
/// (a step needs `run`, `skip` or `map`: check again with `decisions`),
/// `fail` or `refused`; `data.fingerprint` is what a move must be given.
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/instances/{instance_id}/upgrade/check",
    params(
        ("instance_id" = String, Path, description = "Instance UUID to check")
    ),
    request_body = crate::engine::run_upgrades::UpgradeCheckRequest,
    responses(
        (status = 200, description = "What the check found", body = ApiResponse<runtara_environment::run_upgrade::UpgradeCheck>),
        (status = 400, description = "Invalid request", body = ErrorResponse),
        (status = 404, description = "Instance not found", body = ErrorResponse),
        (status = 409, description = "Target version is not compiled or approved", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(engine, request), fields(instance_id = %instance_id))]
pub async fn check_upgrade_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    Path(instance_id): Path<String>,
    Json(request): Json<crate::engine::run_upgrades::UpgradeCheckRequest>,
) -> (StatusCode, Json<Value>) {
    match engine
        .check_upgrade(&tenant_id, &instance_id, request)
        .await
    {
        Ok(check) => (StatusCode::OK, Json(json!(ApiResponse::success(check)))),
        Err(e) => execution_error_response_with(&e, json!({ "instanceId": instance_id })),
    }
}

/// Move a parked run onto another version of its workflow
///
/// Moves the run as its check allowed, given the check's `fingerprint` and
/// the same `decisions`: it is refused if the run changed since (check it
/// again). The run carries on from its records on its next wake, or at once
/// where a step is to `run`.
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/instances/{instance_id}/upgrade",
    params(
        ("instance_id" = String, Path, description = "Instance UUID to move")
    ),
    request_body = crate::engine::run_upgrades::UpgradeApplyRequest,
    responses(
        (status = 200, description = "The run was moved", body = ApiResponse<runtara_environment::run_upgrade::UpgradeApplied>),
        (status = 400, description = "Refused: no matching check or invalid decisions", body = ErrorResponse),
        (status = 404, description = "Instance not found", body = ErrorResponse),
        (status = 409, description = "Conflict: the run changed since it was checked, or target version is not approved", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(engine, request), fields(instance_id = %instance_id))]
pub async fn apply_upgrade_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    Path(instance_id): Path<String>,
    Json(request): Json<crate::engine::run_upgrades::UpgradeApplyRequest>,
) -> (StatusCode, Json<Value>) {
    match engine
        .apply_upgrade(&tenant_id, &instance_id, request)
        .await
    {
        Ok(applied) => (StatusCode::OK, Json(json!(ApiResponse::success(applied)))),
        Err(e) => execution_error_response_with(&e, json!({ "instanceId": instance_id })),
    }
}

/// Move a workflow's parked runs onto a newer version, in the background
///
/// Starts a bulk upgrade: the engine checks and moves each parked run of the
/// workflow onto the version named (or its current one), a few at a time. A
/// step that needs a decision is decided as the version's header says
/// (`:on-upgrade :skip` or `:run`); a run any other step needs one for
/// stays, as does a run that cannot be moved. Refused while another bulk
/// upgrade works on the workflow, and for a version that pins its runs
/// (`:on-upgrade :pin`).
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/{id}/upgrade-runs",
    params(("id" = String, Path, description = "Workflow ID")),
    request_body = crate::engine::run_upgrades::UpgradeRunsRequest,
    responses(
        (status = 202, description = "The bulk upgrade was started", body = ApiResponse<runtara_environment::run_upgrade_jobs::UpgradeJob>),
        (status = 400, description = "Refused", body = ErrorResponse),
        (status = 404, description = "Workflow or version not found", body = ErrorResponse),
        (status = 409, description = "Conflict: another bulk upgrade is active, or target version is not compiled/approved", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(engine, request), fields(workflow_id = %workflow_id))]
pub async fn start_run_upgrades_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    Path(workflow_id): Path<String>,
    Json(request): Json<crate::engine::run_upgrades::UpgradeRunsRequest>,
) -> (StatusCode, Json<Value>) {
    match engine
        .start_run_upgrades(&tenant_id, &workflow_id, request)
        .await
    {
        Ok(job) => (StatusCode::ACCEPTED, Json(json!(ApiResponse::success(job)))),
        Err(e) => execution_error_response_with(&e, json!({ "workflowId": workflow_id })),
    }
}

/// A workflow's bulk upgrades, the latest first (at most 100)
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/{id}/upgrade-runs",
    params(("id" = String, Path, description = "Workflow ID")),
    responses(
        (status = 200, description = "The workflow's bulk upgrades", body = ApiResponse<Vec<runtara_environment::run_upgrade_jobs::UpgradeJob>>),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(engine), fields(workflow_id = %workflow_id))]
pub async fn list_run_upgrades_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    Path(workflow_id): Path<String>,
) -> (StatusCode, Json<Value>) {
    match engine.list_run_upgrades(&tenant_id, &workflow_id).await {
        Ok(jobs) => (StatusCode::OK, Json(json!(ApiResponse::success(jobs)))),
        Err(e) => execution_error_response_with(&e, json!({ "workflowId": workflow_id })),
    }
}

/// A workflow's parked runs that an upgrade could move
///
/// The workflow's parked runs that are not on the version named (or its
/// current one), in run id order, a page at a time (`nextAfter` names the
/// next). Nothing is checked: check a run before moving it.
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/{id}/upgradable-runs",
    params(
        ("id" = String, Path, description = "Workflow ID"),
        crate::engine::run_upgrades::UpgradableRunsQuery
    ),
    responses(
        (status = 200, description = "A page of runs", body = ApiResponse<crate::engine::run_upgrades::UpgradableRunsPage>),
        (status = 400, description = "Invalid request", body = ErrorResponse),
        (status = 409, description = "The version is not compiled or approved to run", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(engine, query), fields(workflow_id = %workflow_id))]
pub async fn upgradable_runs_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    Path(workflow_id): Path<String>,
    axum::extract::Query(query): axum::extract::Query<
        crate::engine::run_upgrades::UpgradableRunsQuery,
    >,
) -> (StatusCode, Json<Value>) {
    match engine
        .upgradable_runs(&tenant_id, &workflow_id, query)
        .await
    {
        Ok(page) => (StatusCode::OK, Json(json!(ApiResponse::success(page)))),
        Err(e) => execution_error_response_with(&e, json!({ "workflowId": workflow_id })),
    }
}

/// A bulk upgrade of a workflow's runs, with what it did with each
///
/// The runs it worked on come a page at a time, the latest first
/// (`nextAfter` names the next page); `moved` keeps only the runs it moved,
/// or only those that stay.
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/{id}/upgrade-runs/{job_id}",
    params(
        ("id" = String, Path, description = "Workflow ID"),
        ("job_id" = uuid::Uuid, Path, description = "Bulk upgrade ID"),
        crate::engine::run_upgrades::UpgradeJobRunsQuery
    ),
    responses(
        (status = 200, description = "The bulk upgrade", body = ApiResponse<runtara_environment::run_upgrade_jobs::UpgradeJobView>),
        (status = 400, description = "Invalid page cursor", body = ErrorResponse),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(engine), fields(workflow_id = %workflow_id, job_id = %job_id))]
pub async fn get_run_upgrades_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    Path((workflow_id, job_id)): Path<(String, uuid::Uuid)>,
    axum::extract::Query(query): axum::extract::Query<
        crate::engine::run_upgrades::UpgradeJobRunsQuery,
    >,
) -> (StatusCode, Json<Value>) {
    match engine
        .get_run_upgrades(&tenant_id, &workflow_id, job_id, query)
        .await
    {
        Ok(view) => (StatusCode::OK, Json(json!(ApiResponse::success(view)))),
        Err(e) => execution_error_response_with(&e, json!({ "workflowId": workflow_id })),
    }
}

/// Stop a bulk upgrade: the runs it moved stay moved
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/{id}/upgrade-runs/{job_id}/cancel",
    params(
        ("id" = String, Path, description = "Workflow ID"),
        ("job_id" = uuid::Uuid, Path, description = "Bulk upgrade ID")
    ),
    responses(
        (status = 200, description = "The bulk upgrade, stopped", body = ApiResponse<runtara_environment::run_upgrade_jobs::UpgradeJobView>),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 409, description = "The bulk upgrade has already completed", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(engine), fields(workflow_id = %workflow_id, job_id = %job_id))]
pub async fn cancel_run_upgrades_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    Path((workflow_id, job_id)): Path<(String, uuid::Uuid)>,
) -> (StatusCode, Json<Value>) {
    match engine
        .cancel_run_upgrades(&tenant_id, &workflow_id, job_id)
        .await
    {
        Ok(view) => (StatusCode::OK, Json(json!(ApiResponse::success(view)))),
        Err(e) => execution_error_response_with(&e, json!({ "workflowId": workflow_id })),
    }
}

/// Retry a failed workflow instance from a specific 1-based step number.
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/instances/{instance_id}/retry",
    params(
        ("instance_id" = String, Path, description = "Instance UUID to retry")
    ),
    request_body = crate::api::dto::workflows::RetryInstanceRequest,
    responses(
        (status = 202, description = "Instance retry queued from the requested step", body = ApiResponse<WorkflowInstanceDto>),
        (status = 400, description = "Invalid instance ID", body = ErrorResponse),
        (status = 404, description = "Instance not found", body = ErrorResponse),
        (status = 409, description = "Instance is not failed", body = ErrorResponse),
        (status = 422, description = "Requested step is out of range", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(engine, pool, request), fields(instance_id = %instance_id, from_step = request.from_step))]
pub async fn retry_instance_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    State(pool): State<sqlx::PgPool>,
    Path(instance_id): Path<String>,
    Json(request): Json<crate::api::dto::workflows::RetryInstanceRequest>,
) -> (StatusCode, Json<Value>) {
    match engine
        .retry_instance(&tenant_id, &instance_id, request.from_step)
        .await
    {
        Ok(instance) => {
            let spaces = crate::api::services::spaces::SpaceService::new(
                crate::api::repositories::spaces::SpaceRepository::new(pool),
            );
            let scope_data = spaces.load_run_scope_data(&tenant_id).await.ok();
            let val = enrich_and_serialize_run_detail(instance, scope_data.as_ref());
            (StatusCode::ACCEPTED, Json(val))
        }
        Err(e) => execution_error_response_with(&e, json!({ "instanceId": instance_id })),
    }
}

// ============================================================================
// Error Mapping
// ============================================================================

/// Map ServiceError to HTTP response with appropriate status code
pub(crate) fn map_service_error_to_response(error: ServiceError) -> (StatusCode, Json<Value>) {
    match error {
        ServiceError::SourceConflict(conflict) => {
            let response = json!({
                "success": false,
                "error": "source_conflict",
                "code": "source_conflict",
                "message": format!(
                    "Version {} changed since it was read; redo the edit against the current source",
                    conflict.version
                ),
                "current": *conflict,
            });
            (StatusCode::CONFLICT, Json(response))
        }
        ServiceError::ValidationError(msg) => {
            let response = json!({
                "success": false,
                "error": "validation_error",
                "code": "validation_error",
                "message": msg
            });
            (StatusCode::BAD_REQUEST, Json(response))
        }
        ServiceError::WorkflowValidationError { message, errors } => {
            let response = json!({
                "success": false,
                "error": "workflow_validation_error",
                "code": "workflow_validation_error",
                "message": message,
                "validationErrors": errors
            });
            (StatusCode::BAD_REQUEST, Json(response))
        }
        ServiceError::NotFound(msg) => {
            let response = json!({
                "success": false,
                "error": "not_found",
                "code": "not_found",
                "message": msg
            });
            (StatusCode::NOT_FOUND, Json(response))
        }
        ServiceError::Conflict(msg) => {
            let response = json!({
                "success": false,
                "error": "conflict",
                "code": "conflict",
                "message": msg
            });
            (StatusCode::CONFLICT, Json(response))
        }
        ServiceError::WorkflowAgentPublished(slug) => {
            let msg = ServiceError::WorkflowAgentPublished(slug).to_string();
            let response = json!({
                "success": false,
                "error": "WORKFLOW_AGENT_PUBLISHED",
                "code": "WORKFLOW_AGENT_PUBLISHED",
                "message": msg
            });
            (StatusCode::CONFLICT, Json(response))
        }
        ServiceError::DatabaseError(msg) => {
            let response = json!({
                "success": false,
                "error": "internal_error",
                "code": "internal_error",
                "message": format!("Database error: {}", msg)
            });
            (StatusCode::INTERNAL_SERVER_ERROR, Json(response))
        }
        ServiceError::ExecutionError(msg) => {
            let response = json!({
                "success": false,
                "error": "execution_error",
                "code": "execution_error",
                "message": format!("Execution error: {}", msg)
            });
            (StatusCode::INTERNAL_SERVER_ERROR, Json(response))
        }
        ServiceError::Refused(refusal) => {
            // The stable `code` (`LIMIT_EXCEEDED`) clients switch on.
            (refusal.status(), Json(refusal.json_body()))
        }
        ServiceError::CompilationTimeout(msg) => {
            let response = json!({
                "success": false,
                "error": "compilation_timeout",
                "code": "compilation_timeout",
                "message": format!("Compilation timeout: {}", msg)
            });
            (StatusCode::GATEWAY_TIMEOUT, Json(response))
        }
    }
}

// ============================================================================
// Version Management Handlers
// ============================================================================

/// Set the current version for a workflow
///
/// Updates which version is marked as "current" for execution.
/// Note: Requires database migration to add current_version column.
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/{workflow_id}/versions/{version_number}/set-current",
    params(
        ("workflow_id" = String, Path, description = "Workflow identifier"),
        ("version_number" = i32, Path, description = "Version number to set as current")
    ),
    responses(
        (status = 200, description = "Current version updated successfully"),
        (status = 400, description = "Invalid request", body = ErrorResponse),
        (status = 404, description = "Workflow or version not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "workflow-controller"
)]
#[allow(clippy::too_many_arguments)]
#[instrument(skip(pool, engine, agent_catalog, live_bus, user_id, role), fields(workflow_id = %workflow_id, version_number = %version_number))]
pub async fn set_current_version_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    crate::middleware::tenant_auth::Caller { user_id, role }: crate::middleware::tenant_auth::Caller,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(agent_catalog): State<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
    State(live_bus): State<Arc<LiveEventBus>>,

    Path((workflow_id, version_number)): Path<(String, i32)>,
) -> (StatusCode, Json<Value>) {
    // Create repository and service
    let repository = Arc::new(WorkflowRepository::new(pool.clone()));

    // Own-scoped authorization: a Member may edit only workflows they created.
    let owner = repository
        .owner(&tenant_id, &workflow_id)
        .await
        .ok()
        .flatten();
    if let Err(denial) = crate::middleware::authorization::require_ownership(
        &tenant_id,
        role,
        crate::authz::Permission::WorkflowUpdate,
        owner.as_deref(),
        &user_id,
    ) {
        return (StatusCode::FORBIDDEN, Json(denial.json_body()));
    }

    let service = WorkflowService::new(repository, engine.clone(), agent_catalog.clone());

    // Delegate to service
    match service
        .set_current_version(&tenant_id, &workflow_id, version_number)
        .await
    {
        Ok(()) => {
            live_events::publish_workflow_changed(
                &pool,
                engine.as_ref(),
                live_bus.as_ref(),
                &tenant_id,
                &workflow_id,
                None,
                &[],
            )
            .await;
            let response = json!({
                "success": true,
                "message": format!("Current version set to {} for workflow '{}'", version_number, workflow_id),
                "workflowId": workflow_id,
                "currentVersion": version_number,
                "timestamp": chrono::Utc::now().to_rfc3339()
            });
            (StatusCode::OK, Json(response))
        }
        Err(e) => map_service_error_to_response(e),
    }
}

// ============================================================================
// Metadata Handlers
// ============================================================================

/// Query params for the graph validate endpoint
#[derive(Debug, Deserialize, ToSchema)]
pub struct ValidateGraphQuery {
    #[serde(rename = "workflowId")]
    pub workflow_id: Option<String>,
}

/// Validate graph structure
///
/// Validates the execution graph with the checks saving it applies: the
/// runtara-workflows validation with the embedded child workflows it
/// references (loaded from the database) and the tenant's published
/// workflow-agents (read from its staging directory), the existence of the
/// connections it pins, and the
/// definition limits. Pass `workflowId` when validating a saved workflow's
/// graph, so that a child embedding that workflow is checked against this
/// graph, as on save.
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/graph/validate",
    request_body = Value,
    params(
        ("workflowId" = Option<String>, Query, description = "Id of the workflow whose graph this is")
    ),
    responses(
        (status = 200, description = "Validation completed"),
        (status = 400, description = "Validation failed")
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(pool, catalog, engine, body))]
pub async fn validate_graph_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
    State(catalog): State<std::sync::Arc<runtara_dsl::agent_meta::AgentCatalog>>,
    State(engine): State<Arc<dyn Engine>>,
    Query(query): Query<ValidateGraphQuery>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    // Validate that it's a valid JSON object
    if !body.is_object() {
        let error_response = json!({
            "success": false,
            "valid": false,
            "error": "invalid_graph_format",
            "code": "invalid_graph_format",
            "message": "Graph must be a JSON object"
        });
        return (StatusCode::BAD_REQUEST, Json(error_response));
    }

    // Native DSL 4.0 Lisp validation path: `{"lispSource": "(ns ...)", "layoutSidecar": ...}`.
    // The save gate itself, so validate and save always agree.
    if let Some(lisp_source) = body.get("lispSource").and_then(Value::as_str) {
        let service = WorkflowService::new(
            Arc::new(WorkflowRepository::new(pool.clone())),
            engine.clone(),
            catalog.clone(),
        );
        let workflow_id = query
            .workflow_id
            .clone()
            .unwrap_or_else(|| "validate".to_string());
        let source = crate::api::services::workflows::normalize_lisp_source(lisp_source);
        let refused = |errors: Vec<String>, diagnostics: Value| {
            (
                StatusCode::OK,
                Json(json!({
                    "success": true,
                    "valid": false,
                    "errors": errors,
                    "warnings": [],
                    "diagnostics": diagnostics,
                })),
            )
        };
        return match service
            .validate_lisp_source(&tenant_id, &workflow_id, &source, body.get("layoutSidecar"))
            .await
        {
            Ok(validated) => (
                StatusCode::OK,
                Json(json!({
                    "success": true,
                    "valid": true,
                    "errors": [],
                    "warnings": validated.warnings,
                    "diagnostics": validated.warning_details,
                })),
            ),
            Err(ServiceError::WorkflowValidationError { errors, .. }) => {
                let lines = errors
                    .iter()
                    .map(|e| match (e.line, e.col) {
                        (Some(line), Some(col)) => {
                            format!("[{}] {line}:{col}: {}", e.code, e.message)
                        }
                        _ if e.message.starts_with('[') => e.message.clone(),
                        _ => format!("[{}] {}", e.code, e.message),
                    })
                    .collect();
                refused(lines, json!(errors))
            }
            Err(ServiceError::ValidationError(message)) => refused(vec![message], json!([])),
            Err(ServiceError::Refused(denial)) => refused(
                vec![format!("[{}] {}", denial.code(), denial.message())],
                json!([]),
            ),
            Err(other) => map_service_error_to_response(other),
        };
    }

    let error_response = json!({
        "success": false,
        "valid": false,
        "error": "invalid_graph_format",
        "code": "invalid_graph_format",
        "message": "Workflow validation requires a `lispSource` string"
    });
    (StatusCode::BAD_REQUEST, Json(error_response))
}

// ============================================================================
// Dependency Tracking Handlers
// ============================================================================

/// Get all dependencies for a workflow
///
/// Returns all child workflows that this workflow depends on (via EmbedWorkflow steps).
/// Can query all versions or a specific version.
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/{id}/dependencies",
    params(
        ("id" = String, Path, description = "Workflow ID"),
        ("version" = Option<i32>, Query, description = "Optional version number (returns all versions if not specified)")
    ),
    responses(
        (status = 200, description = "Dependencies retrieved successfully", body = GetDependenciesResponse),
        (status = 401, description = "Unauthorized"),
        (status = 500, description = "Internal server error")
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(pool))]
pub async fn get_workflow_dependencies_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
    Path(workflow_id): Path<String>,
    Query(params): Query<serde_json::Value>,
) -> Result<Json<GetDependenciesResponse>, (StatusCode, Json<ErrorResponse>)> {
    let version = params
        .get("version")
        .and_then(|v| v.as_i64())
        .map(|v| v as i32);

    let repo = WorkflowRepository::new(pool);
    match repo
        .get_dependencies(&tenant_id, &workflow_id, version)
        .await
    {
        Ok(deps) => {
            let dependencies = deps
                .into_iter()
                .map(
                    |(parent_version, child_id, child_requested, child_resolved, step_id)| {
                        WorkflowDependency {
                            parent_version,
                            child_workflow_id: child_id,
                            child_version_requested: child_requested,
                            child_version_resolved: child_resolved,
                            step_id,
                        }
                    },
                )
                .collect();

            Ok(Json(GetDependenciesResponse {
                success: true,
                dependencies,
            }))
        }
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                success: false,
                error: "DatabaseError".to_string(),
                code: "DatabaseError".to_string(),
                message: Some(format!("Failed to query dependencies: {}", e)),
            }),
        )),
    }
}

/// Get all parent workflows that depend on this workflow
///
/// Returns all parent workflows that reference this workflow in EmbedWorkflow steps.
/// Can query all versions or a specific version.
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/{id}/dependents",
    params(
        ("id" = String, Path, description = "Workflow ID"),
        ("version" = Option<i32>, Query, description = "Optional version number (returns all versions if not specified)")
    ),
    responses(
        (status = 200, description = "Dependents retrieved successfully", body = GetDependentsResponse),
        (status = 401, description = "Unauthorized"),
        (status = 500, description = "Internal server error")
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(pool))]
pub async fn get_workflow_dependents_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
    Path(workflow_id): Path<String>,
    Query(params): Query<serde_json::Value>,
) -> Result<Json<GetDependentsResponse>, (StatusCode, Json<ErrorResponse>)> {
    let version = params
        .get("version")
        .and_then(|v| v.as_i64())
        .map(|v| v as i32);

    let repo = WorkflowRepository::new(pool);
    match repo.get_dependents(&tenant_id, &workflow_id, version).await {
        Ok(deps) => {
            let dependents = deps
                .into_iter()
                .map(
                    |(parent_id, parent_version, child_resolved, step_id)| WorkflowDependent {
                        parent_workflow_id: parent_id,
                        parent_version,
                        child_version_resolved: child_resolved,
                        step_id,
                    },
                )
                .collect();

            Ok(Json(GetDependentsResponse {
                success: true,
                dependents,
            }))
        }
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                success: false,
                error: "DatabaseError".to_string(),
                code: "DatabaseError".to_string(),
                message: Some(format!("Failed to query dependents: {}", e)),
            }),
        )),
    }
}

// ============================================================================
// Schema Handlers
// ============================================================================

/// Get schemas for a specific workflow version
///
/// Returns the input schema, output schema, state schema, and variables from
/// the execution graph of a specific workflow version.
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/{id}/versions/{version}/schemas",
    params(
        ("id" = String, Path, description = "Workflow ID"),
        ("version" = i32, Path, description = "Version number")
    ),
    responses(
        (status = 200, description = "Schemas retrieved successfully", body = VersionSchemasResponse),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Workflow or version not found"),
        (status = 500, description = "Internal server error")
    ),
    tag = "workflow-controller"
)]
#[instrument(skip(pool, engine, agent_catalog))]
pub async fn get_version_schemas_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(agent_catalog): State<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
    Path((workflow_id, version)): Path<(String, i32)>,
) -> Result<Json<VersionSchemasResponse>, (StatusCode, Json<ErrorResponse>)> {
    let repo = Arc::new(WorkflowRepository::new(pool.clone()));
    let service = WorkflowService::new(repo, engine.clone(), agent_catalog.clone());

    match service
        .get_version_schemas(&tenant_id, &workflow_id, version)
        .await
    {
        Ok(schemas) => Ok(Json(schemas)),
        Err(ServiceError::NotFound(msg)) => Err((
            StatusCode::NOT_FOUND,
            Json(ErrorResponse {
                success: false,
                error: "NotFound".to_string(),
                code: "NotFound".to_string(),
                message: Some(msg),
            }),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                success: false,
                error: "InternalError".to_string(),
                code: "InternalError".to_string(),
                message: Some(e.to_string()),
            }),
        )),
    }
}

// ============================================================================
// Folder Management Handlers
// ============================================================================

/// Move a workflow to a different folder.
///
/// Authorization: gated by `workflow:update` (see `permission_for`). For Member that is
/// tenant-wide `Allow` (collaborative editing — workflows are versioned), so no per-resource
/// ownership check is needed here; move is consistently permitted for anyone who may update.
/// If `workflow:update` is ever narrowed back to `Own` for Member, this handler must extract the
/// caller and call `require_ownership` (as `update`/`delete` do) — otherwise it fails open.
#[utoipa::path(
    put,
    path = "/api/runtime/workflows/{id}/move",
    request_body = MoveWorkflowRequest,
    params(
        ("id" = String, Path, description = "Workflow identifier")
    ),
    responses(
        (status = 200, description = "Workflow moved successfully", body = ApiResponse<MoveWorkflowResponse>),
        (status = 400, description = "Invalid path format", body = Value),
        (status = 404, description = "Workflow not found", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
pub async fn move_workflow_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(agent_catalog): State<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
    State(live_bus): State<Arc<LiveEventBus>>,
    Path(id): Path<String>,
    Json(request): Json<MoveWorkflowRequest>,
) -> (StatusCode, Json<Value>) {
    // Create repository and service
    let repository = Arc::new(WorkflowRepository::new(pool.clone()));
    let service = WorkflowService::new(repository, engine.clone(), agent_catalog.clone());

    match service.move_workflow(&tenant_id, &id, &request.path).await {
        Ok(response) => {
            live_events::publish_workflow_changed(
                &pool,
                engine.as_ref(),
                live_bus.as_ref(),
                &tenant_id,
                &id,
                None,
                &[],
            )
            .await;
            let api_response =
                ApiResponse::success_with_message("Workflow moved successfully", response);
            (
                StatusCode::OK,
                Json(serde_json::to_value(api_response).unwrap()),
            )
        }
        Err(e) => map_service_error_to_response(e),
    }
}

/// Change a workflow's space and/or tags, validated as creating one validates them. Answers the
/// workflow's summary, and publishes `workflow.changed` to the spaces it left and joined.
///
/// Authorization: gated by `workflow:update`, as moving a workflow between folders is (see
/// `move_workflow_handler` on why no ownership check applies).
#[utoipa::path(
    patch,
    path = "/api/runtime/workflows/{id}/placement",
    request_body = UpdateWorkflowPlacementRequest,
    params(
        ("id" = String, Path, description = "Workflow identifier")
    ),
    responses(
        (status = 200, description = "Placement changed; the workflow's summary", body = Value),
        (status = 400, description = "Neither spaceId nor tags given", body = Value),
        (status = 404, description = "No such workflow, space or tag space", body = Value)
    ),
    tag = "workflow-controller"
)]
pub async fn update_workflow_placement_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(live_bus): State<Arc<LiveEventBus>>,
    Path(id): Path<String>,
    Json(request): Json<UpdateWorkflowPlacementRequest>,
) -> (StatusCode, Json<Value>) {
    if request.space_id.is_none() && request.tags.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "success": false,
                "error": "validation_error",
                "code": "validation_error",
                "message": "Give a spaceId, tags, or both.",
            })),
        );
    }
    let space_service = crate::api::services::spaces::SpaceService::new(
        crate::api::repositories::spaces::SpaceRepository::new(pool.clone()),
    );
    let (space_id, tags) = match space_service
        .validate_space_and_tags(
            &tenant_id,
            request.space_id.as_deref(),
            request.tags.as_deref(),
            false,
        )
        .await
    {
        Ok(pair) => pair,
        Err(err) => return err.into_http_response(),
    };
    let (prev_space, prev_tags) = space_service.workflow_placement(&tenant_id, &id).await;
    let repository = WorkflowRepository::new(pool.clone());
    match repository
        .update_placement(
            &tenant_id,
            &id,
            space_id.as_deref(),
            request.tags.is_some().then_some(tags.as_slice()),
        )
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "success": false,
                    "error": "not_found",
                    "code": "not_found",
                    "message": format!("Workflow '{id}' not found"),
                })),
            );
        }
        Err(e) => {
            return map_service_error_to_response(ServiceError::DatabaseError(e.to_string()));
        }
    }
    live_events::publish_workflow_changed(
        &pool,
        engine.as_ref(),
        live_bus.as_ref(),
        &tenant_id,
        &id,
        prev_space.as_deref(),
        &prev_tags,
    )
    .await;
    match space_service
        .get_workflow_summary(&tenant_id, engine.as_ref(), &id)
        .await
    {
        Ok(Some(summary)) => (
            StatusCode::OK,
            Json(serde_json::to_value(ApiResponse::success(summary)).unwrap()),
        ),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "success": false,
                "error": "not_found",
                "code": "not_found",
                "message": format!("Workflow '{id}' not found"),
            })),
        ),
        Err(err) => err.into_http_response(),
    }
}

/// List all folders (distinct paths) for a tenant
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/folders",
    responses(
        (status = 200, description = "Folders retrieved successfully", body = FoldersResponse),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
pub async fn list_folders_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(agent_catalog): State<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
) -> (StatusCode, Json<Value>) {
    // Create repository and service
    let repository = Arc::new(WorkflowRepository::new(pool.clone()));
    let service = WorkflowService::new(repository, engine.clone(), agent_catalog.clone());

    match service.list_folders(&tenant_id).await {
        Ok(response) => (
            StatusCode::OK,
            Json(serde_json::to_value(response).unwrap()),
        ),
        Err(e) => map_service_error_to_response(e),
    }
}

/// Rename a folder (updates all workflows with matching path prefix).
///
/// Authorization: gated by `workflow:folder_rename` (see `permission_for`), which is Owner/Admin
/// only. This is a tenant-wide bulk op — it rewrites the `path` of every workflow under the
/// prefix, other members' included — so it is deliberately kept off the Member-`Allow`
/// `workflow:update` permission. The route gate is the whole control; no per-resource ownership
/// check applies (the op spans many resources with different owners by design).
#[utoipa::path(
    put,
    path = "/api/runtime/workflows/folders/rename",
    request_body = RenameFolderRequest,
    responses(
        (status = 200, description = "Folder renamed successfully", body = ApiResponse<RenameFolderResponse>),
        (status = 400, description = "Invalid path format or cannot rename root", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
pub async fn rename_folder_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(agent_catalog): State<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
    State(live_bus): State<Arc<LiveEventBus>>,
    Json(request): Json<RenameFolderRequest>,
) -> (StatusCode, Json<Value>) {
    // Create repository and service
    let repository = Arc::new(WorkflowRepository::new(pool.clone()));
    let service = WorkflowService::new(repository, engine.clone(), agent_catalog.clone());

    match service
        .rename_folder(&tenant_id, &request.old_path, &request.new_path)
        .await
    {
        Ok(response) => {
            if let Ok(records) =
                crate::api::repositories::spaces::SpaceRepository::new(pool.clone())
                    .list_workflow_records(&tenant_id)
                    .await
            {
                for wf in records {
                    live_events::publish_workflow_changed(
                        &pool,
                        engine.as_ref(),
                        live_bus.as_ref(),
                        &tenant_id,
                        &wf.workflow_id,
                        None,
                        &[],
                    )
                    .await;
                }
            }
            let api_response =
                ApiResponse::success_with_message("Folder renamed successfully", response);
            (
                StatusCode::OK,
                Json(serde_json::to_value(api_response).unwrap()),
            )
        }
        Err(e) => map_service_error_to_response(e),
    }
}

#[cfg(test)]
mod create_request_wire_tests {
    use super::CreateWorkflowRequest;

    // Clients that predate the `path` field (MCP tool, older UIs) send bodies
    // without it — those must keep deserializing, with the path defaulting off.
    #[test]
    fn create_request_without_path_deserializes_to_none() {
        let request: CreateWorkflowRequest =
            serde_json::from_str(r#"{"name": "wf", "description": ""}"#).expect("deserialize");
        assert_eq!(request.path, None);
    }

    #[test]
    fn an_update_answers_its_version_as_a_number() {
        let response = super::saved_version_response("wf", 2, &[], "queued");
        assert_eq!(response["version"], serde_json::json!(2));
    }

    #[test]
    fn create_request_with_path_deserializes() {
        let request: CreateWorkflowRequest =
            serde_json::from_str(r#"{"name": "wf", "description": "", "path": "/Sales/Q3/"}"#)
                .expect("deserialize");
        assert_eq!(request.path.as_deref(), Some("/Sales/Q3/"));
    }
}

#[cfg(test)]
mod checkpoint_pagination_tests {
    use super::*;
    use crate::middleware::tenant_auth::OrgId;
    use crate::runtime_client::{RuntimeClient, RuntimeClientConfig};
    use crate::workers::execution_engine::ExecutionEngine;
    use runtara_core::persistence::{Persistence, memory::InMemoryPersistence};
    use runtara_environment::execution_timeout::ExecutionTimeoutPolicy;
    use runtara_environment::handlers::EnvironmentHandlerState;
    use runtara_environment::runner::MockRunner;

    const INSTANCE: &str = "11111111-1111-4111-8111-111111111111";

    /// Written in an order that is a scramble of the ids' byte order and stays
    /// one when reversed, so the store's order matches sorting by id in
    /// neither direction. A fixture in id order would let a handler-side
    /// re-sort pass unnoticed; `a_page_keeps_the_order_the_store_returned_it_in`
    /// asserts the property rather than trusting this comment.
    const WRITE_ORDER: [&str; 5] = ["cp-b", "cp-d", "cp-a", "cp-e", "cp-c"];

    /// Enough of a gap for the store's clock to resolve two saves apart.
    ///
    /// The backend stamps `created_at` per save, and five saves back to back
    /// land inside one tick of that clock: measured over 200 runs, all five
    /// stamps were equal in 9% of them and some pair tied in all but one, which
    /// left the order decided by the id tie-break and varying run to run.
    /// Sleeping makes the stamps distinct and in write order, which is what
    /// keeps the fixture's order both deterministic and unlike either id order.
    ///
    /// A millisecond assumes the clock resolves finer than that, which holds on
    /// Linux and macOS. Nothing relies on it holding silently: a clock too
    /// coarse to separate the saves ties every stamp, the order collapses onto
    /// `checkpoint_id` descending, and the descending half of the assertion in
    /// `a_page_keeps_the_order_the_store_returned_it_in` fails.
    const SAVE_GAP: std::time::Duration = std::time::Duration::from_millis(1);

    fn lazy_pool() -> PgPool {
        // Nothing on the checkpoint path touches the pool — reads go through
        // the injected persistence — so it never has to connect.
        sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgresql://localhost:1/unused")
            .unwrap()
    }

    /// A client over [`WRITE_ORDER`], plus the store behind it.
    async fn client_and_store() -> (Arc<RuntimeClient>, Arc<InMemoryPersistence>) {
        let persistence = Arc::new(InMemoryPersistence::new());
        for id in WRITE_ORDER {
            persistence
                .save_checkpoint(INSTANCE, id, b"{}")
                .await
                .expect("save checkpoint");
            tokio::time::sleep(SAVE_GAP).await;
        }
        let client = Arc::new(RuntimeClient::new(
            Arc::new(EnvironmentHandlerState::new(
                lazy_pool(),
                Arc::clone(&persistence) as Arc<dyn Persistence>,
                Arc::new(MockRunner::new()),
                std::env::temp_dir(),
            )),
            RuntimeClientConfig::new(ExecutionTimeoutPolicy::default()),
        ));
        (client, persistence)
    }

    /// The order the store itself reads in — the one the endpoint has to page
    /// over. Asserted against rather than hard-coded, so these tests pin the
    /// handler's behavior and not a particular backend's choice of order.
    async fn store_order(persistence: &Arc<InMemoryPersistence>) -> Vec<String> {
        persistence
            .list_checkpoints(INSTANCE, None, 1000, 0, None, None)
            .await
            .expect("list checkpoints")
            .into_iter()
            .map(|cp| cp.checkpoint_id)
            .collect()
    }

    async fn checkpoints_page(client: &Arc<RuntimeClient>, page: i32, size: i32) -> Value {
        // The handler asks the engine; this one is the runtime under test.
        let (events, _dropped) = tokio::sync::mpsc::channel(1);
        let executions = Arc::new(ExecutionEngine::new(
            lazy_pool(),
            Arc::new(WorkflowRepository::new(lazy_pool())),
            Some(Arc::clone(client)),
            None,
            crate::product_events::ProductEventSink::new(events),
        ));
        let engine: Arc<dyn Engine> = Arc::new(crate::engine::LocalEngine::new(
            Some(Arc::clone(client)),
            executions,
            lazy_pool(),
        ));
        let (status, Json(body)) = list_instance_checkpoints_handler(
            OrgId("tenant-1".to_string()),
            State(lazy_pool()),
            State(engine),
            Path(("wf-1".to_string(), INSTANCE.to_string())),
            Query(ListCheckpointsQuery {
                page: Some(page),
                size: Some(size),
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        body
    }

    fn ids(body: &Value) -> Vec<String> {
        body["checkpoints"]
            .as_array()
            .expect("checkpoints array")
            .iter()
            .map(|cp| cp["stepId"].as_str().expect("stepId").to_string())
            .collect()
    }

    fn seqs(body: &Value) -> Vec<u64> {
        body["checkpoints"]
            .as_array()
            .expect("checkpoints array")
            .iter()
            .map(|cp| cp["seq"].as_u64().expect("seq"))
            .collect()
    }

    /// The handler used to re-sort each page by checkpoint id, under a comment
    /// calling that chronological. Ids are durability keys — frame paths with
    /// passes and records such as `_r{n}` and `_a{n}` — so their byte order is
    /// not a time order,
    /// and sorting a single page by them leaves the pages themselves in the
    /// store's order: the sequence read across pages follows neither.
    #[tokio::test]
    async fn a_page_keeps_the_order_the_store_returned_it_in() {
        let (client, persistence) = client_and_store().await;
        let expected = store_order(&persistence).await;

        // Both directions: ruling out only ascending would let a handler that
        // sorted descending by id pass a test whose subject is order at all.
        let mut ascending = expected.clone();
        ascending.sort();
        let descending: Vec<String> = ascending.iter().rev().cloned().collect();
        assert_ne!(
            expected, ascending,
            "the fixture must not already be in ascending id order"
        );
        assert_ne!(
            expected, descending,
            "the fixture must not already be in descending id order"
        );

        assert_eq!(ids(&checkpoints_page(&client, 0, 100).await), expected);
    }

    /// `page` was computed and then dropped: the handler asked the store for a
    /// limit and no offset, so every page re-read rows `0..size` and `?page=1`
    /// returned page 0 again, however long the instance's history.
    #[tokio::test]
    async fn successive_pages_tile_the_store_order_without_repeating_a_row() {
        let (client, persistence) = client_and_store().await;
        let expected = store_order(&persistence).await;

        let pages = [
            checkpoints_page(&client, 0, 2).await,
            checkpoints_page(&client, 1, 2).await,
            checkpoints_page(&client, 2, 2).await,
        ];
        let walked: Vec<String> = pages.iter().flat_map(ids).collect();

        assert_eq!(
            walked, expected,
            "the pages must tile the list exactly once"
        );
        assert_eq!(ids(&pages[2]).len(), 1, "the last page is the short one");

        for (page, body) in pages.iter().enumerate() {
            assert_eq!(body["page"], page);
            assert_eq!(body["size"], 2);
            assert_eq!(body["totalCount"], expected.len());
            assert_eq!(body["totalPages"], 3);
        }
    }

    /// `seq` indexes the whole ordered list, so a row keeps its number
    /// whichever page it is read on. It used to restart at 0 every page — and
    /// was stamped before the re-sort, so it did not even match the order the
    /// rows it was attached to came back in.
    #[tokio::test]
    async fn seq_counts_across_pages_rather_than_restarting_on_each() {
        let (client, _persistence) = client_and_store().await;

        assert_eq!(seqs(&checkpoints_page(&client, 0, 2).await), [0, 1]);
        assert_eq!(seqs(&checkpoints_page(&client, 1, 2).await), [2, 3]);
        assert_eq!(seqs(&checkpoints_page(&client, 2, 2).await), [4]);
    }

    /// `page` is bounded only by `i32::MAX`, and `page * size` overflows a
    /// `u32` well before that — an overflow that panics the handler in a debug
    /// build. Saturating yields an empty page instead.
    #[tokio::test]
    async fn a_page_number_past_the_end_yields_an_empty_page_rather_than_overflowing() {
        let (client, _persistence) = client_and_store().await;

        let body = checkpoints_page(&client, i32::MAX, 100).await;

        assert!(ids(&body).is_empty());
        assert_eq!(body["totalCount"], WRITE_ORDER.len());
    }
}

#[cfg(test)]
mod lisp_only_tests {
    use super::{UpdateWorkflowRequest, lisp_source_only};
    use serde_json::json;

    fn request(body: serde_json::Value) -> UpdateWorkflowRequest {
        serde_json::from_value(body).unwrap()
    }

    #[test]
    fn an_execution_graph_is_refused() {
        let (status, body) =
            lisp_source_only(&request(json!({"executionGraph": {"name": "w"}}))).unwrap_err();
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
        assert!(
            body.0["message"]
                .as_str()
                .unwrap()
                .contains("executionGraph is not accepted")
        );
        let refused = lisp_source_only(&request(
            json!({"executionGraph": {"name": "w"}, "lispSource": "(ns a)"}),
        ));
        assert!(refused.is_err(), "refused alongside lispSource too");
    }

    #[test]
    fn lisp_source_is_required_and_taken() {
        assert!(lisp_source_only(&request(json!({}))).is_err());
        assert_eq!(
            lisp_source_only(&request(json!({"lispSource": "(ns a)"}))).unwrap(),
            "(ns a)"
        );
    }

    #[test]
    fn workflow_agent_published_maps_to_409_conflict_code() {
        let (status, body) = super::map_service_error_to_response(
            super::ServiceError::WorkflowAgentPublished("my-agent".to_string()),
        );
        assert_eq!(status, axum::http::StatusCode::CONFLICT);
        assert_eq!(body.0["success"], false);
        assert_eq!(body.0["error"], "WORKFLOW_AGENT_PUBLISHED");
        assert_eq!(body.0["code"], "WORKFLOW_AGENT_PUBLISHED");
        assert!(body.0["message"].as_str().unwrap().contains("my-agent"));
    }
}

#[cfg(test)]
mod execution_metrics_full_query_tests {
    use super::*;
    use crate::api::dto::executions::{ExecutionFilters, ExecutionSummary};
    use crate::api::dto::operations::{
        AnswerManyResultDto, DecisionDto, DecisionQuestionsResponseDto, DecisionsResponseDto,
        OperationQueue, QueryOperationRequests, SubmitBatchRequestDto,
    };
    use crate::api::dto::repl::{ReplEvalError, ReplEvalRequest, ReplEvalResponse};
    use crate::api::dto::trigger_event::TriggerEvent;
    use crate::api::dto::workflows::PageWorkflowInstanceHistoryDto;
    use crate::api::services::agent_testing::{ServiceError as AgentTestError, TestResult};
    use crate::api::services::compilation::{
        CompilationResultDto, ServiceError as CompilationError,
    };
    use crate::api::services::operators::{AgentListing, ComponentsStatus};
    use crate::api::services::pending_inputs::PendingInputPage;
    use crate::api::services::workflow_runtime::{
        WorkflowActionReceipt, WorkflowRuntimeAction, WorkflowRuntimeActionPage,
        WorkflowRuntimeError,
    };
    use crate::api::utils::connection_validation::ConnectionRef;
    use crate::engine::{BlobUploadWritten, HandedBack, Served, SpaceConnectionInfo, SpaceVacated};
    use crate::middleware::tenant_auth::OrgId;
    use crate::runtime_client::{InstanceInfo, RuntimeError};
    use crate::runtime_types::{
        ImageSummary, ListCheckpointsResult, ListEventsOptions, ListEventsResult,
        ListInstancesOptions, ListStepSummariesOptions, ListStepSummariesResult, ScopeInfo,
    };
    use crate::valkey::compilation_progress::CompilationProgress;
    use crate::valkey::compilation_queue::CompilationQueueError;
    use crate::workers::execution_engine::{
        ExecutionError, PauseOutcome, QueueRequest, QueuedExecution, ResumeOutcome, StopOutcome,
        SyncExecution, SyncRequest,
    };
    use crate::workers::execution_outbox::{EnqueuedExecution, InstanceRequest};
    use crate::workers::runtara_dto::{
        ELIDE_THRESHOLD_BYTES, ExecutionWithMetadata, request_instance_dto,
    };
    use async_trait::async_trait;
    use runtara_core::persistence::inputs::{InputReceipt, InputResult};

    struct TestGetExecutionEngine {
        big_payload: String,
        instance_id: String,
        tenant_id: String,
    }

    #[async_trait]
    impl Engine for TestGetExecutionEngine {
        fn available(&self) -> bool {
            true
        }
        async fn queue(&self, _: QueueRequest<'_>) -> Result<QueuedExecution, ExecutionError> {
            unreachable!()
        }
        async fn run_sync(&self, _: SyncRequest<'_>) -> Result<SyncExecution, ExecutionError> {
            unreachable!()
        }
        async fn enqueue_trigger_event(
            &self,
            _: &str,
            _: TriggerEvent,
            _: String,
        ) -> Result<EnqueuedExecution, ExecutionError> {
            unreachable!()
        }
        async fn replay(&self, _: &str, _: &str) -> Result<QueuedExecution, ExecutionError> {
            unreachable!()
        }
        async fn stop(&self, _: &str, _: &str) -> Result<StopOutcome, ExecutionError> {
            unreachable!()
        }
        async fn pause(&self, _: &str, _: &str) -> Result<PauseOutcome, ExecutionError> {
            unreachable!()
        }
        async fn resume(&self, _: &str, _: &str) -> Result<ResumeOutcome, ExecutionError> {
            unreachable!()
        }
        async fn retry_instance(
            &self,
            _: &str,
            _: &str,
            _: i32,
        ) -> Result<WorkflowInstanceDto, ExecutionError> {
            unreachable!()
        }
        async fn check_upgrade(
            &self,
            _: &str,
            _: &str,
            _: crate::engine::run_upgrades::UpgradeCheckRequest,
        ) -> Result<runtara_environment::run_upgrade::UpgradeCheck, ExecutionError> {
            unreachable!()
        }
        async fn apply_upgrade(
            &self,
            _: &str,
            _: &str,
            _: crate::engine::run_upgrades::UpgradeApplyRequest,
        ) -> Result<runtara_environment::run_upgrade::UpgradeApplied, ExecutionError> {
            unreachable!()
        }
        async fn start_run_upgrades(
            &self,
            _: &str,
            _: &str,
            _: crate::engine::run_upgrades::UpgradeRunsRequest,
        ) -> Result<runtara_environment::run_upgrade_jobs::UpgradeJob, ExecutionError> {
            unreachable!()
        }
        async fn list_run_upgrades(
            &self,
            _: &str,
            _: &str,
        ) -> Result<Vec<runtara_environment::run_upgrade_jobs::UpgradeJob>, ExecutionError>
        {
            unreachable!()
        }
        async fn upgradable_runs(
            &self,
            _: &str,
            _: &str,
            _: crate::engine::run_upgrades::UpgradableRunsQuery,
        ) -> Result<crate::engine::run_upgrades::UpgradableRunsPage, ExecutionError> {
            unreachable!()
        }
        async fn get_run_upgrades(
            &self,
            _: &str,
            _: &str,
            _: uuid::Uuid,
            _: crate::engine::run_upgrades::UpgradeJobRunsQuery,
        ) -> Result<runtara_environment::run_upgrade_jobs::UpgradeJobView, ExecutionError> {
            unreachable!()
        }
        async fn cancel_run_upgrades(
            &self,
            _: &str,
            _: &str,
            _: uuid::Uuid,
        ) -> Result<runtara_environment::run_upgrade_jobs::UpgradeJobView, ExecutionError> {
            unreachable!()
        }
        async fn get_execution(
            &self,
            tenant_id: &str,
            instance_id: &str,
        ) -> Result<WorkflowInstanceDto, ExecutionError> {
            assert_eq!(tenant_id, self.tenant_id);
            assert_eq!(instance_id, self.instance_id);
            let now = chrono::Utc::now();
            let mut dto = request_instance_dto(
                instance_id,
                InstanceRequest {
                    workflow_id: "wf-1".into(),
                    workflow_version: Some(1),
                    run_label: None,
                    parent_instance_id: None,
                    state: "queued".into(),
                    terminal_reason: None,
                    last_error: None,
                    trigger_event: json!({
                        "inputs": {
                            "data": { "blob": self.big_payload },
                            "variables": { "note": self.big_payload }
                        }
                    }),
                    created_at: now,
                    updated_at: now,
                },
            )
            .expect("queued request maps");
            dto.outputs = Some(json!({ "result": self.big_payload }));
            Ok(dto)
        }
        async fn get_execution_with_metadata(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<ExecutionWithMetadata, ExecutionError> {
            unreachable!()
        }
        async fn list_executions(
            &self,
            _: &str,
            _: &str,
            _: Option<i32>,
            _: Option<i32>,
        ) -> Result<PageWorkflowInstanceHistoryDto, ExecutionError> {
            unreachable!()
        }
        async fn list_all_executions(
            &self,
            _: &str,
            _: Option<i32>,
            _: Option<i32>,
            _: ExecutionFilters,
        ) -> Result<PageWorkflowInstanceHistoryDto, ExecutionError> {
            unreachable!()
        }
        async fn execution_summary(
            &self,
            _: &str,
            _: ExecutionFilters,
        ) -> Result<ExecutionSummary, ExecutionError> {
            unreachable!()
        }
        async fn execution_listing_options(
            &self,
            _: &str,
            _: i32,
            _: i32,
            _: &ExecutionFilters,
        ) -> Result<ListInstancesOptions, ExecutionError> {
            unreachable!()
        }
        async fn authorize_execution(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<InstanceInfo, ExecutionError> {
            unreachable!()
        }
        async fn get_instance_info(&self, _: &str, _: &str) -> Result<InstanceInfo, RuntimeError> {
            unreachable!()
        }
        async fn list_events(
            &self,
            _: &str,
            _: &str,
            _: Option<ListEventsOptions>,
        ) -> Result<ListEventsResult, RuntimeError> {
            unreachable!()
        }
        async fn list_step_summaries(
            &self,
            _: &str,
            _: &str,
            _: Option<ListStepSummariesOptions>,
        ) -> Result<ListStepSummariesResult, RuntimeError> {
            unreachable!()
        }
        async fn list_step_attempts(
            &self,
            _: &str,
            _: &str,
        ) -> Result<Vec<runtara_core::persistence::StepAttemptRecord>, ExecutionError> {
            unreachable!()
        }
        async fn get_scope_ancestors(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<Vec<ScopeInfo>, RuntimeError> {
            unreachable!()
        }
        async fn lisp_module_steps(
            &self,
            _: &str,
            _: &str,
        ) -> Result<
            Option<Vec<crate::api::services::lisp_module_steps::LispModuleStep>>,
            RuntimeError,
        > {
            unreachable!()
        }
        async fn run_upgrade_history(
            &self,
            _: &str,
            _: &str,
        ) -> Result<Vec<runtara_environment::run_upgrade::RunUpgradeRecord>, RuntimeError> {
            unreachable!()
        }
        async fn list_checkpoints(
            &self,
            _: &str,
            _: &str,
            _: Option<u32>,
            _: Option<u32>,
        ) -> Result<ListCheckpointsResult, RuntimeError> {
            unreachable!()
        }
        async fn operation_requests(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &ListInstancesOptions,
            _: &[String],
        ) -> Result<runtara_environment::operations::RequestPage, RuntimeError> {
            unreachable!()
        }
        async fn query_runs(
            &self,
            _: &str,
            _: &str,
            _: runtara_environment::run_query::RunQuery,
        ) -> Result<runtara_environment::run_query::RunQueryResult, RuntimeError> {
            unreachable!()
        }
        async fn workflow_record_summaries(
            &self,
            _: &str,
        ) -> Result<Vec<runtara_environment::run_query::WorkflowRecordSummary>, RuntimeError>
        {
            unreachable!()
        }
        async fn remove_records(
            &self,
            _: &str,
            _: &str,
            _: Vec<String>,
            _: bool,
        ) -> Result<runtara_environment::record_removal::RemoveRecordsResult, RuntimeError>
        {
            unreachable!()
        }
        async fn submit_input_response(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: &Value,
        ) -> InputResult<InputReceipt> {
            unreachable!()
        }
        async fn submit_authenticated_input_response(
            &self,
            _: &AuthContext,
            _: &str,
            _: &str,
            _: &str,
            _: &Value,
        ) -> InputResult<InputReceipt> {
            unreachable!()
        }
        async fn pending_input_page(&self, _: &str, _: &str) -> InputResult<PendingInputPage> {
            unreachable!()
        }
        async fn list_instance_actions(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<Vec<WorkflowRuntimeAction>, WorkflowRuntimeError> {
            unreachable!()
        }
        async fn list_workflow_actions(
            &self,
            _: &str,
            _: &str,
            _: Option<i32>,
            _: Option<i32>,
        ) -> Result<WorkflowRuntimeActionPage, WorkflowRuntimeError> {
            unreachable!()
        }
        async fn submit_workflow_action(
            &self,
            _: &AuthContext,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: &Value,
            _: Option<&str>,
        ) -> Result<WorkflowActionReceipt, WorkflowRuntimeError> {
            unreachable!()
        }
        async fn submit_authenticated_input(
            &self,
            _: &AuthContext,
            _: &str,
            _: &str,
            _: &str,
            _: &Value,
            _: Option<&str>,
        ) -> Result<WorkflowActionReceipt, WorkflowRuntimeError> {
            unreachable!()
        }
        async fn operation_queues(
            &self,
            _: &str,
        ) -> Result<Vec<OperationQueue>, WorkflowRuntimeError> {
            unreachable!()
        }
        async fn operation_decision_queues(
            &self,
            _: &AuthContext,
            _: &str,
        ) -> Result<DecisionQuestionsResponseDto, WorkflowRuntimeError> {
            unreachable!()
        }
        async fn query_operation_decisions(
            &self,
            _: &AuthContext,
            _: &QueryOperationRequests,
        ) -> Result<DecisionsResponseDto, WorkflowRuntimeError> {
            unreachable!()
        }
        async fn get_operation_decision(
            &self,
            _: &AuthContext,
            _: &str,
        ) -> Result<DecisionDto, WorkflowRuntimeError> {
            unreachable!()
        }
        async fn submit_operation_decisions_batch(
            &self,
            _: &AuthContext,
            _: &SubmitBatchRequestDto,
        ) -> Result<AnswerManyResultDto, WorkflowRuntimeError> {
            unreachable!()
        }
        async fn compile_workflow(
            &self,
            _: &str,
            _: &str,
            _: i32,
            _: bool,
        ) -> Result<CompilationResultDto, CompilationError> {
            unreachable!()
        }
        async fn publish_workflow_agent(
            &self,
            _: &str,
            _: &str,
            _: i32,
            _: String,
        ) -> Result<Value, CompilationError> {
            unreachable!()
        }
        async fn get_image(&self, _: &str, _: &str) -> Result<Option<ImageSummary>, RuntimeError> {
            unreachable!()
        }
        async fn validate_closure(
            &self,
            _: &str,
            _: &str,
            _: runtara_workflows::LispClosureValidationInput,
        ) -> Result<runtara_workflows::ClosureValidationReport, String> {
            unreachable!()
        }
        async fn workflow_agents(&self, _: &str) -> Vec<runtara_dsl::agent_meta::AgentInfo> {
            unreachable!()
        }
        async fn list_agents(&self, _: &str) -> Result<AgentListing, String> {
            unreachable!()
        }
        async fn agent(
            &self,
            _: &str,
            _: &str,
            _: bool,
        ) -> Result<Option<runtara_dsl::agent_meta::AgentInfo>, String> {
            unreachable!()
        }
        async fn agent_catalog(
            &self,
            _: &str,
        ) -> Result<crate::api::services::agent_catalog::CatalogSnapshot, String> {
            unreachable!()
        }
        async fn components_status(&self, _: &str) -> Result<ComponentsStatus, String> {
            unreachable!()
        }
        async fn unstage_workflow_agent(&self, _: &str, _: &str) -> Result<(), String> {
            unreachable!()
        }
        async fn api_key_by_hash(
            &self,
            _: &str,
        ) -> Result<crate::api::handlers::api_keys::ApiKey, String> {
            unreachable!()
        }
        async fn invite_people(
            &self,
            _: AuthContext,
            _: crate::api::dto::people::InviteRequest,
        ) -> Result<crate::api::dto::people::InviteResponse, crate::members::MembersError> {
            unreachable!()
        }
        async fn revoke_invitation(
            &self,
            _: AuthContext,
            _: &str,
        ) -> Result<(), crate::members::MembersError> {
            unreachable!()
        }
        async fn renew_invitation(
            &self,
            _: AuthContext,
            _: &str,
        ) -> Result<crate::api::dto::people::Invitation, crate::members::MembersError> {
            unreachable!()
        }
        async fn set_member_role(
            &self,
            _: AuthContext,
            _: &str,
            _: &str,
        ) -> Result<(), crate::members::MembersError> {
            unreachable!()
        }
        async fn remove_member(
            &self,
            _: AuthContext,
            _: &str,
        ) -> Result<(), crate::members::MembersError> {
            unreachable!()
        }
        async fn leave_workspace(
            &self,
            _: AuthContext,
        ) -> Result<(), crate::members::MembersError> {
            unreachable!()
        }
        async fn accept_invitation(
            &self,
            _: AuthContext,
            _: &str,
        ) -> Result<crate::api::dto::people::AcceptedInvitation, crate::members::MembersError>
        {
            unreachable!()
        }
        async fn my_tenants(
            &self,
            _: AuthContext,
        ) -> Result<Vec<crate::members::MyTenant>, String> {
            unreachable!()
        }
        async fn set_current_version(&self, _: &str, _: &str, _: i32) -> Result<bool, String> {
            unreachable!()
        }
        async fn invalidate_compilation(&self, _: &str, _: &str, _: i32) -> Result<(), String> {
            unreachable!()
        }
        async fn tenant_connections(&self, _: &str) -> Result<Vec<ConnectionRef>, String> {
            unreachable!()
        }
        async fn space_connections(&self, _: &str) -> Result<Vec<SpaceConnectionInfo>, String> {
            unreachable!()
        }
        async fn space_runtime_telemetry(
            &self,
            _: &str,
            _: chrono::DateTime<chrono::Utc>,
            _: Vec<chrono::DateTime<chrono::Utc>>,
        ) -> Result<runtara_environment::operations::SpaceRuntimeTelemetry, String> {
            unreachable!()
        }
        async fn ai_usage_rollup(
            &self,
            _: &str,
            _: Option<Vec<String>>,
            _: chrono::DateTime<chrono::Utc>,
            _: chrono::DateTime<chrono::Utc>,
        ) -> Result<runtara_environment::ai_usage::AiUsageRollup, String> {
            unreachable!()
        }
        async fn vacate_space(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: Option<&str>,
            _: bool,
        ) -> Result<SpaceVacated, String> {
            unreachable!()
        }
        async fn active_execution_count(&self, _: &str) -> Result<u64, String> {
            unreachable!()
        }
        async fn list_platform_oauth_apps(
            &self,
            _: &str,
        ) -> Result<Vec<runtara_connections::oauth_apps::OAuthAppSummary>, String> {
            unreachable!()
        }
        async fn run_step_decisions(
            &self,
            _: &str,
            _: &str,
        ) -> Result<Vec<crate::api::handlers::step_summaries::RunStepDecision>, String> {
            unreachable!()
        }
        fn queues_compilations(&self) -> bool {
            false
        }
        async fn enqueue_compilation(
            &self,
            _: &str,
            _: &str,
            _: i32,
            _: bool,
            _: Option<ProductEvent>,
        ) -> Result<bool, CompilationQueueError> {
            unreachable!()
        }
        async fn wait_for_compilation(
            &self,
            _: &str,
            _: &str,
            _: i32,
            _: std::time::Duration,
        ) -> Result<bool, CompilationQueueError> {
            unreachable!()
        }
        async fn is_compilation_pending(
            &self,
            _: &str,
            _: &str,
            _: i32,
        ) -> Result<bool, CompilationQueueError> {
            unreachable!()
        }
        async fn mark_compilation_queued(&self, _: &str, _: &str, _: i32) {
            unreachable!()
        }
        async fn compilation_progress(
            &self,
            _: &str,
            _: &str,
            _: i32,
        ) -> Option<CompilationProgress> {
            unreachable!()
        }
        fn tests_agents(&self) -> bool {
            false
        }
        async fn test_agent(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: Value,
            _: Option<String>,
            _: Option<runtara_dsl::run_permissions::RunPermissions>,
        ) -> Result<TestResult, AgentTestError> {
            unreachable!()
        }
        async fn eval_lisp_repl(
            &self,
            _: &str,
            _: ReplEvalRequest,
        ) -> Result<ReplEvalResponse, ReplEvalError> {
            unreachable!()
        }
        async fn dry_run(
            &self,
            _: &str,
            _: crate::api::dto::dry_run::DryRunRequest,
        ) -> Result<crate::api::dto::dry_run::DryRunResponse, ReplEvalError> {
            unreachable!()
        }
        async fn serve(&self, _: Served, _: axum::extract::Request) -> axum::response::Response {
            unreachable!()
        }
        async fn finish_oauth_redirect(
            &self,
            _: String,
            _: Option<String>,
        ) -> Result<HandedBack, String> {
            unreachable!()
        }
        async fn record_pending_trigger_sample(
            &self,
            _: &str,
            _: &str,
            _: Value,
        ) -> Result<bool, String> {
            unreachable!()
        }
        async fn init_blob_upload(
            &self,
            _: &str,
            _: crate::api::services::blob_host::BlobUploadInitRequest,
        ) -> Result<
            crate::api::services::blob_host::BlobUploadInitResponse,
            crate::api::services::blob_host::BlobServiceError,
        > {
            unreachable!()
        }
        async fn stream_blob_upload(
            &self,
            _: &str,
            _: &str,
            _: axum::body::Body,
        ) -> Result<BlobUploadWritten, crate::api::services::blob_host::BlobServiceError> {
            unreachable!()
        }
        async fn commit_blob_upload(
            &self,
            _: &str,
            _: &str,
        ) -> Result<runtara_dsl::BlobRef, crate::api::services::blob_host::BlobServiceError>
        {
            unreachable!()
        }
        async fn get_blob_meta(
            &self,
            _: &str,
            _: &str,
        ) -> Result<runtara_dsl::BlobRef, crate::api::services::blob_host::BlobServiceError>
        {
            unreachable!()
        }
        async fn create_blob_preview_token(
            &self,
            _: &str,
            _: &str,
        ) -> Result<
            crate::api::services::blob_host::BlobPreviewUrlResponse,
            crate::api::services::blob_host::BlobServiceError,
        > {
            unreachable!()
        }
        async fn open_blob_preview(
            &self,
            _: &str,
        ) -> Result<axum::response::Response, crate::api::services::blob_host::BlobServiceError>
        {
            unreachable!()
        }
        async fn offload_intake_blob(
            &self,
            _: crate::api::services::blob_host::OffloadIntakeBlobRequest,
        ) -> Result<runtara_dsl::BlobRef, crate::api::services::blob_host::BlobServiceError>
        {
            unreachable!()
        }
        async fn get_tenant_blob_config(
            &self,
            _: &str,
        ) -> Result<
            crate::api::services::blob_host::TenantBlobConfigDto,
            crate::api::services::blob_host::BlobServiceError,
        > {
            unreachable!()
        }
        async fn put_tenant_blob_config(
            &self,
            _: &str,
            _: crate::api::services::blob_host::TenantBlobConfigDto,
        ) -> Result<
            crate::api::services::blob_host::TenantBlobConfigDto,
            crate::api::services::blob_host::BlobServiceError,
        > {
            unreachable!()
        }
    }

    fn lazy_pool() -> PgPool {
        sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(5))
            .connect_lazy("postgresql://localhost:1/unused")
            .unwrap()
    }

    #[tokio::test]
    async fn get_execution_metrics_elides_by_default_and_returns_full_when_requested() {
        let instance_id = "22222222-2222-4222-8222-222222222222";
        let tenant_id = "tenant-1";
        let big_payload = "B".repeat(ELIDE_THRESHOLD_BYTES + 128);

        let engine: Arc<dyn Engine> = Arc::new(TestGetExecutionEngine {
            big_payload: big_payload.clone(),
            instance_id: instance_id.to_string(),
            tenant_id: tenant_id.to_string(),
        });

        let (default_status, Json(default_body)) = get_execution_metrics_handler(
            OrgId(tenant_id.to_string()),
            State(Arc::clone(&engine)),
            State(lazy_pool()),
            Path(instance_id.to_string()),
            Query(InstanceDetailQuery { full: None }),
        )
        .await;
        assert_eq!(default_status, StatusCode::OK);
        let elided_blob = &default_body["data"]["inputs"]["data"]["blob"];
        assert_eq!(elided_blob["_elided"], json!(true));
        assert_eq!(elided_blob["_truncated"], json!(true));
        assert_eq!(
            elided_blob["_original_size"],
            json!(ELIDE_THRESHOLD_BYTES + 128)
        );
        assert_eq!(
            default_body["data"]["inputs"]["variables"]["note"]["_elided"],
            json!(true)
        );
        assert_eq!(
            default_body["data"]["outputs"]["result"]["_elided"],
            json!(true)
        );

        let (full_status, Json(full_body)) = get_execution_metrics_handler(
            OrgId(tenant_id.to_string()),
            State(engine),
            State(lazy_pool()),
            Path(instance_id.to_string()),
            Query(InstanceDetailQuery {
                full: Some("true".to_string()),
            }),
        )
        .await;
        assert_eq!(full_status, StatusCode::OK);
        assert_eq!(
            full_body["data"]["inputs"]["data"]["blob"],
            json!(big_payload)
        );
        assert_eq!(
            full_body["data"]["inputs"]["variables"]["note"],
            json!(big_payload)
        );
        assert_eq!(full_body["data"]["outputs"]["result"], json!(big_payload));
    }
}

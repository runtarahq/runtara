// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Dry runs of a workflow: what a dry run must answer (`/dry-run/prepare`, static, served
//! here), and the run itself (`/dry-run`, the engine's).

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{Json, extract::State, http::StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use utoipa::ToSchema;

use crate::api::handlers::workflows::map_service_error_to_response;
use crate::api::repositories::workflows::WorkflowRepository;
use crate::api::services::workflows::WorkflowService;
use crate::engine::Engine;

/// Which workflow a dry run is of: a stored version, or source given inline.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DryRunPrepareRequest {
    /// A stored workflow.
    #[serde(default)]
    pub workflow_id: Option<String>,
    /// Its version (default: the latest).
    #[serde(default)]
    pub version: Option<i32>,
    /// Source given inline, instead of a stored workflow.
    #[serde(default)]
    pub source: Option<String>,
}

/// The source a dry run is of, and the stored workflow it came from.
pub(crate) async fn resolve_source(
    service: &WorkflowService,
    tenant_id: &str,
    workflow_id: Option<&str>,
    version: Option<i32>,
    source: Option<String>,
) -> Result<String, (StatusCode, Json<Value>)> {
    match (source, workflow_id) {
        (Some(source), _) => Ok(source),
        (None, Some(id)) => service
            .read_lisp_source(tenant_id, id, version)
            .await
            .map(|stored| stored.source)
            .map_err(map_service_error_to_response),
        (None, None) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "success": false,
                "error": "validation_error",
                "code": "validation_error",
                "message": "give workflowId or source",
            })),
        )),
    }
}

/// Every effect a dry run of the workflow must answer, in source order, with
/// a mock skeleton to fill in. Static: nothing runs.
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/dry-run/prepare",
    request_body = DryRunPrepareRequest,
    responses(
        (status = 200, description = "Effects and mock skeleton", body = Value),
        (status = 400, description = "The source does not parse", body = Value),
        (status = 404, description = "No such workflow or version", body = Value)
    ),
    tag = "workflow-controller"
)]
pub async fn dry_run_prepare_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(agent_catalog): State<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
    Json(request): Json<DryRunPrepareRequest>,
) -> (StatusCode, Json<Value>) {
    let service = WorkflowService::new(
        Arc::new(WorkflowRepository::new(pool.clone())),
        engine,
        agent_catalog.clone(),
    );
    let source = match resolve_source(
        &service,
        &tenant_id,
        request.workflow_id.as_deref(),
        request.version,
        request.source,
    )
    .await
    {
        Ok(source) => source,
        Err(refusal) => return refusal,
    };
    let wf = match runtara_dsl::lisp_steps::parse_workflow(&source) {
        Ok(wf) => wf,
        Err(diag) => {
            let dto = crate::api::dto::workflows::ValidationErrorDto::from_lisp_diagnostic(
                &source, &diag,
            );
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "success": false,
                    "error": "workflow_validation_error",
                    "message": diag.to_string(),
                    "validationErrors": [dto],
                })),
            );
        }
    };

    // A source the save would refuse is refused here too, before its effects are planned.
    if let Err(refused) = crate::api::services::workflows::validate_lisp_execution_timeout(&wf) {
        return map_service_error_to_response(refused);
    }

    let mut children = BTreeMap::new();
    if !runtara_dsl::lisp_steps::summary::collect_embed_steps(&wf).is_empty() {
        match crate::compiler::child_workflows::load_lisp_child_workflows_for_validation(
            &pool, &tenant_id, &wf,
        )
        .await
        {
            Ok(infos) => {
                for info in infos {
                    if let Ok(cwf) = runtara_dsl::lisp_steps::parse_workflow(&info.lisp_source) {
                        children.insert(info.workflow_ref.workflow_id, (info.lisp_source, cwf));
                    }
                }
            }
            Err(e) => {
                return map_service_error_to_response(
                    crate::api::services::workflows::ServiceError::DatabaseError(format!(
                        "Failed to load child workflows: {e}"
                    )),
                );
            }
        }
    }

    let catalog = crate::workflow_agents::catalog_with_workflow_agents(&agent_catalog, &tenant_id);
    let plan =
        runtara_dsl::lisp_steps::dry_run::dry_run_prepare(&source, &wf, Some(&catalog), &children);
    (
        StatusCode::OK,
        Json(json!({ "success": true, "data": plan })),
    )
}

/// Dry-run a workflow: compiled as deploy would compile it, every effect
/// answered by `mocks`, nothing durable written.
#[utoipa::path(
    post,
    path = "/api/runtime/workflows/dry-run",
    request_body = crate::api::dto::dry_run::DryRunRequest,
    responses(
        (status = 200, description = "The run's outcome and trace", body = crate::api::dto::dry_run::DryRunResponse),
        (status = 400, description = "Invalid source, mocks or options", body = Value),
        (status = 403, description = "Agent not enabled or child workflow unapproved", body = Value),
        (status = 404, description = "No such workflow or version", body = Value),
        (status = 429, description = "Rate limit exceeded", body = Value),
        (status = 503, description = "Runner unavailable", body = Value)
    ),
    tag = "workflow-controller"
)]
pub async fn dry_run_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(agent_catalog): State<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
    Json(mut request): Json<crate::api::dto::dry_run::DryRunRequest>,
) -> (StatusCode, Json<Value>) {
    use crate::api::dto::repl::ReplEvalError;
    let service = WorkflowService::new(
        Arc::new(WorkflowRepository::new(pool)),
        engine.clone(),
        agent_catalog,
    );
    // Source given inline is dry-run as given, and names no saved version. A
    // saved version is named, and not handed over as source: the engine reads
    // it, and runs the artifact it compiled for it where it has one.
    let source = match (request.source.take(), request.workflow_id.clone()) {
        (Some(source), _) => {
            request.workflow_id = None;
            request.version = None;
            request.source = Some(source.clone());
            source
        }
        (None, Some(workflow_id)) => {
            match service
                .read_lisp_source(&tenant_id, &workflow_id, request.version)
                .await
            {
                Ok(stored) => {
                    // The version as it is now: "latest" does not move under the run.
                    request.version = Some(stored.version);
                    stored.source
                }
                Err(refused) => return map_service_error_to_response(refused),
            }
        }
        (None, None) => match resolve_source(&service, &tenant_id, None, None, None).await {
            Ok(source) => source,
            Err(refusal) => return refusal,
        },
    };
    // A source the save would refuse is refused here too (one that does not parse is
    // reported by the dry run itself).
    if let Ok(wf) = runtara_dsl::lisp_steps::parse_workflow(&source)
        && let Err(refused) = crate::api::services::workflows::validate_lisp_execution_timeout(&wf)
    {
        return map_service_error_to_response(refused);
    }
    match engine.dry_run(&tenant_id, request).await {
        Ok(response) => (
            StatusCode::OK,
            Json(json!({ "success": true, "data": response })),
        ),
        Err(err) => {
            let (status, code) = match &err {
                ReplEvalError::InvalidInput(_) => (StatusCode::BAD_REQUEST, "invalid_input"),
                ReplEvalError::NotApproved(_) => (StatusCode::FORBIDDEN, "forbidden"),
                ReplEvalError::RateLimitExceeded(_) => {
                    (StatusCode::TOO_MANY_REQUESTS, "rate_limit_exceeded")
                }
                ReplEvalError::ServiceUnavailable(_) => {
                    (StatusCode::SERVICE_UNAVAILABLE, "service_unavailable")
                }
                ReplEvalError::ExecutionFailed(_) => {
                    (StatusCode::INTERNAL_SERVER_ERROR, "execution_failed")
                }
            };
            (
                status,
                Json(json!({
                    "success": false,
                    "error": code,
                    "code": code,
                    "message": err.to_string(),
                })),
            )
        }
    }
}

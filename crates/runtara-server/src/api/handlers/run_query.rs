// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A workflow's runs queried as records (`docs/workflow-records.md`): the
//! routes people and AI tools read a workflow's store through.

use std::sync::Arc;

use axum::{Json, extract::State, http::StatusCode};
use runtara_environment::run_query::{RunQuery, RunQueryResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use utoipa::ToSchema;

use crate::api::dto::common::{ApiResponse, ErrorResponse};
use crate::api::services::run_query::{self, QueryRunsError, WorkflowState};
use crate::engine::Engine;

/// OpenAPI-typed projection of [`RunQueryResult`].
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunQueryResultDto {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    pub has_more: bool,
}

impl From<RunQueryResult> for RunQueryResultDto {
    fn from(value: RunQueryResult) -> Self {
        Self {
            columns: value.columns,
            rows: value.rows,
            total: value.total,
            has_more: value.has_more,
        }
    }
}

/// A query over one workflow's runs.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RunQueryRequest {
    /// The workflow, by id or slug.
    pub workflow: String,
    /// What to read: `latestPerLabel`, `condition`, `unnest`, `select`,
    /// `groupBy`, `aggregates`, `orderBy`, `limit`, `offset`, `count`
    /// (`runtara_environment::run_query::RunQuery`).
    #[schema(value_type = Object)]
    #[serde(default)]
    pub query: RunQuery,
}

/// Query one workflow's runs: filter, group and aggregate them by run
/// columns and by paths into their state, nested objects and arrays
/// included.
#[utoipa::path(
    post,
    path = "/api/runtime/runs/query",
    request_body = RunQueryRequest,
    responses(
        (status = 200, description = "Columns and rows", body = ApiResponse<RunQueryResultDto>),
        (status = 400, description = "The query is not valid", body = ErrorResponse),
        (status = 404, description = "No such workflow", body = ErrorResponse),
        (status = 429, description = "Too many queries at once; try again shortly", body = ErrorResponse),
        (status = 401, description = "Missing Authorization header", body = ErrorResponse),
        (status = 500, description = "The query failed; the cause is logged, not returned", body = ErrorResponse),
        (status = 503, description = "The engine that answers queries is not reachable", body = ErrorResponse),
        (status = 504, description = "The query ran past its 30-second limit", body = ErrorResponse)
    ),
    tag = "runs"
)]
pub async fn run_query_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    State(pool): State<PgPool>,
    Json(request): Json<RunQueryRequest>,
) -> (StatusCode, Json<Value>) {
    match run_query::query(&pool, engine, &tenant_id, &request.workflow, request.query).await {
        Ok(result) => (
            StatusCode::OK,
            Json(json!(ApiResponse::success(RunQueryResultDto::from(result)))),
        ),
        Err(error) => {
            let (status, code, message) = match &error {
                QueryRunsError::Invalid(_) => (
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    error.to_string(),
                ),
                QueryRunsError::NoWorkflow(_) => {
                    (StatusCode::NOT_FOUND, "not_found", error.to_string())
                }
                QueryRunsError::Busy(_) => (
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limited",
                    error.to_string(),
                ),
                QueryRunsError::Timeout(_) => (
                    StatusCode::GATEWAY_TIMEOUT,
                    "query_timeout",
                    error.to_string(),
                ),
                QueryRunsError::Unavailable => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    error.to_string(),
                ),
                QueryRunsError::Failed(_) => {
                    tracing::warn!(error = %error, "a query over runs failed");
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "internal_error",
                        "could not query the workflow's runs".to_owned(),
                    )
                }
            };
            (
                status,
                Json(json!(ErrorResponse::with_message(code, message))),
            )
        }
    }
}

/// Records of one workflow to remove.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveRecordsRequest {
    /// The workflow, by id or slug.
    pub workflow: String,
    /// The run labels whose records to remove: 1 to 1,000.
    pub labels: Vec<String>,
    /// Also delete the runs that made the records as each ends, instead of
    /// keeping them until retention.
    #[serde(default)]
    pub purge: bool,
}

/// OpenAPI-typed projection of [`runtara_environment::record_removal::RemovedRecord`].
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemovedRecordDto {
    pub label: String,
    pub generation: i32,
    pub draining: i64,
}

/// OpenAPI-typed projection of [`runtara_environment::record_removal::RemoveRecordsResult`].
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoveRecordsResultDto {
    pub removed: Vec<RemovedRecordDto>,
}

impl From<runtara_environment::record_removal::RemoveRecordsResult> for RemoveRecordsResultDto {
    fn from(value: runtara_environment::record_removal::RemoveRecordsResult) -> Self {
        Self {
            removed: value
                .removed
                .into_iter()
                .map(|r| RemovedRecordDto {
                    label: r.label,
                    generation: r.generation,
                    draining: r.draining,
                })
                .collect(),
        }
    }
}

/// Remove records of one workflow. Each label's record is gone from
/// queries, `get-latest-run` and the label's history at once, and the next
/// run started with the label begins a new record. Runs of the label already
/// started, running or waiting for it, are not stopped: they run to their
/// end, apart from the new record (`draining` counts them).
#[utoipa::path(
    post,
    path = "/api/runtime/runs/remove",
    request_body = RemoveRecordsRequest,
    responses(
        (status = 200, description = "Each label removed: its new generation and the runs still draining", body = ApiResponse<RemoveRecordsResultDto>),
        (status = 400, description = "The request is not valid", body = ErrorResponse),
        (status = 404, description = "No such workflow", body = ErrorResponse),
        (status = 429, description = "Too many requests at once; try again shortly", body = ErrorResponse),
        (status = 401, description = "Missing Authorization header", body = ErrorResponse),
        (status = 500, description = "The removal failed; the cause is logged, not returned", body = ErrorResponse),
        (status = 503, description = "The engine is not reachable", body = ErrorResponse),
        (status = 504, description = "The removal ran past its limit", body = ErrorResponse)
    ),
    tag = "runs"
)]
pub async fn run_remove_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    State(pool): State<PgPool>,
    Json(request): Json<RemoveRecordsRequest>,
) -> (StatusCode, Json<Value>) {
    match run_query::remove(
        &pool,
        engine,
        &tenant_id,
        &request.workflow,
        request.labels,
        request.purge,
    )
    .await
    {
        Ok(result) => (
            StatusCode::OK,
            Json(json!(ApiResponse::success(RemoveRecordsResultDto::from(
                result
            )))),
        ),
        Err(error) => {
            let (status, code, message) = match &error {
                QueryRunsError::Invalid(_) => (
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    error.to_string(),
                ),
                QueryRunsError::NoWorkflow(_) => {
                    (StatusCode::NOT_FOUND, "not_found", error.to_string())
                }
                QueryRunsError::Busy(_) => (
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limited",
                    error.to_string(),
                ),
                QueryRunsError::Timeout(_) => (
                    StatusCode::GATEWAY_TIMEOUT,
                    "query_timeout",
                    error.to_string(),
                ),
                QueryRunsError::Unavailable => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    error.to_string(),
                ),
                QueryRunsError::Failed(_) => {
                    tracing::warn!(error = %error, "removing workflow records failed");
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "internal_error",
                        "could not remove the workflow's records".to_owned(),
                    )
                }
            };
            (
                status,
                Json(json!(ErrorResponse::with_message(code, message))),
            )
        }
    }
}

/// The tenant's workflows, each with the state schema its runs keep: what
/// to write `POST /api/runtime/runs/query` from.
#[utoipa::path(
    get,
    path = "/api/runtime/runs/state",
    responses(
        (status = 200, description = "The workflows and their state schemas", body = ApiResponse<Vec<WorkflowState>>),
        (status = 401, description = "Missing Authorization header", body = ErrorResponse),
        (status = 500, description = "Failed to describe run state", body = ErrorResponse)
    ),
    tag = "runs"
)]
pub async fn run_state_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    State(pool): State<PgPool>,
) -> (StatusCode, Json<Value>) {
    match run_query::describe_with_counts(&pool, engine.as_ref(), &tenant_id).await {
        Ok(workflows) => (StatusCode::OK, Json(json!(ApiResponse::success(workflows)))),
        Err(error) => {
            tracing::error!(error = %error, "describing run state failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!(ErrorResponse::with_message(
                    "internal_error",
                    "could not read the tenant's workflows"
                ))),
            )
        }
    }
}

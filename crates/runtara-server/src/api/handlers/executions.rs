/// Handlers for execution-related endpoints
use crate::api::dto::common::ApiResponse;
use crate::api::dto::executions::{
    ExecutionFilters, ExecutionSummaryRequest, ListAllExecutionsQuery, ListAllExecutionsResponse,
    QueryExecutionsRequest, RunRange, RunSummary, SearchResponse,
};
use crate::api::dto::spaces::Scope;
use crate::api::dto::workflows::WorkflowInstanceDto;
use crate::api::handlers::common::execution_error_response;
use crate::api::repositories::spaces::SpaceRepository;
use crate::api::services::spaces::{RunScopeData, SpaceError, SpaceService};
use crate::engine::Engine;
use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Duration, TimeZone, Utc};
use serde::Deserialize;
use serde_json::Value;
use sqlx::PgPool;
use std::sync::Arc;
use utoipa::IntoParams;

fn api_error(
    status: StatusCode,
    code: &str,
    message: impl Into<String>,
) -> (StatusCode, Json<Value>) {
    let message = message.into();
    (
        status,
        Json(serde_json::json!({
            "success": false,
            "error": code,
            "code": code,
            "message": message,
        })),
    )
}

fn space_error_response(err: SpaceError) -> (StatusCode, Json<Value>) {
    match err {
        SpaceError::NotFound(msg) => api_error(StatusCode::NOT_FOUND, "not_found", msg),
        SpaceError::InvalidRequest(msg) => {
            api_error(StatusCode::BAD_REQUEST, "invalid_request", msg)
        }
        SpaceError::Validation { code, message } => {
            api_error(StatusCode::BAD_REQUEST, code, message)
        }
        SpaceError::Conflict { code, message } => api_error(StatusCode::CONFLICT, code, message),
        SpaceError::Forbidden { code, message } => api_error(StatusCode::FORBIDDEN, code, message),
        SpaceError::Internal(msg) => {
            tracing::error!("Space service error in executions handler: {msg}");
            api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", msg)
        }
    }
}

/// Resolve workspace timezone range (`today`, `yesterday`, `7d`, `custom`) into
/// UTC `[from, to]` boundaries compatible with `ExecutionFilters`.
pub(crate) fn resolve_range_window(
    range: RunRange,
    explicit_from: Option<DateTime<Utc>>,
    explicit_to: Option<DateTime<Utc>>,
    time_zone: &str,
) -> (Option<DateTime<Utc>>, Option<DateTime<Utc>>) {
    let tz: chrono_tz::Tz = time_zone.parse().unwrap_or(chrono_tz::UTC);
    let local_today = Utc::now().with_timezone(&tz).date_naive();
    let day_start_utc = |date: chrono::NaiveDate| -> Option<DateTime<Utc>> {
        let naive = date.and_hms_opt(0, 0, 0)?;
        tz.from_local_datetime(&naive)
            .earliest()
            .map(|dt| dt.with_timezone(&Utc))
    };
    let day_end_utc = |date: chrono::NaiveDate| -> Option<DateTime<Utc>> {
        day_start_utc(date + Duration::days(1))
            .and_then(|dt| dt.checked_sub_signed(Duration::microseconds(1)))
    };

    match range {
        RunRange::Today => (
            explicit_from.or_else(|| day_start_utc(local_today)),
            explicit_to.or_else(|| day_end_utc(local_today)),
        ),
        RunRange::Yesterday => {
            let yesterday = local_today - Duration::days(1);
            (
                explicit_from.or_else(|| day_start_utc(yesterday)),
                explicit_to.or_else(|| day_end_utc(yesterday)),
            )
        }
        RunRange::SevenDays => {
            let start = local_today - Duration::days(6);
            (
                explicit_from.or_else(|| day_start_utc(start)),
                explicit_to.or_else(|| day_end_utc(local_today)),
            )
        }
        RunRange::Custom => (explicit_from, explicit_to),
    }
}

type ApiErrorResponse = (StatusCode, Json<Value>);

fn resolve_scoped_workflows(
    scope_data: &RunScopeData,
    space_id: Option<&str>,
    cut: Option<&str>,
) -> Result<(String, Option<Vec<String>>), ApiErrorResponse> {
    let clean_space = space_id.map(str::trim).filter(|s| !s.is_empty());
    let clean_cut = cut
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(sid) = clean_space
        && scope_data.tree.get(sid).is_none()
    {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "No such space.",
        ));
    }
    if let Some(cid) = clean_cut.as_deref()
        && scope_data.tree.get(cid).is_none()
    {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "No such cut space.",
        ));
    }
    let root_id = clean_space.unwrap_or(&scope_data.tree.top.id).to_string();
    if clean_space.is_none() && clean_cut.is_none() {
        return Ok((root_id, None));
    }
    let scope = Scope {
        space_id: root_id.clone(),
        cut: clean_cut,
    };
    let wf_ids = scope_data
        .workflows
        .values()
        .filter(|w| {
            scope_data
                .tree
                .in_scope(&w.effective_space_id, &w.tags, &scope)
        })
        .map(|w| w.workflow_id.clone())
        .collect();
    Ok((root_id, Some(wf_ids)))
}

/// The runs `from_space` (cut to `cut`) handed to another space, as the
/// space rollup counts them (`handoffsToday`): `None` without `from_space`.
fn resolve_handoff(
    scope_data: &RunScopeData,
    from_space: Option<&str>,
    cut: Option<&str>,
) -> Result<Option<runtara_environment::handoff::HandoffFilter>, ApiErrorResponse> {
    let Some(from_space) = from_space.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let cut = cut
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if scope_data.tree.get(from_space).is_none() {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "No such space.",
        ));
    }
    if let Some(cid) = cut.as_deref()
        && scope_data.tree.get(cid).is_none()
    {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "No such cut space.",
        ));
    }
    let scope = Scope {
        space_id: from_space.to_owned(),
        cut,
    };
    Ok(Some(crate::api::services::spaces::handoff_filter(
        scope_data
            .workflows
            .values()
            .map(|w| (w.workflow_id.as_str(), w.effective_space_id.as_str())),
        scope_data
            .workflows
            .values()
            .filter(|w| {
                scope_data
                    .tree
                    .in_scope(&w.effective_space_id, &w.tags, &scope)
            })
            .map(|w| w.workflow_id.as_str()),
    )))
}

pub(crate) fn dto_to_run_summary(
    dto: WorkflowInstanceDto,
    scope_data: &RunScopeData,
    scope_root: &str,
) -> RunSummary {
    let wf_meta = scope_data.workflows.get(&dto.workflow_id);
    let workflow_name = dto
        .workflow_name
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| wf_meta.map(|w| w.name.clone()))
        .unwrap_or_else(|| dto.workflow_id.clone());
    let space_id = dto
        .space_id
        .clone()
        .or_else(|| wf_meta.and_then(|w| w.space_id.clone()));
    let space_path = wf_meta
        .map(|w| {
            scope_data
                .tree
                .path_below(&w.effective_space_id, scope_root)
        })
        .unwrap_or_default();
    let started_at = dto
        .started_at
        .as_deref()
        .or(Some(dto.created.as_str()))
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(Utc::now);
    let status = crate::workers::runtara_dto::workflow_instance_display_status(&dto);
    RunSummary {
        id: dto.id,
        workflow_id: dto.workflow_id,
        workflow_name,
        space_id,
        space_path,
        started_by: dto.started_by.unwrap_or_else(|| "manual".to_string()),
        started_by_user: dto.started_by_user,
        started_at,
        duration_ms: dto.duration_ms,
        status,
        status_text: dto.status_text,
        decision_id: dto.decision_id,
        run_label: dto.run_label,
        termination_type: dto.termination_type,
    }
}

/// List all executions across all workflows with filtering, sorting, and pagination
#[utoipa::path(
    get,
    path = "/api/runtime/executions",
    params(ListAllExecutionsQuery),
    responses(
        (status = 200, description = "List of executions retrieved successfully", body = ListAllExecutionsResponse),
        (status = 400, description = "Invalid request parameters", body = Value),
        (status = 401, description = "Missing Authorization header", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "executions-controller"
)]
pub async fn list_all_executions_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    State(pool): State<PgPool>,
    Query(query): Query<ListAllExecutionsQuery>,
) -> (StatusCode, Json<Value>) {
    let is_summary_view = match query
        .view
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => false,
        Some("summary") => true,
        Some(other) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_view",
                format!("Invalid view '{other}'. Valid values: summary"),
            );
        }
    };

    let mut filters = match parse_filters(&query) {
        Ok(f) => f,
        Err(e) => return api_error(StatusCode::BAD_REQUEST, "invalid_query", e),
    };

    if !is_summary_view {
        let size = query.size.map(|s| s.clamp(1, 100));
        if query.space_id.is_some() || query.cut.is_some() || query.handoff_from_space_id.is_some()
        {
            let spaces = SpaceService::new(SpaceRepository::new(pool.clone()));
            let scope_data = match spaces.load_run_scope_data(&tenant_id).await {
                Ok(data) => data,
                Err(e) => return space_error_response(e),
            };
            let (_, wf_ids) = match resolve_scoped_workflows(
                &scope_data,
                query.space_id.as_deref(),
                query.cut.as_deref(),
            ) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            filters.workflow_ids = wf_ids;
            filters.handoff = match resolve_handoff(
                &scope_data,
                query.handoff_from_space_id.as_deref(),
                query.handoff_cut.as_deref(),
            ) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
        }
        return match engine
            .list_all_executions(&tenant_id, query.page, size, filters)
            .await
        {
            Ok(page) => {
                let response = ListAllExecutionsResponse {
                    success: true,
                    data: page,
                };
                (
                    StatusCode::OK,
                    Json(serde_json::to_value(response).unwrap()),
                )
            }
            Err(e) => {
                tracing::error!("Failed to list executions: {:?}", e);
                execution_error_response(&e)
            }
        };
    }

    // M4 Summary View (`view=summary`)
    // Sample starts (`Sample trigger`) are no runs: none is listed or counted.
    let (display_statuses, exclude_label_refused, only_label_refused) = match query
        .show
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None | Some("all") => (None, false, false),
        Some("completed") => (Some(vec!["completed".to_string()]), false, false),
        Some("failed") => (Some(vec!["failed".to_string()]), true, false),
        Some("turned_away") => (None, false, true),
        Some("suspended") => (
            Some(vec!["suspended".to_string(), "paused".to_string()]),
            false,
            false,
        ),
        Some("running") => (
            Some(vec!["running".to_string(), "retrying".to_string()]),
            false,
            false,
        ),
        Some("cancelled") => (Some(vec!["cancelled".to_string()]), false, false),
        Some(other) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_show",
                format!(
                    "Invalid show '{other}'. Valid values: all, failed, turned_away, suspended, running, completed, cancelled"
                ),
            );
        }
    };

    let range = match default_summary_range(
        query.range.as_deref(),
        filters.created_from,
        filters.created_to,
    ) {
        Ok(r) => r,
        Err(msg) => return api_error(StatusCode::BAD_REQUEST, "invalid_range", msg),
    };

    let spaces = SpaceService::new(SpaceRepository::new(pool.clone()));
    let scope_data = match spaces.load_run_scope_data(&tenant_id).await {
        Ok(data) => data,
        Err(e) => return space_error_response(e),
    };
    let (scope_root, wf_ids) = match resolve_scoped_workflows(
        &scope_data,
        query.space_id.as_deref(),
        query.cut.as_deref(),
    ) {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    let (created_from, created_to) = resolve_range_window(
        range,
        filters.created_from,
        filters.created_to,
        &scope_data.time_zone,
    );
    filters.created_from = created_from;
    filters.created_to = created_to;
    filters.workflow_ids = wf_ids;
    filters.handoff = match resolve_handoff(
        &scope_data,
        query.handoff_from_space_id.as_deref(),
        query.handoff_cut.as_deref(),
    ) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    filters.display_statuses = display_statuses;
    filters.exclude_label_refused = exclude_label_refused;
    filters.only_label_refused = only_label_refused;
    // Activity reads newest first by when each run started, across workflows.
    if query.sort_by.is_none() {
        filters.sort_by = "started_at".to_string();
    }

    let page = crate::api::utils::pagination::normalize_page(query.page);
    let size = query.size.unwrap_or(50).clamp(1, 200);

    match engine
        .list_all_executions(&tenant_id, Some(page), Some(size), filters)
        .await
    {
        Ok(p) => {
            let content: Vec<RunSummary> = p
                .content
                .into_iter()
                .map(|dto| dto_to_run_summary(dto, &scope_data, &scope_root))
                .collect();
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "success": true,
                    "data": {
                        "content": content,
                        "totalPages": p.total_pages,
                        "totalElements": p.total_elements,
                        "size": p.size,
                        "number": p.number,
                        "first": p.first,
                        "last": p.last,
                        "numberOfElements": p.number_of_elements,
                    }
                })),
            )
        }
        Err(e) => {
            tracing::error!("Failed to list summary executions: {:?}", e);
            execution_error_response(&e)
        }
    }
}

fn default_summary_range(
    raw: Option<&str>,
    created_from: Option<DateTime<Utc>>,
    created_to: Option<DateTime<Utc>>,
) -> Result<RunRange, String> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => {
            if created_from.is_some() || created_to.is_some() {
                Ok(RunRange::Custom)
            } else {
                Ok(RunRange::Today)
            }
        }
        Some("today") => Ok(RunRange::Today),
        Some("yesterday") => Ok(RunRange::Yesterday),
        Some("7d") => Ok(RunRange::SevenDays),
        Some("custom") => Ok(RunRange::Custom),
        Some(other) => Err(format!(
            "Invalid range '{other}'. Valid values: today, yesterday, 7d, custom"
        )),
    }
}

/// List executions filtered by published state (plus the GET listing's
/// filters), optionally projecting selected state fields.
#[utoipa::path(
    post,
    path = "/api/runtime/executions/query",
    request_body = QueryExecutionsRequest,
    responses(
        (status = 200, description = "Matching executions", body = ListAllExecutionsResponse),
        (status = 400, description = "Invalid filters", body = Value),
        (status = 401, description = "Missing Authorization header", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "executions-controller"
)]
pub async fn query_executions_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    State(pool): State<PgPool>,
    Json(request): Json<QueryExecutionsRequest>,
) -> (StatusCode, Json<Value>) {
    let listing = request.listing();
    let filters = parse_query(&request);
    let mut filters = match filters {
        Ok(filters) => filters,
        Err(e) => {
            return api_error(StatusCode::BAD_REQUEST, "invalid_query", e);
        }
    };
    if request.space_id.is_some()
        || request.cut.is_some()
        || request.handoff_from_space_id.is_some()
    {
        let spaces = SpaceService::new(SpaceRepository::new(pool.clone()));
        let scope_data = match spaces.load_run_scope_data(&tenant_id).await {
            Ok(data) => data,
            Err(e) => return space_error_response(e),
        };
        if request.space_id.is_some() || request.cut.is_some() {
            let (_, wf_ids) = match resolve_scoped_workflows(
                &scope_data,
                request.space_id.as_deref(),
                request.cut.as_deref(),
            ) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            filters.workflow_ids = wf_ids;
        }
        if request.handoff_from_space_id.is_some() {
            filters.handoff = match resolve_handoff(
                &scope_data,
                request.handoff_from_space_id.as_deref(),
                request.handoff_cut.as_deref(),
            ) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
        }
    }
    match engine
        .list_all_executions(&tenant_id, listing.page, listing.size, filters)
        .await
    {
        Ok(page) => (
            StatusCode::OK,
            Json(
                serde_json::to_value(ListAllExecutionsResponse {
                    success: true,
                    data: page,
                })
                .unwrap(),
            ),
        ),
        Err(e) => {
            tracing::error!("Failed to query executions: {:?}", e);
            execution_error_response(&e)
        }
    }
}

#[utoipa::path(
    post,
    path = "/api/runtime/executions/summary",
    request_body = crate::api::dto::executions::ExecutionSummaryRequest,
    responses(
        (status = 200, description = "Execution status totals", body = crate::api::dto::executions::ExecutionSummaryResponse),
        (status = 400, description = "Invalid filters", body = Value)
    ),
    tag = "executions-controller"
)]
pub async fn execution_summary_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    State(pool): State<PgPool>,
    Json(request): Json<ExecutionSummaryRequest>,
) -> (StatusCode, Json<Value>) {
    let range = request.range.unwrap_or_else(|| {
        if request.created_from.is_some() || request.created_to.is_some() {
            RunRange::Custom
        } else {
            RunRange::Today
        }
    });
    let space_id = request.space_id.clone();
    let cut = request.cut.clone();
    let listing = request.listing();
    let mut filters = match parse_query(&listing) {
        Ok(filters) => filters,
        Err(error) => return api_error(StatusCode::BAD_REQUEST, "invalid_query", error),
    };

    let spaces = SpaceService::new(SpaceRepository::new(pool.clone()));
    let scope_data = match spaces.load_run_scope_data(&tenant_id).await {
        Ok(data) => data,
        Err(e) => return space_error_response(e),
    };
    let (_, wf_ids) =
        match resolve_scoped_workflows(&scope_data, space_id.as_deref(), cut.as_deref()) {
            Ok(v) => v,
            Err(resp) => return resp,
        };
    let (created_from, created_to) = resolve_range_window(
        range,
        filters.created_from,
        filters.created_to,
        &scope_data.time_zone,
    );
    filters.created_from = created_from;
    filters.created_to = created_to;
    filters.workflow_ids = wf_ids;
    filters.handoff = match resolve_handoff(
        &scope_data,
        listing.handoff_from_space_id.as_deref(),
        listing.handoff_cut.as_deref(),
    ) {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    match engine.execution_summary(&tenant_id, filters).await {
        Ok(data) => (
            StatusCode::OK,
            Json(serde_json::json!({"success": true, "data": data})),
        ),
        Err(error) => execution_error_response(&error),
    }
}

/// Query params for `GET /api/runtime/search`.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SearchQuery {
    /// Search query string (empty returns empty buckets).
    pub q: Option<String>,
}

/// Search across spaces, workflows, connections, and runs for global search (`GET /api/runtime/search?q=`).
#[utoipa::path(
    get,
    path = "/api/runtime/search",
    params(SearchQuery),
    responses(
        (status = 200, description = "Search results", body = ApiResponse<SearchResponse>),
        (status = 401, description = "Missing Authorization header", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "executions-controller"
)]
pub async fn search_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(engine): State<Arc<dyn Engine>>,
    State(pool): State<PgPool>,
    Query(query): Query<SearchQuery>,
) -> (StatusCode, Json<Value>) {
    let q_trim = query.q.as_deref().map(str::trim).unwrap_or("");
    if q_trim.is_empty() {
        return (
            StatusCode::OK,
            Json(
                serde_json::to_value(ApiResponse::success(SearchResponse {
                    spaces: Vec::new(),
                    workflows: Vec::new(),
                    connections: Vec::new(),
                    runs: Vec::new(),
                }))
                .unwrap(),
            ),
        );
    }
    let q_lower = q_trim.to_lowercase();
    let spaces_service = SpaceService::new(SpaceRepository::new(pool.clone()));
    let scope_data = match spaces_service.load_run_scope_data(&tenant_id).await {
        Ok(data) => data,
        Err(e) => return space_error_response(e),
    };
    let scope_root = scope_data.tree.top.id.clone();

    let spaces: Vec<_> = scope_data
        .tree
        .spaces
        .iter()
        .filter(|s| {
            s.name.to_lowercase().contains(&q_lower) || s.id.to_lowercase().contains(&q_lower)
        })
        .take(8)
        .cloned()
        .collect();

    let (workflows, connections) = match spaces_service
        .search_workflows_and_connections(&tenant_id, engine.as_ref(), &q_lower, 8)
        .await
    {
        Ok(pair) => pair,
        Err(e) => return space_error_response(e),
    };

    let search_term: String = q_trim.chars().take(250).collect();
    let mut filters = ExecutionFilters {
        search: Some(search_term),
        sort_by: "started_at".to_string(),
        sort_order: "DESC".to_string(),
        ..Default::default()
    };
    if uuid::Uuid::parse_str(q_trim).is_ok() {
        filters.exact_instance_id = Some(q_trim.to_string());
        filters.search = None;
    }

    let mut runs: Vec<RunSummary> = match engine
        .list_all_executions(&tenant_id, Some(0), Some(8), filters)
        .await
    {
        Ok(p) => p
            .content
            .into_iter()
            .map(|dto| dto_to_run_summary(dto, &scope_data, &scope_root))
            .collect(),
        Err(e) => {
            tracing::error!("Failed to search runs: {:?}", e);
            return execution_error_response(&e);
        }
    };

    runs.sort_by(|a, b| {
        b.started_at
            .cmp(&a.started_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    runs.truncate(8);

    (
        StatusCode::OK,
        Json(
            serde_json::to_value(ApiResponse::success(SearchResponse {
                spaces,
                workflows,
                connections,
                runs,
            }))
            .unwrap(),
        ),
    )
}

/// Parse and validate query parameters into filters
pub(crate) fn parse_filters(query: &ListAllExecutionsQuery) -> Result<ExecutionFilters, String> {
    // Parse statuses from comma-separated string
    let statuses = query.status.as_ref().map(|s| {
        s.split(',')
            .map(|status| status.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
    });

    // Validate statuses (must be lowercase to match DB and API response format).
    // `suspended` belongs here too: it is a status listings report, so it has to
    // be one callers can filter on.
    if let Some(ref status_list) = statuses {
        let valid_statuses = [
            "queued",
            "compiling",
            "running",
            "suspended",
            "completed",
            "failed",
            "timeout",
            "cancelled",
        ];
        for status in status_list {
            if !valid_statuses.contains(&status.as_str()) {
                return Err(format!(
                    "Invalid status '{}'. Valid values: {}",
                    status,
                    valid_statuses.join(", ")
                ));
            }
        }
    }

    // Parse and validate sort_by
    let sort_by = query.sort_by.as_deref().unwrap_or("completedAt");
    let sort_column = match sort_by {
        "createdAt" => "created_at",
        "startedAt" => "started_at",
        "completedAt" => "completed_at",
        "status" => "status",
        "workflowId" => "workflow_id",
        _ => {
            return Err(format!(
                "Invalid sortBy '{}'. Valid values: createdAt, startedAt, completedAt, status, workflowId",
                sort_by
            ));
        }
    };

    // Parse and validate sort_order
    let sort_order = query.sort_order.as_deref().unwrap_or("desc");
    let sort_order_sql = match sort_order.to_lowercase().as_str() {
        "asc" => "ASC",
        "desc" => "DESC",
        _ => {
            return Err(format!(
                "Invalid sortOrder '{}'. Valid values: asc, desc",
                sort_order
            ));
        }
    };

    let search = query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if search.as_ref().is_some_and(|s| s.chars().count() > 250) {
        return Err("Search must be at most 250 characters".into());
    }
    let run_label = runtara_dsl::run_label::normalize_run_label(query.run_label.as_deref())?;
    let parent_instance_id = query
        .parent_instance_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
    if parent_instance_id
        .as_ref()
        .is_some_and(|id| id.len() > 256 || id.chars().any(char::is_control))
    {
        return Err("parentInstanceId must be at most 256 bytes of printable text".into());
    }
    Ok(ExecutionFilters {
        search,
        run_label,
        parent_instance_id,
        workflow_id: query.workflow_id.clone(),
        statuses,
        created_from: query.created_from,
        created_to: query.created_to,
        completed_from: query.completed_from,
        completed_to: query.completed_to,
        sort_by: sort_column.to_string(),
        sort_order: sort_order_sql.to_string(),
        state_filters: Vec::new(),
        state_fields: Vec::new(),
        state_sort: None,
        display_statuses: None,
        workflow_ids: None,
        exclude_label_refused: false,
        only_label_refused: false,
        handoff: None,
        exact_instance_id: None,
    })
}

pub(crate) fn parse_query(request: &QueryExecutionsRequest) -> Result<ExecutionFilters, String> {
    let mut filters = parse_filters(&request.listing())?;
    filters.state_filters = runtara_environment::state_filter::parse_state_filters(
        &serde_json::to_vec(&request.state).map_err(|e| e.to_string())?,
    )?;
    filters.state_fields = request.state_fields.clone();
    filters.state_sort = request.state_sort.as_ref().map(Into::into);
    runtara_environment::operations::validate_fields(
        &filters.state_fields,
        filters.state_sort.as_ref(),
    )?;
    Ok(filters)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query_with_status(status: Option<&str>) -> ListAllExecutionsQuery {
        ListAllExecutionsQuery {
            search: None,
            run_label: None,
            parent_instance_id: None,
            page: None,
            size: None,
            workflow_id: None,
            status: status.map(|s| s.to_string()),
            created_from: None,
            created_to: None,
            completed_from: None,
            completed_to: None,
            sort_by: None,
            sort_order: None,
            ..Default::default()
        }
    }

    #[test]
    fn parse_filters_carries_a_trimmed_parent_filter() {
        let mut query = query_with_status(None);
        assert_eq!(parse_filters(&query).unwrap().parent_instance_id, None);
        query.parent_instance_id = Some("  parent-1 ".into());
        assert_eq!(
            parse_filters(&query).unwrap().parent_instance_id.as_deref(),
            Some("parent-1")
        );
        query.parent_instance_id = Some("   ".into());
        assert_eq!(parse_filters(&query).unwrap().parent_instance_id, None);
        query.parent_instance_id = Some("p".repeat(257));
        assert!(parse_filters(&query).is_err());
        query.parent_instance_id = Some("a\nb".into());
        assert!(parse_filters(&query).is_err());
    }

    #[test]
    fn parse_filters_without_status_leaves_it_unset() {
        let filters = parse_filters(&query_with_status(None)).expect("valid query");

        assert!(filters.statuses.is_none());
    }

    #[test]
    fn run_label_and_search_filters_are_optional_exact_and_bounded() {
        let mut query = query_with_status(None);
        query.search = Some(" Order/12 [done] ".into());
        query.run_label = Some(" Order/12 [done] ".into());
        let filters = parse_filters(&query).unwrap();
        assert_eq!(filters.search.as_deref(), Some("Order/12 [done]"));
        assert_eq!(filters.run_label.as_deref(), Some(" Order/12 [done] "));
        query.run_label = Some("bad\nlabel".into());
        assert!(parse_filters(&query).is_err());
        query.run_label = None;
        query.search = Some("x".repeat(251));
        assert!(parse_filters(&query).is_err());
        query.search = Some("%_\\".into());
        assert!(
            parse_filters(&query).is_ok(),
            "Search punctuation is literal, not label validation"
        );
    }

    #[test]
    fn parse_filters_keeps_every_status() {
        let filters = parse_filters(&query_with_status(Some("failed,cancelled"))).expect("valid");

        assert_eq!(
            filters.statuses,
            Some(vec!["failed".to_string(), "cancelled".to_string()])
        );
    }

    #[test]
    fn parse_filters_trims_and_drops_blank_entries() {
        let filters = parse_filters(&query_with_status(Some(" failed , ,cancelled "))).expect("ok");

        assert_eq!(
            filters.statuses,
            Some(vec!["failed".to_string(), "cancelled".to_string()])
        );
    }

    #[test]
    fn parse_filters_rejects_an_invalid_status_anywhere_in_the_list() {
        let error = parse_filters(&query_with_status(Some("failed,bogus")))
            .expect_err("bogus is not a status");

        assert!(error.contains("bogus"), "error should name the bad value");
    }

    #[test]
    fn parse_filters_sorts_by_when_runs_started() {
        let mut query = query_with_status(None);
        query.sort_by = Some("startedAt".to_string());
        let filters = parse_filters(&query).expect("valid");
        assert_eq!(filters.sort_by, "started_at");
        assert_eq!(filters.sort_order, "DESC");
    }

    #[test]
    fn parse_filters_accepts_suspended() {
        // Listings report `suspended`, so it has to be filterable too.
        let filters = parse_filters(&query_with_status(Some("suspended"))).expect("valid");

        assert_eq!(filters.statuses, Some(vec!["suspended".to_string()]));
    }

    #[test]
    fn parse_filters_accepts_every_status_the_api_documents() {
        let all = "queued,compiling,running,suspended,completed,failed,timeout,cancelled";
        let filters = parse_filters(&query_with_status(Some(all))).expect("valid");

        assert_eq!(filters.statuses.expect("statuses").len(), 8);
    }

    #[test]
    fn resolve_range_window_respects_workspace_timezone_boundaries() {
        let (from_today, to_today) =
            resolve_range_window(RunRange::Today, None, None, "America/New_York");
        let (from_yest, to_yest) =
            resolve_range_window(RunRange::Yesterday, None, None, "America/New_York");
        let (from_7d, to_7d) =
            resolve_range_window(RunRange::SevenDays, None, None, "America/New_York");
        assert!(from_today.is_some() && to_today.is_some());
        assert!(from_today.unwrap() < to_today.unwrap());
        assert_eq!(
            from_today.unwrap() - from_yest.unwrap(),
            Duration::hours(24)
        );
        assert!(to_yest.unwrap() < from_today.unwrap());
        assert_eq!(to_7d, to_today);
        assert!(from_7d.unwrap() < from_yest.unwrap());
        let (c_from, c_to) = resolve_range_window(RunRange::Custom, None, None, "UTC");
        assert!(c_from.is_none() && c_to.is_none());
    }

    #[test]
    fn run_status_empty_display_counts_has_all_eight_keys() {
        let map = crate::api::dto::executions::RunStatus::empty_display_counts();
        assert_eq!(map.len(), 8);
        for key in [
            "running",
            "paused",
            "suspended",
            "failed",
            "completed",
            "cancelled",
            "retrying",
            "sample",
        ] {
            assert_eq!(map.get(key), Some(&0));
        }
    }

    #[test]
    fn default_summary_range_uses_custom_when_created_bounds_present() {
        let now = Utc::now();
        assert_eq!(
            default_summary_range(None, None, None).unwrap(),
            RunRange::Today
        );
        assert_eq!(
            default_summary_range(None, Some(now), None).unwrap(),
            RunRange::Custom
        );
        assert_eq!(
            default_summary_range(None, None, Some(now)).unwrap(),
            RunRange::Custom
        );
        assert_eq!(
            default_summary_range(Some("today"), Some(now), None).unwrap(),
            RunRange::Today
        );
        assert!(default_summary_range(Some("bogus"), None, None).is_err());
    }

    #[tokio::test]
    async fn query_executions_400_error_returns_uniform_envelope() {
        use axum::{Router, body::Body, http::Request, routing::post};
        use tower::ServiceExt;

        #[derive(Clone)]
        struct TestState {
            engine: Arc<dyn Engine>,
            pool: PgPool,
        }
        impl axum::extract::FromRef<TestState> for Arc<dyn Engine> {
            fn from_ref(state: &TestState) -> Self {
                state.engine.clone()
            }
        }
        impl axum::extract::FromRef<TestState> for PgPool {
            fn from_ref(state: &TestState) -> Self {
                state.pool.clone()
            }
        }
        let state = TestState {
            engine: crate::engine::without_runtime(),
            // Never connected: the request is refused before it reads a space.
            pool: sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://localhost/unused")
                .unwrap(),
        };
        let app = Router::new()
            .route(
                "/api/runtime/executions/query",
                post(query_executions_handler),
            )
            .with_state(state)
            .layer(axum::middleware::from_fn(
                |mut req: axum::extract::Request, next: axum::middleware::Next| async move {
                    req.extensions_mut().insert(crate::auth::AuthContext {
                        org_id: "tenant-1".to_string(),
                        user_id: "user-1".to_string(),
                        auth_method: crate::auth::AuthMethod::Unauthenticated,
                        role: None,
                        api_key_scope: crate::authz::ApiKeyScope::Full,
                        jti: None,
                        email: None,
                        email_verified: None,
                        name: None,
                        issuer: None,
                    });
                    next.run(req).await
                },
            ));

        let resp = app
            .oneshot(
                Request::post("/api/runtime/executions/query")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"status":"BOGUS_STATUS"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["success"], false);
        assert_eq!(body["error"], "invalid_query");
        assert_eq!(body["code"], "invalid_query");
        assert!(
            body["message"]
                .as_str()
                .is_some_and(|s| s.contains("BOGUS_STATUS"))
        );
    }
}

/// Handlers for execution-related endpoints
use crate::api::dto::common::ApiResponse;
use crate::api::dto::executions::{
    ExecutionFilters, ExecutionSummaryRequest, ListAllExecutionsQuery, ListAllExecutionsResponse,
    QueryExecutionsRequest, RunRange, RunStatus, RunSummary, SearchResponse,
};
use crate::api::dto::spaces::Scope;
use crate::api::dto::workflows::WorkflowInstanceDto;
use crate::api::handlers::common::execution_error_response;
use crate::api::repositories::spaces::SpaceRepository;
use crate::api::repositories::triggers::TriggerRepository;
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
        SpaceError::Entitlement(denial) => (StatusCode::FORBIDDEN, Json(denial.json_body())),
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

async fn collect_sample_runs(
    pool: &PgPool,
    tenant_id: &str,
    scope_data: &RunScopeData,
    scope_root: &str,
    filters: &ExecutionFilters,
    include_samples: bool,
) -> Vec<RunSummary> {
    if !include_samples || filters.run_label.is_some() || filters.parent_instance_id.is_some() {
        return Vec::new();
    }
    let Ok(triggers) = TriggerRepository::new(pool.clone())
        .list(Some(tenant_id))
        .await
    else {
        return Vec::new();
    };
    filter_sample_runs_from_triggers(triggers, scope_data, scope_root, filters, include_samples)
}

fn filter_sample_runs_from_triggers(
    triggers: Vec<crate::api::dto::triggers::InvocationTrigger>,
    scope_data: &RunScopeData,
    scope_root: &str,
    filters: &ExecutionFilters,
    include_samples: bool,
) -> Vec<RunSummary> {
    if !include_samples || filters.run_label.is_some() || filters.parent_instance_id.is_some() {
        return Vec::new();
    }
    let search_lower = filters
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let mut out = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    for t in triggers {
        let Some(wf_id) = t.workflow_id.as_deref().filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        if let Some(target_wf) = filters.workflow_id.as_deref()
            && wf_id != target_wf
        {
            continue;
        }
        if let Some(allowed) = filters.workflow_ids.as_ref()
            && !allowed.iter().any(|id| id == wf_id)
        {
            continue;
        }
        let Some(cfg) = t.configuration.as_ref() else {
            continue;
        };
        let Some(sample_id) = cfg
            .get("sample_run_id")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        else {
            continue;
        };
        if !seen_ids.insert(sample_id.to_string()) {
            continue;
        }
        let started_at = cfg
            .get("sample_run_at")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or(t.updated_at);
        if let Some(from) = filters.created_from
            && started_at < from
        {
            continue;
        }
        if let Some(to) = filters.created_to
            && started_at > to
        {
            continue;
        }
        if let Some(from) = filters.completed_from
            && started_at < from
        {
            continue;
        }
        if let Some(to) = filters.completed_to
            && started_at > to
        {
            continue;
        }
        if let Some(exact) = filters.exact_instance_id.as_deref()
            && sample_id != exact
        {
            continue;
        }

        let wf_meta = scope_data.workflows.get(wf_id);
        let workflow_name = wf_meta
            .map(|w| w.name.clone())
            .unwrap_or_else(|| wf_id.to_string());
        if let Some(q) = search_lower.as_deref() {
            let id_match = sample_id.to_lowercase().contains(q);
            let wf_id_match = wf_id.to_lowercase().contains(q);
            let wf_name_match = workflow_name.to_lowercase().contains(q);
            let status_match = "sample".contains(q);
            if !(id_match || wf_id_match || wf_name_match || status_match) {
                continue;
            }
        }
        let space_id = wf_meta.and_then(|w| w.space_id.clone());
        let space_path = wf_meta
            .map(|w| {
                scope_data
                    .tree
                    .path_below(&w.effective_space_id, scope_root)
            })
            .unwrap_or_default();
        out.push(RunSummary {
            id: sample_id.to_string(),
            workflow_id: wf_id.to_string(),
            workflow_name,
            space_id,
            space_path,
            started_by: "sample".to_string(),
            started_by_user: None,
            started_at,
            duration_ms: Some(0),
            status: RunStatus::Sample,
            status_text: Some("Sample trigger".to_string()),
            decision_id: None,
            run_label: None,
        });
    }
    out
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
        if query.space_id.is_some() || query.cut.is_some() {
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
    let (display_statuses, include_samples, exclude_label_refused) = match query
        .show
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None | Some("all") => (None, true, false),
        Some("completed") => (Some(vec!["completed".to_string()]), true, false),
        Some("failed") => (Some(vec!["failed".to_string()]), false, true),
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
                    "Invalid show '{other}'. Valid values: all, failed, suspended, running, completed, cancelled"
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
    filters.display_statuses = display_statuses;
    filters.exclude_label_refused = exclude_label_refused;
    if query.sort_by.is_none() {
        filters.sort_by = "created_at".to_string();
    }

    let page = crate::api::utils::pagination::normalize_page(query.page);
    let size = query.size.unwrap_or(50).clamp(1, 200);

    let samples = collect_sample_runs(
        &pool,
        &tenant_id,
        &scope_data,
        &scope_root,
        &filters,
        include_samples,
    )
    .await;

    if samples.is_empty() {
        return match engine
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
        };
    }

    let needed_end = ((i64::from(page) + 1) * i64::from(size)).max(1) as usize;
    let fetch_all_for_non_db_sort = matches!(filters.sort_by.as_str(), "status" | "workflow_id");
    let mut runtime_total = 0i64;
    let mut merged: Vec<MergedRunRow> = Vec::new();
    let mut chunk_page = 0i32;
    loop {
        let runtime_page = match engine
            .list_all_executions(&tenant_id, Some(chunk_page), Some(200), filters.clone())
            .await
        {
            Ok(p) => p,
            Err(e) => {
                tracing::error!("Failed to list summary executions: {:?}", e);
                return execution_error_response(&e);
            }
        };
        if chunk_page == 0 {
            runtime_total = runtime_page.total_elements;
        }
        let is_last = runtime_page.last || runtime_page.content.is_empty();
        for dto in runtime_page.content {
            let completed_at = dto
                .completed_at
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&Utc));
            let summary = dto_to_run_summary(dto, &scope_data, &scope_root);
            merged.push(MergedRunRow {
                summary,
                completed_at,
            });
        }
        if is_last || (!fetch_all_for_non_db_sort && merged.len() >= needed_end) {
            break;
        }
        chunk_page = chunk_page.saturating_add(1);
    }

    let total_elements = runtime_total + samples.len() as i64;
    for sample in samples {
        let completed_at = Some(sample.started_at);
        merged.push(MergedRunRow {
            summary: sample,
            completed_at,
        });
    }
    let (content, total_pages, number_of_elements) = sort_and_paginate_merged_runs(
        merged,
        &filters.sort_by,
        &filters.sort_order,
        page,
        size,
        total_elements,
    );
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "success": true,
            "data": {
                "content": content,
                "totalPages": total_pages,
                "totalElements": total_elements,
                "size": size,
                "number": page,
                "first": page == 0,
                "last": page >= total_pages.max(1) - 1,
                "numberOfElements": number_of_elements,
            }
        })),
    )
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

struct MergedRunRow {
    summary: RunSummary,
    completed_at: Option<DateTime<Utc>>,
}

fn sort_and_paginate_merged_runs(
    mut entries: Vec<MergedRunRow>,
    sort_by: &str,
    sort_order: &str,
    page: i32,
    size: i32,
    total_elements: i64,
) -> (Vec<RunSummary>, i32, i32) {
    use std::cmp::Ordering;

    let asc = sort_order.eq_ignore_ascii_case("ASC");
    let apply_dir = |ord: Ordering| if asc { ord } else { ord.reverse() };
    entries.sort_by(|a, b| {
        let primary = match sort_by {
            // Mirrors `runtara-environment/src/db.rs` (`finished_at_desc` / `finished_at_asc`):
            // both ASC and DESC place `completed_at = None` (`NULLS LAST`).
            "completed_at" => match (a.completed_at, b.completed_at) {
                (Some(ca), Some(cb)) => apply_dir(ca.cmp(&cb)),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            },
            "status" => apply_dir(a.summary.status.as_str().cmp(b.summary.status.as_str())),
            "workflow_id" => apply_dir(a.summary.workflow_id.cmp(&b.summary.workflow_id)),
            _ => apply_dir(a.summary.started_at.cmp(&b.summary.started_at)),
        };
        primary
            .then_with(|| apply_dir(a.summary.started_at.cmp(&b.summary.started_at)))
            .then_with(|| apply_dir(a.summary.id.cmp(&b.summary.id)))
    });

    let offset = (page.max(0) as usize).saturating_mul(size.max(1) as usize);
    let content: Vec<RunSummary> = entries
        .into_iter()
        .skip(offset)
        .take(size.max(1) as usize)
        .map(|row| row.summary)
        .collect();
    let number_of_elements = content.len() as i32;
    let total_pages = if total_elements == 0 {
        0
    } else {
        ((total_elements as f64) / (f64::from(size.max(1)))).ceil() as i32
    };
    (content, total_pages, number_of_elements)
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
    Json(request): Json<QueryExecutionsRequest>,
) -> (StatusCode, Json<Value>) {
    let listing = request.listing();
    let filters = parse_query(&request);
    let filters = match filters {
        Ok(filters) => filters,
        Err(e) => {
            return api_error(StatusCode::BAD_REQUEST, "invalid_query", e);
        }
    };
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
    let mut filters = match parse_query(&request.listing()) {
        Ok(filters) => filters,
        Err(error) => return api_error(StatusCode::BAD_REQUEST, "invalid_query", error),
    };

    let spaces = SpaceService::new(SpaceRepository::new(pool.clone()));
    let scope_data = match spaces.load_run_scope_data(&tenant_id).await {
        Ok(data) => data,
        Err(e) => return space_error_response(e),
    };
    let (scope_root, wf_ids) =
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

    let samples =
        collect_sample_runs(&pool, &tenant_id, &scope_data, &scope_root, &filters, true).await;

    match engine.execution_summary(&tenant_id, filters).await {
        Ok(mut data) => {
            let sample_count = samples.len() as i64;
            data.total += sample_count;
            if let Some(slot) = data.by_display_status.get_mut("sample") {
                *slot += sample_count;
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({"success": true, "data": data})),
            )
        }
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

/// Search across spaces, workflows, and runs for global search (`GET /api/runtime/search?q=`).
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

    let workflows = match spaces_service
        .search_workflows(&tenant_id, engine.as_ref(), &q_lower, 8)
        .await
    {
        Ok(w) => w,
        Err(e) => return space_error_response(e),
    };

    let search_term: String = q_trim.chars().take(250).collect();
    let mut filters = ExecutionFilters {
        search: Some(search_term),
        sort_by: "created_at".to_string(),
        sort_order: "DESC".to_string(),
        ..Default::default()
    };
    if uuid::Uuid::parse_str(q_trim).is_ok() {
        filters.exact_instance_id = Some(q_trim.to_string());
        filters.search = None;
    }

    let samples =
        collect_sample_runs(&pool, &tenant_id, &scope_data, &scope_root, &filters, true).await;
    let runtime_runs: Vec<RunSummary> = match engine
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

    let mut runs: Vec<RunSummary> = runtime_runs.into_iter().chain(samples).collect();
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
        "completedAt" => "completed_at",
        "status" => "status",
        "workflowId" => "workflow_id",
        _ => {
            return Err(format!(
                "Invalid sortBy '{}'. Valid values: createdAt, completedAt, status, workflowId",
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
        let map = RunStatus::empty_display_counts();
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

    #[test]
    fn sort_and_paginate_merged_runs_handles_offsets_past_1000_and_all_sort_fields() {
        let base = Utc::now();
        let make_row = |idx: i64, wf: &str, status: RunStatus, completed_offset: Option<i64>| {
            let started_at = base + Duration::seconds(idx);
            MergedRunRow {
                summary: RunSummary {
                    id: format!("run-{idx:04}"),
                    workflow_id: wf.to_string(),
                    workflow_name: wf.to_string(),
                    space_id: None,
                    space_path: String::new(),
                    started_by: "manual".to_string(),
                    started_by_user: None,
                    started_at,
                    duration_ms: Some(10),
                    status,
                    status_text: None,
                    decision_id: None,
                    run_label: None,
                },
                completed_at: completed_offset.map(|s| base + Duration::seconds(s)),
            }
        };

        // 1205 rows: verify page 6 with size 200 (offset 1200) returns the last 5 rows!
        let rows: Vec<MergedRunRow> = (0..1205)
            .map(|i| {
                if i == 1204 {
                    make_row(i, "wf_z", RunStatus::Sample, Some(i))
                } else {
                    make_row(i, "wf_a", RunStatus::Completed, Some(i))
                }
            })
            .collect();
        let (page6, total_pages, num) =
            sort_and_paginate_merged_runs(rows, "created_at", "DESC", 6, 200, 1205);
        assert_eq!(total_pages, 7);
        assert_eq!(num, 5);
        assert_eq!(page6[0].id, "run-0004");
        assert_eq!(page6[4].id, "run-0000");

        // Sort by completed_at ASC with NULLS LAST
        let mixed = vec![
            make_row(1, "wf_b", RunStatus::Running, None),
            make_row(2, "wf_a", RunStatus::Completed, Some(50)),
            make_row(3, "wf_c", RunStatus::Sample, Some(20)),
        ];
        let (by_comp, _, _) = sort_and_paginate_merged_runs(mixed, "completed_at", "ASC", 0, 10, 3);
        assert_eq!(
            by_comp.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec!["run-0003", "run-0002", "run-0001"]
        );

        // Sort by workflow_id ASC and status DESC
        let by_wf_rows = vec![
            make_row(1, "wf_b", RunStatus::Suspended, None),
            make_row(2, "wf_a", RunStatus::Completed, Some(10)),
            make_row(3, "wf_c", RunStatus::Sample, Some(20)),
        ];
        let (by_wf, _, _) =
            sort_and_paginate_merged_runs(by_wf_rows, "workflow_id", "ASC", 0, 10, 3);
        assert_eq!(
            by_wf
                .iter()
                .map(|r| r.workflow_id.as_str())
                .collect::<Vec<_>>(),
            vec!["wf_a", "wf_b", "wf_c"]
        );

        let by_st_rows = vec![
            make_row(1, "wf_b", RunStatus::Suspended, None),
            make_row(2, "wf_a", RunStatus::Completed, Some(10)),
            make_row(3, "wf_c", RunStatus::Sample, Some(20)),
        ];
        let (by_st, _, _) = sort_and_paginate_merged_runs(by_st_rows, "status", "ASC", 0, 10, 3);
        assert_eq!(
            by_st.iter().map(|r| r.status.as_str()).collect::<Vec<_>>(),
            vec!["completed", "sample", "suspended"]
        );
    }

    #[test]
    fn filter_sample_runs_from_triggers_filters_by_workflow_id_scope_and_range() {
        use crate::api::dto::triggers::{InvocationTrigger, TriggerType};
        use crate::api::repositories::spaces::{DimensionRow, SpaceRowRecord};
        use crate::api::services::spaces::{RunScopeWorkflow, SpaceTree};
        use std::collections::HashMap;

        let now = Utc::now();
        let top_space = SpaceRowRecord {
            id: "sp_top".into(),
            org_id: "t1".into(),
            name: "Acme".into(),
            slug: "acme".into(),
            parent_id: None,
            dimension_id: None,
            icon: None,
            created_at: now,
        };
        let child_space = SpaceRowRecord {
            id: "sp_fin".into(),
            org_id: "t1".into(),
            name: "Finance".into(),
            slug: "finance".into(),
            parent_id: Some("sp_top".into()),
            dimension_id: Some("dim_fn".into()),
            icon: None,
            created_at: now,
        };
        let dim = DimensionRow {
            id: "dim_fn".into(),
            org_id: "t1".into(),
            key: "function".into(),
            name: "Function".into(),
            noun: "team".into(),
            none_label: "No team".into(),
            position: 0,
            created_at: now,
        };
        let tree = SpaceTree::from_records(&[top_space, child_space], &[dim]).unwrap();
        let mut workflows = HashMap::new();
        workflows.insert(
            "wf-a".to_string(),
            RunScopeWorkflow {
                workflow_id: "wf-a".into(),
                name: "Workflow A".into(),
                space_id: Some("sp_fin".into()),
                effective_space_id: "sp_fin".into(),
                tags: vec![],
            },
        );
        workflows.insert(
            "wf-b".to_string(),
            RunScopeWorkflow {
                workflow_id: "wf-b".into(),
                name: "Workflow B".into(),
                space_id: Some("sp_top".into()),
                effective_space_id: "sp_top".into(),
                tags: vec![],
            },
        );
        let scope_data = RunScopeData {
            time_zone: "UTC".into(),
            tree,
            workflows,
        };

        let mk_trigger =
            |id: &str, wf_id: Option<&str>, sample_id: &str, at: DateTime<Utc>| InvocationTrigger {
                id: id.into(),
                tenant_id: Some("t1".into()),
                workflow_id: wf_id.map(str::to_owned),
                trigger_type: TriggerType::Http,
                active: true,
                configuration: Some(serde_json::json!({
                    "sample_run_id": sample_id,
                    "sample_run_at": at.to_rfc3339(),
                })),
                created_at: at,
                last_run: None,
                updated_at: at,
                remote_tenant_id: None,
                single_instance: false,
                space_id: None,
                tags: vec![],
                name: None,
                app: None,
                start_source: None,
                sample_status: Some("received".into()),
                sample_payload: None,
                received_via: Some("real".into()),
            };

        let triggers = vec![
            mk_trigger("tr-a", Some("wf-a"), "sample-a", now),
            mk_trigger("tr-a-dup", Some("wf-a"), "sample-a", now),
            mk_trigger("tr-b", Some("wf-b"), "sample-b", now - Duration::hours(2)),
            mk_trigger("tr-pending", None, "sample-pending", now),
        ];

        // Filtering by workflow_id keeps only wf-a and deduplicates sample_run_id.
        let wf_filters = ExecutionFilters {
            workflow_id: Some("wf-a".into()),
            ..Default::default()
        };
        let res = filter_sample_runs_from_triggers(
            triggers.clone(),
            &scope_data,
            "sp_top",
            &wf_filters,
            true,
        );
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].id, "sample-a");
        assert_eq!(res[0].workflow_id, "wf-a");
        assert_eq!(res[0].workflow_name, "Workflow A");
        assert_eq!(res[0].space_id.as_deref(), Some("sp_fin"));
        assert_eq!(res[0].space_path, "Finance");
        assert_eq!(res[0].status, RunStatus::Sample);

        // Space/cut scoping (`workflow_ids`) restricts to matching workflows.
        let (_, scoped_wfs) = resolve_scoped_workflows(&scope_data, Some("sp_fin"), None).unwrap();
        let scoped_filters = ExecutionFilters {
            workflow_ids: scoped_wfs,
            ..Default::default()
        };
        let scoped = filter_sample_runs_from_triggers(
            triggers.clone(),
            &scope_data,
            "sp_fin",
            &scoped_filters,
            true,
        );
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].id, "sample-a");

        // Time range filter excludes older sample-b.
        let range_filters = ExecutionFilters {
            created_from: Some(now - Duration::minutes(30)),
            created_to: Some(now + Duration::minutes(1)),
            ..Default::default()
        };
        let ranged = filter_sample_runs_from_triggers(
            triggers.clone(),
            &scope_data,
            "sp_top",
            &range_filters,
            true,
        );
        assert_eq!(ranged.len(), 1);
        assert_eq!(ranged[0].id, "sample-a");

        // Exact instance ID and include_samples=false checks.
        let exact_filters = ExecutionFilters {
            exact_instance_id: Some("sample-b".into()),
            ..Default::default()
        };
        let exact = filter_sample_runs_from_triggers(
            triggers.clone(),
            &scope_data,
            "sp_top",
            &exact_filters,
            true,
        );
        assert_eq!(exact.len(), 1);
        assert_eq!(exact[0].id, "sample-b");

        let excluded = filter_sample_runs_from_triggers(
            triggers,
            &scope_data,
            "sp_top",
            &ExecutionFilters::default(),
            false,
        );
        assert!(excluded.is_empty());
    }

    #[tokio::test]
    async fn query_executions_400_error_returns_uniform_envelope() {
        use axum::{Router, body::Body, http::Request, routing::post};
        use tower::ServiceExt;

        let engine: Arc<dyn Engine> = crate::engine::without_runtime();
        let app = Router::new()
            .route(
                "/api/runtime/executions/query",
                post(query_executions_handler),
            )
            .with_state(engine)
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
                        name: None,
                        issuer: None,
                        conversation: None,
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

    #[test]
    fn sort_and_paginate_merged_runs_places_null_completed_at_last_in_asc_and_desc() {
        let now = Utc::now();
        let mk_row =
            |id: &str, started_offset_secs: i64, completed: Option<DateTime<Utc>>| MergedRunRow {
                summary: RunSummary {
                    id: id.to_string(),
                    workflow_id: "wf-1".to_string(),
                    workflow_name: "WF".to_string(),
                    space_id: None,
                    space_path: String::new(),
                    started_by: "manual".to_string(),
                    started_by_user: None,
                    started_at: now + Duration::seconds(started_offset_secs),
                    duration_ms: None,
                    status: RunStatus::Completed,
                    status_text: None,
                    decision_id: None,
                    run_label: None,
                },
                completed_at: completed,
            };

        let rows = vec![
            mk_row("running-none", 30, None),
            mk_row("done-old", 10, Some(now + Duration::seconds(15))),
            mk_row("done-new", 20, Some(now + Duration::seconds(25))),
        ];

        let (desc, _, _) = sort_and_paginate_merged_runs(
            rows.iter()
                .map(|r| MergedRunRow {
                    summary: r.summary.clone(),
                    completed_at: r.completed_at,
                })
                .collect(),
            "completed_at",
            "DESC",
            0,
            10,
            3,
        );
        let desc_ids: Vec<&str> = desc.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(desc_ids, vec!["done-new", "done-old", "running-none"]);

        let (asc, _, _) = sort_and_paginate_merged_runs(rows, "completed_at", "ASC", 0, 10, 3);
        let asc_ids: Vec<&str> = asc.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(asc_ids, vec!["done-old", "done-new", "running-none"]);
    }
}

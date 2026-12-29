// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A workflow's Lisp source as text: read it, save it with the version and
//! concurrency rules of source editing, search across the tenant's
//! workflows.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use utoipa::{IntoParams, ToSchema};

use crate::api::handlers::workflows::map_service_error_to_response;
use crate::api::repositories::workflows::{SourceBase, WorkflowRepository};
use crate::api::services::live_events;
use crate::api::services::workflows::{ServiceError, WorkflowService};
use crate::auth::AuthContext;
use crate::engine::Engine;
use crate::middleware::tenant_auth::Source;
use crate::product_events::{EventType, ProductEvent, ProductEventSink};
use crate::valkey::live_bus::LiveEventBus;

/// The longest search pattern accepted.
const MAX_PATTERN_LEN: usize = 512;
/// The most matching lines a search returns.
const MAX_SEARCH_MATCHES: usize = 500;

#[derive(Debug, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
pub struct ReadSourceQuery {
    /// Version to read; the latest when absent.
    pub version: Option<i32>,
    /// Also return the layout sidecar's content (`layoutSidecarJson`).
    #[serde(default)]
    pub include_sidecar: bool,
}

/// Read a version's Lisp source, with its checksum and where it stands.
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/{id}/source",
    params(("id" = String, Path, description = "Workflow identifier"), ReadSourceQuery),
    responses(
        (status = 200, description = "The version's source", body = Value),
        (status = 404, description = "No such workflow or version", body = Value)
    ),
    tag = "workflow-controller"
)]
pub async fn read_workflow_source_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(agent_catalog): State<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
    Path(workflow_id): Path<String>,
    Query(query): Query<ReadSourceQuery>,
) -> (StatusCode, Json<Value>) {
    let service = WorkflowService::new(
        Arc::new(WorkflowRepository::new(pool.clone())),
        engine,
        agent_catalog,
    );
    match service
        .read_lisp_source(&tenant_id, &workflow_id, query.version)
        .await
    {
        Ok(stored) => {
            let sidecar = if query.include_sidecar && stored.has_layout_sidecar {
                repository_sidecar(&pool, &tenant_id, &workflow_id, stored.version).await
            } else {
                None
            };
            (
                StatusCode::OK,
                Json(json!({
                    "success": true,
                    "data": {
                        "layoutSidecarJson": sidecar,
                        "workflowId": workflow_id,
                        "version": stored.version,
                        "latestVersion": stored.latest_version,
                        "currentVersion": stored.current_version,
                        "isLatest": stored.is_latest,
                        "isCurrent": stored.is_current,
                        "checksum": stored.checksum,
                        "compiled": stored.compiled,
                        "layoutSidecar": if stored.has_layout_sidecar { "present" } else { "absent" },
                        "memoryMb": stored.memory_mb,
                        "source": stored.source,
                    }
                })),
            )
        }
        Err(e) => map_service_error_to_response(e),
    }
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SaveSourceRequest {
    /// The whole new source.
    pub source: String,
    /// The version and checksum the caller read. Required once the
    /// workflow has a version.
    #[serde(default)]
    pub base: Option<SourceBase>,
    /// Optional canvas layout sidecar.
    #[serde(default)]
    pub layout_sidecar: Option<Value>,
    /// Validate (and check `base`) without writing.
    #[serde(default)]
    pub check_only: bool,
    /// Optional memory allocation in MiB (`1..=65_536`).
    #[serde(default)]
    pub memory_mb: Option<u32>,
}

/// Save a workflow's source: a new version when the latest is the current
/// one, else the latest in place. The source must validate; `base` must
/// match the version written (else `409 source_conflict` with the current
/// source).
#[utoipa::path(
    put,
    path = "/api/runtime/workflows/{id}/source",
    request_body = SaveSourceRequest,
    params(("id" = String, Path, description = "Workflow identifier")),
    responses(
        (status = 200, description = "Saved, or checked with checkOnly", body = Value),
        (status = 400, description = "The source does not validate", body = Value),
        (status = 404, description = "Workflow not found", body = Value),
        (status = 409, description = "base does not match the stored source", body = Value)
    ),
    tag = "workflow-controller"
)]
#[allow(clippy::too_many_arguments)]
pub async fn save_workflow_source_handler(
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
    Json(request): Json<SaveSourceRequest>,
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

    let service = WorkflowService::new(repository, engine.clone(), agent_catalog);

    let result = match service
        .save_lisp_source_with_memory(
            &tenant_id,
            &workflow_id,
            &request.source,
            request.base,
            request.layout_sidecar,
            request.check_only,
            request.memory_mb,
        )
        .await
    {
        Ok(result) => result,
        Err(e) => return map_service_error_to_response(e),
    };

    if result.saved {
        events.emit(
            ProductEvent::from_auth(EventType::WorkflowUpdated, &ctx)
                .resource(&workflow_id, "workflow")
                .source(source),
        );
        if result.created_version {
            events.emit(
                ProductEvent::from_auth(EventType::WorkflowVersionRegistered, &ctx)
                    .resource(&workflow_id, "workflow")
                    .properties(json!({ "version": result.version }))
                    .source(source),
            );
        }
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
    }

    (
        StatusCode::OK,
        Json(json!({ "success": true, "data": result })),
    )
}

#[derive(Debug, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
pub struct SearchSourceQuery {
    /// Text to find (literal unless `regex`).
    pub pattern: String,
    /// Treat `pattern` as a regular expression.
    #[serde(default)]
    pub regex: bool,
    /// Comma-separated workflow ids to search (default: all).
    pub workflow_ids: Option<String>,
    /// Only workflows in this Space (and descendants if `deep` is true).
    pub space_id: Option<String>,
    /// Only workflows matching this secondary-dimension cut Space.
    pub cut: Option<String>,
    /// Include descendant Spaces when `spaceId` is set (defaults to true when `spaceId` is omitted).
    pub deep: Option<bool>,
    /// `latest` (default) or `current`.
    pub version: Option<String>,
    /// Lines of context before and after each match (default 0, at most 10).
    pub context: Option<usize>,
    /// Most matching lines to return (default 100, at most 500).
    pub limit: Option<usize>,
}

/// Search the text of the tenant's workflow sources.
#[utoipa::path(
    get,
    path = "/api/runtime/workflows/source/search",
    params(SearchSourceQuery),
    responses(
        (status = 200, description = "Matching lines", body = Value),
        (status = 400, description = "Bad pattern", body = Value)
    ),
    tag = "workflow-controller"
)]
pub async fn search_workflow_source_handler(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
    Query(query): Query<SearchSourceQuery>,
) -> (StatusCode, Json<Value>) {
    let bad = |message: String| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "success": false,
                "error": "validation_error",
                "code": "validation_error",
                "message": message,
            })),
        )
    };
    if query.pattern.is_empty() {
        return bad("pattern must not be empty".to_string());
    }
    if query.pattern.len() > MAX_PATTERN_LEN {
        return bad(format!("pattern is longer than {MAX_PATTERN_LEN} bytes"));
    }
    let line_regex = if query.regex {
        match regex::RegexBuilder::new(&query.pattern)
            .size_limit(1 << 20)
            .build()
        {
            Ok(re) => Some(re),
            Err(e) => return bad(format!("invalid regex: {e}")),
        }
    } else {
        None
    };
    let current = match query.version.as_deref() {
        None | Some("latest") => false,
        Some("current") => true,
        Some(other) => {
            return bad(format!(
                "version must be 'latest' or 'current', not '{other}'"
            ));
        }
    };
    let explicit_ids: Option<Vec<String>> = query.workflow_ids.as_deref().map(|ids| {
        ids.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect()
    });
    let space_service = crate::api::services::spaces::SpaceService::new(
        crate::api::repositories::spaces::SpaceRepository::new(pool.clone()),
    );
    let space_ids = match space_service
        .matching_workflow_ids(
            &tenant_id,
            query.space_id.as_deref(),
            query.cut.as_deref(),
            query.deep,
        )
        .await
    {
        Ok(ids) => ids,
        Err(err) => return err.into_http_response(),
    };
    let workflow_ids: Option<Vec<String>> = match (explicit_ids, space_ids) {
        (Some(explicit), Some(scoped)) => {
            let scoped_set: std::collections::HashSet<&str> =
                scoped.iter().map(String::as_str).collect();
            Some(
                explicit
                    .into_iter()
                    .filter(|id| scoped_set.contains(id.as_str()))
                    .collect(),
            )
        }
        (Some(explicit), None) => Some(explicit),
        (None, Some(scoped)) => Some(scoped),
        (None, None) => None,
    };
    let context = query.context.unwrap_or(0).min(10);
    let limit = query.limit.unwrap_or(100).clamp(1, MAX_SEARCH_MATCHES);

    let repository = WorkflowRepository::new(pool);
    let rows = match repository
        .search_lisp_sources(
            &tenant_id,
            &query.pattern,
            query.regex,
            workflow_ids.as_deref(),
            current,
            200,
        )
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            return map_service_error_to_response(ServiceError::DatabaseError(format!(
                "Source search failed: {e}"
            )));
        }
    };

    let mut matches = Vec::new();
    let mut truncated = false;
    'outer: for (workflow_id, name, version, source) in rows {
        let lines: Vec<&str> = source.split('\n').collect();
        for (idx, line) in lines.iter().enumerate() {
            let hit = match &line_regex {
                Some(re) => re.is_match(line),
                None => line.contains(query.pattern.as_str()),
            };
            if !hit {
                continue;
            }
            if matches.len() >= limit {
                truncated = true;
                break 'outer;
            }
            let before: Vec<&str> = lines[idx.saturating_sub(context)..idx].to_vec();
            let after: Vec<&str> =
                lines[(idx + 1).min(lines.len())..(idx + 1 + context).min(lines.len())].to_vec();
            matches.push(json!({
                "workflowId": workflow_id,
                "name": name,
                "version": version,
                "line": idx + 1,
                "text": line,
                "before": before,
                "after": after,
            }));
        }
    }

    (
        StatusCode::OK,
        Json(json!({ "success": true, "data": { "matches": matches, "truncated": truncated } })),
    )
}

/// A version's layout sidecar, when it has one.
async fn repository_sidecar(
    pool: &PgPool,
    tenant_id: &str,
    workflow_id: &str,
    version: i32,
) -> Option<Value> {
    sqlx::query_scalar::<_, Option<Value>>(
        "SELECT layout_sidecar FROM workflow_definitions \
         WHERE tenant_id = $1 AND workflow_id = $2 AND version = $3 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(workflow_id)
    .bind(version)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_source_request_deserializes_optional_memory_mb() {
        let with_mem: SaveSourceRequest = serde_json::from_value(json!({
            "source": "(ns demo)\n(defn run [_] nil)",
            "memoryMb": 512,
        }))
        .unwrap();
        assert_eq!(with_mem.memory_mb, Some(512));

        let without_mem: SaveSourceRequest = serde_json::from_value(json!({
            "source": "(ns demo)\n(defn run [_] nil)",
        }))
        .unwrap();
        assert_eq!(without_mem.memory_mb, None);
    }
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! HTTP handler for ephemeral WASM Lisp REPL evaluation (`POST /api/runtime/repl/eval`).
//!
//! Strictly delegates to [`Engine::eval_lisp_repl`]; the API role holds no
//! runner, compiler, artifact store, or credentials.

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde_json::json;

use crate::api::dto::repl::{ReplEvalError, ReplEvalRequest, ReplEvalResponse};
use crate::engine::Engine;
use crate::middleware::tenant_auth::OrgId;

/// Evaluate a Runtara Lisp REPL expression, `(def ...)`, `(defn- ...)`, or
/// inline workflow inside the tenant's isolated WASM sandbox with no durable
/// run or approval persisted.
#[utoipa::path(
    post,
    path = "/api/runtime/repl/eval",
    request_body = ReplEvalRequest,
    responses(
        (status = 200, description = "REPL expression evaluated", body = ReplEvalResponse),
        (status = 400, description = "Invalid REPL input or validation error"),
        (status = 403, description = "Agent entitlement denied or child workflow unapproved"),
        (status = 429, description = "REPL rate limit exceeded"),
        (status = 500, description = "Execution error"),
        (status = 503, description = "REPL runner unavailable"),
    ),
    tag = "workflows-controller"
)]
pub async fn eval_repl_handler(
    OrgId(tenant_id): OrgId,
    State(engine): State<std::sync::Arc<dyn Engine>>,
    Json(request): Json<ReplEvalRequest>,
) -> Result<Json<ReplEvalResponse>, Response> {
    match engine.eval_lisp_repl(&tenant_id, request).await {
        Ok(resp) => Ok(Json(resp)),
        Err(err) => {
            let (status, code) = match &err {
                ReplEvalError::InvalidInput(_) => (StatusCode::BAD_REQUEST, "invalid_input"),
                ReplEvalError::EntitlementDenied(_) | ReplEvalError::NotApproved(_) => {
                    (StatusCode::FORBIDDEN, "forbidden")
                }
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
            Err((
                status,
                Json(json!({
                    "success": false,
                    "error": code,
                    "code": code,
                    "message": err.to_string(),
                })),
            )
                .into_response())
        }
    }
}

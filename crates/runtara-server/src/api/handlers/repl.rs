// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! HTTP handlers for ephemeral WASM Lisp REPL evaluation (`POST /api/runtime/repl/eval`)
//! and for one pure expression (`POST /api/runtime/expressions/evaluate`).
//!
//! Strictly delegates to [`Engine::eval_lisp_repl`] and
//! [`Engine::evaluate_expression`]; the API role holds no runner, compiler,
//! artifact store, or credentials.

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde_json::json;

use crate::api::dto::repl::{
    EvaluateExpressionRequest, EvaluateExpressionResponse, ReplEvalError, ReplEvalRequest,
    ReplEvalResponse,
};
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
    engine
        .eval_lisp_repl(&tenant_id, request)
        .await
        .map(Json)
        .map_err(refused)
}

/// Evaluate one pure Runtara Lisp expression on the engine: compiled with no
/// effects and run in a sandbox with limits on its fuel and memory. With
/// `form`, the expression is a schema field's `:visible-when` or
/// `:required-when` and reads the form's values. An expression that does not
/// parse, fails or runs past its limits answers 200 with `success: false`.
#[utoipa::path(
    post,
    path = "/api/runtime/expressions/evaluate",
    request_body = EvaluateExpressionRequest,
    responses(
        (status = 200, description = "Evaluated, or why it gave no value", body = EvaluateExpressionResponse),
        (status = 400, description = "The request is too large"),
        (status = 503, description = "The engine cannot evaluate expressions"),
    ),
    tag = "workflows-controller"
)]
pub async fn evaluate_expression_handler(
    OrgId(tenant_id): OrgId,
    State(engine): State<std::sync::Arc<dyn Engine>>,
    Json(request): Json<EvaluateExpressionRequest>,
) -> Result<Json<EvaluateExpressionResponse>, Response> {
    engine
        .evaluate_expression(&tenant_id, request)
        .await
        .map(Json)
        .map_err(refused)
}

fn refused(err: ReplEvalError) -> Response {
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
    (
        status,
        Json(json!({
            "success": false,
            "error": code,
            "code": code,
            "message": err.to_string(),
        })),
    )
        .into_response()
}

//! `POST /api/runtime/connections/{id}/test` and
//! `POST /api/runtime/connections/test`: whether a connection's credentials
//! work (`api::services::connection_test`). Served by the engine, beside the
//! other connection routes, since the test uses the connection's sealed
//! credentials.

use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Extension, Path};
use axum::http::StatusCode;
use axum::response::Json;
use runtara_connections::tenant::TenantId;
use serde_json::{Value, json};

use crate::api::services::connection_test::{ConnectionTestResult, ConnectionTester, TestRefusal};

fn refusal(refusal: TestRefusal) -> (StatusCode, Json<Value>) {
    let (status, code, message) = match refusal {
        TestRefusal::NotFound => (
            StatusCode::NOT_FOUND,
            "not_found",
            "No such connection.".to_owned(),
        ),
        TestRefusal::NotTestable(reason) => (
            StatusCode::BAD_REQUEST,
            "not_testable",
            format!("This connection cannot be tested: {reason}."),
        ),
        TestRefusal::TooSoon => (
            StatusCode::TOO_MANY_REQUESTS,
            "too_soon",
            "This connection was just tested. Try again in a few seconds.".to_owned(),
        ),
        TestRefusal::Invalid(message) => (StatusCode::UNPROCESSABLE_ENTITY, "invalid", message),
        TestRefusal::Internal(message) => {
            tracing::error!(error = %message, "a connection test failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "The test could not be run.".to_owned(),
            )
        }
    };
    (
        status,
        Json(
            json!({"success": false, "error": code, "code": code, "message": message, "data": Value::Null}),
        ),
    )
}

fn tested(result: ConnectionTestResult) -> (StatusCode, Json<Value>) {
    (
        StatusCode::OK,
        Json(json!({"success": true, "data": result})),
    )
}

/// Test a saved connection: one cheap request through it, as a run makes
/// one. Its status follows the answer: `ACTIVE` when the credentials were
/// accepted, `INVALID_CREDENTIALS` when they were refused, unchanged when the
/// provider could not be reached or answered otherwise.
#[utoipa::path(
    post,
    path = "/api/runtime/connections/{id}/test",
    params(("id" = String, Path, description = "Connection ID")),
    responses(
        (status = 200, description = "What the test found", body = crate::api::dto::common::ApiResponse<ConnectionTestResult>),
        (status = 400, description = "The connection's type cannot be tested (`not_testable`)"),
        (status = 404, description = "No such connection"),
        (status = 429, description = "The connection was tested less than 5 seconds ago"),
    ),
    tag = "connections"
)]
pub async fn test_connection_handler(
    TenantId(tenant_id): TenantId,
    Extension(tester): Extension<Arc<ConnectionTester>>,
    Path(id): Path<String>,
) -> (StatusCode, Json<Value>) {
    match tester.test_saved(&tenant_id, &id).await {
        Ok(result) => tested(result),
        Err(error) => refusal(error),
    }
}

/// Test a connection before it is saved: the body is the request
/// `POST /connections` would save, its secrets sealed under an offer
/// (`POST /connections/offer`). Nothing is stored. Only a type whose request
/// carries the connection's own credential can be tested before it is saved.
#[utoipa::path(
    post,
    path = "/api/runtime/connections/test",
    request_body = runtara_connections::types::CreateConnectionRequest,
    responses(
        (status = 200, description = "What the test found", body = crate::api::dto::common::ApiResponse<ConnectionTestResult>),
        (status = 400, description = "The connection cannot be tested before it is saved (`not_testable`)"),
        (status = 422, description = "The request is not one that could be saved"),
        (status = 429, description = "The connection was tested less than 5 seconds ago"),
    ),
    tag = "connections"
)]
pub async fn test_unsaved_connection_handler(
    TenantId(tenant_id): TenantId,
    Extension(tester): Extension<Arc<ConnectionTester>>,
    payload: Result<Json<runtara_connections::types::CreateConnectionRequest>, JsonRejection>,
) -> (StatusCode, Json<Value>) {
    let Json(request) = match payload {
        Ok(payload) => payload,
        Err(rejection) => {
            return refusal(TestRefusal::Invalid(rejection.body_text()));
        }
    };
    match tester.test_unsaved(&tenant_id, request).await {
        Ok(result) => tested(result),
        Err(error) => refusal(error),
    }
}

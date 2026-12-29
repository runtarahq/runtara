//! Synchronous Workflow Execution HTTP Handler
//!
//! Provides an authenticated, `workflow:execute`-gated synchronous execution
//! endpoint that runs a workflow through the durable execution engine and
//! returns its result in the HTTP response.

use crate::engine::Engine;
use axum::{
    body::Bytes,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header::CONTENT_TYPE},
    response::{IntoResponse, Json, Response},
};
use serde_json::{Value, json};
use std::sync::Arc;
use tracing::instrument;

use crate::api::handlers::common::execution_error_response;
use crate::workers::execution_engine::{SyncExecution, SyncRequest};

// ============================================================================
// HTTP Handlers
// ============================================================================

/// OpenAPI documentation stub for `GET /api/runtime/events/http-sync/{workflow_id}`.
#[utoipa::path(
    get,
    path = "/api/runtime/events/http-sync/{workflow_id}",
    params(
        ("workflow_id" = String, Path, description = "Workflow identifier"),
        crate::api::dto::workflows::RunLabelQuery,
    ),
    responses(
        (status = 200, description = "Execution completed (may be success or failure)", body = Value),
        (status = 400, description = "Invalid run label or workflow input validation error", body = Value),
        (status = 401, description = "Authentication required", body = Value),
        (status = 403, description = "Insufficient permissions (requires workflow:execute)", body = Value),
        (status = 404, description = "Workflow not found or not compiled", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
#[allow(dead_code)]
pub async fn run_workflow_sync_for_caller_get() {}

/// OpenAPI documentation stub for `PUT /api/runtime/events/http-sync/{workflow_id}`.
#[utoipa::path(
    put,
    path = "/api/runtime/events/http-sync/{workflow_id}",
    params(
        ("workflow_id" = String, Path, description = "Workflow identifier"),
        crate::api::dto::workflows::RunLabelQuery,
    ),
    request_body(content = String, description = "Optional raw HTTP request body (accepts any content type or no body)", content_type = "application/octet-stream"),
    responses(
        (status = 200, description = "Execution completed (may be success or failure)", body = Value),
        (status = 400, description = "Invalid run label or workflow input validation error", body = Value),
        (status = 401, description = "Authentication required", body = Value),
        (status = 403, description = "Insufficient permissions (requires workflow:execute)", body = Value),
        (status = 404, description = "Workflow not found or not compiled", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
#[allow(dead_code)]
pub async fn run_workflow_sync_for_caller_put() {}

/// OpenAPI documentation stub for `PATCH /api/runtime/events/http-sync/{workflow_id}`.
#[utoipa::path(
    patch,
    path = "/api/runtime/events/http-sync/{workflow_id}",
    params(
        ("workflow_id" = String, Path, description = "Workflow identifier"),
        crate::api::dto::workflows::RunLabelQuery,
    ),
    request_body(content = String, description = "Optional raw HTTP request body (accepts any content type or no body)", content_type = "application/octet-stream"),
    responses(
        (status = 200, description = "Execution completed (may be success or failure)", body = Value),
        (status = 400, description = "Invalid run label or workflow input validation error", body = Value),
        (status = 401, description = "Authentication required", body = Value),
        (status = 403, description = "Insufficient permissions (requires workflow:execute)", body = Value),
        (status = 404, description = "Workflow not found or not compiled", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
#[allow(dead_code)]
pub async fn run_workflow_sync_for_caller_patch() {}

/// OpenAPI documentation stub for `DELETE /api/runtime/events/http-sync/{workflow_id}`.
#[utoipa::path(
    delete,
    path = "/api/runtime/events/http-sync/{workflow_id}",
    params(
        ("workflow_id" = String, Path, description = "Workflow identifier"),
        crate::api::dto::workflows::RunLabelQuery,
    ),
    responses(
        (status = 200, description = "Execution completed (may be success or failure)", body = Value),
        (status = 400, description = "Invalid run label or workflow input validation error", body = Value),
        (status = 401, description = "Authentication required", body = Value),
        (status = 403, description = "Insufficient permissions (requires workflow:execute)", body = Value),
        (status = 404, description = "Workflow not found or not compiled", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
#[allow(dead_code)]
pub async fn run_workflow_sync_for_caller_delete() {}

/// Execute a workflow synchronously and return its result in the HTTP response.
///
/// Requires authentication and `workflow:execute` authorization (enforced by
/// the tenant router and independently on the engine wire). Accepts GET, POST,
/// PUT, DELETE, and PATCH; non-sensitive request metadata (method, URI,
/// headers, body) is forwarded to the workflow as inputs. Always executes the
/// current version of the workflow in the authenticated caller's tenant.
#[utoipa::path(
    post,
    path = "/api/runtime/events/http-sync/{workflow_id}",
    params(
        ("workflow_id" = String, Path, description = "Workflow identifier"),
        crate::api::dto::workflows::RunLabelQuery,
    ),
    request_body(content = String, description = "Optional raw HTTP request body (accepts any content type or no body)", content_type = "application/octet-stream"),
    responses(
        (status = 200, description = "Execution completed (may be success or failure)", body = Value),
        (status = 400, description = "Invalid run label or workflow input validation error", body = Value),
        (status = 401, description = "Authentication required", body = Value),
        (status = 403, description = "Insufficient permissions (requires workflow:execute)", body = Value),
        (status = 404, description = "Workflow not found or not compiled", body = Value),
        (status = 500, description = "Internal server error", body = Value)
    ),
    tag = "workflow-controller"
)]
// Request carries the caller's headers, URI, and body: never a span field.
#[instrument(skip(engine, request), fields(tenant_id = %tenant_id, workflow_id = %workflow_id))]
pub async fn run_workflow_sync_for_caller(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    Path(workflow_id): Path<String>,
    Query(metadata): Query<crate::api::dto::workflows::RunLabelQuery>,
    State(engine): State<Arc<dyn Engine>>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let body =
        match axum::body::to_bytes(body, crate::server::TENANT_REQUEST_BODY_LIMIT_BYTES).await {
            Ok(bytes) => bytes,
            Err(error) => {
                let status = if error.into_inner().is::<http_body_util::LengthLimitError>() {
                    StatusCode::PAYLOAD_TOO_LARGE
                } else {
                    StatusCode::BAD_REQUEST
                };
                return (
                    status,
                    Json(json!({
                        "success": false,
                        "error": "invalid_body",
                        "code": "invalid_body",
                        "message": "Failed to read request body within size limit",
                    })),
                )
                    .into_response();
            }
        };
    let inputs = build_inputs_from_http_request(&parts.method, &parts.uri, &parts.headers, &body);

    match engine
        .run_sync(SyncRequest {
            run_label: metadata.run_label,
            tenant_id: &tenant_id,
            workflow_id: &workflow_id,
            version: None,
            inputs,
            permissions: None,
        })
        .await
    {
        Ok(result) => answer(result),
        Err(e) => {
            tracing::debug!("Sync execution failed: {e}");
            execution_error_response(&e).into_response()
        }
    }
}

/// What a synchronous run is answered with: the workflow's own answer, when
/// it succeeded and its output says one (`httpResponse`); otherwise the
/// run's result, `success` saying how it went (200 either way).
pub fn answer(result: SyncExecution) -> Response {
    if result.success
        && let Some(own) = result.outputs.get("httpResponse")
    {
        return own_answer(own);
    }
    let metrics = json!({
        "executionDurationSeconds": result.metrics.execution_duration_seconds,
        "maxMemoryMb": result.metrics.max_memory_mb,
        "totalDurationSeconds": result.metrics.total_duration_seconds,
    });
    let mut body = json!({
        "success": result.success,
        "outputs": result.outputs,
        "metrics": metrics,
    });
    if let Some(ref err) = result.error {
        body["error"] = json!(err);
    }
    if let Some(ref stderr) = result.stderr {
        body["stderr"] = json!(stderr);
    }
    (StatusCode::OK, Json(body)).into_response()
}

/// Headers a workflow's answer may not set: what HTTP sets for the
/// connection and the body, cookies (the API's origin is not a workflow's to
/// set them on), and what the server's own CORS and transport settings say.
fn not_the_workflows(name: &str) -> bool {
    const SET_BY_THE_SERVER: &[&str] = &[
        "connection",
        "content-length",
        "keep-alive",
        "set-cookie",
        "strict-transport-security",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ];
    SET_BY_THE_SERVER.contains(&name)
        || name.starts_with("access-control-")
        || name.starts_with("proxy-")
}

/// A workflow's own answer: `status` (100 to 599, 200 if not given),
/// `headers` (each a string), and `body` (a string as it is, any other JSON
/// value as JSON, nothing for null). An answer that is not one is a 500.
fn own_answer(own: &Value) -> Response {
    let refused = |why: &str| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "success": false,
                "error": "invalid_http_response",
                "code": "invalid_http_response",
                "message": format!("The workflow's httpResponse {why}")
            })),
        )
            .into_response()
    };
    let Some(own) = own.as_object() else {
        return refused("is not an object");
    };
    let status = match own.get("status") {
        None | Some(Value::Null) => StatusCode::OK,
        Some(status) => match status
            .as_u64()
            .and_then(|status| u16::try_from(status).ok())
            .filter(|status| (100..=599).contains(status))
            .and_then(|status| StatusCode::from_u16(status).ok())
        {
            Some(status) => status,
            None => return refused("has a status that is not one"),
        },
    };
    let (body, default_type) = match own.get("body") {
        None | Some(Value::Null) => (Vec::new(), None),
        Some(Value::String(text)) => (text.clone().into_bytes(), Some("text/plain; charset=utf-8")),
        Some(other) => (other.to_string().into_bytes(), Some("application/json")),
    };
    let mut response = Response::new(axum::body::Body::from(body));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    if let Some(given) = own.get("headers").and_then(Value::as_object) {
        for (name, value) in given {
            let Ok(name) = HeaderName::from_bytes(name.to_ascii_lowercase().as_bytes()) else {
                continue;
            };
            let Some(Ok(value)) = value.as_str().map(HeaderValue::from_str) else {
                continue;
            };
            if !not_the_workflows(name.as_str()) {
                headers.append(name, value);
            }
        }
    }
    if let Some(default_type) = default_type
        && !headers.contains_key(CONTENT_TYPE)
    {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static(default_type));
    }
    response
}

// ============================================================================
// Helper Functions
// ============================================================================

/// Headers that must never be forwarded into workflow inputs (and persisted in
/// execution history): caller credentials and internal Runtara wire headers.
fn is_scrubbed_request_header(name: &HeaderName, value: &HeaderValue) -> bool {
    if value.is_sensitive() || name.as_str().starts_with("x-runtara-") {
        return true;
    }
    crate::middleware::sensitive_headers::sensitive_header_names()
        .iter()
        .any(|sensitive| sensitive == name)
}

/// Build workflow inputs from HTTP request data
///
/// Converts the raw HTTP request into a JSON object that can be passed
/// to the workflow execution engine, scrubbing credential-bearing and internal
/// headers first.
fn build_inputs_from_http_request(
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    body: &Bytes,
) -> Value {
    // Convert non-sensitive headers to a map
    let mut headers_map = serde_json::Map::new();
    for (key, value) in headers.iter() {
        if is_scrubbed_request_header(key, value) {
            continue;
        }
        if let Ok(value_str) = value.to_str() {
            headers_map.insert(key.as_str().to_string(), json!(value_str));
        }
    }

    // Try to parse body as JSON, fall back to string or base64
    let body_value = if body.is_empty() {
        Value::Null
    } else if let Ok(json_body) = serde_json::from_slice::<Value>(body) {
        json_body
    } else if let Ok(text_body) = std::str::from_utf8(body) {
        json!(text_body)
    } else {
        // Binary data - encode as base64
        json!(base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            body
        ))
    };

    // Build the inputs object in canonical Runtara format
    json!({
        "data": {
            "method": method.as_str(),
            "uri": uri.to_string(),
            "path": uri.path(),
            "query": uri.query().unwrap_or(""),
            "headers": headers_map,
            "body": body_value,
        },
        "variables": {}
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workers::execution_engine::SyncExecutionMetrics;

    fn ran(success: bool, outputs: Value) -> SyncExecution {
        SyncExecution {
            success,
            outputs,
            error: None,
            stderr: None,
            metrics: SyncExecutionMetrics {
                execution_duration_seconds: 0.1,
                max_memory_mb: 1.0,
                total_duration_seconds: 0.2,
            },
        }
    }

    async fn read(response: Response) -> (StatusCode, HeaderMap, Vec<u8>) {
        let (parts, body) = response.into_parts();
        let body = axum::body::to_bytes(body, 1 << 20).await.unwrap();
        (parts.status, parts.headers, body.to_vec())
    }

    #[tokio::test]
    async fn a_workflow_answers_a_handshake_itself() {
        let (status, headers, body) = read(answer(ran(
            true,
            json!({"httpResponse": {"status": 200, "body": {"challenge": "abc"}}}),
        )))
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[CONTENT_TYPE], "application/json");
        assert_eq!(body, br#"{"challenge":"abc"}"#);

        let (status, headers, body) = read(answer(ran(
            true,
            json!({"httpResponse": {"status": 202, "headers": {"Content-Type": "text/xml", "X-Kept": "1"}, "body": "<ok/>"}}),
        )))
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(headers[CONTENT_TYPE], "text/xml");
        assert_eq!(headers["x-kept"], "1");
        assert_eq!(body, b"<ok/>");

        let (status, headers, body) =
            read(answer(ran(true, json!({"httpResponse": {"status": 204}})))).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(!headers.contains_key(CONTENT_TYPE));
        assert!(body.is_empty());
    }

    #[tokio::test]
    async fn a_workflow_without_its_own_answer_is_answered_as_before() {
        let (status, _, body) = read(answer(ran(true, json!({"x": 1})))).await;
        assert_eq!(status, StatusCode::OK);
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["success"], true);
        assert_eq!(body["outputs"], json!({"x": 1}));
        // A run that failed is answered with its result, whatever it said.
        let (status, _, body) =
            read(answer(ran(false, json!({"httpResponse": {"status": 200}})))).await;
        assert_eq!(status, StatusCode::OK);
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["success"], false);
    }

    #[tokio::test]
    async fn an_answer_sets_nothing_that_is_not_the_workflows() {
        for status in [json!(99), json!(600), json!("200"), json!(-1)] {
            let (got, _, _) = read(answer(ran(
                true,
                json!({"httpResponse": {"status": status}}),
            )))
            .await;
            assert_eq!(got, StatusCode::INTERNAL_SERVER_ERROR, "{status}");
        }
        let (got, _, _) = read(answer(ran(true, json!({"httpResponse": "ok"})))).await;
        assert_eq!(got, StatusCode::INTERNAL_SERVER_ERROR);

        let (_, headers, _) = read(answer(ran(
            true,
            json!({"httpResponse": {"headers": {
                "Set-Cookie": "s=1", "Content-Length": "99", "Transfer-Encoding": "chunked",
                "Access-Control-Allow-Origin": "*", "Connection": "close",
                "bad name": "x", "X-Number": 1, "X-Ok": "yes"
            }, "body": "hi"}}),
        )))
        .await;
        let names: Vec<_> = headers.keys().map(|name| name.as_str()).collect();
        assert_eq!(names, ["x-ok", "content-type"]);
    }

    #[test]
    fn build_inputs_scrubs_credential_and_internal_headers() {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            HeaderValue::from_static("Bearer rt_secret_token"),
        );
        headers.insert(
            axum::http::header::PROXY_AUTHORIZATION,
            HeaderValue::from_static("Basic c2VjcmV0"),
        );
        headers.insert(
            axum::http::header::COOKIE,
            HeaderValue::from_static("session=abc"),
        );
        headers.insert(
            HeaderName::from_static("x-api-key"),
            HeaderValue::from_static("rt_key"),
        );
        headers.insert(
            HeaderName::from_static("x-goog-api-key"),
            HeaderValue::from_static("g-key"),
        );
        headers.insert(
            HeaderName::from_static("x-runtara-presented"),
            HeaderValue::from_static("e30="),
        );
        let mut custom_sensitive = HeaderValue::from_static("top-secret");
        custom_sensitive.set_sensitive(true);
        headers.insert(HeaderName::from_static("x-custom-secret"), custom_sensitive);
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            HeaderName::from_static("x-request-id"),
            HeaderValue::from_static("req-123"),
        );

        let inputs = build_inputs_from_http_request(
            &Method::POST,
            &"/api/runtime/events/http-sync/wf-1?runLabel=lbl"
                .parse()
                .unwrap(),
            &headers,
            &Bytes::from_static(br#"{"hello":"world"}"#),
        );
        let forwarded = inputs["data"]["headers"].as_object().unwrap();
        assert_eq!(forwarded.len(), 2, "unexpected headers: {forwarded:?}");
        assert_eq!(forwarded["content-type"], "application/json");
        assert_eq!(forwarded["x-request-id"], "req-123");
    }
}

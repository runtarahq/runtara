//! In-process API client for MCP tools.
//!
//! Replaces HTTP self-calls with Router::oneshot() calls.
//! Pre-injects AuthContext into request extensions so the auth middleware
//! recognizes these as trusted internal calls and skips JWT validation.

use axum::body::Body;
use axum::http::{Method, Request};
use http_body_util::BodyExt;
use tower::ServiceExt;

use crate::auth::{AuthContext, AuthMethod};
use crate::mcp::server::SmoMcpServer;
use crate::product_events::EventSource;

tokio::task_local! {
    /// The authenticated MCP caller's identity for the current tool invocation.
    ///
    /// Set once per tool call by [`SmoMcpServer::call_tool`] from the outer HTTP
    /// request's [`AuthContext`] (the one the auth middleware resolved, including the
    /// caller's per-tenant Valkey role). [`build_request`] reads it so in-process API
    /// calls carry the caller's REAL role and `user_id` — without it, the auth
    /// middleware would re-run against a role-less synthetic context and every
    /// authorization gate (role checks + resource ownership) would be bypassed.
    static CALLER_AUTH: AuthContext;
}

/// The tenant of the caller bound to the current tool invocation, if any.
pub(crate) fn caller_tenant() -> Option<String> {
    CALLER_AUTH.try_with(|caller| caller.org_id.clone()).ok()
}

/// Run `fut` with the MCP caller's [`AuthContext`] bound as the ambient identity for
/// any in-process API call it makes. Tool handlers `await` their `api_*` calls inline
/// on this same task, so the task-local is visible at [`build_request`] time.
/// A tool's answer: an error result (`isError`) when the answer says it did
/// not succeed (`"success": false`), so a client that only reads the result's
/// status (a workflow's MCP step) does not take a refused deploy for a done
/// one. The answer's text is kept either way.
pub fn answer_result(
    value: serde_json::Value,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let text =
        rmcp::model::ContentBlock::text(serde_json::to_string_pretty(&value).unwrap_or_default());
    Ok(
        if value.get("success") == Some(&serde_json::Value::Bool(false)) {
            rmcp::model::CallToolResult::error(vec![text])
        } else {
            rmcp::model::CallToolResult::success(vec![text])
        },
    )
}

pub async fn with_caller_auth<F, T>(auth: AuthContext, fut: F) -> T
where
    F: std::future::Future<Output = T>,
{
    CALLER_AUTH.scope(auth, fut).await
}

fn err(msg: impl Into<String>) -> rmcp::ErrorData {
    rmcp::ErrorData::internal_error(msg.into(), None)
}

/// Translate a non-success in-process response into `rmcp::ErrorData`.
///
/// When a 4xx (client-error) response body carries either a stable
/// application-level `code` string or a `validationErrors` array — the two
/// structured-error shapes this API emits (refusals and workflow
/// validation failures, respectively) — surface the body verbatim in `data`
/// so MCP clients see the same E0xx codes, `step_id`/`field_name` context,
/// and stable codes a human caller would. `400` maps to `INVALID_PARAMS`
/// (the request/parameters were malformed); other structured 4xx (401, 403,
/// 404, 409, ...) map to `INVALID_REQUEST`. Anything else — 5xx, or 4xx
/// bodies with neither shape — falls back to the flat
/// "API error (status): message" shape this layer has always emitted.
pub(crate) fn translate_api_error_response(
    status: axum::http::StatusCode,
    body: serde_json::Value,
) -> rmcp::ErrorData {
    let has_stable_code = body.get("code").and_then(|v| v.as_str()).is_some();
    let has_validation_errors = body
        .get("validationErrors")
        .map(|v| v.is_array())
        .unwrap_or(false);

    if status.is_client_error() && (has_stable_code || has_validation_errors) {
        let error_code = if status == axum::http::StatusCode::BAD_REQUEST {
            rmcp::model::ErrorCode::INVALID_PARAMS
        } else {
            rmcp::model::ErrorCode::INVALID_REQUEST
        };
        let message = body
            .get("message")
            .or(body.get("error"))
            .and_then(|v| v.as_str())
            .unwrap_or("Refused")
            .to_string();
        return rmcp::ErrorData::new(error_code, message, Some(body));
    }

    let msg = body
        .get("message")
        .or(body.get("error"))
        .and_then(|v| v.as_str())
        .unwrap_or("Unknown error");
    err(format!("API error ({}): {}", status, msg))
}

/// JSON Schema for arbitrary object-shaped MCP arguments that are stored as
/// `serde_json::Value` at runtime so stringified client payloads can be recovered.
///
/// `additionalProperties` is the empty object schema `{}` (not the bare boolean
/// `true`): both mean "accept any additional property", but strict model-provider
/// schema converters reject a bare-boolean subschema ("Unrecognized schema: true")
/// while accepting the object form.
pub fn json_object_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": "object",
        "additionalProperties": {}
    })
}

/// JSON Schema for arbitrary array-shaped MCP arguments that are stored as
/// `serde_json::Value` at runtime so stringified client payloads can be recovered.
pub fn json_array_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": "array",
        "items": {}
    })
}

/// Nullable object schema for `Option<serde_json::Value>` object params. Emits
/// `type: [object, null]` so the field is advertised as an object when present
/// (preventing client stringification) while remaining optional.
pub fn optional_json_object_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": ["object", "null"],
        "additionalProperties": {}
    })
}

/// Nullable array schema for `Option<serde_json::Value>` array params. Emits
/// `type: [array, null]` so the field is advertised as an array when present.
pub fn optional_json_array_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": ["array", "null"],
        "items": {}
    })
}

/// Nullable 2-D array schema for `Option<Vec<Vec<serde_json::Value>>>` params
/// (e.g. columnar bulk `rows`, where each row is itself an array of values).
/// Emits `type: [array, null]` with `items` an array-of-anything, so no
/// bare-boolean subschema reaches strict model-provider schema converters.
pub fn optional_json_2d_array_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": ["array", "null"],
        "items": {
            "type": "array",
            "items": {}
        }
    })
}

/// JSON Schema for canonical workflow execution inputs.
pub fn workflow_inputs_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": "object",
        "properties": {
            "data": {
                "description": "Workflow input payload. May be any JSON value."
            },
            "variables": {
                "type": "object",
                "additionalProperties": {},
                "description": "Workflow variables keyed by variable name."
            }
        },
        "required": ["data"],
        "additionalProperties": {}
    })
}

/// JSON Schema for raw sync execution request bodies.
pub fn any_json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "oneOf": [
            {"type": "object", "additionalProperties": {}},
            {"type": "array"},
            {"type": "string"},
            {"type": "number"},
            {"type": "boolean"},
            {"type": "null"}
        ]
    })
}

/// Some MCP clients/LLMs serialize large object arguments as JSON-encoded strings
/// instead of nested objects. Accept both shapes so callers can still complete
/// deploy -> execute -> inspect loops through the same MCP server.
pub fn normalize_json_arg(
    value: serde_json::Value,
    field: &str,
) -> Result<serde_json::Value, rmcp::ErrorData> {
    match value {
        serde_json::Value::String(s) => serde_json::from_str(&s).map_err(|e| {
            rmcp::ErrorData::invalid_params(
                format!(
                    "{} was passed as a JSON-encoded string but is not valid JSON: {}. Some MCP clients stringify object arguments; pass {} as a JSON object when possible.",
                    field, e, field
                ),
                None,
            )
        }),
        other => Ok(other),
    }
}

/// Validate that an ID is safe to interpolate into a URL path segment.
/// Rejects values containing `/`, `..`, `?`, `#`, or whitespace to prevent
/// path traversal and query injection via MCP tool parameters.
pub fn validate_path_param(name: &str, value: &str) -> Result<(), rmcp::ErrorData> {
    if value.is_empty() {
        return Err(rmcp::ErrorData::invalid_params(
            format!("{} must not be empty", name),
            None,
        ));
    }
    if value.contains('/')
        || value.contains("..")
        || value.contains('?')
        || value.contains('#')
        || value.contains(|c: char| c.is_whitespace())
    {
        return Err(rmcp::ErrorData::invalid_params(
            format!("{} contains invalid characters", name),
            None,
        ));
    }
    Ok(())
}

/// Validate an identifier that is sent in a JSON body or compared in-memory,
/// not interpolated as a raw URL path segment. Runtime signal/action IDs can
/// contain path separators because they are deterministic checkpoint IDs.
pub fn validate_identifier_param(name: &str, value: &str) -> Result<(), rmcp::ErrorData> {
    if value.trim().is_empty() {
        return Err(rmcp::ErrorData::invalid_params(
            format!("{} must not be empty", name),
            None,
        ));
    }
    if value.contains(|c: char| c.is_control()) {
        return Err(rmcp::ErrorData::invalid_params(
            format!("{} contains invalid control characters", name),
            None,
        ));
    }
    Ok(())
}

/// Percent-encode a single URL path segment.
pub fn encode_path_param(value: &str) -> String {
    urlencoding::encode(value).into_owned()
}

/// The current caller's [`AuthContext`], when bound for an in-flight MCP tool call.
pub(crate) fn caller_auth() -> Option<AuthContext> {
    CALLER_AUTH.try_with(|caller| caller.clone()).ok()
}

/// Build a request with AuthContext pre-injected.
fn build_request(
    method: Method,
    path: &str,
    body: Option<serde_json::Value>,
    tenant_id: Option<&str>,
) -> Request<Body> {
    let has_body = body.is_some();
    let body = match body {
        Some(b) => Body::from(serde_json::to_vec(&b).unwrap_or_default()),
        None => Body::empty(),
    };

    let mut builder = Request::builder().method(method).uri(path);
    if has_body {
        builder = builder.header("Content-Type", "application/json");
    }
    let mut request = builder.body(body).expect("valid request");

    // Pre-inject the AuthContext so the auth middleware treats this as a trusted
    // in-process call. Use the REAL caller identity bound by `with_caller_auth` for
    // the current tool invocation, so the caller's role and `user_id` drive route-level
    // authorization and resource-ownership checks. Fall back to a synthetic context
    // only when no caller is bound (non-HTTP transports, tests) — that context carries
    // no role, which the gates treat as "enforcement dormant", matching prior behavior.
    let auth_context = CALLER_AUTH
        .try_with(|caller| caller.clone())
        .unwrap_or_else(|_| {
            AuthContext::new(
                tenant_id.unwrap_or_default().to_string(),
                "mcp-internal".to_string(),
                AuthMethod::Jwt,
            )
        });
    request.extensions_mut().insert(auth_context);
    request.extensions_mut().insert(EventSource::Mcp);

    request
}

/// Make an in-process GET request via the internal router.
pub async fn api_get(
    server: &SmoMcpServer,
    path: &str,
) -> Result<serde_json::Value, rmcp::ErrorData> {
    let request = build_request(Method::GET, path, None, server.tenant_id.as_deref());

    let response = server
        .internal_router
        .clone()
        .oneshot(request)
        .await
        .map_err(|e| err(format!("Internal request failed: {}", e)))?;

    let status = response.status();
    let body_bytes = response
        .into_body()
        .collect()
        .await
        .map_err(|e| err(format!("Failed to read response: {}", e)))?
        .to_bytes();

    let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap_or_else(|_| {
        let text = String::from_utf8_lossy(&body_bytes);
        serde_json::json!({ "error": text.to_string() })
    });

    if !status.is_success() {
        return Err(translate_api_error_response(status, body));
    }

    Ok(body)
}

/// Make an in-process POST request via the internal router.
pub async fn api_post(
    server: &SmoMcpServer,
    path: &str,
    body: Option<serde_json::Value>,
) -> Result<serde_json::Value, rmcp::ErrorData> {
    let request = build_request(Method::POST, path, body, server.tenant_id.as_deref());

    let response = server
        .internal_router
        .clone()
        .oneshot(request)
        .await
        .map_err(|e| err(format!("Internal request failed: {}", e)))?;

    let status = response.status();
    let body_bytes = response
        .into_body()
        .collect()
        .await
        .map_err(|e| err(format!("Failed to read response: {}", e)))?
        .to_bytes();

    let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap_or_else(|_| {
        let text = String::from_utf8_lossy(&body_bytes);
        serde_json::json!({ "error": text.to_string() })
    });

    if !status.is_success() {
        return Err(translate_api_error_response(status, body));
    }

    Ok(body)
}

/// Make an in-process request and hand back its status and body as they
/// are, refusals included, for a tool that answers a refusal itself.
pub async fn api_request_raw(
    server: &SmoMcpServer,
    method: Method,
    path: &str,
    body: Option<serde_json::Value>,
) -> Result<(axum::http::StatusCode, serde_json::Value), rmcp::ErrorData> {
    let request = build_request(method, path, body, server.tenant_id.as_deref());
    let response = server
        .internal_router
        .clone()
        .oneshot(request)
        .await
        .map_err(|e| err(format!("Internal request failed: {}", e)))?;
    let status = response.status();
    let body_bytes = response
        .into_body()
        .collect()
        .await
        .map_err(|e| err(format!("Failed to read response: {}", e)))?
        .to_bytes();
    let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap_or_else(|_| {
        let text = String::from_utf8_lossy(&body_bytes);
        serde_json::json!({ "error": text.to_string() })
    });
    Ok((status, body))
}

/// Make an in-process PUT request via the internal router.
pub async fn api_put(
    server: &SmoMcpServer,
    path: &str,
    body: Option<serde_json::Value>,
) -> Result<serde_json::Value, rmcp::ErrorData> {
    let request = build_request(Method::PUT, path, body, server.tenant_id.as_deref());

    let response = server
        .internal_router
        .clone()
        .oneshot(request)
        .await
        .map_err(|e| err(format!("Internal request failed: {}", e)))?;

    let status = response.status();
    let body_bytes = response
        .into_body()
        .collect()
        .await
        .map_err(|e| err(format!("Failed to read response: {}", e)))?
        .to_bytes();

    let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap_or_else(|_| {
        let text = String::from_utf8_lossy(&body_bytes);
        serde_json::json!({ "error": text.to_string() })
    });

    if !status.is_success() {
        return Err(translate_api_error_response(status, body));
    }

    Ok(body)
}

/// Make an in-process PATCH request via the internal router.
pub async fn api_patch(
    server: &SmoMcpServer,
    path: &str,
    body: Option<serde_json::Value>,
) -> Result<serde_json::Value, rmcp::ErrorData> {
    let request = build_request(Method::PATCH, path, body, server.tenant_id.as_deref());

    let response = server
        .internal_router
        .clone()
        .oneshot(request)
        .await
        .map_err(|e| err(format!("Internal request failed: {}", e)))?;

    let status = response.status();
    let body_bytes = response
        .into_body()
        .collect()
        .await
        .map_err(|e| err(format!("Failed to read response: {}", e)))?
        .to_bytes();

    let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap_or_else(|_| {
        let text = String::from_utf8_lossy(&body_bytes);
        serde_json::json!({ "error": text.to_string() })
    });

    if !status.is_success() {
        return Err(translate_api_error_response(status, body));
    }

    Ok(body)
}

/// Make an in-process DELETE request via the internal router.
pub async fn api_delete(
    server: &SmoMcpServer,
    path: &str,
) -> Result<serde_json::Value, rmcp::ErrorData> {
    let request = build_request(Method::DELETE, path, None, server.tenant_id.as_deref());

    let response = server
        .internal_router
        .clone()
        .oneshot(request)
        .await
        .map_err(|e| err(format!("Internal request failed: {}", e)))?;

    let status = response.status();
    let body_bytes = response
        .into_body()
        .collect()
        .await
        .map_err(|e| err(format!("Failed to read response: {}", e)))?
        .to_bytes();

    if body_bytes.is_empty() {
        if !status.is_success() {
            return Err(translate_api_error_response(
                status,
                serde_json::json!({ "error": status.canonical_reason().unwrap_or("request failed") }),
            ));
        }
        return Ok(serde_json::json!({"success": true}));
    }

    let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap_or_else(|_| {
        let text = String::from_utf8_lossy(&body_bytes);
        serde_json::json!({ "error": text.to_string() })
    });

    if !status.is_success() {
        return Err(translate_api_error_response(status, body));
    }

    Ok(body)
}

/// Make an in-process DELETE request with a JSON body via the internal router.
pub async fn api_delete_with_body(
    server: &SmoMcpServer,
    path: &str,
    body: Option<serde_json::Value>,
) -> Result<serde_json::Value, rmcp::ErrorData> {
    let request = build_request(Method::DELETE, path, body, server.tenant_id.as_deref());

    let response = server
        .internal_router
        .clone()
        .oneshot(request)
        .await
        .map_err(|e| err(format!("Internal request failed: {}", e)))?;

    let status = response.status();
    let body_bytes = response
        .into_body()
        .collect()
        .await
        .map_err(|e| err(format!("Failed to read response: {}", e)))?
        .to_bytes();

    if body_bytes.is_empty() {
        if !status.is_success() {
            return Err(translate_api_error_response(
                status,
                serde_json::json!({ "error": status.canonical_reason().unwrap_or("request failed") }),
            ));
        }
        return Ok(serde_json::json!({"success": true}));
    }

    let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap_or_else(|_| {
        let text = String::from_utf8_lossy(&body_bytes);
        serde_json::json!({ "error": text.to_string() })
    });

    if !status.is_success() {
        return Err(translate_api_error_response(status, body));
    }

    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::{
        build_request, caller_tenant, encode_path_param, normalize_json_arg,
        translate_api_error_response, validate_identifier_param, validate_path_param,
        with_caller_auth,
    };
    use crate::auth::{AuthContext, AuthMethod};
    use crate::authz::Role;
    use axum::http::{Method, StatusCode};
    use serde_json::json;

    /// A tool acts for its caller's tenant; outside a call there is none.
    #[tokio::test]
    async fn the_bound_caller_names_the_tenant() {
        assert_eq!(caller_tenant(), None);
        let caller = AuthContext::new("tenant-b".into(), "u".into(), AuthMethod::Jwt);
        let tenant = with_caller_auth(caller, async { caller_tenant() }).await;
        assert_eq!(tenant.as_deref(), Some("tenant-b"));
    }

    // ── caller identity propagation into in-process requests ───────────

    #[tokio::test]
    async fn build_request_uses_bound_caller_identity() {
        // A real caller (with a resolved role) bound for the tool call must be the
        // AuthContext on the in-process request — this is what makes the auth
        // middleware apply the caller's role and ownership instead of bypassing.
        let mut caller = AuthContext::new(
            "org_real".to_string(),
            "auth0|member1".to_string(),
            AuthMethod::Jwt,
        );
        caller.role = Some(Role::Member);

        with_caller_auth(caller, async {
            let req = build_request(
                Method::POST,
                "/api/runtime/workflows/create",
                None,
                Some("org_real"),
            );
            let ctx = req
                .extensions()
                .get::<AuthContext>()
                .expect("AuthContext injected");
            assert_eq!(ctx.user_id, "auth0|member1");
            assert_eq!(ctx.org_id, "org_real");
            assert_eq!(ctx.role, Some(Role::Member));
        })
        .await;
    }

    #[tokio::test]
    async fn build_request_falls_back_to_synthetic_context_without_caller() {
        // No caller bound (non-HTTP transport / tests): the synthetic role-less
        // context is used, preserving the prior trusted-internal behavior.
        let req = build_request(
            Method::GET,
            "/api/runtime/workflows",
            None,
            Some("org_fallback"),
        );
        let ctx = req
            .extensions()
            .get::<AuthContext>()
            .expect("AuthContext injected");
        assert_eq!(ctx.user_id, "mcp-internal");
        assert_eq!(ctx.org_id, "org_fallback");
        assert_eq!(
            ctx.role, None,
            "fallback carries no role (enforcement dormant)"
        );
    }

    // ── 403 refusal-shape preservation ─────────────────────────────────

    #[test]
    fn translate_preserves_limit_exceeded_body_on_403() {
        // Body shape mirrors what a count limit's refusal emits.
        let body =
            crate::limit_error::Refusal::limit_exceeded(crate::limits::Limit::MaxWorkflows, 3)
                .json_body();
        let err = translate_api_error_response(StatusCode::FORBIDDEN, body.clone());

        // JSON-RPC code is INVALID_REQUEST (the rmcp envelope shape);
        // application-level code rides in `data`.
        assert_eq!(err.code, rmcp::model::ErrorCode::INVALID_REQUEST);
        assert_eq!(err.message.as_ref(), body["message"].as_str().unwrap());
        let data = err.data.expect("data populated");
        assert_eq!(data["code"], json!("LIMIT_EXCEEDED"));
        assert_eq!(data["limit"], json!("maxWorkflows"));
    }

    #[test]
    fn translate_falls_back_for_403_without_stable_code() {
        // A 403 whose body lacks a `code` string (e.g. a route-level auth
        // rejection) falls back to the legacy "API error" wrapping.
        let body = json!({
            "error": "Forbidden",
            "message": "You shall not pass"
        });
        let err = translate_api_error_response(StatusCode::FORBIDDEN, body);
        assert_eq!(err.code, rmcp::model::ErrorCode::INTERNAL_ERROR);
        assert!(err.message.contains("API error (403"));
        assert!(err.data.is_none());
    }

    #[test]
    fn translate_falls_back_for_non_403_status_with_code_field() {
        // A 500 that happens to include a `code` field in its body is not
        // a refusal — only 4xx triggers the preservation path.
        let body = json!({
            "code": "UNEXPECTED_ERROR",
            "message": "Database timeout"
        });
        let err = translate_api_error_response(StatusCode::INTERNAL_SERVER_ERROR, body);
        assert_eq!(err.code, rmcp::model::ErrorCode::INTERNAL_ERROR);
        assert!(err.message.contains("API error (500"));
    }

    #[test]
    fn translate_handles_missing_message_field_gracefully() {
        // Defensive: a refusal-looking 403 without a `message` field
        // shouldn't panic. Default to a generic fallback string.
        let body = json!({
            "code": "LIMIT_EXCEEDED",
            "limit": "maxWorkflows"
        });
        let err = translate_api_error_response(StatusCode::FORBIDDEN, body);
        assert_eq!(err.code, rmcp::model::ErrorCode::INVALID_REQUEST);
        assert_eq!(err.message.as_ref(), "Refused");
    }

    #[test]
    fn translate_preserves_validation_errors_array_on_400_without_stable_code() {
        // Body shape mirrors ServiceError::WorkflowValidationError's response
        // (api/handlers/workflows.rs, map_service_error_to_response) and the
        // wire shape of WorkflowValidationErrorResponse/ValidationErrorDto
        // (api/dto/workflows.rs): camelCase `validationErrors`, no top-level
        // `code` — only each array element carries its own E0xx `code`.
        let body = json!({
            "success": false,
            "message": "Workflow validation failed",
            "validationErrors": [
                {
                    "code": "E023",
                    "message": "Step 'notify' references unknown step 'send_emial'",
                    "stepId": "notify",
                    "fieldName": "target_step_id",
                    "relatedStepIds": ["send_emial"]
                }
            ]
        });
        let err = translate_api_error_response(StatusCode::BAD_REQUEST, body.clone());

        // 400 is specifically a parameter/body validation failure -> INVALID_PARAMS.
        assert_eq!(err.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        assert_eq!(err.message.as_ref(), "Workflow validation failed");
        let data = err.data.expect("data populated");
        assert_eq!(data["validationErrors"][0]["code"], json!("E023"));
        assert_eq!(data["validationErrors"][0]["stepId"], json!("notify"));
        assert_eq!(
            data["validationErrors"][0]["fieldName"],
            json!("target_step_id")
        );
    }

    #[test]
    fn translate_falls_back_for_generic_4xx_without_code_or_validation_errors() {
        // A 404/409 body with only a plain `message` (no `code`, no
        // `validationErrors`) has nothing structured to preserve, so it
        // should keep collapsing to the legacy flat "API error" string —
        // locks in that this case does not regress after broadening the
        // structured-4xx branch.
        let body = json!({
            "success": false,
            "message": "Workflow not found"
        });
        let err = translate_api_error_response(StatusCode::NOT_FOUND, body);
        assert_eq!(err.code, rmcp::model::ErrorCode::INTERNAL_ERROR);
        assert!(err.message.contains("API error (404"));
        assert!(err.message.contains("Workflow not found"));
        assert!(err.data.is_none());
    }

    #[test]
    fn identifier_param_allows_canonical_runtime_signal_ids() {
        let id = "00000000-0000-0000-0000-000000000001/00000000-0000-0000-0000-000000000002::00000000-0000-0000-0000-000000000003/review_step";

        assert!(validate_identifier_param("signal_id", id).is_ok());
    }

    #[test]
    fn path_param_still_rejects_unencoded_slashes() {
        let id = "00000000-0000-0000-0000-000000000001/root/review_step";

        assert!(validate_path_param("signal_id", id).is_err());
    }

    #[test]
    fn identifier_param_rejects_empty_or_control_values() {
        assert!(validate_identifier_param("signal_id", "").is_err());
        assert!(validate_identifier_param("signal_id", " \t ").is_err());
        assert!(validate_identifier_param("signal_id", "review\nstep").is_err());
    }

    #[test]
    fn encode_path_param_escapes_canonical_action_ids() {
        assert_eq!(
            encode_path_param("instance/workflow::version/review_step"),
            "instance%2Fworkflow%3A%3Aversion%2Freview_step"
        );
    }

    #[test]
    fn normalize_json_arg_passes_object_through() {
        let v = serde_json::json!({"name": "foo", "steps": {}});
        let normalized = normalize_json_arg(v.clone(), "execution_graph").unwrap();
        assert_eq!(normalized, v);
    }

    #[test]
    fn normalize_json_arg_parses_stringified_object() {
        let original = serde_json::json!({"name": "foo", "n": 42});
        let stringified = serde_json::Value::String(original.to_string());
        let normalized = normalize_json_arg(stringified, "execution_graph").unwrap();
        assert_eq!(normalized, original);
    }

    #[test]
    fn normalize_json_arg_rejects_invalid_json_string_with_hint() {
        let bad = serde_json::Value::String("{not valid json".to_string());
        let err = normalize_json_arg(bad, "inputs").unwrap_err();
        let msg = err.message.to_string();
        assert!(
            msg.contains("inputs")
                && msg.contains("not valid JSON")
                && msg.contains("Some MCP clients stringify object arguments"),
            "got: {msg}"
        );
    }

    /// An answer that says it did not succeed is a tool error; any other is a
    /// result. The text is the answer either way.
    #[test]
    fn an_unsuccessful_answer_is_a_tool_error() {
        let refused = serde_json::json!({"success": false, "message": "fix before deploying"});
        let result = super::answer_result(refused).unwrap();
        assert_eq!(result.is_error, Some(true));
        assert!(
            result.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("fix before deploying")
        );

        for fine in [
            serde_json::json!({"success": true}),
            serde_json::json!({"data": {"id": "wf"}}),
            serde_json::json!([1, 2]),
        ] {
            assert_ne!(super::answer_result(fine).unwrap().is_error, Some(true));
        }
    }
}

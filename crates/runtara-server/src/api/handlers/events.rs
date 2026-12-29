//! Event API Handlers
//!
//! HTTP handlers for trigger-based workflow execution.
//! When a trigger is found for the given trigger_id, durably records an async
//! execution request. The outbox relay publishes it to the trigger stream.

use axum::{
    body::Bytes,
    extract::{FromRequest, Multipart, Path, Query, Request, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::Json,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::api::dto::trigger_event::TriggerEvent;
use crate::api::repositories::triggers::TriggerRepository;
use crate::workers::execution_outbox::source_idempotency_key;

/// Default cap on the request body of the public, unauthenticated webhook
/// ingest endpoints when `WEBHOOK_MAX_BODY_BYTES` is unset or unparseable.
/// Without a cap a single POST can buffer until the process runs out of
/// memory and crashes.
pub const DEFAULT_WEBHOOK_MAX_BODY_BYTES: usize = 10 * 1024 * 1024;

/// Maximum accepted webhook request body in bytes. Reads
/// `WEBHOOK_MAX_BODY_BYTES`, falling back to [`DEFAULT_WEBHOOK_MAX_BODY_BYTES`];
/// a `0` or unparseable value falls back to the default rather than wedging
/// ingest by rejecting every request.
pub fn webhook_max_body_bytes() -> usize {
    parse_webhook_max_body_bytes(std::env::var("WEBHOOK_MAX_BODY_BYTES").ok().as_deref())
}

fn parse_webhook_max_body_bytes(raw: Option<&str>) -> usize {
    raw.and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_WEBHOOK_MAX_BODY_BYTES)
}

/// OpenAPI documentation stub for `GET /api/runtime/events/http/{trigger_id}/{action}`.
#[utoipa::path(
    get,
    path = "/api/runtime/events/http/{trigger_id}/{action}",
    params(
        ("trigger_id" = String, Path, description = "Trigger ID"),
        ("action" = String, Path, description = "Action name"),
    ),
    responses(
        (status = 200, description = "Event captured/queued successfully"),
        (status = 404, description = "Trigger not found"),
        (status = 400, description = "Trigger is inactive, or a run label was given (webhooks do not take one)"),
        (status = 500, description = "Internal server error")
    ),
    tag = "Event Capture"
)]
#[allow(dead_code)]
pub async fn capture_http_event_get() {}

/// OpenAPI documentation stub for `PUT /api/runtime/events/http/{trigger_id}/{action}`.
#[utoipa::path(
    put,
    path = "/api/runtime/events/http/{trigger_id}/{action}",
    params(
        ("trigger_id" = String, Path, description = "Trigger ID"),
        ("action" = String, Path, description = "Action name"),
    ),
    request_body(content = String, description = "Optional raw HTTP request body (accepts any content type including multipart/form-data)", content_type = "application/octet-stream"),
    responses(
        (status = 200, description = "Event captured/queued successfully"),
        (status = 404, description = "Trigger not found"),
        (status = 400, description = "Trigger is inactive, or a run label was given (webhooks do not take one)"),
        (status = 500, description = "Internal server error")
    ),
    tag = "Event Capture"
)]
#[allow(dead_code)]
pub async fn capture_http_event_put() {}

/// OpenAPI documentation stub for `PATCH /api/runtime/events/http/{trigger_id}/{action}`.
#[utoipa::path(
    patch,
    path = "/api/runtime/events/http/{trigger_id}/{action}",
    params(
        ("trigger_id" = String, Path, description = "Trigger ID"),
        ("action" = String, Path, description = "Action name"),
    ),
    request_body(content = String, description = "Optional raw HTTP request body (accepts any content type including multipart/form-data)", content_type = "application/octet-stream"),
    responses(
        (status = 200, description = "Event captured/queued successfully"),
        (status = 404, description = "Trigger not found"),
        (status = 400, description = "Trigger is inactive, or a run label was given (webhooks do not take one)"),
        (status = 500, description = "Internal server error")
    ),
    tag = "Event Capture"
)]
#[allow(dead_code)]
pub async fn capture_http_event_patch() {}

/// OpenAPI documentation stub for `DELETE /api/runtime/events/http/{trigger_id}/{action}`.
#[utoipa::path(
    delete,
    path = "/api/runtime/events/http/{trigger_id}/{action}",
    params(
        ("trigger_id" = String, Path, description = "Trigger ID"),
        ("action" = String, Path, description = "Action name"),
    ),
    responses(
        (status = 200, description = "Event captured/queued successfully"),
        (status = 404, description = "Trigger not found"),
        (status = 400, description = "Trigger is inactive, or a run label was given (webhooks do not take one)"),
        (status = 500, description = "Internal server error")
    ),
    tag = "Event Capture"
)]
#[allow(dead_code)]
pub async fn capture_http_event_delete() {}

/// HTTP trigger execution endpoint
///
/// When a trigger is found for the given trigger_id:
/// 1. Looks up the trigger in invocation_trigger table
/// 2. Validates trigger is active
/// 3. Commits a TriggerEvent plus admission reservation to the durable outbox
/// 4. Returns instance_id for tracking
///
/// Returns 404 if trigger is not found.
///
/// Accepts ANY HTTP method (GET, POST, PUT, DELETE, PATCH, etc.)
/// Body is optional and can be any content type including multipart/form-data
#[utoipa::path(
    post,
    path = "/api/runtime/events/http/{trigger_id}/{action}",
    params(
        ("trigger_id" = String, Path, description = "Trigger ID"),
        ("action" = String, Path, description = "Action name"),
    ),
    request_body(content = String, description = "Optional raw HTTP request body (accepts any content type including multipart/form-data)", content_type = "application/octet-stream"),
    responses(
        (status = 200, description = "Event captured/queued successfully"),
        (status = 404, description = "Trigger not found"),
        (status = 400, description = "Trigger is inactive, or a run label was given (webhooks do not take one)"),
        (status = 500, description = "Internal server error")
    ),
    tag = "Event Capture"
)]
pub async fn capture_http_event(
    State(pool): State<PgPool>,
    State(check): State<
        std::sync::Arc<dyn crate::api::services::webhook_verification::WebhookCheck>,
    >,
    State(engine): State<std::sync::Arc<dyn crate::engine::Engine>>,
    Path((trigger_id, action)): Path<(String, String)>,
    Query(metadata): Query<crate::api::dto::workflows::RunLabelQuery>,
    request: Request,
) -> Result<axum::response::Response, (StatusCode, Json<Value>)> {
    use axum::response::IntoResponse;
    // Anyone may send to a webhook: a run label names a record, so whoever
    // sends one could take or overwrite another's. A webhook's workflow
    // starts a labelled run itself (control:start), from what it has checked.
    if metadata.run_label.is_some() {
        return Err(crate::api::dto::workflows::RunLabelQuery::refused_publicly());
    }
    // Extract parts from request without reading the body yet.
    let (parts, body) = request.into_parts();
    let method = parts.method.clone();
    let uri = parts.uri.clone();
    let headers = parts.headers.clone();

    let content_type = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let is_multipart = content_type.starts_with("multipart/form-data");

    // 1. Look up the trigger and verify tenant + active status BEFORE reading
    //    or buffering any request body / multipart parts (docs/blobref.md §4.2(3)).
    let trigger_repo = TriggerRepository::new(pool.clone());
    let found = crate::middleware::tenant_path::finding_the_tenant(
        trigger_repo.get_by_id_cached(&trigger_id),
    )
    .await;
    let (trigger, tenant_id) = match found {
        Ok(Some(t)) => {
            let tid = t
                .tenant_id
                .clone()
                .or_else(|| crate::config::try_tenant_id().map(str::to_owned));
            match tid {
                Some(tid) if crate::config::is_served_tenant(&tid) => (t, tid),
                _ => {
                    tracing::debug!("Trigger '{}' not found", trigger_id);
                    let error_response = json!({
                        "success": false,
                        "error": "not_found",
                        "code": "not_found",
                        "message": "Trigger not found",
                    });
                    return Err((StatusCode::NOT_FOUND, Json(error_response)));
                }
            }
        }
        Ok(None) => {
            tracing::debug!("Trigger '{}' not found", trigger_id);
            let error_response = json!({
                "success": false,
                "error": "not_found",
                "code": "not_found",
                "message": "Trigger not found",
            });
            return Err((StatusCode::NOT_FOUND, Json(error_response)));
        }
        Err(e) => {
            eprintln!("Database error looking up trigger: {}", e);
            let error_response = json!({
                "success": false,
                "error": "DATABASE_ERROR",
                "code": "DATABASE_ERROR",
                "message": format!("Failed to look up trigger: {}", e)
            });
            return Err((StatusCode::INTERNAL_SERVER_ERROR, Json(error_response)));
        }
    };

    if !trigger.active {
        let error_response = json!({
            "success": false,
            "error": "trigger_inactive",
            "code": "trigger_inactive",
            "message": "Trigger is inactive"
        });
        return Err((StatusCode::BAD_REQUEST, Json(error_response)));
    }

    // 2. Read/parse bounded body for signature verification (no BlobStore offload yet).
    let mut raw_body_bytes: Option<Bytes> = None;
    let mut raw_multipart_files: Vec<(String, ParsedMultipartFile)> = Vec::new();
    let mut parsed_fields_value = Value::Null;

    let mut parsed_body = if is_multipart {
        let reconstructed = Request::from_parts(parts, body);
        match parse_multipart_raw(reconstructed).await {
            Ok((fields, files)) => {
                parsed_fields_value = Value::Object(fields.clone());
                raw_multipart_files = files;
                json!({ "fields": fields, "files": {} })
            }
            Err(e) => {
                eprintln!("Failed to parse multipart: {}", e);
                let error_response = json!({
                    "success": false,
                    "error": "invalid_multipart",
                    "code": "invalid_multipart",
                    "message": format!("Failed to parse multipart/form-data: {}", e)
                });
                return Err((StatusCode::BAD_REQUEST, Json(error_response)));
            }
        }
    } else {
        let bytes = match axum::body::to_bytes(body, webhook_max_body_bytes()).await {
            Ok(b) => b,
            Err(e) => {
                eprintln!("Failed to read body: {}", e);
                let error_response = json!({
                    "success": false,
                    "error": "invalid_body",
                    "code": "invalid_body",
                    "message": format!("Failed to read request body: {}", e)
                });
                return Err((StatusCode::BAD_REQUEST, Json(error_response)));
            }
        };
        raw_body_bytes = Some(bytes.clone());
        parse_body_as_json(&bytes)
    };

    // 3. Verify webhook signature BEFORE offloading any bytes to engine / BlobStore.
    let withheld = match runtara_store_postgres::tenant_scope::scoped(
        tenant_id.clone(),
        check.check(
            &trigger,
            &tenant_id,
            crate::api::services::webhook_verification::Received {
                headers: &headers,
                body: raw_body_bytes.as_deref().unwrap_or_default(),
                fields: is_multipart.then_some(&parsed_fields_value),
            },
        ),
    )
    .await
    {
        Ok(withheld) => withheld,
        Err(e) => {
            let error_response = json!({
                "success": false,
                "error": "unauthorized",
                "code": "unauthorized",
                "message": format!("Webhook verification failed: {}", e)
            });
            return Err((StatusCode::UNAUTHORIZED, Json(error_response)));
        }
    };

    // 4. After verification passes, offload multipart file attachments and large/binary
    //    bodies via `ASKED_BY_INTAKE` (`Engine::offload_intake_blob`), producing
    //    pre-launch `BlobRef`s (`instance_id = NULL`).
    if is_multipart && !raw_multipart_files.is_empty() {
        let mut files_map: serde_json::Map<String, Value> = serde_json::Map::new();
        for (field_name, file) in raw_multipart_files {
            let ct = file
                .content_type
                .clone()
                .unwrap_or_else(|| "application/octet-stream".into());
            let b64 =
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &file.data);
            let file_val = match engine
                .offload_intake_blob(crate::api::services::blob_host::OffloadIntakeBlobRequest {
                    tenant_id: tenant_id.clone(),
                    filename: Some(file.filename.clone()),
                    content_type: ct.clone(),
                    bytes_base64: b64.clone(),
                })
                .await
            {
                Ok(blob_ref) => blob_ref.to_value(),
                Err(crate::api::services::blob_host::BlobServiceError::Unavailable { .. }) => {
                    json!({
                        "filename": file.filename,
                        "content_type": file.content_type,
                        "data": b64,
                        "size": file.data.len()
                    })
                }
                Err(crate::api::services::blob_host::BlobServiceError::QuotaExceeded {
                    message,
                }) => {
                    return Err((
                        StatusCode::PAYLOAD_TOO_LARGE,
                        Json(json!({
                            "success": false,
                            "error": "BLOB_QUOTA_EXCEEDED",
                            "code": "BLOB_QUOTA_EXCEEDED",
                            "message": message,
                        })),
                    ));
                }
                Err(err) => {
                    return Err((
                        StatusCode::BAD_GATEWAY,
                        Json(json!({
                            "success": false,
                            "error": "BLOB_OFFLOAD_FAILED",
                            "code": "BLOB_OFFLOAD_FAILED",
                            "message": err.to_string(),
                        })),
                    ));
                }
            };
            if let Some(existing) = files_map.get_mut(&field_name) {
                if let Value::Array(arr) = existing {
                    arr.push(file_val);
                } else {
                    let prev = existing.clone();
                    *existing = json!([prev, file_val]);
                }
            } else {
                files_map.insert(field_name, file_val);
            }
        }
        parsed_body["files"] = Value::Object(files_map);
    } else if let Some(ref raw) = raw_body_bytes {
        let should_offload = raw.len() >= runtara_dsl::blob_ref::BLOB_AUTO_OFFLOAD_THRESHOLD_BYTES
            || (!raw.is_empty() && std::str::from_utf8(raw).is_err());
        if should_offload {
            let ct = if content_type.is_empty() {
                "application/octet-stream".to_owned()
            } else {
                content_type.clone()
            };
            let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, raw);
            match engine
                .offload_intake_blob(crate::api::services::blob_host::OffloadIntakeBlobRequest {
                    tenant_id: tenant_id.clone(),
                    filename: None,
                    content_type: ct,
                    bytes_base64: b64,
                })
                .await
            {
                Ok(blob_ref) => {
                    parsed_body = blob_ref.to_value();
                }
                Err(crate::api::services::blob_host::BlobServiceError::Unavailable { .. }) => {}
                Err(crate::api::services::blob_host::BlobServiceError::QuotaExceeded {
                    message,
                }) => {
                    return Err((
                        StatusCode::PAYLOAD_TOO_LARGE,
                        Json(json!({
                            "success": false,
                            "error": "BLOB_QUOTA_EXCEEDED",
                            "code": "BLOB_QUOTA_EXCEEDED",
                            "message": message,
                        })),
                    ));
                }
                Err(err) => {
                    return Err((
                        StatusCode::BAD_GATEWAY,
                        Json(json!({
                            "success": false,
                            "error": "BLOB_OFFLOAD_FAILED",
                            "code": "BLOB_OFFLOAD_FAILED",
                            "message": err.to_string(),
                        })),
                    ));
                }
            }
        }
    }

    // Process the trigger
    {
        let Some(workflow_id) = trigger.workflow_id.clone() else {
            let pending_payload = if parsed_body.is_null() {
                json!({
                    "method": method.to_string(),
                    "path": uri.path(),
                    "headers": webhook_headers(&headers, &withheld),
                })
            } else {
                parsed_body
            };
            return match runtara_store_postgres::tenant_scope::scoped(
                tenant_id.clone(),
                engine.record_pending_trigger_sample(&tenant_id, &trigger_id, pending_payload),
            )
            .await
            {
                Ok(true) => Ok((
                    StatusCode::ACCEPTED,
                    Json(json!({
                        "success": true,
                        "message": "Pending start sample recorded",
                        "data": {
                            "triggerId": trigger_id,
                            "status": "received",
                            "receivedVia": "real"
                        }
                    })),
                )
                    .into_response()),
                Ok(false) => Err((
                    StatusCode::NOT_FOUND,
                    Json(json!({
                        "success": false,
                        "error": "not_found",
                        "code": "not_found",
                        "message": "Trigger not found"
                    })),
                )),
                Err(err) => Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({
                        "success": false,
                        "error": "DATABASE_ERROR",
                        "code": "DATABASE_ERROR",
                        "message": err
                    })),
                )),
            };
        };

        let run_label =
            resolve_trigger_run_label(&trigger, &headers, &withheld, is_multipart, &parsed_body)?;

        // Build inputs from HTTP request
        let inputs = build_inputs_from_http_parsed(&method, &uri, &headers, &withheld, parsed_body);

        // Extract headers for the event
        let header_pairs: Vec<(String, String)> = headers
            .iter()
            .filter_map(|(name, value)| {
                value
                    .to_str()
                    .ok()
                    .map(|v| (name.to_string(), v.to_string()))
            })
            .collect();

        // An upstream delivery ID makes repeated webhooks an idempotent
        // source operation. If a provider does not supply one we still get a
        // durable request, but cannot safely collapse two identical-looking
        // business events into one execution.
        let supplied_identity = webhook_delivery_identity(&headers);
        let fresh_idempotency = supplied_identity.is_none();
        let idempotency_key = supplied_identity.as_ref().map_or_else(
            || source_idempotency_key("http-event", &Uuid::new_v4().to_string()),
            |identity| {
                source_idempotency_key("http-event", &format!("{trigger_id}:{action}:{identity}"))
            },
        );
        let instance_id = supplied_identity
            .as_ref()
            .map_or_else(Uuid::new_v4, |identity| {
                Uuid::new_v5(
                    &Uuid::NAMESPACE_URL,
                    format!("{tenant_id}:{trigger_id}:{action}:{identity}").as_bytes(),
                )
            });

        // Parse optional run permissions stored on the trigger; fail closed if
        // the trigger's stored permission set is invalid.
        let permissions = resolve_trigger_permissions(&trigger_id, trigger.configuration.as_ref())?;

        // A synchronous trigger runs its workflow and waits, and is answered
        // with what the workflow answers (`httpResponse`), for a platform that
        // needs an answer of its own at once.
        let synchronous = trigger
            .configuration
            .as_ref()
            .and_then(|c| c.get("synchronous"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if synchronous {
            let ran = runtara_store_postgres::tenant_scope::scoped(
                tenant_id.clone(),
                engine.run_sync(crate::workers::execution_engine::SyncRequest {
                    run_label,
                    tenant_id: &tenant_id,
                    workflow_id: &workflow_id,
                    version: None,
                    inputs,
                    permissions,
                }),
            )
            .await;
            return match ran {
                Ok(result) => Ok(crate::api::handlers::workflows_sync::answer(result)),
                Err(error) => {
                    tracing::debug!("Synchronous trigger run failed: {error}");
                    Ok(
                        crate::api::handlers::common::execution_error_response(&error)
                            .into_response(),
                    )
                }
            };
        }

        // Read debug flag from trigger configuration
        let debug = trigger
            .configuration
            .as_ref()
            .and_then(|c| c.get("debug"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        // Build TriggerEvent
        let event = TriggerEvent::http_event(
            instance_id.to_string(),
            tenant_id.clone(),
            workflow_id.clone(),
            None, // use current version
            inputs,
            trigger_id.clone(),
            action.clone(),
            method.to_string(),
            header_pairs,
            debug,
            run_label,
        )
        .with_permissions(permissions);

        match runtara_store_postgres::tenant_scope::scoped(
            tenant_id.clone(),
            engine.enqueue_trigger_event_with_freshness(
                &tenant_id,
                event,
                idempotency_key,
                fresh_idempotency,
            ),
        )
        .await
        {
            Ok(enqueued) => {
                let response = json!({
                    "status": "queued",
                    "instance_id": enqueued.instance_id,
                    "request_id": enqueued.request_id,
                    "duplicate": enqueued.duplicate,
                    "workflow_id": workflow_id,
                });
                Ok((StatusCode::OK, Json(response)).into_response())
            }
            Err(crate::workers::execution_engine::ExecutionError::Refused(denial)) => {
                Err((denial.status(), Json(denial.json_body())))
            }
            Err(error) => {
                let status = error.http_status();
                let code = error.code();
                let error_response = json!({
                    "success": false,
                    "error": code,
                    "code": code,
                    "message": format!("Failed to queue execution: {error}")
                });
                Err((status, Json(error_response)))
            }
        }
    }
}

/// Parse and validate optional `permissions` from a trigger's stored
/// `configuration` JSON, failing closed with `500 INVALID_TRIGGER_PERMISSIONS`
/// before any synchronous execution or async outbox write occurs.
fn resolve_trigger_permissions(
    trigger_id: &str,
    configuration: Option<&Value>,
) -> Result<Option<runtara_dsl::run_permissions::RunPermissions>, (StatusCode, Json<Value>)> {
    crate::api::services::triggers::trigger_permissions(configuration).map_err(|error| {
        tracing::error!(
            trigger_id = %trigger_id,
            error = %error,
            "Refusing trigger firing with invalid stored permissions"
        );
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "success": false,
                "error": "INVALID_TRIGGER_PERMISSIONS",
                "message": error,
            })),
        )
    })
}

/// Providers use several spelling conventions for their immutable delivery
/// ID. Prefer the explicit idempotency header, then common delivery/request
/// IDs. A missing header intentionally does not hash the body: two legitimate
/// events with equal JSON must remain two executions.
fn webhook_delivery_identity(headers: &HeaderMap) -> Option<String> {
    [
        "idempotency-key",
        "x-idempotency-key",
        "x-request-id",
        "x-delivery-id",
    ]
    .into_iter()
    .find_map(|header| {
        headers
            .get(header)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    })
}

struct ParsedMultipartFile {
    filename: String,
    content_type: Option<String>,
    data: Bytes,
}

/// Parse multipart/form-data into text fields and raw file attachments without
/// premature base64 encoding, so webhook verification runs before BlobStore offload.
async fn parse_multipart_raw(
    request: Request,
) -> Result<
    (
        serde_json::Map<String, Value>,
        Vec<(String, ParsedMultipartFile)>,
    ),
    String,
> {
    let mut multipart = Multipart::from_request(request, &())
        .await
        .map_err(|e| format!("Failed to create multipart extractor: {}", e))?;

    let mut fields: serde_json::Map<String, Value> = serde_json::Map::new();
    let mut files: Vec<(String, ParsedMultipartFile)> = Vec::new();
    let mut total_bytes: usize = 0;
    let max_bytes = webhook_max_body_bytes();

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| format!("Failed to read multipart field: {}", e))?
    {
        let name = field.name().unwrap_or("unnamed").to_string();
        let file_name = field.file_name().map(|s| s.to_string());
        let content_type = field.content_type().map(|s| s.to_string());

        let data = field
            .bytes()
            .await
            .map_err(|e| format!("Failed to read field data: {}", e))?;
        total_bytes = total_bytes.saturating_add(data.len());
        if total_bytes > max_bytes {
            return Err(format!(
                "multipart payload exceeds maximum allowed size of {max_bytes} bytes"
            ));
        }

        if let Some(filename) = file_name {
            files.push((
                name,
                ParsedMultipartFile {
                    filename,
                    content_type,
                    data,
                },
            ));
        } else {
            let text_value = String::from_utf8_lossy(&data).to_string();
            let value = serde_json::from_str(&text_value).unwrap_or(Value::String(text_value));

            if let Some(existing) = fields.get_mut(&name) {
                if let Value::Array(arr) = existing {
                    arr.push(value);
                } else {
                    let prev = existing.clone();
                    *existing = json!([prev, value]);
                }
            } else {
                fields.insert(name, value);
            }
        }
    }

    Ok((fields, files))
}

/// Parse raw bytes as JSON value
fn parse_body_as_json(body: &Bytes) -> Value {
    if body.is_empty() {
        return Value::Null;
    }

    // Try to parse as JSON first
    serde_json::from_slice(body).unwrap_or_else(|_| {
        // Fall back to string (base64 for binary)
        match std::str::from_utf8(body) {
            Ok(s) => Value::String(s.to_string()),
            Err(_) => Value::String(base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                body,
            )),
        }
    })
}

/// Headers a webhook's run is never handed: the caller's own credentials.
/// A run's input is kept with the run and shown with it.
const WITHHELD_HEADERS: &[&str] = &["authorization", "cookie", "proxy-authorization"];

fn invalid_run_label_response(message: &str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "success": false,
            "error": "invalid_run_label",
            "code": "invalid_run_label",
            "message": message
        })),
    )
}

fn resolve_trigger_run_label(
    trigger: &crate::api::dto::triggers::InvocationTrigger,
    headers: &HeaderMap,
    withheld: &[String],
    is_multipart: bool,
    parsed_body: &Value,
) -> Result<Option<String>, (StatusCode, Json<Value>)> {
    let Some(raw_template) = trigger
        .configuration
        .as_ref()
        .and_then(|c| c.get("run_label_template"))
        .filter(|v| !v.is_null())
    else {
        return Ok(None);
    };
    let Some(template) = raw_template.as_str() else {
        return Err(invalid_run_label_response(
            "Trigger's 'run_label_template' must be a string",
        ));
    };

    let sanitized_headers = headers.iter().filter_map(|(name, value)| {
        let name_str = name.as_str();
        if WITHHELD_HEADERS
            .iter()
            .any(|w| w.eq_ignore_ascii_case(name_str))
            || withheld.iter().any(|w| w.eq_ignore_ascii_case(name_str))
        {
            return None;
        }
        Some((name_str, value.to_str().ok()?))
    });
    let fields = if is_multipart {
        parsed_body["fields"].clone()
    } else {
        parsed_body.clone()
    };
    let request =
        runtara_connections::webhooks::Request::new(sanitized_headers, b"").with_fields(fields);

    let rendered = runtara_connections::webhooks::render_label_template(template, &request)
        .map_err(|err| invalid_run_label_response(&err))?;
    runtara_dsl::run_label::normalize_run_label(Some(&rendered))
        .map_err(|err| invalid_run_label_response(&err))
}

/// A webhook's headers as its run reads them (`data.headers`): by name in
/// lower case, a repeated header's values joined with `, `, without the
/// caller's credentials and without `withheld` (a header a check found a
/// secret in). A value that is not text is left out.
fn webhook_headers(headers: &HeaderMap, withheld: &[String]) -> serde_json::Map<String, Value> {
    let mut map = serde_json::Map::new();
    for (name, value) in headers {
        let name = name.as_str();
        if WITHHELD_HEADERS.contains(&name) || withheld.iter().any(|w| w.eq_ignore_ascii_case(name))
        {
            continue;
        }
        let Ok(value) = value.to_str() else { continue };
        match map.get_mut(name) {
            Some(Value::String(joined)) => {
                joined.push_str(", ");
                joined.push_str(value);
            }
            _ => {
                map.insert(name.to_owned(), Value::String(value.to_owned()));
            }
        }
    }
    map
}

/// Build workflow inputs from HTTP request data with pre-parsed body
///
/// Returns the canonical Runtara format: `{"data": {...}, "variables": {}}`
fn build_inputs_from_http_parsed(
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    withheld: &[String],
    parsed_body: Value,
) -> Value {
    // Extract query string
    let query = uri.query().map(|q| q.to_string());

    // Extract content-type
    let content_type = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    // Return in canonical wrapped format
    json!({
        "data": {
            "method": method.to_string(),
            "uri": uri.to_string(),
            "path": uri.path(),
            "query": query,
            "content_type": content_type,
            "headers": webhook_headers(headers, withheld),
            "body": parsed_body,
        },
        "variables": {}
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_webhooks_run_reads_its_headers_but_not_its_callers_credentials() {
        let mut headers = HeaderMap::new();
        headers.insert("X-Signature", "v0=abc".parse().unwrap());
        headers.append("x-forwarded-for", "10.0.0.1".parse().unwrap());
        headers.append("x-forwarded-for", "10.0.0.2".parse().unwrap());
        headers.insert("authorization", "Bearer secret".parse().unwrap());
        headers.insert("cookie", "session=secret".parse().unwrap());
        headers.insert("x-token", "checked-secret".parse().unwrap());
        headers.insert("content-type", "application/json".parse().unwrap());

        let inputs = build_inputs_from_http_parsed(
            &Method::POST,
            &"/x?a=1".parse().unwrap(),
            &headers,
            &["X-Token".to_owned()],
            json!({"k": 1}),
        );
        assert_eq!(
            inputs["data"]["headers"],
            json!({
                "x-signature": "v0=abc",
                "x-forwarded-for": "10.0.0.1, 10.0.0.2",
                "content-type": "application/json",
            })
        );
        assert_eq!(inputs["data"]["body"], json!({"k": 1}));
    }

    #[test]
    fn env_parsing() {
        assert_eq!(
            parse_webhook_max_body_bytes(None),
            DEFAULT_WEBHOOK_MAX_BODY_BYTES
        );
        assert_eq!(
            parse_webhook_max_body_bytes(Some("0")),
            DEFAULT_WEBHOOK_MAX_BODY_BYTES
        );
        assert_eq!(
            parse_webhook_max_body_bytes(Some("not-a-number")),
            DEFAULT_WEBHOOK_MAX_BODY_BYTES
        );
        assert_eq!(parse_webhook_max_body_bytes(Some("1048576")), 1048576);
    }

    /// Boundary check for the explicit cap in `capture_http_event` (the raw
    /// `to_bytes(body, webhook_max_body_bytes())` path). A body of exactly
    /// `LIMIT` bytes must be accepted; `LIMIT + 1` must error.
    #[tokio::test]
    async fn to_bytes_cap_boundary() {
        const LIMIT: usize = 64;

        let at_limit = axum::body::Body::from(vec![b'a'; LIMIT]);
        let bytes = axum::body::to_bytes(at_limit, LIMIT)
            .await
            .expect("a body of exactly LIMIT bytes must be accepted");
        assert_eq!(bytes.len(), LIMIT);

        let over_limit = axum::body::Body::from(vec![b'a'; LIMIT + 1]);
        assert!(
            axum::body::to_bytes(over_limit, LIMIT).await.is_err(),
            "a body of LIMIT + 1 bytes must be rejected"
        );
    }

    /// Boundary check for the defense-in-depth `DefaultBodyLimit` layer on the
    /// `event_routes` router (covers the `Bytes`-extractor sync handler).
    /// `LIMIT` bytes → 200; `LIMIT + 1` → 413 Payload Too Large.
    #[tokio::test]
    async fn default_body_limit_layer_boundary() {
        use axum::Router;
        use axum::extract::DefaultBodyLimit;
        use axum::http::{Request, StatusCode};
        use axum::routing::post;
        use tower::ServiceExt;

        const LIMIT: usize = 64;

        async fn echo(body: axum::body::Bytes) -> StatusCode {
            let _ = body;
            StatusCode::OK
        }

        fn app() -> Router {
            Router::new()
                .route("/ingest", post(echo))
                .layer(DefaultBodyLimit::max(LIMIT))
        }

        let at_limit = app()
            .oneshot(
                Request::post("/ingest")
                    .body(axum::body::Body::from(vec![b'a'; LIMIT]))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            at_limit.status(),
            StatusCode::OK,
            "a body of exactly LIMIT bytes must pass the layer"
        );

        let over_limit = app()
            .oneshot(
                Request::post("/ingest")
                    .body(axum::body::Body::from(vec![b'a'; LIMIT + 1]))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            over_limit.status(),
            StatusCode::PAYLOAD_TOO_LARGE,
            "a body of LIMIT + 1 bytes must be rejected by the layer"
        );
    }

    fn trigger_with_config(
        configuration: Option<Value>,
    ) -> crate::api::dto::triggers::InvocationTrigger {
        let now = chrono::Utc::now();
        crate::api::dto::triggers::InvocationTrigger {
            id: "trig-1".to_string(),
            tenant_id: Some("tenant-1".to_string()),
            workflow_id: Some("wf-1".to_string()),
            created_by: None,
            trigger_type: crate::api::dto::triggers::TriggerType::Http,
            active: true,
            configuration,
            created_at: now,
            last_run: None,
            updated_at: now,
            remote_tenant_id: None,
            single_instance: false,
            space_id: None,
            tags: vec![],
            name: None,
            app: None,
            start_source: None,
            sample_status: None,
            sample_payload: None,
            received_via: None,
            suggestion_id: None,
            address: None,
        }
    }

    #[test]
    fn trigger_run_label_renders_json_multipart_and_sanitized_headers() {
        let mut headers = HeaderMap::new();
        headers.insert("x-event-id", "evt-42".parse().unwrap());
        headers.insert("authorization", "Bearer secret".parse().unwrap());
        headers.insert("cookie", "sid=secret".parse().unwrap());
        headers.insert("proxy-authorization", "Basic secret".parse().unwrap());
        headers.insert("x-webhook-token", "tok-secret".parse().unwrap());
        let withheld = vec!["x-webhook-token".to_string()];

        // Absent or null template yields None.
        assert_eq!(
            resolve_trigger_run_label(
                &trigger_with_config(None),
                &headers,
                &withheld,
                false,
                &json!({})
            )
            .unwrap(),
            None
        );
        assert_eq!(
            resolve_trigger_run_label(
                &trigger_with_config(Some(json!({"run_label_template": null}))),
                &headers,
                &withheld,
                false,
                &json!({}),
            )
            .unwrap(),
            None
        );

        // JSON body + safe header.
        let label = resolve_trigger_run_label(
            &trigger_with_config(Some(json!({
                "run_label_template": "order-{field:/order/id}-{header:x-event-id}"
            }))),
            &headers,
            &withheld,
            false,
            &json!({"order": {"id": 9001}}),
        )
        .unwrap();
        assert_eq!(label.as_deref(), Some("order-9001-evt-42"));

        // Multipart form fields come from parsed_body["fields"].
        let mp_label = resolve_trigger_run_label(
            &trigger_with_config(Some(json!({
                "run_label_template": "mp-{field:/customer_ref}"
            }))),
            &headers,
            &withheld,
            true,
            &json!({"fields": {"customer_ref": "C-77"}, "files": {}}),
        )
        .unwrap();
        assert_eq!(mp_label.as_deref(), Some("mp-C-77"));

        // Withheld headers are invisible to {header:...} (case-insensitively) and fail with 400 invalid_run_label.
        for blocked in [
            "{header:authorization}",
            "{header:AUTHORIZATION}",
            "{header:cookie}",
            "{header:Cookie}",
            "{header:proxy-authorization}",
            "{header:Proxy-Authorization}",
            "{header:x-webhook-token}",
            "{header:X-WEBHOOK-TOKEN}",
        ] {
            let (status, Json(body)) = resolve_trigger_run_label(
                &trigger_with_config(Some(json!({"run_label_template": blocked}))),
                &headers,
                &withheld,
                false,
                &json!({}),
            )
            .expect_err(blocked);
            assert_eq!(status, StatusCode::BAD_REQUEST, "{blocked}");
            assert_eq!(body["code"], "invalid_run_label", "{blocked}");
        }

        // Missing field, non-ASCII, control chars, whitespace-only, {body}, and non-string templates fail with 400.
        for (cfg, body_json) in [
            (json!({"run_label_template": "{field:/missing}"}), json!({})),
            (
                json!({"run_label_template": "{field:/name}"}),
                json!({"name": "café"}),
            ),
            (
                json!({"run_label_template": "{field:/ctrl}"}),
                json!({"ctrl": "order\n1"}),
            ),
            (
                json!({"run_label_template": "{field:/nul}"}),
                json!({"nul": "order\u{0}1"}),
            ),
            (
                json!({"run_label_template": "{field:/blank}"}),
                json!({"blank": "   "}),
            ),
            (json!({"run_label_template": "{body}"}), json!({"id": 1})),
            (json!({"run_label_template": 123}), json!({})),
        ] {
            let (status, Json(body)) = resolve_trigger_run_label(
                &trigger_with_config(Some(cfg)),
                &headers,
                &withheld,
                false,
                &body_json,
            )
            .unwrap_err();
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body["code"], "invalid_run_label");
        }
    }

    #[tokio::test]
    async fn public_run_label_query_is_still_refused() {
        use axum::{Router, extract::FromRef, routing::post};
        use std::sync::Arc;
        use tower::ServiceExt;

        #[derive(Clone)]
        struct TestState {
            pool: PgPool,
            check: Arc<dyn crate::api::services::webhook_verification::WebhookCheck>,
            engine: Arc<dyn crate::engine::Engine>,
        }

        struct AllowCheck;
        #[async_trait::async_trait]
        impl crate::api::services::webhook_verification::WebhookCheck for AllowCheck {
            async fn check(
                &self,
                _trigger: &crate::api::dto::triggers::InvocationTrigger,
                _tenant_id: &str,
                _received: crate::api::services::webhook_verification::Received<'_>,
            ) -> Result<Vec<String>, String> {
                Ok(Vec::new())
            }
        }

        impl FromRef<TestState> for PgPool {
            fn from_ref(s: &TestState) -> Self {
                s.pool.clone()
            }
        }
        impl FromRef<TestState> for Arc<dyn crate::api::services::webhook_verification::WebhookCheck> {
            fn from_ref(s: &TestState) -> Self {
                s.check.clone()
            }
        }
        impl FromRef<TestState> for Arc<dyn crate::engine::Engine> {
            fn from_ref(s: &TestState) -> Self {
                s.engine.clone()
            }
        }

        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://postgres@localhost/unused")
            .expect("lazy pool");
        let app = Router::new()
            .route(
                "/api/runtime/events/http/{trigger_id}/{action}",
                post(capture_http_event),
            )
            .with_state(TestState {
                pool,
                check: Arc::new(AllowCheck),
                engine: crate::engine::without_runtime(),
            });

        let response = app
            .oneshot(
                axum::http::Request::post("/api/runtime/events/http/trig-1/hook?runLabel=spoofed")
                    .body(axum::body::Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["success"], false);
        assert!(
            body["error"]
                .as_str()
                .is_some_and(|e| e.contains("public endpoints do not take a run label"))
        );
    }

    #[test]
    fn resolve_trigger_permissions_validates_and_fails_closed() {
        let valid = json!({
            "app": "Shopify",
            "permissions": {
                "connections": "declared",
                "publicHttp": "none",
                "reads": "lineage"
            }
        });
        let parsed = resolve_trigger_permissions("trig-valid", Some(&valid))
            .expect("valid trigger permissions should succeed")
            .expect("narrowed permissions should be Some");
        assert!(!parsed.is_unrestricted());
        assert_eq!(
            resolve_trigger_permissions("trig-none", None).unwrap(),
            None
        );

        let invalid = json!({
            "permissions": {
                "publicHttp": { "allowHosts": ["https://bad-host/path"] }
            }
        });
        let (status, Json(body)) =
            resolve_trigger_permissions("trig-bad", Some(&invalid)).unwrap_err();
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body["success"], false);
        assert_eq!(body["error"], "INVALID_TRIGGER_PERMISSIONS");
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn email_and_application_triggers_propagate_permissions_and_fail_closed_with_zero_outbox_writes()
     {
        use axum::{Router, extract::FromRef, routing::post};
        use std::sync::Arc;
        use tower::ServiceExt;

        use crate::api::dto::triggers::{CreateInvocationTriggerRequest, TriggerType};

        #[derive(Clone)]
        struct TestState {
            pool: PgPool,
            check: Arc<dyn crate::api::services::webhook_verification::WebhookCheck>,
            engine: Arc<dyn crate::engine::Engine>,
        }

        struct AllowCheck;
        #[async_trait::async_trait]
        impl crate::api::services::webhook_verification::WebhookCheck for AllowCheck {
            async fn check(
                &self,
                _trigger: &crate::api::dto::triggers::InvocationTrigger,
                _tenant_id: &str,
                _received: crate::api::services::webhook_verification::Received<'_>,
            ) -> Result<Vec<String>, String> {
                Ok(Vec::new())
            }
        }

        impl FromRef<TestState> for PgPool {
            fn from_ref(s: &TestState) -> Self {
                s.pool.clone()
            }
        }
        impl FromRef<TestState> for Arc<dyn crate::api::services::webhook_verification::WebhookCheck> {
            fn from_ref(s: &TestState) -> Self {
                s.check.clone()
            }
        }
        impl FromRef<TestState> for Arc<dyn crate::engine::Engine> {
            fn from_ref(s: &TestState) -> Self {
                s.engine.clone()
            }
        }

        crate::config::init_for_test();
        let db = crate::test_db::server_db().await;
        let pool = db.pool.clone();
        let tenant = crate::config::try_tenant_id()
            .expect("init_for_test configures a primary tenant")
            .to_string();
        let repo = TriggerRepository::new(pool.clone());
        let engine: Arc<dyn crate::engine::Engine> =
            Arc::new(crate::engine::LocalEngine::without_runtime(pool.clone()));
        let app = Router::new()
            .route(
                "/api/runtime/events/http/{trigger_id}/{action}",
                post(capture_http_event),
            )
            .with_state(TestState {
                pool: pool.clone(),
                check: Arc::new(AllowCheck),
                engine,
            });

        let valid_email_perms = json!({
            "sender": "billing@acme.com",
            "permissions": {
                "connections": "declared",
                "publicHttp": "none",
                "reads": "lineage"
            }
        });
        let valid_app_perms = json!({
            "app": "Shopify",
            "connection_id": "conn-shopify-1",
            "event": "orders/create",
            "permissions": {
                "start": { "allow": { "tags": ["orders"] } },
                "connections": { "allow": { "ids": ["conn-shopify-1"] } },
                "publicHttp": "none"
            }
        });

        let (email_trig, app_trig) =
            runtara_store_postgres::tenant_scope::scoped(tenant.clone(), async {
                let email_trig = repo
                    .create(
                        &CreateInvocationTriggerRequest {
                            workflow_id: format!("wf-email-{}", Uuid::new_v4()),
                            trigger_type: TriggerType::Email,
                            active: true,
                            configuration: Some(valid_email_perms.clone()),
                            remote_tenant_id: None,
                            single_instance: false,
                            name: Some("Email trigger".to_string()),
                            app: None,
                            space_id: None,
                            tags: None,
                        },
                        Some(&tenant),
                        Some("user-1"),
                    )
                    .await
                    .expect("create email trigger");

                let app_trig = repo
                    .create(
                        &CreateInvocationTriggerRequest {
                            workflow_id: format!("wf-app-{}", Uuid::new_v4()),
                            trigger_type: TriggerType::Application,
                            active: true,
                            configuration: Some(valid_app_perms.clone()),
                            remote_tenant_id: None,
                            single_instance: false,
                            name: Some("App trigger".to_string()),
                            app: Some("Shopify".to_string()),
                            space_id: None,
                            tags: None,
                        },
                        Some(&tenant),
                        Some("user-1"),
                    )
                    .await
                    .expect("create app trigger");

                (email_trig, app_trig)
            })
            .await;

        for (trig, expected_perms) in [
            (&email_trig, &valid_email_perms["permissions"]),
            (&app_trig, &valid_app_perms["permissions"]),
        ] {
            let response = app
                .clone()
                .oneshot(
                    axum::http::Request::post(format!("/api/runtime/events/http/{}/hook", trig.id))
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(r#"{"hello":"world"}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            let request_id: Uuid = body["request_id"]
                .as_str()
                .expect("request_id present")
                .parse()
                .expect("valid uuid");

            let outbox_payload: Value = sqlx::query_scalar(
                "SELECT request.trigger_event \
                 FROM execution_requests AS request \
                 INNER JOIN execution_outbox AS outbox ON outbox.request_id = request.request_id \
                 WHERE request.request_id = $1",
            )
            .bind(request_id)
            .fetch_one(&pool)
            .await
            .expect("outbox row exists");
            let stored_event: TriggerEvent =
                serde_json::from_value(outbox_payload).expect("valid TriggerEvent");
            let expected_parsed: runtara_dsl::run_permissions::RunPermissions =
                serde_json::from_value(expected_perms.clone()).unwrap();
            assert_eq!(stored_event.permissions, Some(expected_parsed));
        }

        // Corrupt stored permissions directly in DB and assert fail-closed 500
        // INVALID_TRIGGER_PERMISSIONS with zero new outbox rows.
        for trig in [&email_trig, &app_trig] {
            let before_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM execution_outbox")
                .fetch_one(&pool)
                .await
                .unwrap();

            runtara_store_postgres::tenant_scope::scoped(tenant.clone(), async {
                sqlx::query(
                    "UPDATE public.invocation_trigger SET configuration = $2 WHERE id = $1",
                )
                .bind(&trig.id)
                .bind(json!({
                    "permissions": {
                        "publicHttp": { "allowHosts": ["https://bad-host/path"] }
                    }
                }))
                .execute(&pool)
                .await
                .expect("corrupt stored trigger permissions");
            })
            .await;
            // Direct SQL bypassed TriggerRepository::update, so evict the test
            // trigger from the in-process webhook cache before firing again.
            TriggerRepository::invalidate_cached(&trig.id);

            let response = app
                .clone()
                .oneshot(
                    axum::http::Request::post(format!("/api/runtime/events/http/{}/hook", trig.id))
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(r#"{"hello":"world"}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
            let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["success"], false);
            assert_eq!(body["error"], "INVALID_TRIGGER_PERMISSIONS");

            let after_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM execution_outbox")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(
                after_count, before_count,
                "invalid stored trigger permissions must write zero outbox rows"
            );
        }
    }
}

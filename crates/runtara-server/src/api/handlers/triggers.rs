/// Triggers HTTP handlers
/// Thin layer that delegates to TriggerService
use std::sync::Arc;

use axum::{
    Extension,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::api::dto::common::ApiResponse;
use crate::api::dto::triggers::*;
use crate::api::repositories::spaces::SpaceRepository;
use crate::api::repositories::triggers::TriggerRepository;
use crate::api::repositories::workflows::WorkflowRepository;
use crate::api::services::spaces::SpaceService;
use crate::api::services::triggers::{ServiceError, TriggerService};
use crate::api::services::workflows::WorkflowService;
use crate::auth::AuthContext;
use crate::engine::Engine;
use crate::middleware::tenant_auth::Source;
use crate::product_events::{EventType, ProductEvent, ProductEventSink};

fn normalize_app_key(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace(['-', ' '], "_")
}

fn app_matches_connection_dto(app_name: &str, conn: &runtara_connections::ConnectionDto) -> bool {
    let key = normalize_app_key(app_name);
    if key.is_empty() {
        return false;
    }
    if let Some(int_id) = conn.integration_id.as_deref() {
        let int_key = normalize_app_key(int_id);
        if int_key == key
            || int_key.starts_with(&format!("{key}_"))
            || key.starts_with(&format!("{int_key}_"))
        {
            return true;
        }
    }
    normalize_app_key(&conn.title) == key
}

fn resolve_app_integration_id(app_name: &str) -> String {
    let key = normalize_app_key(app_name);
    for meta in runtara_connections::registry::get_all_connection_types() {
        let id_key = normalize_app_key(meta.integration_id);
        let disp_key = normalize_app_key(meta.display_name);
        if id_key == key || disp_key == key || id_key.starts_with(&format!("{key}_")) {
            return meta.integration_id.to_string();
        }
    }
    key
}

/// A schedule start's cron expression and time zone, from its configuration; a new one that
/// has none yet runs every day at 09:00 UTC.
fn schedule_of(t: &InvocationTrigger) -> (String, String) {
    let text = |key: &str| {
        t.configuration
            .as_ref()
            .and_then(|c| c.get(key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    (
        text("expression").unwrap_or_else(|| "0 9 * * *".to_string()),
        text("timezone").unwrap_or_else(|| "UTC".to_string()),
    )
}

/// A cron expression as a person reads it: "Every day at 06:00 UTC", "Weekdays at 08:30
/// Europe/Warsaw", "Every 15 minutes". One it cannot word is shown as it is.
pub(crate) fn describe_schedule(expression: &str, timezone: &str) -> String {
    let mut fields: Vec<&str> = expression.split_whitespace().collect();
    // A six-field expression leads with seconds.
    if fields.len() == 6 && fields[0] == "0" {
        fields.remove(0);
    }
    let fallback = || format!("Cron {expression} ({timezone})");
    let [minute, hour, day, month, weekday] = fields.as_slice() else {
        return fallback();
    };
    let number = |s: &str, max: u32| s.parse::<u32>().ok().filter(|n| *n <= max);
    if *day != "*" || *month != "*" {
        return fallback();
    }
    if *hour == "*" && *weekday == "*" {
        if let Some(step) = minute.strip_prefix("*/").and_then(|n| number(n, 59)) {
            return if step == 1 {
                "Every minute".to_string()
            } else {
                format!("Every {step} minutes")
            };
        }
        if *minute == "*" {
            return "Every minute".to_string();
        }
        if number(minute, 59) == Some(0) {
            return "Every hour".to_string();
        }
        if let Some(m) = number(minute, 59) {
            return format!("Every hour at :{m:02}");
        }
        return fallback();
    }
    let (Some(m), Some(h)) = (number(minute, 59), number(hour, 23)) else {
        return fallback();
    };
    let at = format!("{h:02}:{m:02} {timezone}");
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    match *weekday {
        "*" => format!("Every day at {at}"),
        "1-5" | "MON-FRI" | "mon-fri" => format!("Weekdays at {at}"),
        "0,6" | "6,0" | "SAT,SUN" | "sat,sun" => format!("Weekends at {at}"),
        one => match number(one, 7) {
            Some(d) => format!("Every {} at {at}", DAYS[(d % 7) as usize]),
            None => fallback(),
        },
    }
}

/// The app a pending start names: an app start must say which app starts it.
fn start_app(source: &str, app: Option<&str>) -> Result<Option<String>, &'static str> {
    let app = app
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if source == "app" && app.is_none() {
        return Err("Say which app starts it.");
    }
    Ok(app)
}

fn default_pending_name(source: &str, app: Option<&str>) -> String {
    match source {
        "request" => "HTTP request start".to_string(),
        "schedule" => "Scheduled start".to_string(),
        "email" => "Email start".to_string(),
        "app" => app
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|a| format!("{a} event"))
            .unwrap_or_else(|| "App event".to_string()),
        _ => "Start trigger".to_string(),
    }
}

pub(crate) fn pending_start_from_trigger(t: &InvocationTrigger) -> PendingStart {
    let source = t
        .start_source
        .clone()
        .unwrap_or_else(|| match t.trigger_type {
            TriggerType::Http => "request".to_string(),
            TriggerType::Cron => "schedule".to_string(),
            TriggerType::Email => "email".to_string(),
            TriggerType::Application => "app".to_string(),
        });
    let status = match t.sample_status.as_deref() {
        None | Some("waiting") => "listening".to_string(),
        Some(other) => other.to_string(),
    };
    let name = t
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| default_pending_name(&source, t.app.as_deref()));

    let (heading, value, value_action, waiting_line, secondary_action) = match source.as_str() {
        "request" => (
            "Send a request to this URL".to_string(),
            crate::api::services::spaces::request_start_address(
                t.tenant_id.as_deref().unwrap_or_default(),
                &t.id,
            ),
            Some("copy".to_string()),
            if status == "received" {
                "Sample request received".to_string()
            } else {
                "Waiting for a request to arrive…".to_string()
            },
            if status == "received" {
                None
            } else {
                Some("Send sample".to_string())
            },
        ),
        "schedule" => (
            "Runs on a schedule".to_string(),
            {
                let (expression, timezone) = schedule_of(t);
                describe_schedule(&expression, &timezone)
            },
            Some("edit".to_string()),
            if status == "received" {
                "Sample schedule payload ready".to_string()
            } else {
                "Send a sample event to preview what runs".to_string()
            },
            if status == "received" {
                None
            } else {
                Some("Send sample".to_string())
            },
        ),
        "email" => (
            "Send an email to this address".to_string(),
            format!("start+{}@inbound.runtara.local", &t.id[..8.min(t.id.len())]),
            Some("copy".to_string()),
            if status == "received" {
                "Sample email received".to_string()
            } else {
                "Waiting for an email to arrive…".to_string()
            },
            if status == "received" {
                None
            } else {
                Some("Send sample".to_string())
            },
        ),
        _ => {
            let app_label = t.app.as_deref().unwrap_or("App");
            (
                format!("Listen for events from {app_label}"),
                app_label.to_string(),
                Some("connect".to_string()),
                if status == "received" {
                    format!("Sample event from {app_label} received")
                } else {
                    format!("Waiting for an event from {app_label}…")
                },
                if status == "received" {
                    None
                } else {
                    Some("Send sample".to_string())
                },
            )
        }
    };

    let configuration = if t.trigger_type == TriggerType::Cron || source == "schedule" {
        let (expression, timezone) = schedule_of(t);
        Some(json!({
            "expression": expression,
            "timezone": timezone,
        }))
    } else {
        None
    };

    PendingStart {
        id: t.id.clone(),
        space_id: t.space_id.clone().unwrap_or_default(),
        tags: t.tags.clone(),
        source,
        name,
        app: t.app.clone(),
        suggestion_id: t.suggestion_id.clone(),
        status,
        payload: t.sample_payload.clone(),
        received_via: t.received_via.clone(),
        heading,
        value,
        value_action,
        waiting_line,
        secondary_action,
        configuration,
        created_at: t.created_at,
        updated_at: t.updated_at,
    }
}

async fn ensure_app_stub_connection(
    connections: &runtara_connections::ConnectionsFacade,
    tenant_id: &str,
    app_name: &str,
    space_id: Option<String>,
    tags: Vec<String>,
) {
    let existing = connections
        .list_connections(tenant_id, None, None)
        .await
        .unwrap_or_default();
    let integration_id = resolve_app_integration_id(app_name);
    if existing.iter().any(|c| {
        let same_space = match space_id.as_deref() {
            Some(sid) => c.space_id.as_deref() == Some(sid),
            None => true,
        };
        same_space
            && (c.integration_id.as_deref() == Some(integration_id.as_str())
                || app_matches_connection_dto(app_name, c))
    }) {
        return;
    }
    if let Err(err) = connections
        .create_pending_confirmation_stub(tenant_id, &integration_id, app_name, space_id, tags)
        .await
    {
        tracing::warn!(tenant = %tenant_id, app = %app_name, ?err, "failed to create pending confirmation stub connection");
    }
}

/// The trigger as it is answered: request and email starts carry their inbound address.
fn addressed(mut trigger: InvocationTrigger) -> InvocationTrigger {
    match trigger.trigger_type {
        TriggerType::Http => {
            trigger.address = Some(crate::api::services::spaces::request_start_address(
                trigger.tenant_id.as_deref().unwrap_or_default(),
                &trigger.id,
            ));
        }
        TriggerType::Email => {
            trigger.address = Some(format!(
                "start+{}@inbound.runtara.local",
                &trigger.id[..8.min(trigger.id.len())]
            ));
        }
        _ => {}
    }
    trigger
}

/// Create a new invocation trigger
#[utoipa::path(
    post,
    path = "/api/runtime/triggers",
    request_body = CreateInvocationTriggerBody,
    responses(
        (status = 201, description = "Trigger created successfully", body = ApiResponse<CreateInvocationTriggerResult>),
        (status = 400, description = "Validation error"),
        (status = 401, description = "Unauthorized"),
        (status = 500, description = "Internal server error")
    ),
    tag = "Invocation Triggers"
)]
#[allow(clippy::too_many_arguments)]
pub async fn create_invocation_trigger(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    crate::middleware::tenant_auth::CallerId(user_id): crate::middleware::tenant_auth::CallerId,
    State(pool): State<PgPool>,
    State(connections): State<Arc<runtara_connections::ConnectionsFacade>>,
    State(engine): State<Arc<dyn Engine>>,
    State(events): State<ProductEventSink>,
    Extension(ctx): Extension<AuthContext>,
    Source(source): Source,
    Json(raw_body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)> {
    if raw_body.get("workflow_id").is_some() {
        let mut request: CreateInvocationTriggerRequest = serde_json::from_value(raw_body)
            .map_err(|err| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "success": false,
                        "error": "invalid_request",
                        "code": "invalid_request",
                        "message": format!("Invalid trigger request: {err}"),
                        "data": Value::Null
                    })),
                )
            })?;
        // Resolve explicit Space/tags if provided, otherwise inherit the target workflow's placement
        // so triggers (and any APPLICATION stub connections they create) live in the workflow's Space.
        let space_service = crate::api::services::spaces::SpaceService::new(
            crate::api::repositories::spaces::SpaceRepository::new(pool.clone()),
        );
        let (wf_space, wf_tags) = space_service
            .workflow_placement(&tenant_id, &request.workflow_id)
            .await;
        if request.space_id.is_some() || request.tags.is_some() {
            let (validated_space, validated_tags) = space_service
                .validate_space_and_tags(
                    &tenant_id,
                    request.space_id.as_deref(),
                    request.tags.as_deref(),
                    false,
                )
                .await
                .map_err(|err| err.into_http_response())?;
            request.space_id = validated_space.or(wf_space);
            request.tags = if request.tags.is_some() {
                Some(validated_tags)
            } else {
                Some(wf_tags)
            };
        } else {
            request.space_id = wf_space;
            request.tags = Some(wf_tags);
        }
        let repository = Arc::new(TriggerRepository::new(pool.clone()));
        let service = TriggerService::new(repository);

        return match service
            .create_trigger(request, Some(&tenant_id), &user_id)
            .await
        {
            Ok(trigger) => {
                events.emit(
                    ProductEvent::from_auth(EventType::TriggerCreated, &ctx)
                        .resource(trigger.id.as_str(), "trigger")
                        .properties(json!({"trigger_type": &trigger.trigger_type}))
                        .source(source),
                );
                keep_webhook_checks_current(&pool, &connections, &tenant_id).await;
                if trigger.trigger_type == TriggerType::Application
                    && let Some(app_name) = trigger
                        .app
                        .as_deref()
                        .or_else(|| {
                            trigger
                                .configuration
                                .as_ref()
                                .and_then(|c| c.get("app"))
                                .and_then(Value::as_str)
                        })
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                {
                    ensure_app_stub_connection(
                        &connections,
                        &tenant_id,
                        app_name,
                        trigger.space_id.clone(),
                        trigger.tags.clone(),
                    )
                    .await;
                }
                if let (Some(wf_id), Some(bus)) =
                    (trigger.workflow_id.as_deref(), engine.live_bus())
                {
                    crate::api::services::live_events::publish_workflow_changed(
                        &pool,
                        engine.as_ref(),
                        bus.as_ref(),
                        &tenant_id,
                        wf_id,
                        None,
                        &[],
                    )
                    .await;
                }

                let response = ApiResponse::success_with_message(
                    "Trigger created successfully",
                    addressed(trigger),
                );
                Ok((
                    StatusCode::CREATED,
                    Json(serde_json::to_value(response).unwrap()),
                ))
            }
            Err(ServiceError::ValidationError(msg)) => {
                let error_response = json!({
                    "success": false,
                    "error": "validation_error",
                    "code": "validation_error",
                    "message": msg,
                    "data": Value::Null
                });
                Err((StatusCode::BAD_REQUEST, Json(error_response)))
            }
            Err(e) => {
                eprintln!("Failed to create trigger: {:?}", e);
                let error_response = json!({
                    "success": false,
                    "error": "internal_error",
                    "code": "internal_error",
                    "message": format!("Failed to create trigger: {}", e),
                    "data": Value::Null
                });
                Err((StatusCode::INTERNAL_SERVER_ERROR, Json(error_response)))
            }
        };
    }

    let issue: IssueStartRequest = serde_json::from_value(raw_body).map_err(|err| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "success": false,
                "error": "invalid_request",
                "code": "invalid_request",
                "message": format!("Invalid start trigger request: {err}"),
                "data": Value::Null
            })),
        )
    })?;

    let (trigger_type, default_cfg) = match issue.source.as_str() {
        "request" => (TriggerType::Http, None),
        "schedule" => (
            TriggerType::Cron,
            Some(json!({ "expression": "0 9 * * *", "timezone": "UTC" })),
        ),
        "email" => (TriggerType::Email, None),
        "app" => (TriggerType::Application, None),
        other => {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({
                    "success": false,
                    "error": "invalid_source",
                    "code": "invalid_source",
                    "message": format!("Unknown trigger source '{other}'"),
                    "data": Value::Null
                })),
            ));
        }
    };

    let resolved_app = start_app(&issue.source, issue.app.as_deref()).map_err(|message| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "success": false,
                "error": "validation_error",
                "code": "validation_error",
                "message": message,
                "data": Value::Null
            })),
        )
    })?;

    let space_service = SpaceService::new(SpaceRepository::new(pool.clone()));
    let (resolved_space, resolved_tags) = space_service
        .validate_space_and_tags(
            &tenant_id,
            issue.space_id.as_deref(),
            issue.tags.as_deref(),
            true,
        )
        .await
        .map_err(|err| err.into_http_response())?;
    let space_id = resolved_space.unwrap_or_default();

    let repository = TriggerRepository::new(pool.clone());
    let trigger = repository
        .create_pending(
            &tenant_id,
            Some(&user_id),
            &trigger_type,
            default_cfg.as_ref(),
            &space_id,
            &resolved_tags,
            issue.name.as_deref(),
            resolved_app.as_deref(),
            &issue.source,
            issue.suggestion_id.as_deref(),
        )
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "success": false,
                    "error": "internal_error",
                    "code": "internal_error",
                    "message": format!("Failed to create trigger: {e}"),
                    "data": Value::Null
                })),
            )
        })?;

    if issue.source == "app"
        && let Some(app_name) = resolved_app.as_deref()
    {
        ensure_app_stub_connection(
            &connections,
            &tenant_id,
            app_name,
            Some(space_id.clone()),
            resolved_tags.clone(),
        )
        .await;
    }

    events.emit(
        ProductEvent::from_auth(EventType::TriggerCreated, &ctx)
            .resource(trigger.id.as_str(), "trigger")
            .properties(json!({"trigger_type": &trigger.trigger_type, "source": &issue.source}))
            .source(source),
    );

    let pending = pending_start_from_trigger(&trigger);
    let response = ApiResponse::success_with_message("Trigger created successfully", pending);
    Ok((
        StatusCode::CREATED,
        Json(serde_json::to_value(response).unwrap()),
    ))
}

/// List all invocation triggers
#[utoipa::path(
    get,
    path = "/api/runtime/triggers",
    responses(
        (status = 200, description = "List of invocation triggers", body = ApiResponse<Vec<InvocationTrigger>>),
        (status = 401, description = "Unauthorized"),
        (status = 500, description = "Internal server error")
    ),
    tag = "Invocation Triggers"
)]
pub async fn list_invocation_triggers(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)> {
    let repository = Arc::new(TriggerRepository::new(pool));
    let service = TriggerService::new(repository);

    match service.list_triggers(Some(&tenant_id)).await {
        Ok(triggers) => {
            let triggers: Vec<InvocationTrigger> = triggers.into_iter().map(addressed).collect();
            let response = ApiResponse::success(triggers);
            Ok((
                StatusCode::OK,
                Json(serde_json::to_value(response).unwrap()),
            ))
        }
        Err(e) => {
            eprintln!("Failed to list triggers: {:?}", e);
            let error_response = json!({
                "success": false,
                "error": "internal_error",
                "code": "internal_error",
                "message": format!("Failed to list triggers: {}", e),
                "data": Value::Null
            });
            Err((StatusCode::INTERNAL_SERVER_ERROR, Json(error_response)))
        }
    }
}

/// Get a single invocation trigger by ID
#[utoipa::path(
    get,
    path = "/api/runtime/triggers/{id}",
    params(
        ("id" = String, Path, description = "Invocation trigger ID")
    ),
    responses(
        (status = 200, description = "Invocation trigger found", body = ApiResponse<InvocationTrigger>),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Invocation trigger not found"),
        (status = 500, description = "Internal server error")
    ),
    tag = "Invocation Triggers"
)]
pub async fn get_invocation_trigger(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)> {
    let repository = Arc::new(TriggerRepository::new(pool));
    let service = TriggerService::new(repository);

    match service.get_trigger(&id, Some(&tenant_id)).await {
        Ok(Some(trigger)) => {
            let response = if trigger.workflow_id.is_none() {
                serde_json::to_value(ApiResponse::success(pending_start_from_trigger(&trigger)))
                    .unwrap()
            } else {
                serde_json::to_value(ApiResponse::success(addressed(trigger))).unwrap()
            };
            Ok((StatusCode::OK, Json(response)))
        }
        Ok(None) => {
            let error_response = json!({
                "success": false,
                "error": "not_found",
                "code": "not_found",
                "message": "Trigger not found",
                "data": Value::Null
            });
            Err((StatusCode::NOT_FOUND, Json(error_response)))
        }
        Err(e) => {
            eprintln!("Failed to get trigger: {:?}", e);
            let error_response = json!({
                "success": false,
                "error": "internal_error",
                "code": "internal_error",
                "message": format!("Failed to get trigger: {}", e),
                "data": Value::Null
            });
            Err((StatusCode::INTERNAL_SERVER_ERROR, Json(error_response)))
        }
    }
}

/// Update an invocation trigger by ID
#[utoipa::path(
    put,
    path = "/api/runtime/triggers/{id}",
    params(
        ("id" = String, Path, description = "Invocation trigger ID")
    ),
    request_body = UpdateInvocationTriggerRequest,
    responses(
        (status = 200, description = "Trigger updated successfully", body = ApiResponse<InvocationTrigger>),
        (status = 400, description = "Validation error"),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Invocation trigger not found"),
        (status = 500, description = "Internal server error")
    ),
    tag = "Invocation Triggers"
)]
#[allow(clippy::too_many_arguments)]
pub async fn update_invocation_trigger(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    crate::middleware::tenant_auth::Caller { user_id, role }: crate::middleware::tenant_auth::Caller,
    State(pool): State<PgPool>,
    State(connections): State<Arc<runtara_connections::ConnectionsFacade>>,
    State(engine): State<Arc<dyn Engine>>,
    Path(id): Path<String>,
    Json(request): Json<UpdateInvocationTriggerRequest>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)> {
    let repository = Arc::new(TriggerRepository::new(pool.clone()));

    // Own-scoped authorization: a Member may update only triggers they created.
    let owner = repository.owner(&id).await.ok().flatten();
    if let Err(denial) = crate::middleware::authorization::require_ownership(
        &tenant_id,
        role,
        crate::authz::Permission::TriggerUpdate,
        owner.as_deref(),
        &user_id,
    ) {
        return Err((StatusCode::FORBIDDEN, Json(denial.json_body())));
    }

    let mut request = request;
    if request.space_id.is_some() || request.tags.is_some() {
        let space_service = crate::api::services::spaces::SpaceService::new(
            crate::api::repositories::spaces::SpaceRepository::new(pool.clone()),
        );
        let (validated_space, validated_tags) = space_service
            .validate_space_and_tags(
                &tenant_id,
                request.space_id.as_deref(),
                request.tags.as_deref(),
                false,
            )
            .await
            .map_err(|err| err.into_http_response())?;
        request.space_id = validated_space;
        if request.tags.is_some() {
            request.tags = Some(validated_tags);
        }
    }

    let service = TriggerService::new(repository);

    match service.update_trigger(&id, request, Some(&tenant_id)).await {
        Ok(Some(trigger)) => {
            keep_webhook_checks_current(&pool, &connections, &tenant_id).await;
            if let (Some(wf_id), Some(bus)) = (trigger.workflow_id.as_deref(), engine.live_bus()) {
                crate::api::services::live_events::publish_workflow_changed(
                    &pool,
                    engine.as_ref(),
                    bus.as_ref(),
                    &tenant_id,
                    wf_id,
                    None,
                    &[],
                )
                .await;
            }
            let response = if trigger.workflow_id.is_none() {
                serde_json::to_value(ApiResponse::success_with_message(
                    "Trigger updated successfully",
                    pending_start_from_trigger(&trigger),
                ))
                .unwrap()
            } else {
                serde_json::to_value(ApiResponse::success_with_message(
                    "Trigger updated successfully",
                    addressed(trigger),
                ))
                .unwrap()
            };
            Ok((StatusCode::OK, Json(response)))
        }
        Ok(None) => {
            let error_response = json!({
                "success": false,
                "error": "not_found",
                "code": "not_found",
                "message": "Trigger not found",
                "data": Value::Null
            });
            Err((StatusCode::NOT_FOUND, Json(error_response)))
        }
        Err(ServiceError::ValidationError(msg)) => {
            let error_response = json!({
                "success": false,
                "error": "validation_error",
                "code": "validation_error",
                "message": msg,
                "data": Value::Null
            });
            Err((StatusCode::BAD_REQUEST, Json(error_response)))
        }
        Err(e) => {
            eprintln!("Failed to update trigger: {:?}", e);
            let error_response = json!({
                "success": false,
                "error": "internal_error",
                "code": "internal_error",
                "message": format!("Failed to update trigger: {}", e),
                "data": Value::Null
            });
            Err((StatusCode::INTERNAL_SERVER_ERROR, Json(error_response)))
        }
    }
}

/// Give a request start a new address (`POST /api/runtime/triggers/{id}/address`).
///
/// The address is the trigger's id, so the start gets a new id; the old
/// address stops working at once. Its settings, workflow and webhook check
/// stay as they were. Runs it started before keep naming the old id.
#[utoipa::path(
    post,
    path = "/api/runtime/triggers/{id}/address",
    params(
        ("id" = String, Path, description = "Invocation trigger ID")
    ),
    responses(
        (status = 200, description = "The start, under its new id and address", body = ApiResponse<InvocationTrigger>),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "No request start with this ID"),
        (status = 500, description = "Internal server error")
    ),
    tag = "Invocation Triggers"
)]
pub async fn replace_trigger_address(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    crate::middleware::tenant_auth::Caller { user_id, role }: crate::middleware::tenant_auth::Caller,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)> {
    let repository = TriggerRepository::new(pool.clone());

    // Own-scoped, as an update is: a Member may change only triggers they created.
    let owner = repository.owner(&id).await.ok().flatten();
    if let Err(denial) = crate::middleware::authorization::require_ownership(
        &tenant_id,
        role,
        crate::authz::Permission::TriggerUpdate,
        owner.as_deref(),
        &user_id,
    ) {
        return Err((StatusCode::FORBIDDEN, Json(denial.json_body())));
    }

    match repository.replace_id(&id, &tenant_id).await {
        Ok(Some(trigger)) => {
            if let (Some(wf_id), Some(bus)) = (trigger.workflow_id.as_deref(), engine.live_bus()) {
                crate::api::services::live_events::publish_workflow_changed(
                    &pool,
                    engine.as_ref(),
                    bus.as_ref(),
                    &tenant_id,
                    wf_id,
                    None,
                    &[],
                )
                .await;
            }
            let response = ApiResponse::success_with_message(
                "The start has a new address",
                addressed(trigger),
            );
            Ok((
                StatusCode::OK,
                Json(serde_json::to_value(response).unwrap()),
            ))
        }
        Ok(None) => Err((
            StatusCode::NOT_FOUND,
            Json(json!({
                "success": false,
                "error": "not_found",
                "code": "not_found",
                "message": "No request start with this ID",
                "data": Value::Null
            })),
        )),
        Err(e) => {
            tracing::error!(error = %e, "failed to give a trigger a new address");
            Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "success": false,
                    "error": "internal_error",
                    "code": "internal_error",
                    "message": "The start could not be given a new address",
                    "data": Value::Null
                })),
            ))
        }
    }
}

/// Delete an invocation trigger by ID
#[utoipa::path(
    delete,
    path = "/api/runtime/triggers/{id}",
    params(
        ("id" = String, Path, description = "Invocation trigger ID")
    ),
    responses(
        (status = 204, description = "Trigger deleted successfully"),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Invocation trigger not found"),
        (status = 500, description = "Internal server error")
    ),
    tag = "Invocation Triggers"
)]
#[allow(clippy::too_many_arguments)]
pub async fn delete_invocation_trigger(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    crate::middleware::tenant_auth::Caller { user_id, role }: crate::middleware::tenant_auth::Caller,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    Path(id): Path<String>,
) -> Result<Response, (StatusCode, Json<Value>)> {
    let repository = Arc::new(TriggerRepository::new(pool.clone()));

    // Own-scoped authorization: a Member may delete only triggers they created.
    let owner = repository.owner(&id).await.ok().flatten();
    if let Err(denial) = crate::middleware::authorization::require_ownership(
        &tenant_id,
        role,
        crate::authz::Permission::TriggerDelete,
        owner.as_deref(),
        &user_id,
    ) {
        return Err((StatusCode::FORBIDDEN, Json(denial.json_body())));
    }

    let attached_wf_id = repository
        .get_by_id(&id, Some(&tenant_id))
        .await
        .ok()
        .flatten()
        .and_then(|t| t.workflow_id);
    let service = TriggerService::new(repository);

    match service.delete_trigger(&id, Some(&tenant_id)).await {
        Ok(true) => {
            if let (Some(wf_id), Some(bus)) = (attached_wf_id.as_deref(), engine.live_bus()) {
                crate::api::services::live_events::publish_workflow_changed(
                    &pool,
                    engine.as_ref(),
                    bus.as_ref(),
                    &tenant_id,
                    wf_id,
                    None,
                    &[],
                )
                .await;
            }
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        Ok(false) => {
            let error_response = json!({
                "success": false,
                "error": "not_found",
                "code": "not_found",
                "message": "Trigger not found",
                "data": Value::Null
            });
            Err((StatusCode::NOT_FOUND, Json(error_response)))
        }
        Err(e) => {
            eprintln!("Failed to delete trigger: {:?}", e);
            let error_response = json!({
                "success": false,
                "error": "internal_error",
                "code": "internal_error",
                "message": format!("Failed to delete trigger: {}", e),
                "data": Value::Null
            });
            Err((StatusCode::INTERNAL_SERVER_ERROR, Json(error_response)))
        }
    }
}

/// Send a synthetic sample event for a pending trigger (`POST /api/runtime/triggers/{id}/sample`).
#[utoipa::path(
    post,
    path = "/api/runtime/triggers/{id}/sample",
    params(
        ("id" = String, Path, description = "Invocation trigger ID")
    ),
    responses(
        (status = 202, description = "Sample event recorded", body = ApiResponse<PendingStart>),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Invocation trigger not found"),
        (status = 500, description = "Internal server error")
    ),
    tag = "Invocation Triggers"
)]
pub async fn sample_invocation_trigger(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)> {
    let repository = TriggerRepository::new(pool);
    let Some(existing) = repository
        .get_by_id(&id, Some(&tenant_id))
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "success": false,
                    "error": "internal_error",
                    "code": "internal_error",
                    "message": e.to_string(),
                })),
            )
        })?
    else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({
                "success": false,
                "error": "not_found",
                "code": "not_found",
                "message": "Trigger not found"
            })),
        ));
    };

    let source = existing
        .start_source
        .as_deref()
        .unwrap_or(match existing.trigger_type {
            TriggerType::Http => "request",
            TriggerType::Cron => "schedule",
            TriggerType::Email => "email",
            TriggerType::Application => "app",
        });
    let payload = match source {
        "schedule" => {
            let (expression, timezone) = schedule_of(&existing);
            json!({
                "scheduledAt": chrono::Utc::now().to_rfc3339(),
                "cron": expression,
                "timezone": timezone,
            })
        }
        "email" => json!({
            "from": "customer@example.com",
            "to": format!("start+{}@inbound.runtara.local", &existing.id[..8.min(existing.id.len())]),
            "subject": "Sample inbound message",
            "text": "Sample email body",
        }),
        "app" => {
            let app_name = existing.app.as_deref().unwrap_or("App");
            json!({
                "app": app_name,
                "event": "sample.event",
                "data": {
                    "id": format!("evt_{}", &existing.id[..8.min(existing.id.len())]),
                    "createdAt": chrono::Utc::now().to_rfc3339(),
                }
            })
        }
        _ => json!({
            "method": "POST",
            "path": "/run",
            "headers": {
                "content-type": "application/json"
            },
            "body": {
                "event": "sample.request",
                "id": format!("req_{}", &existing.id[..8.min(existing.id.len())]),
            }
        }),
    };

    let updated = repository
        .record_sample(&id, &tenant_id, &payload, "sample")
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "success": false,
                    "error": "internal_error",
                    "code": "internal_error",
                    "message": e.to_string(),
                })),
            )
        })?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "success": false,
                    "error": "not_found",
                    "code": "not_found",
                    "message": "Trigger not found"
                })),
            )
        })?;

    let pending = pending_start_from_trigger(&updated);
    if let Some(bus) = engine.live_bus() {
        crate::api::services::live_events::publish_start_received(
            bus.as_ref(),
            &tenant_id,
            pending.clone(),
        )
        .await;
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::to_value(ApiResponse::success(pending)).unwrap()),
    ))
}

/// Create a workflow from a received start trigger (`POST /api/runtime/triggers/{id}/workflow`).
#[utoipa::path(
    post,
    path = "/api/runtime/triggers/{id}/workflow",
    params(
        ("id" = String, Path, description = "Invocation trigger ID")
    ),
    request_body = CreateWorkflowFromTriggerRequest,
    responses(
        (status = 201, description = "Workflow created from trigger", body = ApiResponse<WorkflowFromTriggerResponse>),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Invocation trigger not found"),
        (status = 409, description = "Trigger has not received an event yet or is already attached"),
        (status = 500, description = "Internal server error")
    ),
    tag = "Invocation Triggers"
)]
#[allow(clippy::too_many_arguments)]
pub async fn create_workflow_from_trigger(
    crate::middleware::tenant_auth::OrgId(tenant_id): crate::middleware::tenant_auth::OrgId,
    crate::middleware::tenant_auth::CallerId(user_id): crate::middleware::tenant_auth::CallerId,
    State(pool): State<PgPool>,
    State(connections): State<Arc<runtara_connections::ConnectionsFacade>>,
    State(engine): State<Arc<dyn Engine>>,
    State(agent_catalog): State<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
    State(events): State<ProductEventSink>,
    Extension(ctx): Extension<AuthContext>,
    Source(source): Source,
    Path(id): Path<String>,
    Json(req): Json<CreateWorkflowFromTriggerRequest>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)> {
    let trigger_repo = TriggerRepository::new(pool.clone());
    let Some(trigger) = trigger_repo
        .get_by_id(&id, Some(&tenant_id))
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "success": false,
                    "error": "internal_error",
                    "code": "internal_error",
                    "message": e.to_string(),
                })),
            )
        })?
    else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({
                "success": false,
                "error": "not_found",
                "code": "not_found",
                "message": "Trigger not found"
            })),
        ));
    };

    if trigger.sample_status.as_deref() != Some("received") {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({
                "success": false,
                "error": "not_received",
                "code": "not_received",
                "message": "Trigger has not received a sample or event yet"
            })),
        ));
    }
    if trigger.workflow_id.is_some() {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({
                "success": false,
                "error": "already_attached",
                "code": "already_attached",
                "message": "Trigger is already attached to a workflow"
            })),
        ));
    }

    let space_service = SpaceService::new(SpaceRepository::new(pool.clone()));
    let (resolved_space, resolved_tags) = space_service
        .validate_space_and_tags(
            &tenant_id,
            trigger.space_id.as_deref(),
            Some(&trigger.tags),
            true,
        )
        .await
        .map_err(|err| err.into_http_response())?;

    let wf_name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            trigger
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| match trigger.app.as_deref() {
            Some(app) if !app.trim().is_empty() => format!("{app} workflow"),
            _ => "Untitled workflow".to_string(),
        });

    let suggestion_id = req
        .suggestion_id
        .as_deref()
        .or(trigger.suggestion_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let starter_lisp = suggestion_id
        .and_then(|sid| crate::api::services::starter_templates::starter_lisp_for(sid, &wf_name));

    let wf_repo = Arc::new(WorkflowRepository::new(pool.clone()));
    let wf_service = WorkflowService::new(wf_repo, engine.clone(), agent_catalog);
    let workflow_dto = wf_service
        .create_workflow(
            &tenant_id,
            wf_name,
            String::new(),
            None,
            &user_id,
            None,
            resolved_space.clone(),
            resolved_tags.clone(),
            starter_lisp,
            None,
        )
        .await
        .map_err(|err| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "success": false,
                    "error": "workflow_create_failed",
                    "code": "workflow_create_failed",
                    "message": err.to_string(),
                })),
            )
        })?;

    let sample_run_id = uuid::Uuid::new_v4().to_string();
    let sample_run_at = chrono::Utc::now().to_rfc3339();
    trigger_repo
        .attach_workflow(
            &id,
            &tenant_id,
            &workflow_dto.id,
            &sample_run_id,
            &sample_run_at,
            trigger.sample_payload.as_ref(),
        )
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "success": false,
                    "error": "internal_error",
                    "code": "internal_error",
                    "message": e.to_string(),
                })),
            )
        })?;

    if trigger.start_source.as_deref() == Some("app")
        && let Some(app_name) = trigger.app.as_deref()
    {
        ensure_app_stub_connection(
            &connections,
            &tenant_id,
            app_name,
            resolved_space.clone(),
            resolved_tags.clone(),
        )
        .await;
    }

    events.emit(
        ProductEvent::from_auth(EventType::WorkflowCreated, &ctx)
            .resource(workflow_dto.id.as_str(), "workflow")
            .source(source),
    );
    events.emit(
        ProductEvent::from_auth(EventType::WorkflowVersionRegistered, &ctx)
            .resource(workflow_dto.id.as_str(), "workflow")
            .properties(json!({ "version": workflow_dto.last_version_number }))
            .source(source),
    );

    let workflow_summary = match space_service
        .get_workflow_summary(&tenant_id, engine.as_ref(), &workflow_dto.id)
        .await
    {
        Ok(Some(summary)) => summary,
        _ => crate::api::dto::spaces::WorkflowSummary {
            id: workflow_dto.id.clone(),
            name: workflow_dto.name.clone(),
            slug: workflow_dto.slug.clone(),
            published_agent: workflow_dto.published_agent.clone(),
            space_id: resolved_space.unwrap_or_default(),
            space_path: String::new(),
            tags: resolved_tags,
            shares: Vec::new(),
            owner: None,
            start: None,
            step_count: 0,
            needs_connection: None,
            samples_received: 1,
            last_run: None,
            latest_failed_run_id: None,
            status: crate::api::dto::spaces::StatusLabel {
                tone: crate::api::dto::spaces::Tone::Muted,
                text: "No steps yet".to_string(),
            },
            needs_attention: false,
            runs_today: 0,
            updated: chrono::Utc::now(),
        },
    };

    let editor_url = format!("/workflows/{}", workflow_dto.id);
    let _open = req.open;
    if let Some(bus) = engine.live_bus() {
        crate::api::services::live_events::publish_workflow_changed(
            &pool,
            engine.as_ref(),
            bus.as_ref(),
            &tenant_id,
            &workflow_dto.id,
            None,
            &[],
        )
        .await;
        // The sample is no run: it is published, listed and counted as none.
    }
    let resp = WorkflowFromTriggerResponse {
        workflow: workflow_summary,
        run_id: sample_run_id,
        editor_url,
    };
    Ok((
        StatusCode::CREATED,
        Json(serde_json::to_value(ApiResponse::success(resp)).unwrap()),
    ))
}
/// Writes what checking the tenant's triggers' webhooks needs, now that one
/// was saved: so a trigger bound to a connection is checked by whatever
/// receives its webhooks at once, not after the engine's next pass.
async fn keep_webhook_checks_current(
    pool: &PgPool,
    connections: &runtara_connections::ConnectionsFacade,
    tenant_id: &str,
) {
    if let Err(error) = crate::api::services::webhook_verification::keep_material_current(
        pool,
        connections,
        tenant_id,
    )
    .await
    {
        tracing::warn!(tenant_id, %error, "What checks a trigger's webhook was not written");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_trigger(
        trigger_type: TriggerType,
        start_source: Option<&str>,
        app: Option<&str>,
        sample_status: Option<&str>,
        received_via: Option<&str>,
    ) -> InvocationTrigger {
        let now = chrono::Utc::now();
        InvocationTrigger {
            id: "trig_test_01".to_string(),
            workflow_id: None,
            created_by: None,
            tenant_id: Some("acme".to_string()),
            trigger_type,
            active: true,
            configuration: Some(json!({})),
            last_run: None,
            created_at: now,
            updated_at: now,
            remote_tenant_id: None,
            single_instance: false,
            space_id: Some("top".to_string()),
            tags: vec![],
            name: None,
            app: app.map(str::to_owned),
            start_source: start_source.map(str::to_owned),
            sample_status: sample_status.map(str::to_owned),
            sample_payload: sample_status.map(|_| json!({"ok": true})),
            received_via: received_via.map(str::to_owned),
            suggestion_id: None,
            address: None,
        }
    }

    #[test]
    fn an_app_start_says_which_app() {
        assert_eq!(start_app("app", None), Err("Say which app starts it."));
        assert_eq!(
            start_app("app", Some("  ")),
            Err("Say which app starts it.")
        );
        assert_eq!(
            start_app("app", Some(" Acme ERP ")),
            Ok(Some("Acme ERP".to_string()))
        );
        assert_eq!(start_app("request", None), Ok(None));
    }

    #[test]
    fn a_schedule_is_worded_from_its_expression() {
        assert_eq!(
            describe_schedule("0 6 * * *", "UTC"),
            "Every day at 06:00 UTC"
        );
        assert_eq!(
            describe_schedule("30 8 * * 1-5", "Europe/Warsaw"),
            "Weekdays at 08:30 Europe/Warsaw"
        );
        assert_eq!(
            describe_schedule("0 9 * * 1", "UTC"),
            "Every Monday at 09:00 UTC"
        );
        assert_eq!(
            describe_schedule("0 0 7 * * *", "UTC"),
            "Every day at 07:00 UTC"
        );
        assert_eq!(describe_schedule("*/15 * * * *", "UTC"), "Every 15 minutes");
        assert_eq!(describe_schedule("0 * * * *", "UTC"), "Every hour");
        assert_eq!(
            describe_schedule("0 9 1 * *", "UTC"),
            "Cron 0 9 1 * * (UTC)"
        );
    }

    #[test]
    fn a_request_start_is_answered_with_its_address_and_no_other_kind_is() {
        let request = addressed(sample_trigger(TriggerType::Http, None, None, None, None));
        let address = request
            .address
            .as_deref()
            .expect("a request start has an address");
        assert!(address.starts_with("http"), "{address}");
        assert!(
            address.ends_with("/api/runtime/acme/events/http/trig_test_01/run"),
            "{address}"
        );
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(json["address"], address);

        let email = addressed(sample_trigger(TriggerType::Email, None, None, None, None));
        let email_addr = email
            .address
            .as_deref()
            .expect("an email start has an inbound address");
        assert!(email_addr.contains('@'), "{email_addr}");
        let email_json = serde_json::to_value(&email).unwrap();
        assert_eq!(email_json["address"], email_addr);

        for kind in [TriggerType::Cron, TriggerType::Application] {
            let other = addressed(sample_trigger(kind.clone(), None, None, None, None));
            assert!(other.address.is_none(), "{kind:?}");
            let json = serde_json::to_value(&other).unwrap();
            assert!(json.get("address").is_none(), "{kind:?}: {json}");
        }
    }

    #[test]
    fn pending_start_shapes_request_schedule_email_and_app_variants() {
        let req_pending = pending_start_from_trigger(&sample_trigger(
            TriggerType::Http,
            Some("request"),
            None,
            Some("listening"),
            None,
        ));
        assert_eq!(req_pending.status, "listening");
        assert_eq!(req_pending.value_action.as_deref(), Some("copy"));
        assert!(
            req_pending.value.starts_with("http"),
            "{}",
            req_pending.value
        );
        assert!(
            req_pending
                .value
                .ends_with("/api/runtime/acme/events/http/trig_test_01/run")
        );
        assert!(req_pending.secondary_action.is_some());

        // Legacy "waiting" or None must normalize to "listening".
        let legacy_waiting = pending_start_from_trigger(&sample_trigger(
            TriggerType::Http,
            Some("request"),
            None,
            Some("waiting"),
            None,
        ));
        assert_eq!(legacy_waiting.status, "listening");

        let unset_status = pending_start_from_trigger(&sample_trigger(
            TriggerType::Http,
            Some("request"),
            None,
            None,
            None,
        ));
        assert_eq!(unset_status.status, "listening");

        let sched = pending_start_from_trigger(&sample_trigger(
            TriggerType::Cron,
            Some("schedule"),
            None,
            Some("received"),
            Some("sample"),
        ));
        assert_eq!(sched.status, "received");
        assert_eq!(sched.received_via.as_deref(), Some("sample"));
        assert_eq!(sched.value_action.as_deref(), Some("edit"));
        assert_eq!(sched.value, "Every day at 09:00 UTC");
        assert_eq!(
            sched.configuration,
            Some(json!({"expression": "0 9 * * *", "timezone": "UTC"}))
        );
        let mut edited = sample_trigger(
            TriggerType::Cron,
            Some("schedule"),
            None,
            Some("listening"),
            None,
        );
        edited.configuration = Some(json!({
            "expression": "0 6 * * 1-5",
            "timezone": "UTC",
            "webhook_secret": "should-never-leak"
        }));
        let edited_pending = pending_start_from_trigger(&edited);
        assert_eq!(edited_pending.value, "Weekdays at 06:00 UTC");
        assert_eq!(
            edited_pending.configuration,
            Some(json!({"expression": "0 6 * * 1-5", "timezone": "UTC"}))
        );
        assert!(sched.payload.is_some());

        // Non-schedule pending starts must never expose configuration (e.g. webhook_secret).
        let mut http_with_secret = sample_trigger(
            TriggerType::Http,
            Some("request"),
            None,
            Some("listening"),
            None,
        );
        http_with_secret.configuration = Some(json!({"webhook_secret": "top-secret"}));
        let http_pending = pending_start_from_trigger(&http_with_secret);
        assert_eq!(http_pending.configuration, None);
        assert!(
            serde_json::to_value(&http_pending)
                .unwrap()
                .get("configuration")
                .is_none()
        );

        let email = pending_start_from_trigger(&sample_trigger(
            TriggerType::Email,
            Some("email"),
            None,
            Some("listening"),
            None,
        ));
        assert_eq!(email.status, "listening");
        assert_eq!(email.value_action.as_deref(), Some("copy"));
        assert!(email.value.contains("@inbound.runtara.local"));

        let app = pending_start_from_trigger(&sample_trigger(
            TriggerType::Application,
            Some("app"),
            Some("stripe"),
            Some("listening"),
            None,
        ));
        assert_eq!(app.status, "listening");
        assert!(app.heading.contains("Stripe") || app.heading.contains("stripe"));
        assert_eq!(app.value, "stripe");
        assert_eq!(app.value_action.as_deref(), Some("connect"));
    }
}

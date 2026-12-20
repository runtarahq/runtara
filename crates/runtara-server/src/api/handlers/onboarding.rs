//! Onboarding HTTP handlers (§3.7, §3.9 AI tool, §4 compat).

use std::sync::Arc;

use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use sqlx::PgPool;

use crate::api::dto::common::{ApiResponse, ErrorResponse};
use crate::api::dto::onboarding::*;
use crate::api::repositories::spaces::SpaceRepository;
use crate::api::services::live_events;
use crate::api::services::onboarding::OnboardingService;
use crate::auth::AuthContext;
use crate::engine::Engine;
use crate::middleware::tenant_auth::OrgId;
use crate::valkey::live_bus::LiveEventBus;

#[utoipa::path(
    get,
    path = "/api/onboarding/setup",
    responses(
        (status = 200, description = "Onboarding setup state", body = ApiResponse<SetupState>),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "onboarding-controller",
    security(("bearer_auth" = []))
)]
pub async fn get_setup(
    OrgId(tenant_id): OrgId,
    Extension(auth): Extension<AuthContext>,
    State(pool): State<PgPool>,
) -> Response {
    let service = OnboardingService::new(SpaceRepository::new(pool));
    match service.get_setup(&tenant_id, &auth).await {
        Ok(state) => (StatusCode::OK, Json(ApiResponse::success(state))).into_response(),
        Err(err) => err.into_response(),
    }
}

#[utoipa::path(
    patch,
    path = "/api/onboarding/setup",
    request_body = SetupPatch,
    responses(
        (status = 200, description = "Onboarding setup state updated", body = ApiResponse<SetupState>),
        (status = 403, description = "Forbidden", body = ErrorResponse),
        (status = 404, description = "Space not found", body = ErrorResponse),
        (status = 422, description = "Validation error", body = ErrorResponse)
    ),
    tag = "onboarding-controller",
    security(("bearer_auth" = []))
)]
pub async fn patch_setup(
    OrgId(tenant_id): OrgId,
    Extension(auth): Extension<AuthContext>,
    State(pool): State<PgPool>,
    State(live_bus): State<Arc<LiveEventBus>>,
    Json(patch): Json<SetupPatch>,
) -> Response {
    let company_changed = patch.company.is_some();
    let service = OnboardingService::new(SpaceRepository::new(pool.clone()));
    match service.patch_setup(&tenant_id, &auth, patch).await {
        Ok(state) => {
            if company_changed {
                live_events::publish_top_space_changed(&pool, live_bus.as_ref(), &tenant_id).await;
            }
            (StatusCode::OK, Json(ApiResponse::success(state))).into_response()
        }
        Err(err) => err.into_response(),
    }
}

#[utoipa::path(
    post,
    path = "/api/onboarding/setup/finish",
    responses(
        (status = 200, description = "Onboarding setup finished", body = ApiResponse<SetupState>),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "onboarding-controller",
    security(("bearer_auth" = []))
)]
pub async fn finish_setup(
    OrgId(tenant_id): OrgId,
    Extension(auth): Extension<AuthContext>,
    State(pool): State<PgPool>,
) -> Response {
    let service = OnboardingService::new(SpaceRepository::new(pool));
    match service.finish_setup(&tenant_id, &auth).await {
        Ok(state) => (StatusCode::OK, Json(ApiResponse::success(state))).into_response(),
        Err(err) => err.into_response(),
    }
}

#[utoipa::path(
    post,
    path = "/api/onboarding/setup/skip",
    responses(
        (status = 200, description = "Onboarding setup deferred", body = ApiResponse<SetupState>),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "onboarding-controller",
    security(("bearer_auth" = []))
)]
pub async fn skip_setup(
    OrgId(tenant_id): OrgId,
    Extension(auth): Extension<AuthContext>,
    State(pool): State<PgPool>,
) -> Response {
    let service = OnboardingService::new(SpaceRepository::new(pool));
    match service.skip_setup(&tenant_id, &auth).await {
        Ok(state) => (StatusCode::OK, Json(ApiResponse::success(state))).into_response(),
        Err(err) => err.into_response(),
    }
}

#[utoipa::path(
    get,
    path = "/api/onboarding/structures/{structure}/suggestion",
    params(("structure" = String, Path, description = "Organisation structure key")),
    responses(
        (status = 200, description = "Suggested dimensions and spaces", body = ApiResponse<OrganisationSuggestion>),
        (status = 404, description = "No suggestion for structure", body = ErrorResponse)
    ),
    tag = "onboarding-controller",
    security(("bearer_auth" = []))
)]
pub async fn get_organisation_suggestion(Path(structure): Path<String>) -> Response {
    match OnboardingService::organisation_suggestion(&structure) {
        Ok(sug) => (StatusCode::OK, Json(ApiResponse::success(sug))).into_response(),
        Err(err) => err.into_http_response().into_response(),
    }
}

#[utoipa::path(
    post,
    path = "/api/onboarding/organisation",
    request_body = CreateOrganisationRequest,
    responses(
        (status = 201, description = "Organisation dimensions and spaces created", body = ApiResponse<CreateOrganisationResponse>),
        (status = 403, description = "Forbidden", body = ErrorResponse),
        (status = 409, description = "Already organised or name clash", body = ErrorResponse),
        (status = 422, description = "Validation error", body = ErrorResponse)
    ),
    tag = "onboarding-controller",
    security(("bearer_auth" = []))
)]
pub async fn create_organisation(
    OrgId(tenant_id): OrgId,
    Extension(auth): Extension<AuthContext>,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
    State(live_bus): State<Arc<LiveEventBus>>,
    Json(req): Json<CreateOrganisationRequest>,
) -> Response {
    let service = OnboardingService::new(SpaceRepository::new(pool.clone()));
    match service.create_organisation(&tenant_id, &auth, req).await {
        Ok(res) => {
            live_events::publish_organisation_created(
                &pool,
                engine.as_ref(),
                live_bus.as_ref(),
                &tenant_id,
                &res.spaces,
            )
            .await;
            (StatusCode::CREATED, Json(ApiResponse::success(res))).into_response()
        }
        Err(err) => err.into_response(),
    }
}

#[utoipa::path(
    get,
    path = "/api/onboarding/ai-tool",
    responses(
        (status = 200, description = "AI tool connection state", body = ApiResponse<AiToolState>),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "onboarding-controller",
    security(("bearer_auth" = []))
)]
pub async fn get_ai_tool(
    OrgId(tenant_id): OrgId,
    Extension(auth): Extension<AuthContext>,
    State(pool): State<PgPool>,
) -> Response {
    let service = OnboardingService::new(SpaceRepository::new(pool));
    match service.get_ai_tool(&tenant_id, &auth).await {
        Ok(state) => (StatusCode::OK, Json(ApiResponse::success(state))).into_response(),
        Err(err) => err.into_response(),
    }
}

#[utoipa::path(
    put,
    path = "/api/onboarding/ai-tool",
    request_body = SetAiToolRequest,
    responses(
        (status = 200, description = "AI tool selected", body = ApiResponse<AiToolState>),
        (status = 403, description = "Forbidden", body = ErrorResponse),
        (status = 422, description = "Invalid AI tool", body = ErrorResponse)
    ),
    tag = "onboarding-controller",
    security(("bearer_auth" = []))
)]
pub async fn put_ai_tool(
    OrgId(tenant_id): OrgId,
    Extension(auth): Extension<AuthContext>,
    State(pool): State<PgPool>,
    Json(req): Json<SetAiToolRequest>,
) -> Response {
    let service = OnboardingService::new(SpaceRepository::new(pool));
    match service.set_ai_tool(&tenant_id, &auth, req).await {
        Ok(state) => (StatusCode::OK, Json(ApiResponse::success(state))).into_response(),
        Err(err) => err.into_response(),
    }
}

#[utoipa::path(
    get,
    path = "/api/onboarding/getting-started",
    responses(
        (status = 200, description = "Getting started checklist", body = ApiResponse<GettingStarted>),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "onboarding-controller",
    security(("bearer_auth" = []))
)]
pub async fn get_getting_started(
    OrgId(tenant_id): OrgId,
    Extension(auth): Extension<AuthContext>,
    State(pool): State<PgPool>,
) -> Response {
    let service = OnboardingService::new(SpaceRepository::new(pool));
    match service.getting_started(&tenant_id, &auth).await {
        Ok(res) => (StatusCode::OK, Json(ApiResponse::success(res))).into_response(),
        Err(err) => err.into_response(),
    }
}

#[utoipa::path(
    post,
    path = "/api/onboarding/getting-started/dismiss",
    responses(
        (status = 200, description = "Getting started checklist dismissed", body = ApiResponse<GettingStarted>),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "onboarding-controller",
    security(("bearer_auth" = []))
)]
pub async fn dismiss_getting_started(
    OrgId(tenant_id): OrgId,
    Extension(auth): Extension<AuthContext>,
    State(pool): State<PgPool>,
) -> Response {
    let service = OnboardingService::new(SpaceRepository::new(pool));
    match service.dismiss_getting_started(&tenant_id, &auth).await {
        Ok(res) => (StatusCode::OK, Json(ApiResponse::success(res))).into_response(),
        Err(err) => err.into_response(),
    }
}

#[utoipa::path(
    get,
    path = "/api/onboarding/suggestions",
    responses(
        (status = 200, description = "Workflow starter suggestions", body = ApiResponse<SuggestionsResponse>),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "onboarding-controller",
    security(("bearer_auth" = []))
)]
pub async fn get_suggestions(
    OrgId(tenant_id): OrgId,
    Extension(auth): Extension<AuthContext>,
    State(pool): State<PgPool>,
    State(engine): State<Arc<dyn Engine>>,
) -> Response {
    // The app suggested is one the tenant connects to; none is named when it has none.
    let connection_apps: Vec<String> = engine
        .tenant_connections(&tenant_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter_map(|c| c.integration_id)
        .collect();
    let service = OnboardingService::new(SpaceRepository::new(pool));
    match service
        .suggestions(&tenant_id, &auth, &connection_apps)
        .await
    {
        Ok(res) => (StatusCode::OK, Json(ApiResponse::success(res))).into_response(),
        Err(err) => err.into_response(),
    }
}

#[utoipa::path(
    get,
    path = "/api/runtime/templates",
    responses(
        (status = 200, description = "Canonical starter workflow templates", body = ApiResponse<StarterTemplatesResponse>)
    ),
    tag = "onboarding-controller",
    security(("bearer_auth" = []))
)]
pub async fn list_templates_handler() -> Response {
    let templates = crate::api::services::starter_templates::list_canonical_templates();
    (
        StatusCode::OK,
        Json(ApiResponse::success(StarterTemplatesResponse { templates })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn list_templates_handler_returns_canonical_templates() {
        let response = list_templates_handler().await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let parsed: ApiResponse<StarterTemplatesResponse> = serde_json::from_slice(&body).unwrap();
        assert!(parsed.success);
        let ids: Vec<_> = parsed
            .data
            .templates
            .iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(
            ids,
            vec!["ai-agent", "document-extraction-eval", "approval-tool"]
        );
    }
}

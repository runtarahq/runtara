//! People & Invitations HTTP handlers (§3.3).
//!
//! NOTE: Returns PLAIN JSON (no `{ success, data }` envelope) and plain
//! `{ error, code, message }` error bodies.

use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use sqlx::PgPool;

use crate::api::dto::people::*;
use crate::api::repositories::spaces::SpaceRepository;
use crate::api::services::people::PeopleService;
use crate::auth::{AuthContext, MembershipPolicy};
use crate::middleware::tenant_auth::OrgId;

#[utoipa::path(
    get,
    path = "/api/runtime/people",
    responses(
        (status = 200, description = "Workspace members and pending invitations", body = People),
        (status = 500, description = "Internal server error", body = PlainErrorResponse)
    ),
    tag = "people-controller",
    security(("bearer_auth" = []))
)]
pub async fn get_people(
    OrgId(tenant_id): OrgId,
    Extension(auth): Extension<AuthContext>,
    State(pool): State<PgPool>,
) -> Response {
    let service = PeopleService::new(SpaceRepository::new(pool));
    match service.get_people(&tenant_id, &auth).await {
        Ok(people) => (StatusCode::OK, Json(people)).into_response(),
        Err(err) => err.into_http_response().into_response(),
    }
}

#[utoipa::path(
    post,
    path = "/api/runtime/people/invitations",
    request_body = InviteRequest,
    responses(
        (status = 201, description = "Invitations sent and skipped emails", body = InviteResponse),
        (status = 403, description = "Forbidden", body = PlainErrorResponse),
        (status = 404, description = "Space not found", body = PlainErrorResponse),
        (status = 422, description = "Invalid role", body = PlainErrorResponse)
    ),
    tag = "people-controller",
    security(("bearer_auth" = []))
)]
pub async fn create_invitations(
    OrgId(tenant_id): OrgId,
    Extension(auth): Extension<AuthContext>,
    policy: Option<Extension<MembershipPolicy>>,
    State(pool): State<PgPool>,
    Json(req): Json<InviteRequest>,
) -> Response {
    let service = PeopleService::new(SpaceRepository::new(pool));
    let policy = policy
        .map(|Extension(p)| p)
        .unwrap_or_else(crate::auth::membership_policy);
    match service.invite(&tenant_id, &auth, policy, req).await {
        Ok(res) => (StatusCode::CREATED, Json(res)).into_response(),
        Err(err) => err.into_http_response().into_response(),
    }
}

#[utoipa::path(
    delete,
    path = "/api/runtime/people/invitations/{id}",
    params(("id" = String, Path, description = "Invitation ID")),
    responses(
        (status = 204, description = "Invitation revoked"),
        (status = 403, description = "Forbidden", body = PlainErrorResponse),
        (status = 404, description = "Invitation not found", body = PlainErrorResponse)
    ),
    tag = "people-controller",
    security(("bearer_auth" = []))
)]
pub async fn delete_invitation(
    OrgId(tenant_id): OrgId,
    Path(id): Path<String>,
    State(pool): State<PgPool>,
) -> Response {
    let service = PeopleService::new(SpaceRepository::new(pool));
    match service.revoke_invitation(&tenant_id, &id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => err.into_http_response().into_response(),
    }
}

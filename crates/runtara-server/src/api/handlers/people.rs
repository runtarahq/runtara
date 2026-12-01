//! People HTTP handlers (§3.3).
//!
//! NOTE: Returns PLAIN JSON (no `{ success, data }` envelope) and plain
//! `{ error, code, message }` error bodies.

use axum::{
    extract::{Extension, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use sqlx::PgPool;

use crate::api::dto::people::*;
use crate::api::repositories::spaces::SpaceRepository;
use crate::api::services::people::PeopleService;
use crate::auth::AuthContext;
use crate::middleware::tenant_auth::OrgId;

#[utoipa::path(
    get,
    path = "/api/runtime/people",
    responses(
        (status = 200, description = "Workspace members", body = People),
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

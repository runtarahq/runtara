//! People HTTP handlers (§3.3).
//!
//! NOTE: Returns PLAIN JSON (no `{ success, data }` envelope) and plain
//! `{ error, code, message }` error bodies.

use std::sync::Arc;

use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use sqlx::PgPool;

use crate::api::dto::people::*;
use crate::api::repositories::spaces::SpaceRepository;
use crate::api::services::people::PeopleService;
use crate::auth::{AuthCapabilities, AuthContext, AuthProviderKind};
use crate::engine::Engine;
use crate::middleware::tenant_auth::OrgId;

#[utoipa::path(
    get,
    path = "/api/runtime/people",
    responses(
        (status = 200, description = "Workspace members and open invitations", body = People),
        (status = 500, description = "Internal server error", body = PlainErrorResponse)
    ),
    tag = "people-controller",
    security(("bearer_auth" = []))
)]
pub async fn get_people(
    OrgId(tenant_id): OrgId,
    Extension(auth): Extension<AuthContext>,
    State(pool): State<PgPool>,
    State(auth_caps): State<AuthCapabilities>,
) -> Response {
    let service = PeopleService::new(SpaceRepository::new(pool));
    match service.get_people(&tenant_id, &auth, auth_caps).await {
        Ok(people) => (StatusCode::OK, Json(people)).into_response(),
        Err(err) => err.into_http_response().into_response(),
    }
}

fn invitations_unavailable(auth_caps: AuthCapabilities) -> Response {
    let (code, message) = if auth_caps.kind == AuthProviderKind::Local {
        (
            "invitations_unavailable_in_local_auth",
            "Team invitations require OIDC sign-in and are unavailable in local auth mode.",
        )
    } else {
        (
            "invitations_unavailable",
            "Team invitations are unavailable in this auth configuration. Enable OAUTH2_TRUST_JWT_EMAIL=true or seat members with `runtara-server members add`.",
        )
    };
    (
        StatusCode::CONFLICT,
        Json(PlainErrorResponse::with_code(code, message)),
    )
        .into_response()
}

fn members_error(error: crate::members::MembersError) -> Response {
    let (status, body) = crate::members::into_http(error);
    (status, Json(body)).into_response()
}

#[utoipa::path(
    post,
    path = "/api/runtime/people/invitations",
    request_body = InviteRequest,
    responses(
        (status = 201, description = "Invitations made, each with its link, and emails skipped", body = InviteResponse),
        (status = 403, description = "Forbidden", body = PlainErrorResponse),
        (status = 404, description = "Space not found", body = PlainErrorResponse),
        (status = 409, description = "Invitations unavailable in local auth mode", body = PlainErrorResponse),
        (status = 422, description = "Invalid role", body = PlainErrorResponse)
    ),
    tag = "people-controller",
    security(("bearer_auth" = []))
)]
pub async fn create_invitations(
    Extension(auth): Extension<AuthContext>,
    State(engine): State<Arc<dyn Engine>>,
    State(auth_caps): State<AuthCapabilities>,
    Json(request): Json<InviteRequest>,
) -> Response {
    if !auth_caps.invitations_supported {
        return invitations_unavailable(auth_caps);
    }
    match engine.invite_people(auth, request).await {
        Ok(made) => (StatusCode::CREATED, Json(made)).into_response(),
        Err(error) => members_error(error),
    }
}

#[utoipa::path(
    delete,
    path = "/api/runtime/people/invitations/{id}",
    params(("id" = String, Path, description = "Invitation ID")),
    responses(
        (status = 204, description = "Invitation withdrawn"),
        (status = 403, description = "Forbidden", body = PlainErrorResponse),
        (status = 404, description = "Invitation not found", body = PlainErrorResponse)
    ),
    tag = "people-controller",
    security(("bearer_auth" = []))
)]
pub async fn delete_invitation(
    Extension(auth): Extension<AuthContext>,
    State(engine): State<Arc<dyn Engine>>,
    Path(id): Path<String>,
) -> Response {
    match engine.revoke_invitation(auth, &id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => members_error(error),
    }
}

#[utoipa::path(
    post,
    path = "/api/runtime/people/invitations/{id}/renew",
    params(("id" = String, Path, description = "Invitation ID")),
    responses(
        (status = 200, description = "Invitation renewed with a new single-use link", body = Invitation),
        (status = 403, description = "Forbidden", body = PlainErrorResponse),
        (status = 404, description = "Invitation not found", body = PlainErrorResponse),
        (status = 409, description = "Person is already a member", body = PlainErrorResponse)
    ),
    tag = "people-controller",
    security(("bearer_auth" = []))
)]
pub async fn renew_invitation(
    Extension(auth): Extension<AuthContext>,
    State(engine): State<Arc<dyn Engine>>,
    State(auth_caps): State<AuthCapabilities>,
    Path(id): Path<String>,
) -> Response {
    if !auth_caps.invitations_supported {
        return invitations_unavailable(auth_caps);
    }
    match engine.renew_invitation(auth, &id).await {
        Ok(invitation) => (StatusCode::OK, Json(invitation)).into_response(),
        Err(error) => members_error(error),
    }
}

#[utoipa::path(
    patch,
    path = "/api/runtime/people/{userId}",
    params(("userId" = String, Path, description = "The member's user ID")),
    request_body = SetRoleRequest,
    responses(
        (status = 204, description = "Role changed"),
        (status = 403, description = "Forbidden", body = PlainErrorResponse),
        (status = 404, description = "No such member", body = PlainErrorResponse),
        (status = 409, description = "The workspace's last owner", body = PlainErrorResponse),
        (status = 422, description = "Invalid role", body = PlainErrorResponse)
    ),
    tag = "people-controller",
    security(("bearer_auth" = []))
)]
pub async fn set_member_role(
    Extension(auth): Extension<AuthContext>,
    State(engine): State<Arc<dyn Engine>>,
    Path(user_id): Path<String>,
    Json(request): Json<SetRoleRequest>,
) -> Response {
    match engine.set_member_role(auth, &user_id, &request.role).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => members_error(error),
    }
}

#[utoipa::path(
    delete,
    path = "/api/runtime/people/{userId}",
    params(("userId" = String, Path, description = "The member's user ID")),
    responses(
        (status = 204, description = "Member removed, and the keys they issued revoked"),
        (status = 403, description = "Forbidden", body = PlainErrorResponse),
        (status = 404, description = "No such member", body = PlainErrorResponse),
        (status = 409, description = "The workspace's last owner", body = PlainErrorResponse)
    ),
    tag = "people-controller",
    security(("bearer_auth" = []))
)]
pub async fn remove_member(
    Extension(auth): Extension<AuthContext>,
    State(engine): State<Arc<dyn Engine>>,
    Path(user_id): Path<String>,
) -> Response {
    match engine.remove_member(auth, &user_id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => members_error(error),
    }
}

#[utoipa::path(
    post,
    path = "/api/runtime/people/leave",
    responses(
        (status = 204, description = "The caller left the workspace"),
        (status = 404, description = "The caller is not a member", body = PlainErrorResponse),
        (status = 409, description = "The caller is the workspace's last owner", body = PlainErrorResponse)
    ),
    tag = "people-controller",
    security(("bearer_auth" = []))
)]
pub async fn leave_workspace(
    Extension(auth): Extension<AuthContext>,
    State(engine): State<Arc<dyn Engine>>,
) -> Response {
    match engine.leave_workspace(auth).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => members_error(error),
    }
}

#[utoipa::path(
    post,
    path = "/api/runtime/invitations/accept",
    request_body = AcceptInvitationRequest,
    responses(
        (status = 200, description = "Accepted: the caller is a member", body = AcceptedInvitation),
        (status = 403, description = "Sent to another email, or no verified email", body = PlainErrorResponse),
        (status = 404, description = "No such invitation", body = PlainErrorResponse),
        (status = 409, description = "Expired, already accepted, or lapsed", body = PlainErrorResponse)
    ),
    tag = "people-controller",
    security(("bearer_auth" = []))
)]
pub async fn accept_invitation(
    engine: Arc<dyn Engine>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<AcceptInvitationRequest>,
) -> Response {
    match engine.accept_invitation(auth, &request.token).await {
        Ok(accepted) => (StatusCode::OK, Json(accepted)).into_response(),
        Err(error) => members_error(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::AuthMethod;
    use crate::authz::Role;

    #[tokio::test]
    async fn local_auth_rejects_creating_or_renewing_invitations_with_409() {
        let mut auth =
            AuthContext::new("org_1".into(), "local".into(), AuthMethod::Unauthenticated);
        auth.role = Some(Role::Owner);
        let engine = crate::engine::without_runtime();

        let create_resp = create_invitations(
            Extension(auth.clone()),
            State(engine.clone()),
            State(AuthCapabilities::for_kind(AuthProviderKind::Local)),
            Json(InviteRequest {
                emails: vec!["ops@example.com".into()],
                role: "member".into(),
                space_id: None,
            }),
        )
        .await;
        assert_eq!(create_resp.status(), StatusCode::CONFLICT);
        let bytes = axum::body::to_bytes(create_resp.into_body(), 4096)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["code"], "invitations_unavailable_in_local_auth");

        let renew_resp = renew_invitation(
            Extension(auth.clone()),
            State(engine.clone()),
            State(AuthCapabilities::for_kind(AuthProviderKind::Local)),
            Path("inv_1".into()),
        )
        .await;
        assert_eq!(renew_resp.status(), StatusCode::CONFLICT);

        // OIDC with custom token header and OAUTH2_TRUST_JWT_EMAIL off disables invitations
        // with a non-local code.
        let disabled_oidc = AuthCapabilities {
            kind: AuthProviderKind::Oidc,
            invitations_supported: false,
            vouch_policy: crate::auth::EmailVouchPolicy::Disabled,
        };
        let resp = create_invitations(
            Extension(auth),
            State(engine),
            State(disabled_oidc),
            Json(InviteRequest {
                emails: vec!["ops@example.com".into()],
                role: "member".into(),
                space_id: None,
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["code"], "invitations_unavailable");
    }
}

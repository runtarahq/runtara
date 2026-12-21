//! People Service (§3.3).

use axum::http::StatusCode;
use axum::response::Json;
use chrono::{DateTime, Utc};

use crate::api::dto::people::*;
use crate::api::repositories::spaces::SpaceRepository;
use crate::api::services::spaces::SpaceService;
use crate::auth::{AuthCapabilities, AuthContext, AuthProviderKind};

#[derive(Debug, Clone)]
pub enum PeopleError {
    Internal(String),
}

impl PeopleError {
    pub fn into_http_response(self) -> (StatusCode, Json<PlainErrorResponse>) {
        match self {
            Self::Internal(msg) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(PlainErrorResponse::with_code("internal_error", msg)),
            ),
        }
    }
}

impl From<sqlx::Error> for PeopleError {
    fn from(err: sqlx::Error) -> Self {
        Self::Internal(err.to_string())
    }
}

#[derive(Clone)]
pub struct PeopleService {
    repo: SpaceRepository,
    space_service: SpaceService,
}

impl PeopleService {
    pub fn new(repo: SpaceRepository) -> Self {
        let space_service = SpaceService::new(repo.clone());
        Self {
            repo,
            space_service,
        }
    }

    pub async fn get_people(
        &self,
        tenant_id: &str,
        auth: &AuthContext,
        auth_caps: AuthCapabilities,
    ) -> Result<People, PeopleError> {
        let workspace = self
            .space_service
            .ensure_workspace_and_top_space(tenant_id, auth)
            .await
            .map_err(|e| PeopleError::Internal(format!("{e:?}")))?;

        let mut members: Vec<Member> = self
            .repo
            .list_members(tenant_id)
            .await?
            .into_iter()
            .map(|m| Member {
                you: m.user_id == auth.user_id,
                id: m.user_id,
                name: m.name,
                email: m.email,
                role: m.role,
                joined_at: m.joined_at,
            })
            .collect();

        if auth_caps.kind == AuthProviderKind::Local && members.is_empty() {
            members.push(local_operator_member(auth, workspace.created_at));
        }

        let invitations = self.repo.list_invitations(tenant_id).await?;
        Ok(People {
            members,
            invitations,
            auth_mode: auth_caps.kind.as_str().to_string(),
            invitations_supported: auth_caps.invitations_supported,
        })
    }
}

pub(crate) fn local_operator_member(auth: &AuthContext, joined_at: DateTime<Utc>) -> Member {
    let name = auth
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| "Local User".to_string());
    let role = auth
        .role
        .and_then(|r| MemberRole::parse(r.as_str()))
        .unwrap_or(MemberRole::Owner);
    Member {
        id: auth.user_id.clone(),
        name: Some(name),
        email: auth.email.clone().unwrap_or_default(),
        role,
        joined_at,
        you: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::AuthMethod;
    use crate::authz::Role;

    #[test]
    fn local_operator_member_defaults_to_local_user_owner() {
        let mut auth =
            AuthContext::new("org_1".into(), "local".into(), AuthMethod::Unauthenticated);
        auth.role = Some(Role::Owner);
        let ts = Utc::now();
        let member = local_operator_member(&auth, ts);
        assert_eq!(member.id, "local");
        assert_eq!(member.name.as_deref(), Some("Local User"));
        assert_eq!(member.role, MemberRole::Owner);
        assert_eq!(member.joined_at, ts);
        assert!(member.you);
    }

    #[test]
    fn local_operator_member_respects_custom_name_and_role() {
        let mut auth = AuthContext::new(
            "org_1".into(),
            "dev_alice".into(),
            AuthMethod::Unauthenticated,
        );
        auth.name = Some("Alice Ops".into());
        auth.email = Some("alice@local".into());
        auth.role = Some(Role::Admin);
        let member = local_operator_member(&auth, Utc::now());
        assert_eq!(member.id, "dev_alice");
        assert_eq!(member.name.as_deref(), Some("Alice Ops"));
        assert_eq!(member.email, "alice@local");
        assert_eq!(member.role, MemberRole::Admin);
        assert!(member.you);
    }
}

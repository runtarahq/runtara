//! People & Invitations Service (§3.3).

use std::collections::HashSet;
use std::sync::OnceLock;

use axum::http::{Method, StatusCode};
use axum::response::Json;
use chrono::{Duration, Utc};
use regex::Regex;
use uuid::Uuid;

use crate::api::dto::people::*;
use crate::api::repositories::spaces::{InvitationRow, SpaceRepository};
use crate::api::services::spaces::{SpaceService, derive_me_display};
use crate::auth::{AuthContext, MembershipPolicy};
use crate::authz::Permission;

#[derive(Debug, Clone)]
pub enum PeopleError {
    NotFound(String),
    Validation { code: &'static str, message: String },
    PermissionDenied(crate::middleware::authorization::AuthzDenial),
    ScopeDenied(crate::middleware::authorization::ScopeDenial),
    Internal(String),
}

impl PeopleError {
    pub fn into_http_response(self) -> (StatusCode, Json<PlainErrorResponse>) {
        match self {
            Self::NotFound(msg) => (
                StatusCode::NOT_FOUND,
                Json(PlainErrorResponse::with_code("not_found", msg)),
            ),
            Self::Validation { code, message } => (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(PlainErrorResponse::with_code(code, message)),
            ),
            Self::PermissionDenied(denial) => (
                StatusCode::FORBIDDEN,
                Json(PlainErrorResponse::with_code(
                    denial.code(),
                    format!("Your role does not permit {}", denial.permission().as_str()),
                )),
            ),
            Self::ScopeDenied(denial) => (
                StatusCode::FORBIDDEN,
                Json(PlainErrorResponse::with_code(
                    denial.code(),
                    denial.json_body()["message"]
                        .as_str()
                        .unwrap_or("API key scope denied")
                        .to_string(),
                )),
            ),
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

pub fn is_valid_email(email: &str) -> bool {
    static EMAIL_RE: OnceLock<Regex> = OnceLock::new();
    let re = EMAIL_RE
        .get_or_init(|| Regex::new(r"^[^@\s]+@[^@\s]+\.[^@\s]+$").expect("valid email regex"));
    re.is_match(email)
}

pub(crate) fn check_invite_access(
    auth: &AuthContext,
    policy: MembershipPolicy,
) -> Result<(), PeopleError> {
    auth.api_key_scope
        .permits(Some(Permission::UserManagementAccess), &Method::POST)
        .then_some(())
        .ok_or_else(|| {
            PeopleError::ScopeDenied(crate::middleware::authorization::ScopeDenial::forbidden(
                auth.api_key_scope,
                Some(Permission::UserManagementAccess),
            ))
        })?;
    crate::middleware::authorization::require_permission(
        policy,
        auth.role,
        Permission::UserManagementAccess,
    )
    .map_err(PeopleError::PermissionDenied)
}

pub(crate) fn classify_invite_email(
    raw: &str,
    existing_members: &HashSet<String>,
    existing_invitations: &HashSet<String>,
    batch_emails: &mut HashSet<String>,
) -> Result<String, Option<SkippedInvite>> {
    let email = raw.trim().to_lowercase();
    if email.is_empty() {
        return Err(None);
    }
    if existing_members.contains(&email) {
        return Err(Some(SkippedInvite {
            email,
            reason: SkippedReason::Member,
        }));
    }
    if !is_valid_email(&email) {
        return Err(Some(SkippedInvite {
            email,
            reason: SkippedReason::Invalid,
        }));
    }
    if existing_invitations.contains(&email) || !batch_emails.insert(email.clone()) {
        return Err(Some(SkippedInvite {
            email,
            reason: SkippedReason::Invited,
        }));
    }
    Ok(email)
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
    ) -> Result<People, PeopleError> {
        self.space_service
            .ensure_workspace_and_top_space(tenant_id, auth)
            .await
            .map_err(|e| PeopleError::Internal(format!("{e:?}")))?;

        let member_rows = self.repo.list_members(tenant_id).await?;
        let invitation_rows = self.repo.list_invitations(tenant_id).await?;

        let members = member_rows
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

        let invitations = invitation_rows
            .into_iter()
            .map(|i| Invitation {
                id: i.id,
                email: i.email,
                role: i.role,
                space_id: i.space_id,
                invited_at: i.invited_at,
                invited_by: i.invited_by,
                expires_at: i.expires_at,
            })
            .collect();

        Ok(People {
            members,
            invitations,
        })
    }

    pub async fn invite(
        &self,
        tenant_id: &str,
        auth: &AuthContext,
        policy: MembershipPolicy,
        req: InviteRequest,
    ) -> Result<InviteResponse, PeopleError> {
        check_invite_access(auth, policy)?;

        self.space_service
            .ensure_workspace_and_top_space(tenant_id, auth)
            .await
            .map_err(|e| PeopleError::Internal(format!("{e:?}")))?;

        let role = MemberRole::parse(&req.role).ok_or_else(|| PeopleError::Validation {
            code: "invalid_role",
            message: "Pick a role.".to_string(),
        })?;

        let space_id = req
            .space_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        if let Some(sid) = space_id.as_deref()
            && !self.repo.space_exists(tenant_id, sid).await?
        {
            return Err(PeopleError::NotFound("No such space.".to_string()));
        }

        let existing_members: HashSet<String> = self
            .repo
            .list_members(tenant_id)
            .await?
            .into_iter()
            .map(|m| m.email.trim().to_lowercase())
            .filter(|e| !e.is_empty())
            .collect();

        let existing_invitations: HashSet<String> = self
            .repo
            .list_invitations(tenant_id)
            .await?
            .into_iter()
            .map(|i| i.email.trim().to_lowercase())
            .collect();

        let (me_name, _, _, _) = derive_me_display(auth);
        let mut batch_emails = HashSet::new();
        let mut invitations = Vec::new();
        let mut skipped = Vec::new();
        let now = Utc::now();
        let expires_at = now + Duration::days(7);

        for raw in req.emails {
            let email = match classify_invite_email(
                &raw,
                &existing_members,
                &existing_invitations,
                &mut batch_emails,
            ) {
                Ok(email) => email,
                Err(Some(skip)) => {
                    skipped.push(skip);
                    continue;
                }
                Err(None) => continue,
            };

            let row = InvitationRow {
                id: format!("inv_{}", Uuid::new_v4().simple()),
                org_id: tenant_id.to_string(),
                email: email.clone(),
                role,
                space_id: space_id.clone(),
                invited_by: Some(me_name.clone()),
                invited_at: now,
                expires_at,
            };

            match self.repo.insert_invitation(&row).await {
                Ok(()) => invitations.push(Invitation {
                    id: row.id,
                    email: row.email,
                    role: row.role,
                    space_id: row.space_id,
                    invited_at: row.invited_at,
                    invited_by: row.invited_by,
                    expires_at: row.expires_at,
                }),
                Err(sqlx::Error::Database(db_err)) if db_err.code().as_deref() == Some("23505") => {
                    skipped.push(SkippedInvite {
                        email,
                        reason: SkippedReason::Invited,
                    });
                }
                Err(err) => return Err(err.into()),
            }
        }

        Ok(InviteResponse {
            invitations,
            skipped,
        })
    }

    pub async fn revoke_invitation(&self, tenant_id: &str, id: &str) -> Result<(), PeopleError> {
        if !self.repo.delete_invitation(tenant_id, id).await? {
            return Err(PeopleError::NotFound("No such invitation.".to_string()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::AuthMethod;
    use crate::authz::{ApiKeyScope, Role};

    #[test]
    fn email_validation_matches_spec() {
        assert!(is_valid_email("alice@acme.com"));
        assert!(is_valid_email("a+b@sub.domain.co"));
        assert!(!is_valid_email(""));
        assert!(!is_valid_email("alice"));
        assert!(!is_valid_email("alice@"));
        assert!(!is_valid_email("@acme.com"));
        assert!(!is_valid_email("alice@acme"));
        assert!(!is_valid_email("alice smith@acme.com"));
    }

    #[tokio::test]
    async fn invite_enforces_user_management_access_and_scope_defensively() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused/unused")
            .expect("lazy pool");
        let svc = PeopleService::new(SpaceRepository::new(pool));
        let req = InviteRequest {
            emails: vec!["target@evil.test".to_string()],
            role: "owner".to_string(),
            space_id: None,
        };

        for role in [Role::Member, Role::Viewer] {
            let mut auth = AuthContext::new("acme".into(), "u_1".into(), AuthMethod::Jwt);
            auth.role = Some(role);
            let err = svc
                .invite("acme", &auth, MembershipPolicy::Required, req.clone())
                .await
                .expect_err(&format!("{role:?} must be denied invite"));
            assert!(matches!(err, PeopleError::PermissionDenied(_)));
            let (status, Json(body)) = err.into_http_response();
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert_eq!(body.error, "PERMISSION_DENIED");
            assert_eq!(body.code, "PERMISSION_DENIED");
            let val = serde_json::to_value(body).unwrap();
            assert!(val.get("success").is_none());
        }

        let mut ro_owner = AuthContext::new("acme".into(), "u_1".into(), AuthMethod::ApiKey);
        ro_owner.role = Some(Role::Owner);
        ro_owner.api_key_scope = ApiKeyScope::ReadOnly;
        let err = svc
            .invite("acme", &ro_owner, MembershipPolicy::Required, req)
            .await
            .expect_err("ReadOnly key must be denied invite");
        assert!(matches!(err, PeopleError::ScopeDenied(_)));
        let (status, Json(body)) = err.into_http_response();
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body.error, "API_KEY_SCOPE_DENIED");
        assert_eq!(body.code, "API_KEY_SCOPE_DENIED");
    }

    #[test]
    fn classify_invite_email_checks_existing_member_before_format() {
        let members = HashSet::from(["local@local".to_string(), "ada@acme.test".to_string()]);
        let existing_inv = HashSet::from(["already@acme.test".to_string()]);
        let mut batch = HashSet::new();

        assert_eq!(
            classify_invite_email("LOCAL@local", &members, &existing_inv, &mut batch),
            Err(Some(SkippedInvite {
                email: "local@local".to_string(),
                reason: SkippedReason::Member,
            }))
        );
        assert_eq!(
            classify_invite_email("bad-email", &members, &existing_inv, &mut batch),
            Err(Some(SkippedInvite {
                email: "bad-email".to_string(),
                reason: SkippedReason::Invalid,
            }))
        );
        assert_eq!(
            classify_invite_email("new@acme.test", &members, &existing_inv, &mut batch),
            Ok("new@acme.test".to_string())
        );
        assert_eq!(
            classify_invite_email("NEW@acme.test", &members, &existing_inv, &mut batch),
            Err(Some(SkippedInvite {
                email: "new@acme.test".to_string(),
                reason: SkippedReason::Invited,
            }))
        );
    }
}

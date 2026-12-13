// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Who belongs to a tenant, and with which role: the tenant's
//! `workspace_members` rows. The identity provider says who a caller is;
//! these rows say what they may do here. Only the engine writes them.

use sqlx::PgPool;

use crate::authz::Role;

/// A member as their record says: their role, and the verified email and name
/// they accepted their invitation with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Membership {
    pub role: Role,
    pub email: Option<String>,
    pub name: Option<String>,
}

/// `user_id`'s membership of `tenant`, read in the tenant's scope. `None` when
/// they are not a member, or no longer one.
pub async fn member_of(
    pool: &PgPool,
    tenant: &str,
    user_id: &str,
) -> Result<Option<Membership>, sqlx::Error> {
    let tenant_owned = tenant.to_owned();
    let user_id = user_id.to_owned();
    let pool = pool.clone();
    let row: Option<(String, String, Option<String>)> =
        runtara_store_postgres::tenant_scope::scoped(tenant_owned.clone(), async move {
            sqlx::query_as(
                "SELECT role, email, name FROM workspace_members \
             WHERE org_id = $1 AND user_id = $2 AND removed_at IS NULL",
            )
            .bind(&tenant_owned)
            .bind(&user_id)
            .fetch_optional(&pool)
            .await
        })
        .await?;
    let present = |value: String| Some(value.trim().to_owned()).filter(|v| !v.is_empty());
    Ok(row.and_then(|(role, email, name)| {
        Role::from_wire(&role).map(|role| Membership {
            role,
            email: present(email),
            name: name.and_then(present),
        })
    }))
}

/// `user_id`'s role in `tenant`, read in the tenant's scope. `None` when they
/// are not a member, or no longer one.
pub async fn role_of(
    pool: &PgPool,
    tenant: &str,
    user_id: &str,
) -> Result<Option<Role>, sqlx::Error> {
    Ok(member_of(pool, tenant, user_id)
        .await?
        .map(|membership| membership.role))
}

/// A tenant the caller belongs to, as the tenant picker shows it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MyTenant {
    pub id: String,
    pub name: Option<String>,
    pub role: Role,
}

/// Every tenant `user_id` is a member of, with their role and the tenant's
/// name. The one read across tenants, for the caller's own subject: it runs
/// in the platform's scope, so only the engine asks it.
pub async fn tenants_of(pool: &PgPool, user_id: &str) -> Result<Vec<MyTenant>, sqlx::Error> {
    let user_id = user_id.to_owned();
    let pool = pool.clone();
    let rows: Vec<(String, String, Option<String>)> =
        runtara_store_postgres::tenant_scope::system(async move {
            sqlx::query_as(
                "SELECT m.org_id, m.role, w.name FROM workspace_members m \
                 LEFT JOIN workspaces w ON w.org_id = m.org_id \
                 WHERE m.user_id = $1 AND m.removed_at IS NULL \
                 ORDER BY COALESCE(w.name, m.org_id), m.org_id",
            )
            .bind(&user_id)
            .fetch_all(&pool)
            .await
        })
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, role, name)| {
            Role::from_wire(&role).map(|role| MyTenant { id, name, role })
        })
        .collect())
}

// ---- Changing who belongs ---------------------------------------------------
//
// The rules are the customer plane's (runtara-cloud), kept as they were:
// only an owner or admin manages people; an admin neither touches an owner nor
// makes one; a tenant keeps an owner; an invitation is accepted only by the
// verified email it was sent to, while its inviter may still grant its role,
// and accepting never lowers a role. Every change takes the tenant's lock.

use chrono::{Duration, Utc};
use sha2::Digest;

use crate::api::dto::people::{
    AcceptedInvitation, Invitation, InviteRequest, InviteResponse, MemberRole, SkippedInvite,
    SkippedReason,
};
use crate::auth::AuthContext;

/// An invitation as accepting it reads it: id, email, role, space, inviter, expiry, acceptance,
/// and who accepted it.
type InvitationRow = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    chrono::DateTime<Utc>,
    Option<chrono::DateTime<Utc>>,
    Option<String>,
);

/// What an invitation link that finds no invitation is answered: a withdrawn invitation is
/// deleted, so it cannot be told from one that never was.
const NO_SUCH_INVITATION: &str =
    "This invitation link is no longer valid \u{2014} it may have been withdrawn.";

/// How long an invitation may be accepted.
pub const INVITATION_DAYS: i64 = 7;

/// Why a change to who belongs was refused.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MembersError {
    NotFound(String),
    Invalid { code: String, message: String },
    Forbidden { code: String, message: String },
    Conflict { code: String, message: String },
    Internal(String),
}

impl MembersError {
    fn invalid(code: &str, message: impl Into<String>) -> Self {
        Self::Invalid {
            code: code.into(),
            message: message.into(),
        }
    }
    fn forbidden(code: &str, message: impl Into<String>) -> Self {
        Self::Forbidden {
            code: code.into(),
            message: message.into(),
        }
    }
    fn conflict(code: &str, message: impl Into<String>) -> Self {
        Self::Conflict {
            code: code.into(),
            message: message.into(),
        }
    }

    /// The status and plain `{ error, code, message }` body it is answered with.
    pub fn into_http(
        self,
    ) -> (
        axum::http::StatusCode,
        crate::api::dto::people::PlainErrorResponse,
    ) {
        use crate::api::dto::people::PlainErrorResponse as Body;
        use axum::http::StatusCode;
        match self {
            Self::NotFound(message) => {
                (StatusCode::NOT_FOUND, Body::with_code("not_found", message))
            }
            Self::Invalid { code, message } => (
                StatusCode::UNPROCESSABLE_ENTITY,
                Body::with_code(code, message),
            ),
            Self::Forbidden { code, message } => {
                (StatusCode::FORBIDDEN, Body::with_code(code, message))
            }
            Self::Conflict { code, message } => {
                (StatusCode::CONFLICT, Body::with_code(code, message))
            }
            Self::Internal(message) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Body::with_code("internal_error", message),
            ),
        }
    }
}

impl From<sqlx::Error> for MembersError {
    fn from(error: sqlx::Error) -> Self {
        Self::Internal(error.to_string())
    }
}

fn rank(role: Role) -> u8 {
    match role {
        Role::Viewer => 0,
        Role::Member => 1,
        Role::Admin => 2,
        Role::Owner => 3,
    }
}

fn member_role(role: Role) -> MemberRole {
    MemberRole::parse(role.as_str()).unwrap_or(MemberRole::Member)
}

fn parse_role(raw: &str) -> Result<Role, MembersError> {
    Role::from_wire(raw.trim()).ok_or_else(|| MembersError::invalid("invalid_role", "Pick a role."))
}

/// An email as invitations keep it: trimmed and lowercased, or `None` if it is not one.
pub fn normalize_email(raw: &str) -> Option<String> {
    let email = raw.trim().to_lowercase();
    let (local, domain) = email.split_once('@')?;
    (!local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && email.len() <= 254
        && !email.chars().any(char::is_whitespace)
        && !domain.contains('@'))
    .then_some(email)
}

/// The SHA-256 of an invitation token, which is all that is kept of it.
pub fn token_hash(token: &str) -> String {
    hex::encode(sha2::Sha256::digest(token.as_bytes()))
}

/// The link an invitation is accepted by.
pub fn accept_link(tenant: &str, token: &str) -> String {
    let base = std::env::var("RUNTARA_UI_PUBLIC_URL").unwrap_or_default();
    format!(
        "{}/invitations/accept?tenant={}&token={}",
        base.trim_end_matches('/'),
        urlencoding::encode(tenant),
        token
    )
}

async fn lock(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('members:' || $1, 0))")
        .bind(tenant)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn role_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: &str,
    user_id: &str,
) -> Result<Option<Role>, sqlx::Error> {
    let role: Option<String> = sqlx::query_scalar(
        "SELECT role FROM workspace_members \
         WHERE org_id = $1 AND user_id = $2 AND removed_at IS NULL",
    )
    .bind(tenant)
    .bind(user_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(role.as_deref().and_then(Role::from_wire))
}

/// The caller's role, if it lets them manage people at all.
async fn manager(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: &str,
    caller: &AuthContext,
) -> Result<Role, MembersError> {
    // Without an identity provider the caller is the tenant's operator.
    let role = match caller.auth_method {
        crate::auth::AuthMethod::Jwt | crate::auth::AuthMethod::ApiKey => {
            role_in(tx, tenant, &caller.user_id).await?
        }
        _ => caller.role,
    };
    match role {
        Some(role @ (Role::Owner | Role::Admin)) => Ok(role),
        _ => Err(MembersError::forbidden(
            "PERMISSION_DENIED",
            "Your role does not permit user_management:access",
        )),
    }
}

/// Invite `request.emails` to `tenant` as `request.role`, by `caller`, or by the platform itself
/// (`runtara-server invite`) when there is none. Already a member, already invited and not an
/// email are skipped, each with its reason. The answer carries each new invitation's link, the
/// only time it is shown.
///
/// The platform's invitation replaces an open one for the same email, whose link then stops
/// working: an operator who has lost the link of a workspace's first owner has no other way to a
/// new one, as no one in the workspace can invite yet.
pub async fn invite(
    pool: &PgPool,
    tenant: &str,
    caller: Option<&AuthContext>,
    request: InviteRequest,
) -> Result<(InviteResponse, Vec<(Invitation, String)>), MembersError> {
    let role = parse_role(&request.role)?;
    let space_id = request
        .space_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut tx = pool.begin().await?;
    lock(&mut tx, tenant).await?;
    let by = match caller {
        Some(caller) => manager(&mut tx, tenant, caller).await?,
        None => Role::Owner,
    };
    if role == Role::Owner && by != Role::Owner {
        return Err(MembersError::forbidden(
            "PERMISSION_DENIED",
            "Only an owner may invite an owner.",
        ));
    }
    let invited_by = caller.map(|caller| caller.user_id.clone());
    let invited_by_name = caller.and_then(|caller| caller.name.clone().or(caller.email.clone()));
    if let Some(space) = space_id.as_deref() {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM spaces WHERE org_id = $1 AND id = $2)",
        )
        .bind(tenant)
        .bind(space)
        .fetch_one(&mut *tx)
        .await?;
        if !exists {
            return Err(MembersError::NotFound("No such space.".into()));
        }
    }

    let now = Utc::now();
    let expires_at = now + Duration::days(INVITATION_DAYS);
    let mut seen = std::collections::HashSet::new();
    let mut made = Vec::new();
    let mut skipped = Vec::new();
    for raw in request.emails {
        if raw.trim().is_empty() {
            continue;
        }
        let Some(email) = normalize_email(&raw) else {
            skipped.push(SkippedInvite {
                email: raw.trim().to_lowercase(),
                reason: SkippedReason::Invalid,
            });
            continue;
        };
        if !seen.insert(email.clone()) {
            skipped.push(SkippedInvite {
                email,
                reason: SkippedReason::Invited,
            });
            continue;
        }
        let member: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM workspace_members \
             WHERE org_id = $1 AND lower(email) = $2 AND removed_at IS NULL)",
        )
        .bind(tenant)
        .bind(&email)
        .fetch_one(&mut *tx)
        .await?;
        if member {
            skipped.push(SkippedInvite {
                email,
                reason: SkippedReason::Member,
            });
            continue;
        }
        // An expired invitation makes way for a new one; for the platform, an open one does too.
        sqlx::query(
            "DELETE FROM workspace_invitations \
             WHERE org_id = $1 AND lower(email) = $2 AND accepted_at IS NULL \
               AND (expires_at <= now() OR $3)",
        )
        .bind(tenant)
        .bind(&email)
        .bind(caller.is_none())
        .execute(&mut *tx)
        .await?;
        let token = hex::encode(rand::random::<[u8; 32]>());
        let id = format!("inv_{}", uuid::Uuid::new_v4().simple());
        let inserted = sqlx::query(
            "INSERT INTO workspace_invitations \
                 (id, org_id, email, role, space_id, token_sha256, invited_by, created_at, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
             ON CONFLICT DO NOTHING",
        )
        .bind(&id)
        .bind(tenant)
        .bind(&email)
        .bind(role.as_str())
        .bind(&space_id)
        .bind(token_hash(&token))
        .bind(&invited_by)
        .bind(now)
        .bind(expires_at)
        .execute(&mut *tx)
        .await?;
        if inserted.rows_affected() == 0 {
            skipped.push(SkippedInvite {
                email,
                reason: SkippedReason::Invited,
            });
            continue;
        }
        let invitation = Invitation {
            id,
            email,
            role: member_role(role),
            space_id: space_id.clone(),
            invited_at: now,
            invited_by: invited_by.clone(),
            invited_by_name: invited_by_name.clone(),
            expires_at,
            link: Some(accept_link(tenant, &token)),
            emailed: None,
        };
        made.push((invitation, token));
    }
    tx.commit().await?;
    for (invitation, _) in &made {
        crate::audit::emit(
            pool,
            tenant,
            invited_by.as_deref(),
            crate::audit::AuditEvent::new("invitation.create")
                .resource("invitation", invitation.id.clone())
                .payload(serde_json::json!({ "email": invitation.email, "role": invitation.role })),
        )
        .await;
    }
    let invitations = made
        .iter()
        .map(|(invitation, _)| invitation.clone())
        .collect();
    Ok((
        InviteResponse {
            invitations,
            skipped,
        },
        made,
    ))
}

/// Withdraw an open invitation.
pub async fn revoke_invitation(
    pool: &PgPool,
    tenant: &str,
    caller: &AuthContext,
    id: &str,
) -> Result<(), MembersError> {
    let mut tx = pool.begin().await?;
    lock(&mut tx, tenant).await?;
    manager(&mut tx, tenant, caller).await?;
    let removed = sqlx::query(
        "DELETE FROM workspace_invitations WHERE org_id = $1 AND id = $2 AND accepted_at IS NULL",
    )
    .bind(tenant)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if removed.rows_affected() == 0 {
        return Err(MembersError::NotFound("No such invitation.".into()));
    }
    tx.commit().await?;
    crate::audit::emit(
        pool,
        tenant,
        Some(&caller.user_id),
        crate::audit::AuditEvent::new("invitation.revoke").resource("invitation", id),
    )
    .await;
    Ok(())
}

/// Atomically replace an open invitation with a fresh link, keeping its email,
/// role and space, and invalidating the previous token in the same transaction.
pub async fn renew_invitation(
    pool: &PgPool,
    tenant: &str,
    caller: &AuthContext,
    id: &str,
) -> Result<(Invitation, String), MembersError> {
    let mut tx = pool.begin().await?;
    lock(&mut tx, tenant).await?;
    let by = manager(&mut tx, tenant, caller).await?;

    let existing: Option<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT email, role, space_id \
         FROM workspace_invitations \
         WHERE org_id = $1 AND id = $2 AND accepted_at IS NULL",
    )
    .bind(tenant)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((email, role_str, space_id)) = existing else {
        return Err(MembersError::NotFound("No such invitation.".into()));
    };
    let role = parse_role(&role_str)?;
    if role == Role::Owner && by != Role::Owner {
        return Err(MembersError::forbidden(
            "PERMISSION_DENIED",
            "Only an owner may invite an owner.",
        ));
    }

    let member: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM workspace_members \
         WHERE org_id = $1 AND lower(email) = lower($2) AND removed_at IS NULL)",
    )
    .bind(tenant)
    .bind(&email)
    .fetch_one(&mut *tx)
    .await?;
    if member {
        return Err(MembersError::conflict(
            "already_member",
            "This person is already a member.",
        ));
    }

    sqlx::query(
        "DELETE FROM workspace_invitations WHERE org_id = $1 AND id = $2 AND accepted_at IS NULL",
    )
    .bind(tenant)
    .bind(id)
    .execute(&mut *tx)
    .await?;

    let now = Utc::now();
    let expires_at = now + Duration::days(INVITATION_DAYS);
    let token = hex::encode(rand::random::<[u8; 32]>());
    let new_id = format!("inv_{}", uuid::Uuid::new_v4().simple());
    let invited_by = Some(caller.user_id.clone());
    let invited_by_name = caller.name.clone().or_else(|| caller.email.clone());

    sqlx::query(
        "INSERT INTO workspace_invitations \
             (id, org_id, email, role, space_id, token_sha256, invited_by, created_at, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(&new_id)
    .bind(tenant)
    .bind(&email)
    .bind(role.as_str())
    .bind(&space_id)
    .bind(token_hash(&token))
    .bind(&invited_by)
    .bind(now)
    .bind(expires_at)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let invitation = Invitation {
        id: new_id.clone(),
        email,
        role: member_role(role),
        space_id,
        invited_at: now,
        invited_by,
        invited_by_name,
        expires_at,
        link: Some(accept_link(tenant, &token)),
        emailed: None,
    };
    crate::audit::emit(
        pool,
        tenant,
        Some(&caller.user_id),
        crate::audit::AuditEvent::new("invitation.renew")
            .resource("invitation", new_id)
            .payload(serde_json::json!({
                "replacedId": id,
                "email": invitation.email,
                "role": invitation.role
            })),
    )
    .await;
    Ok((invitation, token))
}

/// What may be done to `target` (whose role is `current`) by a manager whose role is `by`.
fn may_touch(by: Role, current: Role) -> Result<(), MembersError> {
    if current == Role::Owner && by != Role::Owner {
        return Err(MembersError::forbidden(
            "PERMISSION_DENIED",
            "Only an owner may change an owner.",
        ));
    }
    Ok(())
}

async fn owners(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: &str,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) FROM workspace_members \
         WHERE org_id = $1 AND role = 'owner' AND removed_at IS NULL",
    )
    .bind(tenant)
    .fetch_one(&mut **tx)
    .await
}

/// Give a member another role.
pub async fn set_role(
    pool: &PgPool,
    tenant: &str,
    caller: &AuthContext,
    target: &str,
    role: &str,
) -> Result<(), MembersError> {
    let role = parse_role(role)?;
    let mut tx = pool.begin().await?;
    lock(&mut tx, tenant).await?;
    let by = manager(&mut tx, tenant, caller).await?;
    let current = role_in(&mut tx, tenant, target)
        .await?
        .ok_or_else(|| MembersError::NotFound("No such member.".into()))?;
    may_touch(by, current)?;
    if role == Role::Owner && by != Role::Owner {
        return Err(MembersError::forbidden(
            "PERMISSION_DENIED",
            "Only an owner may make an owner.",
        ));
    }
    if current == Role::Owner && role != Role::Owner && owners(&mut tx, tenant).await? <= 1 {
        return Err(MembersError::conflict(
            "last_owner",
            "A workspace keeps at least one owner.",
        ));
    }
    sqlx::query(
        "UPDATE workspace_members SET role = $3, updated_at = now() \
         WHERE org_id = $1 AND user_id = $2",
    )
    .bind(tenant)
    .bind(target)
    .bind(role.as_str())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    crate::audit::emit(
        pool,
        tenant,
        Some(&caller.user_id),
        crate::audit::AuditEvent::new("member.role_change")
            .resource("member", target)
            .payload(serde_json::json!({ "from": current.as_str(), "to": role.as_str() })),
    )
    .await;
    Ok(())
}

/// Remove a member: their row stays, marked removed, so what they did keeps a name; the keys
/// they issued are revoked with it, and their tokens stop working on their next request.
pub async fn remove(
    pool: &PgPool,
    tenant: &str,
    caller: &AuthContext,
    target: &str,
) -> Result<(), MembersError> {
    let mut tx = pool.begin().await?;
    lock(&mut tx, tenant).await?;
    let by = manager(&mut tx, tenant, caller).await?;
    let current = role_in(&mut tx, tenant, target)
        .await?
        .ok_or_else(|| MembersError::NotFound("No such member.".into()))?;
    may_touch(by, current)?;
    if current == Role::Owner && owners(&mut tx, tenant).await? <= 1 {
        return Err(MembersError::conflict(
            "last_owner",
            "A workspace keeps at least one owner.",
        ));
    }
    sqlx::query(
        "UPDATE workspace_members SET removed_at = now(), updated_at = now() \
         WHERE org_id = $1 AND user_id = $2",
    )
    .bind(tenant)
    .bind(target)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE api_keys SET is_revoked = TRUE \
         WHERE org_id = $1 AND issuing_user_id = $2 AND is_revoked = FALSE",
    )
    .bind(tenant)
    .bind(target)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    crate::audit::emit(
        pool,
        tenant,
        Some(&caller.user_id),
        crate::audit::AuditEvent::new("member.remove").resource("member", target),
    )
    .await;
    Ok(())
}

/// The caller leaves `tenant`, whatever their role, unless they are its last owner. As a
/// removal, their row stays marked removed and the keys they issued are revoked.
pub async fn leave(pool: &PgPool, tenant: &str, caller: &AuthContext) -> Result<(), MembersError> {
    let mut tx = pool.begin().await?;
    lock(&mut tx, tenant).await?;
    let current = role_in(&mut tx, tenant, &caller.user_id)
        .await?
        .ok_or_else(|| MembersError::NotFound("You are not a member of this workspace.".into()))?;
    if current == Role::Owner && owners(&mut tx, tenant).await? <= 1 {
        return Err(MembersError::conflict(
            "last_owner",
            "You are this workspace's only owner: make someone else an owner before you leave.",
        ));
    }
    sqlx::query(
        "UPDATE workspace_members SET removed_at = now(), updated_at = now() \
         WHERE org_id = $1 AND user_id = $2",
    )
    .bind(tenant)
    .bind(&caller.user_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE api_keys SET is_revoked = TRUE \
         WHERE org_id = $1 AND issuing_user_id = $2 AND is_revoked = FALSE",
    )
    .bind(tenant)
    .bind(&caller.user_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    crate::audit::emit(
        pool,
        tenant,
        Some(&caller.user_id),
        crate::audit::AuditEvent::new("member.leave").resource("member", caller.user_id.clone()),
    )
    .await;
    Ok(())
}

/// Who the caller is, as their identity provider vouches: a verified email, and a name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Vouched {
    pub email: Option<String>,
    pub name: Option<String>,
}

/// Accept the invitation whose token is `token`, as `caller`, whose identity provider vouches
/// for `vouched`.
pub async fn accept(
    pool: &PgPool,
    tenant: &str,
    caller: &AuthContext,
    vouched: &Vouched,
    token: &str,
) -> Result<AcceptedInvitation, MembersError> {
    let Some(email) = vouched.email.as_deref().and_then(normalize_email) else {
        return Err(MembersError::forbidden(
            "email_not_verified",
            "Your sign-in has no verified email to accept an invitation with.",
        ));
    };
    if caller.user_id.is_empty() {
        return Err(MembersError::forbidden(
            "MISSING_SUBJECT",
            "Token has no subject claim",
        ));
    }
    let mut tx = pool.begin().await?;
    lock(&mut tx, tenant).await?;
    let found: Option<InvitationRow> = sqlx::query_as(
        "SELECT id, email, role, space_id, invited_by, expires_at, accepted_at, accepted_by \
             FROM workspace_invitations WHERE org_id = $1 AND token_sha256 = $2 FOR UPDATE",
    )
    .bind(tenant)
    .bind(token_hash(token.trim()))
    .fetch_optional(&mut *tx)
    .await?;
    let Some((
        id,
        invited_email,
        invited_role,
        space_id,
        invited_by,
        expires_at,
        accepted_at,
        accepted_by,
    )) = found
    else {
        return Err(MembersError::NotFound(NO_SUCH_INVITATION.into()));
    };
    if accepted_at.is_some() {
        // Whoever accepted it, opening their link again, is where it took them.
        if accepted_by.as_deref() == Some(caller.user_id.as_str())
            && let Some(role) = role_in(&mut tx, tenant, &caller.user_id).await?
        {
            return Ok(AcceptedInvitation {
                tenant: tenant.to_owned(),
                role: member_role(role),
                space_id,
            });
        }
        return Err(MembersError::conflict(
            "already_accepted",
            "This invitation was already accepted.",
        ));
    }
    if expires_at <= Utc::now() {
        return Err(MembersError::conflict(
            "expired",
            "This invitation has expired.",
        ));
    }
    if invited_email.to_lowercase() != email {
        // Name the caller's own address, never the one invited.
        return Err(MembersError::forbidden(
            "email_mismatch",
            format!("You're signed in as {email}; this invitation was sent to another address."),
        ));
    }
    let invited = Role::from_wire(&invited_role).unwrap_or(Role::Member);
    // The inviter must still be able to grant what they offered.
    if let Some(inviter) = invited_by.as_deref() {
        let lapsed = match role_in(&mut tx, tenant, inviter).await? {
            Some(Role::Owner) => false,
            Some(Role::Admin) => invited == Role::Owner,
            _ => true,
        };
        if lapsed {
            return Err(MembersError::conflict(
                "invitation_lapsed",
                "Whoever invited you can no longer grant this role.",
            ));
        }
    }
    let existing = role_in(&mut tx, tenant, &caller.user_id).await?;
    let role = match existing {
        Some(existing) if rank(existing) > rank(invited) => existing,
        _ => invited,
    };
    let spaces = serde_json::json!(space_id.iter().collect::<Vec<_>>());
    sqlx::query(
        "INSERT INTO workspace_members (org_id, user_id, email, name, role, space_ids, invited_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) \
         ON CONFLICT (org_id, user_id) DO UPDATE SET \
             email = EXCLUDED.email, \
             name = COALESCE(EXCLUDED.name, workspace_members.name), \
             role = EXCLUDED.role, \
             space_ids = CASE WHEN workspace_members.removed_at IS NULL \
                 THEN workspace_members.space_ids ELSE EXCLUDED.space_ids END, \
             invited_by = EXCLUDED.invited_by, \
             joined_at = CASE WHEN workspace_members.removed_at IS NULL \
                 THEN workspace_members.joined_at ELSE now() END, \
             removed_at = NULL, \
             updated_at = now()",
    )
    .bind(tenant)
    .bind(&caller.user_id)
    .bind(&email)
    .bind(&vouched.name)
    .bind(role.as_str())
    .bind(spaces)
    .bind(&invited_by)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE workspace_invitations SET accepted_at = now(), accepted_by = $3 \
         WHERE org_id = $1 AND id = $2",
    )
    .bind(tenant)
    .bind(&id)
    .bind(&caller.user_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    crate::audit::emit(
        pool,
        tenant,
        Some(&caller.user_id),
        crate::audit::AuditEvent::new("member.add")
            .resource("member", caller.user_id.clone())
            .payload(serde_json::json!({ "role": role.as_str(), "invitation": id })),
    )
    .await;
    Ok(AcceptedInvitation {
        tenant: tenant.to_owned(),
        role: member_role(role),
        space_id,
    })
}

/// Seat `user_id` in `tenant` directly, as `role`: the platform's own act (`runtara-server
/// members add`), for a subject already known, such as a paid signup's payer.
pub async fn seat(
    pool: &PgPool,
    tenant: &str,
    user_id: &str,
    email: &str,
    name: Option<&str>,
    role: Role,
) -> Result<(), MembersError> {
    let mut tx = pool.begin().await?;
    lock(&mut tx, tenant).await?;
    sqlx::query(
        "INSERT INTO workspace_members (org_id, user_id, email, name, role) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (org_id, user_id) DO UPDATE SET \
             email = EXCLUDED.email, name = COALESCE(EXCLUDED.name, workspace_members.name), \
             role = EXCLUDED.role, removed_at = NULL, updated_at = now()",
    )
    .bind(tenant)
    .bind(user_id)
    .bind(email.trim().to_lowercase())
    .bind(name)
    .bind(role.as_str())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    crate::audit::emit(
        pool,
        tenant,
        None,
        crate::audit::AuditEvent::new("member.add")
            .resource("member", user_id)
            .payload(serde_json::json!({ "role": role.as_str() })),
    )
    .await;
    Ok(())
}

/// How long sending one invitation through the SMTP relay may take, connect included. Whoever
/// invites waits for the emails (the console's request, the `invite` command), so a relay that
/// cannot be reached, or never answers, must not hold them.
const SMTP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Send each new invitation's link to its email, where an SMTP relay is configured
/// (`RUNTARA_SMTP_URL`, `RUNTARA_MAIL_FROM`). A failure is logged and the invitation stands: its
/// link was answered to whoever invited. Once the relay itself fails (it cannot be reached, times
/// out or refuses for now), the rest are not tried. Answers whether each was sent, in order.
pub async fn email_invitations(
    pool: &PgPool,
    tenant: &str,
    made: &[(Invitation, String)],
) -> Vec<bool> {
    let (Ok(url), Ok(from)) = (
        std::env::var("RUNTARA_SMTP_URL"),
        std::env::var("RUNTARA_MAIL_FROM"),
    ) else {
        return vec![false; made.len()];
    };
    email_invitations_with_smtp(pool, tenant, made, &url, &from).await
}

/// Like [`email_invitations`], taking SMTP relay URL and sender address
/// explicitly so tests never mutate `RUNTARA_SMTP_URL` / `RUNTARA_MAIL_FROM`.
pub async fn email_invitations_with_smtp(
    pool: &PgPool,
    tenant: &str,
    made: &[(Invitation, String)],
    url: &str,
    from: &str,
) -> Vec<bool> {
    use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
    let transport = match AsyncSmtpTransport::<Tokio1Executor>::from_url(url) {
        Ok(builder) => builder.timeout(Some(SMTP_TIMEOUT)).build(),
        Err(_) => {
            tracing::error!(
                "RUNTARA_SMTP_URL is not a valid SMTP URL; invitations are not emailed"
            );
            return vec![false; made.len()];
        }
    };
    let Ok(from) = from.parse::<lettre::message::Mailbox>() else {
        tracing::error!("RUNTARA_MAIL_FROM is not an address; invitations are not emailed");
        return vec![false; made.len()];
    };
    let tenant_name: Option<String> =
        sqlx::query_scalar("SELECT name FROM workspaces WHERE org_id = $1")
            .bind(tenant)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
    let tenant_name = tenant_name.unwrap_or_else(|| tenant.to_owned());
    let mut sent = Vec::with_capacity(made.len());
    let mut relay_failed = false;
    for (invitation, token) in made {
        if relay_failed {
            sent.push(false);
            continue;
        }
        let message = invitation.email.parse().ok().and_then(|to| {
            Message::builder()
                .from(from.clone())
                .to(to)
                .subject(format!("You're invited to {tenant_name} on Runtara"))
                .body(format!(
                    "You are invited to join {tenant_name} on Runtara as {role}.\n\n\
                     Accept the invitation, signed in as {email}:\n{link}\n\n\
                     The link works until {expires}. If you did not expect this, ignore it.\n",
                    role = invitation.role.as_str(),
                    email = invitation.email,
                    link = accept_link(tenant, token),
                    expires = invitation.expires_at.format("%Y-%m-%d %H:%M UTC"),
                ))
                .ok()
        });
        let ok = match message {
            // lettre's own timeout bounds the connect alone; a relay that takes the connection
            // and never answers is bounded here.
            Some(message) => {
                match tokio::time::timeout(SMTP_TIMEOUT, transport.send(message)).await {
                    Ok(Ok(_)) => true,
                    Ok(Err(error)) => {
                        tracing::warn!(tenant_id = %tenant, invitation = %invitation.id, %error, "an invitation was not emailed");
                        // A permanent refusal may be this recipient's alone; anything else is the
                        // relay's, and the next invitation would only wait for it again.
                        relay_failed = !error.is_permanent();
                        false
                    }
                    Err(_) => {
                        tracing::warn!(tenant_id = %tenant, invitation = %invitation.id, "an invitation was not emailed: the SMTP relay did not answer in time");
                        relay_failed = true;
                        false
                    }
                }
            }
            None => false,
        };
        sent.push(ok);
    }
    sent
}

/// What the caller's identity provider vouches for, asked of its `userinfo` endpoint with the
/// bearer token the caller presented. Read by the engine itself: who accepts an invitation is
/// never the API's word.
pub async fn vouched() -> Result<Vouched, MembersError> {
    use std::sync::OnceLock;
    static USERINFO: OnceLock<String> = OnceLock::new();
    let unavailable = |why: String| {
        tracing::warn!(%why, "the identity provider could not vouch for the caller");
        MembersError::forbidden(
            "email_not_verified",
            "Your identity provider did not confirm your email.",
        )
    };
    let bearer = crate::auth::presented::presented()
        .and_then(|presented| {
            presented
                .headers()
                .get(axum::http::header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        })
        .ok_or_else(|| unavailable("no bearer token was presented".into()))?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|error| unavailable(error.to_string()))?;
    let endpoint = match USERINFO.get() {
        Some(endpoint) => endpoint.clone(),
        None => {
            let issuer = std::env::var("OAUTH2_ISSUER")
                .map_err(|_| unavailable("OAUTH2_ISSUER is not set".into()))?;
            let discovery: serde_json::Value = client
                .get(format!(
                    "{}/.well-known/openid-configuration",
                    issuer.trim_end_matches('/')
                ))
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|error| unavailable(error.to_string()))?
                .json()
                .await
                .map_err(|error| unavailable(error.to_string()))?;
            let endpoint = discovery["userinfo_endpoint"]
                .as_str()
                .ok_or_else(|| unavailable("discovery names no userinfo_endpoint".into()))?
                .to_owned();
            let _ = USERINFO.set(endpoint.clone());
            endpoint
        }
    };
    let info: serde_json::Value = client
        .get(endpoint)
        .header(axum::http::header::AUTHORIZATION, bearer)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| unavailable(error.to_string()))?
        .json()
        .await
        .map_err(|error| unavailable(error.to_string()))?;
    let verified = info["email_verified"].as_bool() == Some(true)
        || info["email_verified"].as_str() == Some("true");
    Ok(Vouched {
        email: verified
            .then(|| info["email"].as_str().map(str::to_owned))
            .flatten(),
        name: info["name"].as_str().map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emails_are_normalized_or_refused() {
        assert_eq!(
            normalize_email("  Ada@Acme.COM ").as_deref(),
            Some("ada@acme.com")
        );
        for bad in [
            "",
            "ada",
            "ada@",
            "@acme.com",
            "ada@acme",
            "a da@acme.com",
            "a@b@c.com",
            "ada@.com",
        ] {
            assert_eq!(normalize_email(bad), None, "{bad}");
        }
    }

    #[test]
    fn an_admin_cannot_touch_an_owner() {
        assert!(may_touch(Role::Admin, Role::Owner).is_err());
        assert!(may_touch(Role::Owner, Role::Owner).is_ok());
        assert!(may_touch(Role::Admin, Role::Member).is_ok());
    }

    #[test]
    fn a_link_names_its_tenant_and_token() {
        let link = accept_link("acme", "abc");
        assert!(
            link.ends_with("/invitations/accept?tenant=acme&token=abc"),
            "{link}"
        );
        assert_eq!(token_hash("abc").len(), 64);
    }
}

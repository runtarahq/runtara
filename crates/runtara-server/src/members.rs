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
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct MyTenant {
    pub id: String,
    pub name: Option<String>,
    #[schema(value_type = crate::api::dto::people::MemberRole)]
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

pub use runtara_admin::members::{
    INVITATION_DAYS, MembersError, accept_link, accept_link_for, normalize_email, seat, token_hash,
};

/// The status and plain `{ error, code, message }` body a [`MembersError`] is
/// answered with.
pub fn into_http(
    error: MembersError,
) -> (
    axum::http::StatusCode,
    crate::api::dto::people::PlainErrorResponse,
) {
    use crate::api::dto::people::PlainErrorResponse as Body;
    use axum::http::StatusCode;
    match error {
        MembersError::NotFound(message) => {
            (StatusCode::NOT_FOUND, Body::with_code("not_found", message))
        }
        MembersError::Invalid { code, message } => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Body::with_code(code, message),
        ),
        MembersError::Forbidden { code, message } => {
            (StatusCode::FORBIDDEN, Body::with_code(code, message))
        }
        MembersError::Conflict { code, message } => {
            (StatusCode::CONFLICT, Body::with_code(code, message))
        }
        MembersError::Internal(message) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Body::with_code("internal_error", message),
        ),
    }
}

fn rank(role: Role) -> u8 {
    role.rank()
}

fn member_role(role: Role) -> MemberRole {
    MemberRole::parse(role.as_str()).unwrap_or(MemberRole::Member)
}

fn parse_role(raw: &str) -> Result<Role, MembersError> {
    Role::from_wire(raw.trim()).ok_or_else(|| MembersError::invalid("invalid_role", "Pick a role."))
}

use runtara_admin::members::lock;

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

/// Send each new invitation's link to its email, where an SMTP relay is configured
/// (`RUNTARA_SMTP_URL`, `RUNTARA_MAIL_FROM`). Delegates to
/// [`runtara_admin::members::email_invitations_from_env`].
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
    let targets: Vec<(runtara_admin::members::EmailTarget, String)> = made
        .iter()
        .map(|(invitation, token)| {
            (
                runtara_admin::members::EmailTarget {
                    id: invitation.id.clone(),
                    email: invitation.email.clone(),
                    role: Role::from_wire(invitation.role.as_str()).unwrap_or(Role::Member),
                    expires_at: invitation.expires_at,
                },
                token.clone(),
            )
        })
        .collect();
    let smtp = runtara_admin::members::SmtpConfig {
        url: url.to_owned(),
        from: from.to_owned(),
    };
    runtara_admin::members::email_invitations_with(pool, tenant, Some(&smtp), None, &targets).await
}

/// What the caller's identity provider vouches for when accepting an invitation.
/// Read by the engine itself: who accepts an invitation is never the API's word.
///
/// - [`EmailVouchPolicy::OidcUserinfo`]: asks the issuer's `userinfo` endpoint
///   with the `Authorization` bearer token the caller presented.
/// - [`EmailVouchPolicy::JwtClaim`]: trusts the verified JWT's `email` claim
///   (`OAUTH2_TRUST_JWT_EMAIL=true`), refusing non-JWT callers and tokens that
///   explicitly carry `email_verified: false`.
/// - [`EmailVouchPolicy::Disabled`]: refuses invitation acceptance.
pub async fn vouched_for(
    caller: &AuthContext,
    policy: crate::auth::EmailVouchPolicy,
) -> Result<Vouched, MembersError> {
    let unavailable = |why: String| {
        tracing::warn!(%why, "the identity provider could not vouch for the caller");
        MembersError::forbidden(
            "email_not_verified",
            "Your identity provider did not confirm your email.",
        )
    };
    match policy {
        crate::auth::EmailVouchPolicy::Disabled => Err(unavailable(
            "invitation email vouching is disabled in this auth configuration".into(),
        )),
        crate::auth::EmailVouchPolicy::JwtClaim {
            require_verified_claim,
        } => {
            if caller.auth_method != crate::auth::AuthMethod::Jwt {
                return Err(unavailable(
                    "OAUTH2_TRUST_JWT_EMAIL requires a JWT-authenticated caller".into(),
                ));
            }
            if require_verified_claim {
                if caller.email_verified != Some(true) {
                    return Err(unavailable(
                        "JWT email_verified claim must be true when using Authorization OIDC"
                            .into(),
                    ));
                }
            } else if caller.email_verified == Some(false) {
                return Err(unavailable(
                    "JWT email_verified claim is explicitly false".into(),
                ));
            }
            Ok(Vouched {
                email: caller.email.clone(),
                name: caller.name.clone(),
            })
        }
        crate::auth::EmailVouchPolicy::OidcUserinfo => vouched().await,
    }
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

    #[tokio::test]
    async fn vouched_for_jwt_claim_honors_method_and_email_verified() {
        use crate::auth::{AuthMethod, EmailVouchPolicy};

        let mut jwt_caller = AuthContext::new("acme".into(), "sub-1".into(), AuthMethod::Jwt);
        jwt_caller.email = Some("alice@acme.test".into());
        jwt_caller.name = Some("Alice".into());

        let proxy_jwt = EmailVouchPolicy::JwtClaim {
            require_verified_claim: false,
        };
        let standard_jwt = EmailVouchPolicy::JwtClaim {
            require_verified_claim: true,
        };

        // GCP IAP / Cloudflare Access omit `email_verified` (`None`): accepted under
        // custom proxy header (`require_verified_claim: false`), refused under standard
        // Authorization OIDC (`require_verified_claim: true`).
        let v = vouched_for(&jwt_caller, proxy_jwt)
            .await
            .expect("missing email_verified is allowed for proxy-signed JWT header");
        assert_eq!(v.email.as_deref(), Some("alice@acme.test"));
        assert_eq!(v.name.as_deref(), Some("Alice"));
        assert!(matches!(
            vouched_for(&jwt_caller, standard_jwt).await,
            Err(MembersError::Forbidden { ref code, .. }) if code == "email_not_verified"
        ));

        // Explicit `email_verified: true` is accepted by both.
        jwt_caller.email_verified = Some(true);
        assert!(vouched_for(&jwt_caller, proxy_jwt).await.is_ok());
        assert!(vouched_for(&jwt_caller, standard_jwt).await.is_ok());

        // Explicit `email_verified: false` is refused by both.
        jwt_caller.email_verified = Some(false);
        assert!(matches!(
            vouched_for(&jwt_caller, proxy_jwt).await,
            Err(MembersError::Forbidden { ref code, .. }) if code == "email_not_verified"
        ));
        assert!(matches!(
            vouched_for(&jwt_caller, standard_jwt).await,
            Err(MembersError::Forbidden { ref code, .. }) if code == "email_not_verified"
        ));

        // API keys are never accepted under JwtClaim.
        let mut api_key = AuthContext::new("acme".into(), "sub-1".into(), AuthMethod::ApiKey);
        api_key.email = Some("alice@acme.test".into());
        assert!(matches!(
            vouched_for(&api_key, proxy_jwt).await,
            Err(MembersError::Forbidden { ref code, .. }) if code == "email_not_verified"
        ));

        // Disabled always refuses.
        jwt_caller.email_verified = Some(true);
        assert!(matches!(
            vouched_for(&jwt_caller, EmailVouchPolicy::Disabled).await,
            Err(MembersError::Forbidden { ref code, .. }) if code == "email_not_verified"
        ));
    }
}

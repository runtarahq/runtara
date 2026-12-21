// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Platform-level tenant membership and invitations.
//!
//! Every database operation binds `runtara.tenant_id` transaction-locally so
//! callers using a non-superuser, `NOBYPASSRLS` PostgreSQL role work cleanly
//! under `FORCE ROW LEVEL SECURITY`.

use chrono::{DateTime, Duration, Utc};
use sha2::Digest;
use sqlx::PgPool;

use crate::role::Role;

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
    pub fn invalid(code: &str, message: impl Into<String>) -> Self {
        Self::Invalid {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn forbidden(code: &str, message: impl Into<String>) -> Self {
        Self::Forbidden {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn conflict(code: &str, message: impl Into<String>) -> Self {
        Self::Conflict {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for MembersError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(message) | Self::Internal(message) => f.write_str(message),
            Self::Invalid { code, message }
            | Self::Forbidden { code, message }
            | Self::Conflict { code, message } => write!(f, "{code}: {message}"),
        }
    }
}

impl std::error::Error for MembersError {}

impl From<sqlx::Error> for MembersError {
    fn from(error: sqlx::Error) -> Self {
        Self::Internal(error.to_string())
    }
}

/// An invitation created by the platform (never stored in plaintext; `token`
/// and `link` are returned once).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformInvite {
    pub id: String,
    pub email: String,
    pub role: Role,
    pub space_id: Option<String>,
    pub invited_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub token: String,
    pub link: String,
}

/// The fields needed to email an invitation link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailTarget {
    pub id: String,
    pub email: String,
    pub role: Role,
    pub expires_at: DateTime<Utc>,
}

impl From<&PlatformInvite> for EmailTarget {
    fn from(invite: &PlatformInvite) -> Self {
        Self {
            id: invite.id.clone(),
            email: invite.email.clone(),
            role: invite.role,
            expires_at: invite.expires_at,
        }
    }
}

/// SMTP relay configuration (`RUNTARA_SMTP_URL`, `RUNTARA_MAIL_FROM`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmtpConfig {
    pub url: String,
    pub from: String,
}

impl SmtpConfig {
    /// Reads `RUNTARA_SMTP_URL` and `RUNTARA_MAIL_FROM` from the environment;
    /// returns `None` when either is unset or empty.
    pub fn from_env() -> Option<Self> {
        let url = std::env::var("RUNTARA_SMTP_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())?;
        let from = std::env::var("RUNTARA_MAIL_FROM")
            .ok()
            .filter(|v| !v.trim().is_empty())?;
        Some(Self { url, from })
    }
}

/// An email as invitations keep it: trimmed and lowercased, or `None` if it is
/// not one.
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

/// The link an invitation is accepted by, rooted at `ui_public_url` (empty
/// string produces a relative `/invitations/accept?...` link).
pub fn accept_link_for(ui_public_url: &str, tenant: &str, token: &str) -> String {
    format!(
        "{}/invitations/accept?tenant={}&token={}",
        ui_public_url.trim_end_matches('/'),
        urlencoding::encode(tenant),
        token
    )
}

/// The link an invitation is accepted by, reading `RUNTARA_UI_PUBLIC_URL` from
/// the environment.
pub fn accept_link(tenant: &str, token: &str) -> String {
    let base = std::env::var("RUNTARA_UI_PUBLIC_URL").unwrap_or_default();
    accept_link_for(&base, tenant, token)
}

/// Transaction-scoped advisory lock serializing membership mutations for
/// `tenant`.
pub async fn lock(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('members:' || $1, 0))")
        .bind(tenant)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Seat `user_id` in `tenant` directly, as `role`: the platform's own act
/// (`runtara-server members add`), for a subject already known, such as a paid
/// signup's payer.
pub async fn seat(
    pool: &PgPool,
    tenant: &str,
    user_id: &str,
    email: &str,
    name: Option<&str>,
    role: Role,
) -> Result<(), MembersError> {
    let mut tx = pool.begin().await?;
    crate::set_tenant_scope(&mut tx, tenant).await?;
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

/// Create a platform invitation for `email` to join `tenant` as `role`.
///
/// Replaces any existing open or expired invitation for the same email (so an
/// operator can reissue a lost first-owner link). Returns `MembersError::Conflict`
/// if `email` is already an active member of `tenant`, or `MembersError::Invalid`
/// if `email` is not a valid email address.
///
/// `ui_public_url` overrides `RUNTARA_UI_PUBLIC_URL` when `Some`.
pub async fn platform_invite(
    pool: &PgPool,
    tenant: &str,
    email: &str,
    role: Role,
    space_id: Option<&str>,
    ui_public_url: Option<&str>,
) -> Result<PlatformInvite, MembersError> {
    let email = normalize_email(email)
        .ok_or_else(|| MembersError::invalid("invalid_email", "Enter a valid email address."))?;
    let space_id = space_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut tx = pool.begin().await?;
    crate::set_tenant_scope(&mut tx, tenant).await?;
    lock(&mut tx, tenant).await?;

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

    let member: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM workspace_members \
         WHERE org_id = $1 AND lower(email) = $2 AND removed_at IS NULL)",
    )
    .bind(tenant)
    .bind(&email)
    .fetch_one(&mut *tx)
    .await?;
    if member {
        return Err(MembersError::conflict(
            "already_member",
            format!("{email} is already a member of {tenant}."),
        ));
    }

    sqlx::query(
        "DELETE FROM workspace_invitations \
         WHERE org_id = $1 AND lower(email) = $2 AND accepted_at IS NULL",
    )
    .bind(tenant)
    .bind(&email)
    .execute(&mut *tx)
    .await?;

    let now = Utc::now();
    let expires_at = now + Duration::days(INVITATION_DAYS);
    let token = hex::encode(rand::random::<[u8; 32]>());
    let id = format!("inv_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(
        "INSERT INTO workspace_invitations \
             (id, org_id, email, role, space_id, token_sha256, invited_by, created_at, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, NULL, $7, $8)",
    )
    .bind(&id)
    .bind(tenant)
    .bind(&email)
    .bind(role.as_str())
    .bind(&space_id)
    .bind(token_hash(&token))
    .bind(now)
    .bind(expires_at)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let link = match ui_public_url {
        Some(base) => accept_link_for(base, tenant, &token),
        None => accept_link(tenant, &token),
    };
    crate::audit::emit(
        pool,
        tenant,
        None,
        crate::audit::AuditEvent::new("invitation.create")
            .resource("invitation", id.clone())
            .payload(serde_json::json!({ "email": email, "role": role.as_str() })),
    )
    .await;

    Ok(PlatformInvite {
        id,
        email,
        role,
        space_id,
        invited_at: now,
        expires_at,
        token,
        link,
    })
}

/// How long sending one invitation through the SMTP relay may take, connect
/// included.
#[cfg(feature = "smtp")]
const SMTP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Send each invitation's accept link to its email through `smtp`.
///
/// Best-effort: failures are logged and the invitation stands. Once the relay
/// itself fails transiently, remaining invitations are skipped. Answers whether
/// each was sent, in order.
#[cfg(feature = "smtp")]
pub async fn email_invitations_with(
    pool: &PgPool,
    tenant: &str,
    smtp: Option<&SmtpConfig>,
    ui_public_url: Option<&str>,
    made: &[(EmailTarget, String)],
) -> Vec<bool> {
    use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
    let Some(smtp) = smtp else {
        return vec![false; made.len()];
    };
    let transport = match AsyncSmtpTransport::<Tokio1Executor>::from_url(&smtp.url) {
        Ok(builder) => builder.timeout(Some(SMTP_TIMEOUT)).build(),
        Err(_) => {
            tracing::error!(
                "RUNTARA_SMTP_URL is not a valid SMTP URL; invitations are not emailed"
            );
            return vec![false; made.len()];
        }
    };
    let Ok(from) = smtp.from.parse::<lettre::message::Mailbox>() else {
        tracing::error!("RUNTARA_MAIL_FROM is not an address; invitations are not emailed");
        return vec![false; made.len()];
    };
    let tenant_name: Option<String> = async {
        let mut tx = pool.begin().await.ok()?;
        crate::set_tenant_scope(&mut tx, tenant).await.ok()?;
        let name: Option<String> =
            sqlx::query_scalar("SELECT name FROM workspaces WHERE org_id = $1")
                .bind(tenant)
                .fetch_optional(&mut *tx)
                .await
                .ok()
                .flatten();
        let _ = tx.commit().await;
        name
    }
    .await;
    let tenant_name = tenant_name.unwrap_or_else(|| tenant.to_owned());
    let mut sent = Vec::with_capacity(made.len());
    let mut relay_failed = false;
    for (invitation, token) in made {
        if relay_failed {
            sent.push(false);
            continue;
        }
        let link = match ui_public_url {
            Some(base) => accept_link_for(base, tenant, token),
            None => accept_link(tenant, token),
        };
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
                    expires = invitation.expires_at.format("%Y-%m-%d %H:%M UTC"),
                ))
                .ok()
        });
        let ok = match message {
            Some(message) => {
                match tokio::time::timeout(SMTP_TIMEOUT, transport.send(message)).await {
                    Ok(Ok(_)) => true,
                    Ok(Err(error)) => {
                        tracing::warn!(tenant_id = %tenant, invitation = %invitation.id, %error, "an invitation was not emailed");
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

/// Send each invitation's link using `RUNTARA_SMTP_URL`, `RUNTARA_MAIL_FROM`,
/// and `RUNTARA_UI_PUBLIC_URL` from the environment.
#[cfg(feature = "smtp")]
pub async fn email_invitations_from_env(
    pool: &PgPool,
    tenant: &str,
    made: &[(EmailTarget, String)],
) -> Vec<bool> {
    let smtp = SmtpConfig::from_env();
    email_invitations_with(pool, tenant, smtp.as_ref(), None, made).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_normalization_and_accept_link() {
        assert_eq!(
            normalize_email("  Ada@Acme.Test "),
            Some("ada@acme.test".to_owned())
        );
        assert_eq!(normalize_email("not-an-email"), None);
        assert_eq!(normalize_email("a@.example.com"), None);
        assert_eq!(normalize_email("a b@example.com"), None);

        assert_eq!(
            accept_link_for("https://app.runtara.com/", "acme-1", "tok123"),
            "https://app.runtara.com/invitations/accept?tenant=acme-1&token=tok123"
        );
        assert_eq!(token_hash("abc").len(), 64);
    }
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Who belongs to a tenant: invitations, accepting them, roles and removal, against a real
//! database. The rules are the ones runtara-cloud's customer plane held.
//!
//! Requires `db-integration-tests` and `TEST_RUNTARA_SERVER_DATABASE_URL`.

use runtara_server::api::dto::people::{InviteRequest, MemberRole, SkippedReason};
use runtara_server::auth::{AuthContext, AuthMethod};
use runtara_server::authz::Role;
use runtara_server::members::{self, MembersError, Vouched};
use runtara_store_postgres::tenant_scope::scoped;
use sqlx::PgPool;
use uuid::Uuid;

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

async fn setup_pool() -> PgPool {
    let url = std::env::var("TEST_RUNTARA_SERVER_DATABASE_URL")
        .expect("db-integration-tests requires TEST_RUNTARA_SERVER_DATABASE_URL");
    let pool = PgPool::connect(&url).await.expect("connect");
    MIGRATOR.run(&pool).await.expect("migrate");
    pool
}

fn caller(tenant: &str, user: &str) -> AuthContext {
    AuthContext::new(tenant.to_owned(), user.to_owned(), AuthMethod::Jwt)
}

fn vouched(email: &str) -> Vouched {
    Vouched {
        email: Some(email.to_owned()),
        name: Some(email.split('@').next().unwrap().to_owned()),
    }
}

fn token_of(link: &str) -> String {
    link.rsplit("token=").next().unwrap().to_owned()
}

async fn invite(
    pool: &PgPool,
    tenant: &str,
    by: &str,
    email: &str,
    role: &str,
) -> Result<String, MembersError> {
    let (answer, _) = scoped(
        tenant.to_owned(),
        members::invite(
            pool,
            tenant,
            Some(&caller(tenant, by)),
            InviteRequest {
                emails: vec![email.to_owned()],
                role: role.to_owned(),
                space_id: None,
            },
        ),
    )
    .await?;
    Ok(token_of(
        answer.invitations[0]
            .link
            .as_deref()
            .expect("a new invitation has its link"),
    ))
}

async fn accept(
    pool: &PgPool,
    tenant: &str,
    user: &str,
    email: &str,
    token: &str,
) -> Result<MemberRole, MembersError> {
    scoped(
        tenant.to_owned(),
        members::accept(pool, tenant, &caller(tenant, user), &vouched(email), token),
    )
    .await
    .map(|accepted| accepted.role)
}

async fn role(pool: &PgPool, tenant: &str, user: &str) -> Option<Role> {
    members::role_of(pool, tenant, user).await.unwrap()
}

#[tokio::test]
async fn invitations_make_members_and_every_change_is_checked_on_the_next_request() {
    let pool = setup_pool().await;
    let tenant = format!("mem-{}", Uuid::new_v4().simple());
    scoped(
        tenant.clone(),
        members::seat(
            &pool,
            &tenant,
            "u_owner",
            "owner@acme.test",
            None,
            Role::Owner,
        ),
    )
    .await
    .unwrap();
    assert_eq!(role(&pool, &tenant, "u_owner").await, Some(Role::Owner));
    assert_eq!(role(&pool, &tenant, "u_stranger").await, None);

    // An invitation is accepted by the verified email it was sent to, once.
    let token = invite(&pool, &tenant, "u_owner", " Bob@Acme.TEST ", "admin")
        .await
        .unwrap();
    let refused = accept(&pool, &tenant, "u_eve", "eve@acme.test", &token)
        .await
        .unwrap_err();
    assert!(
        matches!(refused, MembersError::Forbidden { ref code, ref message } if code == "email_mismatch"
            && message.contains("eve@acme.test") && !message.contains("bob"))
    );
    let unverified = scoped(
        tenant.clone(),
        members::accept(
            &pool,
            &tenant,
            &caller(&tenant, "u_bob"),
            &Vouched::default(),
            &token,
        ),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(unverified, MembersError::Forbidden { ref code, .. } if code == "email_not_verified")
    );
    assert_eq!(
        accept(&pool, &tenant, "u_bob", "bob@acme.test", &token)
            .await
            .unwrap(),
        MemberRole::Admin
    );
    assert_eq!(role(&pool, &tenant, "u_bob").await, Some(Role::Admin));
    // Reopening one's own link answers where it took them; anyone else's is refused.
    assert_eq!(
        accept(&pool, &tenant, "u_bob", "bob@acme.test", &token)
            .await
            .unwrap(),
        MemberRole::Admin
    );
    let again = accept(&pool, &tenant, "u_eve", "bob@acme.test", &token)
        .await
        .unwrap_err();
    assert!(matches!(again, MembersError::Conflict { ref code, .. } if code == "already_accepted"));
    let withdrawn = accept(&pool, &tenant, "u_bob", "bob@acme.test", "no-such-token")
        .await
        .unwrap_err();
    assert!(
        matches!(withdrawn, MembersError::NotFound(ref message) if message.contains("withdrawn"))
    );

    // A member is skipped; a viewer invites no one; an admin makes no owner.
    let (answer, _) = scoped(
        tenant.clone(),
        members::invite(
            &pool,
            &tenant,
            Some(&caller(&tenant, "u_owner")),
            InviteRequest {
                emails: vec![
                    "bob@acme.test".into(),
                    "not-an-email".into(),
                    "cy@acme.test".into(),
                    "CY@acme.test".into(),
                ],
                role: "viewer".into(),
                space_id: None,
            },
        ),
    )
    .await
    .unwrap();
    let reasons: Vec<_> = answer
        .skipped
        .iter()
        .map(|s| (s.email.as_str(), s.reason))
        .collect();
    assert_eq!(
        reasons,
        [
            ("bob@acme.test", SkippedReason::Member),
            ("not-an-email", SkippedReason::Invalid),
            ("cy@acme.test", SkippedReason::Invited)
        ]
    );
    let cy = token_of(answer.invitations[0].link.as_deref().unwrap());
    accept(&pool, &tenant, "u_cy", "cy@acme.test", &cy)
        .await
        .unwrap();
    assert!(matches!(
        invite(&pool, &tenant, "u_cy", "dan@acme.test", "member").await,
        Err(MembersError::Forbidden { .. })
    ));
    assert!(matches!(
        invite(&pool, &tenant, "u_bob", "dan@acme.test", "owner").await,
        Err(MembersError::Forbidden { .. })
    ));

    // An admin manages members but not owners; a tenant keeps an owner.
    let as_bob = caller(&tenant, "u_bob");
    scoped(
        tenant.clone(),
        members::set_role(&pool, &tenant, &as_bob, "u_cy", "member"),
    )
    .await
    .unwrap();
    assert_eq!(role(&pool, &tenant, "u_cy").await, Some(Role::Member));
    assert!(matches!(
        scoped(
            tenant.clone(),
            members::set_role(&pool, &tenant, &as_bob, "u_owner", "admin")
        )
        .await,
        Err(MembersError::Forbidden { .. })
    ));
    let as_owner = caller(&tenant, "u_owner");
    assert!(matches!(
        scoped(tenant.clone(), members::remove(&pool, &tenant, &as_owner, "u_owner")).await,
        Err(MembersError::Conflict { ref code, .. }) if code == "last_owner"
    ));

    // An invitation lapses when its inviter can no longer grant it.
    let lapsing = invite(&pool, &tenant, "u_bob", "eli@acme.test", "member")
        .await
        .unwrap();
    scoped(
        tenant.clone(),
        members::set_role(&pool, &tenant, &as_owner, "u_bob", "member"),
    )
    .await
    .unwrap();
    let lapsed = accept(&pool, &tenant, "u_eli", "eli@acme.test", &lapsing)
        .await
        .unwrap_err();
    assert!(
        matches!(lapsed, MembersError::Conflict { ref code, .. } if code == "invitation_lapsed")
    );

    // Removed: no role on the next request, their keys revoked, their row kept.
    sqlx::query(
        "INSERT INTO api_keys (id, org_id, name, key_prefix, key_hash, created_by, issuing_user_id) \
         VALUES ($1, $2, 'k', 'rt_x', $3, 'u_cy', 'u_cy')",
    )
    .bind(Uuid::new_v4())
    .bind(&tenant)
    .bind(Uuid::new_v4().to_string())
    .execute(&pool)
    .await
    .unwrap();
    scoped(
        tenant.clone(),
        members::remove(&pool, &tenant, &as_owner, "u_cy"),
    )
    .await
    .unwrap();
    assert_eq!(role(&pool, &tenant, "u_cy").await, None);
    let live_keys: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM api_keys WHERE org_id = $1 AND issuing_user_id = 'u_cy' AND NOT is_revoked",
    )
    .bind(&tenant)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(live_keys, 0);
    let kept: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM workspace_members WHERE org_id = $1 AND user_id = 'u_cy' AND removed_at IS NOT NULL",
    )
    .bind(&tenant)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(kept, 1);

    // The audit trail says who did what.
    let events: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT event_type FROM audit_events WHERE tenant_id = $1 ORDER BY 1",
    )
    .bind(&tenant)
    .fetch_all(&pool)
    .await
    .unwrap();
    for expected in [
        "invitation.create",
        "member.add",
        "member.remove",
        "member.role_change",
    ] {
        assert!(
            events.iter().any(|e| e == expected),
            "{expected} in {events:?}"
        );
    }
}

/// The platform's invitation (`runtara-server invite`, no caller).
async fn platform_invite(pool: &PgPool, tenant: &str, email: &str) -> String {
    let (answer, _) = scoped(
        tenant.to_owned(),
        members::invite(
            pool,
            tenant,
            None,
            InviteRequest {
                emails: vec![email.to_owned()],
                role: "owner".into(),
                space_id: None,
            },
        ),
    )
    .await
    .unwrap();
    assert!(answer.skipped.is_empty(), "{:?}", answer.skipped);
    token_of(answer.invitations[0].link.as_deref().unwrap())
}

#[tokio::test]
async fn the_platform_reissues_an_open_invitation_and_a_member_does_not() {
    let pool = setup_pool().await;
    let tenant = format!("t_{}", Uuid::new_v4().simple());

    // A first owner's link was lost: the platform's next invitation replaces it.
    let lost = platform_invite(&pool, &tenant, "ada@acme.test").await;
    let reissued = platform_invite(&pool, &tenant, "Ada@Acme.test").await;
    assert_ne!(lost, reissued);
    assert!(matches!(
        accept(&pool, &tenant, "u_ada", "ada@acme.test", &lost).await,
        Err(MembersError::NotFound(_))
    ));
    accept(&pool, &tenant, "u_ada", "ada@acme.test", &reissued)
        .await
        .unwrap();

    // A member's invitation still skips an email already invited.
    invite(&pool, &tenant, "u_ada", "bob@acme.test", "member")
        .await
        .unwrap();
    let (answer, _) = scoped(
        tenant.clone(),
        members::invite(
            &pool,
            &tenant,
            Some(&caller(&tenant, "u_ada")),
            InviteRequest {
                emails: vec!["bob@acme.test".into()],
                role: "member".into(),
                space_id: None,
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(answer.skipped[0].reason, SkippedReason::Invited);

    // A member is never invited again, by the platform either.
    let (answer, _) = scoped(
        tenant.clone(),
        members::invite(
            &pool,
            &tenant,
            None,
            InviteRequest {
                emails: vec!["ada@acme.test".into()],
                role: "owner".into(),
                space_id: None,
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(answer.skipped[0].reason, SkippedReason::Member);
}

#[tokio::test]
async fn a_callers_tenants_are_their_memberships_with_names() {
    let pool = setup_pool().await;
    let user = format!("u_{}", Uuid::new_v4().simple());
    let first = format!("mem-a-{}", Uuid::new_v4().simple());
    let second = format!("mem-b-{}", Uuid::new_v4().simple());
    let gone = format!("mem-c-{}", Uuid::new_v4().simple());
    for (tenant, role) in [
        (&first, Role::Viewer),
        (&second, Role::Owner),
        (&gone, Role::Member),
    ] {
        scoped(
            tenant.clone(),
            members::seat(&pool, tenant, &user, "x@acme.test", None, role),
        )
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO workspaces (org_id, name, top_space_id) VALUES ($1, 'Acme', 'sp_top')",
    )
    .bind(&second)
    .execute(&pool)
    .await
    .unwrap();
    scoped(
        gone.clone(),
        members::seat(&pool, &gone, "u_boss", "boss@acme.test", None, Role::Owner),
    )
    .await
    .unwrap();
    scoped(
        gone.clone(),
        members::remove(&pool, &gone, &caller(&gone, "u_boss"), &user),
    )
    .await
    .unwrap();

    let tenants = members::tenants_of(&pool, &user).await.unwrap();
    let listed: Vec<_> = tenants
        .iter()
        .map(|t| (t.id.as_str(), t.name.as_deref(), t.role))
        .collect();
    assert_eq!(
        listed,
        [
            (second.as_str(), Some("Acme"), Role::Owner),
            (first.as_str(), None, Role::Viewer)
        ]
    );
}

#[tokio::test]
async fn a_member_and_their_invitations_are_named_by_the_member_record() {
    let pool = setup_pool().await;
    let tenant = format!("mem-n-{}", Uuid::new_v4().simple());
    scoped(
        tenant.clone(),
        members::seat(
            &pool,
            &tenant,
            "u_owner",
            "owner@acme.test",
            Some("Olga Owner"),
            Role::Owner,
        ),
    )
    .await
    .unwrap();
    let membership = members::member_of(&pool, &tenant, "u_owner")
        .await
        .unwrap()
        .expect("a member");
    assert_eq!(membership.role, Role::Owner);
    assert_eq!(membership.name.as_deref(), Some("Olga Owner"));
    assert_eq!(membership.email.as_deref(), Some("owner@acme.test"));

    invite(&pool, &tenant, "u_owner", "bob@acme.test", "member")
        .await
        .unwrap();
    let repo = runtara_server::api::repositories::spaces::SpaceRepository::new(pool.clone());
    let listed = scoped(tenant.clone(), repo.list_invitations(&tenant))
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].invited_by.as_deref(), Some("u_owner"));
    assert_eq!(listed[0].invited_by_name.as_deref(), Some("Olga Owner"));
}

#[tokio::test]
async fn any_member_may_leave_but_the_last_owner() {
    let pool = setup_pool().await;
    let tenant = format!("mem-l-{}", Uuid::new_v4().simple());
    for (user, role) in [("u_owner", Role::Owner), ("u_viewer", Role::Viewer)] {
        scoped(
            tenant.clone(),
            members::seat(
                &pool,
                &tenant,
                user,
                &format!("{user}@acme.test"),
                None,
                role,
            ),
        )
        .await
        .unwrap();
    }
    scoped(
        tenant.clone(),
        members::leave(&pool, &tenant, &caller(&tenant, "u_viewer")),
    )
    .await
    .unwrap();
    assert_eq!(role(&pool, &tenant, "u_viewer").await, None);
    assert!(matches!(
        scoped(
            tenant.clone(),
            members::leave(&pool, &tenant, &caller(&tenant, "u_viewer"))
        )
        .await,
        Err(MembersError::NotFound(_))
    ));
    assert!(matches!(
        scoped(tenant.clone(), members::leave(&pool, &tenant, &caller(&tenant, "u_owner"))).await,
        Err(MembersError::Conflict { ref code, .. }) if code == "last_owner"
    ));
}

/// A relay that takes the connection and never answers costs one timeout, not one per
/// invitation, and the invitations stand, marked as not emailed.
#[tokio::test]
async fn a_relay_that_never_answers_is_given_up_on_once() {
    let pool = setup_pool().await;
    let tenant = format!("t_{}", Uuid::new_v4().simple());

    // Accepts connections and says nothing: the SMTP greeting never comes.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    let held = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((socket, _)) = silent.accept().await {
            open.push(socket);
        }
    });
    // SAFETY: only invitation email reads these variables, and they are
    // removed again below.
    unsafe {
        std::env::set_var("RUNTARA_SMTP_URL", format!("smtp://127.0.0.1:{port}"));
        std::env::set_var("RUNTARA_MAIL_FROM", "Runtara <no-reply@runtara.test>");
    }

    let (answer, made) = scoped(
        tenant.clone(),
        members::invite(
            &pool,
            &tenant,
            None,
            InviteRequest {
                emails: vec!["ada@acme.test".into(), "bob@acme.test".into()],
                role: "member".into(),
                space_id: None,
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(made.len(), 2);
    let started = std::time::Instant::now();
    let emailed = members::email_invitations(&pool, &tenant, &made).await;
    let waited = started.elapsed();
    unsafe {
        std::env::remove_var("RUNTARA_SMTP_URL");
        std::env::remove_var("RUNTARA_MAIL_FROM");
    }
    held.abort();

    assert_eq!(emailed, vec![false, false]);
    assert!(
        waited < std::time::Duration::from_secs(15),
        "the relay was waited for {waited:?}: once is 10 s"
    );
    assert!(answer.invitations.iter().all(|i| i.link.is_some()));
}

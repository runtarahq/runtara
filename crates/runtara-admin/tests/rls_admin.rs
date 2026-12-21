// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Integration test verifying `runtara-admin` operations against real
//! PostgreSQL migrations under `FORCE ROW LEVEL SECURITY` with least-privilege
//! non-superuser, `NOBYPASSRLS` roles (`runtara_provisioner` and
//! `runtara_admin`).

use runtara_admin::limits::Limit;
use runtara_admin::members::{self, MembersError};
use runtara_admin::oauth_apps;
use runtara_admin::role::Role;
use runtara_admin::tenants::{self, Changes};
use sqlx::postgres::PgPoolOptions;
use testcontainers::ImageExt;
use testcontainers::runners::AsyncRunner;
use testcontainers_modules::postgres::Postgres;

#[tokio::test]
async fn least_privilege_roles_work_under_force_rls() {
    let container = Postgres::default()
        .with_name("pgvector/pgvector")
        .with_tag("pg17")
        .start()
        .await
        .expect("start postgres container");
    let host = container.get_host().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();

    let super_url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
    let super_pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&super_url)
        .await
        .expect("connect as superuser");

    sqlx::query("CREATE EXTENSION IF NOT EXISTS pgcrypto")
        .execute(&super_pool)
        .await
        .expect("create pgcrypto extension");

    // Run runtara-server's full schema migrations (including FORCE RLS).
    sqlx::migrate!("../runtara-server/migrations")
        .run(&super_pool)
        .await
        .expect("run runtara-server migrations");

    // Provision two plain NOSUPERUSER NOBYPASSRLS roles mirroring production RBAC.
    for ddl in [
        "CREATE ROLE runtara_provisioner LOGIN PASSWORD 'prov' NOSUPERUSER NOBYPASSRLS",
        "CREATE ROLE runtara_admin LOGIN PASSWORD 'adm' NOSUPERUSER NOBYPASSRLS",
        "GRANT USAGE ON SCHEMA public TO runtara_provisioner, runtara_admin",
        // runtara_provisioner: add/update tenants & seat/invite members only.
        "GRANT SELECT, INSERT, UPDATE ON tenants TO runtara_provisioner",
        "GRANT SELECT, INSERT, UPDATE ON workspace_members TO runtara_provisioner",
        "GRANT SELECT, INSERT, DELETE ON workspace_invitations TO runtara_provisioner",
        "GRANT SELECT ON workspaces, spaces TO runtara_provisioner",
        "GRANT INSERT ON audit_events TO runtara_provisioner",
        // runtara_admin: everything provisioner has + DELETE tenants + platform_oauth_app.
        "GRANT SELECT, INSERT, UPDATE, DELETE ON tenants TO runtara_admin",
        "GRANT SELECT, INSERT, UPDATE ON workspace_members TO runtara_admin",
        "GRANT SELECT, INSERT, DELETE ON workspace_invitations TO runtara_admin",
        "GRANT SELECT ON workspaces, spaces TO runtara_admin",
        "GRANT INSERT ON audit_events TO runtara_admin",
        "GRANT SELECT, INSERT, UPDATE, DELETE ON platform_oauth_app TO runtara_admin",
    ] {
        sqlx::query(ddl).execute(&super_pool).await.expect(ddl);
    }

    let prov_pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&format!(
            "postgres://runtara_provisioner:prov@{host}:{port}/postgres"
        ))
        .await
        .expect("connect as runtara_provisioner");

    let admin_pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&format!(
            "postgres://runtara_admin:adm@{host}:{port}/postgres"
        ))
        .await
        .expect("connect as runtara_admin");

    // 1. runtara_provisioner adds a tenant and sets its limits.
    assert!(tenants::add(&prov_pool, "tenant_a").await.unwrap());
    assert!(!tenants::add(&prov_pool, "tenant_a").await.unwrap());
    let changes = Changes {
        limits: vec![(Limit::MaxWorkflows, Some(42))],
        oauth_apps: Some(Some(vec!["hubspot".to_owned()])),
    };
    assert!(
        tenants::set(&prov_pool, "tenant_a", &changes)
            .await
            .unwrap()
    );
    let listed = tenants::list_with_limits(&prov_pool).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].1.get(Limit::MaxWorkflows), Some(42));

    // 2. runtara_provisioner seats a member and invites another under FORCE RLS
    //    using a plain PgPool (no runtara_system, no pre-scoped pool).
    members::seat(
        &prov_pool,
        "tenant_a",
        "auth0|owner1",
        "owner@acme.test",
        Some("Ada"),
        Role::Owner,
    )
    .await
    .expect("seat owner under FORCE RLS");

    // Inviting an existing active member returns Conflict.
    let conflict = members::platform_invite(
        &prov_pool,
        "tenant_a",
        "OWNER@acme.test",
        Role::Admin,
        None,
        Some("https://app.example.test"),
    )
    .await
    .unwrap_err();
    assert!(matches!(conflict, MembersError::Conflict { .. }));

    // Inviting a new email returns a link; inviting again replaces the open invite.
    let first = members::platform_invite(
        &prov_pool,
        "tenant_a",
        "new@acme.test",
        Role::Admin,
        None,
        Some("https://app.example.test"),
    )
    .await
    .expect("first platform invite");
    assert!(
        first
            .link
            .starts_with("https://app.example.test/invitations/accept?tenant=tenant_a&token=")
    );
    let second = members::platform_invite(
        &prov_pool,
        "tenant_a",
        "new@acme.test",
        Role::Owner,
        None,
        Some("https://app.example.test"),
    )
    .await
    .expect("replacement platform invite");
    assert_ne!(first.id, second.id);
    assert_eq!(second.role, Role::Owner);

    // Verify audit events were actually persisted under FORCE RLS.
    let audit_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE tenant_id = 'tenant_a'")
            .fetch_one(&super_pool)
            .await
            .unwrap();
    assert_eq!(audit_count, 3);

    // 3. runtara_provisioner is blocked by Postgres from deleting tenants or reading platform_oauth_app.
    assert!(tenants::remove(&prov_pool, "tenant_a", None).await.is_err());
    assert!(oauth_apps::entered(&prov_pool).await.is_err());

    // 4. runtara_admin can read platform_oauth_app and delete tenants (unless primary-pinned).
    assert!(oauth_apps::entered(&admin_pool).await.unwrap().is_empty());
    assert!(
        tenants::remove(&admin_pool, "tenant_a", Some("tenant_a"))
            .await
            .is_err()
    );
    assert!(
        tenants::remove(&admin_pool, "tenant_a", None)
            .await
            .unwrap()
    );
    assert!(tenants::list(&admin_pool).await.unwrap().is_empty());
}

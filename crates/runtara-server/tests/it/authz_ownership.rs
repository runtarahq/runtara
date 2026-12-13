// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! End-to-end ownership-check tests: seed a real `workflows` row with a known `created_by`,
//! read it back through the production `WorkflowRepository::owner` query, and feed the result
//! into the production `require_ownership` decision — the same two pieces the delete handler
//! composes. This closes the "Member can / cannot delete own workflow" item that the pure unit
//! tests can only approximate (they hard-code the owner). Note: `workflow:update` is tenant-wide
//! `Allow` for Member (collaborative editing), so the `Own` resource check applies to
//! `workflow:delete`, not `update`.
//!
//! Requires the explicit `db-integration-tests` feature and a live Postgres.

use runtara_server::api::repositories::workflows::WorkflowRepository;
use runtara_server::authz::{Permission, Role};
use runtara_server::middleware::authorization::require_ownership;
use runtara_store_postgres::test_db::TestDatabase;
use sqlx::PgPool;
use uuid::Uuid;

async fn get_test_db() -> TestDatabase {
    runtara_server::test_db::server_db().await
}

/// Seed a `workflows` row owned by `created_by` and return `(tenant_id, workflow_id)`.
async fn seed_workflow(
    repo: &WorkflowRepository,
    tenant: &str,
    created_by: Option<&str>,
) -> String {
    let workflow_id = Uuid::new_v4().to_string();
    repo.create(
        tenant,
        &workflow_id,
        created_by,
        &format!("wf-{workflow_id}"),
        "/",
    )
    .await
    .expect("seed workflow row");
    workflow_id
}

async fn cleanup(pool: &PgPool, tenant: &str) {
    let _ = sqlx::query("DELETE FROM workflows WHERE tenant_id = $1")
        .bind(tenant)
        .execute(pool)
        .await;
}

#[tokio::test]
async fn member_may_update_any_workflow_but_only_delete_own() {
    let db = get_test_db().await;
    let pool = db.pool.clone();
    let repo = WorkflowRepository::new(pool.clone());
    let tenant = format!("t-{}", Uuid::new_v4());

    let workflow_id = seed_workflow(&repo, &tenant, Some("member-a")).await;

    // The production query reports the seeded owner.
    let owner = repo
        .owner(&tenant, &workflow_id)
        .await
        .expect("owner query");
    assert_eq!(owner.as_deref(), Some("member-a"));

    // A different Member may UPDATE it: workflow:update is tenant-wide Allow (collaborative).
    assert!(
        require_ownership(
            &tenant,
            Some(Role::Member),
            Permission::WorkflowUpdate,
            owner.as_deref(),
            "member-b",
        )
        .is_ok(),
        "Member must be able to update a workflow they did not create"
    );

    // ...but a different Member may NOT delete it: workflow:delete stays Own.
    assert!(
        require_ownership(
            &tenant,
            Some(Role::Member),
            Permission::WorkflowDelete,
            owner.as_deref(),
            "member-b",
        )
        .is_err(),
        "Member must not be able to delete another user's workflow"
    );

    // The creator may delete their own.
    assert!(
        require_ownership(
            &tenant,
            Some(Role::Member),
            Permission::WorkflowDelete,
            owner.as_deref(),
            "member-a",
        )
        .is_ok(),
        "Member must be able to delete a workflow they created"
    );

    cleanup(&pool, &tenant).await;
}

#[tokio::test]
async fn owner_and_admin_bypass_ownership_on_any_workflow() {
    let db = get_test_db().await;
    let pool = db.pool.clone();
    let repo = WorkflowRepository::new(pool.clone());
    let tenant = format!("t-{}", Uuid::new_v4());

    // A workflow created by someone else.
    let workflow_id = seed_workflow(&repo, &tenant, Some("member-a")).await;
    let owner = repo
        .owner(&tenant, &workflow_id)
        .await
        .expect("owner query");

    for role in [Role::Owner, Role::Admin] {
        assert!(
            require_ownership(
                &tenant,
                Some(role),
                Permission::WorkflowDelete,
                owner.as_deref(),
                "not-the-creator",
            )
            .is_ok(),
            "{role:?} must bypass the ownership check"
        );
    }

    cleanup(&pool, &tenant).await;
}

#[tokio::test]
async fn unowned_legacy_workflow_is_member_denied_but_admin_allowed() {
    let db = get_test_db().await;
    let pool = db.pool.clone();
    let repo = WorkflowRepository::new(pool.clone());
    let tenant = format!("t-{}", Uuid::new_v4());

    // A row predating ownership tracking: created_by IS NULL.
    let workflow_id = seed_workflow(&repo, &tenant, None).await;
    let owner = repo
        .owner(&tenant, &workflow_id)
        .await
        .expect("owner query");
    assert_eq!(owner, None, "NULL created_by reads back as no owner");

    // Member cannot delete an unowned row (delete is Own; update is Allow so it wouldn't
    // exercise the ownership path)...
    assert!(
        require_ownership(
            &tenant,
            Some(Role::Member),
            Permission::WorkflowDelete,
            owner.as_deref(),
            "member-a",
        )
        .is_err(),
        "Member must not delete an unowned (NULL) workflow"
    );
    // ...but Owner/Admin still can.
    assert!(
        require_ownership(
            &tenant,
            Some(Role::Admin),
            Permission::WorkflowDelete,
            owner.as_deref(),
            "member-a",
        )
        .is_ok(),
        "Admin must still manage an unowned workflow"
    );

    cleanup(&pool, &tenant).await;
}

#[tokio::test]
async fn owner_query_returns_none_for_missing_workflow() {
    let db = get_test_db().await;
    let pool = db.pool.clone();
    let repo = WorkflowRepository::new(pool.clone());
    let tenant = format!("t-{}", Uuid::new_v4());

    // No such workflow → no owner → a Member is denied (404-vs-403 is intentional: we don't
    // reveal existence, and there is nothing to own).
    let owner = repo
        .owner(&tenant, "does-not-exist")
        .await
        .expect("owner query");
    assert_eq!(owner, None);
    assert!(
        require_ownership(
            &tenant,
            Some(Role::Member),
            Permission::WorkflowDelete,
            owner.as_deref(),
            "member-a",
        )
        .is_err()
    );
}

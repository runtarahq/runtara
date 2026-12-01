// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Changing where a workflow sits, against a real database.
//!
//! Requires `db-integration-tests` and `TEST_RUNTARA_SERVER_DATABASE_URL`.

use runtara_server::api::repositories::workflows::WorkflowRepository;
use sqlx::PgPool;
use uuid::Uuid;

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

#[tokio::test]
async fn a_workflows_space_and_tags_change_each_on_their_own() {
    let url = std::env::var("TEST_RUNTARA_SERVER_DATABASE_URL")
        .expect("db-integration-tests requires TEST_RUNTARA_SERVER_DATABASE_URL");
    let pool = PgPool::connect(&url).await.expect("connect");
    MIGRATOR.run(&pool).await.expect("migrate");
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO workflows (tenant_id, workflow_id, version_count, latest_version, space_id, tags) \
         VALUES ($1, $2, 0, 0, 'sp_sales', '[\"sp_eu\"]'::jsonb)",
    )
    .bind(&tenant)
    .bind(&id)
    .execute(&pool)
    .await
    .unwrap();
    let repo = WorkflowRepository::new(pool.clone());
    let read = || async {
        sqlx::query_as::<_, (Option<String>, serde_json::Value)>(
            "SELECT space_id, tags FROM workflows WHERE tenant_id = $1 AND workflow_id = $2",
        )
        .bind(&tenant)
        .bind(&id)
        .fetch_one(&pool)
        .await
        .unwrap()
    };

    assert!(
        repo.update_placement(&tenant, &id, Some("sp_ops"), None)
            .await
            .unwrap()
    );
    assert_eq!(
        read().await,
        (Some("sp_ops".into()), serde_json::json!(["sp_eu"]))
    );

    let tags = vec!["sp_us".to_owned()];
    assert!(
        repo.update_placement(&tenant, &id, None, Some(&tags))
            .await
            .unwrap()
    );
    assert_eq!(
        read().await,
        (Some("sp_ops".into()), serde_json::json!(["sp_us"]))
    );

    assert!(
        repo.update_placement(&tenant, &id, None, Some(&[]))
            .await
            .unwrap()
    );
    assert_eq!(read().await.1, serde_json::json!([]));

    assert!(
        !repo
            .update_placement(&tenant, "no-such-workflow", Some("sp_ops"), None)
            .await
            .unwrap()
    );
}

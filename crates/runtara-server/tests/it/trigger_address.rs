// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A request start's address is its id, so giving it a new address gives it a
//! new id: the old one stops matching any trigger, and what was kept with the
//! start (its workflow, settings and name) goes with it. Only an HTTP start of
//! the asking tenant can be given one.
//!
//! Requires the explicit `db-integration-tests` feature and a live Postgres.

use runtara_server::api::dto::triggers::{CreateInvocationTriggerRequest, TriggerType};
use runtara_server::api::repositories::triggers::TriggerRepository;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

async fn get_test_pool() -> PgPool {
    let url = std::env::var("TEST_RUNTARA_SERVER_DATABASE_URL")
        .or_else(|_| std::env::var("RUNTARA_SERVER_DATABASE_URL"))
        .expect("db-integration-tests requires a server database URL");
    let pool = PgPool::connect(&url)
        .await
        .expect("required server test database must accept connections");
    MIGRATOR
        .run(&pool)
        .await
        .expect("required server migrations must succeed");
    pool
}

async fn seed(
    repo: &TriggerRepository,
    tenant: &str,
    workflow_id: &str,
    trigger_type: TriggerType,
    configuration: serde_json::Value,
) -> String {
    let request = CreateInvocationTriggerRequest {
        workflow_id: workflow_id.to_string(),
        trigger_type,
        active: true,
        configuration: Some(configuration),
        remote_tenant_id: None,
        single_instance: true,
        name: Some("Orders".to_string()),
    };
    repo.create(&request, Some(tenant), Some("u-1"))
        .await
        .expect("seed trigger row")
        .id
}

#[tokio::test]
async fn a_request_start_gets_a_new_id_and_keeps_what_it_was() {
    let pool = get_test_pool().await;
    let repo = TriggerRepository::new(pool.clone());
    let tenant = format!("t-{}", Uuid::new_v4());
    let workflow_id = Uuid::new_v4().to_string();
    let old = seed(
        &repo,
        &tenant,
        &workflow_id,
        TriggerType::Http,
        json!({ "synchronous": true }),
    )
    .await;

    let moved = repo
        .replace_id(&old, &tenant)
        .await
        .expect("replace id")
        .expect("an HTTP start of this tenant is given a new id");
    assert_ne!(moved.id, old);
    assert_eq!(moved.workflow_id.as_deref(), Some(workflow_id.as_str()));
    assert_eq!(moved.name.as_deref(), Some("Orders"));
    assert!(moved.single_instance);
    assert_eq!(moved.configuration, Some(json!({ "synchronous": true })));
    assert_eq!(repo.owner(&moved.id).await.unwrap().as_deref(), Some("u-1"));

    assert!(repo.get_by_id(&old, Some(&tenant)).await.unwrap().is_none());
    assert!(
        repo.get_by_id(&moved.id, Some(&tenant))
            .await
            .unwrap()
            .is_some()
    );

    repo.delete(&moved.id, Some(&tenant)).await.unwrap();
}

#[tokio::test]
async fn only_an_http_start_of_the_asking_tenant_gets_a_new_id() {
    let pool = get_test_pool().await;
    let repo = TriggerRepository::new(pool.clone());
    let tenant = format!("t-{}", Uuid::new_v4());
    let workflow_id = Uuid::new_v4().to_string();
    let cron = seed(
        &repo,
        &tenant,
        &workflow_id,
        TriggerType::Cron,
        json!({ "expression": "0 6 * * *" }),
    )
    .await;
    let http = seed(&repo, &tenant, &workflow_id, TriggerType::Http, json!({})).await;

    assert!(repo.replace_id(&cron, &tenant).await.unwrap().is_none());
    assert!(
        repo.replace_id(&http, "another-tenant")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        repo.get_by_id(&http, Some(&tenant))
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        repo.replace_id("no-such-start", &tenant)
            .await
            .unwrap()
            .is_none()
    );

    repo.delete(&cron, Some(&tenant)).await.unwrap();
    repo.delete(&http, Some(&tenant)).await.unwrap();
}

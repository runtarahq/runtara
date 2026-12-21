// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runs listed newest first by when they started, across workflows, with pages that follow
//! that order.
//!
//! Requires the explicit `db-integration-tests` feature and a live Postgres.

use runtara_environment::instance_repository::{InstanceRepository, ListInstancesOptions};
use sqlx::PgPool;
use sqlx::postgres::PgConnectOptions;
use uuid::Uuid;

fn url() -> String {
    std::env::var("TEST_ENVIRONMENT_DATABASE_URL")
        .expect("db-integration-tests requires TEST_ENVIRONMENT_DATABASE_URL")
}

#[tokio::test]
async fn runs_list_newest_started_first_across_workflows() {
    let admin = PgPool::connect(&url()).await.unwrap();
    let name = format!("list_order_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
    let options: PgConnectOptions = url().parse().unwrap();
    let pool = PgPool::connect_with(options.database(&name)).await.unwrap();
    runtara_environment::migrations::run(&pool)
        .await
        .expect("migrations");

    let tenant = "acme";
    for wf in ["a", "b"] {
        sqlx::query(
            "INSERT INTO images (image_id, tenant_id, name, binary_path) VALUES ($1, $2, $3, '/x')",
        )
        .bind(format!("img-{wf}"))
        .bind(tenant)
        .bind(format!("{wf}:1"))
        .execute(&pool)
        .await
        .unwrap();
    }
    // Made grouped by workflow (all of a, then all of b), started interleaved: second s.
    let base = chrono::DateTime::parse_from_rfc3339("2026-12-01T15:24:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let runs = [
        ("a", 0, Some(15)),
        ("a", 1, Some(13)),
        ("a", 2, None),
        ("b", 3, Some(14)),
        ("b", 4, Some(16)),
        ("b", 5, Some(12)),
    ];
    let mut expected: Vec<(String, i64)> = Vec::new();
    for (wf, created, started) in runs {
        let id = Uuid::new_v4().to_string();
        let created_at = base + chrono::Duration::seconds(created);
        let started_at = started.map(|s| base + chrono::Duration::seconds(s));
        sqlx::query(
            "INSERT INTO instances (instance_id, tenant_id, status, created_at, started_at) \
             VALUES ($1, $2, 'completed'::instance_status, $3, $4)",
        )
        .bind(&id)
        .bind(tenant)
        .bind(created_at)
        .bind(started_at)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO instance_images (instance_id, image_id, tenant_id) VALUES ($1, $2, $3)",
        )
        .bind(&id)
        .bind(format!("img-{wf}"))
        .bind(tenant)
        .execute(&pool)
        .await
        .unwrap();
        expected.push((id, started.unwrap_or(created)));
    }
    expected.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    let expected: Vec<String> = expected.into_iter().map(|(id, _)| id).collect();

    let repo = InstanceRepository::new(pool.clone());
    let page = |offset: i64| {
        let repo = &repo;
        async move {
            repo.list(&ListInstancesOptions {
                tenant_id: Some(tenant.to_owned()),
                order_by: Some("started_at_desc".to_owned()),
                limit: 4,
                offset,
                ..Default::default()
            })
            .await
            .unwrap()
        }
    };
    let first = page(0).await;
    let second = page(4).await;
    assert_eq!(first.total_count, 6);
    let listed: Vec<String> = first
        .instances
        .iter()
        .chain(second.instances.iter())
        .map(|i| i.instance_id.clone())
        .collect();
    assert_eq!(listed, expected);

    pool.close().await;
    sqlx::query(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
}

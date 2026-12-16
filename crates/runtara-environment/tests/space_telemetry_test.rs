// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Space telemetry against a real database: an open decision is titled as the
//! decisions queue titles it, and carries its run's label; and a run's end
//! is read back as the decisions it closed.
//!
//! Requires the explicit `db-integration-tests` feature and a live Postgres.

use runtara_environment::instance_repository::InstanceRepository;
use serde_json::json;
use sqlx::PgPool;
use sqlx::postgres::PgConnectOptions;
use uuid::Uuid;

fn url() -> String {
    std::env::var("TEST_ENVIRONMENT_DATABASE_URL")
        .expect("db-integration-tests requires TEST_ENVIRONMENT_DATABASE_URL")
}

#[tokio::test]
async fn an_open_decision_is_titled_and_carries_its_run_label() {
    let admin = PgPool::connect(&url()).await.unwrap();
    let name = format!("space_telemetry_{}", Uuid::new_v4().simple());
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
    sqlx::query(
        "INSERT INTO images (image_id, tenant_id, name, binary_path) VALUES ('img', $1, 'orders:1', '/x')",
    )
    .bind(tenant)
    .execute(&pool)
    .await
    .unwrap();
    for (n, (label, metadata)) in [
        (
            Some("Order 1042"),
            json!({"step_name": "Unnamed", "action_key": "large_order_approval"}),
        ),
        (None, json!({"step_name": "Unnamed"})),
    ]
    .into_iter()
    .enumerate()
    {
        let run = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO instances (instance_id, tenant_id, status, run_label) \
             VALUES ($1, $2, 'suspended'::instance_status, $3)",
        )
        .bind(&run)
        .bind(tenant)
        .bind(label)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO instance_images (instance_id, image_id, tenant_id) VALUES ($1, 'img', $2)",
        )
        .bind(&run)
        .bind(tenant)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO instance_input_requests \
             (request_id, instance_id, tenant_id, signal_id, spec, state) \
             VALUES ($1, $2, $3, 'sig', $4, 'open')",
        )
        .bind(format!("{n}").repeat(64))
        .bind(&run)
        .bind(tenant)
        .bind(json!({"signal_id": "sig", "response_schema": null, "metadata": metadata, "deadline": null}))
        .execute(&pool)
        .await
        .unwrap();
    }

    let now = chrono::Utc::now();
    let telemetry = InstanceRepository::new(pool.clone())
        .space_runtime_telemetry(tenant, now - chrono::Duration::days(1), &[])
        .await
        .expect("telemetry reads");
    let mut seen: Vec<(String, Option<String>)> = telemetry
        .open_decisions
        .iter()
        .map(|d| (d.question.clone(), d.run_label.clone()))
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        [
            (String::new(), None),
            (
                "Large order approval".to_owned(),
                Some("Order 1042".to_owned())
            ),
        ]
    );

    // The decisions queue reads each decision's run label too.
    let repo = InstanceRepository::new(pool.clone());
    let sources = repo.list_decision_sources(tenant, false).await.unwrap();
    let mut labels: Vec<Option<String>> = sources.iter().map(|r| r.run_label.clone()).collect();
    labels.sort();
    assert_eq!(labels, [None, Some("Order 1042".to_owned())]);
    let one = sources.iter().find(|r| r.run_label.is_some()).unwrap();
    let again = repo
        .get_decision_source(tenant, &one.request_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(again.run_label.as_deref(), Some("Order 1042"));

    pool.close().await;
    sqlx::query(&format!("DROP DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_runs_end_is_read_back_as_the_decisions_it_closed() {
    let admin = PgPool::connect(&url()).await.unwrap();
    let name = format!("space_telemetry_{}", Uuid::new_v4().simple());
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
    let ended = Uuid::new_v4().to_string();
    let waiting = Uuid::new_v4().to_string();
    for (n, run) in [(1, &ended), (2, &ended), (3, &waiting)] {
        if n != 2 {
            sqlx::query(
                "INSERT INTO instances (instance_id, tenant_id, status) \
                 VALUES ($1, $2, 'suspended'::instance_status)",
            )
            .bind(run)
            .bind(tenant)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO instance_input_requests \
             (request_id, instance_id, tenant_id, signal_id, spec, state) \
             VALUES ($1, $2, $3, $4, $5, 'open')",
        )
        .bind(format!("{n}").repeat(64))
        .bind(run)
        .bind(tenant)
        .bind(format!("sig-{n}"))
        .bind(json!({"signal_id": format!("sig-{n}"), "response_schema": null, "metadata": {}, "deadline": null}))
        .execute(&pool)
        .await
        .unwrap();
    }

    let repo = InstanceRepository::new(pool.clone());
    // Before the run ends, none of its decisions is closed.
    assert!(
        repo.list_terminated_decision_sources(tenant, &ended)
            .await
            .unwrap()
            .is_empty()
    );

    sqlx::query(
        "UPDATE instances SET status = 'cancelled'::instance_status WHERE instance_id = $1",
    )
    .bind(&ended)
    .execute(&pool)
    .await
    .unwrap();

    let closed = repo
        .list_terminated_decision_sources(tenant, &ended)
        .await
        .unwrap();
    assert_eq!(closed.len(), 2);
    assert!(
        closed
            .iter()
            .all(|r| r.state == "closed"
                && r.closure_reason.as_deref() == Some("instance_terminated"))
    );
    // Another run's open decision, and another tenant, see nothing.
    assert!(
        repo.list_terminated_decision_sources(tenant, &waiting)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        repo.list_terminated_decision_sources("other", &ended)
            .await
            .unwrap()
            .is_empty()
    );

    pool.close().await;
    sqlx::query(&format!("DROP DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
}

/// A call of another workflow's `run` is counted by its step, for the space's
/// handoffs: its step's kind is `workflow.<id>/run`. Other steps are not.
#[tokio::test]
async fn a_call_of_another_workflow_is_counted_as_its_step() {
    let admin = PgPool::connect(&url()).await.unwrap();
    let name = format!("space_telemetry_{}", Uuid::new_v4().simple());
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
    sqlx::query(
        "INSERT INTO images (image_id, tenant_id, name, binary_path) VALUES ('img', $1, 'orders:1', '/x')",
    )
    .bind(tenant)
    .execute(&pool)
    .await
    .unwrap();
    for (step_id, step_type) in [("handoff", "workflow.billing/run"), ("note", "SetState")] {
        let run = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO instances (instance_id, tenant_id, status) \
             VALUES ($1, $2, 'completed'::instance_status)",
        )
        .bind(&run)
        .bind(tenant)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO instance_images (instance_id, image_id, tenant_id) VALUES ($1, 'img', $2)",
        )
        .bind(&run)
        .bind(tenant)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO instance_events (instance_id, event_type, subtype, payload) \
             VALUES ($1, 'custom'::instance_event_type, 'step_debug_start', $2)",
        )
        .bind(&run)
        .bind(
            json!({"step_id": step_id, "step_type": step_type})
                .to_string()
                .into_bytes(),
        )
        .execute(&pool)
        .await
        .unwrap();
    }

    let now = chrono::Utc::now();
    let telemetry = InstanceRepository::new(pool.clone())
        .space_runtime_telemetry(tenant, now - chrono::Duration::days(1), &[])
        .await
        .expect("telemetry reads");
    let counted: Vec<(String, String, i64)> = telemetry
        .embed_step_runs_today
        .iter()
        .map(|c| (c.workflow_id.clone(), c.step_id.clone(), c.count_today))
        .collect();
    assert_eq!(counted, [("orders".to_owned(), "handoff".to_owned(), 1)]);

    pool.close().await;
    sqlx::query(&format!("DROP DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
}

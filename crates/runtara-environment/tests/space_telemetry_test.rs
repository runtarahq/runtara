// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Space telemetry against a real database: an open decision is titled as the
//! decisions queue titles it, and carries its run's label; and a run's end
//! is read back as the decisions it closed; and the space's hand-off count
//! and hand-off list agree.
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
    sqlx::query(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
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
    sqlx::query(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
}

/// The space's hand-off count and its hand-off list are one test: for a space
/// that hands work to two others and to a sub-space of its own, the runs the
/// rollup counts (telemetry pairs that `HandoffFilter::is_handoff` keeps) are
/// the runs the list filtered by the same `HandoffFilter` returns, in total
/// and per child workflow. A run within the parent's own space, one started
/// from outside the space, and one with no parent are neither.
#[tokio::test]
async fn the_handoff_count_is_the_handoff_list() {
    use runtara_environment::handoff::HandoffFilter;
    use runtara_environment::instance_repository::ListInstancesOptions;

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
    for workflow in ["sales_a", "sales_b", "sales_emea", "finance", "ops"] {
        sqlx::query(
            "INSERT INTO images (image_id, tenant_id, name, binary_path) VALUES ($1, $2, $3, '/x')",
        )
        .bind(format!("img_{workflow}"))
        .bind(tenant)
        .bind(format!("{workflow}:1"))
        .execute(&pool)
        .await
        .unwrap();
    }
    async fn run(pool: &PgPool, tenant: &str, workflow: &str, parent: Option<&str>) -> String {
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO instances \
             (instance_id, tenant_id, status, parent_instance_id, parent_close_policy, admitted_at) \
             VALUES ($1, $2, 'completed'::instance_status, $3, \
                     CASE WHEN $3::text IS NULL THEN NULL ELSE 'cancel' END, \
                     CASE WHEN $3::text IS NULL THEN NULL ELSE NOW() END)",
        )
        .bind(&id)
        .bind(tenant)
        .bind(parent)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO instance_images (instance_id, image_id, tenant_id) VALUES ($1, $2, $3)",
        )
        .bind(&id)
        .bind(format!("img_{workflow}"))
        .bind(tenant)
        .execute(pool)
        .await
        .unwrap();
        id
    }
    let sales = run(&pool, tenant, "sales_a", None).await;
    for child in ["finance", "finance", "ops", "sales_emea", "sales_b"] {
        run(&pool, tenant, child, Some(&sales)).await;
    }
    // Started from outside the space: not the space's hand-off.
    let finance = run(&pool, tenant, "finance", None).await;
    run(&pool, tenant, "ops", Some(&finance)).await;
    // No parent: no hand-off.
    run(&pool, tenant, "ops", None).await;

    let filter = HandoffFilter {
        from_workflow_ids: vec!["sales_a".into(), "sales_b".into(), "sales_emea".into()],
        workflow_spaces: vec![
            ("sales_a".into(), "sales".into()),
            ("sales_b".into(), "sales".into()),
            ("sales_emea".into(), "sales_emea".into()),
            ("finance".into(), "finance".into()),
            ("ops".into(), "ops".into()),
        ],
    };

    let now = chrono::Utc::now();
    let repository = InstanceRepository::new(pool.clone());
    let telemetry = repository
        .space_runtime_telemetry(tenant, now - chrono::Duration::days(1), &[])
        .await
        .expect("telemetry reads");
    let matcher = filter.matcher();
    let counted = |child: Option<&str>| -> i64 {
        telemetry
            .handoffs_today
            .iter()
            .filter(|h| matcher.is_handoff(&h.parent_workflow_id, &h.child_workflow_id))
            .filter(|h| child.is_none_or(|c| h.child_workflow_id == c))
            .map(|h| h.count_today)
            .sum()
    };
    let listed = |child: Option<&str>| {
        let mut options = ListInstancesOptions {
            tenant_id: Some(tenant.to_owned()),
            handoff: Some(filter.clone()),
            limit: 100,
            ..Default::default()
        };
        if let Some(child) = child {
            options.image_name_prefix = Some(format!("{child}:"));
        }
        let repository = &repository;
        async move { repository.list(&options).await.expect("list").total_count }
    };

    assert_eq!(counted(None), 4, "finance twice, ops, and the sub-space");
    assert_eq!(listed(None).await, counted(None));
    for child in ["finance", "ops", "sales_emea", "sales_b"] {
        assert_eq!(listed(Some(child)).await, counted(Some(child)), "{child}");
    }

    pool.close().await;
    sqlx::query(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
}

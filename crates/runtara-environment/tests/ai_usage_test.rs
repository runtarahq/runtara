// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! DB integration tests for `instance_ai_usage` materialization, RLS isolation,
//! rollup queries, and `DbCleanupWorker` pre-sweep backstop.
//!
//! Requires `--features db-integration-tests` and `TEST_ENVIRONMENT_DATABASE_URL`
//! (or `RUNTARA_ENVIRONMENT_DATABASE_URL`).

mod common;

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use runtara_environment::ai_usage::{materialize_instance_ai_usage, query_ai_usage_rollup};
use runtara_environment::db_cleanup_worker::{DbCleanupWorker, DbCleanupWorkerConfig};
use runtara_store_postgres::PostgresPersistence;
use runtara_store_postgres::tenant_scope::{scoped, scoping};
use serde_json::json;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use uuid::Uuid;

async fn seed_image(pool: &PgPool, tenant_id: &str, workflow_id: &str) -> String {
    let image_id = Uuid::new_v4().to_string();
    let image_name = format!("{workflow_id}:1");
    sqlx::query(
        "INSERT INTO images (image_id, tenant_id, name, description, binary_path) \
         VALUES ($1, $2, $3, 'Test workflow image', '/bin/true')",
    )
    .bind(&image_id)
    .bind(tenant_id)
    .bind(&image_name)
    .execute(pool)
    .await
    .expect("insert image");
    image_id
}

async fn seed_instance(
    pool: &PgPool,
    tenant_id: &str,
    image_id: &str,
    instance_id: &str,
    status: &str,
    created_at: chrono::DateTime<Utc>,
    finished_at: Option<chrono::DateTime<Utc>>,
) {
    sqlx::query(
        "INSERT INTO instances (instance_id, tenant_id, status, created_at, started_at, finished_at) \
         VALUES ($1, $2, $3::instance_status, $4, $4, $5)",
    )
    .bind(instance_id)
    .bind(tenant_id)
    .bind(status)
    .bind(created_at)
    .bind(finished_at)
    .execute(pool)
    .await
    .expect("insert instance");

    sqlx::query(
        "INSERT INTO instance_images (instance_id, image_id, tenant_id) \
         VALUES ($1, $2, $3)",
    )
    .bind(instance_id)
    .bind(image_id)
    .bind(tenant_id)
    .execute(pool)
    .await
    .expect("insert instance_images");
}

async fn seed_instance_with_image(
    pool: &PgPool,
    tenant_id: &str,
    workflow_id: &str,
    instance_id: &str,
    status: &str,
    created_at: chrono::DateTime<Utc>,
    finished_at: Option<chrono::DateTime<Utc>>,
) {
    let image_id = seed_image(pool, tenant_id, workflow_id).await;
    seed_instance(
        pool,
        tenant_id,
        &image_id,
        instance_id,
        status,
        created_at,
        finished_at,
    )
    .await;
}

async fn insert_step_end_event(
    pool: &PgPool,
    instance_id: &str,
    payload: serde_json::Value,
    created_at: chrono::DateTime<Utc>,
) {
    let bytes = serde_json::to_vec(&payload).expect("serialize payload");
    sqlx::query(
        "INSERT INTO instance_events (instance_id, event_type, subtype, payload, created_at) \
         VALUES ($1, 'custom', 'step_debug_end', $2, $3)",
    )
    .bind(instance_id)
    .bind(bytes)
    .bind(created_at)
    .execute(pool)
    .await
    .expect("insert step_debug_end");
}

#[tokio::test]
async fn ai_usage_materializes_dual_formats_skips_errors_and_is_idempotent() {
    let db = common::isolated_env_db().await;
    let pool = db.pool.clone();
    let tenant = format!("ai-usage-{}", Uuid::new_v4().simple());
    let wf_id = Uuid::new_v4().to_string();
    let inst_1 = Uuid::new_v4().to_string();
    let inst_2 = Uuid::new_v4().to_string();
    let now = Utc::now();

    let image_id = seed_image(&pool, &tenant, &wf_id).await;
    seed_instance(
        &pool,
        &tenant,
        &image_id,
        &inst_1,
        "completed",
        now,
        Some(now),
    )
    .await;
    seed_instance(
        &pool,
        &tenant,
        &image_id,
        &inst_2,
        "completed",
        now,
        Some(now),
    )
    .await;

    // inst_1: snake_case chat-turn + camelCase embed-text + failed step (must be skipped)
    insert_step_end_event(
        &pool,
        &inst_1,
        json!({
            "step_id": "turn-1",
            "outputs": {
                "model": "claude-sonnet-5-5",
                "usage": {
                    "prompt_tokens": 1200,
                    "completion_tokens": 300,
                    "cache_read_tokens": 800,
                    "cache_write_tokens": 100
                }
            }
        }),
        now,
    )
    .await;
    insert_step_end_event(
        &pool,
        &inst_1,
        json!({
            "step_id": "embed-1",
            "outputs": {
                "model": "text-embedding-3-small",
                "usage": {
                    "promptTokens": 400,
                    "completionTokens": 0
                }
            }
        }),
        now,
    )
    .await;
    insert_step_end_event(
        &pool,
        &inst_1,
        json!({
            "step_id": "bad-call",
            "error": "rate_limit",
            "outputs": {
                "model": "claude-sonnet-5-5",
                "usage": { "prompt_tokens": 9999, "completion_tokens": 9999 }
            }
        }),
        now,
    )
    .await;

    // inst_2: another run of same workflow using claude-sonnet-5-5 + _error=true skipped
    insert_step_end_event(
        &pool,
        &inst_2,
        json!({
            "step_id": "turn-1",
            "outputs": {
                "model": "claude-sonnet-5-5",
                "usage": {
                    "prompt_tokens": 500,
                    "completion_tokens": 100,
                    "cache_read_tokens": 200,
                    "cache_write_tokens": 0
                }
            }
        }),
        now,
    )
    .await;
    insert_step_end_event(
        &pool,
        &inst_2,
        json!({
            "step_id": "err-flag",
            "outputs": {
                "_error": true,
                "model": "claude-sonnet-5-5",
                "usage": { "prompt_tokens": 5555, "completion_tokens": 5555 }
            }
        }),
        now,
    )
    .await;

    // Idempotent materialization
    assert_eq!(
        materialize_instance_ai_usage(&pool, &tenant, &inst_1)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        materialize_instance_ai_usage(&pool, &tenant, &inst_1)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        materialize_instance_ai_usage(&pool, &tenant, &inst_2)
            .await
            .unwrap(),
        1
    );

    let rollup = query_ai_usage_rollup(
        &pool,
        &tenant,
        Some(std::slice::from_ref(&wf_id)),
        now - chrono::Duration::hours(1),
        now + chrono::Duration::hours(1),
    )
    .await
    .unwrap();

    assert_eq!(rollup.total_runs, 2);
    assert_eq!(rollup.workflow_runs.get(&wf_id), Some(&2));
    assert_eq!(rollup.rows.len(), 2);

    let claude = rollup
        .rows
        .iter()
        .find(|r| r.model == "claude-sonnet-5-5")
        .expect("claude row");
    assert_eq!(claude.runs_count, 2);
    assert_eq!(claude.calls, 2);
    assert_eq!(claude.prompt_tokens, 1700);
    assert_eq!(claude.completion_tokens, 400);
    assert_eq!(claude.cache_read_tokens, 1000);
    assert_eq!(claude.cache_write_tokens, 100);

    let embed = rollup
        .rows
        .iter()
        .find(|r| r.model == "text-embedding-3-small")
        .expect("embedding row");
    assert_eq!(embed.runs_count, 1);
    assert_eq!(embed.calls, 1);
    assert_eq!(embed.prompt_tokens, 400);
    assert_eq!(embed.completion_tokens, 0);
}

#[tokio::test]
async fn ai_usage_rls_isolates_tenants_and_denies_unscoped_connections() {
    let db = common::isolated_env_db().await;
    let admin = db.pool.clone();
    let tag = Uuid::new_v4().simple().to_string();
    let (tenant_a, tenant_b) = (format!("rls-a-{tag}"), format!("rls-b-{tag}"));
    let inst_a = Uuid::new_v4().to_string();
    let inst_b = Uuid::new_v4().to_string();
    let wf_id = Uuid::new_v4().to_string();

    for (tenant, inst) in [(&tenant_a, &inst_a), (&tenant_b, &inst_b)] {
        sqlx::query(
            "INSERT INTO instance_ai_usage \
             (tenant_id, instance_id, workflow_id, model, calls, prompt_tokens, completion_tokens) \
             VALUES ($1, $2, $3, 'gpt-5.4', 1, 100, 20)",
        )
        .bind(tenant)
        .bind(inst)
        .bind(&wf_id)
        .execute(&admin)
        .await
        .expect("seed admin row");
    }

    let role = format!("ai_usage_rls_{}", Uuid::new_v4().simple());
    for stmt in [
        format!("CREATE ROLE {role} NOLOGIN NOSUPERUSER NOBYPASSRLS"),
        format!("GRANT USAGE ON SCHEMA public TO {role}"),
        format!("GRANT SELECT, INSERT, UPDATE, DELETE ON instance_ai_usage TO {role}"),
    ] {
        sqlx::query(&stmt).execute(&admin).await.unwrap();
    }

    let opts: PgConnectOptions = db.url.parse().unwrap();
    let restricted = scoping(PgPoolOptions::new().max_connections(1).min_connections(0))
        .connect_with(opts.options([("role", role.as_str())]))
        .await
        .unwrap();

    // Unscoped connection fails closed (SQLSTATE 42501: no tenant scope) on both read and write.
    let unscoped_read = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM instance_ai_usage")
        .fetch_one(&restricted)
        .await;
    assert!(
        unscoped_read.is_err(),
        "unscoped read must fail closed with insufficient_privilege"
    );
    assert!(
        sqlx::query(
            "INSERT INTO instance_ai_usage (tenant_id, instance_id, workflow_id, model) \
             VALUES ($1, $2, $3, 'gpt-5.4')",
        )
        .bind(&tenant_a)
        .bind(Uuid::new_v4().to_string())
        .bind(&wf_id)
        .execute(&restricted)
        .await
        .is_err()
    );

    // Tenant A scope sees only Tenant A rows and cannot insert for Tenant B.
    let seen_by_a: Vec<String> = scoped(
        tenant_a.clone(),
        sqlx::query_scalar("SELECT tenant_id FROM instance_ai_usage").fetch_all(&restricted),
    )
    .await
    .unwrap();
    assert_eq!(seen_by_a, vec![tenant_a.clone()]);

    let cross_insert = scoped(
        tenant_a.clone(),
        sqlx::query(
            "INSERT INTO instance_ai_usage (tenant_id, instance_id, workflow_id, model) \
             VALUES ($1, $2, $3, 'gpt-5.4')",
        )
        .bind(&tenant_b)
        .bind(Uuid::new_v4().to_string())
        .bind(&wf_id)
        .execute(&restricted),
    )
    .await;
    assert!(cross_insert.is_err(), "cross-tenant insert must fail RLS");

    restricted.close().await;
    for stmt in [format!("DROP OWNED BY {role}"), format!("DROP ROLE {role}")] {
        sqlx::query(&stmt).execute(&admin).await.unwrap();
    }
}

#[tokio::test]
async fn db_cleanup_worker_pre_sweep_materializes_expiring_ai_usage() {
    let db = common::isolated_env_db().await;
    let pool = db.pool.clone();
    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));

    let tenant = format!("cleanup-ai-{}", Uuid::new_v4().simple());
    let wf_id = Uuid::new_v4().to_string();
    let inst_id = Uuid::new_v4().to_string();
    let old = Utc::now() - chrono::Duration::hours(48);

    seed_instance_with_image(
        &pool,
        &tenant,
        &wf_id,
        &inst_id,
        "completed",
        old,
        Some(old),
    )
    .await;
    insert_step_end_event(
        &pool,
        &inst_id,
        json!({
            "step_id": "turn-old",
            "outputs": {
                "model": "gpt-5.4",
                "usage": { "prompt_tokens": 2500, "completion_tokens": 600 }
            }
        }),
        old,
    )
    .await;

    let before_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM instance_ai_usage WHERE instance_id = $1")
            .bind(&inst_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(before_count, 0);

    let config = DbCleanupWorkerConfig {
        enabled: true,
        poll_interval: Duration::from_millis(50),
        max_age: Duration::from_secs(30 * 24 * 3600),
        batch_size: 100,
        debug_event_max_age: Some(Duration::from_secs(24 * 3600)),
    };
    let worker = DbCleanupWorker::new(pool.clone(), persistence, config);
    let shutdown = worker.shutdown_handle();
    let handle = tokio::spawn(async move {
        worker.run().await;
    });
    tokio::time::sleep(Duration::from_millis(400)).await;
    shutdown.notify_one();
    handle.await.expect("cleanup worker exited");

    // Old step_debug_end event was swept...
    let remaining_debug: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM instance_events WHERE instance_id = $1 AND subtype = 'step_debug_end'",
    )
    .bind(&inst_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(remaining_debug, 0, "expired debug events must be swept");

    // ...and AI usage was materialized beforehand and survived the sweep.
    let rollup = query_ai_usage_rollup(
        &pool,
        &tenant,
        Some(std::slice::from_ref(&wf_id)),
        old - chrono::Duration::hours(1),
        Utc::now() + chrono::Duration::hours(1),
    )
    .await
    .unwrap();
    assert_eq!(rollup.total_runs, 1);
    assert_eq!(rollup.rows.len(), 1);
    assert_eq!(rollup.rows[0].model, "gpt-5.4");
    assert_eq!(rollup.rows[0].prompt_tokens, 2500);
    assert_eq!(rollup.rows[0].completion_tokens, 600);
}

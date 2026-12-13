// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared Postgres fixtures for this crate's database-backed unit tests.
//!
//! All database-backed unit tests run against databases cloned from a single
//! pre-migrated environment template database (`runtara_tmpl_env_<hash>`).
//!
//! - [`db`] clones a fresh isolated database per test (for tests that run
//!   global scans, recovery sweeps, or launch queue queries).
//! - [`running_instance`] and [`persistence`] share one binary-scoped cloned
//!   database for tests that strictly isolate by unique UUID `instance_id`
//!   (never running whole-table sweeps or DDL).

use std::sync::Arc;

use runtara_core::persistence::Persistence;
use runtara_store_postgres::PostgresPersistence;
use runtara_store_postgres::test_db::{DEFAULT_TEST_MAX_CONNECTIONS, TemplateDb, TestDatabase};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tokio::sync::OnceCell;
use uuid::Uuid;

/// Environment schema template (core + environment migrations), shared with
/// integration tests via the same schema tag and advisory lock key.
pub(crate) static ENV_TEMPLATE: TemplateDb = TemplateDb::new("env", 0x5254_454E_5600_0001);

fn env_database_url() -> String {
    std::env::var("TEST_ENVIRONMENT_DATABASE_URL")
        .or_else(|_| std::env::var("RUNTARA_ENVIRONMENT_DATABASE_URL"))
        .expect(
            "db-integration-tests requires TEST_ENVIRONMENT_DATABASE_URL \
             or RUNTARA_ENVIRONMENT_DATABASE_URL",
        )
}

/// Clone an isolated PostgreSQL database pre-migrated with core + environment
/// migrations for a single unit test.
pub(crate) async fn db() -> TestDatabase {
    ENV_TEMPLATE
        .create_db_with_max_connections(
            &env_database_url(),
            &[
                &runtara_store_postgres::migrations::POSTGRES,
                &crate::migrations::ENV_MIGRATOR,
            ],
            DEFAULT_TEST_MAX_CONNECTIONS,
            |pool| async move {
                sqlx::query("CREATE EXTENSION IF NOT EXISTS pgcrypto")
                    .execute(&pool)
                    .await
                    .expect("pgcrypto extension must be available");
                crate::migrations::run(&pool)
                    .await
                    .expect("required combined core/environment migrations must succeed");
            },
        )
        .await
}

/// Binary-scoped isolated database URL for unit tests that strictly isolate by
/// unique UUID `instance_id` and never perform global table sweeps.
///
/// Opens a fresh bounded `PgPool` on the caller's Tokio runtime so runtime
/// shutdown of one `#[tokio::test]` never breaks another test's pool.
async fn shared_unit_pool() -> PgPool {
    static UNIT_DB: OnceCell<TestDatabase> = OnceCell::const_new();
    let db = UNIT_DB.get_or_init(|| async { db().await }).await;
    PgPoolOptions::new()
        .max_connections(DEFAULT_TEST_MAX_CONNECTIONS)
        .connect(&db.url)
        .await
        .expect("required environment unit-test database must accept connections")
}

/// A `Persistence` backed by the binary-scoped unit-test database.
pub(crate) async fn persistence() -> Arc<dyn Persistence> {
    Arc::new(PostgresPersistence::new(shared_unit_pool().await))
}

/// An instance id no other test — or earlier run — can be holding.
pub(crate) fn unique_id(prefix: &str) -> String {
    format!("{prefix}-{}", Uuid::new_v4())
}

/// A registered instance already moved to `running`, the state the environment
/// establishes before a launch.
pub(crate) async fn running_instance(prefix: &str) -> (Arc<dyn Persistence>, String) {
    let persistence = persistence().await;
    let instance_id = unique_id(prefix);
    persistence
        .register_instance(&instance_id, &format!("{prefix}-tenant"))
        .await
        .expect("register instance");
    persistence
        .update_instance_status(
            &instance_id,
            runtara_core::domain::InstanceStatus::Running,
            None,
        )
        .await
        .expect("mark running");
    (persistence, instance_id)
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Isolated per-test PostgreSQL databases for `runtara-server` integration tests.
//!
//! Clones each test's database from a once-migrated template database:
//! - [`server_db`] clones from `runtara_tmpl_server_<hash>` (server schema)
//! - [`runtime_db`] clones from `runtara_tmpl_env_<hash>` (core + environment schema)

use runtara_store_postgres::test_db::{DEFAULT_TEST_MAX_CONNECTIONS, TemplateDb, TestDatabase};

/// Server schema migrator embedded once for test template preparation.
pub static SERVER_MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Pre-migrated server schema template database.
static SERVER_TEMPLATE: TemplateDb = TemplateDb::new("server", 0x5254_5352_5600_0001);

/// Pre-migrated runtime schema template database (core + environment).
static RUNTIME_TEMPLATE: TemplateDb = TemplateDb::new("env", 0x5254_454E_5600_0001);

fn server_database_url() -> String {
    std::env::var("TEST_RUNTARA_SERVER_DATABASE_URL")
        .or_else(|_| std::env::var("RUNTARA_SERVER_DATABASE_URL"))
        .expect(
            "db-integration-tests requires TEST_RUNTARA_SERVER_DATABASE_URL \
             or RUNTARA_SERVER_DATABASE_URL",
        )
}

fn runtime_database_url() -> String {
    std::env::var("TEST_RUNTARA_DATABASE_URL")
        .or_else(|_| std::env::var("TEST_ENVIRONMENT_DATABASE_URL"))
        .or_else(|_| std::env::var("RUNTARA_DATABASE_URL"))
        .expect("db-integration-tests requires TEST_RUNTARA_DATABASE_URL")
}

/// Clone an isolated PostgreSQL database pre-migrated with the server schema.
pub async fn server_db() -> TestDatabase {
    server_db_with_max_connections(DEFAULT_TEST_MAX_CONNECTIONS).await
}

/// Like [`server_db`], with an explicit per-test pool size.
pub async fn server_db_with_max_connections(max_connections: u32) -> TestDatabase {
    let base_url = server_database_url();
    SERVER_TEMPLATE
        .create_db_with_max_connections(
            &base_url,
            &[&SERVER_MIGRATOR],
            max_connections,
            |pool| async move {
                sqlx::query("CREATE EXTENSION IF NOT EXISTS pgcrypto")
                    .execute(&pool)
                    .await
                    .expect("pgcrypto extension must be available");
                SERVER_MIGRATOR
                    .run(&pool)
                    .await
                    .expect("required server migrations must succeed");
            },
        )
        .await
}

/// Clone an isolated PostgreSQL database pre-migrated with the runtime schema
/// (core + environment migrations).
pub async fn runtime_db() -> TestDatabase {
    runtime_db_with_max_connections(DEFAULT_TEST_MAX_CONNECTIONS).await
}

/// Like [`runtime_db`], with an explicit per-test pool size.
pub async fn runtime_db_with_max_connections(max_connections: u32) -> TestDatabase {
    let base_url = runtime_database_url();
    RUNTIME_TEMPLATE
        .create_db_with_max_connections(
            &base_url,
            &[
                &runtara_store_postgres::migrations::POSTGRES,
                &runtara_environment::migrations::ENV_MIGRATOR,
            ],
            max_connections,
            |pool| async move {
                sqlx::query("CREATE EXTENSION IF NOT EXISTS pgcrypto")
                    .execute(&pool)
                    .await
                    .expect("pgcrypto extension must be available");
                runtara_environment::migrations::run(&pool)
                    .await
                    .expect("required combined core/environment migrations must succeed");
            },
        )
        .await
}

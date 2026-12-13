// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Common test infrastructure for runtara-environment integration tests.
//!
//! Provides [`isolated_db`] and [`TestContext`] backed by per-test PostgreSQL
//! databases cloned from a single pre-migrated environment template database
//! (`runtara_tmpl_env_<hash>`). Automatically starts one shared Postgres 16
//! testcontainer per test binary when no database URL env var is set.

#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::{OnceLock, mpsc};

use runtara_store_postgres::test_db::{DEFAULT_TEST_MAX_CONNECTIONS, TemplateDb, TestDatabase};
use sqlx::PgPool;
use testcontainers::ImageExt;
use testcontainers::runners::AsyncRunner;
use testcontainers_modules::postgres::Postgres;
use uuid::Uuid;

/// Image tag for the fallback Postgres container.
const POSTGRES_TEST_IMAGE_TAG: &str = "16-alpine";

/// Environment schema template (core + environment migrations).
static ENV_TEMPLATE: TemplateDb = TemplateDb::new("env", 0x5254_454E_5600_0001);

fn fallback_postgres_url() -> &'static str {
    static FALLBACK_URL: OnceLock<String> = OnceLock::new();
    FALLBACK_URL.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<String>();
        std::thread::Builder::new()
            .name("env-it-pg-owner".to_string())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("build background tokio runtime for environment test Postgres");
                rt.block_on(async move {
                    let container = Postgres::default()
                        .with_tag(POSTGRES_TEST_IMAGE_TAG)
                        .start()
                        .await
                        .expect("required Docker Postgres container must start");
                    let host = container
                        .get_host()
                        .await
                        .expect("required Postgres container host");
                    let port = container
                        .get_host_port_ipv4(5432)
                        .await
                        .expect("required Postgres container port");
                    let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
                    tx.send(url).expect("send Postgres URL");
                    std::future::pending::<()>().await;
                    drop(container);
                });
            })
            .expect("spawn environment Postgres owner thread");
        rx.recv()
            .expect("environment Postgres owner thread failed before becoming ready")
    })
}

async fn resolve_base_database_url() -> String {
    if let Ok(url) = std::env::var("TEST_RUNTARA_DATABASE_URL")
        .or_else(|_| std::env::var("TEST_ENVIRONMENT_DATABASE_URL"))
        .or_else(|_| std::env::var("RUNTARA_ENVIRONMENT_DATABASE_URL"))
    {
        return url;
    }
    tokio::task::spawn_blocking(fallback_postgres_url)
        .await
        .expect("join fallback Postgres init")
        .to_owned()
}

/// Clone an isolated PostgreSQL database pre-migrated with core + environment
/// migrations. Requires `TEST_ENVIRONMENT_DATABASE_URL` or
/// `RUNTARA_ENVIRONMENT_DATABASE_URL` (fails closed without one, matching CI's
/// `db-integration-tests` contract).
pub async fn isolated_env_db() -> TestDatabase {
    isolated_env_db_with_max_connections(DEFAULT_TEST_MAX_CONNECTIONS).await
}

/// Like [`isolated_env_db`], with an explicit per-test pool size.
pub async fn isolated_env_db_with_max_connections(max_connections: u32) -> TestDatabase {
    let base_url = std::env::var("TEST_ENVIRONMENT_DATABASE_URL")
        .or_else(|_| std::env::var("RUNTARA_ENVIRONMENT_DATABASE_URL"))
        .expect(
            "db-integration-tests requires TEST_ENVIRONMENT_DATABASE_URL \
             or RUNTARA_ENVIRONMENT_DATABASE_URL",
        );
    clone_env_db(&base_url, max_connections).await
}

/// Clone an isolated PostgreSQL database, falling back to a shared Docker
/// Postgres container when no database URL env var is set.
pub async fn isolated_db_or_container() -> TestDatabase {
    let base_url = resolve_base_database_url().await;
    clone_env_db(&base_url, DEFAULT_TEST_MAX_CONNECTIONS).await
}

async fn clone_env_db(base_url: &str, max_connections: u32) -> TestDatabase {
    ENV_TEMPLATE
        .create_db_with_max_connections(
            base_url,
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

/// Test context that manages an isolated database and data directory for E2E tests.
pub struct TestContext {
    pub pool: PgPool,
    pub data_dir: PathBuf,
    _temp_dir: tempfile::TempDir,
    /// Tenant IDs used by this test context (kept for API compatibility).
    tenant_ids: std::sync::Mutex<Vec<String>>,
    /// Isolated per-test database; dropped automatically when `TestContext` drops.
    _db: TestDatabase,
}

impl TestContext {
    /// Create a new test context backed by its own isolated PostgreSQL database.
    pub async fn new() -> Result<Self, String> {
        let db = isolated_db_or_container().await;
        let temp_dir =
            tempfile::TempDir::new().map_err(|e| format!("Failed to create temp dir: {}", e))?;
        let data_dir = temp_dir.path().to_path_buf();
        let pool = db.pool.clone();

        Ok(Self {
            pool,
            data_dir,
            _temp_dir: temp_dir,
            tenant_ids: std::sync::Mutex::new(Vec::new()),
            _db: db,
        })
    }

    /// Clean up any existing data for a tenant before starting the test.
    pub async fn cleanup_tenant(&self, tenant_id: &str) {
        {
            let mut ids = self.tenant_ids.lock().unwrap();
            if !ids.contains(&tenant_id.to_string()) {
                ids.push(tenant_id.to_string());
            }
        }

        sqlx::query("DELETE FROM container_registry WHERE tenant_id = $1")
            .bind(tenant_id)
            .execute(&self.pool)
            .await
            .ok();

        sqlx::query("DELETE FROM instance_images WHERE tenant_id = $1")
            .bind(tenant_id)
            .execute(&self.pool)
            .await
            .ok();

        sqlx::query("DELETE FROM instances WHERE tenant_id = $1")
            .bind(tenant_id)
            .execute(&self.pool)
            .await
            .ok();

        sqlx::query("DELETE FROM images WHERE tenant_id = $1")
            .bind(tenant_id)
            .execute(&self.pool)
            .await
            .ok();
    }

    /// Create a test image in the database.
    pub async fn create_test_image(&self, tenant_id: &str, name: &str) -> Uuid {
        {
            let mut ids = self.tenant_ids.lock().unwrap();
            if !ids.contains(&tenant_id.to_string()) {
                ids.push(tenant_id.to_string());
            }
        }

        let image_id = Uuid::new_v4();
        // Every image names its bytes by digest; tests that launch it read
        // them from the default store under this data directory.
        use runtara_environment::artifacts::ArtifactStore;
        let digest = runtara_environment::image_registry::default_artifact_store(&self.data_dir)
            .put(TEST_BINARY)
            .await
            .expect("store test binary");
        sqlx::query(
            r#"
            INSERT INTO images (image_id, tenant_id, name, description, binary_digest, metadata)
            VALUES ($1, $2, $3, 'Test image', $4, $5)
            "#,
        )
        .bind(image_id.to_string())
        .bind(tenant_id)
        .bind(name)
        .bind(digest.as_str())
        .bind(serde_json::json!({ "workflow": { "binaryChecksum": digest.as_str() } }))
        .execute(&self.pool)
        .await
        .expect("Failed to create test image");

        image_id
    }

    /// Get instance status from database.
    pub async fn get_instance_status(&self, instance_id: &str) -> Option<String> {
        let row: Option<(String,)> =
            sqlx::query_as(r#"SELECT status::text FROM instances WHERE instance_id = $1"#)
                .bind(instance_id)
                .fetch_optional(&self.pool)
                .await
                .ok()?;
        row.map(|r| r.0)
    }

    /// Get image from database.
    pub async fn get_image(&self, image_id: &Uuid) -> Option<(String, String)> {
        let row: Option<(String, String)> =
            sqlx::query_as(r#"SELECT tenant_id, name FROM images WHERE image_id = $1"#)
                .bind(image_id.to_string())
                .fetch_optional(&self.pool)
                .await
                .ok()?;
        row
    }

    /// Clean up test data for tenant_ids used by this context only.
    pub async fn cleanup(&self) {
        let tenant_ids = self.tenant_ids.lock().unwrap().clone();
        if tenant_ids.is_empty() {
            return;
        }

        for tenant_id in &tenant_ids {
            sqlx::query("DELETE FROM container_registry WHERE tenant_id = $1")
                .bind(tenant_id)
                .execute(&self.pool)
                .await
                .ok();

            sqlx::query("DELETE FROM instance_images WHERE tenant_id = $1")
                .bind(tenant_id)
                .execute(&self.pool)
                .await
                .ok();

            sqlx::query("DELETE FROM instances WHERE tenant_id = $1")
                .bind(tenant_id)
                .execute(&self.pool)
                .await
                .ok();

            sqlx::query("DELETE FROM images WHERE tenant_id = $1")
                .bind(tenant_id)
                .execute(&self.pool)
                .await
                .ok();
        }
    }
}

/// Helper macro to skip tests if database URL is not set.
/// Note: This is kept for backward compatibility, but tests now auto-start containers.
#[macro_export]
macro_rules! skip_if_no_env_db {
    () => {
        // No-op: tests now auto-start containers if no DB URL is set
    };
}

/// The bytes of every image `create_test_image` registers.
pub const TEST_BINARY: &[u8] = b"mock workflow";

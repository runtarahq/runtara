// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Isolated per-test PostgreSQL databases cloned from pre-migrated templates.
//!
//! Running database tests in parallel against one shared database breaks whenever
//! a test runs a global sweep (`claim_sleeping_instances_due`, `WakeScheduler`,
//! `DbCleanupWorker`, `ExecutionOutboxRelay`, `HeartbeatMonitor`, `reconcile_*`)
//! or DDL (`ALTER TABLE ... ADD CONSTRAINT`). Per-schema isolation via
//! `search_path` does not work cleanly either because migration 056 scans
//! `pg_policy` across the whole database, `pg_stat_activity`/advisory locks are
//! database-scoped, and re-running 60–100+ migrations per test is slow.
//!
//! [`TemplateDb`] solves this cleanly:
//! 1. The first test for a given migration set acquires a cross-process
//!    PostgreSQL advisory lock on the `postgres` admin database, creates a
//!    temporary staging database, installs extensions and runs migrations once,
//!    closes all connections to it, and atomically renames it to
//!    `runtara_tmpl_<tag>_<fingerprint>`.
//! 2. Every test clones its own isolated database via
//!    `CREATE DATABASE "t_<tag>_<uuid>" TEMPLATE "<tmpl>"` (~10–30 ms), opens a
//!    bounded connection pool (`max_connections` defaulting to 4), and drops the
//!    ephemeral database via `DROP DATABASE IF EXISTS ... WITH (FORCE)` on drop.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::{OnceLock, mpsc};
use std::time::Duration;

use sqlx::PgPool;
use sqlx::migrate::Migrator;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use tokio::sync::{Mutex, OnceCell};
use uuid::Uuid;

/// Default connection pool cap for each isolated test database so parallel test
/// execution stays well below PostgreSQL's `max_connections`.
pub const DEFAULT_TEST_MAX_CONNECTIONS: u32 = 4;

/// A reusable pre-migrated PostgreSQL template database.
///
/// Declare one `static` per migration schema (e.g., core, environment, server).
pub struct TemplateDb {
    schema_tag: &'static str,
    lock_key: i64,
    ready: OnceCell<ReadyTemplate>,
}

struct ReadyTemplate {
    admin_options: PgConnectOptions,
    admin_url: String,
    template_name: String,
    clone_lock: Mutex<()>,
}

/// An isolated PostgreSQL database created for a single test.
///
/// Dropping this value schedules `DROP DATABASE IF EXISTS ... WITH (FORCE)` on
/// a dedicated background cleanup thread so databases are reclaimed even if a
/// test panics or exits without calling [`TestDatabase::close`].
pub struct TestDatabase {
    /// Bounded connection pool connected to this test's isolated database.
    pub pool: PgPool,
    /// Full PostgreSQL connection URL for this test's isolated database.
    pub url: String,
    /// Name of this test's isolated database.
    pub name: String,
    admin_url: String,
    closed: bool,
}

impl TemplateDb {
    /// Declare a new template database handle for `schema_tag` (short ASCII
    /// identifier like `"core"`, `"env"`, `"server"`).
    ///
    /// `lock_key` is a cluster-wide PostgreSQL advisory lock key unique to this
    /// schema family so concurrent test binaries never race while creating the
    /// same template.
    pub const fn new(schema_tag: &'static str, lock_key: i64) -> Self {
        Self {
            schema_tag,
            lock_key,
            ready: OnceCell::const_new(),
        }
    }

    /// Create an isolated test database cloned from this template using the
    /// default pool size ([`DEFAULT_TEST_MAX_CONNECTIONS`]).
    ///
    /// `migrators` are hashed to fingerprint the template database name so any
    /// schema change automatically invalidates stale templates. `init` runs
    /// once when creating a fresh template database (typically installing
    /// extensions and running `migrator.run(&pool)`).
    pub async fn create_db<'a, F, Fut>(
        &self,
        base_url: &str,
        migrators: &[&Migrator],
        init: F,
    ) -> TestDatabase
    where
        F: FnOnce(PgPool) -> Fut,
        Fut: Future<Output = ()> + 'a,
    {
        self.create_db_with_max_connections(base_url, migrators, DEFAULT_TEST_MAX_CONNECTIONS, init)
            .await
    }

    /// Like [`TemplateDb::create_db`], with an explicit per-test pool size.
    pub async fn create_db_with_max_connections<'a, F, Fut>(
        &self,
        base_url: &str,
        migrators: &[&Migrator],
        max_connections: u32,
        init: F,
    ) -> TestDatabase
    where
        F: FnOnce(PgPool) -> Fut,
        Fut: Future<Output = ()> + 'a,
    {
        let mut init_opt = Some(init);
        let ready = self
            .ready
            .get_or_init(|| async {
                let init_fn = init_opt
                    .take()
                    .expect("OnceCell init closure called more than once");
                prepare_template(
                    self.schema_tag,
                    self.lock_key,
                    base_url,
                    migrators,
                    |pool| Box::pin(init_fn(pool)),
                )
                .await
            })
            .await;

        clone_from_template(ready, self.schema_tag, max_connections).await
    }
}

/// Core runtime schema template (`runtara_store_postgres::migrations::POSTGRES`).
pub static CORE_TEMPLATE: TemplateDb = TemplateDb::new("core", 0x5254_434F_5245_0001);

/// Create an isolated PostgreSQL database pre-migrated with the core runtime
/// schema (`pgcrypto` + `migrations::POSTGRES`) from `base_url`.
pub async fn create_core_test_db(base_url: &str) -> TestDatabase {
    create_core_test_db_with_max_connections(base_url, DEFAULT_TEST_MAX_CONNECTIONS).await
}

/// Like [`create_core_test_db`], with an explicit per-test pool size.
pub async fn create_core_test_db_with_max_connections(
    base_url: &str,
    max_connections: u32,
) -> TestDatabase {
    CORE_TEMPLATE
        .create_db_with_max_connections(
            base_url,
            &[&crate::migrations::POSTGRES],
            max_connections,
            |pool| async move {
                sqlx::query("CREATE EXTENSION IF NOT EXISTS pgcrypto")
                    .execute(&pool)
                    .await
                    .expect("pgcrypto extension must be available");
                crate::migrations::POSTGRES
                    .run(&pool)
                    .await
                    .expect("core Postgres migrations must succeed");
            },
        )
        .await
}

impl TestDatabase {
    /// Connection URL for the `postgres` admin database on the same server.
    pub fn admin_url(&self) -> &str {
        &self.admin_url
    }

    /// Explicitly close the test pool and drop the ephemeral database now.
    pub async fn close(mut self) {
        self.closed = true;
        self.pool.close().await;
        if let Ok(admin_options) = PgConnectOptions::from_str(&self.admin_url)
            && let Ok(admin_pool) = PgPoolOptions::new()
                .max_connections(1)
                .connect_with(admin_options)
                .await
        {
            let _ = sqlx::query(&format!(
                "DROP DATABASE IF EXISTS \"{}\" WITH (FORCE)",
                self.name
            ))
            .execute(&admin_pool)
            .await;
            admin_pool.close().await;
        }
    }
}

impl Drop for TestDatabase {
    fn drop(&mut self) {
        if !self.closed {
            self.closed = true;
            schedule_cleanup_sql(
                self.admin_url.clone(),
                vec![format!(
                    "DROP DATABASE IF EXISTS \"{}\" WITH (FORCE)",
                    self.name
                )],
            );
        }
    }
}

/// Run best-effort SQL statements sequentially on the `postgres` admin database
/// via the dedicated cleanup thread and wait for them to finish (bounded by a
/// short timeout so teardown can never hang).
///
/// Waiting synchronously guarantees ephemeral databases and cluster-level test
/// roles are actually dropped before the test binary exits, while independent
/// tests' drops still execute concurrently across the cleaner's small pool.
pub fn schedule_cleanup_sql(admin_url: String, statements: Vec<String>) {
    type CleanupJob = (String, Vec<String>, mpsc::Sender<()>);
    static CLEANUP_TX: OnceLock<tokio::sync::mpsc::UnboundedSender<CleanupJob>> = OnceLock::new();
    let tx = CLEANUP_TX.get_or_init(|| {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<CleanupJob>();
        std::thread::Builder::new()
            .name("runtara-test-db-cleaner".to_string())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("build background tokio runtime for test DB cleanup");
                rt.block_on(async move {
                    let mut pools: HashMap<String, PgPool> = HashMap::new();
                    while let Some((admin_url, statements, done_tx)) = rx.recv().await {
                        let pool = match pools.get(&admin_url) {
                            Some(pool) => Some(pool.clone()),
                            None => {
                                if let Ok(opts) = PgConnectOptions::from_str(&admin_url)
                                    && let Ok(pool) = PgPoolOptions::new()
                                        .max_connections(4)
                                        .connect_with(opts)
                                        .await
                                {
                                    pools.insert(admin_url.clone(), pool.clone());
                                    Some(pool)
                                } else {
                                    None
                                }
                            }
                        };
                        if let Some(pool) = pool {
                            tokio::spawn(async move {
                                for sql in statements {
                                    let _ = sqlx::query(&sql).execute(&pool).await;
                                }
                                let _ = done_tx.send(());
                            });
                        } else {
                            let _ = done_tx.send(());
                        }
                    }
                });
            })
            .expect("spawn test DB cleaner thread");
        tx
    });
    let (done_tx, done_rx) = mpsc::channel();
    if tx.send((admin_url, statements, done_tx)).is_ok() {
        let _ = done_rx.recv_timeout(Duration::from_secs(10));
    }
}

type BoxInitFuture<'a> = Pin<Box<dyn Future<Output = ()> + 'a>>;

async fn prepare_template<'a, F>(
    schema_tag: &'static str,
    lock_key: i64,
    base_url: &str,
    migrators: &[&Migrator],
    init: F,
) -> ReadyTemplate
where
    F: FnOnce(PgPool) -> BoxInitFuture<'a>,
{
    let admin_url = replace_database_in_url(base_url, "postgres");
    let admin_options = PgConnectOptions::from_str(&admin_url)
        .expect("valid PostgreSQL connection URL for test template setup");
    let fingerprint = migrations_fingerprint(schema_tag, migrators);
    let template_name = format!("runtara_tmpl_{schema_tag}_{fingerprint:012x}");

    // Single admin connection so pg_advisory_lock / pg_advisory_unlock run on
    // the same PostgreSQL backend session.
    let admin_pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(admin_options.clone())
        .await
        .expect("connect to postgres admin database for template setup");

    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(lock_key)
        .execute(&admin_pool)
        .await
        .expect("acquire template advisory lock");

    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_database WHERE datname = $1)")
            .bind(&template_name)
            .fetch_one(&admin_pool)
            .await
            .expect("check template database existence");

    if !exists {
        let staging = format!(
            "{template_name}_bld_{}",
            &Uuid::new_v4().simple().to_string()[..8]
        );
        create_database_with_retry(&admin_pool, &format!("CREATE DATABASE \"{staging}\"")).await;

        let staging_pool = PgPoolOptions::new()
            .max_connections(2)
            .connect_with(admin_options.clone().database(&staging))
            .await
            .expect("connect to staging template database");

        init(staging_pool.clone()).await;

        // Critical: close all connections to the staging DB before renaming and
        // before any sibling test attempts `CREATE DATABASE ... TEMPLATE`.
        staging_pool.close().await;

        sqlx::query(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE datname = $1 AND pid <> pg_backend_pid()",
        )
        .bind(&staging)
        .execute(&admin_pool)
        .await
        .ok();

        sqlx::query(&format!(
            "ALTER DATABASE \"{staging}\" RENAME TO \"{template_name}\""
        ))
        .execute(&admin_pool)
        .await
        .expect("atomically publish migrated template database");
    }

    sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(lock_key)
        .execute(&admin_pool)
        .await
        .ok();
    admin_pool.close().await;

    ReadyTemplate {
        admin_options,
        admin_url,
        template_name,
        clone_lock: Mutex::new(()),
    }
}

async fn clone_from_template(
    ready: &ReadyTemplate,
    schema_tag: &'static str,
    max_connections: u32,
) -> TestDatabase {
    let db_name = format!("t_{schema_tag}_{}", Uuid::new_v4().simple());
    let create_sql = format!(
        "CREATE DATABASE \"{db_name}\" TEMPLATE \"{}\"",
        ready.template_name
    );

    {
        // Serialize clones within this process to avoid pointless 55006 retries
        // against the same template, while still retrying on 55006 for
        // cross-process clones.
        let _guard = ready.clone_lock.lock().await;
        let admin_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(ready.admin_options.clone())
            .await
            .expect("connect to postgres admin database for test clone");
        create_database_with_retry(&admin_pool, &create_sql).await;
        admin_pool.close().await;
    }

    let url = replace_database_in_url(&ready.admin_url, &db_name);
    let pool = PgPoolOptions::new()
        .max_connections(max_connections.max(1))
        .connect_with(ready.admin_options.clone().database(&db_name))
        .await
        .expect("connect to isolated test database");

    TestDatabase {
        pool,
        url,
        name: db_name,
        admin_url: ready.admin_url.clone(),
        closed: false,
    }
}

async fn create_database_with_retry(admin_pool: &PgPool, create_sql: &str) {
    let mut last_err = None;
    for attempt in 0..80 {
        match sqlx::query(create_sql).execute(admin_pool).await {
            Ok(_) => return,
            Err(err)
                if err.as_database_error().and_then(|db| db.code()).as_deref() == Some("55006")
                    && attempt < 79 =>
            {
                last_err = Some(err);
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(err) => panic!("{create_sql} failed: {err}"),
        }
    }
    panic!(
        "{create_sql} failed after retries: {}",
        last_err.expect("retry error")
    );
}

fn migrations_fingerprint(schema_tag: &str, migrators: &[&Migrator]) -> u64 {
    // 64-bit FNV-1a truncated to 48 bits (12 hex chars) so Postgres DB names
    // stay well below the 63-byte NAMEDATALEN limit.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    };
    mix(schema_tag.as_bytes());
    mix(&[0xff]);
    for migrator in migrators {
        for migration in migrator.iter() {
            mix(&migration.version.to_le_bytes());
            mix(migration.checksum.as_ref());
            mix(&[0xfe]);
        }
        mix(&[0xfd]);
    }
    hash & 0x0000_ffff_ffff_ffff
}

/// Replace the database path segment in a `postgres://` or `postgresql://` URL,
/// preserving credentials, host/port, and query parameters.
pub fn replace_database_in_url(base_url: &str, db_name: &str) -> String {
    let (before_query, query) = match base_url.split_once('?') {
        Some((left, right)) => (left, Some(right)),
        None => (base_url, None),
    };
    let prefix_end = before_query
        .find("://")
        .map(|i| i + 3)
        .expect("PostgreSQL URL must contain '://'");
    let authority = match before_query[prefix_end..].find('/') {
        Some(slash) => &before_query[..prefix_end + slash],
        None => before_query,
    };
    match query {
        Some(q) => format!("{authority}/{db_name}?{q}"),
        None => format!("{authority}/{db_name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_database_in_url_preserves_authority_and_query() {
        assert_eq!(
            replace_database_in_url(
                "postgres://postgres:postgres@localhost:5432/runtara_test?sslmode=disable",
                "t_core_123"
            ),
            "postgres://postgres:postgres@localhost:5432/t_core_123?sslmode=disable"
        );
        assert_eq!(
            replace_database_in_url("postgres://postgres@localhost:5432", "postgres"),
            "postgres://postgres@localhost:5432/postgres"
        );
    }

    #[test]
    fn template_name_stays_within_postgres_identifier_limit() {
        let fp = migrations_fingerprint("server", &[&crate::migrations::POSTGRES]);
        let name = format!("runtara_tmpl_server_{fp:012x}_bld_12345678");
        assert!(name.len() <= 63, "name too long ({}): {name}", name.len());
    }
}

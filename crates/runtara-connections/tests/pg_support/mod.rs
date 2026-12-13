//! Shared Postgres instance + per-test isolated database for integration tests.
//!
//! Uses `TEST_CONNECTIONS_DATABASE_URL` when set (e.g. CI `services: postgres`);
//! otherwise starts a single `Postgres` Docker container once per test binary on
//! a dedicated background runtime thread so every test in the binary shares one
//! container instead of booting a fresh container per test.
//!
//! Each test gets its own isolated database (`conn_t_<uuid>`) with a bounded
//! connection pool (`max_connections = 4`) and automatic background cleanup on
//! drop (`DROP DATABASE IF EXISTS ... WITH (FORCE)`).
#![allow(dead_code)]

use std::sync::{OnceLock, mpsc};

use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use testcontainers::runners::AsyncRunner;
use testcontainers_modules::postgres::Postgres;
use uuid::Uuid;

struct SharedPostgres {
    admin_url: String,
    drop_tx: tokio::sync::mpsc::UnboundedSender<(String, mpsc::Sender<()>)>,
}

static SHARED_PG: OnceLock<SharedPostgres> = OnceLock::new();

fn replace_db_in_url(base_url: &str, db_name: &str) -> String {
    let mut parsed = url::Url::parse(base_url).expect("valid Postgres URL");
    parsed.set_path(&format!("/{db_name}"));
    parsed.to_string()
}

fn shared_postgres() -> &'static SharedPostgres {
    SHARED_PG.get_or_init(|| {
        let (ready_tx, ready_rx) = mpsc::channel::<String>();
        let (drop_tx, mut drop_rx) =
            tokio::sync::mpsc::unbounded_channel::<(String, mpsc::Sender<()>)>();

        std::thread::Builder::new()
            .name("conn-test-pg-owner".to_string())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("build background tokio runtime for test Postgres");
                rt.block_on(async move {
                    // Keep the container alive for the lifetime of the test binary
                    // when using testcontainers; Ryuk reaps it at process exit.
                    let (_container, admin_url) = if let Ok(url) =
                        std::env::var("TEST_CONNECTIONS_DATABASE_URL")
                    {
                        (None, replace_db_in_url(&url, "postgres"))
                    } else {
                        let pg = Postgres::default()
                            .start()
                            .await
                            .expect("required Docker Postgres container must start");
                        let host = pg.get_host().await.expect("Postgres host");
                        let port = pg.get_host_port_ipv4(5432).await.expect("Postgres port");
                        let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
                        (Some(pg), url)
                    };

                    ready_tx
                        .send(admin_url.clone())
                        .expect("send Postgres admin URL");

                    let admin_pool = PgPoolOptions::new()
                        .max_connections(4)
                        .connect(&admin_url)
                        .await
                        .ok();

                    while let Some((db_name, done_tx)) = drop_rx.recv().await {
                        if let Some(pool) = admin_pool.clone() {
                            tokio::spawn(async move {
                                let _ = sqlx::query(&format!(
                                    "DROP DATABASE IF EXISTS \"{db_name}\" WITH (FORCE)"
                                ))
                                .execute(&pool)
                                .await;
                                let _ = done_tx.send(());
                            });
                        } else {
                            let _ = done_tx.send(());
                        }
                    }
                    drop(_container);
                });
            })
            .expect("spawn Postgres test owner thread");

        let admin_url = ready_rx
            .recv()
            .expect("background Postgres test owner failed before becoming ready");
        SharedPostgres { admin_url, drop_tx }
    })
}

/// An isolated ephemeral PostgreSQL database for a single test.
pub struct TestPostgresDb {
    pub pool: PgPool,
    db_name: String,
    drop_tx: tokio::sync::mpsc::UnboundedSender<(String, mpsc::Sender<()>)>,
}

impl TestPostgresDb {
    /// Create a fresh empty database and run `init_sql` statements against it.
    pub async fn with_sql(init_sql: &[&str]) -> Self {
        let shared = tokio::task::spawn_blocking(shared_postgres)
            .await
            .expect("join shared_postgres init");
        let db_name = format!("conn_t_{}", Uuid::new_v4().simple());

        let admin_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&shared.admin_url)
            .await
            .expect("connect to Postgres admin database");
        let create_sql = format!("CREATE DATABASE \"{db_name}\"");
        let mut last_err = None;
        for attempt in 0..40 {
            match sqlx::query(&create_sql).execute(&admin_pool).await {
                Ok(_) => {
                    last_err = None;
                    break;
                }
                Err(err)
                    if err.as_database_error().and_then(|db| db.code()).as_deref()
                        == Some("55006")
                        && attempt < 39 =>
                {
                    last_err = Some(err);
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                }
                Err(err) => panic!("create isolated test database {db_name}: {err}"),
            }
        }
        if let Some(err) = last_err {
            panic!("create isolated test database {db_name} after retries: {err}");
        }
        admin_pool.close().await;

        let test_url = replace_db_in_url(&shared.admin_url, &db_name);
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .connect(&test_url)
            .await
            .expect("connect to isolated test database");

        for statement in init_sql {
            sqlx::query(statement)
                .execute(&pool)
                .await
                .expect("execute test schema statement");
        }

        Self {
            pool,
            db_name,
            drop_tx: shared.drop_tx.clone(),
        }
    }
}

impl Drop for TestPostgresDb {
    fn drop(&mut self) {
        let (done_tx, done_rx) = mpsc::channel();
        if self.drop_tx.send((self.db_name.clone(), done_tx)).is_ok() {
            let _ = done_rx.recv_timeout(std::time::Duration::from_secs(10));
        }
    }
}

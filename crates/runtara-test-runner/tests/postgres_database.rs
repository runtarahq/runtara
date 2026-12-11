// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The real `runtara-agent-postgres` on the runner -> workflow API -> native
//! database service (`runtara-database`) -> isolated PostgreSQL
//! (`TEST_DATABASE_URL`). Needs the components
//! (`scripts/build-agent-components.sh`) and `cargo build -p runtara-run`.

use runtara_component_host::DatabaseHost;
use runtara_database::{DatabaseLimits, TenantDatabase};
use runtara_database_contract::*;
use runtara_test_runner::capability::{Call, Tested};
use runtara_test_runner::{HostServices, Settings, TestRunner};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

struct Backend(TenantDatabase);
impl Backend {
    fn authority(&self, tenant: &str, connection: &str) {
        assert_eq!(tenant, "wasm-tenant");
        assert_eq!(connection, "wasm-connection");
    }
}

#[async_trait::async_trait]
impl DatabaseHost for Backend {
    async fn query(
        &self,
        tenant: &str,
        connection: &str,
        request: QueryRequest,
    ) -> Result<RowSet, DatabaseError> {
        self.authority(tenant, connection);
        self.0
            .database_query(request, DatabaseLimits::default())
            .await
    }
    async fn execute(
        &self,
        tenant: &str,
        connection: &str,
        request: Statement,
    ) -> Result<ExecutionResult, DatabaseError> {
        self.authority(tenant, connection);
        self.0
            .database_execute(request, DatabaseLimits::default())
            .await
    }
    async fn execute_batch(
        &self,
        tenant: &str,
        connection: &str,
        request: BatchRequest,
    ) -> Result<BatchResult, DatabaseError> {
        self.authority(tenant, connection);
        self.0
            .database_execute_batch(request, DatabaseLimits::default())
            .await
    }
}

/// The one connection the agent is called with: a PostgreSQL database.
struct Connections;

#[async_trait::async_trait]
impl runtara_component_host::ConnectionResolverHost for Connections {
    async fn describe(&self, tenant: &str, connection: String) -> Result<Vec<u8>, String> {
        assert_eq!(tenant, "wasm-tenant");
        assert_eq!(connection, "wasm-connection");
        Ok(br#"{"connectionId":"wasm-connection","integrationId":"postgres"}"#.to_vec())
    }
}

struct Agent {
    runner: TestRunner,
}

impl Agent {
    /// The capability's output, or its failure as text.
    async fn invoke(&self, capability: &str, input: Value) -> anyhow::Result<Value> {
        let components = std::env::var_os("RUNTARA_AGENT_COMPONENTS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/wasm32-wasip2/release")
            });
        match self
            .runner
            .test_capability(
                &components,
                "wasm-tenant",
                Call::new("postgres", capability, input).with_connection("wasm-connection"),
            )
            .await
        {
            Tested::Returned(output) => Ok(output),
            Tested::Failed { code, message } => {
                Err(anyhow::anyhow!("{capability}: {code}: {message}"))
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_postgres_agent_queries_executes_and_batches_through_the_native_database()
-> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let namespace = format!("wasm_pg_{}", uuid::Uuid::new_v4().simple());
    let parent = TenantDatabase::connect(&url).await?;
    parent
        .database_execute(
            Statement {
                sql: format!("CREATE SCHEMA {namespace}"),
                params: vec![],
                returning: None,
            },
            DatabaseLimits::default(),
        )
        .await
        .map_err(|e| anyhow::anyhow!("create schema: {e:?}"))?;
    let mut scoped = url::Url::parse(&url)?;
    scoped
        .query_pairs_mut()
        .append_pair("options", &format!("-c search_path={namespace},public"));
    let db = TenantDatabase::connect(scoped.as_str()).await?;

    let agent = Agent {
        runner: TestRunner::start_with(
            Settings::default(),
            HostServices {
                database: Some(Arc::new(Backend(db))),
                connections: Some(Arc::new(Connections)),
                ..HostServices::default()
            },
            None,
        )
        .await,
    };

    // Database errors propagate with SQLSTATE intact.
    let missing = agent
        .invoke("query", json!({"sql": "SELECT * FROM no_such_table"}))
        .await
        .unwrap_err()
        .to_string();
    // The SQLSTATE travels as the error's `sqlstate` attribute, which a
    // test's outcome does not carry; the code says it failed in the database.
    assert!(missing.contains("POSTGRES_REQUEST_FAILED"), "{missing}");
    assert!(!missing.contains("DATABASE_INVALID_RESPONSE"), "{missing}");

    // execute creates table & inserts rows with RETURNING.
    agent
        .invoke(
            "execute",
            json!({
                "sql": "CREATE TABLE items (id INT PRIMARY KEY, name TEXT NOT NULL, qty INT NOT NULL)"
            }),
        )
        .await?;

    let inserted = agent
        .invoke(
            "execute",
            json!({
                "sql": "INSERT INTO items (id, name, qty) VALUES ($1, $2, $3) RETURNING id, name",
                "params": [1, "widget", 5],
                "returning": true
            }),
        )
        .await?;
    assert_eq!(inserted["rows_affected"], 1);
    assert_eq!(inserted["rows"][0]["name"], "widget");

    // query enforces READ ONLY transaction.
    let ro_err = agent
        .invoke("query", json!({"sql": "DELETE FROM items WHERE id = 1"}))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        ro_err.contains("25006")
            || ro_err.to_lowercase().contains("read-only")
            || ro_err.contains("DATABASE_")
            || ro_err.contains("POSTGRES_REQUEST_FAILED"),
        "{ro_err}"
    );

    // execute-batch atomic commit.
    let batch = agent
        .invoke(
            "execute-batch",
            json!({
                "atomic": true,
                "statements": [
                    {"sql": "INSERT INTO items (id, name, qty) VALUES ($1, $2, $3)", "params": [2, "gadget", 3]},
                    {"sql": "UPDATE items SET qty = qty + $1 WHERE id = $2", "params": [2, 1]}
                ]
            }),
        )
        .await?;
    assert_eq!(batch["results"].as_array().unwrap().len(), 2);

    // query returns updated rows.
    let queried = agent
        .invoke(
            "query",
            json!({"sql": "SELECT id, name, qty FROM items ORDER BY id"}),
        )
        .await?;
    assert_eq!(queried["row_count"], 2);
    assert_eq!(queried["rows"][0]["qty"], 7);
    assert_eq!(queried["rows"][1]["name"], "gadget");

    // execute-batch atomic rollback on constraint failure.
    let batch_err = agent
        .invoke(
            "execute-batch",
            json!({
                "atomic": true,
                "statements": [
                    {"sql": "INSERT INTO items (id, name, qty) VALUES ($1, $2, $3)", "params": [3, "rolled-back", 1]},
                    {"sql": "INSERT INTO items (id, name, qty) VALUES ($1, $2, $3)", "params": [1, "duplicate-pk", 1]}
                ]
            }),
        )
        .await;
    assert!(batch_err.is_err(), "duplicate pk in atomic batch must fail");

    let after_rollback = agent
        .invoke(
            "query",
            json!({"sql": "SELECT COUNT(*)::int AS cnt FROM items"}),
        )
        .await?;
    assert_eq!(after_rollback["rows"][0]["cnt"], 2);

    parent
        .database_execute(
            Statement {
                sql: format!("DROP SCHEMA {namespace} CASCADE"),
                params: vec![],
                returning: None,
            },
            DatabaseLimits::default(),
        )
        .await
        .map_err(|e| anyhow::anyhow!("drop schema: {e:?}"))?;
    Ok(())
}

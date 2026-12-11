//! Real built `runtara-agent-postgres` WASM -> workflow API -> native database
//! service (`runtara-database`) -> isolated PostgreSQL. No HTTP listener.
use runtara_component_host::{CallContext, DatabaseHost, HostState};
use runtara_database::{DatabaseLimits, TenantDatabase};
use runtara_database_contract::*;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};
use wasmtime::{
    Store,
    component::{Component, Linker},
};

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

struct Agent {
    engine: Arc<wasmtime::Engine>,
    component: Component,
    linker: Linker<HostState>,
    backend: Arc<Backend>,
}

impl Agent {
    async fn invoke(&self, capability: &str, mut input: Value) -> anyhow::Result<Value> {
        input["_connection"] =
            json!({"connection_id":"wasm-connection","integration_id":"postgres","parameters":{}});
        let state = HostState::new(Arc::new(CallContext::for_test("wasm-tenant")))
            .with_database(self.backend.clone());
        let mut store = Store::new(&self.engine, state);
        let instance = self
            .linker
            .instantiate_async(&mut store, &self.component)
            .await?;
        let interface = instance
            .get_export_index(
                &mut store,
                None,
                "runtara:agent-postgres/capabilities@1.0.0",
            )
            .unwrap();
        let export = instance
            .get_export_index(&mut store, Some(&interface), "invoke")
            .unwrap();
        type Output = (
            Result<
                runtara_component_host::bindings::exports::runtara::agent::capabilities::Outcome,
                runtara_component_host::ErrorInfo,
            >,
        );
        let invoke = instance.get_typed_func::<(String, Vec<u8>), Output>(&mut store, export)?;
        let (output,) = invoke
            .call_async(&mut store, (capability.into(), serde_json::to_vec(&input)?))
            .await?;
        let output = match output.map_err(|e| anyhow::anyhow!("{capability}: {e:?}"))? {
            runtara_component_host::bindings::exports::runtara::agent::capabilities::Outcome::Completed(bytes) => bytes,
            runtara_component_host::bindings::exports::runtara::agent::capabilities::Outcome::Suspended(_) => {
                anyhow::bail!("{capability}: suspended outside a workflow")
            }
        };
        let value: Value = serde_json::from_slice(&output)?;
        Ok(value)
    }
}

#[tokio::test]
async fn built_postgres_agent_query_execute_and_batch_use_native_database() -> anyhow::Result<()> {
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

    let directory = std::env::var_os("RUNTARA_AGENT_COMPONENTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/wasm32-wasip2/release")
        });
    let engine = runtara_component_host::build_engine(&runtara_component_host::EngineConfig {
        cache_dir: None,
        enable_epoch_interruption: false,
        incremental_cache: false,
    })?;
    let component = Component::from_file(&engine, directory.join("runtara_agent_postgres.wasm"))?;
    let linker = runtara_component_host::build_linker(&engine)?;
    let agent = Agent {
        engine,
        component,
        linker,
        backend: Arc::new(Backend(db)),
    };

    // Database errors propagate with SQLSTATE intact.
    let missing = agent
        .invoke("query", json!({"sql": "SELECT * FROM no_such_table"}))
        .await
        .unwrap_err()
        .to_string();
    assert!(missing.contains("42P01"), "{missing}");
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
            || ro_err.contains("DATABASE_"),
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

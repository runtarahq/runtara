//! Real `runtara-agent-postgres` WASM imports, with a native SQL fixture and no HTTP server.
use super::real_agent::{
    cancel_and_reuse_with_state, compose_agent, invoke_named_agent_with_state,
};
use super::*;
use runtara_component_host::{CallContext, DatabaseHost, HostState};
use runtara_database_contract::*;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug)]
enum Operation {
    Query,
    Execute,
    ExecuteBatch,
}

impl Operation {
    fn capability(self) -> &'static str {
        match self {
            Self::Query => "query",
            Self::Execute => "execute",
            Self::ExecuteBatch => "execute-batch",
        }
    }

    fn input(self) -> Value {
        let conn = json!({"connection_id":"fixture-connection","integration_id":"postgres","parameters":{}});
        match self {
            Self::Query => json!({"_connection": conn, "sql": "SELECT 1", "params": []}),
            Self::Execute => {
                json!({"_connection": conn, "sql": "UPDATE fixture SET value = 1", "params": []})
            }
            Self::ExecuteBatch => json!({
                "_connection": conn,
                "atomic": true,
                "statements": [{"sql": "UPDATE fixture SET value = 1", "params": []}]
            }),
        }
    }
}

#[path = "../support/postgres.rs"]
mod sql_fixture;
use sql_fixture::rows;

struct NativeFixture {
    blocked: usize,
    calls: AtomicUsize,
    started: Arc<Notify>,
    cleaned: Arc<Notify>,
    failure: Option<DatabaseError>,
}

impl NativeFixture {
    fn new(blocked: usize) -> Arc<Self> {
        Arc::new(Self {
            blocked,
            calls: AtomicUsize::new(0),
            started: Arc::new(Notify::new()),
            cleaned: Arc::new(Notify::new()),
            failure: None,
        })
    }

    fn state(self: &Arc<Self>) -> HostState {
        HostState::new(Arc::new(CallContext::for_test("fixture-tenant")))
            .with_database(self.clone())
    }

    async fn step(&self, tenant: &str, connection: &str) {
        assert_eq!(tenant, "fixture-tenant");
        assert_eq!(connection, "fixture-connection");
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.blocked > 0 {
            assert!(call <= self.blocked, "agent continued after cancellation");
        }
        if call == self.blocked {
            struct Cleanup(Arc<Notify>);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    self.0.notify_one();
                }
            }
            let _cleanup = Cleanup(self.cleaned.clone());
            self.started.notify_one();
            std::future::pending::<()>().await;
        }
    }
}

#[async_trait::async_trait]
impl DatabaseHost for NativeFixture {
    async fn query(
        &self,
        tenant: &str,
        connection: &str,
        request: QueryRequest,
    ) -> Result<RowSet, DatabaseError> {
        if request.sql == "SELECT 42" {
            assert_eq!(tenant, "fixture-tenant");
            assert_eq!(connection, "fixture-connection");
            assert_eq!(self.calls.load(Ordering::SeqCst), self.blocked);
            return Ok(rows(vec![json!({"value": 42})]));
        }
        self.step(tenant, connection).await;
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        assert_eq!(request.sql, "SELECT 1");
        Ok(rows(vec![json!({"one": 1})]))
    }

    async fn execute(
        &self,
        tenant: &str,
        connection: &str,
        request: Statement,
    ) -> Result<ExecutionResult, DatabaseError> {
        self.step(tenant, connection).await;
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        assert!(request.sql.starts_with("UPDATE"));
        Ok(ExecutionResult {
            rows_affected: 1,
            returned: None,
        })
    }

    async fn execute_batch(
        &self,
        tenant: &str,
        connection: &str,
        request: BatchRequest,
    ) -> Result<BatchResult, DatabaseError> {
        self.step(tenant, connection).await;
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        Ok(BatchResult {
            mode: request.mode,
            results: request
                .statements
                .iter()
                .enumerate()
                .map(|(index, _)| StatementResult {
                    index,
                    result: Ok(ExecutionResult {
                        rows_affected: 1,
                        returned: None,
                    }),
                })
                .collect(),
        })
    }
}

async fn cancellation(operation: Operation) -> anyhow::Result<()> {
    let fixture = NativeFixture::new(1);
    let follow_up = serde_json::to_vec(&json!({
        "_connection": {"connection_id":"fixture-connection","integration_id":"postgres","parameters":{}},
        "sql": "SELECT 42",
        "params": []
    }))?;
    let component = compose_agent(
        "postgres",
        operation.capability(),
        &serde_json::to_vec(&operation.input())?,
        "query",
        &follow_up,
    )?;
    let reuse = cancel_and_reuse_with_state(
        component,
        fixture.state(),
        fixture.started.clone(),
        fixture.cleaned.clone(),
    )
    .await?;
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
    assert_eq!(reuse["rows"][0]["value"], 42);
    Ok(())
}

#[tokio::test]
async fn real_postgres_query_cancels_and_reuses_instance() -> anyhow::Result<()> {
    cancellation(Operation::Query).await
}

#[tokio::test]
async fn real_postgres_execute_cancels_and_reuses_instance() -> anyhow::Result<()> {
    cancellation(Operation::Execute).await
}

#[tokio::test]
async fn real_postgres_execute_batch_cancels_and_reuses_instance() -> anyhow::Result<()> {
    cancellation(Operation::ExecuteBatch).await
}

#[tokio::test]
async fn real_postgres_execute_treats_unknown_outcome_as_permanent() -> anyhow::Result<()> {
    let fixture = Arc::new(NativeFixture {
        blocked: 0,
        calls: AtomicUsize::new(0),
        started: Arc::new(Notify::new()),
        cleaned: Arc::new(Notify::new()),
        failure: Some(DatabaseError {
            code: "DATABASE_TIMEOUT".into(),
            message: "Database operation timed out; commit outcome is unknown".into(),
            outcome: Outcome::Unknown,
            retryable: true,
            sqlstate: None,
            statement_index: None,
        }),
    });
    let err = invoke_named_agent_with_state(
        "postgres",
        fixture.state(),
        "execute",
        serde_json::to_vec(&Operation::Execute.input())?,
    )
    .await?
    .unwrap_err();
    assert_eq!(err.code, "POSTGRES_OUTCOME_UNKNOWN");
    assert!(!err.retryable);
    Ok(())
}

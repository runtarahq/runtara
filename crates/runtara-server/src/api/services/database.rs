//! Native SQL boundary. Identity is supplied by the component host, never JSON.
use std::sync::Arc;

use runtara_component_host::DatabaseHost;
use runtara_connections::ConnectionsFacade;
use runtara_database::{DatabaseLimits, DatabasePoolManager, TenantDatabase};
use runtara_database_contract::*;

pub struct NativeDatabase {
    pub manager: Arc<DatabasePoolManager>,
    pub connections: Arc<ConnectionsFacade>,
}

enum ResolveUrlError {
    Refused(String),
    Unavailable,
}

impl NativeDatabase {
    async fn resolve_postgres_url(
        &self,
        tenant: &str,
        connection_id: &str,
    ) -> Result<String, ResolveUrlError> {
        let conn = self
            .connections
            .get_with_parameters(connection_id, tenant)
            .await
            .map_err(|_| ResolveUrlError::Unavailable)?
            .ok_or(ResolveUrlError::Unavailable)?;

        let integration_id = conn.integration_id.as_deref().unwrap_or("");
        if integration_id != "postgres" {
            return Err(ResolveUrlError::Unavailable);
        }

        let params = conn
            .connection_parameters
            .as_ref()
            .ok_or(ResolveUrlError::Unavailable)?;

        use runtara_connections::sealed::{is_sealed, policy::PG_URL_FIELD};
        if !is_sealed(&params[PG_URL_FIELD]) {
            return Err(ResolveUrlError::Unavailable);
        }

        let sealed = self.connections.sealed().clone();
        super::database_guard::admit_sealed(sealed, tenant, &conn.id, params)
            .await
            .map_err(|reason| {
                ResolveUrlError::Refused(format!(
                    "Connection '{connection_id}' is refused: {reason}"
                ))
            })
    }

    async fn database(
        &self,
        tenant: &str,
        connection: &str,
    ) -> Result<Arc<TenantDatabase>, DatabaseError> {
        authorize(tenant, connection)?;
        let unavailable = || DatabaseError {
            code: "DATABASE_CONNECTION_UNAVAILABLE".into(),
            message: "Database connection is unavailable".into(),
            outcome: Outcome::NotStarted,
            retryable: false,
            sqlstate: None,
            statement_index: None,
        };
        // Recheck ownership/type on every call, then share the pool.
        let url = self
            .resolve_postgres_url(tenant, connection)
            .await
            .map_err(|error| match error {
                // Refused by the address guard: say so, the connection never opened.
                ResolveUrlError::Refused(message) => DatabaseError {
                    code: "DATABASE_CONNECTION_REFUSED".into(),
                    message,
                    outcome: Outcome::NotStarted,
                    retryable: false,
                    sqlstate: None,
                    statement_index: None,
                },
                ResolveUrlError::Unavailable => unavailable(),
            })?;
        self.manager
            .get_database_by_url(tenant, &url)
            .await
            .map_err(|_| unavailable())
    }

    fn limits() -> DatabaseLimits {
        let sql = crate::config::raw_sql_guardrails();
        DatabaseLimits {
            statement_timeout: std::time::Duration::from_millis(sql.statement_timeout_ms),
            operation_timeout: std::time::Duration::from_secs(u64::from(
                crate::config::execution_timeout_policy()
                    .default_timeout()
                    .as_secs(),
            )),
            max_rows: usize::try_from(sql.max_rows).unwrap_or(usize::MAX),
            max_response_bytes: usize::try_from(sql.max_response_bytes)
                .unwrap_or(MAX_RESPONSE_BYTES)
                .min(MAX_RESPONSE_BYTES),
            max_batch_statements: MAX_BATCH_STATEMENTS,
        }
    }
}

fn authorize(tenant: &str, connection: &str) -> Result<(), DatabaseError> {
    if tenant.trim().is_empty() || connection.trim().is_empty() {
        return Err(DatabaseError::invalid("Tenant and connection are required"));
    }
    Ok(())
}

fn audit<T>(
    tenant: &str,
    connection: &str,
    operation: &str,
    started: std::time::Instant,
    result: &Result<T, DatabaseError>,
) {
    // No SQL text or parameters: literals and driver diagnostics can contain secrets.
    tracing::info!(target: "runtara::raw_sql_audit", tenant_id = tenant, connection_id = connection,
        operation, duration_ms = started.elapsed().as_millis() as u64,
        outcome = if result.is_ok() { "ok" } else { "error" },
        error_code = result.as_ref().err().map(|e| e.code.as_str()).unwrap_or(""),
        "native workflow SQL");
}

#[async_trait::async_trait]
impl DatabaseHost for NativeDatabase {
    async fn query(
        &self,
        tenant: &str,
        connection: &str,
        request: QueryRequest,
    ) -> Result<RowSet, DatabaseError> {
        let started = std::time::Instant::now();
        let result = async {
            self.database(tenant, connection)
                .await?
                .database_query(request, Self::limits())
                .await
        }
        .await;
        audit(tenant, connection, "query", started, &result);
        result
    }
    async fn execute(
        &self,
        tenant: &str,
        connection: &str,
        request: Statement,
    ) -> Result<ExecutionResult, DatabaseError> {
        let started = std::time::Instant::now();
        let result = async {
            self.database(tenant, connection)
                .await?
                .database_execute(request, Self::limits())
                .await
        }
        .await;
        audit(tenant, connection, "execute", started, &result);
        result
    }
    async fn execute_batch(
        &self,
        tenant: &str,
        connection: &str,
        request: BatchRequest,
    ) -> Result<BatchResult, DatabaseError> {
        let started = std::time::Instant::now();
        let result = async {
            self.database(tenant, connection)
                .await?
                .database_execute_batch(request, Self::limits())
                .await
        }
        .await;
        audit(tenant, connection, "execute-batch", started, &result);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_tenant_and_a_connection_are_required_before_connection_lookup() {
        assert!(authorize("tenant", "connection").is_ok());
        for (tenant, connection) in [("", "connection"), ("tenant", "")] {
            assert_eq!(
                authorize(tenant, connection).unwrap_err().code,
                "DATABASE_INVALID_REQUEST"
            );
        }
    }
}

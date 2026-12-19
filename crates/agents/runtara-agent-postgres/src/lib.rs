#![allow(clippy::result_large_err)]
// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! PostgreSQL query and execute agent — WebAssembly Component.
//!
//! Runs parameterized PostgreSQL queries, write statements, and batches against
//! a tenant's `postgres` connection through the host `/v1/database` boundary
//! (authenticated and relayed by `seal`). The component never sees credentials
//! or opens sockets directly.

pub mod sql_client;

use runtara_agent_kit::{AgentError, RawConnection, require_connection};
use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use runtara_database_contract::{
    BatchMode, BatchRequest, Column, DatabaseError, Outcome, QueryRequest, ResultSpec, RowSet,
    SqlType, SqlValue, Statement,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sql_client::{HostSqlClient, SqlClient};

fn require_connection_id(connection: &Option<RawConnection>) -> Result<&str, AgentError> {
    let conn = require_connection(connection, "POSTGRES")?;
    let id = conn.connection_id.trim();
    if id.is_empty() {
        return Err(AgentError::permanent(
            "POSTGRES_MISSING_CONNECTION",
            "PostgreSQL step requires a connection with a non-empty connection_id",
        ));
    }
    Ok(id)
}

/// Convert a capability parameter JSON value into a typed [`SqlValue`].
///
/// Accepts either:
/// - Explicit typed object `{"type": "<sql_type>", "value": <v>}` (where
///   `"value": null` binds a typed SQL `NULL`), or
/// - Plain JSON values (`null`, `bool`, integer/float number, string, array,
///   object — arrays and objects bind as JSONB).
pub fn json_to_sql_value(value: Value) -> Result<SqlValue, AgentError> {
    if let Value::Object(ref map) = value
        && map.len() == 2
        && let (Some(Value::String(kind)), Some(inner)) = (map.get("type"), map.get("value"))
    {
        return typed_param_to_sql_value(kind, inner.clone());
    }
    Ok(match value {
        Value::Null => SqlValue::Null(SqlType::Text),
        Value::Bool(b) => SqlValue::Boolean(b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                SqlValue::Integer(i.to_string())
            } else if let Some(u) = n.as_u64() {
                SqlValue::Decimal(u.to_string())
            } else if let Some(f) = n.as_f64() {
                SqlValue::Float(f)
            } else {
                SqlValue::Decimal(n.to_string())
            }
        }
        Value::String(s) => SqlValue::Text(s),
        other => SqlValue::Json(other),
    })
}

fn typed_param_to_sql_value(kind: &str, value: Value) -> Result<SqlValue, AgentError> {
    let sql_type = match kind.to_ascii_lowercase().as_str() {
        "text" | "string" | "enum" => SqlType::Text,
        "integer" | "int" => SqlType::Integer,
        "decimal" | "numeric" => SqlType::Decimal,
        "float" | "double" => SqlType::Float,
        "boolean" | "bool" => SqlType::Boolean,
        "json" | "jsonb" => SqlType::Json,
        "timestamp" => SqlType::Timestamp,
        "timestamptz" => SqlType::TimestampTz,
        "date" => SqlType::Date,
        "time" => SqlType::Time,
        "uuid" => SqlType::Uuid,
        "vector" => SqlType::Vector,
        other => {
            return Err(AgentError::permanent(
                "POSTGRES_INVALID_PARAM",
                format!("Unsupported PostgreSQL parameter type '{other}'"),
            ));
        }
    };

    if value.is_null() {
        return Ok(SqlValue::Null(sql_type));
    }

    match sql_type {
        SqlType::Text => match value {
            Value::String(s) => Ok(SqlValue::Text(s)),
            other => Ok(SqlValue::Text(other.to_string())),
        },
        SqlType::Integer => match value {
            Value::Number(n) if n.is_i64() => Ok(SqlValue::Integer(n.to_string())),
            Value::String(s) if s.trim().parse::<i64>().is_ok() => {
                Ok(SqlValue::Integer(s.trim().to_string()))
            }
            _ => Err(AgentError::permanent(
                "POSTGRES_INVALID_PARAM",
                "Expected integer value for 'integer' parameter",
            )),
        },
        SqlType::Decimal => match value {
            Value::Number(n) => Ok(SqlValue::Decimal(n.to_string())),
            Value::String(s) => Ok(SqlValue::Decimal(s)),
            _ => Err(AgentError::permanent(
                "POSTGRES_INVALID_PARAM",
                "Expected number or string for 'decimal' parameter",
            )),
        },
        SqlType::Float => match value {
            Value::Number(n) => n
                .as_f64()
                .map(SqlValue::Float)
                .ok_or_else(|| AgentError::permanent("POSTGRES_INVALID_PARAM", "Invalid float")),
            Value::String(s) => s
                .trim()
                .parse::<f64>()
                .map(SqlValue::Float)
                .map_err(|_| AgentError::permanent("POSTGRES_INVALID_PARAM", "Invalid float")),
            _ => Err(AgentError::permanent(
                "POSTGRES_INVALID_PARAM",
                "Expected number for 'float' parameter",
            )),
        },
        SqlType::Boolean => value.as_bool().map(SqlValue::Boolean).ok_or_else(|| {
            AgentError::permanent(
                "POSTGRES_INVALID_PARAM",
                "Expected boolean for 'boolean' parameter",
            )
        }),
        SqlType::Json => Ok(SqlValue::Json(value)),
        SqlType::Timestamp => value
            .as_str()
            .map(|s| SqlValue::Timestamp(s.to_string()))
            .ok_or_else(|| {
                AgentError::permanent(
                    "POSTGRES_INVALID_PARAM",
                    "Expected ISO-8601 string for 'timestamp' parameter",
                )
            }),
        SqlType::TimestampTz => value
            .as_str()
            .map(|s| SqlValue::TimestampTz(s.to_string()))
            .ok_or_else(|| {
                AgentError::permanent(
                    "POSTGRES_INVALID_PARAM",
                    "Expected RFC-3339 string for 'timestamptz' parameter",
                )
            }),
        SqlType::Date => value
            .as_str()
            .map(|s| SqlValue::Date(s.to_string()))
            .ok_or_else(|| {
                AgentError::permanent(
                    "POSTGRES_INVALID_PARAM",
                    "Expected YYYY-MM-DD string for 'date' parameter",
                )
            }),
        SqlType::Time => value
            .as_str()
            .map(|s| SqlValue::Time(s.to_string()))
            .ok_or_else(|| {
                AgentError::permanent(
                    "POSTGRES_INVALID_PARAM",
                    "Expected HH:MM:SS string for 'time' parameter",
                )
            }),
        SqlType::Uuid => value
            .as_str()
            .map(|s| SqlValue::Uuid(s.to_string()))
            .ok_or_else(|| {
                AgentError::permanent(
                    "POSTGRES_INVALID_PARAM",
                    "Expected UUID string for 'uuid' parameter",
                )
            }),
        SqlType::Vector => {
            let items = value.as_array().ok_or_else(|| {
                AgentError::permanent(
                    "POSTGRES_INVALID_PARAM",
                    "Expected number array for 'vector' parameter",
                )
            })?;
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let f = item.as_f64().ok_or_else(|| {
                    AgentError::permanent(
                        "POSTGRES_INVALID_PARAM",
                        "Vector elements must be finite numbers",
                    )
                })?;
                if !f.is_finite() {
                    return Err(AgentError::permanent(
                        "POSTGRES_INVALID_PARAM",
                        "Vector elements must be finite numbers",
                    ));
                }
                out.push(f as f32);
            }
            Ok(SqlValue::Vector(out))
        }
    }
}

fn convert_params(params: Vec<Value>) -> Result<Vec<SqlValue>, AgentError> {
    params.into_iter().map(json_to_sql_value).collect()
}

/// Convert a [`SqlValue`] returned by the host database runner into JSON.
pub fn sql_value_to_json(value: SqlValue) -> Value {
    match value {
        SqlValue::Null(_) => Value::Null,
        SqlValue::Text(s)
        | SqlValue::Timestamp(s)
        | SqlValue::TimestampTz(s)
        | SqlValue::Date(s)
        | SqlValue::Time(s)
        | SqlValue::Uuid(s) => Value::String(s),
        SqlValue::Integer(s) => s
            .parse::<i64>()
            .map(Value::from)
            .unwrap_or(Value::String(s)),
        SqlValue::Decimal(s) => s
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .unwrap_or(Value::String(s)),
        SqlValue::Float(f) => serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        SqlValue::Boolean(b) => Value::Bool(b),
        SqlValue::Json(v) => v,
        SqlValue::Vector(v) => Value::Array(
            v.into_iter()
                .map(|f| {
                    serde_json::Number::from_f64(f64::from(f))
                        .map(Value::Number)
                        .unwrap_or(Value::Null)
                })
                .collect(),
        ),
    }
}

fn row_set_to_json(row_set: RowSet) -> (Vec<String>, Vec<Value>) {
    let columns: Vec<String> = row_set.columns.iter().map(|c| c.name.clone()).collect();
    let rows = row_set
        .rows
        .into_iter()
        .map(|row| {
            let mut obj = Map::with_capacity(row_set.columns.len());
            for (col, val) in row_set.columns.iter().zip(row) {
                obj.insert(col.name.clone(), sql_value_to_json(val));
            }
            Value::Object(obj)
        })
        .collect();
    (columns, rows)
}

fn map_database_error(err: DatabaseError, read_only: bool) -> AgentError {
    let mut agent_err = match err.code.as_str() {
        "DATABASE_RESULT_TOO_LARGE" | "DATABASE_REQUEST_TOO_LARGE" => {
            AgentError::permanent("POSTGRES_PAYLOAD_TOO_LARGE", err.message)
        }
        _ if !read_only && err.outcome == Outcome::Unknown => AgentError::permanent(
            "POSTGRES_OUTCOME_UNKNOWN",
            format!(
                "{}. The write may have committed; check database state before retrying",
                err.message.trim_end_matches('.')
            ),
        ),
        _ if err.retryable
            && (read_only || matches!(err.outcome, Outcome::NotStarted | Outcome::RolledBack)) =>
        {
            AgentError::transient("POSTGRES_UPSTREAM_ERROR", err.message)
        }
        _ => AgentError::permanent("POSTGRES_REQUEST_FAILED", err.message),
    };
    if let Some(sqlstate) = err.sqlstate {
        agent_err = agent_err.with_attr("sqlstate", sqlstate);
    }
    if let Some(idx) = err.statement_index {
        agent_err = agent_err.with_attr("statement_index", idx.to_string());
    }
    agent_err
}

// ============================================================================
// Capability: query
// ============================================================================

#[derive(Debug, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Query Input")]
pub struct QueryInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "SQL",
        summary = "The SQL query that reads the rows.",
        description = "One read-only PostgreSQL SELECT statement with positional parameters ($1..$n). Executed in a READ ONLY transaction with server-enforced statement timeout, row cap, and response byte cap.",
        example = "SELECT id, email FROM users WHERE active = $1 ORDER BY created_at DESC LIMIT 50"
    )]
    pub sql: String,

    #[field(
        display_name = "Parameters",
        summary = "Values for $1, $2 and so on in your query, in order.",
        description = "Positional parameters bound in order ($1 = first). Plain JSON values bind automatically; use {\"type\":\"uuid|timestamptz|date|time|decimal|integer|text|boolean|json|vector\",\"value\":...} when an explicit PostgreSQL type is needed.",
        example = r#"[true]"#
    )]
    #[serde(default)]
    pub params: Vec<Value>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(
    display_name = "Query Output",
    description = "Rows returned by the read-only SQL query."
)]
pub struct QueryOutput {
    #[field(
        display_name = "Rows",
        description = "Result rows as JSON objects keyed by column name"
    )]
    pub rows: Vec<Value>,

    #[field(display_name = "Row Count", description = "Number of rows returned")]
    pub row_count: i64,

    #[field(display_name = "Columns", description = "Column names in result order")]
    pub columns: Vec<String>,
}

async fn run_query(client: &impl SqlClient, input: QueryInput) -> Result<QueryOutput, AgentError> {
    let connection_id = require_connection_id(&input._connection)?.to_string();
    let params = convert_params(input.params)?;
    let row_set = client
        .query(
            &connection_id,
            QueryRequest {
                sql: input.sql,
                params,
                result_schema: ResultSpec::Raw,
            },
        )
        .await
        .map_err(|e| map_database_error(e, true))?;
    let (columns, rows) = row_set_to_json(row_set);
    let row_count = rows.len() as i64;
    Ok(QueryOutput {
        rows,
        row_count,
        columns,
    })
}

#[capability(
    module = "postgres",
    display_name = "Query",
    summary = "Read rows from your database with a SQL query.",
    description = "Run one read-only parameterized SQL query against a PostgreSQL connection. Enforces a READ ONLY transaction, statement timeout, and row/byte caps.",
    side_effects = false,
    errors(
        permanent(
            "POSTGRES_REQUEST_FAILED",
            "SQL failed deterministically: syntax error, permission denied, invalid parameter, or statement timeout"
        ),
        transient(
            "POSTGRES_UPSTREAM_ERROR",
            "Transient database connection or serialization failure safe to retry"
        ),
        permanent(
            "POSTGRES_PAYLOAD_TOO_LARGE",
            "Query result or request exceeded the configured row or byte limit"
        )
    )
)]
pub async fn query(input: QueryInput) -> Result<QueryOutput, AgentError> {
    run_query(&HostSqlClient, input).await
}

// ============================================================================
// Capability: execute
// ============================================================================

#[derive(Debug, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Execute Input")]
pub struct ExecuteInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "SQL",
        summary = "The SQL statement that changes the rows or tables.",
        description = "One parameterized PostgreSQL write statement (INSERT, UPDATE, DELETE, TRUNCATE, or DDL) with positional placeholders ($1..$n). Write idempotent SQL (e.g. ON CONFLICT) for at-least-once safety.",
        example = "INSERT INTO orders (external_id, total) VALUES ($1, $2) ON CONFLICT (external_id) DO UPDATE SET total = EXCLUDED.total RETURNING id"
    )]
    pub sql: String,

    #[field(
        display_name = "Parameters",
        summary = "Values for $1, $2 and so on in your statement, in order.",
        description = "Positional parameters bound in order ($1 = first). Plain JSON values bind automatically; use {\"type\":\"...\",\"value\":...} for explicit PostgreSQL types.",
        example = r#"["ord_123", {"type": "decimal", "value": "49.99"}]"#
    )]
    #[serde(default)]
    pub params: Vec<Value>,

    #[field(
        display_name = "Returning",
        description = "Set true when the statement includes a RETURNING clause and you want the returned rows.",
        default = "false"
    )]
    #[serde(default)]
    pub returning: bool,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(
    display_name = "Execute Output",
    description = "Rows affected and optional RETURNING rows from the write statement."
)]
pub struct ExecuteOutput {
    #[field(
        display_name = "Rows Affected",
        description = "Number of rows affected (0 for DDL/TRUNCATE)"
    )]
    pub rows_affected: i64,

    #[field(
        display_name = "Rows",
        description = "Rows returned when returning=true"
    )]
    pub rows: Vec<Value>,
}

async fn run_execute(
    client: &impl SqlClient,
    input: ExecuteInput,
) -> Result<ExecuteOutput, AgentError> {
    let connection_id = require_connection_id(&input._connection)?.to_string();
    let params = convert_params(input.params)?;
    let res = client
        .execute(
            &connection_id,
            Statement {
                sql: input.sql,
                params,
                returning: input.returning.then_some(ResultSpec::Raw),
            },
        )
        .await
        .map_err(|e| map_database_error(e, false))?;
    let rows = res
        .returned
        .map(|rs| row_set_to_json(rs).1)
        .unwrap_or_default();
    Ok(ExecuteOutput {
        rows_affected: res.rows_affected as i64,
        rows,
    })
}

#[capability(
    module = "postgres",
    display_name = "Execute",
    summary = "Change rows or tables in your database with one SQL statement.",
    description = "Run one parameterized SQL write statement (INSERT, UPDATE, DELETE, DDL) against a PostgreSQL connection. Retries transient errors only when the host confirms the write did not commit; unknown outcomes fail permanently.",
    side_effects = true,
    errors(
        permanent(
            "POSTGRES_REQUEST_FAILED",
            "SQL failed deterministically: syntax, constraint violation, insufficient privilege, or statement timeout"
        ),
        transient(
            "POSTGRES_UPSTREAM_ERROR",
            "Transient database failure with a confirmed not-started or rolled-back outcome"
        ),
        permanent(
            "POSTGRES_OUTCOME_UNKNOWN",
            "Database write outcome is unknown (e.g. deadline exceeded); never auto-retried"
        ),
        permanent(
            "POSTGRES_PAYLOAD_TOO_LARGE",
            "Request or RETURNING payload exceeded the configured byte limit"
        )
    )
)]
pub async fn execute(input: ExecuteInput) -> Result<ExecuteOutput, AgentError> {
    run_execute(&HostSqlClient, input).await
}

// ============================================================================
// Capability: execute_batch
// ============================================================================

#[derive(Debug, Deserialize)]
pub struct BatchStatementInput {
    pub sql: String,
    #[serde(default)]
    pub params: Vec<Value>,
    #[serde(default)]
    pub returning: bool,
}

#[derive(Debug, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Execute Batch Input")]
pub struct ExecuteBatchInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Statements",
        summary = "The SQL statements to run, in order.",
        description = "Array of SQL statement objects ({sql, params?, returning?}) executed in order (max 1,000 statements).",
        example = r#"[{"sql": "UPDATE accounts SET balance = balance - $1 WHERE id = $2", "params": [100, 1]}, {"sql": "UPDATE accounts SET balance = balance + $1 WHERE id = $2", "params": [100, 2]}]"#
    )]
    pub statements: Vec<Value>,

    #[field(
        display_name = "Atomic",
        description = "When true (default), all statements run inside a single transaction and roll back together on any failure. When false, each statement runs independently.",
        default = "true"
    )]
    #[serde(default = "default_true")]
    pub atomic: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(
    display_name = "Execute Batch Output",
    description = "Per-statement execution outcomes for the batch."
)]
pub struct ExecuteBatchOutput {
    #[field(
        display_name = "Results",
        description = "Per-statement results ({index, rows_affected, rows, error?})"
    )]
    pub results: Vec<Value>,

    #[field(
        display_name = "Statement Count",
        description = "Number of statement results returned"
    )]
    pub statement_count: i64,
}

async fn run_execute_batch(
    client: &impl SqlClient,
    input: ExecuteBatchInput,
) -> Result<ExecuteBatchOutput, AgentError> {
    let connection_id = require_connection_id(&input._connection)?.to_string();
    let mut statements = Vec::with_capacity(input.statements.len());
    for (idx, raw) in input.statements.into_iter().enumerate() {
        let parsed: BatchStatementInput = serde_json::from_value(raw).map_err(|e| {
            AgentError::permanent(
                "POSTGRES_INVALID_PARAM",
                format!("Invalid batch statement at index {idx}: {e}"),
            )
        })?;
        statements.push(Statement {
            sql: parsed.sql,
            params: convert_params(parsed.params)?,
            returning: parsed.returning.then_some(ResultSpec::Raw),
        });
    }
    let batch = client
        .execute_batch(
            &connection_id,
            BatchRequest {
                mode: if input.atomic {
                    BatchMode::Atomic
                } else {
                    BatchMode::Independent
                },
                statements,
            },
        )
        .await
        .map_err(|e| map_database_error(e, false))?;

    let results: Vec<Value> = batch
        .results
        .into_iter()
        .map(|entry| match entry.result {
            Ok(exec) => {
                let rows = exec
                    .returned
                    .map(|rs| row_set_to_json(rs).1)
                    .unwrap_or_default();
                serde_json::json!({
                    "index": entry.index,
                    "ok": true,
                    "rows_affected": exec.rows_affected,
                    "rows": rows,
                })
            }
            Err(err) => serde_json::json!({
                "index": entry.index,
                "ok": false,
                "error": {
                    "code": err.code,
                    "message": err.message,
                    "sqlstate": err.sqlstate,
                },
            }),
        })
        .collect();
    let statement_count = results.len() as i64;
    Ok(ExecuteBatchOutput {
        results,
        statement_count,
    })
}

#[capability(
    module = "postgres",
    display_name = "Execute Batch",
    summary = "Run several SQL statements against your database, all or none.",
    description = "Run a batch of parameterized SQL statements against a PostgreSQL connection (atomically in one transaction by default).",
    side_effects = true,
    errors(
        permanent(
            "POSTGRES_REQUEST_FAILED",
            "Batch failed deterministically: syntax, constraint violation, insufficient privilege, or invalid statement"
        ),
        transient(
            "POSTGRES_UPSTREAM_ERROR",
            "Transient database failure with a confirmed not-started or rolled-back outcome"
        ),
        permanent(
            "POSTGRES_OUTCOME_UNKNOWN",
            "Batch outcome is unknown; never auto-retried"
        ),
        permanent(
            "POSTGRES_PAYLOAD_TOO_LARGE",
            "Batch request or RETURNING payload exceeded configured limits"
        )
    )
)]
pub async fn execute_batch(input: ExecuteBatchInput) -> Result<ExecuteBatchOutput, AgentError> {
    run_execute_batch(&HostSqlClient, input).await
}

// ============================================================================
// AgentInfo assembler (host-only)
// ============================================================================

#[cfg(not(target_arch = "wasm32"))]
pub fn agent_info() -> runtara_dsl::agent_meta::AgentInfo {
    use runtara_dsl::agent_meta::{
        AgentInfo, CapabilityMeta, InputTypeMeta, OutputTypeMeta, capability_to_api_with_types,
    };
    use std::collections::HashMap;

    let caps: &[&'static CapabilityMeta] = &[
        &__CAPABILITY_META_QUERY,
        &__CAPABILITY_META_EXECUTE,
        &__CAPABILITY_META_EXECUTE_BATCH,
    ];

    let input_types: HashMap<&'static str, &'static InputTypeMeta> = [
        ("QueryInput", &__INPUT_META_QueryInput),
        ("ExecuteInput", &__INPUT_META_ExecuteInput),
        ("ExecuteBatchInput", &__INPUT_META_ExecuteBatchInput),
    ]
    .into_iter()
    .collect();

    let output_types: HashMap<&'static str, &'static OutputTypeMeta> = [
        ("QueryOutput", &__OUTPUT_META_QueryOutput),
        ("ExecuteOutput", &__OUTPUT_META_ExecuteOutput),
        ("ExecuteBatchOutput", &__OUTPUT_META_ExecuteBatchOutput),
    ]
    .into_iter()
    .collect();

    let capabilities = caps
        .iter()
        .map(|cap| {
            capability_to_api_with_types(
                cap,
                input_types.get(cap.input_type).copied(),
                output_types.get(cap.output_type).copied(),
                &output_types,
            )
        })
        .collect();

    AgentInfo {
        id: "postgres".into(),
        name: "PostgreSQL".into(),
        description:
            "Execute parameterized read-only queries, write statements, and transactional \
                      SQL batches against a PostgreSQL connection."
                .into(),
        has_side_effects: true,
        supports_connections: true,
        integration_ids: vec!["postgres".to_string()],
        capabilities,
    }
}

// ============================================================================
// Wasm component plumbing
// ============================================================================

runtara_agent_macro::agent_component!(
    agent = "postgres",
    capabilities = [query, execute, execute_batch]
);

// Suppress unused import warning on host targets when Column is only used in tests.
#[allow(dead_code)]
fn _column_marker(_: &Column) {}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_database_contract::{BatchResult, ExecutionResult, StatementResult};
    use serde_json::json;

    struct FakeClient {
        row_set: Option<RowSet>,
        exec_result: Option<ExecutionResult>,
        batch_result: Option<BatchResult>,
        error: Option<DatabaseError>,
    }

    impl SqlClient for FakeClient {
        async fn query(
            &self,
            _connection: &str,
            _request: QueryRequest,
        ) -> Result<RowSet, DatabaseError> {
            if let Some(err) = &self.error {
                return Err(err.clone());
            }
            Ok(self.row_set.clone().unwrap_or_default())
        }

        async fn execute(
            &self,
            _connection: &str,
            _request: Statement,
        ) -> Result<ExecutionResult, DatabaseError> {
            if let Some(err) = &self.error {
                return Err(err.clone());
            }
            Ok(self.exec_result.clone().unwrap_or(ExecutionResult {
                rows_affected: 0,
                returned: None,
            }))
        }

        async fn execute_batch(
            &self,
            _connection: &str,
            _request: BatchRequest,
        ) -> Result<BatchResult, DatabaseError> {
            if let Some(err) = &self.error {
                return Err(err.clone());
            }
            Ok(self.batch_result.clone().unwrap_or(BatchResult {
                mode: BatchMode::Atomic,
                results: vec![],
            }))
        }
    }

    fn conn() -> Option<RawConnection> {
        Some(RawConnection {
            connection_id: "conn-pg".into(),
            connection_subtype: None,
            integration_id: "postgres".into(),
            parameters: json!({}),
            rate_limit_config: None,
            metadata: None,
        })
    }

    #[test]
    fn json_and_typed_params_convert_cleanly() {
        assert_eq!(
            json_to_sql_value(json!(null)).unwrap(),
            SqlValue::Null(SqlType::Text)
        );
        assert_eq!(
            json_to_sql_value(json!(true)).unwrap(),
            SqlValue::Boolean(true)
        );
        assert_eq!(
            json_to_sql_value(json!(42)).unwrap(),
            SqlValue::Integer("42".into())
        );
        assert_eq!(
            json_to_sql_value(json!("hi")).unwrap(),
            SqlValue::Text("hi".into())
        );
        assert_eq!(
            json_to_sql_value(
                json!({"type": "uuid", "value": "550e8400-e29b-41d4-a716-446655440000"})
            )
            .unwrap(),
            SqlValue::Uuid("550e8400-e29b-41d4-a716-446655440000".into())
        );
        assert_eq!(
            json_to_sql_value(json!({"type": "integer", "value": null})).unwrap(),
            SqlValue::Null(SqlType::Integer)
        );
        assert_eq!(
            json_to_sql_value(json!({"a": 1})).unwrap(),
            SqlValue::Json(json!({"a": 1}))
        );
    }

    #[tokio::test]
    async fn query_decodes_rows_and_columns() {
        let client = FakeClient {
            row_set: Some(RowSet {
                columns: vec![
                    Column {
                        name: "id".into(),
                        database_type: "INT8".into(),
                        value_type: SqlType::Integer,
                    },
                    Column {
                        name: "name".into(),
                        database_type: "TEXT".into(),
                        value_type: SqlType::Text,
                    },
                ],
                rows: vec![vec![
                    SqlValue::Integer("7".into()),
                    SqlValue::Text("alice".into()),
                ]],
            }),
            exec_result: None,
            batch_result: None,
            error: None,
        };
        let out = run_query(
            &client,
            QueryInput {
                _connection: conn(),
                sql: "SELECT id, name FROM users".into(),
                params: vec![],
            },
        )
        .await
        .unwrap();
        assert_eq!(out.row_count, 1);
        assert_eq!(out.columns, vec!["id", "name"]);
        assert_eq!(out.rows, vec![json!({"id": 7, "name": "alice"})]);
    }

    #[tokio::test]
    async fn execute_unknown_outcome_is_permanent() {
        let client = FakeClient {
            row_set: None,
            exec_result: None,
            batch_result: None,
            error: Some(DatabaseError {
                code: "DATABASE_TIMEOUT".into(),
                message: "deadline exceeded".into(),
                outcome: Outcome::Unknown,
                retryable: true,
                sqlstate: None,
                statement_index: None,
            }),
        };
        let err = run_execute(
            &client,
            ExecuteInput {
                _connection: conn(),
                sql: "INSERT INTO t VALUES (1)".into(),
                params: vec![],
                returning: false,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, "POSTGRES_OUTCOME_UNKNOWN");
        assert_eq!(err.category, "permanent");
    }

    #[tokio::test]
    async fn execute_batch_maps_results() {
        let client = FakeClient {
            row_set: None,
            exec_result: None,
            batch_result: Some(BatchResult {
                mode: BatchMode::Atomic,
                results: vec![StatementResult {
                    index: 0,
                    result: Ok(ExecutionResult {
                        rows_affected: 2,
                        returned: None,
                    }),
                }],
            }),
            error: None,
        };
        let out = run_execute_batch(
            &client,
            ExecuteBatchInput {
                _connection: conn(),
                statements: vec![json!({"sql": "UPDATE t SET x = $1", "params": [1]})],
                atomic: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(out.statement_count, 1);
        assert_eq!(out.results[0]["rows_affected"], 2);
    }

    #[test]
    fn agent_info_declares_postgres_capabilities() {
        let info = agent_info();
        assert_eq!(info.id, "postgres");
        assert_eq!(info.integration_ids, vec!["postgres"]);
        let ids: Vec<&str> = info.capabilities.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["query", "execute", "execute-batch"]);
    }
}

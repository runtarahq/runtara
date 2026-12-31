// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Hand-written Workday capabilities registered via `custom_capabilities` in
//! `connector.yaml`:
//!
//! - `execute-wql-query`: executes a read-only Workday Query Language (WQL)
//!   query via `POST /wql/v1/data`. Workday's official `wql_v1` OpenAPI spec
//!   declares the request schema (`adhocQuery`) as the `201` response schema
//!   and omits pagination/effective-date query parameters on `POST /data`;
//!   this capability models both the query parameters and the real `{ total,
//!   data }` response envelope accurately.
#![allow(clippy::result_large_err)]

use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::kit::{self, AgentError, RawConnection};

const PREFIX: &str = "WORKDAY";

/// Input for executing a read-only Workday Query Language (WQL) query.
#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Execute WQL Query")]
pub struct ExecuteWqlQueryInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Query",
        description = "Workday Query Language (WQL) SELECT statement (e.g. `SELECT worker, primaryWorkEmail FROM allActiveEmployees`).",
        example = "SELECT worker FROM allActiveEmployees"
    )]
    pub query: String,

    #[field(
        display_name = "Limit",
        description = "Maximum number of rows to return (default 20, Workday allows up to 10,000 per page).",
        example = "100"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,

    #[field(
        display_name = "Offset",
        description = "Zero-based index of the first row to return for pagination.",
        example = "0"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<i64>,

    #[field(
        display_name = "Effective As Of Day",
        description = "Optional effective date in `YYYY-MM-DD` format for effective-dated WQL data sources."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_as_of_day: Option<String>,

    #[field(
        display_name = "Effective As Of Moment",
        description = "Optional effective timestamp in ISO-8601 format (e.g. `2026-01-15T10:30:00Z`)."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_as_of_moment: Option<String>,
}

/// Paginated response returned by Workday `POST /wql/v1/data`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "WqlQueryResult")]
pub struct WqlQueryResult {
    #[field(
        display_name = "Total",
        description = "Total number of matching rows reported by Workday."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<i64>,

    #[field(
        display_name = "Data",
        description = "Result rows returned by the WQL query."
    )]
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub data: Vec<Value>,
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

impl ExecuteWqlQueryInput {
    /// Builds the `POST /wql/v1/data` request without sending it.
    pub fn request(&self) -> Result<kit::Request, AgentError> {
        let query = self.query.trim();
        if query.is_empty() {
            return Err(AgentError::permanent(
                format!("{PREFIX}_INVALID_INPUT"),
                "WQL `query` must not be empty",
            ));
        }
        if let Some(limit) = self.limit
            && limit <= 0
        {
            return Err(AgentError::permanent(
                format!("{PREFIX}_INVALID_INPUT"),
                "`limit` must be a positive integer",
            ));
        }
        if let Some(offset) = self.offset
            && offset < 0
        {
            return Err(AgentError::permanent(
                format!("{PREFIX}_INVALID_INPUT"),
                "`offset` must be zero or greater",
            ));
        }

        let effective_day = self
            .effective_as_of_day
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let effective_moment = self
            .effective_as_of_moment
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        kit::Request::new("POST", "/wql/v1/data".to_string())
            .query_opt("limit", &self.limit)
            .query_opt("offset", &self.offset)
            .query_opt("effectiveAsOfDay", &effective_day)
            .query_opt("effectiveAsOfMoment", &effective_moment)
            .json(&json!({ "query": query }), PREFIX)
    }
}

#[capability(
    module = "workday",
    id = "execute-wql-query",
    summary = "Look up rows in Workday without changing anything.",
    display_name = "Execute WQL Query",
    description = "Executes a read-only Workday Query Language (WQL) query via POST /wql/v1/data and returns matching rows.",
    side_effects = false,
    idempotent = true,
    rate_limited = true
)]
pub async fn execute_wql_query(input: ExecuteWqlQueryInput) -> Result<WqlQueryResult, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    input.request()?.send(connection, PREFIX).await
}

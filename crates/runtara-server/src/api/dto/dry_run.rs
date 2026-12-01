// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Request/response DTOs for dry runs (`POST /api/runtime/workflows/dry-run`
//! and MCP `dry_run`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use utoipa::ToSchema;

/// What a dry run does with an effect no mock answers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Unmocked {
    /// Fail the run at that effect.
    #[default]
    Error,
    /// Answer with the capability's example output, and warn.
    Synthesize,
    /// Run it for real (only capabilities without side effects).
    Real,
}

/// A dry run of a workflow.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DryRunRequest {
    /// A stored workflow (or give `source`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    /// Its version (default: the latest).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<i32>,
    /// Workflow source given inline. The API fills it from the stored
    /// version when `workflowId` is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The run's `data`.
    #[serde(default)]
    pub data: Value,
    /// Effect key → mock: a JSON value, `{"fn": "(fn [input] ...)"}`, or
    /// `{"error": {"code", "message", "retryable"?}}`.
    #[serde(default)]
    #[schema(value_type = Object)]
    pub mocks: Map<String, Value>,
    /// What `wf/now` returns (epoch ms; default: now).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock: Option<u64>,
    /// The seed of `wf/rand` and friends (default 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    /// Effects no mock answers.
    #[serde(default)]
    pub unmocked: Unmocked,
    /// The run's `:variables`.
    #[serde(default)]
    pub variables: BTreeMap<String, Value>,
    /// The run's initial `:state`.
    #[serde(default)]
    pub state: BTreeMap<String, Value>,
    /// Timeout in seconds (clamped as the REPL's is).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

/// One effect as the dry run answered it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DryRunTraceEntry {
    pub key: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    pub input: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input_check: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_check: Vec<String>,
    /// `value`, `fn`, `error`, `synthesized` or `real`.
    pub mocked: String,
}

/// How a dry run ended.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DryRunResponse {
    /// `completed` or `failed`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
    pub trace: Vec<DryRunTraceEntry>,
    #[serde(default)]
    pub warnings: Vec<String>,
    /// The clock the run used (what `wf/now` returned).
    pub clock: u64,
    /// The seed it used.
    pub seed: u64,
    pub compile_ms: f64,
    pub exec_ms: f64,
}

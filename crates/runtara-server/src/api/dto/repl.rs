// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Request/response DTOs for ephemeral Linked-WASM Lisp REPL evaluation
//! (`POST /api/runtime/repl/eval` and MCP `eval_repl`).

use std::collections::BTreeMap;

use runtara_dsl::lisp_steps::repl_wrap::ReplRequire;
use runtara_lisp::Diagnostic;
use runtara_lisp::ast::DataType;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

/// Request payload for `POST /api/runtime/repl/eval`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReplEvalRequest {
    /// Runtara Lisp expression, `(def name expr)`, `(defn- helper [...] ...)`,
    /// or full `(ns ...)` workflow source to evaluate inside the WASM sandbox.
    pub source: String,
    /// Active session `:require` specs (`runtara.core :as wf` and `runtara.string :as str`
    /// are pre-bound automatically).
    #[serde(default)]
    #[schema(value_type = Vec<Object>)]
    pub requires: Vec<ReplRequire>,
    /// File-local pure `(defn- ...)` helpers accumulated in the session.
    #[serde(default)]
    pub helpers: Vec<String>,
    /// Current `data` input payload (JSON value).
    #[serde(default)]
    pub data: Value,
    /// Current `:variables` map (JSON values).
    #[serde(default)]
    pub variables: BTreeMap<String, Value>,
    /// Bound session locals from prior `(def name expr)` statements.
    #[serde(default)]
    pub locals: BTreeMap<String, Value>,
    /// Current persistent session `:state` map (`wf/get-state` / `wf/set-state`).
    #[serde(default)]
    pub state: BTreeMap<String, Value>,
    /// Optional explicit `:state` schema types; omitted keys are inferred.
    #[serde(default)]
    #[schema(value_type = BTreeMap<String, String>)]
    pub state_schema: BTreeMap<String, DataType>,
    /// When true, captures `debug_start` / `debug_end` step events from compiled WASM.
    #[serde(default)]
    pub trace: bool,
    /// Optional timeout override in seconds (clamped to server REPL ceiling).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

/// A local binding produced by `(def name expr)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReplBindingUpdate {
    pub name: String,
    pub value: Value,
}

/// A captured step-level trace event emitted by the compiled WASM guest (`track_events: true`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReplTraceEvent {
    pub kind: String,
    pub payload: Value,
}

/// Response payload for `POST /api/runtime/repl/eval`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReplEvalResponse {
    pub success: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<ReplBindingUpdate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helper_added: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<BTreeMap<String, Value>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trace: Vec<ReplTraceEvent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schema(value_type = Vec<Object>)]
    pub diagnostics: Vec<Diagnostic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub compile_ms: f64,
    pub exec_ms: f64,
}

/// Structured error returned by `Engine::eval_lisp_repl`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ReplEvalError {
    RateLimitExceeded(u64),
    InvalidInput(String),
    EntitlementDenied(String),
    NotApproved(String),
    ExecutionFailed(String),
    ServiceUnavailable(String),
}

impl std::fmt::Display for ReplEvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RateLimitExceeded(secs) => {
                write!(f, "REPL rate limit exceeded; retry after {secs}s")
            }
            Self::InvalidInput(msg) => write!(f, "{msg}"),
            Self::EntitlementDenied(msg) => write!(f, "{msg}"),
            Self::NotApproved(msg) => write!(f, "{msg}"),
            Self::ExecutionFailed(msg) => write!(f, "{msg}"),
            Self::ServiceUnavailable(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for ReplEvalError {}

/// Request payload for `POST /api/runtime/expressions/evaluate`: one pure
/// expression, compiled and run on the engine with no effects.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct EvaluateExpressionRequest {
    /// A pure Runtara Lisp expression.
    pub source: String,
    /// What `data` reads.
    #[serde(default)]
    pub data: Value,
    /// What `variables` reads.
    #[serde(default)]
    pub variables: Value,
    /// What `run` reads.
    #[serde(default)]
    pub run: Value,
    /// Names bound from outside, which the expression reads as locals.
    #[serde(default, alias = "locals")]
    pub bindings: BTreeMap<String, Value>,
    /// A form's values: the expression is a schema field's `:visible-when`
    /// or `:required-when`, and a free name is one of the form's fields
    /// (`form` is the whole form). `data`, `variables`, `run` and
    /// `bindings` are not read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<Value>,
}

/// Response payload for `POST /api/runtime/expressions/evaluate`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct EvaluateExpressionResponse {
    pub success: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    /// Why there is no value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The parser's diagnostic, when the source is not an expression.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<Object>)]
    pub diagnostic: Option<Diagnostic>,
    /// `limit` when the expression ran past what it may use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub eval_ms: f64,
}

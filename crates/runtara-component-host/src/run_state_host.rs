// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Host side of a run's queryable state (`/v1/state`).
//!
//! The embedding implements [`RunStateHost`] and installs it once
//! ([`crate::WorkflowExecutor::set_run_state_host`]). Compiled workflow code
//! reaches it through the workflow API, never through agent bytes, so the run always
//! comes from the calling store ([`RunStateAuthority`]), and a write's
//! identity is derived by the host from the SetState step's checkpoint key
//! the way an operation's `op_hash` is
//! ([`crate::operation_scope_host::operation_hash`]).
//!
//! Errors reach the workflow API as JSON `{code, message}`.

use serde::Serialize;
use serde_json::{Map, Value};

/// Whose state. Only the host fills it in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunStateAuthority {
    /// The tenant the run belongs to.
    pub tenant: String,
    /// The run.
    pub instance: String,
}

/// Why a state call failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunStateErrorCode {
    /// A malformed key or patch.
    Invalid,
    /// The merged state would exceed the size cap.
    TooLarge,
    /// The run is not running (or not found).
    NotRunning,
    /// The state service is unavailable; retryable.
    Unavailable,
}

/// A state call's error, as the guest receives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunStateError {
    pub code: RunStateErrorCode,
    pub message: String,
}

impl RunStateError {
    pub fn new(code: RunStateErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for RunStateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for RunStateError {}

/// The run state service.
#[async_trait::async_trait]
pub trait RunStateHost: Send + Sync {
    /// Merge `patch` into the run's state once per `operation_id`; a repeat
    /// changes nothing and succeeds.
    async fn set(
        &self,
        authority: &RunStateAuthority,
        operation_id: &str,
        patch: Map<String, Value>,
    ) -> Result<(), RunStateError>;

    /// The run's current state, empty before any write.
    async fn get(&self, authority: &RunStateAuthority)
    -> Result<Map<String, Value>, RunStateError>;
}

/// In-memory [`RunStateHost`] for ephemeral calls with no durable run behind
/// them (e.g. WASM REPL evals). Starts with an optional initial snapshot and
/// enforces per-`operation_id` idempotency without touching any database.
#[derive(Default)]
pub struct EphemeralRunStateHost {
    state: std::sync::Mutex<Map<String, Value>>,
    seen_ops: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl EphemeralRunStateHost {
    pub fn new(initial: Map<String, Value>) -> Self {
        Self {
            state: std::sync::Mutex::new(initial),
            seen_ops: std::sync::Mutex::default(),
        }
    }

    pub fn snapshot(&self) -> Map<String, Value> {
        self.state
            .lock()
            .expect("ephemeral run state poisoned")
            .clone()
    }
}

#[async_trait::async_trait]
impl RunStateHost for EphemeralRunStateHost {
    async fn set(
        &self,
        _authority: &RunStateAuthority,
        operation_id: &str,
        patch: Map<String, Value>,
    ) -> Result<(), RunStateError> {
        {
            let mut seen = self
                .seen_ops
                .lock()
                .expect("ephemeral run state ops poisoned");
            if !seen.insert(operation_id.to_owned()) {
                return Ok(());
            }
        }
        let mut state = self.state.lock().expect("ephemeral run state poisoned");
        for (k, v) in patch {
            if v.is_null() {
                state.remove(&k);
            } else {
                state.insert(k, v);
            }
        }
        Ok(())
    }

    async fn get(
        &self,
        _authority: &RunStateAuthority,
    ) -> Result<Map<String, Value>, RunStateError> {
        Ok(self.snapshot())
    }
}

/// Prefix of a canonical v2 durable key.
pub(crate) const DURABLE_KEY_V2_PREFIX: &str = "runtara:v2:";

/// Key kind of a SetState step.
pub const STATE_KEY_KIND: &str = "state";
/// Key kind of a GetState step.
pub const STATE_READ_KEY_KIND: &str = "state-read";

/// The write identity of a SetState step: the operation hash of its canonical
/// v2 `state` key (`runtara:v2:["state", workflow, namespace, loop-path,
/// [scope, step]]`), so it differs per loop iteration and is the same on every
/// replay. Fails closed on any other key.
pub fn state_operation_id(key: &str) -> Result<String, String> {
    check_state_key(key, STATE_KEY_KIND)?;
    Ok(crate::operation_scope_host::operation_hash(key))
}

/// Check that `key` is a GetState step's canonical v2 `state-read` key of the
/// outer run.
pub fn check_state_read_key(key: &str) -> Result<(), String> {
    check_state_key(key, STATE_READ_KEY_KIND)
}

/// Check a canonical v2 state key of `kind`. Only the outer run has state
/// here: a key with namespace frames comes from a workflow running inside the
/// run (an embedded child or a published workflow-agent), which keeps its
/// state local in the guest and never reaches the host, so it is refused.
fn check_state_key(key: &str, kind: &str) -> Result<(), String> {
    let malformed = || "a state key must be a canonical v2 state key".to_string();
    if key.is_empty() || key.len() > crate::operation_scope_host::MAX_OPERATION_KEY_BYTES {
        return Err(malformed());
    }
    let encoded = key
        .strip_prefix(DURABLE_KEY_V2_PREFIX)
        .ok_or_else(malformed)?;
    let tuple: Value = serde_json::from_str(encoded).map_err(|_| malformed())?;
    // Canonical means the compiler's exact serialization: a key that parses
    // but re-serializes differently would hash to a different write.
    if serde_json::to_string(&tuple).ok().as_deref() != Some(encoded) {
        return Err(malformed());
    }
    let parts = tuple
        .as_array()
        .filter(|parts| parts.len() == 5)
        .ok_or_else(malformed)?;
    let step = parts[4].as_array().and_then(|site| match site.as_slice() {
        [Value::Array(_), Value::String(step)] if !step.is_empty() => Some(step),
        _ => None,
    });
    if parts[0].as_str() != Some(kind) || step.is_none() {
        return Err(malformed());
    }
    if parts[2]
        .as_array()
        .is_none_or(|namespace| !namespace.is_empty())
    {
        return Err(
            "only the outer run publishes state; a workflow running inside it keeps local state"
                .to_string(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(parts: Value) -> String {
        format!("runtara:v2:{}", serde_json::to_string(&parts).unwrap())
    }

    #[test]
    fn state_keys_hash_to_operation_ids() {
        let a = key(serde_json::json!(["state", "root", [], [], [[], "set"]]));
        let b = key(serde_json::json!([
            "state",
            "root",
            [],
            [["while", "loop", 1]],
            [[], "set"]
        ]));
        let id = state_operation_id(&a).unwrap();
        assert_eq!(id.len(), 64);
        assert_eq!(id, crate::operation_scope_host::operation_hash(&a));
        assert_ne!(id, state_operation_id(&b).unwrap());
    }

    #[test]
    fn other_keys_are_refused() {
        for bad in [
            String::new(),
            "state".to_string(),
            key(serde_json::json!([
                "wait-instances",
                "root",
                [],
                [],
                [[], "set"]
            ])),
            key(serde_json::json!(["state", "root", [], [], []])),
            key(serde_json::json!(["state", "root", [], [], ["set"]])),
            key(serde_json::json!(["state", "root", [], [], [[], "a", "b"]])),
            key(serde_json::json!(["state", "root", [], []])),
            key(serde_json::json!(["state-read", "root", [], [], ["get"]])),
            key(serde_json::json!([
                "state",
                "child",
                [["child", "root", [], ["embed"]]],
                [],
                [[], "set"]
            ])),
            "runtara:v2:[\"state\", \"root\", [], [], [[], \"set\"]]".to_string(),
        ] {
            assert!(state_operation_id(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn reads_take_a_get_state_key_of_the_outer_run() {
        let read = key(serde_json::json!([
            "state-read",
            "root",
            [],
            [],
            [[], "get"]
        ]));
        assert!(check_state_key(&read, STATE_READ_KEY_KIND).is_ok());
        let write = key(serde_json::json!(["state", "root", [], [], [[], "set"]]));
        assert!(check_state_key(&write, STATE_READ_KEY_KIND).is_err());
        let nested = key(serde_json::json!([
            "state-read",
            "child",
            [["child", "root", [], ["embed"]]],
            [],
            [[], "get"]
        ]));
        assert!(
            check_state_key(&nested, STATE_READ_KEY_KIND)
                .unwrap_err()
                .contains("outer run")
        );
    }

    #[test]
    fn errors_serialize_as_code_and_message() {
        let error = RunStateError::new(RunStateErrorCode::TooLarge, "too big");
        assert_eq!(
            serde_json::to_string(&error).unwrap(),
            r#"{"code":"too-large","message":"too big"}"#
        );
    }
}

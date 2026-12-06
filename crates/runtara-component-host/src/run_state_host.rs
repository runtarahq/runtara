// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Host side of a run's queryable state (`/v1/state`).
//!
//! The embedding implements [`RunStateHost`] and installs it once
//! ([`crate::WorkflowExecutor::set_run_state_host`]). Compiled workflow code
//! reaches it through the workflow API, never through agent bytes, so the run always
//! comes from the calling store ([`RunStateAuthority`]), and a write's
//! identity is derived by the host from the SetState step's state key
//! (`<frames>_s`) the way an operation's `op_hash` is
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

/// The write identity of a SetState step: the operation hash of its state
/// key, `<frames>_s` (`each-order~3.save_s`), so it differs per pass of each
/// loop around the step and is the same on every replay. Fails closed on any
/// other key.
pub fn state_operation_id(key: &str) -> Result<String, String> {
    check_state_key(key)?;
    Ok(crate::operation_scope_host::operation_hash(key))
}

/// Check that `key` is a GetState step's state key, `<frames>_s`.
pub fn check_state_read_key(key: &str) -> Result<(), String> {
    check_state_key(key)
}

/// Check a state key: a durability key whose record is a state write (`s`),
/// inside at least one step. A child workflow run in place keeps its state
/// local in the guest and never reaches the host.
fn check_state_key(key: &str) -> Result<(), String> {
    let malformed =
        |why: String| format!("a state key is a step's state record, `<frames>_s`: {why}");
    let parsed = runtara_durable_keys::parse(key).map_err(|e| malformed(e.to_string()))?;
    match parsed.record() {
        Some(record) if record.kind() == runtara_durable_keys::Kind::State => {}
        _ => return Err(malformed(format!("`{key}` is another record"))),
    }
    if parsed.frames().is_empty() {
        return Err(malformed(format!("`{key}` is inside no step")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_keys_hash_to_operation_ids() {
        let a = "set_s";
        let b = "loop~1.set_s";
        let id = state_operation_id(a).unwrap();
        assert_eq!(id.len(), 64);
        assert_eq!(id, crate::operation_scope_host::operation_hash(a));
        assert_ne!(id, state_operation_id(b).unwrap());
    }

    #[test]
    fn other_keys_are_refused() {
        for bad in [
            "",
            "state",
            "set",
            "set_w",
            "set_e1",
            "_s",
            "Set_s",
            "set_s1",
            "[\"state\",\"root\",[],[],[[],\"set\"]]",
        ] {
            assert!(state_operation_id(bad).is_err(), "{bad}");
            assert!(check_state_read_key(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn reads_take_a_state_key() {
        assert!(check_state_read_key("get_s").is_ok());
        assert!(check_state_read_key("rows~2.get_s").is_ok());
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

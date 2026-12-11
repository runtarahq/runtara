// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Operation identities of typed agent suspension.
//!
//! An operation-scoped call site (a suspending capability or a control call,
//! durable or not) enters its operation over the workflow API
//! (`POST /v1/operations`). The host parses the call's key (the frames of
//! the call's step on its pass, with no record) into an
//! [`OperationIdentity`] and keys everything by `op_hash = sha256(key)`
//! inside the run's own instance; nothing about the identity comes from
//! agent input.
//!
//! An agent suspension may wake only at a time (`at`). Nothing lets an agent
//! register an instance wait; a run waits on other runs with the
//! `WaitForInstances` step (`instance_wait_host`).
//!
//! Persistence goes through [`crate::runtime_host::RuntimeHost`]; hosts
//! without typed suspension refuse, which fails the step instead of losing
//! state.

use sha2::{Digest, Sha256};

/// The suspension types are the shared `runtara:agent/types` mirrors.
pub use crate::lifecycle::{
    WorkflowOutcome as SuspendableOutcome, WorkflowSuspension as Suspension,
    WorkflowWake as SuspensionWake,
};

/// Largest checkpoint key `enter` accepts.
pub const MAX_OPERATION_KEY_BYTES: usize = 16 * 1024;

/// The identity of an operation-scoped call site, parsed from the key the
/// call's runtime hands `scope.enter`: the frames of the call's step on its
/// pass, with no record (`each-order~3.charge`, `fetch~1` for attempt 1 of a
/// retried call). It differs per pass of each loop around the call, per
/// attempt and per child run in place, is the same on every replay and retry
/// of the same call, and in a new version with the same step at the same
/// place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationIdentity {
    /// The key as entered.
    pub key: String,
    /// Hex sha256 of `key`; the host keys everything about the operation by it.
    pub op_hash: String,
    /// One-based attempt of the entering site.
    pub attempt: u32,
    /// Step id of the call site: the key's innermost frame's.
    pub step_id: String,
}

/// Parse the key of an operation-scoped call site. Fails closed on anything
/// but a durability key with frames and no record (a record of a step, such
/// as an attempt, a retry record or a deadline row, names no operation), a
/// key over [`MAX_OPERATION_KEY_BYTES`], or attempt 0.
pub fn parse_agent_operation_key(key: &str, attempt: u32) -> Result<OperationIdentity, String> {
    if key.is_empty() || key.len() > MAX_OPERATION_KEY_BYTES {
        return Err(format!(
            "an operation key must be 1-{MAX_OPERATION_KEY_BYTES} bytes"
        ));
    }
    if attempt == 0 {
        return Err("an operation attempt is one-based".into());
    }
    let parsed = runtara_durable_keys::parse(key)
        .map_err(|e| format!("an operation key must be a durability key: {e}"))?;
    if let Some(record) = parsed.record() {
        return Err(format!(
            "`{record}` records are a step's and name no operation"
        ));
    }
    let step_id = parsed
        .frames()
        .last()
        .map(|frame| frame.step_id().to_owned())
        .ok_or("an operation key names its call's step")?;
    Ok(OperationIdentity {
        key: key.to_owned(),
        op_hash: operation_hash(key),
        attempt,
        step_id,
    })
}

/// `op_hash` of a call site: hex sha256 of its key.
pub fn operation_hash(checkpoint_key: &str) -> String {
    format!("{:x}", Sha256::digest(checkpoint_key.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_keys_parse_into_their_position() {
        let root = "stop-child";
        let identity = parse_agent_operation_key(root, 2).unwrap();
        assert_eq!(identity.key, root);
        assert_eq!(identity.op_hash, operation_hash(root));
        assert_eq!(identity.attempt, 2);
        assert_eq!(identity.step_id, "stop-child");
        // Each pass is its own operation.
        let pass = parse_agent_operation_key("each~3.stop-child", 1).unwrap();
        assert_eq!(pass.step_id, "stop-child");
        assert_ne!(pass.op_hash, identity.op_hash);
    }

    #[test]
    fn anything_but_a_call_s_key_is_refused() {
        let refused = [
            String::new(),
            "agent::control::cancel::stop-child".into(),
            "wait_l".into(),
            "stop-child_a2".into(),
            "stop-child_z1".into(),
            "stop-child_r3".into(),
            "stop-child_d".into(),
            "_e3".into(),
            "Stop-Child".into(),
            "[\"agent\",\"wf\",[],[],[[],\"x\"]]".into(),
            "x".repeat(MAX_OPERATION_KEY_BYTES + 1),
        ];
        for key in refused {
            assert!(parse_agent_operation_key(&key, 1).is_err(), "{key}");
        }
        assert!(parse_agent_operation_key("stop-child", 0).is_err());
    }

    /// The hand-written suspension mirrors have the canonical layout the
    /// emitter reads (`runtara_agent_suspension::layout`, pinned against the
    /// WIT by `runtara-agent-suspension`'s tests).
    #[test]
    fn suspension_mirrors_match_the_canonical_layout() {
        use runtara_agent_suspension::layout;
        use wasmtime::component::ComponentType;
        assert_eq!(SuspensionWake::SIZE32, layout::WAKE_SIZE as usize);
        assert_eq!(SuspensionWake::ALIGN32, layout::WAKE_ALIGN);
        assert_eq!(Suspension::SIZE32, layout::SUSPENSION_SIZE as usize);
        assert_eq!(Suspension::ALIGN32, layout::SUSPENSION_ALIGN);
        assert_eq!(SuspendableOutcome::SIZE32, layout::OUTCOME_SIZE as usize);
        assert_eq!(SuspendableOutcome::ALIGN32, layout::OUTCOME_ALIGN);
        assert_eq!(
            <Result<SuspendableOutcome, crate::lifecycle::WorkflowErrorInfo> as ComponentType>::ALIGN32,
            layout::INVOKE_RESULT_PAYLOAD_OFFSET
        );
    }

    #[test]
    fn the_operation_hash_is_the_sha256_of_the_checkpoint_key() {
        assert_eq!(
            operation_hash(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_ne!(operation_hash("a::1"), operation_hash("a::2"));
    }
}

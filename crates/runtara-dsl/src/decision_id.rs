// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Canonical deterministic decision request ID scoped to `(instance_id, signal_id)`.

use sha2::{Digest, Sha256};

/// Compute the deterministic 64-character lowercase hex decision request ID
/// for `(instance_id, signal_id)`:
/// `SHA-256(instance_id.as_bytes() || b"\0" || signal_id.as_bytes())`.
pub fn decision_request_id(instance_id: &str, signal_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(instance_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(signal_id.as_bytes());
    format!("{:x}", hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_request_id_is_64_lowercase_hex_and_instance_scoped() {
        let a = decision_request_id("inst-1", "accept_w");
        let b = decision_request_id("inst-2", "accept_w");
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
        assert_eq!(b.len(), 64);
        assert_ne!(a, b);
        assert_eq!(a, decision_request_id("inst-1", "accept_w"));
        // NUL separator prevents boundary collisions like ("ab", "c") vs ("a", "bc").
        assert_ne!(
            decision_request_id("ab", "c"),
            decision_request_id("a", "bc")
        );
    }
}

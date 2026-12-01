// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The mock agent of a dry run.
//!
//! A dry-run build composes this component in place of every agent it does
//! not keep real. It exports the reference `runtara:agent/capabilities`
//! shape, which composition wires to the mocked agent's
//! `runtara:agent-<id>/capabilities` import, and answers every
//! `invoke(capability-id, input)` by asking the host
//! (`runtara:dry-run/mocks.answer`) with the id of the agent it stands for.
//!
//! One component is built (`scripts/build-agent-components.sh`, as
//! `runtara_dry_run_mock.wasm`); the dry-run compile copies it per mocked
//! agent and writes the agent's id into its placeholder
//! ([`runtara_wit::dry_run::with_agent_id`]). Only the dry-run host links
//! `runtara:dry-run/mocks`, so nothing composed with it runs as a normal run.

/// Where the dry-run compile writes the id of the agent this copy stands
/// for: [`runtara_wit::dry_run::MOCK_AGENT_ID_MAGIC`] followed by the id,
/// NUL-padded.
#[used]
static AGENT_ID: [u8; runtara_wit::dry_run::MOCK_AGENT_ID_PLACEHOLDER] =
    runtara_wit::dry_run::mock_agent_id_placeholder();

/// The agent id written into this copy, read from memory at run time (the
/// compiler must not fold the placeholder's initial value).
///
/// Only the bytes after the magic are read, by position: the magic itself
/// must occur once in the built component, in the placeholder, for the
/// compile to find it.
pub fn agent_id() -> String {
    let start = runtara_wit::dry_run::MOCK_AGENT_ID_MAGIC.len();
    let mut id = Vec::new();
    for index in start..runtara_wit::dry_run::MOCK_AGENT_ID_PLACEHOLDER {
        // SAFETY: `index` is within the static.
        let byte = unsafe { core::ptr::read_volatile(AGENT_ID.as_ptr().add(index)) };
        if byte == 0 {
            break;
        }
        id.push(byte);
    }
    String::from_utf8(id).unwrap_or_default()
}

#[cfg(target_arch = "wasm32")]
#[allow(warnings)]
mod bindings {
    wit_bindgen::generate!({
        // `mocks` uses `runtara:agent/types.error-info`, so its package
        // comes first.
        path: ["../runtara-wit/wit/agent", "../runtara-wit/wit/dry-run"],
        world: "runtara:dry-run/mock-agent",
        async: ["export:runtara:agent/capabilities@1.0.0#invoke"],
        generate_all,
    });
}

#[cfg(target_arch = "wasm32")]
mod component {
    use super::bindings::exports::runtara::agent::capabilities::{ErrorInfo, Guest, Outcome};
    use super::bindings::runtara::dry_run::mocks;

    struct Component;

    impl Guest for Component {
        async fn invoke(capability_id: String, input: Vec<u8>) -> Result<Outcome, ErrorInfo> {
            let agent_id = super::agent_id();
            if agent_id.is_empty() {
                return Err(ErrorInfo {
                    code: "DRY_RUN_MOCK_UNBOUND".into(),
                    message: "this mock agent was not bound to an agent".into(),
                    category: "permanent".into(),
                    severity: "error".into(),
                    retryable: false,
                    retry_after_ms: None,
                    attributes: None,
                    details: None,
                });
            }
            mocks::answer(&agent_id, &capability_id, &input).map(Outcome::Completed)
        }
    }

    super::bindings::export!(Component with_types_in super::bindings);
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_unbound_copy_has_no_agent_id() {
        assert_eq!(super::agent_id(), "");
    }
}

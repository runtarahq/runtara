// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runtara's runtime module for a workflow compiled by the Runtara Lisp
//! compiler.
//!
//! The compiler links a workflow's code with a runtime module: the language's
//! values and operators, and a plug that is told of every effect and every
//! step. This crate is Runtara's: the language runtime, the durable plug over
//! the run's checkpoints, and around it a plug that reports each step to the
//! host. It is built for `wasm32-unknown-unknown`:
//!
//! ```sh
//! cargo build --release -p runtara-lisp-module --target wasm32-unknown-unknown
//! ```
//!
//! What it imports is the host's to supply
//! (`runtara-component-host`'s `lisp_module`):
//!
//! | Import | What it is |
//! |---|---|
//! | `runtara_host.checkpoint_get(key, key_len, out) -> found` | A recorded outcome, written to memory from the module's `alloc`, its address and length at `out` |
//! | `runtara_host.checkpoint_put(key, key_len, value, value_len)` | Record an outcome |
//! | `runtara_host.step_event(event, event_len)` | A step started, ended, failed or was replayed: a JSON object |
//!
//! Nothing here knows an agent, a connection or a tenant: those are behind the
//! imports a workflow's effects are declared with.

/// The runtime's exports are reachable from this crate, which is what puts
/// them in the module.
pub use runtara_lisp_rt::abi;

/// The module the imports above are in.
pub const HOST_MODULE: &str = "runtara_host";

#[cfg(target_arch = "wasm32")]
mod module {
    use runtara_lisp_rt::abi::rt_free;
    use runtara_lisp_rt::hook::{After, Before, GroupEnter, GroupOutcome, Hook, Place, Settled};
    use runtara_lisp_rt::{plug, tables};
    use runtara_plug_durable::{Durable, Store};
    use serde_json::{Value, json};

    #[link(wasm_import_module = "runtara_host")]
    unsafe extern "C" {
        fn checkpoint_get(key: *const u8, key_len: u32, out: *mut u32) -> i32;
        fn checkpoint_put(key: *const u8, key_len: u32, value: *const u8, value_len: u32);
        fn step_event(event: *const u8, event_len: u32);
    }

    /// The run's checkpoints, behind two imports.
    struct Checkpoints;

    impl Store for Checkpoints {
        fn get(&mut self, key: &[u8]) -> Option<Vec<u8>> {
            let mut out = [0_u32; 2];
            // SAFETY: the key is readable for its length, and `out` holds two integers.
            if unsafe { checkpoint_get(key.as_ptr(), key.len() as u32, out.as_mut_ptr()) } == 0 {
                return None;
            }
            let (ptr, len) = (out[0] as *mut u8, out[1]);
            if len == 0 {
                return Some(Vec::new());
            }
            // SAFETY: the host wrote `len` bytes at `ptr`, which it took from `alloc`.
            unsafe {
                let value = std::slice::from_raw_parts(ptr, len as usize).to_vec();
                rt_free(ptr, len);
                Some(value)
            }
        }

        fn put(&mut self, key: &[u8], value: &[u8]) {
            // SAFETY: both are readable for their lengths.
            unsafe {
                checkpoint_put(
                    key.as_ptr(),
                    key.len() as u32,
                    value.as_ptr(),
                    value.len() as u32,
                )
            }
        }
    }

    /// Runtara's plug: the durable plug, and the host told of each step.
    struct Steps {
        durable: Durable<Checkpoints>,
    }

    impl Steps {
        /// Tell the host what happened to the step a group is. A group that is
        /// no step (it only carries a handler) is not reported.
        fn report(&self, group: Place<'_>, what: &str, outcome: Option<&[u8]>) {
            let Some(step) = tables::group(group.id) else {
                return;
            };
            let mut event = json!({
                "event": what,
                "group": group.id,
                "path": group.path,
                "stepId": step.step_id,
                "stepType": step.kind,
                "stepName": step.name,
            });
            if let Some(bytes) = outcome {
                event["outcome"] = serde_json::from_slice::<Value>(bytes)
                    .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(bytes).into()));
            }
            let text = event.to_string();
            // SAFETY: the text is readable for its length.
            unsafe { step_event(text.as_ptr(), text.len() as u32) }
        }
    }

    impl Hook for Steps {
        fn before_effect(&mut self, site: Place<'_>, expiry: Option<i64>, args: &[u8]) -> Before {
            self.durable.before_effect(site, expiry, args)
        }

        fn after_effect(&mut self, site: Place<'_>, settled: Settled<'_>) -> After {
            self.durable.after_effect(site, settled)
        }

        fn group_enter(&mut self, group: Place<'_>) -> GroupEnter {
            let entered = self.durable.group_enter(group);
            match &entered {
                GroupEnter::Run => self.report(group, "started", None),
                GroupEnter::Skip(_) => self.report(group, "replayed", None),
            }
            entered
        }

        fn group_exit(&mut self, group: Place<'_>, outcome: &GroupOutcome) {
            self.durable.group_exit(group, outcome);
            match outcome {
                GroupOutcome::Value(value) => self.report(group, "finished", Some(value)),
                GroupOutcome::Error(error) => self.report(group, "failed", Some(error)),
            }
        }
    }

    /// Install the plug. A compiled workflow calls this before anything else.
    #[unsafe(no_mangle)]
    pub extern "C" fn rt_plug_install() {
        plug::install(Box::new(Steps {
            durable: Durable::new(Checkpoints),
        }));
    }
}

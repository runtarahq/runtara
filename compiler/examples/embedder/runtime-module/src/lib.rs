// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! An embedder's runtime module.
//!
//! It is the runtime, the durable plug, and a plug of the embedder's own that wraps the
//! durable one and tells the host when each step starts and ends, and when a `fail` the
//! author wrote raises its error. Built for
//! `wasm32-unknown-unknown`, it is what the embedder hands the compiler as the runtime
//! module:
//!
//! ```sh
//! cd examples/embedder
//! cargo build --locked -p embedder-runtime-module --target wasm32-unknown-unknown --profile wasm-release
//! ```
//!
//! Three things make a crate a runtime module:
//!
//! - it depends on `runtara-lisp-rt`, whose exports are then the module's;
//! - it exports `rt_plug_install`, which installs its plug;
//! - what its plug needs of the host, it imports. Here: a store (`store.get`, `store.put`)
//!   and an event sink (`events.emit`).
//!
//! Three more things are this embedder's choice, and none is needed:
//!
//! - it answers one effect itself. A workflow's call of `ids/next` is declared with the
//!   import `ids.next`, and this module exports a function under that name: the compiler has
//!   the workflow call it, and the compiled module imports nothing for the effect;
//! - it has an entry of its own, `start`, which the host calls in place of `run`. It imports
//!   `run` from the module `runtara`, which the compiler links to the workflow's own `run`,
//!   and the host asks the compiler to keep `start` among the compiled module's exports;
//! - it answers two effects, `freight/road` and `freight/air`, with one function,
//!   `freight.quote`, that calls a function of the host's it was not built with. Each effect
//!   is declared with the import its call is handed (`carrier.road`, `carrier.air`): the
//!   compiled module imports it, and gives `freight.quote` its place in the function table.

/// The runtime's exports are reachable from this crate, which is what puts them in the
/// module.
pub use runtara_lisp_rt::abi;

#[cfg(target_arch = "wasm32")]
mod module {
    use std::cell::Cell;

    use runtara_lisp_rt::abi::{rt_alloc, rt_free};
    use runtara_lisp_rt::hook::{After, Before, GroupEnter, GroupOutcome, Hook, Place, Settled};
    use runtara_lisp_rt::{plug, tables};
    use runtara_plug_durable::{Durable, Store};
    use serde_json::json;

    #[link(wasm_import_module = "store")]
    unsafe extern "C" {
        fn get(key: *const u8, key_len: u32, out: *mut u32) -> i32;
        fn put(key: *const u8, key_len: u32, value: *const u8, value_len: u32);
    }

    #[link(wasm_import_module = "events")]
    unsafe extern "C" {
        fn emit(event: *const u8, event_len: u32);
    }

    /// The host's store, behind two imports. The host writes a value it found into memory
    /// from the program's `alloc`, and its address and length at `out`.
    struct HostStore;

    impl Store for HostStore {
        fn get(&mut self, key: &[u8]) -> Option<Vec<u8>> {
            let mut out = [0_u32; 2];
            // SAFETY: the key is readable for its length, and `out` holds two integers.
            if unsafe { get(key.as_ptr(), key.len() as u32, out.as_mut_ptr()) } == 0 {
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
                put(
                    key.as_ptr(),
                    key.len() as u32,
                    value.as_ptr(),
                    value.len() as u32,
                )
            }
        }
    }

    /// The embedder's plug: the durable plug, with an event for each step.
    struct StepEvents {
        durable: Durable<HostStore>,
    }

    impl StepEvents {
        /// Tell the host what happened to the step a group is. The step's id comes from the
        /// program's group table: the plug was built before the program existed.
        fn event(&self, group: Place<'_>, what: &str) {
            let step = tables::group(group.id);
            let event = json!({
                "step": step.as_ref().map(|s| s.step_id.as_str()),
                "kind": step.as_ref().map(|s| s.kind.as_str()),
                "event": what,
            })
            .to_string();
            // SAFETY: the text is readable for its length.
            unsafe { emit(event.as_ptr(), event.len() as u32) }
        }
    }

    impl Hook for StepEvents {
        fn before_effect(&mut self, site: Place<'_>, expiry: Option<i64>, args: &[u8]) -> Before {
            self.durable.before_effect(site, expiry, args)
        }

        fn after_effect(&mut self, site: Place<'_>, settled: Settled<'_>) -> After {
            self.durable.after_effect(site, settled)
        }

        fn group_enter(&mut self, group: Place<'_>) -> GroupEnter {
            let entered = self.durable.group_enter(group);
            self.event(
                group,
                match entered {
                    GroupEnter::Run => "started",
                    GroupEnter::Skip(_) => "replayed",
                    GroupEnter::Skipped => "skipped",
                    GroupEnter::Abort(_) => "aborted",
                },
            );
            entered
        }

        fn group_exit(&mut self, group: Place<'_>, outcome: &GroupOutcome) {
            self.durable.group_exit(group, outcome);
            self.event(
                group,
                match outcome {
                    GroupOutcome::Value(_) => "finished",
                    GroupOutcome::Error(_) => "failed",
                },
            );
        }

        /// A `fail` is no step, and the durable plug records nothing of it: the host is only
        /// told, under the id a canvas gives it. One no `try` catches ends the run.
        fn fail(&mut self, fail: Place<'_>, error: &[u8]) {
            let fail = tables::fail(fail.id);
            let event = json!({
                "step": fail.as_ref().map(|f| f.id.as_str()),
                "kind": "Fail",
                "event": if fail.as_ref().is_some_and(|f| f.caught) { "raised" } else { "stopped" },
                "error": serde_json::from_slice::<serde_json::Value>(error).ok(),
            })
            .to_string();
            // SAFETY: the text is readable for its length.
            unsafe { emit(event.as_ptr(), event.len() as u32) }
        }

        fn checkpoint(&mut self) -> bool {
            self.durable.checkpoint()
        }

        fn put_pair(&mut self, key: &[u8], pair: &[u8]) {
            self.durable.put_pair(key, pair);
        }

        fn get_pair(&mut self, key: &[u8], branch_path: &[u32]) -> Option<Vec<u8>> {
            self.durable.get_pair(key, branch_path)
        }
    }

    // The workflow's own `run`: the compiler links this import to it.
    #[link(wasm_import_module = "runtara")]
    unsafe extern "C" {
        fn run(input: *const u8, len: u32) -> u32;
    }

    /// The embedder's own entry: it tells the host the workflow was entered, and runs it.
    /// The host asks the compiler to keep it (`compile_keeping`).
    ///
    /// # Safety
    ///
    /// `input` is readable for `len` bytes.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn start(input: *const u8, len: u32) -> u32 {
        let event = json!({"step": null, "kind": null, "event": "entered"}).to_string();
        // SAFETY: the text is readable for its length, and the input is the caller's.
        unsafe {
            emit(event.as_ptr(), event.len() as u32);
            run(input, len)
        }
    }

    thread_local! {
        /// The last number `ids/next` gave in this instance.
        static LAST_ID: Cell<u32> = const { Cell::new(0) };
    }

    /// The effect `ids/next`, answered here: the next number, from 1. It has the shape of an
    /// effect's import, and the name the effect is declared to be imported under, so the
    /// compiled workflow calls it and imports nothing. The plug still records what it gave:
    /// a replay gives the recorded number and does not call this.
    ///
    /// # Safety
    ///
    /// `out` holds two 32-bit integers.
    #[unsafe(export_name = "ids.next")]
    pub unsafe extern "C" fn ids_next(
        _site: u32,
        _path: *const u32,
        _path_len: u32,
        _args: *const u8,
        _args_len: u32,
        _expiry: i64,
        out: *mut u32,
    ) -> i32 {
        let next = LAST_ID.get() + 1;
        LAST_ID.set(next);
        let answer = next.to_string();
        // SAFETY: the memory is the runtime's own, as long as the answer, and `out` holds
        // the two integers an import writes.
        unsafe {
            let at = rt_alloc(answer.len() as u32);
            std::ptr::copy_nonoverlapping(answer.as_ptr(), at, answer.len());
            *out = at as u32;
            *out.add(1) = answer.len() as u32;
        }
        // 0: the bytes are the effect's value.
        0
    }

    /// The effects `freight/road` and `freight/air`, both answered here: what the carrier
    /// charges for the weight the call gives. Which carrier is the call's last argument, the
    /// place in the function table of a function the compiled module imports from the host:
    /// on this target that is what a function pointer is. This module names no carrier.
    ///
    /// # Safety
    ///
    /// `args` is readable for `args_len` bytes, `out` holds two 32-bit integers, and
    /// `carrier` is the place of a function that takes and gives one 32-bit integer.
    #[allow(clippy::too_many_arguments)]
    #[unsafe(export_name = "freight.quote")]
    pub unsafe extern "C" fn freight_quote(
        _site: u32,
        _path: *const u32,
        _path_len: u32,
        args: *const u8,
        args_len: u32,
        _expiry: i64,
        out: *mut u32,
        carrier: usize,
    ) -> i32 {
        // SAFETY: the caller's promise.
        let arguments = unsafe { std::slice::from_raw_parts(args, args_len as usize) };
        let arguments: serde_json::Value = serde_json::from_slice(arguments).unwrap_or_default();
        let grams = arguments["input"]["grams"].as_i64().unwrap_or(0) as i32;
        // SAFETY: the compiler hands this function the place of the import the effect was
        // declared with, which has this shape.
        let answer = unsafe {
            let carrier = std::mem::transmute::<usize, unsafe extern "C" fn(i32) -> i32>(carrier);
            carrier(grams).to_string()
        };
        // SAFETY: the memory is the runtime's own, as long as the answer, and `out` holds
        // the two integers an import writes.
        unsafe {
            let at = rt_alloc(answer.len() as u32);
            std::ptr::copy_nonoverlapping(answer.as_ptr(), at, answer.len());
            *out = at as u32;
            *out.add(1) = answer.len() as u32;
        }
        0
    }

    /// Install the plug. A program calls this before anything else.
    #[unsafe(no_mangle)]
    pub extern "C" fn rt_plug_install() {
        plug::install(Box::new(StepEvents {
            durable: Durable::new(HostStore),
        }));
    }
}

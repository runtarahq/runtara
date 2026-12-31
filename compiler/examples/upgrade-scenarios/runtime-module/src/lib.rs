// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runtime module for the upgrade-scenarios demo.
//!
//! Wraps `runtara_plug_durable::Durable` in a host-signaled shadow-replay plug:
//!
//! - In **live** mode (`host.shadow() == 0`), it delegates to `Durable` and emits step
//!   lifecycle events (`started`, `replayed`, `skipped`, `aborted`, `finished`, `failed`).
//! - In **shadow** mode (`host.shadow() != 0`), it replays every recorded group and effect
//!   from the host's read-only store snapshot, propagates `Skipped` and fail-closed `Abort`
//!   outcomes untouched, lets parkable wait effects (`runtara.core/delay`,
//!   `runtara.core/wait-for-signal`) report their wake spec, and immediately aborts with
//!   `SHADOW_UNRECORDED_EFFECT` (uncatchable by `try`, status `3`) on any unrecorded side
//!   effect.

/// Re-export the runtime's ABI so the compiled wasm module exports it.
pub use runtara_lisp_rt::abi;

#[cfg(target_arch = "wasm32")]
mod module {
    use runtara_lisp_rt::abi::rt_free;
    use runtara_lisp_rt::hook::{After, Before, GroupEnter, GroupOutcome, Hook, Place, Settled};
    use runtara_lisp_rt::{plug, tables};
    use runtara_plug_durable::{Durable, Store, group_key, site_key};
    use serde_json::json;

    #[link(wasm_import_module = "store")]
    unsafe extern "C" {
        fn get(key: *const u8, key_len: u32, out: *mut u32) -> i32;
        fn put(key: *const u8, key_len: u32, value: *const u8, value_len: u32);
    }

    #[link(wasm_import_module = "host")]
    unsafe extern "C" {
        fn shadow() -> i32;
    }

    #[link(wasm_import_module = "events")]
    unsafe extern "C" {
        fn emit(event: *const u8, event_len: u32);
    }

    struct HostStore;

    impl Store for HostStore {
        fn get(&mut self, key: &[u8]) -> Option<Vec<u8>> {
            let mut out = [0_u32; 2];
            // SAFETY: `key` is readable for its length and `out` holds two u32s.
            if unsafe { get(key.as_ptr(), key.len() as u32, out.as_mut_ptr()) } == 0 {
                return None;
            }
            let (ptr, len) = (out[0] as *mut u8, out[1]);
            if len == 0 {
                return Some(Vec::new());
            }
            // SAFETY: host allocated `len` bytes at `ptr` via `alloc`.
            unsafe {
                let value = std::slice::from_raw_parts(ptr, len as usize).to_vec();
                rt_free(ptr, len);
                Some(value)
            }
        }

        fn put(&mut self, key: &[u8], value: &[u8]) {
            // SAFETY: both slices are readable for their lengths.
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

    fn is_shadow() -> bool {
        // SAFETY: host import with no pointer arguments.
        unsafe { shadow() != 0 }
    }

    fn is_parkable_wait(effect: &str) -> bool {
        matches!(
            effect,
            "runtara.core/delay" | "runtara.core/wait-for-signal"
        )
    }

    struct ShadowableDurable {
        durable: Durable<HostStore>,
    }

    impl ShadowableDurable {
        fn emit_step(&self, group: Place<'_>, what: &str) {
            let step = tables::group(group.id);
            let key = String::from_utf8(group_key(group)).unwrap_or_default();
            let event = json!({
                "step": step.as_ref().map(|s| s.step_id.as_str()),
                "key": key,
                "kind": step.as_ref().map(|s| s.kind.as_str()),
                "effect": step.as_ref().and_then(|s| s.effect.as_deref()),
                "event": what,
            })
            .to_string();
            // SAFETY: `event` is readable for its length.
            unsafe { emit(event.as_ptr(), event.len() as u32) }
        }
    }

    impl Hook for ShadowableDurable {
        fn before_effect(&mut self, site: Place<'_>, expiry: Option<i64>, args: &[u8]) -> Before {
            let decision = self.durable.before_effect(site, expiry, args);
            if !is_shadow() || !matches!(decision, Before::Run) {
                return decision;
            }
            let site_info = tables::site(site.id);
            let effect = site_info
                .as_ref()
                .map(|s| s.effect.as_str())
                .unwrap_or_default();
            if is_parkable_wait(effect) {
                return Before::Run;
            }
            let group_info = site_info
                .as_ref()
                .and_then(|s| s.group)
                .and_then(|gid| tables::group(gid).map(|g| (gid, g)));
            let skey = String::from_utf8(site_key(site)).unwrap_or_default();
            let gkey = group_info.as_ref().map(|(gid, _)| {
                String::from_utf8(group_key(Place {
                    id: *gid,
                    path: site.path,
                }))
                .unwrap_or_default()
            });
            let payload = json!({
                "code": "SHADOW_UNRECORDED_EFFECT",
                "effect": effect,
                "siteKey": skey,
                "groupKey": gkey,
                "stepId": group_info.as_ref().map(|(_, g)| g.step_id.as_str()),
                "resultUsed": group_info.as_ref().map(|(_, g)| g.result_used).unwrap_or(true),
                "caught": group_info.as_ref().map(|(_, g)| g.caught).unwrap_or(false),
            })
            .to_string()
            .into_bytes();
            Before::Abort(payload)
        }

        fn after_effect(&mut self, site: Place<'_>, settled: Settled<'_>) -> After {
            self.durable.after_effect(site, settled)
        }

        fn group_enter(&mut self, group: Place<'_>) -> GroupEnter {
            let entered = self.durable.group_enter(group);
            self.emit_step(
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
            self.emit_step(
                group,
                match outcome {
                    GroupOutcome::Value(_) => "finished",
                    GroupOutcome::Error(_) => "failed",
                },
            );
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

    #[unsafe(no_mangle)]
    pub extern "C" fn rt_plug_install() {
        plug::install(Box::new(ShadowableDurable {
            durable: Durable::new(HostStore),
        }));
    }
}

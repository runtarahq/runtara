// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The durable runtime module: the runtime and the durable plug.
//!
//! Built for `wasm32-unknown-unknown`, this crate is the module a program is linked with
//! when its effects are to be recorded and replayed:
//!
//! ```sh
//! cargo build -p runtara-rt-durable --target wasm32-unknown-unknown --profile wasm-release
//! ```
//!
//! It exports what [`runtara_lisp_rt::abi`] defines and `rt_plug_install`, which a program
//! calls before anything else. It imports the plug's store from the embedder, as two
//! functions in the namespace `durable`:
//!
//! - `get(key: i32, key_len: i32, out: i32) -> i32`: 1 when the store has the key, having
//!   written the value's bytes into memory from the program's `alloc` and their address and
//!   length, two 32-bit integers, at `out`; 0 when it has not.
//! - `put(key: i32, key_len: i32, value: i32, value_len: i32)`.
//!
//! An embedder's own runtime module is a crate like this one: it depends on the runtime and
//! on what plugs it wants, and exports an `rt_plug_install` that installs its plug.

/// The runtime's exports are reachable from this crate, which is what puts them in the
/// module.
pub use runtara_lisp_rt::abi;

#[cfg(any(target_arch = "wasm32", test))]
fn parse_checkpoint_every(carried: Option<&str>) -> Option<u64> {
    let carried = carried?;
    for token in carried.split([',', ';', ' ', '\n', '\t']) {
        if let Some(raw) = token.trim().strip_prefix("checkpoint_every=")
            && let Ok(every) = raw.parse::<u64>()
        {
            return Some(every);
        }
    }
    None
}

#[cfg(target_arch = "wasm32")]
mod module {
    use runtara_lisp_rt::abi::rt_free;
    use runtara_lisp_rt::hook::{After, Before, GroupEnter, GroupOutcome, Hook, Place, Settled};
    use runtara_lisp_rt::{plug, tables};
    use runtara_plug_durable::{Durable, Store};

    use super::parse_checkpoint_every;

    #[link(wasm_import_module = "durable")]
    unsafe extern "C" {
        fn get(key: *const u8, key_len: u32, out: *mut u32) -> i32;
        fn put(key: *const u8, key_len: u32, value: *const u8, value_len: u32);
    }

    /// The embedder's store, behind the two imports.
    struct Imported;

    impl Store for Imported {
        fn get(&mut self, key: &[u8]) -> Option<Vec<u8>> {
            let mut out = [0_u32; 2];
            // SAFETY: the key is readable for its length, and `out` holds two integers.
            let found = unsafe { get(key.as_ptr(), key.len() as u32, out.as_mut_ptr()) };
            if found == 0 {
                return None;
            }
            let (ptr, len) = (out[0] as *mut u8, out[1]);
            if len == 0 {
                return Some(Vec::new());
            }
            // SAFETY: the embedder wrote `len` bytes at `ptr`, memory it took from `alloc`,
            // which is the runtime's allocator.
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

    /// Durable plug initialized lazily after `rt_tables` has populated `tables::carried()`.
    struct ConfiguredDurable {
        inner: Option<Durable<Imported>>,
    }

    impl ConfiguredDurable {
        fn durable(&mut self) -> &mut Durable<Imported> {
            self.inner.get_or_insert_with(|| {
                match parse_checkpoint_every(tables::carried().as_deref()) {
                    Some(every) => Durable::with_checkpoint_every(Imported, every),
                    None => Durable::new(Imported),
                }
            })
        }
    }

    impl Hook for ConfiguredDurable {
        fn before_effect(&mut self, site: Place<'_>, expiry: Option<i64>, args: &[u8]) -> Before {
            self.durable().before_effect(site, expiry, args)
        }

        fn after_effect(&mut self, site: Place<'_>, settled: Settled<'_>) -> After {
            self.durable().after_effect(site, settled)
        }

        fn group_enter(&mut self, group: Place<'_>) -> GroupEnter {
            self.durable().group_enter(group)
        }

        fn group_exit(&mut self, group: Place<'_>, outcome: &GroupOutcome) {
            self.durable().group_exit(group, outcome);
        }

        fn fail(&mut self, fail: Place<'_>, error: &[u8]) {
            self.durable().fail(fail, error);
        }

        fn checkpoint(&mut self) -> bool {
            self.durable().checkpoint()
        }

        fn put_pair(&mut self, key: &[u8], pair: &[u8]) {
            self.durable().put_pair(key, pair);
        }

        fn get_pair(&mut self, key: &[u8], branch_path: &[u32]) -> Option<Vec<u8>> {
            self.durable().get_pair(key, branch_path)
        }
    }

    /// Install the durable plug. A program calls this before anything else.
    #[unsafe(no_mangle)]
    pub extern "C" fn rt_plug_install() {
        plug::install(Box::new(ConfiguredDurable { inner: None }));
    }
}

#[cfg(test)]
mod tests {
    use super::parse_checkpoint_every;

    #[test]
    fn parses_checkpoint_every_from_carried() {
        assert_eq!(parse_checkpoint_every(None), None);
        assert_eq!(parse_checkpoint_every(Some("")), None);
        assert_eq!(parse_checkpoint_every(Some("other=1")), None);
        assert_eq!(
            parse_checkpoint_every(Some("checkpoint_every=1000")),
            Some(1000)
        );
        assert_eq!(
            parse_checkpoint_every(Some("foo=bar, checkpoint_every=250")),
            Some(250)
        );
        assert_eq!(parse_checkpoint_every(Some("checkpoint_every=abc")), None);
    }
}

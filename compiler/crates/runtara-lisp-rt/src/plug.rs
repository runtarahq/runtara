// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The plug of a runtime module: the one [`Hook`] the runtime calls.
//!
//! A runtime module with a plug exports `rt_plug_install`, a function of its own crate that
//! calls [`install`]. The compiler sees the export and has the program call it before
//! anything else. A module without the export has no plug: effects run as the embedder's
//! imports answer them and groups do nothing.

#[cfg(not(target_arch = "wasm32"))]
use std::cell::RefCell;
#[cfg(target_arch = "wasm32")]
use std::cell::UnsafeCell;

use crate::hook::Hook;

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static HOOK: RefCell<Option<Box<dyn Hook>>> = const { RefCell::new(None) };
}

#[cfg(target_arch = "wasm32")]
struct WasmHook(UnsafeCell<Option<Box<dyn Hook>>>);

// SAFETY: `wasm32-unknown-unknown` is single-threaded.
#[cfg(target_arch = "wasm32")]
unsafe impl Sync for WasmHook {}

#[cfg(target_arch = "wasm32")]
static HOOK: WasmHook = WasmHook(UnsafeCell::new(None));

/// Make `hook` the plug of this runtime. It replaces any installed before.
pub fn install(hook: Box<dyn Hook>) {
    #[cfg(not(target_arch = "wasm32"))]
    HOOK.with(|slot| *slot.borrow_mut() = Some(hook));
    #[cfg(target_arch = "wasm32")]
    // SAFETY: single-threaded wasm; no reference into `HOOK` is live across `install`.
    unsafe {
        *HOOK.0.get() = Some(hook);
    }
}

/// Remove the plug, giving it back.
pub fn uninstall() -> Option<Box<dyn Hook>> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        HOOK.with(|slot| slot.borrow_mut().take())
    }
    #[cfg(target_arch = "wasm32")]
    // SAFETY: single-threaded wasm; no reference into `HOOK` is live across `uninstall`.
    unsafe {
        (*HOOK.0.get()).take()
    }
}

/// Call `f` with the plug, if there is one. The plug is out of its slot for the call, so it
/// may use the runtime freely; installing another from inside the call is undone.
pub(crate) fn with_hook<T>(f: impl FnOnce(Option<&mut (dyn Hook + 'static)>) -> T) -> T {
    let mut hook = uninstall();
    let result = f(hook.as_deref_mut());
    if let Some(hook) = hook {
        install(hook);
    }
    result
}

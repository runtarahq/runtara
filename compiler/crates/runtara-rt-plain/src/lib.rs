// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The plain runtime module: the runtime and nothing else.
//!
//! Built for `wasm32-unknown-unknown`, this crate is the module a program is linked with
//! when it runs with no plug:
//!
//! ```sh
//! cargo build -p runtara-rt-plain --target wasm32-unknown-unknown --profile wasm-release
//! ```
//!
//! It has no imports, and exports what [`runtara_lisp_rt::abi`] defines. The exports are the
//! runtime crate's; this crate only makes a module of them.

pub use runtara_lisp_rt::abi::{OPERATOR_EXPORTS, RUNTIME_EXPORTS};

/// The runtime's exports are reachable from this crate, which is what puts them in the
/// module.
pub use runtara_lisp_rt::abi;

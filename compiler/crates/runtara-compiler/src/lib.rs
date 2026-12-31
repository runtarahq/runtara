// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Runtara Lisp compiler.
//!
//! [`workflow::compile`] compiles a workflow, and [`pure::compile`] pure expressions on their
//! own; [`link`] makes one wasm core module of a prebuilt runtime module and emitted
//! functions.

mod emit_pure;
mod emit_sm;
pub mod horizon;
pub mod link;
mod liveness;
mod opt;
pub mod pure;
mod settle;
pub mod sm;
pub mod upgrade;
pub mod workflow;

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Exa integration agent — WebAssembly Component.
//!
//! Every capability, input and output type but `search` lives in
//! `generated.rs`, rendered by `scripts/connector_gen` from `connector.yaml`
//! and `spec.slice.json`. Change the operation list in `connector.yaml` and
//! regenerate instead of editing it. `search`, with plain inputs for what each
//! result carries, is written by hand in `custom.rs`.
#![allow(clippy::result_large_err)]

pub mod custom;
pub mod kit;

mod generated;
pub use custom::*;
pub use generated::*;

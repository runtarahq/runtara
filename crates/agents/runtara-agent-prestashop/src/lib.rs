// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! PrestaShop 9 integration agent — WebAssembly Component.
//!
//! Every generated capability, input and output type lives in `generated.rs`,
//! rendered by `scripts/connector_gen` from `connector.yaml` and
//! `spec.slice.json`. Change the operation list in `connector.yaml` and
//! regenerate instead of editing it. Vendor quirks the spec cannot express go
//! into `kit.rs`; customer search is written by hand in `custom.rs` because
//! PrestaShop's `/admin-api/customers/search` expects `phrases[i]` query keys
//! and returns either an ID-keyed object or an empty JSON array.
#![allow(clippy::result_large_err)]

pub mod custom;
pub mod kit;

mod generated;
pub use custom::*;
pub use generated::*;

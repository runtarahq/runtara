// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! SendGrid integration agent — WebAssembly Component.
//!
//! Every generated capability, input and output type lives in `generated.rs`,
//! rendered by `scripts/connector_gen` from `connector.yaml` and
//! `spec.slice.json`. Change the operation list in `connector.yaml` and
//! regenerate instead of editing it. Vendor error mapping and HTTP request
//! helpers live in `kit.rs`; transactional and dynamic-template email sending
//! (`POST /v3/mail/send`, returning the `X-Message-Id` header) and `get-list`
//! (with `contact_sample` typed as an array) live in `custom.rs`.
#![allow(clippy::result_large_err)]

pub mod custom;
pub mod kit;

mod generated;
pub use custom::*;
pub use generated::*;

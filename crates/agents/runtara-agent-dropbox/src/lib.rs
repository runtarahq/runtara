// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Dropbox integration agent — WebAssembly Component.
//!
//! Every generated JSON RPC capability, input and output type lives in
//! `generated.rs`, rendered by `scripts/connector_gen` from `connector.yaml`
//! and `spec.slice.json`. Change `openapi.yaml` or `connector.yaml` and
//! regenerate instead of editing it. Vendor quirks live in `kit.rs`; binary
//! file upload/download (on `content.dropboxapi.com`) and the folder-paging
//! helper live in `custom.rs`.
#![allow(clippy::result_large_err)]

pub mod custom;
pub mod kit;

mod generated;
pub use custom::*;
pub use generated::*;

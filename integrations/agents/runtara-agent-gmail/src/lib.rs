// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Gmail integration agent — WebAssembly Component.
//!
//! Every generated capability, input and output type lives in `generated.rs`,
//! rendered by `scripts/connector_gen` from `connector.yaml` and
//! `spec.slice.json` (`openapi.yaml`, derived from Google's Discovery document
//! by `discovery_to_openapi.py`). Change those and regenerate instead of
//! editing it. Google's error shapes live in `kit.rs`; composing a message
//! (MIME, for `send-email`, `create-draft` and `reply-to-message`) and reading
//! one back (`get-message-content`) live in `custom.rs` and `mime.rs`.
#![allow(clippy::result_large_err)]

pub mod custom;
pub mod kit;
pub mod mime;

mod generated;
pub use custom::*;
pub use generated::*;

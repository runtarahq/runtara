// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Google Sheets integration agent — WebAssembly Component.
//!
//! The values and batch-update operations live in `generated.rs`, rendered by
//! `scripts/connector_gen` from `connector.yaml` and `spec.slice.json`
//! (`openapi.yaml`, derived from Google's Discovery document by
//! `discovery_to_openapi.py`); change those and regenerate instead of editing
//! it. Sheets as rows of records (`read-rows`, `append-rows`, …), tabs,
//! spreadsheets and their listing through Drive live in `custom.rs`, the
//! A1-notation and header arithmetic they share in `table.rs`, and Google's
//! error shapes in `kit.rs`.
#![allow(clippy::result_large_err)]

pub mod custom;
pub mod kit;
pub mod table;

mod generated;
pub use custom::*;
pub use generated::*;

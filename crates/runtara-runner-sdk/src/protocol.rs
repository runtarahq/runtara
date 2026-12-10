// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The placement API: what the server asks of an executor, over mutual TLS.
//! Its messages live in `runtara-executor-protocol`, a crate with nothing but
//! them, so an executor written elsewhere can speak it without this crate.

pub use runtara_executor_protocol::*;

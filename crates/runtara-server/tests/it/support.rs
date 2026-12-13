// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the modules of this test binary share.

/// Initialize the process-wide server configuration, once for the whole
/// binary without mutating process env vars.
pub fn init_config() {
    runtara_server::config::init_with_overrides(&[
        ("TENANT_ID", "test-tenant"),
        ("VALKEY_HOST", "127.0.0.1"),
    ]);
}

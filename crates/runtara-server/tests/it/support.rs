// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the modules of this test binary share.

/// Initialize the process-wide server configuration, once for the whole
/// binary: `config::init` panics when called a second time, so every module
/// that needs it goes through here.
pub fn init_config() {
    static CONFIG: std::sync::Once = std::sync::Once::new();
    CONFIG.call_once(|| {
        for (key, value) in [("TENANT_ID", "test-tenant"), ("VALKEY_HOST", "127.0.0.1")] {
            if std::env::var(key).is_err() {
                unsafe { std::env::set_var(key, value) };
            }
        }
        runtara_server::config::init(
            runtara_server::config::Config::from_env().expect("test configuration must load"),
        );
    });
}

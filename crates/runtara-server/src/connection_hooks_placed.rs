// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Declared connection types' hooks, placed with the server's runner.
//!
//! A hook runs as a guest of its own on a runner, never in this process:
//! [`run`] places it with the runner once it is up
//! (`runtara_environment::runner::connection_hooks`). Nothing falls back to
//! running a hook here.

use std::sync::{Arc, OnceLock};

use runtara_connections::hooks::{HookHttp, HookRequest};
use runtara_environment::runner::Runner;
use runtara_environment::runner::connection_hooks::HookPlacement;

static PLACED: OnceLock<HookPlacement> = OnceLock::new();

/// Hooks are placed with `runner` from now on.
pub fn runner_is_up(runner: Arc<dyn Runner>) {
    let _ = PLACED.set(HookPlacement::new(runner));
}

/// Runs `request`'s hook with the runner, its requests answered by `http`.
pub async fn run(request: HookRequest, http: Arc<dyn HookHttp>) -> Result<Vec<u8>, String> {
    PLACED
        .get()
        .ok_or("connection hooks are placed with a runner, and there is none yet")?
        .run(request, http)
        .await
}

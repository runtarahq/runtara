// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Workflows offered where they will run as soon as they are registered,
//! ahead of their first run ([`runtara_environment::runner::Runner::prewarm`]).
//! The runner decides whether that does anything: an executor deployment
//! with `RUNTARA_EXECUTOR_PREWARM=true` has its executors fetch and compile
//! each one; in-process and other runners do nothing.

use std::sync::{Arc, OnceLock};

use runtara_environment::runner::Runner;

static RUNNER: OnceLock<Arc<dyn Runner>> = OnceLock::new();

/// The runner is up: registered workflows are offered to it from now on.
pub fn runner_is_up(runner: Arc<dyn Runner>) {
    let _ = RUNNER.set(runner);
}

/// Offers `tenant`'s workflow, the component whose SHA-256 is `sha256`, to
/// the runner, in the background. Nothing waits on it, and a workflow that
/// cannot be offered is simply placed later, at its first run.
pub fn offer(tenant: &str, sha256: &str) {
    let (Some(runner), Ok(workflow)) = (
        RUNNER.get().cloned(),
        runtara_artifact_store::Digest::parse(sha256),
    ) else {
        return;
    };
    let tenant = tenant.to_owned();
    tokio::spawn(runtara_store_postgres::tenant_scope::system(async move {
        runner.prewarm(&tenant, &workflow).await;
    }));
}

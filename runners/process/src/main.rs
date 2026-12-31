// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `runtara-runner-process`: a runtara runner that runs each workflow in a
//! sandboxed process of its own.
//!
//! It is runtara's runner SDK (`runtara-runner-sdk`: registration with its
//! servers, the placement API over mutual TLS, placement groups, the run
//! channel and the launch's credential) with runtara's process launcher
//! (`runtara_executor::ProcessLauncher`): each guest is a `runtara-run`
//! process, sandboxed by seccomp and Landlock, that can open no file, make no
//! socket and signal nothing. Its workflow API calls come out over a socket
//! pair and are relayed to the run's channel; the credential never enters it.
//!
//! ```text
//! runtara-runner-process
//!     serve, configured by RUNTARA_EXECUTOR_SERVER_URL, RUNTARA_EXECUTOR_TLS_DIR,
//!     RUNTARA_EXECUTOR_STATE_DIR, RUNTARA_EXECUTOR_LISTEN, RUNTARA_EXECUTOR_ADVERTISE_URL,
//!     RUNTARA_EXECUTOR_MAX_RUNS, RUNTARA_EXECUTOR_NAME, RUNTARA_EXECUTOR_RUN_BIN,
//!     RUNTARA_EXECUTOR_PULL
//! ```
//!
//! It refuses to start where the sandbox does not hold (`runtara-run
//! selftest`), unless told `RUNTARA_EXECUTOR_UNSANDBOXED=true` (development
//! only).

use runtara_executor::artifacts::Artifacts;
use runtara_executor::{Config, ProcessLauncher, selftest};
use runtara_runner_sdk::{Node, NodeConfig};

async fn serve() -> Result<(), String> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();
    // The executor's settings, which this runner shares: the node's, and
    // where it keeps compiled workflows and which runtara-run it starts.
    let config = Config::from_env()?;
    let runner = config.runner()?;
    if config.unsandboxed {
        tracing::warn!("RUNS ARE NOT SANDBOXED (RUNTARA_EXECUTOR_UNSANDBOXED)");
    } else {
        selftest(&runner).await?;
    }
    let launcher = ProcessLauncher::new(Artifacts::new(&config.state_dir, runner.clone())?, runner);
    let node = Node::bind(
        &NodeConfig {
            listen: config.listen,
            tls_dir: config.tls_dir.clone(),
            server_url: config.server_url.clone(),
            advertise_url: config.advertise_url.clone(),
            max_runs: config.max_runs,
            name: config.name.clone(),
            pull: config.pull,
        },
        launcher,
    )
    .await?;
    tracing::info!(
        address = %node.address(),
        max_runs = config.max_runs,
        server = %config.server_url,
        name = ?config.name,
        pull = config.pull,
        "runtara-runner-process listening"
    );
    let registrar = node.registrar();
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|error| error.to_string())?;
    tokio::select! {
        () = node.serve() => {}
        _ = terminate.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    // Its runs end with it: each run's process exits when its socket closes.
    // Told, the server recovers them at once instead of when it notices.
    registrar.leave().await;
    Ok(())
}

#[tokio::main]
async fn main() {
    let result = match std::env::args().nth(1).as_deref() {
        None | Some("serve") => serve().await,
        Some("--version") => {
            println!("runtara-runner-process {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some(_) => Err("usage: runtara-runner-process [serve | --version]".to_owned()),
    };
    if let Err(error) = result {
        eprintln!("runtara-runner-process: {error}");
        std::process::exit(2);
    }
}

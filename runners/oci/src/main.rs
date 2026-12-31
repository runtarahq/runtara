// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `runtara-runner-oci`: a runtara runner that runs each workflow in an OCI
//! container of its own ([`launcher`]), started by `runc` or by gVisor's
//! `runsc`.
//!
//! It is runtara's runner SDK (`runtara-runner-sdk`: registration with its
//! servers, the placement API over mutual TLS or pulled, placement groups,
//! the run channel and the launch's credential) with an OCI launcher. As
//! root it starts containers as root; as any other user, rootless ones
//! (`runc` only), each in a user namespace of its own, with cgroups in the
//! subtree systemd delegates to that user.
//!
//! ```text
//! runtara-runner-oci
//!     serve, configured as runtara-executor is (RUNTARA_EXECUTOR_SERVER_URL,
//!     RUNTARA_EXECUTOR_TLS_DIR, RUNTARA_EXECUTOR_STATE_DIR, RUNTARA_EXECUTOR_LISTEN,
//!     RUNTARA_EXECUTOR_ADVERTISE_URL, RUNTARA_EXECUTOR_MAX_RUNS, RUNTARA_EXECUTOR_NAME,
//!     RUNTARA_EXECUTOR_PULL, RUNTARA_EXECUTOR_RUN_BIN), and
//!     RUNTARA_RUNNER_OCI_RUNTIME     runc (default) or runsc
//!     RUNTARA_RUNNER_OCI_RUNTIME_BIN the runtime to start (default: its name, on PATH)
//! ```

mod launcher;

use launcher::{Kind, OciLauncher, Runtime};
use runtara_executor::artifacts::Artifacts;
use runtara_executor::{Config, selftest};
use runtara_runner_sdk::{Node, NodeConfig};

async fn serve() -> Result<(), String> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();
    let config = Config::from_env()?;
    let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    let kind = Kind::parse(
        var("RUNTARA_RUNNER_OCI_RUNTIME")
            .as_deref()
            .unwrap_or("runc"),
    )?;
    // Not root: rootless containers, each in a user namespace of its own.
    // SAFETY: geteuid, getuid and getgid have no preconditions.
    let rootless =
        (unsafe { libc::geteuid() } != 0).then(|| unsafe { (libc::getuid(), libc::getgid()) });
    if rootless.is_some() && kind == Kind::Runsc {
        return Err("runsc runs as root here: rootless containers are runc's".into());
    }
    let binary = var("RUNTARA_RUNNER_OCI_RUNTIME_BIN").unwrap_or_else(|| match kind {
        Kind::Runc => "runc".to_owned(),
        Kind::Runsc => "runsc".to_owned(),
    });
    // Workflows are compiled on the host, by a sandboxed runtara-run.
    let compiler = config.runner()?;
    if config.unsandboxed {
        tracing::warn!("RUNS ARE NOT SANDBOXED (RUNTARA_EXECUTOR_UNSANDBOXED)");
    } else {
        selftest(&compiler).await?;
    }
    let state = config.state_dir.join("oci");
    let runtime = Runtime {
        kind,
        binary: binary.into(),
        state: state.join("runtime"),
        rootless,
    };
    let launcher = OciLauncher::new(
        Artifacts::new(&config.state_dir, compiler.clone())?,
        runtime.clone(),
        &state,
        &config.run_binary,
        compiler.flags.clone(),
    )
    .await?;
    if !config.unsandboxed {
        let report = launcher.selftest().await?;
        tracing::info!(%report, runtime = ?kind, "the sandbox holds in a container");
    }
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
        runtime = ?kind,
        rootless = rootless.is_some(),
        "runtara-runner-oci listening"
    );
    let registrar = node.registrar();
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|error| error.to_string())?;
    tokio::select! {
        () = node.serve() => {}
        _ = terminate.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    // Its runs end with it; told, the server recovers them at once.
    runtime.remove_all().await;
    registrar.leave().await;
    Ok(())
}

#[tokio::main]
async fn main() {
    let result = match std::env::args().nth(1).as_deref() {
        None | Some("serve") => serve().await,
        Some("--version") => {
            println!("runtara-runner-oci {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some(_) => Err("usage: runtara-runner-oci [serve | --version]".to_owned()),
    };
    if let Err(error) = result {
        eprintln!("runtara-runner-oci: {error}");
        std::process::exit(2);
    }
}

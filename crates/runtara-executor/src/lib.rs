// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The executor: a service that runs the workflows a runtara server places
//! with it, each as a WebAssembly guest in a sandboxed process of its own
//! (`runtara-run`), on a host that holds none of the server's secrets.
//!
//! ```text
//! runtara-server ◀──mutual TLS──▶ runtara-executor ──socket pair──▶ runtara-run
//!  places runs                     one supervisor per run            one process per run:
//!  serves the run channel          holds the launch's credential     the guest, sandboxed,
//!                                  relays the guest's API calls      no network, no files
//! ```
//!
//! An executor tells its server it is here ([`registration`]); a server has
//! as many executors as have told it. The server calls the placement API
//! here ([`protocol`]); each run's workflow, when not held, and its
//! workflow API calls go back to the server's run channel. Both directions
//! are mutual TLS between two certificates of one deployment CA ([`pki`]),
//! each side accepting only the other's.
//!
//! What this isolates: a guest that escapes Wasmtime lands in a process that
//! can open no file, make no socket and signal nothing, on a host with no
//! database connection and no key. What it does not: the kernel is shared, so
//! this is defence in depth for a self-hosted deployment, not the boundary a
//! virtual machine is.

pub mod artifacts;
pub mod launcher;

// What every runner is built on, at the paths it had here.
pub use runtara_runner_sdk::{api, pki, protocol, registration, tls, tunnel};

/// This executor's runs: the SDK's, each a `runtara-run` process.
pub mod runs {
    pub use runtara_runner_sdk::runs::PlaceError;
    /// Every run this executor holds.
    pub type Runs = runtara_runner_sdk::Runs<crate::launcher::ProcessLauncher>;
}

pub use launcher::ProcessLauncher;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

/// How an executor is set up.
#[derive(Clone, Debug)]
pub struct Config {
    /// Where the server connects (`RUNTARA_EXECUTOR_LISTEN`).
    pub listen: SocketAddr,
    /// `ca.pem`, `tls.pem` and `tls.key` (`RUNTARA_EXECUTOR_TLS_DIR`).
    pub tls_dir: PathBuf,
    /// `https://host:port` of the server's run channel, where this executor
    /// says it is here (`RUNTARA_EXECUTOR_SERVER_URL`): one or more,
    /// comma-separated, each host resolving to one engine or several.
    pub server_url: String,
    /// `https://host:port` at which the server places runs here, when that
    /// is not where this executor's calls come from
    /// (`RUNTARA_EXECUTOR_ADVERTISE_URL`).
    pub advertise_url: Option<String>,
    /// Compiled workflows (`RUNTARA_EXECUTOR_STATE_DIR`).
    pub state_dir: PathBuf,
    /// Runs at once (`RUNTARA_EXECUTOR_MAX_RUNS`).
    pub max_runs: usize,
    /// The `runtara-run` to start (`RUNTARA_EXECUTOR_RUN_BIN`; by default the
    /// one beside this executable).
    pub run_binary: PathBuf,
    /// Run without Landlock on a kernel that has none
    /// (`RUNTARA_EXECUTOR_NO_LANDLOCK=true`); seccomp still applies.
    pub no_landlock: bool,
    /// Run with no sandbox at all (`RUNTARA_EXECUTOR_UNSANDBOXED=true`): for
    /// development on a host that has none. Never for a deployment.
    pub unsandboxed: bool,
    /// The name the servers' placement groups know this executor by
    /// (`RUNTARA_EXECUTOR_NAME`). Unset, it is in no group: it serves every
    /// tenant that has none.
    pub name: Option<String>,
    /// It asks its servers for its placement API calls instead of taking
    /// them on its listener (`RUNTARA_EXECUTOR_PULL=true`): for an executor
    /// nothing can connect to.
    pub pull: bool,
}

impl Config {
    /// From the environment.
    pub fn from_env() -> Result<Self, String> {
        let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let required = |name: &str| var(name).ok_or_else(|| format!("{name} is required"));
        let flag = |name: &str| var(name).is_some_and(|value| value == "true");
        let run_binary = match var("RUNTARA_EXECUTOR_RUN_BIN") {
            Some(path) => PathBuf::from(path),
            None => std::env::current_exe()
                .map_err(|error| error.to_string())?
                .with_file_name("runtara-run"),
        };
        Ok(Self {
            listen: var("RUNTARA_EXECUTOR_LISTEN")
                .unwrap_or_else(|| "0.0.0.0:7443".to_owned())
                .parse()
                .map_err(|_| "RUNTARA_EXECUTOR_LISTEN is not an address".to_owned())?,
            tls_dir: required("RUNTARA_EXECUTOR_TLS_DIR")?.into(),
            server_url: required("RUNTARA_EXECUTOR_SERVER_URL")?,
            advertise_url: var("RUNTARA_EXECUTOR_ADVERTISE_URL"),
            state_dir: required("RUNTARA_EXECUTOR_STATE_DIR")?.into(),
            max_runs: match var("RUNTARA_EXECUTOR_MAX_RUNS") {
                Some(runs) => runs
                    .parse()
                    .ok()
                    .filter(|runs| (1..=1024).contains(runs))
                    .ok_or("RUNTARA_EXECUTOR_MAX_RUNS must be 1 to 1024")?,
                None => 16,
            },
            run_binary,
            no_landlock: flag("RUNTARA_EXECUTOR_NO_LANDLOCK"),
            unsandboxed: flag("RUNTARA_EXECUTOR_UNSANDBOXED"),
            name: match var("RUNTARA_EXECUTOR_NAME") {
                Some(name) if protocol::valid_runner_name(&name) => Some(name),
                Some(_) => {
                    return Err("RUNTARA_EXECUTOR_NAME must be 1 to 64 of [A-Za-z0-9_.-]".into());
                }
                None => None,
            },
            pull: match var("RUNTARA_EXECUTOR_PULL").as_deref() {
                None | Some("false") => false,
                Some("true") => true,
                Some(_) => return Err("RUNTARA_EXECUTOR_PULL is true or false".into()),
            },
        })
    }

    /// The `runtara-run` to start, with the sandbox flags configured.
    pub fn runner(&self) -> Result<artifacts::Runner, String> {
        let mut flags = Vec::new();
        if self.unsandboxed {
            flags.push("--unsandboxed".to_owned());
        }
        if self.no_landlock {
            flags.push("--no-landlock".to_owned());
        }
        artifacts::Runner::new(self.run_binary.clone(), flags)
    }
}

/// A bound executor, about to serve: the SDK's [`Node`] with a
/// [`ProcessLauncher`].
///
/// [`Node`]: runtara_runner_sdk::Node
pub struct Executor(runtara_runner_sdk::Node<ProcessLauncher>);

impl Executor {
    /// Checks the sandbox holds on this host, loads the certificates and
    /// binds the listener.
    pub async fn bind(config: &Config) -> Result<Self, String> {
        let runner = config.runner()?;
        if config.unsandboxed {
            tracing::warn!("RUNS ARE NOT SANDBOXED (RUNTARA_EXECUTOR_UNSANDBOXED)");
        } else {
            selftest(&runner).await?;
        }
        let artifacts = artifacts::Artifacts::new(&config.state_dir, runner.clone())?;
        let node = runtara_runner_sdk::NodeConfig {
            listen: config.listen,
            tls_dir: config.tls_dir.clone(),
            server_url: config.server_url.clone(),
            advertise_url: config.advertise_url.clone(),
            max_runs: config.max_runs,
            name: config.name.clone(),
            pull: config.pull,
        };
        Ok(Self(
            runtara_runner_sdk::Node::bind(&node, ProcessLauncher::new(artifacts, runner)).await?,
        ))
    }

    /// Where it listens.
    pub fn address(&self) -> SocketAddr {
        self.0.address()
    }

    /// Its runs.
    pub fn runs(&self) -> Arc<runs::Runs> {
        self.0.runs()
    }

    /// What tells the servers this executor is here.
    pub fn registrar(&self) -> Arc<registration::Registrars> {
        self.0.registrar()
    }

    /// Serves the placement API to the server and keeps the server told this
    /// executor is here, until dropped.
    pub async fn serve(self) {
        self.0.serve().await
    }
}

/// Has the runner sandbox itself and try what it must refuse: an executor
/// does not start on a host where the sandbox does not hold.
pub async fn selftest(runner: &artifacts::Runner) -> Result<(), String> {
    let output = tokio::process::Command::new(&runner.binary)
        .arg("selftest")
        .args(&runner.flags)
        .env_clear()
        .output()
        .await
        .map_err(|error| format!("{}: {error}", runner.binary.display()))?;
    if output.status.success() {
        tracing::info!(
            report = %String::from_utf8_lossy(&output.stdout).trim(),
            "the sandbox holds"
        );
        return Ok(());
    }
    Err(format!(
        "the sandbox does not hold on this host: {} {}",
        String::from_utf8_lossy(&output.stdout).trim(),
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What every runtara runner is built on (docs/runner-split.md, R50).
//!
//! A runner tells its servers it is here ([`registration`]), takes their
//! placements over mutual TLS ([`api`], [`tls`]), serves only the tenants it
//! is told to, and sees each run through: its workflow fetched over the run's
//! channel as that run, its guest's workflow API calls relayed there with the
//! launch's credential, a failed outcome posted for a guest that posted none
//! ([`runs`]). None of that differs between runners.
//!
//! What does is the [`Launcher`]: how a runner holds a workflow ready and
//! starts one guest (a sandboxed process, a container, a virtual machine).
//! A runner is a launcher and a `main` that gives it to [`Node::bind`].
//!
//! ```text
//! runtara-server ◀──mutual TLS──▶ Node: registration, placement API, Runs ──▶ Launcher ──▶ guest
//!  places runs                     the run channel's credential, here only     starts one     its API calls
//!  serves the run channel  ◀────── relayed calls ◀──────────── Relay ◀─────────────────────────┘
//! ```

pub mod api;
pub mod pki;
pub mod protocol;
pub mod registration;
pub mod renew;
pub mod runs;
pub mod tls;
pub mod tunnel;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

pub use runs::{Ended, Failure, Guest, Launcher, Relay, RunChannel, Runs, Work};

/// How a runner reaches its servers and how much it takes.
#[derive(Clone, Debug)]
pub struct NodeConfig {
    /// Where the server connects (`RUNTARA_EXECUTOR_LISTEN`).
    pub listen: SocketAddr,
    /// `ca.pem`, `tls.pem` and `tls.key` (`RUNTARA_EXECUTOR_TLS_DIR`).
    pub tls_dir: PathBuf,
    /// `https://host:port` of the server's run channel, where this runner
    /// says it is here (`RUNTARA_EXECUTOR_SERVER_URL`): one or more,
    /// comma-separated, each host resolving to one engine or several.
    pub server_url: String,
    /// `https://host:port` at which the server places runs here, when that
    /// is not where this runner's calls come from
    /// (`RUNTARA_EXECUTOR_ADVERTISE_URL`).
    pub advertise_url: Option<String>,
    /// Runs at once (`RUNTARA_EXECUTOR_MAX_RUNS`).
    pub max_runs: usize,
    /// The name the servers' placement groups know this runner by
    /// (`RUNTARA_EXECUTOR_NAME`). Unset, it is in no group: it serves every
    /// tenant that has none.
    pub name: Option<String>,
    /// It takes its placement API calls by asking each server for them
    /// rather than on its listener (`RUNTARA_EXECUTOR_PULL=true`, [`tunnel`]):
    /// for a runner nothing can connect to.
    pub pull: bool,
}

impl NodeConfig {
    /// From the environment, as every runner reads it.
    pub fn from_env() -> Result<Self, String> {
        let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let required = |name: &str| var(name).ok_or_else(|| format!("{name} is required"));
        Ok(Self {
            listen: var("RUNTARA_EXECUTOR_LISTEN")
                .unwrap_or_else(|| "0.0.0.0:7443".to_owned())
                .parse()
                .map_err(|_| "RUNTARA_EXECUTOR_LISTEN is not an address".to_owned())?,
            tls_dir: required("RUNTARA_EXECUTOR_TLS_DIR")?.into(),
            server_url: required("RUNTARA_EXECUTOR_SERVER_URL")?,
            advertise_url: var("RUNTARA_EXECUTOR_ADVERTISE_URL"),
            max_runs: match var("RUNTARA_EXECUTOR_MAX_RUNS") {
                Some(runs) => runs
                    .parse()
                    .ok()
                    .filter(|runs| (1..=1024).contains(runs))
                    .ok_or("RUNTARA_EXECUTOR_MAX_RUNS must be 1 to 1024")?,
                None => 16,
            },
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
}

/// A bound runner, about to serve.
pub struct Node<L: Launcher> {
    /// Its certificate, renewed while it serves ([`renew`]).
    identity: Arc<tls::Identity>,
    /// Its servers, which renew it.
    servers: Vec<String>,
    pull: bool,
    listener: tokio::net::TcpListener,
    tls: rustls::ServerConfig,
    runs: Arc<Runs<L>>,
    registrar: Arc<registration::Registrars>,
}

/// A task that ends with what holds this.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl<L: Launcher> Node<L> {
    /// Loads the certificates and binds the listener, for runs started by
    /// `launcher`.
    pub async fn bind(config: &NodeConfig, launcher: L) -> Result<Self, String> {
        let identity = Arc::new(tls::Identity::load(&config.tls_dir)?);
        let tls = identity.server_config()?;
        let said = registration::Said {
            runner: Some(launcher.describe()),
        };
        let runs = Runs::new(launcher, identity.clone(), config.max_runs);
        let listener = tls::bind(config.listen).await?;
        let port = listener
            .local_addr()
            .map_err(|error| error.to_string())?
            .port();
        let api = api::router(api::Api { runs: runs.clone() });
        let registrar = Arc::new(
            registration::Registrars::new(
                identity.clone(),
                registration::servers(&config.server_url)?,
                config.advertise_url.clone(),
                port,
                config.max_runs,
                runs.clone(),
            )
            .named(config.name.clone())
            .saying(said)
            .pulling(config.pull.then_some(api)),
        );
        Ok(Self {
            identity,
            servers: registration::servers(&config.server_url)?,
            pull: config.pull,
            listener,
            tls,
            runs,
            registrar,
        })
    }

    /// Where it listens.
    pub fn address(&self) -> SocketAddr {
        self.listener
            .local_addr()
            .expect("a bound listener has an address")
    }

    /// Its runs.
    pub fn runs(&self) -> Arc<Runs<L>> {
        self.runs.clone()
    }

    /// What tells the servers this runner is here.
    pub fn registrar(&self) -> Arc<registration::Registrars> {
        self.registrar.clone()
    }

    /// Serves the placement API to the server and keeps the server told this
    /// runner is here, until dropped.
    pub async fn serve(self) {
        let _told = AbortOnDrop(tokio::spawn(self.registrar.clone().keep()));
        let _renewed = AbortOnDrop(tokio::spawn(renew::keep_renewed(
            self.identity.clone(),
            self.servers.clone(),
        )));
        if self.pull {
            // Its calls come through the registrar's pull loops.
            return std::future::pending().await;
        }
        tls::serve(
            self.listener,
            self.tls,
            protocol::SERVER_NAME,
            api::router(api::Api { runs: self.runs }),
        )
        .await
    }
}

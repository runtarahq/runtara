// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tests' runner. runtara runs workflows only on runners
//! (`docs/runner-only.md`), and so do its tests: a [`TestRunner`] is the
//! server's side of an executor (`runtara-runner-executor`) with a real
//! `runtara-executor` registered to it, both in the test's process, and a
//! real `runtara-run` process for each guest (sandboxed on Linux). A test
//! hands it a workflow and the runtime that answers the workflow's API
//! ([`TestRunner::run`]), a call of one agent's capability
//! ([`TestRunner::test_capability`]), or uses its [`Runner`] as a server does.
//!
//! Needs `runtara-run` built beside the test binary (`cargo build -p
//! runtara-run`), or named by `RUNTARA_EXECUTOR_RUN_BIN`.

pub mod capability;
pub mod outbound;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use runtara_artifact_store::{ArtifactStore, FilesystemArtifactStore};
use runtara_component_host::InvokeRunResult;
use runtara_component_host::runtime_host::RuntimeHost;
use runtara_core::persistence::Persistence;
use runtara_core::persistence::memory::InMemoryPersistence;
use runtara_environment::runner::{HostedRun, Runner, RunnerParts};

/// What [`TestRunner::put`] gives back and [`TestRunner::run`] takes.
pub use runtara_artifact_store::Digest;
/// The native services a [`TestRunner`]'s runs reach.
pub use runtara_environment::runner::HostServices;

/// `runtara-run`: `RUNTARA_EXECUTOR_RUN_BIN`, else beside the test binary's
/// directory (`target/<profile>/runtara-run`).
pub fn run_binary() -> PathBuf {
    let path = std::env::var_os("RUNTARA_EXECUTOR_RUN_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_exe()
                .expect("the test binary")
                .parent()
                .expect("its directory")
                .with_file_name("runtara-run")
        });
    assert!(
        path.exists(),
        "missing {}: cargo build -p runtara-run",
        path.display()
    );
    path
}

/// A runner and one executor, in this process, and their stores.
pub struct TestRunner {
    runner: Arc<dyn Runner>,
    persistence: Arc<dyn Persistence>,
    artifacts: Arc<FilesystemArtifactStore>,
    _executor: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

/// How a [`TestRunner`] is made.
#[derive(Clone, Debug)]
pub struct Settings {
    /// Runs the executor takes at once.
    pub max_runs: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self { max_runs: 8 }
    }
}

impl TestRunner {
    /// A runner with one executor, registered and told what it serves.
    pub async fn start() -> Self {
        Self::start_with(Settings::default(), HostServices::default(), None).await
    }

    /// [`Self::start`] with `settings`, the native `services` every run
    /// reaches, and `persistence` (an in-memory one when `None`).
    pub async fn start_with(
        settings: Settings,
        services: HostServices,
        persistence: Option<Arc<dyn Persistence>>,
    ) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let server_tls = dir.path().join("server-tls");
        let executor_tls = dir.path().join("executor-tls");
        runtara_executor::pki::init(&server_tls, &executor_tls, None, false)
            .expect("the deployment's certificates");
        // A port for the run channel: taken, read and given back.
        let run_channel = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("a port");
        let prepared = runtara_runner_executor::prepare(runtara_runner_executor::Config {
            tls_dir: server_tls,
            run_channel_listen: run_channel,
            run_channel_endpoint: format!("https://{run_channel}"),
            runner_limit: settings.max_runs.max(1),
            warm_compilers: None,
            prewarm: false,
            placement_groups: Vec::new(),
            guest: None,
        })
        .await
        .expect("the server's side of the executor");
        let persistence = persistence
            .unwrap_or_else(|| Arc::new(InMemoryPersistence::new()) as Arc<dyn Persistence>);
        let artifacts = Arc::new(FilesystemArtifactStore::new(dir.path().join("artifacts")));
        let runner = (prepared.factory)(RunnerParts {
            persistence: persistence.clone(),
            event_observer: None,
            services,
            artifacts: artifacts.clone(),
        })
        .expect("the runner");

        let executor = runtara_executor::Executor::bind(&runtara_executor::Config {
            listen: "127.0.0.1:0".parse().expect("an address"),
            tls_dir: executor_tls,
            server_url: format!("https://{run_channel}"),
            advertise_url: None,
            state_dir: dir.path().join("executor-state"),
            max_runs: settings.max_runs,
            run_binary: run_binary(),
            no_landlock: std::env::var_os("RUNTARA_RUN_TEST_NO_LANDLOCK").is_some(),
            unsandboxed: !cfg!(target_os = "linux"),
            name: None,
            pull: false,
        })
        .await
        .expect("the executor");
        let (runs, registrar) = (executor.runs(), executor.registrar());
        let serving = tokio::spawn(executor.serve());
        let boot = registrar.boot().to_owned();
        tokio::time::timeout(Duration::from_secs(30), async {
            while prepared.executors.get(&boot).is_none() || !runs.told() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the executor registers and is told what it serves");
        Self {
            runner,
            persistence,
            artifacts,
            _executor: serving,
            _dir: dir,
        }
    }

    /// The runner, as a server uses it.
    pub fn runner(&self) -> &Arc<dyn Runner> {
        &self.runner
    }

    /// The runner's persistence.
    pub fn persistence(&self) -> &Arc<dyn Persistence> {
        &self.persistence
    }

    /// The runner's artifact store.
    pub fn artifacts(&self) -> &Arc<FilesystemArtifactStore> {
        &self.artifacts
    }

    /// Stores `wasm` for the runner to run.
    pub async fn put(&self, wasm: &[u8]) -> Digest {
        self.artifacts
            .put(wasm)
            .await
            .expect("the artifact is stored")
    }

    /// Runs `artifact` once as `instance` of `tenant`, its workflow API
    /// answered by `runtime`, with `input` as the run's input.
    pub async fn run(
        &self,
        artifact: &Digest,
        tenant: &str,
        instance: &str,
        input: Vec<u8>,
        runtime: Arc<dyn RuntimeHost>,
        timeout: Duration,
    ) -> InvokeRunResult {
        self.runner
            .run_hosted(HostedRun {
                tenant_id: tenant.to_owned(),
                instance_id: instance.to_owned(),
                artifact: artifact.clone(),
                input,
                runtime,
                launch_kind: "start".to_owned(),
                memory_bytes: 256 * 1024 * 1024,
                timeout,
                permissions: None,
            })
            .await
            .expect("the executor runner places hosted runs")
    }
}

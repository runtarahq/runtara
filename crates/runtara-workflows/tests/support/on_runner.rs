//! Where these suites run what they compile: a [`TestRunner`], a real
//! executor and a `runtara-run` process for each launch (sandboxed on Linux),
//! the guest's workflow API answered by the test's own runtime host through
//! the server's `ApiLaunches`, as a placed run's is. Needs `runtara-run`
//! built beside the test binary (`cargo build -p runtara-run`).
//!
//! A test makes one, gives it the host services it wants its runs to reach,
//! and launches through it; the runner is started on the first launch, with
//! the services given by then.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use runtara_component_host::InvokeRunResult;
use runtara_component_host::runtime_host::RuntimeHost;
use runtara_test_runner::{Digest, HostServices, Settings, TestRunner};

/// How long one launch may run.
pub(crate) const LAUNCH_TIMEOUT: Duration = Duration::from_secs(60);

/// A test's runner, started when it is first launched on.
pub(crate) struct OnRunner {
    tenant: &'static str,
    services: Mutex<Option<HostServices>>,
    run_state: Option<Arc<dyn runtara_component_host::RunStateHost>>,
    artifacts: Mutex<HashMap<PathBuf, Digest>>,
    // Dropped before the runtime it runs on.
    runner: OnceLock<TestRunner>,
    runtime: tokio::runtime::Runtime,
}

/// A host service given once, before the runner starts.
macro_rules! set_once {
    ($name:ident, $field:ident, $service:ty) => {
        pub(crate) fn $name(&self, service: Arc<$service>) -> Result<(), String> {
            let mut services = self.services.lock().unwrap();
            let services = services
                .as_mut()
                .ok_or("the runner has started: its services are set")?;
            if services.$field.is_some() {
                return Err(concat!(stringify!($field), " is set once").into());
            }
            services.$field = Some(service);
            Ok(())
        }
    };
}

#[allow(dead_code)]
impl OnRunner {
    /// Runs for `tenant`.
    pub(crate) fn new(tenant: &'static str) -> Self {
        Self {
            tenant,
            services: Mutex::new(Some(HostServices::default())),
            run_state: None,
            artifacts: Mutex::new(HashMap::new()),
            runner: OnceLock::new(),
            runtime: tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .build()
                .expect("tokio runtime"),
        }
    }

    /// [`Self::new`], its runs' published state kept by `state` (given to
    /// each launch's runtime host as its own: the server's `ApiLaunches`
    /// serves state from the runtime's `run_state_override`).
    pub(crate) fn keeping_state_in(
        tenant: &'static str,
        state: Arc<dyn runtara_component_host::RunStateHost>,
    ) -> Self {
        let mut runner = Self::new(tenant);
        runner.run_state = Some(state);
        runner
    }

    /// The state service runs launched here keep their state in.
    pub(crate) fn run_state(&self) -> Option<Arc<dyn runtara_component_host::RunStateHost>> {
        self.run_state.clone()
    }

    set_once!(
        set_outbound_http,
        outbound_http,
        dyn runtara_component_host::OutboundHttpHost
    );
    set_once!(
        set_connection_resolver,
        connections,
        dyn runtara_component_host::ConnectionResolverHost
    );
    set_once!(
        set_instance_wait_host,
        instance_waits,
        dyn runtara_component_host::InstanceWaitHost
    );
    set_once!(
        set_control_host,
        control_host,
        dyn runtara_component_host::control_host::ControlHost
    );
    set_once!(
        set_database,
        database,
        dyn runtara_component_host::DatabaseHost
    );
    set_once!(set_blobs, blobs, dyn runtara_component_host::BlobHost);

    fn runner(&self) -> &TestRunner {
        self.runner.get_or_init(|| {
            let services = self
                .services
                .lock()
                .unwrap()
                .take()
                .expect("the runner starts once");
            self.runtime
                .block_on(TestRunner::start_with(Settings::default(), services, None))
        })
    }

    /// The artifact at `path`, stored for the runner once.
    fn artifact(&self, path: &Path) -> Digest {
        if let Some(digest) = self.artifacts.lock().unwrap().get(path) {
            return digest.clone();
        }
        let wasm = std::fs::read(path).unwrap_or_else(|error| panic!("{path:?}: {error}"));
        let digest = self.put(&wasm);
        self.artifacts
            .lock()
            .unwrap()
            .insert(path.to_path_buf(), digest.clone());
        digest
    }

    /// Stores `wasm` for the runner.
    pub(crate) fn put(&self, wasm: &[u8]) -> Digest {
        let runner = self.runner();
        self.runtime.block_on(runner.put(wasm))
    }

    /// One launch of the artifact at `path`, as the instance `host` answers
    /// for.
    pub(crate) fn run_path(
        &self,
        path: &Path,
        host: Arc<dyn RuntimeHost>,
        input: Vec<u8>,
    ) -> InvokeRunResult {
        let artifact = self.artifact(path);
        self.run(&artifact, host, input)
    }

    /// One launch of `artifact`, as the instance `host` answers for.
    pub(crate) fn run(
        &self,
        artifact: &Digest,
        host: Arc<dyn RuntimeHost>,
        input: Vec<u8>,
    ) -> InvokeRunResult {
        let instance = host.instance_id().unwrap_or_default();
        let runner = self.runner();
        self.runtime.block_on(runner.run(
            artifact,
            self.tenant,
            &instance,
            input,
            host,
            LAUNCH_TIMEOUT,
        ))
    }
}

impl Drop for OnRunner {
    fn drop(&mut self) {
        // The runner's tasks and sockets go inside the runtime they run on.
        let _inside = self.runtime.enter();
        drop(self.runner.take());
    }
}

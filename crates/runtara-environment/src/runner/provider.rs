// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The provider-neutral runner (file-less runs plan, step 5): each launch is
//! handed to a capacity provider (a fenders fleet, a container platform, a
//! local runner) with its spec, and tracked by its run channel credential.
//!
//! The durable lifecycle around the run is runtara's own
//! ([`run_launch_lifecycle`]). The runner mints the launch's credential
//! ([`ApiLaunches::mint_credential`]) and puts the run channel into the spec
//! ([`RunChannel::attach`]), places the run with its provider, and confirms
//! the durable start while the provider starts it; the run's calls wait at
//! the run channel's start gate until then. The run has started when its
//! runner first uses the credential and has ended when it posts its outcome
//! (a runner whose guest died posts a failed one with the reason). Exits and
//! losses without an outcome come from the provider ([`Provider::ended`]) or,
//! failing that, the root lease's expiry.
//!
//! A runner slot bounds runs being placed, not running ones: it is given back
//! once the run is placed and its start confirmed. What runs at once is the
//! provider's capacity and the tenant's limits.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use runtara_component_host::api_launches::ApiLaunches;
use runtara_component_host::lifecycle::WorkflowErrorInfo;
use runtara_component_host::runtime_host::{RuntimeHost, WorkflowApiControls};
use runtara_component_host::{InvokeExit, InvokeRunResult, RemoteGuestExit, remote_invoke_result};
use runtara_core::persistence::Persistence;
use runtara_workflow_api::{Binding, RunInfo};
use serde_json::{Value, json};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};

use super::{
    CompileElsewhere, CompiledElsewhere, ConnectionHookElsewhere, ContainerMetrics, HostedRun,
    LaunchLifecycle, LaunchOptions, Result, RunExitReport, Runner, RunnerError, RunnerHandle,
    RunnerOccupancy, RunnerParts, StartGate, StartGateOutcome, TestElsewhere, TestedElsewhere,
    publish_terminal, run_launch_lifecycle,
};
use crate::launch_queue::LaunchKind;
use crate::runtime_host::PersistenceRuntimeHost;

/// The run protocol version a spec speaks (fenders-shim's `protocol`).
pub const RUN_PROTOCOL: u64 = 1;

/// The CA bundle a [`RunChannel`] embeds into each placed run spec: either a
/// fixed PEM string or a dynamic callback so CA rotations on disk propagate to
/// subsequent launches without a server restart.
#[derive(Clone)]
pub enum RunChannelCa {
    /// A fixed CA PEM bundle captured once.
    Static(String),
    /// A callback returning the current CA PEM bundle on each launch.
    Dynamic(Arc<dyn Fn() -> String + Send + Sync>),
}

impl RunChannelCa {
    /// Returns the current CA PEM bundle.
    pub fn current(&self) -> String {
        match self {
            Self::Static(pem) => pem.clone(),
            Self::Dynamic(read) => read(),
        }
    }
}

impl From<String> for RunChannelCa {
    fn from(pem: String) -> Self {
        Self::Static(pem)
    }
}

impl From<&str> for RunChannelCa {
    fn from(pem: &str) -> Self {
        Self::Static(pem.to_owned())
    }
}

/// Where a run's runner reaches the workflow API: the run channel, served by
/// this process ([`ApiLaunches::credentialed_router`]), and how the runner
/// verifies it. Each launch gets its own credential in its spec, so specs
/// are secret-bearing: never logged.
#[derive(Clone)]
pub struct RunChannel {
    /// `https://host:port`, reachable from the runners.
    pub endpoint: String,
    /// The CA the endpoint's certificate chains to (PEM).
    pub ca_pem: RunChannelCa,
    /// The SHA-256 of the endpoint certificate's public key, hex.
    pub pin: Option<String>,
    /// The name the endpoint's certificate is for, when not its host.
    pub server_name: Option<String>,
}

impl RunChannel {
    /// Returns the CA PEM bundle currently configured for this run channel.
    pub fn ca_pem(&self) -> String {
        self.ca_pem.current()
    }

    /// Mints `binding`'s launch credential and puts the run protocol into
    /// `spec`: `protocol`, `run` (the launch, its root lease epoch, a trace
    /// id) and `channel` (endpoint, credential, trust). The launch must be
    /// serving; its calls wait until its start is opened.
    pub fn attach(
        &self,
        spec: &mut Value,
        launches: &ApiLaunches,
        binding: &Binding,
    ) -> std::result::Result<(), String> {
        let credential = launches.mint_credential(&binding.launch_id)?;
        let trace: String = binding
            .launch_id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .take(128)
            .collect();
        spec["protocol"] = json!(RUN_PROTOCOL);
        spec["run"] = json!({
            "execution": binding.launch_id,
            "generation": binding.root_lease_epoch,
            "trace_id": trace,
        });
        spec["channel"] = json!({
            "endpoint": self.endpoint,
            "credential": credential,
            "trust": {"ca_pem": self.ca_pem(), "pin": self.pin, "server_name": self.server_name},
        });
        Ok(())
    }
}

/// How a run ended at its provider, without regard to what it posted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderEnd {
    /// Its runner exited with this code.
    Exited(i64),
    /// The provider could not run it (a rejected artifact, a failed start).
    Failed(String),
    /// It is not running there (its host was lost, or refused it for now):
    /// runtara recovers it.
    Lost(String),
}

/// A capacity provider: where runs execute.
#[async_trait]
pub trait Provider: Send + Sync {
    /// The runner type a launch records (`fleet`, `local`).
    fn name(&self) -> &'static str;
    /// The provider's launch spec (without the run protocol fields, which
    /// the runner adds) for a run of `options` of a component of
    /// `component_bytes`.
    fn spec(&self, options: &LaunchOptions, component_bytes: u64) -> Value;
    /// The provider's launch spec for a guest that is not a workflow's run
    /// (a compiler): its memory and how long it may live. `None` from a
    /// provider that places only runs.
    fn guest_spec(&self, _memory_bytes: u64, _lifetime: Duration) -> Option<Value> {
        None
    }
    /// Whether nothing is here to place a guest with, for now: a provider
    /// whose capacity comes and goes (executors that say they are here) has
    /// none just after it starts.
    fn none_here(&self) -> bool {
        false
    }
    /// Whether nothing is here, for now, to place a guest that works for
    /// `tenant` with: a provider that keeps some of its capacity for some
    /// tenants may have none for this one though it has some for others.
    fn none_here_for(&self, _tenant: &str) -> bool {
        self.none_here()
    }
    /// Offers `tenant`'s staged workflow `artifact` ahead of its first run,
    /// fetchable over `channel` (a run spec's `channel`, whose credential
    /// opens that workflow alone). Best effort; by default nothing.
    async fn prewarm(&self, _tenant: &str, _artifact: &str, _channel: Value) {}
    /// Stages a workflow component for `tenant`; what a placement names it by.
    async fn stage(&self, tenant: &str, bytes: &[u8]) -> std::result::Result<String, String>;
    /// Places a run of `artifact` with `spec`; the provider's run id.
    async fn place(
        &self,
        spec: Value,
        artifact: &str,
        binding: &Binding,
    ) -> std::result::Result<String, String>;
    /// Places a guest whose artifact is kept under the tenant `kept_under`
    /// (a compiler, kept once for every tenant) though it works for
    /// `binding`'s tenant. By default it is placed as `kept_under`'s; a
    /// provider that keeps tenants apart where it places guests overrides
    /// this to place it as the tenant it works for.
    async fn place_kept(
        &self,
        spec: Value,
        artifact: &str,
        binding: &Binding,
        kept_under: &str,
    ) -> std::result::Result<String, String> {
        let kept_as = Binding {
            tenant_id: kept_under.to_owned(),
            ..binding.clone()
        };
        self.place(spec, artifact, &kept_as).await
    }
    /// Stops run `run`; its runner posts its failed outcome if it can.
    async fn stop(&self, run: &str);
    /// Waits up to `timeout` for run `run` to end; `None` if it has not.
    async fn ended(&self, run: &str, timeout: Duration) -> Option<ProviderEnd>;
}

/// The workflows of the launches being served, for a provider whose runners
/// fetch what they run instead of being sent it: a launch's runner may read
/// that launch's workflow and no other.
#[derive(Default)]
pub struct LaunchWorkflows {
    artifacts: std::sync::OnceLock<Arc<dyn runtara_artifact_store::ArtifactStore>>,
    by_launch: Mutex<HashMap<String, runtara_artifact_store::Digest>>,
}

impl LaunchWorkflows {
    /// The component of `launch_id`'s workflow, if `digest` is its digest;
    /// `None` for any other digest and for a launch not being served.
    pub async fn get(
        &self,
        launch_id: &str,
        digest: &str,
    ) -> std::result::Result<Option<Vec<u8>>, String> {
        let wanted = self
            .by_launch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(launch_id)
            .filter(|held| held.as_str() == digest)
            .cloned();
        let (Some(wanted), Some(artifacts)) = (wanted, self.artifacts.get()) else {
            return Ok(None);
        };
        artifacts
            .get(&wanted)
            .await
            .map_err(|error| error.to_string())
    }

    /// `launch_id` runs `digest` until the returned guard is dropped.
    fn serve(
        self: &Arc<Self>,
        launch_id: &str,
        digest: runtara_artifact_store::Digest,
    ) -> ServedWorkflow {
        self.by_launch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(launch_id.to_owned(), digest);
        ServedWorkflow {
            workflows: Arc::clone(self),
            launch_id: launch_id.to_owned(),
        }
    }
}

/// A launch's entry in [`LaunchWorkflows`], removed when dropped.
struct ServedWorkflow {
    workflows: Arc<LaunchWorkflows>,
    launch_id: String,
}

impl Drop for ServedWorkflow {
    fn drop(&mut self) {
        self.workflows
            .by_launch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.launch_id);
    }
}

struct ProviderTask {
    cancel: Arc<AtomicBool>,
    run: Mutex<Option<String>>,
    abort_at: Mutex<Option<tokio::time::Instant>>,
    finished: AtomicBool,
    done: Notify,
}

/// A workflow artifact staged with the provider for a tenant, and what a
/// launch reads of it.
#[derive(Clone)]
struct Staged {
    artifact: String,
    component_bytes: u64,
    at: Instant,
}

/// How long a staged artifact is launched without staging it again.
const STAGED_FOR: Duration = Duration::from_secs(600);
/// How often a placed run looks for a stop or a deadline while it waits.
const WAIT: Duration = Duration::from_millis(250);

/// runtara's [`Runner`] over a [`Provider`].
pub struct ProviderRunner {
    provider: Arc<dyn Provider>,
    persistence: Arc<dyn Persistence>,
    artifacts: Arc<dyn runtara_artifact_store::ArtifactStore>,
    launches: Arc<ApiLaunches>,
    tasks: Arc<Mutex<HashMap<String, Arc<ProviderTask>>>>,
    exit_reports: Arc<Mutex<HashMap<String, RunExitReport>>>,
    /// Bounds runs being placed; given back once a run is placed and its
    /// start confirmed.
    slots: Arc<Semaphore>,
    limit: usize,
    released: Arc<Notify>,
    handler_state: Arc<runtara_core::instance_handlers::InstanceHandlerState>,
    staged: Mutex<HashMap<(String, String), Staged>>,
    run_channel: Option<RunChannel>,
    workflows: Option<Arc<LaunchWorkflows>>,
    warm: Option<Arc<WarmCompilers>>,
}

impl ProviderRunner {
    /// A runner over `provider` placing up to `limit` runs at once, serving
    /// their workflow API from `launches`.
    pub fn new(
        provider: Arc<dyn Provider>,
        parts: RunnerParts,
        launches: Arc<ApiLaunches>,
        limit: usize,
    ) -> Self {
        let services = parts.services;
        if let Some(service) = services.outbound_http {
            let _ = launches.set_outbound_http(service);
        }
        if let Some(limits) = services.stream_limits {
            let _ = launches.set_stream_limits(limits);
        }
        if let Some(database) = services.database {
            let _ = launches.set_database(database);
        }
        if let Some(sftp) = services.sftp {
            let _ = launches.set_sftp(sftp);
        }
        if let Some(blobs) = services.blobs {
            let _ = launches.set_blobs(blobs);
        }
        if let Some(resolver) = services.connections {
            let _ = launches.set_connection_resolver(resolver);
        }
        if let Some(scope) = services.connection_scope {
            let _ = launches.set_connection_scope_host(scope);
        }
        if let Some(host) = services.control_host {
            let _ = launches.set_control_host(host);
        }
        if let Some(host) = services.presign {
            let _ = launches.set_presign_host(host);
        }
        if let Some(host) = services.instance_waits {
            let _ = launches.set_instance_wait_host(host);
        }
        // Published state lives with the run's checkpoints, as for a local run.
        let _ = launches.set_run_state(Arc::new(super::PersistenceRunState(
            parts.persistence.clone(),
        )));
        let mut handler_state =
            runtara_core::instance_handlers::InstanceHandlerState::new(parts.persistence.clone());
        if let Some(observer) = parts.event_observer {
            handler_state = handler_state.with_event_observer(observer);
        }
        Self {
            provider,
            persistence: parts.persistence,
            artifacts: parts.artifacts,
            launches,
            tasks: Arc::default(),
            exit_reports: Arc::default(),
            slots: Arc::new(Semaphore::new(limit)),
            limit,
            released: Arc::new(Notify::new()),
            handler_state: Arc::new(handler_state),
            staged: Mutex::default(),
            run_channel: None,
            workflows: None,
            warm: None,
        }
    }

    /// Runs reach the workflow API over `channel`; without one, none is
    /// launched.
    pub fn with_run_channel(mut self, channel: RunChannel) -> Self {
        self.run_channel = Some(channel);
        self
    }

    /// Each tenant's compiles go first to a warm compiler of its own
    /// ([`WarmCompilers`]), placed with this runner's provider.
    pub fn with_warm_compilers(mut self, warm: Arc<WarmCompilers>) -> Self {
        self.warm = Some(warm);
        self
    }

    /// Each launch's workflow is readable from `workflows` while the launch
    /// is served: for a provider whose runners fetch it.
    pub fn with_launch_workflows(mut self, workflows: Arc<LaunchWorkflows>) -> Self {
        let _ = workflows.artifacts.set(self.artifacts.clone());
        self.workflows = Some(workflows);
        self
    }

    fn task(&self, handle: &RunnerHandle) -> Option<Arc<ProviderTask>> {
        self.tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&handle.handle_id)
            .cloned()
    }

    /// The run's workflow artifact staged with the provider: as staged for
    /// its tenant in the last [`STAGED_FOR`], else read and staged now.
    async fn staged(&self, options: &LaunchOptions) -> Result<Staged> {
        let key = (
            options.tenant_id.clone(),
            options.workflow_digest.to_string(),
        );
        if let Some(staged) = self
            .staged
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .filter(|staged| staged.at.elapsed() < STAGED_FOR)
            .cloned()
        {
            return Ok(staged);
        }
        let component = self
            .artifacts
            .get(&options.workflow_digest)
            .await
            .map_err(|error| RunnerError::StartFailed(format!("read workflow artifact: {error}")))?
            .ok_or_else(|| {
                RunnerError::BinaryNotFound(format!(
                    "workflow artifact {}",
                    options.workflow_digest
                ))
            })?;
        let artifact = self
            .provider
            .stage(&options.tenant_id, &component)
            .await
            .map_err(|error| RunnerError::StartFailed(format!("stage artifact: {error}")))?;
        let staged = Staged {
            artifact,
            component_bytes: component.len() as u64,
            at: Instant::now(),
        };
        let mut cache = self.staged.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|_, kept| kept.at.elapsed() < STAGED_FOR);
        cache.insert(key, staged.clone());
        Ok(staged)
    }

    async fn input(&self, options: &LaunchOptions) -> Result<Vec<u8>> {
        if let Some(input) = options.prepersisted_input.clone() {
            return Ok(input);
        }
        self.persistence
            .get_instance(&options.instance_id)
            .await
            .map_err(|error| RunnerError::StartFailed(format!("load instance input: {error}")))?
            .and_then(|instance| instance.input)
            .ok_or_else(|| {
                RunnerError::StartFailed(format!(
                    "instance {} has no persisted input envelope",
                    options.instance_id
                ))
            })
    }
}

/// A run's slot, which signals [`ProviderRunner::released`] once it is back.
struct SlotPermit {
    permit: Option<OwnedSemaphorePermit>,
    released: Arc<Notify>,
}

impl SlotPermit {
    fn give_back(&mut self) {
        if self.permit.take().is_some() {
            self.released.notify_one();
        }
    }
}

impl Drop for SlotPermit {
    fn drop(&mut self) {
        self.give_back();
    }
}

/// What a run needs while it is placed and tracked.
struct Placement {
    provider: Arc<dyn Provider>,
    launches: Arc<ApiLaunches>,
    host: Arc<PersistenceRuntimeHost>,
    task: Arc<ProviderTask>,
    spec: Value,
    artifact: String,
    input: Vec<u8>,
    kind: LaunchKind,
    timeout: Duration,
    gate: Option<StartGate>,
    exit_reports: Arc<Mutex<HashMap<String, RunExitReport>>>,
    owner: String,
    channel: Option<RunChannel>,
    /// The launch's workflow, and where its runner may read it from.
    workflow: runtara_artifact_store::Digest,
    workflows: Option<Arc<LaunchWorkflows>>,
    /// Immutable within-tenant permission set loaded from the instance row.
    permissions: Option<runtara_dsl::run_permissions::RunPermissions>,
}

fn lost_result(started: Instant) -> InvokeRunResult {
    InvokeRunResult {
        exit: InvokeExit::Failed(WorkflowErrorInfo {
            code: "NODE_LOST".into(),
            message: "the run was lost by its provider; it is recovered".into(),
            category: "transient".into(),
            severity: "error".into(),
            retryable: true,
            retry_after_ms: None,
            attributes: None,
            details: None,
        }),
        memory_peak_bytes: 0,
        duration: started.elapsed(),
        instance_waits: Vec::new(),
    }
}

async fn run_placed(placement: Placement, mut slot: SlotPermit) -> InvokeRunResult {
    let Placement {
        provider,
        launches,
        host,
        task,
        mut spec,
        artifact,
        input,
        kind,
        timeout,
        gate,
        exit_reports,
        owner,
        channel,
        workflow,
        workflows,
        permissions,
    } = placement;
    let started = Instant::now();
    let failed = |reason: String| InvokeRunResult {
        exit: InvokeExit::Trapped { reason },
        memory_peak_bytes: 0,
        duration: started.elapsed(),
        instance_waits: Vec::new(),
    };
    // Bound to the root lease the lifecycle bound; nothing else may name it.
    let Some(binding) = host.workflow_api_binding() else {
        return failed("the run has no root lease to bind its workflow API".into());
    };
    let info = RunInfo {
        instance_id: binding.instance_id.clone(),
        tenant_id: binding.tenant_id.clone(),
        workflow_id: None,
        version: None,
        attempt: None,
        launch_kind: match kind {
            LaunchKind::Start => "start",
            LaunchKind::Wake => "wake",
            LaunchKind::Resume => "resume",
        }
        .into(),
        debug: false,
        dry_run: false,
        deadline_ms: None,
        api_version: runtara_workflow_api::api_version(),
        capability_id: None,
    };
    let shorten = {
        let task = task.clone();
        Arc::new(move |after: Duration| {
            let at = tokio::time::Instant::now() + after;
            let mut abort_at = task.abort_at.lock().unwrap_or_else(|e| e.into_inner());
            if abort_at.is_none_or(|current| at < current) {
                *abort_at = Some(at);
            }
        })
    };
    let runtime: Arc<dyn RuntimeHost> = host.clone();
    if let Err(error) = launches.begin_with_permissions(
        binding.clone(),
        info,
        input,
        Arc::downgrade(&runtime),
        WorkflowApiControls::remote(shorten),
        permissions,
    ) {
        return failed(error);
    }
    let Some(channel) = channel else {
        let _ = launches.finish(&binding.launch_id);
        return failed("the runner has no run channel for the workflow API".into());
    };
    if let Err(error) = channel.attach(&mut spec, &launches, &binding) {
        let _ = launches.finish(&binding.launch_id);
        return failed(error);
    }
    // Readable by this launch's runner from before it is placed until the
    // launch is over.
    let _served = workflows.map(|workflows| workflows.serve(&binding.launch_id, workflow));
    // Placed while its durable start is confirmed: the run starts meanwhile,
    // and its first call waits at the run channel's start gate.
    let run = match provider.place(spec, &artifact, &binding).await {
        Ok(run) => run,
        Err(error) => {
            // Refused for now (no room): not run here, so recovered later.
            let _ = launches.finish(&binding.launch_id);
            exit_reports
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    owner,
                    RunExitReport::Lost {
                        reason: format!("{} refused the run: {error}", provider.name()),
                    },
                );
            // Nothing will confirm this start: its monitor reads the report
            // above now, instead of failing the run at the gate's deadline.
            if let Some(gate) = &gate {
                gate.decline();
            }
            return lost_result(started);
        }
    };
    *task.run.lock().unwrap_or_else(|e| e.into_inner()) = Some(run.clone());
    if let Some(gate) = gate {
        let outcome = gate.wait_and_confirm().await;
        if !matches!(outcome, StartGateOutcome::Opened) {
            launches.refuse_start(&binding.launch_id);
            provider.stop(&run).await;
            let _ = launches.finish(&binding.launch_id);
            return failed(format!(
                "start gate did not confirm before launch: {outcome:?}"
            ));
        }
    }
    launches.open_start(&binding.launch_id);
    // Placed and started: the slot bounds placements, not running runs.
    slot.give_back();
    eprintln!(
        "{} runner: launch {} of {} as run {run}",
        provider.name(),
        binding.launch_id,
        binding.instance_id
    );
    let deadline = tokio::time::Instant::now() + timeout;
    let mut stopping: Option<RemoteGuestExit> = None;
    let ended = loop {
        // Its outcome ends the run, whatever its provider reports later.
        if stopping.is_none() && launches.posted(&binding.launch_id) {
            break RemoteGuestExit::Returned;
        }
        let end = tokio::select! {
            end = provider.ended(&run, WAIT) => end,
            _ = launches.outcome_posted(&binding.launch_id), if stopping.is_none() => None,
        };
        match end {
            Some(ProviderEnd::Lost(why)) if stopping.is_none() => {
                let _ = launches.finish(&binding.launch_id);
                eprintln!(
                    "{} runner: launch {} of {} {why}",
                    provider.name(),
                    binding.launch_id,
                    binding.instance_id
                );
                exit_reports
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(
                        owner,
                        RunExitReport::Lost {
                            reason: format!("{} run {run} {why}", provider.name()),
                        },
                    );
                return lost_result(started);
            }
            Some(end) => {
                break match (end, stopping.take()) {
                    (_, Some(reason)) => reason,
                    (ProviderEnd::Failed(reason), None) => RemoteGuestExit::Trapped(reason),
                    // What it posted decides; a non-zero code with nothing
                    // posted says it trapped.
                    (ProviderEnd::Exited(code), None) if code != 0 => {
                        RemoteGuestExit::ExitedWith(code as i32)
                    }
                    (ProviderEnd::Exited(_), None) => RemoteGuestExit::Returned,
                    (ProviderEnd::Lost(why), None) => RemoteGuestExit::Trapped(why),
                };
            }
            None => {}
        }
        if stopping.is_none() {
            let now = tokio::time::Instant::now();
            let aborting = task
                .abort_at
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some_and(|at| now >= at);
            let reason = if task.cancel.load(Ordering::SeqCst) {
                Some(RemoteGuestExit::Cancelled)
            } else if now >= deadline || aborting {
                Some(RemoteGuestExit::Timeout)
            } else {
                None
            };
            if let Some(reason) = reason {
                provider.stop(&run).await;
                stopping = Some(reason);
            }
        }
    };
    let result = remote_invoke_result(&launches, &binding.launch_id, ended, started.elapsed());
    publish_terminal(&host, &binding.instance_id, &result).await;
    result
}

/// Places one guest of `run.artifact` with `provider`, its workflow API
/// answered by `run.runtime`, and waits for it to end: a run's launch, with
/// none of a run's own bookkeeping around it (no lease, no exit report, no
/// terminal written). See [`Runner::run_hosted`].
async fn place_hosted(
    provider: Arc<dyn Provider>,
    launches: Arc<ApiLaunches>,
    channel: &RunChannel,
    workflows: &Arc<LaunchWorkflows>,
    mut spec: Value,
    run: HostedRun,
) -> InvokeRunResult {
    let started = Instant::now();
    let failed = |reason: String| InvokeRunResult {
        exit: InvokeExit::Trapped { reason },
        memory_peak_bytes: 0,
        duration: started.elapsed(),
        instance_waits: Vec::new(),
    };
    let binding = Binding {
        tenant_id: run.tenant_id.clone(),
        instance_id: run.instance_id.clone(),
        launch_id: format!("hosted-{}", uuid::Uuid::new_v4().simple()),
        root_lease_epoch: 0,
    };
    let info = RunInfo {
        instance_id: binding.instance_id.clone(),
        tenant_id: binding.tenant_id.clone(),
        workflow_id: None,
        version: None,
        attempt: None,
        launch_kind: run.launch_kind.clone(),
        debug: false,
        dry_run: false,
        deadline_ms: None,
        api_version: runtara_workflow_api::api_version(),
        capability_id: None,
    };
    if let Err(error) = launches.begin_with_permissions(
        binding.clone(),
        info,
        run.input,
        Arc::downgrade(&run.runtime),
        WorkflowApiControls::remote(Arc::new(|_| {})),
        run.permissions,
    ) {
        return failed(error);
    }
    if let Err(error) = channel.attach(&mut spec, &launches, &binding) {
        let _ = launches.finish(&binding.launch_id);
        return failed(error);
    }
    let _served = workflows.serve(&binding.launch_id, run.artifact.clone());
    let patient_until = tokio::time::Instant::now() + PLACE_PATIENCE;
    while provider.none_here_for(&binding.tenant_id) && tokio::time::Instant::now() < patient_until
    {
        tokio::time::sleep(WAIT).await;
    }
    let placed = match provider.place(spec, run.artifact.as_str(), &binding).await {
        Ok(placed) => placed,
        Err(error) => {
            let _ = launches.finish(&binding.launch_id);
            return failed(format!("{} refused the run: {error}", provider.name()));
        }
    };
    launches.open_start(&binding.launch_id);
    let deadline = tokio::time::Instant::now() + run.timeout;
    let mut stopping: Option<RemoteGuestExit> = None;
    let ended = loop {
        if stopping.is_none() && launches.posted(&binding.launch_id) {
            break RemoteGuestExit::Returned;
        }
        let end = tokio::select! {
            end = provider.ended(&placed, WAIT) => end,
            _ = launches.outcome_posted(&binding.launch_id), if stopping.is_none() => None,
        };
        if let Some(end) = end {
            break match (end, stopping.take()) {
                (_, Some(reason)) => reason,
                (ProviderEnd::Failed(reason) | ProviderEnd::Lost(reason), None) => {
                    RemoteGuestExit::Trapped(reason)
                }
                (ProviderEnd::Exited(code), None) if code != 0 => {
                    RemoteGuestExit::ExitedWith(code as i32)
                }
                (ProviderEnd::Exited(_), None) => RemoteGuestExit::Returned,
            };
        }
        if stopping.is_none() && tokio::time::Instant::now() >= deadline {
            provider.stop(&placed).await;
            stopping = Some(RemoteGuestExit::Timeout);
        }
    };
    remote_invoke_result(&launches, &binding.launch_id, ended, started.elapsed())
}

/// The tenant a provider keeps the compiler under. The compiler is the
/// platform's and the same for every tenant, so what a provider makes of it
/// (an executor's machine code) is made once, not once for each tenant.
/// Each compile is still a guest of its own.
pub const COMPILER_TENANT: &str = "runtara-compiler";

/// The tenant a provider keeps connection hooks under: a hook is the
/// release's, the same for every tenant, so what a provider makes of it is
/// made once. Each run of one is still a guest of its own, for its tenant.
pub const HOOKS_TENANT: &str = "runtara-connection-hooks";

/// How long past its lifetime a hook is waited for before it is given up.
const HOOK_GRACE: Duration = Duration::from_secs(5);

/// How long a workflow offered for prewarm may be fetched.
const PREWARM_SERVED_FOR: Duration = Duration::from_secs(120);

/// How long past its lifetime a compiler is waited for before it is given up.
const COMPILE_GRACE: Duration = Duration::from_secs(30);
/// How long past its lifetime an upgrade check replay is waited for.
const SHADOW_GRACE: Duration = Duration::from_secs(5);
/// How long a guest that is not a run waits for somewhere to be placed
/// before it fails: a server that just started has no executor until the
/// first one says it is here, moments later. It is placed nowhere else
/// meanwhile.
const PLACE_PATIENCE: Duration = Duration::from_secs(10);

/// A guest that is not a run, placed with `provider`: what it ended with.
struct Placed {
    posted: Option<runtara_workflow_api::PostedOutcome>,
    made: Option<Vec<u8>>,
}

/// How placing or running a non-run guest failed.
enum PlaceGuestError {
    /// The guest process exited without posting an outcome (e.g. trapped on a
    /// refused shadow call).
    Exited(String),
    /// Placement, runner/executor transport, or timeout failed.
    Infrastructure(String),
}

impl PlaceGuestError {
    fn into_message(self) -> String {
        match self {
            Self::Exited(msg) | Self::Infrastructure(msg) => msg,
        }
    }
}

/// Ensures that dropping a [`place_guest`] future (e.g. on client disconnect
/// or upstream timeout) always tears down the launch slot / bearer credential
/// and stops any placed guest process on the provider.
struct GuestGuard {
    provider: Arc<dyn Provider>,
    launches: Arc<ApiLaunches>,
    launch: String,
    run: Option<String>,
    finished: bool,
}

impl GuestGuard {
    fn finish(mut self) -> (Option<Vec<u8>>, Option<runtara_workflow_api::PostedOutcome>) {
        self.finished = true;
        let made = self.launches.made(&self.launch);
        let posted = self.launches.finish(&self.launch);
        // If the guest posted its outcome before exiting, ask the provider to
        // stop it so a spinning guest cannot hold an executor slot until its
        // lifetime expires.
        if let Some(run) = self.run.take()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let provider = Arc::clone(&self.provider);
            handle.spawn(async move {
                provider.stop(&run).await;
            });
        }
        (made, posted)
    }
}

impl Drop for GuestGuard {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.launches.finish(&self.launch);
            if let Some(run) = self.run.take()
                && let Ok(handle) = tokio::runtime::Handle::try_current()
            {
                let provider = Arc::clone(&self.provider);
                handle.spawn(async move {
                    provider.stop(&run).await;
                });
            }
        }
    }
}

/// Places a guest that is not a run with `provider` and waits for what it
/// posts. `begin` starts serving its launch; `kept_under` is the tenant its
/// provider keeps the artifact for.
#[allow(clippy::too_many_arguments)]
async fn place_guest(
    provider: Arc<dyn Provider>,
    launches: Arc<ApiLaunches>,
    channel: &RunChannel,
    workflows: &Arc<LaunchWorkflows>,
    mut spec: Value,
    binding: Binding,
    artifact: runtara_artifact_store::Digest,
    kept_under: &str,
    timeout: Duration,
    grace: Duration,
    what: &str,
) -> std::result::Result<Placed, PlaceGuestError> {
    let launch = binding.launch_id.clone();
    let mut guard = GuestGuard {
        provider: Arc::clone(&provider),
        launches: Arc::clone(&launches),
        launch: launch.clone(),
        run: None,
        finished: false,
    };
    // Whatever happens from here (including cancellation/drop), the launch is
    // no longer served afterwards and any placed guest is stopped.
    let ended = async {
        channel
            .attach(&mut spec, &launches, &binding)
            .map_err(PlaceGuestError::Infrastructure)?;
        // Its runner may fetch this artifact, and no other, from before it
        // is placed until it is over.
        let _served = workflows.serve(&launch, artifact.clone());
        let patient_until = tokio::time::Instant::now() + PLACE_PATIENCE;
        while provider.none_here_for(&binding.tenant_id)
            && tokio::time::Instant::now() < patient_until
        {
            tokio::time::sleep(WAIT).await;
        }
        let run = provider
            .place_kept(spec, artifact.as_str(), &binding, kept_under)
            .await
            .map_err(|error| {
                PlaceGuestError::Infrastructure(format!(
                    "{} did not take {what}: {error}",
                    provider.name()
                ))
            })?;
        guard.run = Some(run.clone());
        launches.open_start(&launch);
        let deadline = tokio::time::Instant::now() + timeout + grace;
        loop {
            if launches.posted(&launch) {
                return Ok(());
            }
            let end = tokio::select! {
                end = provider.ended(&run, WAIT) => end,
                _ = launches.outcome_posted(&launch) => None,
            };
            if launches.posted(&launch) {
                return Ok(());
            }
            if let Some(end) = end {
                guard.run = None;
                return Err(match end {
                    ProviderEnd::Exited(code) => {
                        PlaceGuestError::Exited(format!("{what} ended with {code} and no outcome"))
                    }
                    ProviderEnd::Failed(why) => {
                        PlaceGuestError::Infrastructure(format!("{what} was not run: {why}"))
                    }
                    ProviderEnd::Lost(why) => {
                        PlaceGuestError::Infrastructure(format!("{what} was lost: {why}"))
                    }
                });
            }
            if tokio::time::Instant::now() >= deadline {
                provider.stop(&run).await;
                guard.run = None;
                return Err(PlaceGuestError::Infrastructure(format!(
                    "{what} ran past its time"
                )));
            }
        }
    }
    .await;
    let (made, posted) = guard.finish();
    ended?;
    Ok(Placed { posted, made })
}

/// Places one compile with `provider` and waits for what its compiler
/// answers. The launch is served the compile's request, the components it
/// names and its outcome, and nothing else of the workflow API
/// ([`ApiLaunches::begin_compile`]).
async fn place_compile(
    provider: Arc<dyn Provider>,
    launches: Arc<ApiLaunches>,
    channel: &RunChannel,
    workflows: &Arc<LaunchWorkflows>,
    spec: Value,
    compile: CompileElsewhere,
) -> std::result::Result<CompiledElsewhere, String> {
    let binding = Binding {
        tenant_id: compile.tenant_id,
        instance_id: String::new(),
        launch_id: format!("compile-{}", uuid::Uuid::new_v4().simple()),
        root_lease_epoch: 0,
    };
    launches.begin_compile(binding.clone(), compile.request, compile.components)?;
    let placed = place_guest(
        provider,
        launches,
        channel,
        workflows,
        spec,
        binding,
        compile.compiler,
        COMPILER_TENANT,
        compile.timeout,
        COMPILE_GRACE,
        "the compile",
    )
    .await
    .map_err(PlaceGuestError::into_message)?;
    match placed.posted {
        Some(runtara_workflow_api::PostedOutcome::Completed(outcome)) => Ok(CompiledElsewhere {
            outcome,
            made: placed.made,
        }),
        Some(runtara_workflow_api::PostedOutcome::Failed(error)) => Err(format!(
            "the compiler failed: {} ({})",
            error.message, error.code
        )),
        Some(runtara_workflow_api::PostedOutcome::Suspended(_)) | None => {
            Err("the compiler posted no outcome".to_owned())
        }
    }
}

/// Places a connection type's hook with `provider` and waits for what it
/// posts: its outcome, or why it ended without one.
async fn place_connection_hook(
    provider: Arc<dyn Provider>,
    launches: Arc<ApiLaunches>,
    channel: &RunChannel,
    workflows: &Arc<LaunchWorkflows>,
    spec: Value,
    hook: ConnectionHookElsewhere,
) -> std::result::Result<Vec<u8>, String> {
    let binding = Binding {
        tenant_id: hook.tenant_id,
        instance_id: String::new(),
        launch_id: format!("conn-hook-{}", uuid::Uuid::new_v4().simple()),
        root_lease_epoch: 0,
    };
    launches.begin_connection_hook(binding.clone(), hook.input, hook.http, hook.max_requests)?;
    let placed = place_guest(
        provider,
        launches,
        channel,
        workflows,
        spec,
        binding,
        hook.component,
        HOOKS_TENANT,
        hook.timeout,
        HOOK_GRACE,
        "the connection hook",
    )
    .await
    .map_err(PlaceGuestError::into_message)?;
    match placed.posted {
        Some(runtara_workflow_api::PostedOutcome::Completed(outcome)) => Ok(outcome),
        Some(runtara_workflow_api::PostedOutcome::Failed(error)) => Err(format!(
            "the connection hook failed: {} ({})",
            error.message, error.code
        )),
        Some(runtara_workflow_api::PostedOutcome::Suspended(_)) | None => {
            Err("the connection hook posted no outcome".to_owned())
        }
    }
}

/// A tenant's warm compiler: one compiler guest, placed as the tenant,
/// that takes the tenant's compiles one after another
/// ([`ApiLaunches::begin_compile_worker`]), so a compile waits for neither a
/// guest to start nor the components it has already fetched. A compile it
/// cannot take (it did not start, or ended first) is placed as a compiler
/// of its own, as without it.
pub struct WarmCompilers {
    settings: WarmSettings,
    workers: Mutex<HashMap<String, WarmWorker>>,
}

/// How warm compilers live.
#[derive(Clone, Debug)]
pub struct WarmSettings {
    /// The longest a warm compiler lives.
    pub lifetime: Duration,
    /// How long it waits for a compile before it ends.
    pub idle: Duration,
    /// Whether it hands its component back deflated: for a slow link
    /// between where it runs and this process.
    pub deflate: bool,
}

impl Default for WarmSettings {
    fn default() -> Self {
        Self {
            lifetime: Duration::from_secs(15 * 60),
            idle: Duration::from_secs(5 * 60),
            deflate: false,
        }
    }
}

/// How long before its lifetime runs out a warm compiler stops taking
/// compiles, so the one it is making ends first.
const WARM_LAST_CALL: Duration = Duration::from_secs(90);
/// A warm compiler with less than this left before its last call is
/// replaced by the next compile.
const WARM_REPLACE: Duration = Duration::from_secs(30);

#[derive(Clone)]
struct WarmWorker {
    run: String,
    /// The compiler it runs: it takes only compiles by that one.
    compiler: runtara_artifact_store::Digest,
    last_call: tokio::time::Instant,
    alive: Arc<AtomicBool>,
}

/// What a warm compiler is placed with.
struct WarmPlacement<'a> {
    provider: &'a Arc<dyn Provider>,
    launches: &'a Arc<ApiLaunches>,
    channel: &'a RunChannel,
    workflows: &'a Arc<LaunchWorkflows>,
}

impl WarmCompilers {
    /// Warm compilers that live as `settings` says, none started yet.
    pub fn new(settings: WarmSettings) -> Self {
        Self {
            settings,
            workers: Mutex::default(),
        }
    }

    /// Makes `compile` on its tenant's warm compiler, started if it has none
    /// taking compiles for a while yet: `None` when none could take it.
    async fn compile(
        &self,
        on: &WarmPlacement<'_>,
        compile: &CompileElsewhere,
    ) -> Option<std::result::Result<CompiledElsewhere, String>> {
        if !compile.warm {
            return None;
        }
        let tenant = &compile.tenant_id;
        let worker = match self.worker_for(on, compile).await {
            Ok(worker) => worker,
            Err(error) => {
                tracing::warn!(tenant, %error, "no warm compiler; the compile is placed on its own");
                return None;
            }
        };
        let (id, mut result) =
            on.launches
                .submit_compile(tenant, compile.request.clone(), compile.components.clone());
        let deadline = tokio::time::Instant::now() + compile.timeout;
        let ended = loop {
            tokio::select! {
                ended = &mut result => break ended,
                _ = tokio::time::sleep(WAIT) => {
                    if tokio::time::Instant::now() >= deadline {
                        on.launches.cancel_compile(&id);
                        // A compile past its deadline holds its worker: it goes.
                        on.provider.stop(&worker.run).await;
                        return Some(Err(format!(
                            "the compile did not end within {}s",
                            compile.timeout.as_secs()
                        )));
                    }
                    if !worker.alive.load(Ordering::Acquire) {
                        on.launches.cancel_compile(&id);
                        return None;
                    }
                }
            }
        };
        let ended = ended.ok()?;
        Some(Ok(CompiledElsewhere {
            outcome: ended.outcome,
            made: ended.made,
        }))
    }

    async fn worker_for(
        &self,
        on: &WarmPlacement<'_>,
        compile: &CompileElsewhere,
    ) -> std::result::Result<WarmWorker, String> {
        let tenant = &compile.tenant_id;
        let now = tokio::time::Instant::now();
        if let Some(worker) = self
            .workers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(tenant)
            && worker.alive.load(Ordering::Acquire)
            && worker.compiler == compile.compiler
            && worker.last_call > now + WARM_REPLACE
        {
            return Ok(worker.clone());
        }
        let settings = &self.settings;
        let mut spec = on
            .provider
            .guest_spec(compile.memory_bytes, settings.lifetime)
            .ok_or("its provider places no compiler")?;
        let launch = uuid::Uuid::new_v4().simple().to_string();
        let binding = Binding {
            tenant_id: tenant.clone(),
            instance_id: format!("compile-worker-{launch}"),
            launch_id: launch.clone(),
            root_lease_epoch: 0,
        };
        let last_call = now + settings.lifetime.saturating_sub(WARM_LAST_CALL);
        let until_unix_ms = (std::time::SystemTime::now()
            + settings.lifetime.saturating_sub(WARM_LAST_CALL))
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64);
        let worker_settings = json!({"worker": {
            "idle_ms": settings.idle.as_millis() as u64,
            "deflate": settings.deflate,
            // The host rebuilds a splice from the components it serves.
            "splice": true,
            "together": true,
            "until_unix_ms": until_unix_ms,
        }});
        on.launches
            .begin_compile_worker(binding.clone(), worker_settings.to_string().into_bytes())?;
        let placed = async {
            on.channel.attach(&mut spec, on.launches, &binding)?;
            let served = on.workflows.serve(&launch, compile.compiler.clone());
            let run = on
                .provider
                .place_kept(spec, compile.compiler.as_str(), &binding, COMPILER_TENANT)
                .await
                .map_err(|error| {
                    format!(
                        "{} did not take the warm compiler: {error}",
                        on.provider.name()
                    )
                })?;
            on.launches.open_start(&launch);
            Ok::<_, String>((run, served))
        }
        .await;
        let (run, served) = match placed {
            Ok(placed) => placed,
            Err(error) => {
                on.launches.finish(&launch);
                return Err(error);
            }
        };
        tracing::info!(tenant, %run, "a warm compiler takes the tenant's compiles");
        let worker = WarmWorker {
            run: run.clone(),
            compiler: compile.compiler.clone(),
            last_call,
            alive: Arc::new(AtomicBool::new(true)),
        };
        self.workers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(tenant.clone(), worker.clone());
        // Its launch is served until its run ends, then forgotten.
        let (provider, launches, alive) = (
            on.provider.clone(),
            on.launches.clone(),
            worker.alive.clone(),
        );
        tokio::spawn(async move {
            let _served = served;
            while provider.ended(&run, WAIT).await.is_none() {}
            alive.store(false, Ordering::Release);
            launches.finish(&launch);
        });
        Ok(worker)
    }
}

/// Places one test of an agent's capability with `provider`: a standalone
/// launch with no run behind it, given what a test call is given
/// ([`ApiLaunches::begin_test`]). The artifact is the tenant's own, and is
/// kept for that tenant.
async fn place_test(
    provider: Arc<dyn Provider>,
    launches: Arc<ApiLaunches>,
    channel: &RunChannel,
    workflows: &Arc<LaunchWorkflows>,
    spec: Value,
    test: TestElsewhere,
) -> std::result::Result<TestedElsewhere, String> {
    use runtara_component_host::api_launches::StandaloneControl;
    let binding = Binding {
        tenant_id: test.tenant_id.clone(),
        instance_id: String::new(),
        launch_id: format!("test-{}", uuid::Uuid::new_v4().simple()),
        root_lease_epoch: 0,
    };
    let control = if test.acts_for_tenant {
        StandaloneControl::Tenant
    } else {
        StandaloneControl::Denied
    };
    if let Some(setup) = test.dry_run {
        return place_dry_run(
            provider,
            launches,
            channel,
            workflows,
            spec,
            binding,
            setup,
            control,
            test.tenant_id,
            test.artifact,
            test.input,
            test.initial_state,
            test.timeout,
            test.permissions,
        )
        .await;
    }
    // The call's own runtime, for as long as the call lasts.
    let call_runtime = Arc::new(
        runtara_component_host::runtime_host::CallWithNoRun::for_ephemeral(
            test.initial_state,
            control,
        ),
    );
    let runtime: Arc<dyn RuntimeHost> = call_runtime.clone();
    launches.begin_test_with_permissions(
        binding.clone(),
        test.input,
        control,
        Arc::downgrade(&runtime),
        test.permissions,
    )?;
    let placed = place_guest(
        provider,
        launches,
        channel,
        workflows,
        spec,
        binding,
        test.artifact,
        &test.tenant_id,
        test.timeout,
        COMPILE_GRACE,
        "the test",
    )
    .await
    .map_err(PlaceGuestError::into_message)?;
    match placed.posted {
        Some(runtara_workflow_api::PostedOutcome::Completed(output)) => {
            Ok(TestedElsewhere::Completed {
                output,
                state: call_runtime.state_snapshot(),
                events: call_runtime.take_events(),
                dry_run_trace: Vec::new(),
            })
        }
        Some(runtara_workflow_api::PostedOutcome::Failed(error)) => Ok(TestedElsewhere::Failed {
            code: error.code,
            message: error.message,
            dry_run_trace: Vec::new(),
        }),
        Some(runtara_workflow_api::PostedOutcome::Suspended(_)) => Ok(TestedElsewhere::Failed {
            code: "TEST_SUSPENDED".into(),
            message: "the capability waits or sleeps, which a test call does not".into(),
            dry_run_trace: Vec::new(),
        }),
        None => Err("the test posted no outcome".to_owned()),
    }
}

/// Places a dry run with `provider`: a test launch whose runtime is a
/// [`runtara_component_host::dry_run::DryRunHost`], placed again after each
/// park until it completes or fails. Its guest is the artifact a run runs,
/// told it is a dry run (`dryRun` in `GET /v1/run`): it asks this host for
/// each agent call's answer (`POST /v1/dry-run/answer`), and its signals,
/// waits and clock are this host's like any run's. The mocks stay here,
/// answering over the workflow API; randomness is real.
#[allow(clippy::too_many_arguments)]
async fn place_dry_run(
    provider: Arc<dyn Provider>,
    launches: Arc<ApiLaunches>,
    channel: &RunChannel,
    workflows: &Arc<LaunchWorkflows>,
    spec: Value,
    first_binding: Binding,
    setup: crate::runner::DryRunSetup,
    control: runtara_component_host::api_launches::StandaloneControl,
    tenant_id: String,
    artifact: runtara_artifact_store::Digest,
    input: Vec<u8>,
    initial_state: Option<serde_json::Map<String, Value>>,
    timeout: Duration,
    permissions: Option<runtara_dsl::run_permissions::RunPermissions>,
) -> std::result::Result<TestedElsewhere, String> {
    let host = Arc::new(runtara_component_host::dry_run::DryRunHost::new(
        setup,
        initial_state,
        control,
    ));
    let runtime: Arc<dyn RuntimeHost> = host.clone();
    let mut rounds = crate::runner::DryRunRounds::new(Arc::clone(&host));
    let mut binding = first_binding;
    loop {
        let spec = spec.clone();
        launches.begin_test_with_permissions(
            binding.clone(),
            input.clone(),
            control,
            Arc::downgrade(&runtime),
            permissions.clone(),
        )?;
        let placed = place_guest(
            provider.clone(),
            launches.clone(),
            channel,
            workflows,
            spec,
            binding,
            artifact.clone(),
            &tenant_id,
            timeout,
            COMPILE_GRACE,
            "the dry run",
        )
        .await
        .map_err(PlaceGuestError::into_message);
        let round = match placed {
            Ok(placed) => match placed.posted {
                Some(runtara_workflow_api::PostedOutcome::Completed(output)) => {
                    crate::runner::DryRunRound::Completed(output)
                }
                Some(runtara_workflow_api::PostedOutcome::Failed(error)) => {
                    crate::runner::DryRunRound::Failed {
                        code: error.code,
                        message: error.message,
                    }
                }
                Some(runtara_workflow_api::PostedOutcome::Suspended(suspension)) => {
                    crate::runner::DryRunRound::Parked {
                        deadlines: suspension
                            .wakes
                            .iter()
                            .filter_map(|wake| match wake {
                                runtara_workflow_api::Wake::At(ms) => Some(*ms),
                                _ => None,
                            })
                            .collect(),
                        waits_on_instances: suspension
                            .wakes
                            .iter()
                            .any(|wake| matches!(wake, runtara_workflow_api::Wake::Instances(_))),
                    }
                }
                None => crate::runner::DryRunRound::Failed {
                    code: "TRAPPED".into(),
                    message: "the dry run posted no outcome".into(),
                },
            },
            // A guest that trapped (a refused mock) posts nothing: the dry
            // run's own failure, if it has one, says why.
            Err(error) => crate::runner::DryRunRound::Failed {
                code: "TRAPPED".into(),
                message: error,
            },
        };
        if let Some(tested) = rounds.after(round) {
            return Ok(tested);
        }
        binding = Binding {
            tenant_id: tenant_id.clone(),
            instance_id: String::new(),
            launch_id: format!("test-{}", uuid::Uuid::new_v4().simple()),
            root_lease_epoch: 0,
        };
    }
}

/// Places one replay of an upgrade check with `provider`: a test launch
/// whose runtime is the check's [`crate::runner::ShadowHost`], placed once.
/// Its launch is served only the run's own calls (the host says it is a
/// check), and it ends where the replay parks, completes or fails.
async fn place_shadow(
    provider: Arc<dyn Provider>,
    launches: Arc<ApiLaunches>,
    channel: &RunChannel,
    workflows: &Arc<LaunchWorkflows>,
    spec: Value,
    run: crate::runner::ShadowRun,
) -> std::result::Result<crate::runner::ShadowEnd, String> {
    use crate::runner::ShadowEnd;
    let binding = Binding {
        tenant_id: run.tenant_id.clone(),
        instance_id: String::new(),
        launch_id: format!("check-{}", uuid::Uuid::new_v4().simple()),
        root_lease_epoch: 0,
    };
    let runtime: Arc<dyn RuntimeHost> = run.host.clone();
    launches.begin_test(
        binding.clone(),
        run.input,
        runtara_component_host::api_launches::StandaloneControl::Denied,
        Arc::downgrade(&runtime),
    )?;
    let placed = place_guest(
        provider,
        launches,
        channel,
        workflows,
        spec,
        binding,
        run.artifact,
        &run.tenant_id,
        run.timeout,
        SHADOW_GRACE,
        "the upgrade check",
    )
    .await;
    drop(runtime);
    match placed {
        Ok(placed) => Ok(match placed.posted {
            Some(runtara_workflow_api::PostedOutcome::Completed(output)) => {
                ShadowEnd::Completed(output)
            }
            Some(runtara_workflow_api::PostedOutcome::Failed(error)) => ShadowEnd::Failed {
                code: error.code,
                message: error.message,
            },
            Some(runtara_workflow_api::PostedOutcome::Suspended(suspension)) => {
                ShadowEnd::Parked(suspension.wakes)
            }
            None => ShadowEnd::Failed {
                code: "TRAPPED".into(),
                message: "the upgrade check posted no outcome".into(),
            },
        }),
        // A guest that trapped (a refused call) posts nothing: the check's
        // host says why.
        Err(PlaceGuestError::Exited(error)) => Ok(ShadowEnd::Failed {
            code: "TRAPPED".into(),
            message: error,
        }),
        // Runner/executor failure or timeout is an infrastructure error, not
        // a verdict that the workflow is incompatible.
        Err(PlaceGuestError::Infrastructure(error)) => Err(error),
    }
}

#[async_trait]
impl Runner for ProviderRunner {
    fn runner_type(&self) -> &'static str {
        self.provider.name()
    }

    async fn test_elsewhere(
        &self,
        test: TestElsewhere,
    ) -> Option<std::result::Result<TestedElsewhere, String>> {
        let spec = self.provider.guest_spec(test.memory_bytes, test.timeout)?;
        let (channel, workflows) = (self.run_channel.as_ref()?, self.workflows.as_ref()?);
        Some(
            place_test(
                self.provider.clone(),
                self.launches.clone(),
                channel,
                workflows,
                spec,
                test,
            )
            .await,
        )
    }

    async fn shadow_elsewhere(
        &self,
        run: crate::runner::ShadowRun,
    ) -> Option<std::result::Result<crate::runner::ShadowEnd, String>> {
        let spec = self.provider.guest_spec(run.memory_bytes, run.timeout)?;
        let (channel, workflows) = (self.run_channel.as_ref()?, self.workflows.as_ref()?);
        Some(
            place_shadow(
                self.provider.clone(),
                self.launches.clone(),
                channel,
                workflows,
                spec,
                run,
            )
            .await,
        )
    }

    async fn run_hosted(&self, run: HostedRun) -> Option<InvokeRunResult> {
        let spec = self.provider.guest_spec(run.memory_bytes, run.timeout)?;
        let (channel, workflows) = (self.run_channel.as_ref()?, self.workflows.as_ref()?);
        Some(
            place_hosted(
                self.provider.clone(),
                self.launches.clone(),
                channel,
                workflows,
                spec,
                run,
            )
            .await,
        )
    }

    async fn compile_elsewhere(
        &self,
        compile: CompileElsewhere,
    ) -> Option<std::result::Result<CompiledElsewhere, String>> {
        let spec = self
            .provider
            .guest_spec(compile.memory_bytes, compile.timeout)?;
        let (channel, workflows) = (self.run_channel.as_ref()?, self.workflows.as_ref()?);
        if let Some(warm) = &self.warm {
            let on = WarmPlacement {
                provider: &self.provider,
                launches: &self.launches,
                channel,
                workflows,
            };
            if let Some(made) = warm.compile(&on, &compile).await {
                return Some(made);
            }
        }
        Some(
            place_compile(
                self.provider.clone(),
                self.launches.clone(),
                channel,
                workflows,
                spec,
                compile,
            )
            .await,
        )
    }

    async fn connection_hook_elsewhere(
        &self,
        hook: ConnectionHookElsewhere,
    ) -> Option<std::result::Result<Vec<u8>, String>> {
        let spec = self.provider.guest_spec(hook.memory_bytes, hook.timeout)?;
        let (channel, workflows) = (self.run_channel.as_ref()?, self.workflows.as_ref()?);
        Some(
            place_connection_hook(
                self.provider.clone(),
                self.launches.clone(),
                channel,
                workflows,
                spec,
                hook,
            )
            .await,
        )
    }

    async fn prewarm(&self, tenant: &str, workflow: &runtara_artifact_store::Digest) {
        let (Some(channel), Some(workflows)) = (self.run_channel.as_ref(), self.workflows.as_ref())
        else {
            return;
        };
        let Ok(Some(component)) = self.artifacts.get(workflow).await else {
            return;
        };
        let artifact = match self.provider.stage(tenant, &component).await {
            Ok(artifact) => artifact,
            Err(error) => {
                tracing::debug!(tenant, %error, "a workflow was not staged to prewarm");
                return;
            }
        };
        // A launch that runs nothing: its credential fetches this workflow,
        // for as long as it is served, and opens nothing else that matters.
        let launch = format!("prewarm-{}", uuid::Uuid::new_v4().simple());
        let binding = Binding {
            tenant_id: tenant.to_owned(),
            instance_id: String::new(),
            launch_id: launch.clone(),
            root_lease_epoch: 0,
        };
        if self
            .launches
            .begin_compile(binding.clone(), Vec::new(), Default::default())
            .is_err()
        {
            return;
        }
        let mut spec = json!({});
        if channel.attach(&mut spec, &self.launches, &binding).is_err() {
            self.launches.finish(&launch);
            return;
        }
        let served = workflows.serve(&launch, workflow.clone());
        self.provider
            .prewarm(tenant, &artifact, spec["channel"].take())
            .await;
        let launches = self.launches.clone();
        tokio::spawn(async move {
            tokio::time::sleep(PREWARM_SERVED_FOR).await;
            drop(served);
            launches.finish(&launch);
        });
    }

    async fn try_launch_detached(&self, options: &LaunchOptions) -> Result<RunnerHandle> {
        // Placing a run nowhere would fail it as lost and spend one of its
        // restarts; it waits in the queue for an executor instead.
        if self.provider.none_here_for(&options.tenant_id) {
            return Err(RunnerError::NowhereToRun);
        }
        let permit: OwnedSemaphorePermit = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| RunnerError::CapacityUnavailable)?;
        let slot = SlotPermit {
            permit: Some(permit),
            released: self.released.clone(),
        };
        let Staged {
            artifact,
            component_bytes,
            ..
        } = self.staged(options).await?;
        let input = self.input(options).await?;
        let handle_id = format!("{}_{}", self.provider.name(), uuid::Uuid::new_v4().simple());
        let cancel = Arc::new(AtomicBool::new(false));
        let task = Arc::new(ProviderTask {
            cancel: cancel.clone(),
            run: Mutex::default(),
            abort_at: Mutex::default(),
            finished: AtomicBool::new(false),
            done: Notify::new(),
        });
        self.tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(handle_id.clone(), task.clone());
        let host = Arc::new(
            PersistenceRuntimeHost::new(
                self.handler_state.clone(),
                options.instance_id.clone(),
                false,
            )
            .with_launch_kind(match options.launch_kind {
                LaunchKind::Start => "start",
                LaunchKind::Wake => "wake",
                LaunchKind::Resume => "resume",
            })
            .with_workflow_api(self.launches.clone())
            .with_cancel_token(cancel.clone()),
        );
        let lifecycle = LaunchLifecycle {
            persistence: self.persistence.clone(),
            instance_id: options.instance_id.clone(),
            tenant_id: options.tenant_id.clone(),
            launch_id: options.launch_id.clone(),
            invocation_owner: handle_id.clone(),
            start_gate: options.start_gate.clone(),
            cancel,
            // Its workflow API binding is the root lease: never run without one.
            requires_root_lease: true,
            exit_reports: self.exit_reports.clone(),
        };
        let metrics = Arc::new(tokio::sync::Mutex::new(ContainerMetrics::default()));
        let spec = self.provider.spec(options, component_bytes);
        let placement = Placement {
            provider: self.provider.clone(),
            launches: self.launches.clone(),
            host: host.clone(),
            task: task.clone(),
            spec,
            artifact,
            input,
            kind: options.launch_kind,
            timeout: options.timeout,
            gate: options.start_gate.clone(),
            exit_reports: self.exit_reports.clone(),
            owner: handle_id.clone(),
            channel: self.run_channel.clone(),
            workflow: options.workflow_digest.clone(),
            workflows: self.workflows.clone(),
            permissions: options.permissions.clone(),
        };
        let (tasks, metrics_for_task, id) =
            (self.tasks.clone(), metrics.clone(), handle_id.clone());
        runtara_store_postgres::tenant_scope::spawn(async move {
            let ran =
                run_launch_lifecycle(lifecycle, host, move |_lease| run_placed(placement, slot))
                    .await;
            if let Some(run) = ran {
                metrics_for_task.lock().await.memory_peak_bytes = Some(run.memory_peak_bytes);
            }
            task.finished.store(true, Ordering::SeqCst);
            task.done.notify_waiters();
            tasks.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        });
        Ok(RunnerHandle {
            launch_id: options.launch_id.clone(),
            handle_id,
            instance_id: options.instance_id.clone(),
            tenant_id: options.tenant_id.clone(),
            started_at: chrono::Utc::now(),
            metrics: Some(metrics),
        })
    }

    async fn is_running(&self, handle: &RunnerHandle) -> bool {
        self.task(handle)
            .is_some_and(|task| !task.finished.load(Ordering::SeqCst))
    }

    async fn wait_for_exit(&self, handle: &RunnerHandle, poll_interval: Duration) {
        while let Some(task) = self.task(handle) {
            if task.finished.load(Ordering::SeqCst) {
                return;
            }
            tokio::select! {
                _ = task.done.notified() => {}
                _ = tokio::time::sleep(poll_interval.max(Duration::from_millis(200))) => {}
            }
        }
    }

    async fn stop(&self, handle: &RunnerHandle) -> Result<()> {
        if let Some(task) = self.task(handle) {
            task.cancel.store(true, Ordering::SeqCst);
            let run = task.run.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(run) = run {
                self.provider.stop(&run).await;
            }
        }
        Ok(())
    }

    async fn schedule_abort(
        &self,
        handle: &RunnerHandle,
        deadline: tokio::time::Instant,
    ) -> Result<bool> {
        let Some(task) = self.task(handle) else {
            return Ok(false);
        };
        let mut abort_at = task.abort_at.lock().unwrap_or_else(|e| e.into_inner());
        if abort_at.is_none_or(|current| deadline < current) {
            *abort_at = Some(deadline);
        }
        Ok(true)
    }

    async fn take_exit_report(&self, handle: &RunnerHandle) -> Option<RunExitReport> {
        self.exit_reports
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&handle.handle_id)
    }

    async fn collect_result(
        &self,
        handle: &RunnerHandle,
    ) -> (Option<Value>, Option<String>, ContainerMetrics) {
        let metrics = match &handle.metrics {
            Some(metrics) => metrics.lock().await.clone(),
            None => ContainerMetrics::default(),
        };
        (None, None, metrics)
    }

    fn nowhere_to_run(&self) -> bool {
        self.provider.none_here()
    }

    /// Runs being placed: what the dispatcher may start more of.
    fn occupancy(&self) -> Option<RunnerOccupancy> {
        Some(RunnerOccupancy {
            limit: self.limit as u64,
            held: (self.limit - self.slots.available_permits()) as u64,
        })
    }

    fn capacity_released(&self) -> Option<Arc<Notify>> {
        Some(self.released.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_run_channel_is_attached_with_a_fresh_credential_and_a_trace_id() {
        let launches = ApiLaunches::default();
        let binding = Binding {
            tenant_id: "t".into(),
            instance_id: "i".into(),
            launch_id: "fleet_launch.1".into(),
            root_lease_epoch: 4,
        };
        let channel = RunChannel {
            endpoint: "https://10.0.0.1:7444".into(),
            ca_pem: "ca".into(),
            pin: None,
            server_name: Some("control".into()),
        };
        let mut spec = json!({"mode":"command"});
        // Not serving: no credential.
        assert!(channel.attach(&mut spec, &launches, &binding).is_err());
        launches
            .begin_standalone(
                binding.clone(),
                runtara_component_host::api_launches::StandaloneControl::Denied,
            )
            .unwrap();
        channel.attach(&mut spec, &launches, &binding).unwrap();
        assert_eq!(spec["protocol"], 1);
        assert_eq!(spec["run"]["generation"], 4);
        assert_eq!(spec["run"]["trace_id"], "fleet-launch-1");
        assert!(
            spec["channel"]["credential"]
                .as_str()
                .is_some_and(|c| c.starts_with("rlc1_"))
        );
        assert_eq!(spec["channel"]["trust"]["server_name"], "control");
    }

    #[test]
    fn the_run_channel_reads_dynamic_ca_pem_on_each_attach() {
        let launches = ApiLaunches::default();
        let binding = Binding {
            tenant_id: "t".into(),
            instance_id: "i".into(),
            launch_id: "fleet_launch.dyn".into(),
            root_lease_epoch: 1,
        };
        launches
            .begin_standalone(
                binding.clone(),
                runtara_component_host::api_launches::StandaloneControl::Denied,
            )
            .unwrap();
        let current_ca = Arc::new(Mutex::new("ca-v1".to_owned()));
        let reader = Arc::clone(&current_ca);
        let channel = RunChannel {
            endpoint: "https://10.0.0.1:7444".into(),
            ca_pem: RunChannelCa::Dynamic(Arc::new(move || reader.lock().unwrap().clone())),
            pin: None,
            server_name: Some("control".into()),
        };

        let mut spec1 = json!({"mode": "command"});
        channel.attach(&mut spec1, &launches, &binding).unwrap();
        assert_eq!(spec1["channel"]["trust"]["ca_pem"], "ca-v1");

        *current_ca.lock().unwrap() = "ca-v2".to_owned();
        let mut spec2 = json!({"mode": "command"});
        channel.attach(&mut spec2, &launches, &binding).unwrap();
        assert_eq!(spec2["channel"]["trust"]["ca_pem"], "ca-v2");
    }

    #[tokio::test]
    async fn a_launch_reads_its_own_workflow_and_only_while_it_is_served() {
        use runtara_artifact_store::ArtifactStore;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(runtara_artifact_store::FilesystemArtifactStore::new(
            dir.path().to_path_buf(),
        ));
        let mine = store.put(b"mine").await.unwrap();
        let other = store.put(b"other").await.unwrap();
        let workflows = Arc::new(LaunchWorkflows::default());
        let _ = workflows
            .artifacts
            .set(store as Arc<dyn runtara_artifact_store::ArtifactStore>);

        let served = workflows.serve("launch-1", mine.clone());
        assert_eq!(
            workflows.get("launch-1", mine.as_str()).await.unwrap(),
            Some(b"mine".to_vec())
        );
        // Stored, but not this launch's.
        assert_eq!(
            workflows.get("launch-1", other.as_str()).await.unwrap(),
            None
        );
        assert_eq!(
            workflows.get("launch-2", mine.as_str()).await.unwrap(),
            None
        );
        drop(served);
        assert_eq!(
            workflows.get("launch-1", mine.as_str()).await.unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn dropping_guest_guard_finishes_launch_and_stops_run() {
        struct StubProvider {
            stopped: tokio::sync::Mutex<Vec<String>>,
        }
        #[async_trait]
        impl Provider for StubProvider {
            fn name(&self) -> &'static str {
                "stub"
            }
            fn spec(&self, _: &LaunchOptions, _: u64) -> Value {
                Value::Null
            }
            async fn stage(&self, _: &str, _: &[u8]) -> std::result::Result<String, String> {
                Ok("artifact".into())
            }
            async fn place(
                &self,
                _: Value,
                _: &str,
                _: &Binding,
            ) -> std::result::Result<String, String> {
                Ok("run-id-1".into())
            }
            async fn stop(&self, run: &str) {
                self.stopped.lock().await.push(run.to_owned());
            }
            async fn ended(&self, _: &str, _: Duration) -> Option<ProviderEnd> {
                None
            }
        }

        let provider = Arc::new(StubProvider {
            stopped: tokio::sync::Mutex::new(Vec::new()),
        });
        let launches = Arc::new(ApiLaunches::default());
        let binding = Binding {
            tenant_id: "tenant-a".into(),
            instance_id: String::new(),
            launch_id: "check-cancel-1".into(),
            root_lease_epoch: 0,
        };
        launches
            .begin_standalone(
                binding.clone(),
                runtara_component_host::api_launches::StandaloneControl::Denied,
            )
            .unwrap();
        assert_eq!(launches.serving(), 1);
        {
            let _guard = GuestGuard {
                provider: provider.clone(),
                launches: Arc::clone(&launches),
                launch: binding.launch_id.clone(),
                run: Some("run-id-1".into()),
                finished: false,
            };
        }
        // Launch slot is released synchronously on Drop.
        assert_eq!(launches.serving(), 0);
        // Spawned stop task stops the placed guest run.
        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(*provider.stopped.lock().await, vec!["run-id-1".to_owned()]);
    }
}

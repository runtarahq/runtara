// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Embedded (in-process) workflow runner.
//!
//! Executes composed workflow components through
//! `runtara-component-host::WorkflowExecutor` — env vars from
//! [`super::common::build_env`], output read from runtara-core persistence,
//! stderr in the per-run `stderr.log`. No process per instance: each run is
//! a tokio task with its own wasmtime `Store`.
//!
//! Semantics (vs the retired wasmtime-CLI process runner):
//! - Each accepted handoff has a distinct physical handle, even if queue
//!   recovery reuses its durable launch ID. A run dies with its owning process;
//!   a shared registry may also contain runs in other, still-live processes.
//! - `stop()` raises a cancel flag; the executor's epoch/watchdog rings end
//!   the run within ~one tick (100 ms).
//! - Memory metrics come from the store's resource limiter (exact guest
//!   linear-memory peak); CPU metrics are absent.

use runtara_core::domain::InstanceStatus as CoreInstanceStatus;

use crate::pipeline_metrics::{PipelineMetrics, PoolHold};
use async_trait::async_trait;
use serde_json::Value;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, Command};
use tokio::sync::{OwnedSemaphorePermit, TryAcquireError};
use tokio::time::timeout_at;
use tracing::{debug, error, info, warn};

use runtara_component_host::precompile::{
    PRECOMPILE_NONCE_BYTES, PRECOMPILE_WORKER_ARGUMENT, PrecompileRequest, PrecompileResponse,
    deserialize_trusted_precompiled_component, read_precompile_response_async,
    validate_precompile_response, write_precompile_request_async,
};
use runtara_component_host::{
    EngineConfig, PreparedWorkflow, WorkflowExecutor, WorkflowLimits, WorkflowRunSpec,
    WorkflowStartConfirmation, build_engine, spawn_epoch_ticker,
};
use runtara_core::persistence::{CompleteInstanceParams, Persistence};

use crate::config::{ProcessEnv, Vars, positive};

use super::common::{self, WorkflowRunnerConfig};
use super::traits::{
    CancelToken, ContainerMetrics, LaunchOptions, PreparationOccupancy, PreparedLaunch, Result,
    RunExitReport, Runner, RunnerError, RunnerHandle, RunnerOccupancy, StartGate, StartGateOutcome,
};

/// Mark a run `running`, clearing what a previous stop left behind.
///
/// Supplying a `started_at` is what makes the persistence layer also clear
/// `finished_at` and `termination_reason` — the remnants a drain stamps on a row
/// it force-stopped. Without it a relaunched instance executes as `running`
/// while still advertising the moment it stopped, so every duration derived from
/// that pair is wrong, and turns negative once anything moves `started_at` past
/// the stale finish.
///
/// The existing `started_at` is re-used rather than restamped, so a run that
/// suspends and wakes still reports when it first began.
async fn mark_running(persistence: &dyn Persistence, instance_id: &str) {
    // One statement: the COALESCE inside `mark_instance_running` carries the
    // original `started_at` forward, which this used to read the row to do.
    if let Err(e) = persistence
        .mark_instance_running(instance_id, chrono::Utc::now())
        .await
    {
        warn!(instance_id, error = %e, "Failed to mark invoke instance running");
    }
}

/// Per-launch bookkeeping for detached runs.
struct InstanceTask {
    cancel: CancelToken,
    abort_deadline: tokio::sync::watch::Sender<Option<tokio::time::Instant>>,
    finished: AtomicBool,
    done: tokio::sync::Notify,
}

impl InstanceTask {
    fn schedule_abort(&self, deadline: tokio::time::Instant) -> bool {
        if self.finished.load(Ordering::SeqCst) {
            return false;
        }
        self.abort_deadline.send_if_modified(|current| {
            if current.is_none_or(|earlier| deadline < earlier) {
                *current = Some(deadline);
                true
            } else {
                false
            }
        });
        true
    }

    fn spawn_abort_timer(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let deadline = self.abort_deadline.subscribe();
        let task = Arc::downgrade(self);
        runtara_store_postgres::tenant_scope::spawn(async move {
            if wait_for_abort_deadline(deadline).await
                && let Some(task) = task.upgrade()
                && !task.finished.load(Ordering::SeqCst)
            {
                task.cancel.store(true, Ordering::SeqCst);
            }
        })
    }
}

/// Wait independently of guest polling. Sender updates only shorten deadlines.
async fn wait_for_abort_deadline(
    mut deadline: tokio::sync::watch::Receiver<Option<tokio::time::Instant>>,
) -> bool {
    loop {
        let current = *deadline.borrow_and_update();
        if let Some(current) = current {
            tokio::select! {
                _ = tokio::time::sleep_until(current) => return true,
                changed = deadline.changed() => if changed.is_err() { return false; },
            }
        } else if deadline.changed().await.is_err() {
            return false;
        }
    }
}

/// Environment's bridge from the runner-owned in-memory gate to the
/// component-host pre-instantiation boundary.
///
/// It is deliberately invoked only after the host has built its Store/WASI
/// state, immediately before `instantiate_async`. A crash or pause in any
/// earlier runner work therefore leaves the durable gate marker intact for
/// queue recovery instead of advertising a guest that never began.
struct GateWorkflowStartConfirmation {
    gate: super::traits::StartGate,
}

#[async_trait]
impl WorkflowStartConfirmation for GateWorkflowStartConfirmation {
    async fn confirm_before_instantiate(&self) -> anyhow::Result<()> {
        match self.gate.wait_and_confirm().await {
            StartGateOutcome::Opened => Ok(()),
            StartGateOutcome::Cancelled => {
                anyhow::bail!("start gate was cancelled before guest instantiation")
            }
            StartGateOutcome::TimedOut => {
                anyhow::bail!("start gate timed out before guest instantiation")
            }
            StartGateOutcome::ConfirmationFailed => {
                anyhow::bail!("durable start gate confirmation failed before guest instantiation")
            }
        }
    }
}

mod root_lease;
pub use root_lease::RootLease;
mod run_state;
pub use run_state::PersistenceRunState;

// Keys identify physical executions, not reusable durable launch rows.
type TaskRegistry = Arc<Mutex<HashMap<String, Arc<InstanceTask>>>>;

/// Remove a detached task only when this generation still owns the registry
/// entry. A replacement can be installed while an old task is unwinding; an
/// unconditional remove would make the live replacement invisible to stop and
/// monitoring paths.
fn remove_task_if_current(registry: &TaskRegistry, handle_id: &str, task: &Arc<InstanceTask>) {
    let mut tasks = registry
        .lock()
        // This can run while a guest task is already unwinding. Recovering
        // the map is safer than turning a bookkeeping cleanup panic into an
        // abort that permanently leaks the visible runner handle.
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if tasks
        .get(handle_id)
        .is_some_and(|current| Arc::ptr_eq(current, task))
    {
        tasks.remove(handle_id);
    }
}

/// Guarantees that a detached task retires its visible handle even while it
/// unwinds from a panic or cancellation.
///
/// The run permit has its own RAII guard, but the task map is also a capacity
/// signal to monitors. Leaving it `finished = false` after a panic makes a
/// completed generation look permanently live until an unrelated cleanup.
struct TaskCompletionGuard {
    // Take/drop this before publishing completion, including an unpolled task.
    run_slot: Option<RunSlot>,
    abort_timer: Option<tokio::task::AbortHandle>,
    task: Arc<InstanceTask>,
    registry: TaskRegistry,
    handle_id: String,
}

impl Drop for TaskCompletionGuard {
    fn drop(&mut self) {
        if let Some(timer) = self.abort_timer.take() {
            timer.abort();
        }
        drop(self.run_slot.take());
        self.task.finished.store(true, Ordering::SeqCst);
        remove_task_if_current(&self.registry, &self.handle_id, &self.task);
        self.task.done.notify_waiters();
    }
}

/// In-process workflow runner backed by an embedded wasmtime engine.
pub struct EmbeddedWasmRunner {
    config: WorkflowRunnerConfig,
    /// Launches serving the workflow API (runs on the `wasi:cli/run` ABI).
    workflow_api: Arc<runtara_component_host::api_launches::ApiLaunches>,
    limits: WorkflowLimits,
    persistence: Arc<dyn Persistence>,
    /// Where launches' workflow artifacts are read from, by digest.
    artifacts: Arc<dyn runtara_artifact_store::ArtifactStore>,
    executor: Arc<WorkflowExecutor>,
    tasks: TaskRegistry,
    /// Exit facts a run's task left for its monitor, by handle id.
    exit_reports: Arc<Mutex<HashMap<String, RunExitReport>>>,
    /// Independently bounds filesystem, persisted-input, and component work
    /// performed before a guest consumes a live run permit.
    preparation_permits: Arc<tokio::sync::Semaphore>,
    /// The bound `preparation_permits` was built with.
    preparation_limit: usize,
    /// The killable compiler boundary used for durable preparation. It has a
    /// bounded replacement budget separate from the in-process prep permits:
    /// a child stuck in uninterruptible kernel I/O keeps its child slot while
    /// a fresh durable attempt can use the bounded spare capacity.
    precompiler: Arc<dyn ComponentPrecompiler>,
    /// Bounds how many guests execute at once, whatever asks for them.
    ///
    /// A launch spawns the run and returns, so the caller's own
    /// concurrency limit does not bound execution — it bounds how fast runs are
    /// *started*. Nothing else stops a fast producer stacking guests until the
    /// machine runs out of memory, and each live guest holds a wasmtime store.
    /// A serial caller used to hide this by never asking for more than one at a
    /// time; that is not a limit anything should rely on.
    run_permits: Arc<tokio::sync::Semaphore>,
    /// The bound `run_permits` was built with.
    ///
    /// A `Semaphore` reports what is *available*, never what it started with,
    /// so the total has to be kept alongside it to turn that into occupancy.
    run_limit: usize,
    metrics: Option<PipelineMetrics>,
    /// Shared handler state for per-run [`PersistenceRuntimeHost`]s — the
    /// native runtime interface for HostImport-composed artifacts.
    handler_state: Arc<runtara_core::instance_handlers::InstanceHandlerState>,
}

/// The permit and optional telemetry timer share a lifetime, including unwind.
struct RunSlot {
    _permit: tokio::sync::OwnedSemaphorePermit,
    _hold: Option<PoolHold>,
}

/// Preparation capacity remains held until the prepared token is consumed.
struct PreparationSlot {
    _permit: tokio::sync::OwnedSemaphorePermit,
    _hold: Option<PoolHold>,
}

/// Everything a verified pre-run phase hands to the short run-permit phase.
///
/// The opaque outer [`PreparedLaunch`] keeps this runner-specific state out of
/// the durable dispatcher. It owns the exact component returned by the child
/// compiler and releases preparation capacity before a live run permit is
/// requested.
struct EmbeddedPreparedLaunch {
    _preparation_slot: PreparationSlot,
    workflow: PreparedWorkflow,
    input: Vec<u8>,
}

/// A bounded child-process compiler for durable preparations.
///
/// All source-file reads, hashing, and Wasmtime compilation happen behind
/// this interface. The parent only receives a validated serialized component
/// over a private pipe and links it without a filesystem read.
#[async_trait]
trait ComponentPrecompiler: Send + Sync {
    /// Prepare the workflow at `wasm_path`, a local file holding the
    /// launch's workflow artifact.
    async fn prepare(
        &self,
        executor: &WorkflowExecutor,
        options: &LaunchOptions,
        wasm_path: &Path,
    ) -> Result<PreparedWorkflow>;

    /// Compile the workflow stdlib at `wasm_path` for `engine`: the stdlib
    /// linked workflows are served (see [`RunnerStdlibSource`]).
    async fn compile_stdlib(
        &self,
        engine: &Arc<runtara_component_host::stdlib_link::StdlibEngine>,
        wasm_path: &Path,
    ) -> Result<runtara_component_host::stdlib_link::StdlibComponent>;
}

/// Serves linked workflows the stdlib they pinned: from the artifact store,
/// where every component release keeps its stdlib by content digest, else
/// (hosts whose store holds no release, as in tests) from the components
/// directory when it holds that exact stdlib. Compiled behind the runner's
/// precompile boundary.
struct RunnerStdlibSource {
    artifacts: Arc<dyn runtara_artifact_store::ArtifactStore>,
    precompiler: Arc<dyn ComponentPrecompiler>,
}

#[async_trait]
impl runtara_component_host::stdlib_link::WorkflowStdlibSource for RunnerStdlibSource {
    async fn load(
        &self,
        engine: &Arc<runtara_component_host::stdlib_link::StdlibEngine>,
        sha256: &str,
    ) -> anyhow::Result<runtara_component_host::stdlib_link::StdlibComponent> {
        let digest = runtara_artifact_store::Digest::parse(sha256)
            .map_err(|error| anyhow::anyhow!("workflow stdlib digest {sha256}: {error}"))?;
        let stored = self
            .artifacts
            .local_path(&digest)
            .await
            .map_err(|error| anyhow::anyhow!("find workflow stdlib {sha256}: {error}"))?;
        let path = match stored {
            Some(path) => path,
            None => runtara_component_host::stdlib_link::components_dir_stdlib(sha256).map_err(
                |error| {
                    anyhow::anyhow!(
                        "workflow stdlib {sha256} is not in the artifact store ({error:#}); \
                         recompile the workflow"
                    )
                },
            )?,
        };
        // Keep the runner's error in the chain: a full preparation pool is a
        // reason to requeue the launch, not to fail it (see `link_error`).
        self.precompiler
            .compile_stdlib(engine, &path)
            .await
            .map_err(|error| {
                anyhow::Error::new(error).context(format!("compile workflow stdlib {sha256}"))
            })
    }
}

/// The runner error for a failure to link a precompiled workflow. Compiling the
/// workflow's pinned stdlib needs a precompile worker too; when every worker is
/// busy (many first launches on a cold cache) that is
/// [`RunnerError::PreparationCapacityUnavailable`], which the dispatcher
/// requeues, rather than a start failure that fails the run.
fn link_error(error: anyhow::Error) -> RunnerError {
    let capacity = error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<RunnerError>(),
            Some(RunnerError::PreparationCapacityUnavailable)
        )
    });
    if capacity {
        return RunnerError::PreparationCapacityUnavailable;
    }
    RunnerError::StartFailed(format!("link precompiled workflow: {error:#}"))
}

/// Production implementation of [`ComponentPrecompiler`].
///
/// The program is always the current server executable, which exposes the
/// hidden `--internal-precompile-component` command. Keeping both ends in the
/// same trusted binary is part of the provenance contract for Wasmtime's
/// unsafe serialized-component deserialization boundary.
struct ChildComponentPrecompiler {
    child_permits: Arc<tokio::sync::Semaphore>,
    metrics: Option<PipelineMetrics>,
    /// Child processes still being reaped after a preparation deadline.
    /// They hold a child permit until `wait()` completes, preventing a stuck
    /// mount from becoming an unbounded stream of replacement processes.
    retired_children: Arc<AtomicU64>,
}

impl ChildComponentPrecompiler {
    fn new(preparation_limit: usize) -> Self {
        // Keep one replacement generation available for each active prep
        // worker. A hard cap means permanently unkillable (for example D
        // state) children eventually apply backpressure instead of multiplying
        // forever, while a normal timeout can immediately make forward
        // progress without borrowing a guest run slot.
        let child_limit = max_concurrent_precompile_children(preparation_limit);
        let child_permits = Arc::new(tokio::sync::Semaphore::new(child_limit));
        let retired_children = Arc::new(AtomicU64::new(0));
        let metrics = PipelineMetrics::global().cloned();
        if let Some(metrics) = &metrics {
            metrics.observe_pool("precompile", &child_permits, child_limit);
            metrics.observe_reaping(&retired_children);
        }
        Self {
            child_permits,
            retired_children,
            metrics,
        }
    }

    fn worker_program(&self) -> Result<PathBuf> {
        std::env::current_exe().map_err(|error| {
            RunnerError::Other(format!(
                "could not resolve current server executable for internal component precompile worker: {error}"
            ))
        })
    }

    async fn exchange(
        &self,
        options: &LaunchOptions,
        wasm_path: &Path,
    ) -> Result<(PrecompileRequest, PrecompileResponse)> {
        let deadline = options
            .preparation_deadline
            .unwrap_or_else(|| tokio::time::Instant::now() + DEFAULT_PRECOMPILER_TIMEOUT);
        self.exchange_until(deadline, wasm_path).await
    }

    async fn exchange_until(
        &self,
        deadline: tokio::time::Instant,
        wasm_path: &Path,
    ) -> Result<(PrecompileRequest, PrecompileResponse)> {
        if deadline <= tokio::time::Instant::now() {
            return Err(RunnerError::PreparationTimedOut(
                "precompile worker reached its preparation deadline before launch".to_string(),
            ));
        }

        let child_permit = Arc::clone(&self.child_permits)
            .try_acquire_owned()
            .map_err(|error| match error {
                TryAcquireError::NoPermits => RunnerError::PreparationCapacityUnavailable,
                TryAcquireError::Closed => {
                    RunnerError::Other("precompile child semaphore closed".to_string())
                }
            })?;
        let hold = self
            .metrics
            .as_ref()
            .map(|metrics| metrics.hold("precompile"));
        let nonce = precompile_nonce()?;
        let request = PrecompileRequest::for_artifact(nonce, wasm_path).map_err(|error| {
            RunnerError::StartFailed(format!("build precompile request: {error:#}"))
        })?;
        let program = self.worker_program()?;
        let mut command = Command::new(&program);
        command
            .arg(PRECOMPILE_WORKER_ARGUMENT)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Protocol failures travel over bounded stdout frames. Do not
            // retain arbitrary child diagnostics in the parent process.
            .stderr(Stdio::null());
        let child = command.spawn().map_err(|error| {
            RunnerError::StartFailed(format!(
                "spawn precompile worker {}: {error}",
                program.display()
            ))
        })?;
        let mut child = ManagedPrecompileChild::new(
            child,
            child_permit,
            Arc::clone(&self.retired_children),
            hold,
        );

        let exchange = async {
            let stdin = child.child_mut().stdin.take().ok_or_else(|| {
                RunnerError::StartFailed("precompile worker did not expose stdin".to_string())
            })?;
            let stdout = child.child_mut().stdout.take().ok_or_else(|| {
                RunnerError::StartFailed("precompile worker did not expose stdout".to_string())
            })?;
            let mut stdin = stdin;
            let mut stdout = stdout;
            write_precompile_request_async(&mut stdin, &request)
                .await
                .map_err(|error| {
                    RunnerError::StartFailed(format!("write precompile request: {error:#}"))
                })?;
            stdin.shutdown().await.map_err(|error| {
                RunnerError::StartFailed(format!("close precompile request pipe: {error}"))
            })?;
            let response = read_precompile_response_async(&mut stdout)
                .await
                .map_err(|error| {
                    RunnerError::StartFailed(format!("read precompile response: {error:#}"))
                })?;
            let status = child.child_mut().wait().await.map_err(|error| {
                RunnerError::StartFailed(format!("wait for precompile worker: {error}"))
            })?;
            Ok::<_, RunnerError>((response, status))
        };

        match timeout_at(deadline, exchange).await {
            Ok(Ok((response, status))) => {
                child.disarm();
                if !status.success() {
                    // A valid child failure is framed before it exits nonzero;
                    // preserve that bounded diagnostic rather than reducing it
                    // to a platform-specific exit status.
                    return Err(match validate_precompile_response(&request, &response) {
                        Err(error) => map_precompile_error(wasm_path, error),
                        Ok(_) => RunnerError::StartFailed(format!(
                            "precompile worker exited with unexpected status {status}"
                        )),
                    });
                }
                Ok((request, response))
            }
            Ok(Err(error)) => {
                child.kill_and_reap("precompile worker protocol failure");
                Err(error)
            }
            Err(_) => {
                child.kill_and_reap("precompile worker preparation deadline elapsed");
                Err(RunnerError::PreparationTimedOut(
                    "component precompile worker exceeded the preparation deadline".to_string(),
                ))
            }
        }
    }
}

#[async_trait]
impl ComponentPrecompiler for ChildComponentPrecompiler {
    async fn prepare(
        &self,
        executor: &WorkflowExecutor,
        options: &LaunchOptions,
        wasm_path: &Path,
    ) -> Result<PreparedWorkflow> {
        // A prepared artifact for this exact image may already be linked in
        // this process. Reusing it skips a process spawn and a full component
        // compile that are otherwise paid on every launch of the same
        // workflow. The cache still hands back the digest recorded when the
        // artifact was verified, so the checksum fence below runs unchanged.
        if let Some((cached, source_digest)) = executor.cached_prepared(wasm_path).await {
            validate_expected_workflow_checksum(options, source_digest)?;
            return Ok(cached);
        }

        let (request, response) = self.exchange(options, wasm_path).await?;
        let source_digest = validate_precompile_response(&request, &response)
            .map_err(|error| map_precompile_error(wasm_path, error))?
            .source_digest();
        validate_expected_workflow_checksum(options, source_digest)?;
        // SAFETY: `response` was read from the private stdout pipe of the
        // exact worker command spawned above; that command's internal mode is
        // the component-host protocol writer. The protocol validation checks
        // its nonce, digest, and engine fingerprint before Wasmtime sees it.
        let component = unsafe {
            deserialize_trusted_precompiled_component(executor.engine(), &request, &response)
        }
        .map_err(|error| map_precompile_error(wasm_path, error))?;
        let workflow = executor
            .prepare_precompiled(component)
            .await
            .map_err(link_error)?;
        executor
            .cache_prepared(wasm_path, source_digest, &workflow)
            .await;
        Ok(workflow)
    }

    async fn compile_stdlib(
        &self,
        engine: &Arc<runtara_component_host::stdlib_link::StdlibEngine>,
        wasm_path: &Path,
    ) -> Result<runtara_component_host::stdlib_link::StdlibComponent> {
        let deadline = tokio::time::Instant::now() + DEFAULT_PRECOMPILER_TIMEOUT;
        let (request, response) = self.exchange_until(deadline, wasm_path).await?;
        validate_precompile_response(&request, &response)
            .map_err(|error| map_precompile_error(wasm_path, error))?;
        // SAFETY: as in `prepare`: the response came from the private stdout
        // pipe of the worker command spawned above, and its nonce, digest and
        // engine fingerprint were validated.
        unsafe { deserialize_trusted_precompiled_component(engine, &request, &response) }
            .map_err(|error| map_precompile_error(wasm_path, error))
    }
}

/// Test-only protocol-compatible precompiler.
///
/// Environment integration tests run as a libtest binary rather than the
/// server binary that owns `--internal-precompile-component`. They opt into
/// this implementation explicitly; production construction always uses
/// [`ChildComponentPrecompiler`]. Keeping this behind the database-test
/// feature avoids a hidden in-process fallback in deployed hosts.
#[cfg(feature = "db-integration-tests")]
struct InProcessTestComponentPrecompiler;

#[cfg(feature = "db-integration-tests")]
#[async_trait]
impl ComponentPrecompiler for InProcessTestComponentPrecompiler {
    async fn prepare(
        &self,
        executor: &WorkflowExecutor,
        options: &LaunchOptions,
        wasm_path: &Path,
    ) -> Result<PreparedWorkflow> {
        let request =
            PrecompileRequest::for_artifact(precompile_nonce()?, wasm_path).map_err(|error| {
                RunnerError::StartFailed(format!("build test precompile request: {error:#}"))
            })?;
        let worker_request = request.clone();
        let response = tokio::task::spawn_blocking(move || {
            runtara_component_host::precompile::precompile_artifact(&worker_request)
                .map(PrecompileResponse::Success)
        })
        .await
        .map_err(|error| RunnerError::Other(format!("test precompile worker panicked: {error}")))?
        .map_err(|error| map_precompile_error(wasm_path, error))?;
        let source_digest = validate_precompile_response(&request, &response)
            .map_err(|error| map_precompile_error(wasm_path, error))?
            .source_digest();
        validate_expected_workflow_checksum(options, source_digest)?;
        // SAFETY: this test helper invokes the same component-host precompile
        // function in-process and immediately wraps its exact output in the
        // protocol response used by production.
        let component = unsafe {
            deserialize_trusted_precompiled_component(executor.engine(), &request, &response)
        }
        .map_err(|error| map_precompile_error(wasm_path, error))?;
        let workflow = executor
            .prepare_precompiled(component)
            .await
            .map_err(|error| {
                RunnerError::StartFailed(format!("link test precompiled workflow: {error:#}"))
            })?;
        Ok(workflow)
    }

    async fn compile_stdlib(
        &self,
        engine: &Arc<runtara_component_host::stdlib_link::StdlibEngine>,
        wasm_path: &Path,
    ) -> Result<runtara_component_host::stdlib_link::StdlibComponent> {
        let request =
            PrecompileRequest::for_artifact(precompile_nonce()?, wasm_path).map_err(|error| {
                RunnerError::StartFailed(format!("build test precompile request: {error:#}"))
            })?;
        let worker_request = request.clone();
        let response = tokio::task::spawn_blocking(move || {
            runtara_component_host::precompile::precompile_artifact(&worker_request)
                .map(PrecompileResponse::Success)
        })
        .await
        .map_err(|error| RunnerError::Other(format!("test precompile worker panicked: {error}")))?
        .map_err(|error| map_precompile_error(wasm_path, error))?;
        validate_precompile_response(&request, &response)
            .map_err(|error| map_precompile_error(wasm_path, error))?;
        // SAFETY: as in `prepare`: the same precompile function, in process.
        unsafe { deserialize_trusted_precompiled_component(engine, &request, &response) }
            .map_err(|error| map_precompile_error(wasm_path, error))
    }
}

/// Owns a child process until it either exits normally or a detached reaper
/// observes the result after timeout/cancellation. Its `Drop` is deliberately
/// kill-safe: cancelling a dispatcher task cannot leave a compiler child
/// behind just because the future was dropped mid-pipe exchange.
struct ManagedPrecompileChild {
    child: Option<Child>,
    permit: Option<OwnedSemaphorePermit>,
    retired_children: Arc<AtomicU64>,
    hold: Option<PoolHold>,
}

impl ManagedPrecompileChild {
    fn new(
        child: Child,
        permit: OwnedSemaphorePermit,
        retired_children: Arc<AtomicU64>,
        hold: Option<PoolHold>,
    ) -> Self {
        Self {
            child: Some(child),
            permit: Some(permit),
            retired_children,
            hold,
        }
    }

    fn child_mut(&mut self) -> &mut Child {
        self.child
            .as_mut()
            .expect("managed precompile child is present")
    }

    fn disarm(&mut self) {
        self.child.take();
        self.permit.take();
        self.hold.take();
    }

    fn kill_and_reap(&mut self, reason: &'static str) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let Some(permit) = self.permit.take() else {
            return;
        };
        if let Err(error) = child.start_kill() {
            warn!(error = %error, "Could not signal timed-out precompile child; reaper will still wait");
        }
        let retired_children = Arc::clone(&self.retired_children);
        let hold = self.hold.take();
        let retired = retired_children.fetch_add(1, Ordering::SeqCst) + 1;
        warn!(
            retired_precompile_children = retired,
            reason, "Detached a timed-out precompile child for reaping"
        );
        let reaper = async move {
            if let Err(error) = child.wait().await {
                warn!(error = %error, "Could not reap terminated precompile child");
            }
            let remaining = retired_children
                .fetch_sub(1, Ordering::SeqCst)
                .saturating_sub(1);
            debug!(
                retired_precompile_children = remaining,
                "Reaped detached precompile child"
            );
            drop(hold);
            drop(permit);
        };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(reaper);
        } else {
            // A runtime shutdown can call Drop outside Tokio. The kill signal
            // has already been delivered; dropping the permit avoids a leak in
            // a process that is itself exiting.
            drop(reaper);
            self.retired_children.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl Drop for ManagedPrecompileChild {
    fn drop(&mut self) {
        // This path is reached when a caller cancels a preparation future.
        // `kill_and_reap` is synchronous until its detached wait task, so it
        // is safe to call from Drop and preserves the bounded child slot.
        self.kill_and_reap("precompile future cancelled");
    }
}

/// Operational capacity checks read only the semaphore.
/// The trusted-call launch kind of a durable launch kind.
fn trusted_launch(
    kind: crate::launch_queue::LaunchKind,
) -> runtara_component_host::trusted::TrustedLaunch {
    use crate::launch_queue::LaunchKind;
    use runtara_component_host::trusted::TrustedLaunch;
    match kind {
        LaunchKind::Start => TrustedLaunch::Start,
        LaunchKind::Wake => TrustedLaunch::Wake,
        LaunchKind::Resume => TrustedLaunch::Resume,
    }
}

fn compute_occupancy(limit: usize, available: usize) -> RunnerOccupancy {
    RunnerOccupancy {
        limit: limit as u64,
        held: limit.saturating_sub(available) as u64,
    }
}

impl EmbeddedWasmRunner {
    /// Build the runner with its own engine + epoch ticker.
    pub fn new(
        config: WorkflowRunnerConfig,
        persistence: Arc<dyn Persistence>,
        artifacts: Arc<dyn runtara_artifact_store::ArtifactStore>,
    ) -> Result<Self> {
        let engine = build_engine(&EngineConfig::default())
            .map_err(|e| RunnerError::Other(format!("build wasmtime engine: {e:#}")))?;
        spawn_epoch_ticker(Arc::clone(&engine));
        let executor = WorkflowExecutor::new(engine)
            .map_err(|e| RunnerError::Other(format!("build workflow executor: {e:#}")))?;
        // Every run's queryable state lives in the same persistence as its
        // checkpoints.
        executor
            .set_run_state_host(Arc::new(run_state::PersistenceRunState(Arc::clone(
                &persistence,
            ))))
            .map_err(|e| RunnerError::Other(e.to_string()))?;
        let handler_state = Arc::new(runtara_core::instance_handlers::InstanceHandlerState::new(
            Arc::clone(&persistence),
        ));
        // Every run reaches the `/v1` router in process; the executor registers
        // each launch with `workflow_api`.
        let workflow_api = Arc::new(
            runtara_component_host::api_launches::ApiLaunches::with_run_state(Arc::new(
                run_state::PersistenceRunState(Arc::clone(&persistence)),
            )),
        );
        executor
            .set_workflow_api(Arc::clone(&workflow_api))
            .map_err(|e| RunnerError::Other(e.to_string()))?;
        let run_limit = max_concurrent_runs();
        warn_if_run_bound_exceeds_memory(run_limit);
        let preparation_limit = max_concurrent_preparations();
        let precompiler: Arc<dyn ComponentPrecompiler> =
            Arc::new(ChildComponentPrecompiler::new(preparation_limit));
        executor.set_workflow_stdlib_source(Arc::new(RunnerStdlibSource {
            artifacts: Arc::clone(&artifacts),
            precompiler: Arc::clone(&precompiler),
        }));
        let preparation_permits = Arc::new(tokio::sync::Semaphore::new(preparation_limit));
        let run_permits = Arc::new(tokio::sync::Semaphore::new(run_limit));
        let metrics = PipelineMetrics::global().cloned();
        if let Some(metrics) = &metrics {
            metrics.observe_pool("preparation", &preparation_permits, preparation_limit);
            metrics.observe_pool("run", &run_permits, run_limit);
        }
        Ok(Self {
            config,
            workflow_api,
            limits: limits_from_env(),
            preparation_permits,
            preparation_limit,
            precompiler,
            run_permits,
            run_limit,
            metrics,
            persistence,
            artifacts,
            executor: Arc::new(executor),
            tasks: Arc::new(Mutex::new(HashMap::new())),
            exit_reports: Arc::new(Mutex::new(HashMap::new())),
            handler_state,
        })
    }

    /// Launches currently serving the workflow API.
    pub fn workflow_api_launches(&self) -> &Arc<runtara_component_host::api_launches::ApiLaunches> {
        &self.workflow_api
    }

    /// Attach native outbound HTTP shared by all runs and scoped children.
    pub fn with_outbound_http(
        self,
        service: Arc<dyn runtara_component_host::OutboundHttpHost>,
    ) -> Result<Self> {
        self.workflow_api
            .set_outbound_http(Arc::clone(&service))
            .map_err(|_| {
                RunnerError::Other("outbound_http already configured for the workflow API".into())
            })?;
        self.executor
            .set_outbound_http(service)
            .map_err(|e| RunnerError::Other(e.to_string()))?;
        Ok(self)
    }

    /// Attach native SQL execution shared by all runs, including scoped children.
    pub fn with_database(
        self,
        database: Arc<dyn runtara_component_host::DatabaseHost>,
    ) -> Result<Self> {
        self.workflow_api
            .set_database(Arc::clone(&database))
            .map_err(|_| {
                RunnerError::Other("database already configured for the workflow API".into())
            })?;
        self.executor
            .set_database(database)
            .map_err(|e| RunnerError::Other(e.to_string()))?;
        Ok(self)
    }

    /// Attach the native connection service shared by all runs.
    pub fn with_connection_resolver(
        self,
        resolver: Arc<dyn runtara_component_host::ConnectionResolverHost>,
    ) -> Result<Self> {
        self.workflow_api
            .set_connection_resolver(Arc::clone(&resolver))
            .map_err(|_| {
                RunnerError::Other(
                    "connection_resolver already configured for the workflow API".into(),
                )
            })?;
        self.executor
            .set_connection_resolver(resolver)
            .map_err(|e| RunnerError::Other(e.to_string()))?;
        Ok(self)
    }

    /// Attach the control service behind every run's `/v1/instances` calls.
    pub fn with_control_host(
        self,
        host: Arc<dyn runtara_component_host::control_host::ControlHost>,
    ) -> Result<Self> {
        self.workflow_api
            .set_control_host(Arc::clone(&host))
            .map_err(|_| {
                RunnerError::Other("control host already configured for the workflow API".into())
            })?;
        self.executor
            .set_control_host(host)
            .map_err(|e| RunnerError::Other(e.to_string()))?;
        Ok(self)
    }

    /// Attach the durable instance wait service shared by all runs, on both
    /// ABIs.
    pub fn with_instance_wait_host(
        self,
        host: Arc<dyn runtara_component_host::InstanceWaitHost>,
    ) -> Result<Self> {
        self.workflow_api
            .set_instance_wait_host(Arc::clone(&host))
            .map_err(RunnerError::Other)?;
        self.executor
            .set_instance_wait_host(host)
            .map_err(|e| RunnerError::Other(e.to_string()))?;
        Ok(self)
    }

    /// Attach the approved built-in trusted capability executor, on both ABIs.
    pub fn with_trusted_executor(
        self,
        executor: Arc<runtara_component_host::trusted::TrustedExecutor>,
    ) -> Result<Self> {
        self.workflow_api
            .set_trusted_executor(Arc::clone(&executor))
            .map_err(|_| {
                RunnerError::Other(
                    "trusted executor already configured for the workflow API".into(),
                )
            })?;
        self.executor
            .set_trusted_executor(executor)
            .map_err(|e| RunnerError::Other(e.to_string()))?;
        Ok(self)
    }

    /// Attach an observer that counts guest events as they cross the host.
    ///
    /// Rebuilds the handler state rather than mutating it, because the state is
    /// shared behind an `Arc` by the time anything could ask for this — and a
    /// runner is configured once, at startup, before any run exists.
    pub fn with_event_observer(
        mut self,
        observer: Arc<dyn runtara_core::instance_handlers::InstanceEventObserver>,
    ) -> Self {
        self.handler_state = Arc::new(
            runtara_core::instance_handlers::InstanceHandlerState::new(Arc::clone(
                &self.persistence,
            ))
            .with_event_observer(observer),
        );
        self
    }

    /// Use the protocol-compatible in-process precompiler in database-backed
    /// integration tests.
    ///
    /// A libtest executable does not expose the server's hidden child-worker
    /// subcommand, so tests opt into this explicitly. This method is not
    /// compiled for production builds; deployed runners always use a killable
    /// process boundary.
    #[cfg(feature = "db-integration-tests")]
    pub fn with_in_process_precompiler_for_tests(mut self) -> Self {
        self.precompiler = Arc::new(InProcessTestComponentPrecompiler);
        self.executor
            .set_workflow_stdlib_source(Arc::new(RunnerStdlibSource {
                artifacts: Arc::clone(&self.artifacts),
                precompiler: Arc::clone(&self.precompiler),
            }));
        self
    }

    /// The guest environment: the runner's own variables plus the launch's.
    /// Guests never receive a runtime address — every runtime call is a host
    /// import — so a `RUNTARA_HTTP_URL` in the free-form launch environment is
    /// dropped rather than handed to the guest.
    fn merged_env(&self, options: &LaunchOptions) -> HashMap<String, String> {
        let mut env = common::build_env(
            &self.config,
            &options.instance_id,
            &options.tenant_id,
            options.checkpoint_id.as_deref(),
        );
        env.extend(options.env.clone());
        env.remove(common::RUNTIME_URL_ENV);
        env
    }

    fn run_spec(
        &self,
        options: &LaunchOptions,
        env: HashMap<String, String>,
        stderr: Option<std::fs::File>,
        timeout: Duration,
        cancel: Option<CancelToken>,
    ) -> (
        WorkflowRunSpec,
        Arc<crate::runtime_host::PersistenceRuntimeHost>,
    ) {
        // Always attach the native runtime host; a workflow that imports the
        // runtime interface calls it, one that does not ignores it.
        let debug_mode = env.get("DEBUG_MODE").is_some_and(|value| value == "true");
        let mut host = crate::runtime_host::PersistenceRuntimeHost::new(
            Arc::clone(&self.handler_state),
            options.instance_id.clone(),
            debug_mode,
        )
        // Host authority for trusted calls under an earlier approved pin:
        // only a wake or resume of a parked run may make them.
        .with_trusted_launch(trusted_launch(options.launch_kind))
        .with_workflow_api(Arc::clone(&self.workflow_api));
        // Share the run's cancel flag: it is how the host stops a guest that
        // woke from an interrupted sleep and ignored the cancel, without
        // routing the cancel through the guest's catchable error channel.
        if let Some(token) = cancel.clone() {
            host = host.with_cancel_token(token);
            // Bringing the epoch deadline forward is what makes that flag act
            // promptly: otherwise it is only read on the next 100ms tick, and a
            // guest with no poll site keeps completing steps until then.
            // Engine-global, like the ticker's own increment — other runs'
            // callbacks fire once early, see no cancel, and yield.
            let engine = Arc::clone(self.executor.engine());
            host = host.with_guest_interrupt(Arc::new(move || engine.increment_epoch()));
        }
        let runtime = Arc::new(host);
        (
            WorkflowRunSpec {
                trusted_instance: Some(options.instance_id.clone()),
                trusted_tenant: Some(options.tenant_id.clone()),
                env,
                stderr,
                timeout,
                cancel,
                limits: launch_limits(&self.limits, options.memory_limit_bytes),
                runtime: Some(runtime.clone()),
            },
            runtime,
        )
    }

    /// Load the exact durable envelope required by a queued preparation.
    ///
    /// Unlike the legacy synchronous runner path, a durable launch must not
    /// silently invent `{}` when the instance or its committed input envelope
    /// is absent. The dispatcher can then terminalize a malformed launch, and
    /// a cancellable database timeout can safely return a valid one to queue.
    async fn required_prepared_input(&self, options: &LaunchOptions) -> Result<Vec<u8>> {
        if let Some(input) = options.prepersisted_input.clone() {
            return Ok(input);
        }
        let instance = self
            .persistence
            .get_instance(&options.instance_id)
            .await
            .map_err(|error| RunnerError::StartFailed(format!("load instance input: {error}")))?
            .ok_or_else(|| {
                RunnerError::StartFailed(format!("instance {} not found", options.instance_id))
            })?;
        instance.input.ok_or_else(|| {
            RunnerError::StartFailed(format!(
                "instance {} has no persisted input envelope",
                options.instance_id
            ))
        })
    }

    /// Take one independently bounded preparation slot without waiting.
    fn try_take_preparation_slot(&self) -> Result<PreparationSlot> {
        let permit = Arc::clone(&self.preparation_permits)
            .try_acquire_owned()
            .map_err(|error| match error {
                TryAcquireError::NoPermits => RunnerError::PreparationCapacityUnavailable,
                TryAcquireError::Closed => {
                    RunnerError::Other("preparation semaphore closed".to_string())
                }
            })?;
        Ok(PreparationSlot {
            _permit: permit,
            _hold: self
                .metrics
                .as_ref()
                .map(|metrics| metrics.hold("preparation")),
        })
    }

    /// Prepare every operation that can block before a live guest permit is
    /// acquired.
    ///
    /// Artifact filesystem work and Wasmtime compilation are performed by a
    /// killable child process. The parent only links its verified response;
    /// persisted-input reads remain async and are bounded by the same durable
    /// preparation deadline. Per-run directory/stderr creation is deliberately
    /// omitted for durable prepared launches: reopening either file in the
    /// parent would reintroduce an unkillable filesystem operation before a
    /// guest permit.
    /// A local file holding the launch's workflow artifact.
    async fn workflow_path(&self, options: &LaunchOptions) -> Result<PathBuf> {
        let digest = &options.workflow_digest;
        self.artifacts
            .local_path(digest)
            .await
            .map_err(|error| RunnerError::StartFailed(format!("read workflow artifact: {error}")))?
            .ok_or_else(|| RunnerError::BinaryNotFound(format!("workflow artifact {digest}")))
    }

    async fn prepare_embedded_launch(&self, options: &LaunchOptions) -> Result<PreparedLaunch> {
        let preparation_slot = self.try_take_preparation_slot()?;
        // Preparation refuses a component without the workflow entry.
        let wasm_path = self.workflow_path(options).await?;
        let workflow = self
            .precompiler
            .prepare(&self.executor, options, &wasm_path)
            .await?;

        // This is a cancellable database operation, so it observes the same
        // absolute preparation lease deadline as the dispatcher. Missing or
        // malformed durable input is a real launch error, never a synthetic
        // `{}` fallback that could hide a stranded instance.
        let input = if let Some(deadline) = options.preparation_deadline {
            tokio::time::timeout_at(deadline, self.required_prepared_input(options))
                .await
                .map_err(|_| {
                    RunnerError::PreparationTimedOut("loading persisted input".to_string())
                })??
        } else {
            self.required_prepared_input(options).await?
        };

        Ok(PreparedLaunch::new(
            &options.launch_id,
            EmbeddedPreparedLaunch {
                _preparation_slot: preparation_slot,
                workflow,
                input,
            },
        ))
    }

    fn task_of(&self, handle_id: &str) -> Option<Arc<InstanceTask>> {
        self.tasks
            .lock()
            .expect("embedded runner task registry poisoned")
            .get(handle_id)
            .cloned()
    }
}

/// How many guests may execute concurrently in this process.
///
/// Each live guest holds a wasmtime store, so this is a memory bound before it
/// is a throughput one: on a small host, letting a fast producer stack runs
/// exhausts the machine and the process is killed, which is a far worse outcome
/// than queueing. `RUNTARA_MAX_CONCURRENT_RUNS`, defaulting to four per core.
/// How many guests this process will execute concurrently.
///
/// Public because it is the pipeline's real execution capacity, and the
/// server's admission ceiling is derived from it: admitting substantially
/// more than this cannot raise throughput, because the surplus can only
/// queue while holding an admission reservation.
pub fn max_concurrent_runs() -> usize {
    max_concurrent_runs_from(&ProcessEnv)
}

/// [`max_concurrent_runs`] against a supplied set of values.
fn max_concurrent_runs_from(vars: &dyn Vars) -> usize {
    let per_core = std::thread::available_parallelism()
        .map(|n| n.get().saturating_mul(4))
        .unwrap_or(4);
    positive(vars, "RUNTARA_MAX_CONCURRENT_RUNS", per_core).clamp(1, 1024)
}

/// How many artifact preparations may execute concurrently in this process.
///
/// Component compilation is CPU-heavy and may include bounded filesystem and
/// database work. It is intentionally not coupled to `RUNTARA_MAX_CONCURRENT_RUNS`:
/// one slow artifact must never borrow all live guest permits. One worker per
/// available core is the conservative default; an explicit setting is capped
/// to keep a typo from turning a preparation burst into a compiler stampede.
fn max_concurrent_preparations() -> usize {
    max_concurrent_preparations_from(&ProcessEnv)
}

/// [`max_concurrent_preparations`] against a supplied set of values.
fn max_concurrent_preparations_from(vars: &dyn Vars) -> usize {
    let per_core = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1);
    positive(vars, "RUNTARA_PREPARATION_CONCURRENCY", per_core).clamp(1, 64)
}

/// Maximum live or still-reaping precompile children.
///
/// This includes a deliberately small bounded replacement budget. When a
/// child is stuck in a kernel operation that cannot acknowledge a kill
/// immediately, its permit remains occupied in the detached reaper; the hard
/// cap turns repeated failures into durable backpressure rather than an
/// unbounded process or memory storm.
///
/// Wasmtime compilation can use substantially more memory than the 64 MiB
/// source / 128 MiB serialized protocol caps, so reserve a conservative 768
/// MiB per child and never spend more than half of detected host memory on
/// these helper processes. Hosts whose memory cannot be determined use a
/// single child by default.
fn max_concurrent_precompile_children(preparation_limit: usize) -> usize {
    const CHILD_WORKING_SET_BUDGET_BYTES: u64 = 768 * 1024 * 1024;
    let host_cap = host_memory_bytes()
        .map(|total| {
            usize::try_from((total / 2) / CHILD_WORKING_SET_BUDGET_BYTES)
                .unwrap_or(usize::MAX)
                .max(1)
        })
        .unwrap_or(1);
    let requested = positive(
        &ProcessEnv,
        "RUNTARA_PRECOMPILE_CHILD_CONCURRENCY",
        preparation_limit.saturating_add(1),
    );
    requested.min(host_cap).clamp(1, 4)
}

/// Default ceiling for callers outside the durable queue.
///
/// Durable launches always supply the deadline derived from their
/// `preparing` lease. Keeping a finite fallback preserves the same killable
/// boundary for a direct caller that asks the runner to prepare explicitly.
const DEFAULT_PRECOMPILER_TIMEOUT: Duration = Duration::from_secs(60);

fn precompile_nonce() -> Result<[u8; PRECOMPILE_NONCE_BYTES]> {
    let mut nonce = [0_u8; PRECOMPILE_NONCE_BYTES];
    getrandom::fill(&mut nonce).map_err(|error| {
        RunnerError::StartFailed(format!("generate precompile nonce entropy: {error}"))
    })?;
    Ok(nonce)
}

fn hex_digest(digest: [u8; PRECOMPILE_NONCE_BYTES]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn map_precompile_error(wasm_path: &Path, error: anyhow::Error) -> RunnerError {
    if error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
    }) {
        RunnerError::BinaryNotFound(wasm_path.display().to_string())
    } else {
        RunnerError::StartFailed(format!("precompile workflow component: {error:#}"))
    }
}

/// Match the digest of the bytes the child read to the launch's artifact
/// digest, so bytes that changed under their address are terminalized before
/// they reach a guest permit.
fn validate_expected_workflow_checksum(
    options: &LaunchOptions,
    actual: [u8; PRECOMPILE_NONCE_BYTES],
) -> Result<()> {
    let expected = options.workflow_digest.as_str();
    let actual = hex_digest(actual);
    if expected != actual {
        return Err(RunnerError::StartFailed(format!(
            "generated workflow artifact digest does not match immutable image metadata (expected {expected}, got {actual})"
        )));
    }
    Ok(())
}

/// Roughly what one live guest costs in resident memory.
///
/// Measured on a 4 GB host holding a million parked instances: waking them with
/// the bound raised to 96 drove the process from ~800 MB to the 2.86 GB the
/// kernel killed it at, while the same work at the default 16 peaked at 1.3 GB
/// and fell back. It is an order-of-magnitude figure for a sanity check, not an
/// accounting of any particular workflow - a guest that allocates will cost
/// more, one that parks immediately less.
const OBSERVED_BYTES_PER_RUN: u64 = 40 * 1024 * 1024;

/// Total memory visible to this host, when it can be read.
///
/// Linux-only and best-effort: the check that uses it is advisory, so anywhere
/// this returns `None` simply skips the warning.
fn host_memory_bytes() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    meminfo.lines().find_map(|line| {
        let kb = line.strip_prefix("MemTotal:")?.trim().strip_suffix(" kB")?;
        kb.trim().parse::<u64>().ok().map(|kb| kb * 1024)
    })
}

/// Say so when the configured run bound cannot fit in the host's memory.
///
/// The default is sized to the host, but an operator raising it for throughput
/// gets no feedback until the kernel kills the process - and the symptom then
/// looks like a leak rather than a setting, because memory climbs steadily and
/// the crash lands minutes later somewhere unrelated to the change.
fn warn_if_run_bound_exceeds_memory(permits: usize) {
    let Some(total) = host_memory_bytes() else {
        return;
    };
    let needed = (permits as u64).saturating_mul(OBSERVED_BYTES_PER_RUN);
    if needed > total {
        tracing::warn!(
            max_concurrent_runs = permits,
            approx_required_mb = needed / (1024 * 1024),
            host_memory_mb = total / (1024 * 1024),
            "RUNTARA_MAX_CONCURRENT_RUNS is set above what this host can hold; \
             a burst of concurrent runs may exhaust memory and the process will \
             be killed. Each live guest holds a wasmtime store."
        );
    }
}

/// The runner's limits narrowed by the workflow's memory setting, which never
/// raises the runner's ceiling.
fn launch_limits(ceiling: &WorkflowLimits, memory_limit_bytes: Option<u64>) -> WorkflowLimits {
    let mut limits = ceiling.clone();
    if let Some(setting) = memory_limit_bytes {
        let setting = usize::try_from(setting).unwrap_or(usize::MAX);
        limits.max_memory_bytes = limits.max_memory_bytes.min(setting);
    }
    limits
}

fn limits_from_env() -> WorkflowLimits {
    limits_from(&ProcessEnv)
}

/// [`limits_from_env`] against a supplied set of values.
///
/// A zero or unparseable cap keeps the default rather than being honoured: a
/// guest allowed zero linear memory cannot start at all, so the setting would
/// read as "every workflow is broken" rather than as a configured limit.
fn limits_from(vars: &dyn Vars) -> WorkflowLimits {
    let mut limits = WorkflowLimits::default();
    limits.max_memory_bytes = positive(
        vars,
        "RUNTARA_INSTANCE_MEMORY_MAX_BYTES",
        limits.max_memory_bytes,
    );
    limits
}

/// `termination_reason` stamped on an on-signal park — the discriminator the
/// custom-signal waker requires before relaunching a suspended row. A suspend
/// from a pause/breakpoint ack carries no marker and is never signal-woken.
#[cfg(all(test, feature = "db-integration-tests"))]
pub(crate) const WAITING_SIGNAL_TERMINATION: &str = "waiting_signal";

/// The earliest timed wake deadline (ms since epoch) across a suspend's wake
/// set, or `None` when every wake is deadline-less (`on-resume`, or a signal
/// wait with no timeout). `suspended` is re-invoke-on-ANY, so the earliest
/// deadline is when the scheduler must relaunch.
fn earliest_wake_deadline_ms(
    wakes: &[runtara_component_host::lifecycle::WorkflowWake],
) -> Option<u64> {
    use runtara_component_host::lifecycle::WorkflowWake;
    wakes
        .iter()
        .filter_map(|wake| match wake {
            WorkflowWake::At(ms) => Some(*ms),
            WorkflowWake::OnSignal(wait) => wait.deadline_ms,
            WorkflowWake::OnResume | WorkflowWake::Instances(_) => None,
        })
        .min()
}

/// Replace each timed `on-signal` deadline with its managed request's stored
/// deadline. Expiry is decided on the persistence clock, which the guest's
/// `now-ms` reading may be skewed from: an early wake would find the wait still
/// open and re-park on an already-past deadline in a relaunch loop. Waits with
/// no managed record, or a failed lookup, keep the guest's deadline.
async fn with_persistence_input_deadlines(
    persistence: &dyn Persistence,
    instance_id: &str,
    wakes: &[runtara_component_host::lifecycle::WorkflowWake],
) -> Vec<runtara_component_host::lifecycle::WorkflowWake> {
    use runtara_component_host::lifecycle::WorkflowWake;
    let mut wakes = wakes.to_vec();
    let timed = |wake: &WorkflowWake| matches!(wake, WorkflowWake::OnSignal(wait) if wait.deadline_ms.is_some());
    if !wakes.iter().any(timed) {
        return wakes;
    }
    let Some(inputs) = persistence.input_requests() else {
        return wakes;
    };
    let tenant = match persistence.get_instance_meta(instance_id).await {
        Ok(Some(meta)) => meta.tenant_id,
        _ => return wakes,
    };
    for wake in &mut wakes {
        let WorkflowWake::OnSignal(wait) = wake else {
            continue;
        };
        if wait.deadline_ms.is_none() {
            continue;
        }
        let request = runtara_core::persistence::inputs::request_id(&wait.checkpoint_id);
        if let Ok(record) = inputs.get_input(&tenant, instance_id, &request).await
            && record.spec.signal_id == wait.checkpoint_id
            && let Some(deadline) = record.spec.deadline
        {
            if record.spec.on_timeout == runtara_dsl::ActionTimeoutBehavior::Remind
                && (record.reminded_at.is_some() || deadline <= chrono::Utc::now())
            {
                // Remind-only waits stay open past their deadline without
                // re-arming timer wakes, avoiding a wake spin-loop.
                wait.deadline_ms = None;
            } else {
                wait.deadline_ms = u64::try_from(deadline.timestamp_millis()).ok();
            }
        }
    }
    wakes
}

/// True when any wake is an `on-signal` — the instance is parked waiting for an
/// externally-delivered custom signal (the store-freeing Wait path).
fn has_on_signal_wake(wakes: &[runtara_component_host::lifecycle::WorkflowWake]) -> bool {
    use runtara_component_host::lifecycle::WorkflowWake;
    wakes.iter().any(|w| matches!(w, WorkflowWake::OnSignal(_)))
}

/// The checkpoint (signal) ids this park is waiting on, in wake order.
fn on_signal_checkpoint_ids(
    wakes: &[runtara_component_host::lifecycle::WorkflowWake],
) -> Vec<&str> {
    use runtara_component_host::lifecycle::WorkflowWake;
    wakes
        .iter()
        .filter_map(|wake| match wake {
            WorkflowWake::OnSignal(wait) => Some(wait.checkpoint_id.as_str()),
            _ => None,
        })
        .collect()
}

/// Close the window between the guest's last signal poll and the `suspended`
/// write above.
///
/// A signal delivered in that window is otherwise lost: `handle_send_custom_signal`
/// inserts the row and calls `wake_suspended_on_signal`, which no-ops unless the
/// instance is ALREADY `suspended` + `waiting_signal` — and at that moment it is
/// still `running`. The park then completes, and for a wait with no timeout
/// `sleep_until` stays NULL with no other wake path, so the instance is stranded
/// forever with its signal sitting in the table.
///
/// Re-reading here, after the row is visible to the waker, closes it: if the
/// signal is already present we self-wake by stamping `sleep_until = now`, which
/// is exactly what the waker would have done. The read is non-destructive
/// (`get_custom_signal` retains the row), so the
/// replayed guest still observes the signal.
///
/// Returns true when it woke the instance.
async fn wake_if_signal_already_arrived(
    persistence: &dyn Persistence,
    instance_id: &str,
    wakes: &[runtara_component_host::lifecycle::WorkflowWake],
) -> bool {
    for checkpoint_id in on_signal_checkpoint_ids(wakes) {
        match persistence
            .get_custom_signal(instance_id, checkpoint_id)
            .await
        {
            Ok(Some(_)) => match persistence.schedule_signal_wake(instance_id).await {
                Ok(true) => {
                    info!(
                        instance_id,
                        checkpoint_id, "Signal arrived while parking; scheduled wake"
                    );
                    return true;
                }
                Ok(false) => return false,
                Err(error) => {
                    warn!(instance_id, %error, "Failed to self-wake after a signal raced the park");
                    return false;
                }
            },
            Ok(None) => {}
            Err(e) => {
                warn!(instance_id, error = %e, "Could not re-check for a signal that raced the park")
            }
        }
    }
    false
}

/// Record an unacknowledged cancellation after the guest has exited. Preserve
/// accepted terminal outcomes. The host cannot provide a guest cleanup receipt:
/// leave the command pending and mark an unclean exit only if still running.
/// With the run's root lease the write is owned: a superseded run cannot
/// stamp its replacement.
/// What a launch's durable lifecycle needs besides its guest: the run it
/// executes, its gate and cancel flag, and where it reports how it ended.
pub struct LaunchLifecycle {
    /// The durable store the run writes to.
    pub persistence: Arc<dyn Persistence>,
    /// The run's instance.
    pub instance_id: String,
    /// The instance's tenant.
    pub tenant_id: String,
    /// This launch of the instance.
    pub launch_id: String,
    /// This execution's runner identity; it owns a root lease it claims.
    pub invocation_owner: String,
    /// The durable dispatcher's gate; without one the runner promotes the run.
    pub start_gate: Option<StartGate>,
    /// Raised by a stop. One that wins before the guest starts leaves it unrun.
    pub cancel: CancelToken,
    /// Whether this execution owns its root even under a durable supervisor.
    pub requires_root_lease: bool,
    /// Where an exit the durable state cannot show is filed, by owner.
    pub exit_reports: Arc<Mutex<HashMap<String, RunExitReport>>>,
}

/// The durable lifecycle of one launch around its guest, shared by every
/// runner: wait for the gate, refuse a stop that won before the guest starts,
/// own and bind the root lease, run `execute`, then park a suspension, record
/// a trap, cleanup abort or late cancel, and release the lease. `execute`
/// runs the guest wherever it runs and publishes its terminal (see
/// [`publish_terminal`]); it is given the root lease. `None` when the guest
/// never ran.
pub async fn run_launch_lifecycle<F, Fut>(
    lifecycle: LaunchLifecycle,
    runtime_host: Arc<crate::runtime_host::PersistenceRuntimeHost>,
    execute: F,
) -> Option<runtara_component_host::InvokeRunResult>
where
    F: FnOnce(Option<Arc<root_lease::RootLease>>) -> Fut,
    Fut: std::future::Future<Output = runtara_component_host::InvokeRunResult>,
{
    let LaunchLifecycle {
        persistence,
        instance_id,
        tenant_id,
        launch_id,
        invocation_owner,
        start_gate,
        cancel,
        requires_root_lease,
        exit_reports,
    } = lifecycle;
    let supervisor_owns_lifecycle = start_gate.is_some();
    if let Some(gate) = start_gate.as_ref() {
        // The durable dispatcher may open the in-memory gate once it
        // owns the running generation. Do not clear the durable
        // marker here: Store/WASI setup below can still pause or
        // crash. Component host confirms exactly before
        // `instantiate_async`, the first guest-controlled boundary.
        match gate.wait().await {
            StartGateOutcome::Opened => {}
            StartGateOutcome::Cancelled
            | StartGateOutcome::TimedOut
            | StartGateOutcome::ConfirmationFailed => {
                info!(
                    instance_id = %instance_id,
                    launch_id = %launch_id,
                    "Detached launch gate did not permit guest execution"
                );
                return None;
            }
        }
    }
    // A stop can win in the small interval after the dispatcher has
    // durably promoted this generation but before it opens the gate.
    // `Runner::stop` cannot hold the supervisor's in-memory gate, so
    // re-check the task-local cancellation fence here. This keeps a
    // cancelled handoff from loading (let alone invoking) guest code
    // if the supervisor subsequently opens its gate.
    if cancel.load(Ordering::SeqCst) {
        info!(
            instance_id = %instance_id,
            launch_id = %launch_id,
            "Detached launch was cancelled before guest execution"
        );
        return None;
    }
    // The verified component and persisted input were both prepared
    // before the run permit. Only guest invocation remains after
    // the durable gate confirmation.
    if !supervisor_owns_lifecycle {
        mark_running(persistence.as_ref(), &instance_id).await;
    }
    // Own the root execution lease for the whole run. Whoever promotes
    // the run claims it: the durable supervisor in its promotion
    // transaction, otherwise this task, which promoted the run just
    // above. A scoped root always owns one. Every durable write
    // presents it, and a run that cannot own its root must not
    // execute as a stale writer.
    let claims_lease = !supervisor_owns_lifecycle || requires_root_lease;
    let root_lease = match start_gate.as_ref().and_then(|gate| gate.root_lease()) {
        Some(token) => Some(Arc::new(root_lease::RootLease::adopt(
            persistence.clone(),
            token,
        ))),
        None if claims_lease && persistence.invocation_fences().is_some() => {
            match root_lease::RootLease::claim(
                persistence.clone(),
                &tenant_id,
                &instance_id,
                &invocation_owner,
                root_lease::ROOT_LEASE_CONTROL_TIMEOUT,
            )
            .await
            {
                Ok(lease) => Some(Arc::new(lease)),
                Err(error) => {
                    error!(
                        instance_id = %instance_id,
                        launch_id = %launch_id,
                        error = %error,
                        "Run could not own its root; not executing"
                    );
                    return None;
                }
            }
        }
        None => None,
    };
    if requires_root_lease && root_lease.is_none() {
        error!(instance_id = %instance_id, "Scoped root requires a root lease; not executing");
        return None;
    }
    if let Some(lease) = &root_lease
        && let Err(error) = runtime_host.bind_root_lease(lease.token.clone())
    {
        error!(instance_id = %instance_id, %error, "Run could not bind its root lease; not executing");
        return None;
    }
    let run = execute(root_lease.clone()).await;
    use runtara_component_host::InvokeExit;
    match &run.exit {
        InvokeExit::Completed(_) => {
            info!(instance_id = %instance_id, "Embedded workflow run completed");
        }
        InvokeExit::Suspended(wakes) => {
            info!(instance_id = %instance_id, ?wakes, "Embedded workflow run suspended");
            // Store-freeing durable sleep: the guest exited with a
            // timed wake instead of blocking; park it so the wake
            // scheduler relaunches at the deadline.
            if let Err(error) = park_with_retry(
                persistence.as_ref(),
                &instance_id,
                root_lease.as_ref().map(|lease| &lease.token),
                wakes,
                &run.instance_waits,
            )
            .await
            {
                // Execution stopped but the suspension is not
                // committed: the row is still `running`. Tell the
                // monitor, which hands it to recovery instead of
                // recording a crash.
                error!(instance_id, %error, "Park did not commit after retries; handing the run to recovery");
                exit_reports
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(
                        invocation_owner.clone(),
                        RunExitReport::SuspendNotParked {
                            error: error.to_string(),
                        },
                    );
            }
        }
        InvokeExit::Failed(_) => {
            warn!(instance_id = %instance_id, "Embedded workflow run returned error");
        }
        InvokeExit::Trapped { reason } => {
            error!(instance_id = %instance_id, reason = %reason, "Embedded workflow run failed");
            // A durable launch has no stderr file to carry the reason.
            exit_reports
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(
                    invocation_owner.clone(),
                    RunExitReport::Trapped {
                        reason: reason.clone(),
                    },
                );
        }
        InvokeExit::Timeout => {
            warn!(instance_id = %instance_id, "Embedded workflow run timed out");
        }
        InvokeExit::Cancelled => {
            warn!(instance_id = %instance_id, "Embedded workflow run cancelled");
        }
        InvokeExit::CleanupAborted => {
            record_cleanup_aborted_exit(
                &persistence,
                &instance_id,
                root_lease.as_ref().map(|lease| &lease.token),
            )
            .await;
        }
    }
    if matches!(&run.exit, InvokeExit::Suspended(_)) {
        // A cancel may arrive after the guest's last poll but before
        // it parks. Resolve it now; the scheduler recovers this if
        // the process stops before reaching this point.
        if let Err(error) = persistence
            .cancel_suspended_instances(Some(&instance_id), 1)
            .await
        {
            warn!(instance_id, %error, "Parked cancellation deferred to scheduler recovery");
        }
        // So may a pause: it pauses the parked run now (decision D4), not
        // at the scheduler's next recovery pass.
        if let Err(error) = persistence
            .pause_suspended_instances(Some(&instance_id), 1)
            .await
        {
            warn!(instance_id, %error, "Parked pause deferred to scheduler recovery");
        }
    } else {
        record_unacknowledged_cancel_exit(
            &persistence,
            &instance_id,
            root_lease.as_ref().map(|lease| &lease.token),
        )
        .await;
    }
    // Nothing of this execution writes after this point. Leaving
    // `running` already revoked the lease; this covers an exit that
    // left the row running for the monitor to settle.
    if let Some(lease) = &root_lease
        && let Err(error) = lease.release().await
    {
        warn!(instance_id = %instance_id, error = %error, "Root lease release deferred to the status transition");
    }
    Some(run)
}

/// Persist a run's terminal once, from its exit, as its only terminal
/// channel. A scoped root publishes after its own cleanup instead.
pub async fn publish_terminal(
    runtime_host: &crate::runtime_host::PersistenceRuntimeHost,
    instance_id: &str,
    run: &runtara_component_host::InvokeRunResult,
) {
    if let Some(terminal) = runtara_component_host::runtime_host::RunTerminal::from_exit(&run.exit)
        && let Err(error) =
            runtara_component_host::runtime_host::RuntimeHost::terminal(runtime_host, terminal)
                .await
    {
        error!(instance_id = %instance_id, %error, "Terminal write failed");
    }
}

async fn record_unacknowledged_cancel_exit(
    persistence: &Arc<dyn Persistence>,
    instance_id: &str,
    lease: Option<&runtara_core::persistence::invocations::InvocationLease>,
) {
    match persistence.get_pending_signal(instance_id).await {
        Ok(Some(signal))
            if signal.signal_type == runtara_core::domain::SignalType::Cancel
                && signal.acknowledged_at.is_none() =>
        {
            let params = CompleteInstanceParams::new(instance_id, CoreInstanceStatus::Cancelled)
                .if_running()
                .with_termination("aborted", None);
            let result = complete_run(persistence.as_ref(), params, lease).await;
            match result {
                Ok(true) => warn!(
                    instance_id,
                    "Run exited without a cancellation receipt; recording an unclean cancellation"
                ),
                Ok(false) => debug!(
                    instance_id,
                    "Preserving the already accepted outcome after an unacknowledged cancellation"
                ),
                Err(error) => {
                    error!(instance_id, %error, "Failed to record unacknowledged cancellation exit")
                }
            }
        }
        Ok(_) => {}
        Err(error) => {
            warn!(instance_id, %error, "Could not check pending cancellation after the run")
        }
    }
}

/// Finish a run from its run task: owned by the run's root lease when it has
/// one, so a superseded run cannot stamp its replacement. `true` when the run
/// is in the requested state through this run's write (a retry included).
async fn complete_run(
    persistence: &dyn Persistence,
    params: CompleteInstanceParams<'_>,
    lease: Option<&runtara_core::persistence::invocations::InvocationLease>,
) -> std::result::Result<bool, runtara_core::error::CoreError> {
    use runtara_core::lifecycle::TransitionOutcome;
    match lease {
        Some(lease) => Ok(
            match persistence.complete_execution(lease, params, None).await? {
                TransitionOutcome::Applied | TransitionOutcome::AlreadyApplied => true,
                TransitionOutcome::Superseded => false,
            },
        ),
        None => persistence.complete_instance(params).await,
    }
}

/// A cleanup alarm ends the whole Store without acknowledging any command.
/// Preserve accepted terminal state and distinguish this from a normal timeout.
async fn record_cleanup_aborted_exit(
    persistence: &Arc<dyn Persistence>,
    instance_id: &str,
    lease: Option<&runtara_core::persistence::invocations::InvocationLease>,
) {
    let status = match persistence.get_pending_signal(instance_id).await {
        Ok(Some(signal)) if signal.signal_type == runtara_core::domain::SignalType::Cancel => {
            CoreInstanceStatus::Cancelled
        }
        Ok(_) => CoreInstanceStatus::Failed,
        Err(error) => {
            warn!(instance_id, %error, "Could not classify cleanup abort against pending cancellation");
            return;
        }
    };
    let params = CompleteInstanceParams::new(instance_id, status)
        .if_running()
        .with_error("Cooperative cleanup grace expired; whole execution aborted")
        .with_termination("aborted", None);
    if let Err(error) = complete_run(persistence.as_ref(), params, lease).await {
        warn!(instance_id, %error, "Could not record cleanup abort after Store disposal");
    }
}

/// Attempts at an owned park before the run is handed to recovery.
const PARK_ATTEMPTS: u32 = 5;

/// [`park_invoke_suspend`], retrying storage failures with backoff. A retry
/// is safe because the park is owned: one whose earlier attempt committed but
/// lost its acknowledgement comes back as `AlreadyParked`. The last error is
/// returned once the attempts run out.
async fn park_with_retry(
    persistence: &dyn Persistence,
    instance_id: &str,
    lease: Option<&runtara_core::persistence::invocations::InvocationLease>,
    wakes: &[runtara_component_host::lifecycle::WorkflowWake],
    instance_waits: &[String],
) -> std::result::Result<runtara_core::lifecycle::TransitionOutcome, runtara_core::error::CoreError>
{
    let mut delay = Duration::from_millis(100);
    let mut attempt = 1;
    loop {
        match park_invoke_suspend(persistence, instance_id, lease, wakes, instance_waits).await {
            Ok(outcome) => return Ok(outcome),
            Err(error) if attempt < PARK_ATTEMPTS => {
                warn!(instance_id, attempt, %error, "Park failed; retrying");
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(2));
                attempt += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Park an invoke-shaped instance that returned `outcome::suspended` (the
/// store-freeing durable-sleep / wait-for-signal paths). Stamps
/// `status='suspended'`, plus `sleep_until=deadline` when there is a TIMED wake
/// (`at`, or `on-signal` with a timeout). The guest already persisted its resume
/// checkpoint before exiting, so there is no output/checkpoint work here.
///
/// - `at(deadline)` / `on-signal{deadline}` → suspended + `sleep_until=deadline`
///   (the wake scheduler relaunches at the deadline).
/// - `on-signal` with NO deadline → suspended, `sleep_until` left NULL; the
///   custom-signal waker stamps it when the signal arrives (the only wake path).
/// - `instance_waits` (the durable instance waits the run's suspensions
///   registered) → parked `waiting_instances` on them, in the same
///   transaction that evaluates them: a wait that already resolved wakes the
///   run at once, and a target finishing later wakes it then.
/// - only `on-resume` (breakpoint/drain pause) → left untouched: those recorded
///   `status=suspended` inline via their ack, and stamping `sleep_until` would
///   wrongly schedule an immediate wake.
///
/// The park is `if_running`-guarded (a run already terminal must not be
/// resurrected as suspended — the same race guard
/// `handle_instance_event`'s suspend path uses), and stamps a
/// `termination_reason` marker naming the wake shape: `waiting_instances` for
/// parks on instance waits, `waiting_signal` for on-signal parks (the ONLY
/// rows the custom-signal waker may relaunch — a pause/breakpoint suspend has
/// no marker and must never be signal-woken) or `sleeping` for pure timed
/// parks. Relaunch clears the marker with the running transition.
///
/// With the run's root lease the park is owned: the store applies it only
/// while that lease is active and recognises a retry of a committed park
/// ([`TransitionOutcome::AlreadyApplied`]). Without one (a host outside a launched
/// run) it is the unowned, running-guarded park. A storage failure is an
/// error, never a silent no-op: the caller must retry or hand the run to
/// recovery.
async fn park_invoke_suspend(
    persistence: &dyn Persistence,
    instance_id: &str,
    lease: Option<&runtara_core::persistence::invocations::InvocationLease>,
    wakes: &[runtara_component_host::lifecycle::WorkflowWake],
    instance_waits: &[String],
) -> std::result::Result<runtara_core::lifecycle::TransitionOutcome, runtara_core::error::CoreError>
{
    let wakes = &with_persistence_input_deadlines(persistence, instance_id, wakes).await;
    // Instance waits arrive both from the run's own WaitForInstances steps and
    // as `instances` wakes returned through a suspension.
    let mut instance_waits = instance_waits.to_vec();
    for wake in wakes {
        if let runtara_component_host::lifecycle::WorkflowWake::Instances(id) = wake
            && !instance_waits.contains(id)
        {
            instance_waits.push(id.clone());
        }
    }
    let instance_waits = instance_waits.as_slice();
    let deadline_ms = earliest_wake_deadline_ms(wakes);
    use runtara_core::lifecycle::{Decision, ParkReason, ParkRequest, TransitionOutcome};
    if deadline_ms.is_none() && !has_on_signal_wake(wakes) && instance_waits.is_empty() {
        // Pure on-resume: already handled by the ack path.
        return Ok(TransitionOutcome::AlreadyApplied);
    }
    let deadline = deadline_ms
        .and_then(|ms| chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms as i64));
    if deadline_ms.is_some() && deadline.is_none() {
        warn!(
            instance_id,
            ?deadline_ms,
            "Suspend deadline out of range; leaving sleep_until unset"
        );
    }
    let request = ParkRequest {
        reason: if !instance_waits.is_empty() {
            ParkReason::Instances
        } else if has_on_signal_wake(wakes) {
            ParkReason::Signal
        } else {
            ParkReason::Timer
        },
        deadline,
    };
    let signals: Vec<_> = on_signal_checkpoint_ids(wakes)
        .into_iter()
        .map(str::to_owned)
        .collect();
    let targets = runtara_core::persistence::ParkTargets {
        signal_ids: &signals,
        wait_ids: instance_waits,
    };
    let outcome = match lease {
        Some(lease) => persistence.park_execution(lease, request, targets).await?,
        None => match persistence
            .park_instance_on_targets(instance_id, request, targets)
            .await?
        {
            Decision::Applied(_) => TransitionOutcome::Applied,
            Decision::AlreadyApplied => TransitionOutcome::AlreadyApplied,
            Decision::Rejected => TransitionOutcome::Superseded,
        },
    };
    match outcome {
        TransitionOutcome::Superseded => {
            warn!(
                instance_id,
                "Invoke suspend not applied: the run no longer owns its root"
            );
        }
        // Close the arrival-before-park race, including on a retry whose
        // first attempt committed but lost its acknowledgement. Later
        // arrivals observe suspended state and schedule their own immediate
        // wake. Never overwrite it with the timer.
        TransitionOutcome::Applied | TransitionOutcome::AlreadyApplied => {
            if request.reason == ParkReason::Signal {
                wake_if_signal_already_arrived(persistence, instance_id, wakes).await;
            }
        }
    }
    Ok(outcome)
}

fn invoke_metrics_of(result: &runtara_component_host::InvokeRunResult) -> ContainerMetrics {
    ContainerMetrics {
        memory_peak_bytes: Some(result.memory_peak_bytes),
        memory_current_bytes: Some(result.memory_peak_bytes),
        ..Default::default()
    }
}

#[async_trait]
impl Runner for EmbeddedWasmRunner {
    fn runner_type(&self) -> &'static str {
        "wasm-embedded"
    }

    fn links_workflow_stdlib(&self) -> bool {
        true
    }

    async fn test_elsewhere(
        &self,
        test: crate::runner::TestElsewhere,
    ) -> Option<std::result::Result<crate::runner::TestedElsewhere, String>> {
        use runtara_component_host::InvokeExit;
        use runtara_component_host::api_launches::StandaloneControl;
        use runtara_component_host::runtime_host::{CallWithNoRun, RuntimeHost};

        let Ok(permit) = self.run_permits.clone().try_acquire_owned() else {
            return Some(Err("embedded runner is at run capacity".to_owned()));
        };
        let _permit = permit;

        let bytes = match self.artifacts.get(&test.artifact).await {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                return Some(Err(format!(
                    "ephemeral artifact {} not found in artifact store",
                    test.artifact
                )));
            }
            Err(error) => {
                return Some(Err(format!("read ephemeral artifact: {error}")));
            }
        };

        let control = if test.acts_for_tenant {
            StandaloneControl::Tenant
        } else {
            StandaloneControl::Denied
        };

        if let Some(setup) = test.dry_run {
            let prepared = match self.executor.prepare_dry_run_from_bytes(bytes).await {
                Ok(prepared) => prepared,
                Err(error) => {
                    return Some(Err(format!(
                        "prepare dry-run workflow component: {error:#}"
                    )));
                }
            };
            let host = Arc::new(runtara_component_host::dry_run::DryRunHost::new(
                setup,
                test.initial_state,
                test.track_events,
                control,
            ));
            let mut rounds = crate::runner::DryRunRounds::new(Arc::clone(&host));
            loop {
                let runtime_dyn: Arc<dyn RuntimeHost> = host.clone();
                let spec = WorkflowRunSpec {
                    trusted_tenant: Some(test.tenant_id.clone()),
                    trusted_instance: Some(String::new()),
                    env: HashMap::new(),
                    stderr: None,
                    timeout: test.timeout,
                    cancel: None,
                    limits: launch_limits(&self.limits, Some(test.memory_bytes)),
                    runtime: Some(runtime_dyn),
                };
                let run = self
                    .executor
                    .execute_prepared_invoke(&prepared, spec, test.input.clone())
                    .await;
                let round = match run.exit {
                    InvokeExit::Completed(output) => crate::runner::DryRunRound::Completed(output),
                    InvokeExit::Failed(err) => crate::runner::DryRunRound::Failed {
                        code: err.code,
                        message: err.message,
                    },
                    InvokeExit::Suspended(wakes) => crate::runner::DryRunRound::Parked {
                        deadlines: wakes
                            .iter()
                            .filter_map(|wake| match wake {
                                runtara_component_host::lifecycle::WorkflowWake::At(ms) => {
                                    Some(*ms)
                                }
                                _ => None,
                            })
                            .collect(),
                        waits_on_instances: !run.instance_waits.is_empty()
                            || wakes.iter().any(|wake| {
                                matches!(
                                    wake,
                                    runtara_component_host::lifecycle::WorkflowWake::Instances(_)
                                )
                            }),
                    },
                    other => crate::runner::DryRunRound::Failed {
                        code: match other {
                            InvokeExit::Timeout => "TIMEOUT",
                            InvokeExit::Cancelled => "CANCELLED",
                            InvokeExit::CleanupAborted => "CLEANUP_ABORTED",
                            _ => "TRAPPED",
                        }
                        .into(),
                        message: match other {
                            InvokeExit::Trapped { reason } => reason,
                            InvokeExit::Timeout => {
                                format!("dry run exceeded {}s timeout", test.timeout.as_secs())
                            }
                            _ => "the dry run ended early".into(),
                        },
                    },
                };
                if let Some(tested) = rounds.after(round) {
                    return Some(Ok(tested));
                }
            }
        }

        let prepared = match self.executor.prepare_from_bytes(bytes).await {
            Ok(prepared) => prepared,
            Err(error) => {
                return Some(Err(format!(
                    "prepare ephemeral workflow component: {error:#}"
                )));
            }
        };
        let call_runtime = Arc::new(CallWithNoRun::for_ephemeral(
            test.initial_state,
            test.track_events,
            control,
        ));
        let runtime_dyn: Arc<dyn RuntimeHost> = call_runtime.clone();

        let spec = WorkflowRunSpec {
            trusted_tenant: Some(test.tenant_id),
            trusted_instance: Some(String::new()),
            env: HashMap::new(),
            stderr: None,
            timeout: test.timeout,
            cancel: None,
            limits: launch_limits(&self.limits, Some(test.memory_bytes)),
            runtime: Some(runtime_dyn),
        };

        let run = self
            .executor
            .execute_prepared_invoke(&prepared, spec, test.input)
            .await;

        let outcome = match run.exit {
            InvokeExit::Completed(output) => Ok(crate::runner::TestedElsewhere::Completed {
                output,
                state: call_runtime.state_snapshot(),
                events: call_runtime.take_events(),
                dry_run_trace: Vec::new(),
            }),
            InvokeExit::Failed(err) => Ok(crate::runner::TestedElsewhere::Failed {
                code: err.code,
                message: err.message,
                dry_run_trace: Vec::new(),
            }),
            InvokeExit::Suspended(_) => Ok(crate::runner::TestedElsewhere::Failed {
                code: "TEST_SUSPENDED".into(),
                message: "ephemeral calls cannot suspend or sleep".into(),
                dry_run_trace: Vec::new(),
            }),
            InvokeExit::Trapped { reason } => Ok(crate::runner::TestedElsewhere::Failed {
                code: "TRAPPED".into(),
                message: reason,
                dry_run_trace: Vec::new(),
            }),
            InvokeExit::Timeout => Ok(crate::runner::TestedElsewhere::Failed {
                code: "TIMEOUT".into(),
                message: format!(
                    "ephemeral execution exceeded {}s timeout",
                    test.timeout.as_secs()
                ),
                dry_run_trace: Vec::new(),
            }),
            InvokeExit::Cancelled => Ok(crate::runner::TestedElsewhere::Failed {
                code: "CANCELLED".into(),
                message: "ephemeral execution was cancelled".into(),
                dry_run_trace: Vec::new(),
            }),
            InvokeExit::CleanupAborted => Ok(crate::runner::TestedElsewhere::Failed {
                code: "CLEANUP_ABORTED".into(),
                message: "ephemeral execution cleanup timed out".into(),
                dry_run_trace: Vec::new(),
            }),
        };
        Some(outcome)
    }

    fn occupancy(&self) -> Option<RunnerOccupancy> {
        Some(compute_occupancy(
            self.run_limit,
            self.run_permits.available_permits(),
        ))
    }

    fn preparation_occupancy(&self) -> Option<PreparationOccupancy> {
        Some(PreparationOccupancy {
            limit: self.preparation_limit as u64,
            held: self
                .preparation_limit
                .saturating_sub(self.preparation_permits.available_permits())
                as u64,
        })
    }

    async fn try_prepare_launch(&self, options: &LaunchOptions) -> Result<PreparedLaunch> {
        self.prepare_embedded_launch(options).await
    }

    async fn try_launch_detached(&self, options: &LaunchOptions) -> Result<RunnerHandle> {
        let prepared = self.try_prepare_launch(options).await?;
        self.try_launch_prepared_detached(options, prepared).await
    }

    async fn try_launch_prepared_detached(
        &self,
        options: &LaunchOptions,
        prepared: PreparedLaunch,
    ) -> Result<RunnerHandle> {
        if prepared.launch_id() != options.launch_id {
            return Err(RunnerError::StartFailed(
                "prepared launch does not match the requested generation".to_string(),
            ));
        }
        let EmbeddedPreparedLaunch {
            _preparation_slot,
            workflow,
            input,
        } = prepared.take()?;

        // The child compiler already read, hashed, compiled, and returned the
        // exact serialized component held by `workflow`; no parent artifact
        // reread is permitted at this boundary. Releasing preparation before
        // the run permit preserves the strict separation between compiler
        // pressure and active guest capacity.
        drop(_preparation_slot);

        // Capacity is a durable-dispatch decision, never a reason to park a
        // request, trigger worker, or wake worker on a semaphore waiter. Take
        // it before allocating per-run state so an unavailable runner leaves
        // neither a task-registry entry nor a run directory behind.
        let permit =
            Arc::clone(&self.run_permits)
                .try_acquire_owned()
                .map_err(|error| match error {
                    TryAcquireError::NoPermits => RunnerError::CapacityUnavailable,
                    TryAcquireError::Closed => {
                        RunnerError::Other("run semaphore closed".to_string())
                    }
                })?;
        // Queue recovery may reuse a durable launch ID. Every accepted runner
        // handoff needs a distinct identity so an old Stop, grace timer or
        // monitor can never address a later execution of that launch.
        let handle_id = format!("wasm_{}", uuid::Uuid::new_v4());
        let run_slot = RunSlot {
            _permit: permit,
            _hold: self.metrics.as_ref().map(|metrics| metrics.hold("run")),
        };

        let env = self.merged_env(options);
        let cancel: CancelToken = Arc::new(AtomicBool::new(false));
        let task = Arc::new(InstanceTask {
            cancel: Arc::clone(&cancel),
            abort_deadline: tokio::sync::watch::channel(None).0,
            finished: AtomicBool::new(false),
            done: tokio::sync::Notify::new(),
        });
        self.tasks
            .lock()
            .expect("embedded runner task registry poisoned")
            .insert(handle_id.clone(), Arc::clone(&task));
        // One emergency timer per existing run, on a separate task so a
        // guest stuck in cancellation cannot prevent the deadline from firing.
        // The existing completion guard owns and aborts this timer on every exit.
        let abort_timer = task.spawn_abort_timer();
        // Construct this before `tokio::spawn`, not inside the task body. A
        // runtime shutdown can drop an unpolled future immediately after the
        // map insertion; moving the guard into that future still retires the
        // exact map entry in its Drop implementation.
        let completion = TaskCompletionGuard {
            run_slot: Some(run_slot),
            abort_timer: Some(abort_timer.abort_handle()),
            task: Arc::clone(&task),
            registry: Arc::clone(&self.tasks),
            handle_id: handle_id.clone(),
        };

        let metrics = Arc::new(tokio::sync::Mutex::new(ContainerMetrics::default()));

        // The monitor is defense in depth, not the only deadline owner. The
        // embedded component host needs the same finite active deadline so
        // its epoch/watchdog rings cover guest work after the start gate
        // opens. `Duration::MAX` overflows its monotonic HTTP deadline and
        // lets an otherwise healthy gated run panic before it can park.
        let (spec, runtime_host) = self.run_spec(
            options,
            env,
            // Durable prepared launches intentionally do not create a
            // per-run stderr file in the parent. See `prepare_embedded_launch`:
            // a blocked filesystem operation must never retain a preparation
            // or guest slot.
            None,
            options.timeout,
            Some(cancel),
        );

        let executor = Arc::clone(&self.executor);
        let persistence = Arc::clone(&self.persistence);
        let metrics_for_task = Arc::clone(&metrics);
        let task_for_run = Arc::clone(&task);
        let instance_id = options.instance_id.clone();
        let tenant_id = options.tenant_id.clone();
        let launch_id = options.launch_id.clone();
        let invocation_owner = handle_id.clone();
        let exit_reports = Arc::clone(&self.exit_reports);
        let start_gate = options.start_gate.clone();
        let start_confirmation = start_gate.as_ref().map(|gate| {
            Arc::new(GateWorkflowStartConfirmation { gate: gate.clone() })
                as Arc<dyn WorkflowStartConfirmation>
        });
        // The run slot was already claimed without waiting before any per-run
        // allocation. It moves into the task so every completion/error/panic
        // returns capacity and records the optional permit duration together.
        let lifecycle = LaunchLifecycle {
            persistence: Arc::clone(&persistence),
            instance_id: instance_id.clone(),
            tenant_id,
            launch_id,
            invocation_owner,
            start_gate,
            cancel: Arc::clone(&task_for_run.cancel),
            requires_root_lease: false,
            exit_reports,
        };
        runtara_store_postgres::tenant_scope::spawn(async move {
            let _completion = completion;
            let lifecycle_host = Arc::clone(&runtime_host);
            let ran =
                run_launch_lifecycle(lifecycle, lifecycle_host, move |_root_lease| async move {
                    let run = executor
                        .execute_prepared_invoke_with_start_confirmation(
                            &workflow,
                            spec,
                            input,
                            start_confirmation.clone(),
                        )
                        .await;
                    // The return value is the run's only terminal channel:
                    // persist it once, here, before the completion guard drops
                    // and the monitor would record a still-running run as
                    // crashed.
                    publish_terminal(&runtime_host, &instance_id, &run).await;
                    run
                })
                .await;
            if let Some(run) = ran {
                let mut guard = metrics_for_task.lock().await;
                *guard = invoke_metrics_of(&run);
            }
        });

        info!(
            instance_id = %options.instance_id,
            workflow = %options.workflow_digest,
            "Launched embedded workflow run (detached)"
        );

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
        match self.task_of(&handle.handle_id) {
            Some(task) => !task.finished.load(Ordering::SeqCst),
            None => false,
        }
    }

    async fn wait_for_exit(&self, handle: &RunnerHandle, poll_interval: Duration) {
        loop {
            let Some(task) = self.task_of(&handle.handle_id) else {
                return;
            };
            if task.finished.load(Ordering::SeqCst) {
                return;
            }
            // The poll fallback covers the notify-before-wait race; the
            // notified() arm makes the common case prompt.
            tokio::select! {
                _ = task.done.notified() => {}
                _ = tokio::time::sleep(poll_interval.max(Duration::from_millis(50))) => {}
            }
        }
    }

    async fn stop(&self, handle: &RunnerHandle) -> Result<()> {
        if let Some(task) = self.task_of(&handle.handle_id) {
            info!(instance_id = %handle.instance_id, launch_id = %handle.launch_id, "Cancelling embedded workflow run");
            task.cancel.store(true, Ordering::SeqCst);
        }
        Ok(())
    }

    async fn schedule_abort(
        &self,
        handle: &RunnerHandle,
        deadline: tokio::time::Instant,
    ) -> Result<bool> {
        let Some(task) = self.task_of(&handle.handle_id) else {
            return Ok(false);
        };
        Ok(task.schedule_abort(deadline))
    }

    async fn take_exit_report(&self, handle: &RunnerHandle) -> Option<RunExitReport> {
        self.exit_reports
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&handle.handle_id)
    }

    async fn collect_result(
        &self,
        handle: &RunnerHandle,
    ) -> (Option<Value>, Option<String>, ContainerMetrics) {
        // Output is read from runtara-core by the container monitor, not from
        // files. collect_result only provides stderr for diagnostics.
        let stderr = common::load_stderr(
            &self.config.data_dir,
            &handle.tenant_id,
            &handle.instance_id,
            &handle.launch_id,
        )
        .await;

        let metrics = if let Some(metrics) = &handle.metrics {
            metrics.lock().await.clone()
        } else {
            ContainerMetrics::default()
        };

        (None, stderr, metrics)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        InstanceTask, RunSlot, TaskCompletionGuard, TaskRegistry, compute_occupancy, launch_limits,
        remove_task_if_current,
    };
    use runtara_component_host::WorkflowLimits;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use std::time::Instant;

    fn abort_test_task() -> Arc<InstanceTask> {
        Arc::new(InstanceTask {
            cancel: Arc::new(AtomicBool::new(false)),
            abort_deadline: tokio::sync::watch::channel(None).0,
            finished: AtomicBool::new(false),
            done: tokio::sync::Notify::new(),
        })
    }

    #[test]
    fn workflow_memory_setting_narrows_but_never_raises_the_ceiling() {
        let ceiling = WorkflowLimits {
            max_memory_bytes: 1024,
            max_table_elements: 10,
        };
        assert_eq!(launch_limits(&ceiling, None).max_memory_bytes, 1024);
        assert_eq!(launch_limits(&ceiling, Some(512)).max_memory_bytes, 512);
        assert_eq!(launch_limits(&ceiling, Some(4096)).max_memory_bytes, 1024);
        assert_eq!(launch_limits(&ceiling, Some(512)).max_table_elements, 10);
    }

    #[tokio::test(start_paused = true)]
    async fn abort_timer_waits_for_request_and_never_extends_grace() {
        let task = abort_test_task();
        let timer = task.spawn_abort_timer();
        tokio::time::advance(Duration::from_secs(600)).await;
        assert!(!task.cancel.load(Ordering::SeqCst));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        assert!(task.schedule_abort(deadline));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(59)).await;
        assert!(!task.cancel.load(Ordering::SeqCst));
        assert!(task.schedule_abort(deadline + Duration::from_secs(600)));
        assert!(!task.cancel.load(Ordering::SeqCst));
        tokio::time::advance(Duration::from_secs(1)).await;
        timer.await.unwrap();
        assert!(task.cancel.load(Ordering::SeqCst));
        assert_eq!(tokio::time::Instant::now(), deadline);
    }

    #[tokio::test(start_paused = true)]
    async fn abort_timer_accepts_shorter_zero_and_elapsed_deadlines() {
        for grace in [Duration::from_secs(10), Duration::ZERO] {
            let task = abort_test_task();
            let timer = task.spawn_abort_timer();
            let now = tokio::time::Instant::now();
            assert!(task.schedule_abort(now + Duration::from_secs(600)));
            tokio::task::yield_now().await;
            assert!(task.schedule_abort(now + grace));
            timer.await.unwrap();
            assert_eq!(tokio::time::Instant::now(), now + grace);
            assert!(task.cancel.load(Ordering::SeqCst));
        }
        let task = abort_test_task();
        let elapsed = tokio::time::Instant::now();
        tokio::time::advance(Duration::from_secs(1)).await;
        // Also covers a deadline stored before the timer's first poll.
        assert!(task.schedule_abort(elapsed));
        task.spawn_abort_timer().await.unwrap();
        assert!(task.cancel.load(Ordering::SeqCst));
        assert_eq!(
            tokio::time::Instant::now(),
            elapsed + Duration::from_secs(1)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn completed_run_retires_timer_and_cannot_abort_replacement() {
        let task = abort_test_task();
        let timer = task.spawn_abort_timer();
        task.schedule_abort(tokio::time::Instant::now() + Duration::from_secs(60));
        tokio::task::yield_now().await;
        let registry: TaskRegistry = Arc::new(Mutex::new(HashMap::new()));
        let replacement = abort_test_task();
        registry
            .lock()
            .unwrap()
            .insert("same-launch".into(), replacement.clone());
        let (slot, permits) = completion_test_slot("same-launch");
        let completion = TaskCompletionGuard {
            run_slot: Some(slot),
            abort_timer: Some(timer.abort_handle()),
            task: task.clone(),
            registry: registry.clone(),
            handle_id: "same-launch".into(),
        };
        drop(completion);
        assert!(timer.await.unwrap_err().is_cancelled());
        tokio::time::advance(Duration::from_secs(600)).await;
        assert!(!task.schedule_abort(tokio::time::Instant::now()));
        assert!(!task.cancel.load(Ordering::SeqCst));
        assert!(!replacement.cancel.load(Ordering::SeqCst));
        assert!(Arc::ptr_eq(
            registry.lock().unwrap().get("same-launch").unwrap(),
            &replacement
        ));
        assert_eq!(permits.available_permits(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn abort_timer_does_not_keep_a_disappeared_run_alive() {
        let task = abort_test_task();
        let weak = Arc::downgrade(&task);
        let timer = task.spawn_abort_timer();
        task.schedule_abort(tokio::time::Instant::now() + Duration::from_secs(600));
        tokio::task::yield_now().await;
        let before = tokio::time::Instant::now();
        drop(task);
        timer.await.unwrap();
        assert!(weak.upgrade().is_none());
        assert_eq!(tokio::time::Instant::now(), before);
    }

    #[test]
    fn capacity_reading_is_bounded() {
        assert_eq!(compute_occupancy(16, 16).held, 0);
        assert_eq!(compute_occupancy(8, 0).held, 8);
        assert_eq!(compute_occupancy(4, 9).held, 0);
    }

    #[tokio::test]
    async fn panic_returns_capacity_with_telemetry_disabled() {
        let (slot, permits) = completion_test_slot("panic");
        assert_eq!(permits.available_permits(), 0);
        let task = tokio::spawn(async move {
            let _slot = slot;
            panic!("simulated failure");
        });
        assert!(task.await.is_err());
        assert_eq!(permits.available_permits(), 1);
    }

    #[test]
    fn stale_task_cleanup_cannot_remove_a_replacement_generation() {
        let registry: TaskRegistry = Arc::new(Mutex::new(HashMap::new()));
        let old = Arc::new(InstanceTask {
            cancel: Arc::new(AtomicBool::new(false)),
            abort_deadline: tokio::sync::watch::channel(None).0,
            finished: AtomicBool::new(false),
            done: tokio::sync::Notify::new(),
        });
        let replacement = Arc::new(InstanceTask {
            cancel: Arc::new(AtomicBool::new(false)),
            abort_deadline: tokio::sync::watch::channel(None).0,
            finished: AtomicBool::new(false),
            done: tokio::sync::Notify::new(),
        });

        registry
            .lock()
            .expect("registry")
            .insert("launch-current".to_string(), Arc::clone(&replacement));

        // This is the stop-then-immediate-resume race: an old task's deferred
        // cleanup reaches the map after a newer attempt owns the same logical
        // slot. Pointer comparison must leave the replacement visible.
        remove_task_if_current(&registry, "launch-current", &old);

        let current = registry
            .lock()
            .expect("registry")
            .get("launch-current")
            .cloned()
            .expect("replacement remains registered");
        assert!(Arc::ptr_eq(&current, &replacement));
    }

    fn completion_test_slot(_launch: &str) -> (RunSlot, Arc<tokio::sync::Semaphore>) {
        let permits = Arc::new(tokio::sync::Semaphore::new(1));
        let slot = RunSlot {
            _permit: permits.clone().try_acquire_owned().unwrap(),
            _hold: None,
        };
        (slot, permits)
    }

    #[test]
    fn completion_is_never_visible_before_run_capacity_returns() {
        let registry: TaskRegistry = Arc::new(Mutex::new(HashMap::new()));
        let task = Arc::new(InstanceTask {
            cancel: Arc::new(AtomicBool::new(false)),
            abort_deadline: tokio::sync::watch::channel(None).0,
            finished: AtomicBool::new(false),
            done: tokio::sync::Notify::new(),
        });
        registry
            .lock()
            .unwrap()
            .insert("ordered".into(), task.clone());
        let (run_slot, permits) = completion_test_slot("ordered");
        let completion = TaskCompletionGuard {
            abort_timer: None,
            run_slot: Some(run_slot),
            task: task.clone(),
            registry: registry.clone(),
            handle_id: "ordered".into(),
        };
        // Freeze handle removal immediately after its finished flag is set.
        // This exposes the precise publication window without timing a tiny
        // race between the task finishing and its permit's later destruction.
        let hold = registry.lock().unwrap();
        let dropping = std::thread::spawn(move || drop(completion));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !task.finished.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < deadline,
                "completion flag was never published"
            );
            std::thread::yield_now();
        }
        let available_at_publication = permits.available_permits();
        drop(hold);
        dropping.join().unwrap();
        assert_eq!(
            available_at_publication, 1,
            "exit publication must follow permit return"
        );
    }

    #[tokio::test]
    async fn panicking_task_still_retires_its_runner_handle() {
        let registry: TaskRegistry = Arc::new(Mutex::new(HashMap::new()));
        let task = Arc::new(InstanceTask {
            cancel: Arc::new(AtomicBool::new(false)),
            abort_deadline: tokio::sync::watch::channel(None).0,
            finished: AtomicBool::new(false),
            done: tokio::sync::Notify::new(),
        });
        registry
            .lock()
            .expect("registry")
            .insert("launch-doomed".to_string(), Arc::clone(&task));
        let (run_slot, permits) = completion_test_slot("launch-doomed");
        let guard = TaskCompletionGuard {
            abort_timer: None,
            run_slot: Some(run_slot),
            task: Arc::clone(&task),
            registry: Arc::clone(&registry),
            handle_id: "launch-doomed".to_string(),
        };

        let join = tokio::spawn(async move {
            let _guard = guard;
            panic!("runner task panicked before its manual cleanup tail");
        });
        assert!(join.await.is_err(), "test task must panic");
        assert_eq!(permits.available_permits(), 1);
        assert!(task.finished.load(Ordering::SeqCst));
        assert!(
            registry.lock().expect("registry").is_empty(),
            "RAII cleanup must retire the exact task entry during unwind"
        );
    }

    #[test]
    fn unpolled_task_future_still_retires_its_runner_handle() {
        let registry: TaskRegistry = Arc::new(Mutex::new(HashMap::new()));
        let task = Arc::new(InstanceTask {
            cancel: Arc::new(AtomicBool::new(false)),
            abort_deadline: tokio::sync::watch::channel(None).0,
            finished: AtomicBool::new(false),
            done: tokio::sync::Notify::new(),
        });
        registry
            .lock()
            .expect("registry")
            .insert("launch-never-polled".to_string(), Arc::clone(&task));
        // This mirrors production: construct the guard before `tokio::spawn`
        // moves it into the task future. Dropping that future before its first
        // poll is what runtime shutdown does for a just-spawned task.
        let (run_slot, permits) = completion_test_slot("launch-never-polled");
        let completion = TaskCompletionGuard {
            abort_timer: None,
            run_slot: Some(run_slot),
            task: Arc::clone(&task),
            registry: Arc::clone(&registry),
            handle_id: "launch-never-polled".to_string(),
        };
        let never_polled = async move {
            let _completion = completion;
            std::future::pending::<()>().await;
        };

        drop(never_polled);
        assert_eq!(permits.available_permits(), 1);

        assert!(task.finished.load(Ordering::SeqCst));
        assert!(
            registry.lock().expect("registry").is_empty(),
            "dropping an unpolled task future must retire the exact task entry"
        );
    }

    /// The advisory bound check must fire only when the setting cannot fit.
    ///
    /// It exists because raising `RUNTARA_MAX_CONCURRENT_RUNS` for throughput
    /// presents as a memory leak rather than as a setting: memory climbs, and
    /// the kernel kills the process minutes later, far from the change.
    #[test]
    fn run_bound_warning_tracks_host_memory() {
        // Whatever this host reports, a bound of one must fit and an absurd one
        // must not; the warning itself is a log line, so this pins the maths
        // that decides it rather than the emission.
        if let Some(total) = super::host_memory_bytes() {
            assert!(total > 0, "a readable MemTotal must be positive");
            let fits = super::OBSERVED_BYTES_PER_RUN <= total;
            assert!(fits, "one run must fit in any host this can run on");

            let absurd = (total / super::OBSERVED_BYTES_PER_RUN) as usize + 2;
            assert!(
                (absurd as u64).saturating_mul(super::OBSERVED_BYTES_PER_RUN) > total,
                "a bound past the host's memory must be recognised as too large"
            );
        }
        // Must not panic regardless of platform or how large the value is.
        super::warn_if_run_bound_exceeds_memory(1);
        super::warn_if_run_bound_exceeds_memory(usize::MAX);
    }

    use super::*;
    #[cfg(feature = "db-integration-tests")]
    use crate::test_support;
    use runtara_component_host::lifecycle::{SignalWait, WorkflowWake};

    #[test]
    fn earliest_wake_deadline_is_the_min_timed_wake() {
        // Re-invoke-on-ANY: the scheduler must relaunch at the EARLIEST wake.
        let wakes = vec![
            WorkflowWake::At(300),
            WorkflowWake::OnSignal(SignalWait {
                checkpoint_id: "sig".into(),
                deadline_ms: Some(120),
            }),
            WorkflowWake::OnResume,
        ];
        assert_eq!(earliest_wake_deadline_ms(&wakes), Some(120));
    }

    #[test]
    fn earliest_wake_deadline_is_none_when_all_deadline_less() {
        let wakes = vec![
            WorkflowWake::OnResume,
            WorkflowWake::OnSignal(SignalWait {
                checkpoint_id: "sig".into(),
                deadline_ms: None,
            }),
        ];
        assert_eq!(earliest_wake_deadline_ms(&wakes), None);
    }

    /// A guest never receives a runtime address, even when the free-form
    /// launch environment carries one.
    #[tokio::test]
    async fn no_guest_env_holds_a_runtime_address() {
        let runner = super::EmbeddedWasmRunner::new(
            super::WorkflowRunnerConfig {
                data_dir: std::env::temp_dir(),
                default_timeout: Duration::from_secs(30),
                skip_cert_verification: false,
            },
            Arc::new(runtara_core::persistence::memory::InMemoryPersistence::new()),
            Arc::new(runtara_artifact_store::FilesystemArtifactStore::new(
                std::env::temp_dir().join("runtara-unused-artifacts"),
            )),
        )
        .expect("runner builds");
        let mut options = super::LaunchOptions {
            launch_id: "launch-env".into(),
            instance_id: "instance-env".into(),
            tenant_id: "tenant-env".into(),
            workflow_digest: runtara_artifact_store::Digest::of(b"workflow"),
            preparation_attempt: None,
            preparation_deadline: None,
            input: serde_json::Value::Null,
            timeout: Duration::from_secs(30),
            checkpoint_id: Some("checkpoint-env".into()),
            env: HashMap::new(),
            prepersisted_input: None,
            launch_kind: crate::launch_queue::LaunchKind::Start,
            start_gate: None,
            memory_limit_bytes: None,
        };
        let env = runner.merged_env(&options);
        assert!(!env.contains_key(super::common::RUNTIME_URL_ENV), "{env:?}");
        assert_eq!(
            env.get("RUNTARA_INSTANCE_ID").map(String::as_str),
            Some("instance-env")
        );

        options.env = HashMap::from([
            (
                super::common::RUNTIME_URL_ENV.to_string(),
                "http://127.0.0.1:8003".to_string(),
            ),
            ("CUSTOM".to_string(), "kept".to_string()),
        ]);
        let env = runner.merged_env(&options);
        assert!(!env.contains_key(super::common::RUNTIME_URL_ENV), "{env:?}");
        assert_eq!(env.get("CUSTOM").map(String::as_str), Some("kept"));
    }

    /// A timed signal wait parks until its stored persistence deadline, not the
    /// guest's skewed clock; waits without a managed record keep theirs.
    #[tokio::test]
    async fn timed_signal_parks_use_the_stored_persistence_deadline() {
        use runtara_core::domain::InstanceStatus;
        use runtara_core::persistence::{
            inputs::{InputAuthority, InputRequestSpec},
            memory::InMemoryPersistence,
        };
        let persistence = InMemoryPersistence::new();
        persistence
            .register_instance("park", "tenant")
            .await
            .unwrap();
        persistence
            .update_instance_status("park", InstanceStatus::Running, None)
            .await
            .unwrap();
        let stored = chrono::DateTime::from_timestamp_millis(1_900_000_000_000).unwrap();
        persistence
            .input_requests()
            .unwrap()
            .register_input(
                &InputAuthority::Root {
                    tenant_id: "tenant".into(),
                    instance_id: "park".into(),
                },
                &InputRequestSpec {
                    signal_id: "managed".into(),
                    response_schema: None,
                    metadata: serde_json::json!({}),
                    deadline: Some(stored),
                    on_timeout: Default::default(),
                },
            )
            .await
            .unwrap();
        let wakes = vec![
            // The guest's clock ran 3s behind persistence.
            WorkflowWake::OnSignal(SignalWait {
                checkpoint_id: "managed".into(),
                deadline_ms: Some(1_899_999_997_000),
            }),
            WorkflowWake::OnSignal(SignalWait {
                checkpoint_id: "raw".into(),
                deadline_ms: Some(1_950_000_000_000),
            }),
            WorkflowWake::At(1_960_000_000_000),
        ];
        let rebased = with_persistence_input_deadlines(&persistence, "park", &wakes).await;
        let deadlines: Vec<_> = rebased
            .iter()
            .map(|wake| match wake {
                WorkflowWake::OnSignal(wait) => wait.deadline_ms,
                WorkflowWake::At(ms) => Some(*ms),
                WorkflowWake::OnResume | WorkflowWake::Instances(_) => None,
            })
            .collect();
        assert_eq!(
            deadlines,
            [
                Some(1_900_000_000_000),
                Some(1_950_000_000_000),
                Some(1_960_000_000_000)
            ]
        );
    }

    #[cfg(feature = "db-integration-tests")]
    async fn running_instance() -> (Arc<dyn Persistence>, String) {
        test_support::running_instance("park").await
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn park_stamps_suspended_and_sleep_until_for_a_timed_wake() {
        let (persistence, instance_id) = running_instance().await;
        let deadline_ms = 1_900_000_000_000u64; // a fixed absolute epoch-ms
        park_invoke_suspend(
            persistence.as_ref(),
            &instance_id,
            None,
            &[WorkflowWake::At(deadline_ms)],
            &[],
        )
        .await
        .unwrap();

        let inst = persistence
            .get_instance(&instance_id)
            .await
            .expect("get")
            .expect("instance exists");
        assert_eq!(inst.status, CoreInstanceStatus::Suspended);
        assert_eq!(
            inst.wake_reason,
            Some(runtara_core::domain::WakeReason::Timer)
        );
        assert_eq!(
            inst.sleep_until.map(|dt| dt.timestamp_millis() as u64),
            Some(deadline_ms),
            "sleep_until must be the wake deadline so the wake scan selects it"
        );
        assert_eq!(
            inst.termination_reason.as_deref(),
            Some("sleeping"),
            "a pure timed park is scheduler-woken, never signal-woken"
        );
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn park_leaves_a_deadline_less_suspend_untouched() {
        // on-resume (breakpoint/drain pause) already recorded suspended via its
        // ack; park must NOT stamp a premature sleep_until that would wake it.
        let (persistence, instance_id) = running_instance().await;
        park_invoke_suspend(
            persistence.as_ref(),
            &instance_id,
            None,
            &[WorkflowWake::OnResume],
            &[],
        )
        .await
        .unwrap();

        let inst = persistence
            .get_instance(&instance_id)
            .await
            .expect("get")
            .expect("instance exists");
        assert_eq!(
            inst.status,
            CoreInstanceStatus::Running,
            "no timed wake => no status change"
        );
        assert!(
            inst.sleep_until.is_none(),
            "no timed wake => no sleep_until stamp"
        );
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn park_marks_deadline_less_on_signal_suspended_without_sleep() {
        // A no-timeout wait: parked suspended so the custom-signal waker can
        // find it, but with NO sleep_until (the waker stamps it on arrival).
        let (persistence, instance_id) = running_instance().await;
        park_invoke_suspend(
            persistence.as_ref(),
            &instance_id,
            None,
            &[WorkflowWake::OnSignal(SignalWait {
                checkpoint_id: "wait-sig".into(),
                deadline_ms: None,
            })],
            &[],
        )
        .await
        .unwrap();

        let inst = persistence
            .get_instance(&instance_id)
            .await
            .expect("get")
            .expect("instance exists");
        assert_eq!(
            inst.status,
            CoreInstanceStatus::Suspended,
            "on-signal parks as suspended"
        );
        assert!(
            inst.sleep_until.is_none(),
            "a deadline-less on-signal wait relies on the waker, not sleep_until"
        );
        assert_eq!(
            inst.termination_reason.as_deref(),
            Some(WAITING_SIGNAL_TERMINATION),
            "the waker must be able to distinguish this park from a pause suspend"
        );
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn park_self_wakes_when_the_signal_beat_the_suspend_write() {
        // The lost-wakeup window: `handle_send_custom_signal` inserts the row and
        // calls `wake_suspended_on_signal`, which no-ops while the instance is
        // still `running` — which it is, right up until the write inside
        // `park_invoke_suspend`. For a wait with NO timeout there is no other
        // wake path, so without the re-check the instance would sit suspended
        // forever with its signal already in the table.
        let (persistence, instance_id) = running_instance().await;
        persistence
            .put_custom_signal(&instance_id, "raced-sig", b"{}")
            .await
            .expect("insert signal");

        park_invoke_suspend(
            persistence.as_ref(),
            &instance_id,
            None,
            &[WorkflowWake::OnSignal(SignalWait {
                checkpoint_id: "raced-sig".into(),
                deadline_ms: None,
            })],
            &[],
        )
        .await
        .unwrap();

        let inst = persistence
            .get_instance(&instance_id)
            .await
            .expect("get")
            .expect("instance exists");
        assert_eq!(inst.status, CoreInstanceStatus::Suspended);
        assert_eq!(
            inst.wake_reason,
            Some(runtara_core::domain::WakeReason::CustomSignal)
        );
        assert!(
            inst.sleep_until.is_some(),
            "a signal already present at park time must self-wake the instance, \
             not strand it waiting for a waker that already ran"
        );
        // Non-destructive: the replayed guest still observes the signal.
        assert!(
            persistence
                .get_custom_signal(&instance_id, "raced-sig")
                .await
                .expect("read signal")
                .is_some(),
            "the self-wake must not consume the signal the replay needs"
        );
    }

    /// The park committed but its acknowledgement was lost, so the
    /// arrival-before-park re-check never ran. The owned retry is recognised
    /// as already parked and still runs the re-check: the run wakes.
    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn an_owned_park_retry_after_a_lost_ack_still_wakes_on_an_early_signal() {
        use runtara_core::lifecycle::{ParkReason, ParkRequest, TransitionOutcome};
        let (persistence, instance_id) = running_instance().await;
        let tenant = persistence
            .get_instance_meta(&instance_id)
            .await
            .unwrap()
            .unwrap()
            .tenant_id;
        let lease = persistence
            .invocation_fences()
            .unwrap()
            .claim_invocation_lease(&tenant, &instance_id, "runner-a", None)
            .await
            .unwrap();
        persistence
            .put_custom_signal(&instance_id, "early-sig", b"{}")
            .await
            .unwrap();
        // First attempt: committed, acknowledgement lost before the re-check.
        let signals = ["early-sig".to_string()];
        assert_eq!(
            persistence
                .park_execution(
                    &lease,
                    ParkRequest {
                        reason: ParkReason::Signal,
                        deadline: None,
                    },
                    runtara_core::persistence::ParkTargets {
                        signal_ids: &signals,
                        wait_ids: &[],
                    },
                )
                .await
                .unwrap(),
            TransitionOutcome::Applied
        );
        assert!(
            persistence
                .get_instance(&instance_id)
                .await
                .unwrap()
                .unwrap()
                .sleep_until
                .is_none(),
            "without the re-check the run would wait for a waker that already ran"
        );

        let retried = park_invoke_suspend(
            persistence.as_ref(),
            &instance_id,
            Some(&lease),
            &[WorkflowWake::OnSignal(SignalWait {
                checkpoint_id: "early-sig".into(),
                deadline_ms: None,
            })],
            &[],
        )
        .await
        .unwrap();
        assert_eq!(retried, TransitionOutcome::AlreadyApplied);
        let inst = persistence
            .get_instance(&instance_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(inst.status, CoreInstanceStatus::Suspended);
        assert_eq!(
            inst.wake_reason,
            Some(runtara_core::domain::WakeReason::CustomSignal)
        );
        assert!(
            inst.sleep_until.is_some(),
            "the retry must self-wake the run"
        );
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn park_leaves_sleep_unset_when_no_signal_has_arrived_yet() {
        // The ordinary case must be untouched by the re-check above.
        let (persistence, instance_id) = running_instance().await;
        park_invoke_suspend(
            persistence.as_ref(),
            &instance_id,
            None,
            &[WorkflowWake::OnSignal(SignalWait {
                checkpoint_id: "quiet-sig".into(),
                deadline_ms: None,
            })],
            &[],
        )
        .await
        .unwrap();

        let inst = persistence
            .get_instance(&instance_id)
            .await
            .expect("get")
            .expect("instance exists");
        assert_eq!(inst.status, CoreInstanceStatus::Suspended);
        assert!(
            inst.sleep_until.is_none(),
            "with no signal present the waker remains the sole wake path"
        );
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn park_never_overwrites_a_terminal_status() {
        // A malformed guest that reported terminal complete and THEN returned
        // outcome::suspended must not be resurrected (and must not be
        // scheduled for a wake) — the same if_running guard the event path's
        // suspend uses.
        let (persistence, instance_id) = running_instance().await;
        persistence
            .complete_instance(
                runtara_core::persistence::CompleteInstanceParams::new(
                    &instance_id,
                    CoreInstanceStatus::Completed,
                )
                .if_running(),
            )
            .await
            .expect("complete");

        park_invoke_suspend(
            persistence.as_ref(),
            &instance_id,
            None,
            &[WorkflowWake::At(1_900_000_000_000u64)],
            &[],
        )
        .await
        .unwrap();

        let inst = persistence
            .get_instance(&instance_id)
            .await
            .expect("get")
            .expect("instance exists");
        assert_eq!(
            inst.status,
            CoreInstanceStatus::Completed,
            "a terminal status must survive a late suspend return"
        );
        assert!(
            inst.sleep_until.is_none(),
            "a rejected park must not schedule a wake for a completed instance"
        );
    }

    /// The run's registered instance waits park it `waiting_instances` on
    /// its timed wake (the wait's deadline): the timer stays the fallback,
    /// and the target finishing wakes the run at once, in its own commit.
    /// A wait that already resolved wakes the run from the park itself.
    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn park_attaches_instance_waits_and_a_finish_wakes_the_run() {
        use runtara_core::persistence::waits::{WaitMode, WaitSpec};
        let (persistence, waiter) = running_instance().await;
        let tenant = persistence
            .get_instance(&waiter)
            .await
            .unwrap()
            .unwrap()
            .tenant_id;
        let register_child = |name: &str| format!("{waiter}-{name}");
        let children = [register_child("a"), register_child("b")];
        for child in &children {
            persistence
                .try_register_child_instance(
                    child,
                    &tenant,
                    None,
                    None,
                    &runtara_core::persistence::ParentLink {
                        parent_instance_id: waiter.clone(),
                        parent_close_policy: "cancel".into(),
                        admitted_at: chrono::Utc::now(),
                    },
                )
                .await
                .unwrap();
            persistence
                .update_instance_status(child, CoreInstanceStatus::Running, None)
                .await
                .unwrap();
        }
        let waits = persistence.instance_waits().expect("instance waits");
        waits
            .register_or_evaluate(
                &tenant,
                &waiter,
                "op-wait",
                &WaitSpec::new(children.iter().cloned(), WaitMode::Any, None),
            )
            .await
            .unwrap();
        let deadline_ms = 1_960_000_000_000u64;
        park_invoke_suspend(
            persistence.as_ref(),
            &waiter,
            None,
            &[WorkflowWake::At(deadline_ms)],
            &["op-wait".to_string()],
        )
        .await
        .unwrap();
        let parked = persistence.get_instance(&waiter).await.unwrap().unwrap();
        assert_eq!(parked.status, CoreInstanceStatus::Suspended);
        assert_eq!(
            parked.termination_reason.as_deref(),
            Some("waiting_instances")
        );
        assert_eq!(
            parked.sleep_until.map(|at| at.timestamp_millis() as u64),
            Some(deadline_ms),
            "the wait's deadline is the timed fallback"
        );
        persistence
            .complete_instance(runtara_core::persistence::CompleteInstanceParams::new(
                &children[1],
                CoreInstanceStatus::Completed,
            ))
            .await
            .unwrap();
        let woken = persistence.get_instance(&waiter).await.unwrap().unwrap();
        assert_eq!(
            woken.wake_reason,
            Some(runtara_core::domain::WakeReason::InstancesTerminal)
        );
        assert!(woken.sleep_until.is_some_and(|at| at <= chrono::Utc::now()));

        // Relaunched and parked again on the now-resolved wait: the park
        // wakes it by itself.
        persistence
            .update_instance_status(
                &waiter,
                CoreInstanceStatus::Running,
                Some(chrono::Utc::now()),
            )
            .await
            .unwrap();
        park_invoke_suspend(
            persistence.as_ref(),
            &waiter,
            None,
            &[WorkflowWake::At(deadline_ms)],
            &["op-wait".to_string()],
        )
        .await
        .unwrap();
        let again = persistence.get_instance(&waiter).await.unwrap().unwrap();
        assert_eq!(again.status, CoreInstanceStatus::Suspended);
        assert_eq!(
            again.wake_reason,
            Some(runtara_core::domain::WakeReason::InstancesTerminal)
        );
        assert!(again.sleep_until.is_some_and(|at| at <= chrono::Utc::now()));
        let mut ids = children.to_vec();
        ids.push(waiter);
        persistence.delete_instances_batch(&ids).await.unwrap();
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn park_stamps_on_signal_timeout_deadline_as_the_fallback() {
        let (persistence, instance_id) = running_instance().await;
        let deadline_ms = 1_950_000_000_000u64;
        park_invoke_suspend(
            persistence.as_ref(),
            &instance_id,
            None,
            &[WorkflowWake::OnSignal(SignalWait {
                checkpoint_id: "wait-sig".into(),
                deadline_ms: Some(deadline_ms),
            })],
            &[],
        )
        .await
        .unwrap();

        let inst = persistence
            .get_instance(&instance_id)
            .await
            .expect("get")
            .expect("instance exists");
        assert_eq!(inst.status, CoreInstanceStatus::Suspended);
        assert_eq!(
            inst.sleep_until.map(|dt| dt.timestamp_millis() as u64),
            Some(deadline_ms),
            "an on-signal timeout is the fallback wake if the signal never arrives"
        );
    }

    /// A running instance on the real database.
    #[cfg(feature = "db-integration-tests")]
    async fn backstop_fixture() -> (Arc<dyn Persistence>, String) {
        test_support::running_instance("backstop").await
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn cleanup_abort_records_unclean_failure_or_cancel_without_acknowledgement() {
        for requested_cancel in [false, true] {
            let (persistence, id) = backstop_fixture().await;
            if requested_cancel {
                persistence
                    .insert_signal(&id, runtara_core::domain::SignalType::Cancel, b"")
                    .await
                    .unwrap();
            }
            record_cleanup_aborted_exit(&persistence, &id, None).await;
            let after = persistence.get_instance(&id).await.unwrap().unwrap();
            assert_eq!(
                after.status,
                if requested_cancel {
                    CoreInstanceStatus::Cancelled
                } else {
                    CoreInstanceStatus::Failed
                }
            );
            assert_eq!(after.termination_reason.as_deref(), Some("aborted"));
            assert!(
                after
                    .error
                    .as_deref()
                    .unwrap()
                    .contains("cleanup grace expired")
            );
            assert!(after.finished_at.is_some());
            let pending = persistence.get_pending_signal(&id).await.unwrap();
            if requested_cancel {
                assert!(pending.unwrap().acknowledged_at.is_none());
            } else {
                assert!(pending.is_none());
            }
        }
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn cleanup_abort_preserves_accepted_terminal_outcomes() {
        for status in [
            CoreInstanceStatus::Completed,
            CoreInstanceStatus::Failed,
            CoreInstanceStatus::Cancelled,
        ] {
            let (persistence, id) = backstop_fixture().await;
            persistence
                .complete_instance(
                    CompleteInstanceParams::new(&id, status)
                        .with_output(b"accepted output")
                        .with_error("accepted error")
                        .with_termination("crashed", Some(9)),
                )
                .await
                .unwrap();
            let before = persistence.get_instance(&id).await.unwrap().unwrap();
            record_cleanup_aborted_exit(&persistence, &id, None).await;
            let after = persistence.get_instance(&id).await.unwrap().unwrap();
            assert_eq!(after.status, before.status);
            assert_eq!(after.output, before.output);
            assert_eq!(after.error, before.error);
            assert_eq!(after.finished_at, before.finished_at);
            assert_eq!(after.termination_reason, before.termination_reason);
            assert_eq!(after.exit_code, before.exit_code);
        }
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn unacknowledged_cancel_preserves_accepted_terminal_outcomes() {
        for status in [
            CoreInstanceStatus::Completed,
            CoreInstanceStatus::Failed,
            CoreInstanceStatus::Cancelled,
        ] {
            let (persistence, id) = backstop_fixture().await;
            persistence
                .insert_signal(&id, runtara_core::domain::SignalType::Cancel, b"")
                .await
                .unwrap();
            persistence
                .complete_instance(
                    CompleteInstanceParams::new(&id, status)
                        .with_output(b"result")
                        .with_error("error")
                        .with_termination("crashed", Some(9)),
                )
                .await
                .unwrap();
            let before = persistence.get_instance(&id).await.unwrap().unwrap();
            record_unacknowledged_cancel_exit(&persistence, &id, None).await;
            let after = persistence.get_instance(&id).await.unwrap().unwrap();
            assert_eq!(after.status, status);
            assert_eq!(after.output, before.output);
            assert_eq!(after.error, before.error);
            assert_eq!(after.finished_at, before.finished_at);
            assert_eq!(after.termination_reason, before.termination_reason);
            assert_eq!(after.exit_code, before.exit_code);
            assert!(
                persistence
                    .get_pending_signal(&id)
                    .await
                    .unwrap()
                    .unwrap()
                    .acknowledged_at
                    .is_none()
            );
        }
    }

    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn unacknowledged_cancel_exit_does_not_fabricate_a_guest_receipt() {
        let (persistence, id) = backstop_fixture().await;
        persistence
            .insert_signal(&id, runtara_core::domain::SignalType::Cancel, b"")
            .await
            .unwrap();
        let command = persistence.get_pending_signal(&id).await.unwrap().unwrap();
        record_unacknowledged_cancel_exit(&persistence, &id, None).await;
        let after = persistence.get_instance(&id).await.unwrap().unwrap();
        assert_eq!(after.status, CoreInstanceStatus::Cancelled);
        assert_eq!(after.termination_reason.as_deref(), Some("aborted"));
        assert!(after.finished_at.is_some());
        let pending = persistence.get_pending_signal(&id).await.unwrap().unwrap();
        assert_eq!(pending.command_id, command.command_id);
        assert!(pending.acknowledged_at.is_none());
        record_unacknowledged_cancel_exit(&persistence, &id, None).await;
        assert_eq!(
            persistence
                .get_instance(&id)
                .await
                .unwrap()
                .unwrap()
                .finished_at,
            after.finished_at
        );
    }

    /// A backstop keyed on the row's mere presence would re-cancel a run whose
    /// guest handled the signal correctly and then finished. Pins both halves of
    /// the defence: the query filters acknowledged rows, and the caller checks
    /// `acknowledged_at` anyway.
    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn an_acknowledged_cancel_does_not_re_cancel_a_finished_run() {
        let (persistence, instance_id) = backstop_fixture().await;
        persistence
            .insert_signal(
                instance_id.as_str(),
                runtara_core::domain::SignalType::Cancel,
                b"",
            )
            .await
            .unwrap();
        persistence
            .acknowledge_signal(
                instance_id.as_str(),
                &persistence
                    .get_pending_signal(instance_id.as_str())
                    .await
                    .unwrap()
                    .unwrap()
                    .command_id,
                runtara_core::domain::SignalType::Cancel,
            )
            .await
            .unwrap();
        persistence
            .complete_instance(runtara_core::persistence::CompleteInstanceParams::new(
                instance_id.as_str(),
                CoreInstanceStatus::Completed,
            ))
            .await
            .unwrap();

        record_unacknowledged_cancel_exit(&persistence, instance_id.as_str(), None).await;

        assert_eq!(
            persistence
                .get_instance(instance_id.as_str())
                .await
                .unwrap()
                .unwrap()
                .status,
            CoreInstanceStatus::Completed,
            "an already-acknowledged cancel must not touch a finished run"
        );
    }

    /// A run nobody stopped is left entirely alone.
    #[cfg(feature = "db-integration-tests")]
    #[tokio::test]
    async fn a_run_with_no_cancel_is_untouched() {
        let (persistence, instance_id) = backstop_fixture().await;
        persistence
            .complete_instance(runtara_core::persistence::CompleteInstanceParams::new(
                instance_id.as_str(),
                CoreInstanceStatus::Completed,
            ))
            .await
            .unwrap();

        record_unacknowledged_cancel_exit(&persistence, instance_id.as_str(), None).await;

        assert_eq!(
            persistence
                .get_instance(instance_id.as_str())
                .await
                .unwrap()
                .unwrap()
                .status,
            CoreInstanceStatus::Completed
        );
    }

    #[test]
    fn a_full_preparation_pool_while_linking_is_requeued_not_failed() {
        // The stdlib compile's capacity error, as the stdlib source and the
        // component host wrap it on its way to the runner.
        let error = anyhow::Error::new(super::RunnerError::PreparationCapacityUnavailable)
            .context("compile workflow stdlib 2f0e")
            .context("prepare workflow");
        assert!(matches!(
            super::link_error(error),
            super::RunnerError::PreparationCapacityUnavailable
        ));

        let other = anyhow::anyhow!("missing export");
        assert!(
            matches!(super::link_error(other), super::RunnerError::StartFailed(m) if m.contains("missing export"))
        );
    }
}

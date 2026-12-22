//! Compiled workflows, run.
//!
//! Each test compiles a workflow in Runtara Lisp, composes its artifact and
//! runs it on a test runner (a real executor and `runtara-run`), its workflow
//! API answered by a host that stands in for the engine. It needs the staged
//! components (`scripts/build-agent-components.sh`) and `runtara-run`
//! (`cargo build -p runtara-run`).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use runtara_workflows::direct_wasm::DIRECT_SHARED_COMPONENT_REQUIREMENTS;
use serde_json::Value;

use runtara_test_runner::outbound as outbound_fixture;

#[path = "support/managed_inputs.rs"]
mod direct_managed_inputs;
#[path = "support/lisp_compile.rs"]
mod lisp_compile;
mod lisp_component;
#[path = "support/on_runner.rs"]
mod on_runner;
#[path = "support/test_components.rs"]
mod test_components;

/// Store a new result checkpoint the way the durable stores do: recording a
/// step's result also deletes the rows its scope closure names
/// (`runtara_core::persistence::checkpoint_scope`), so every replay test here
/// runs against collapsed scopes.
fn store_checkpoint(checkpoints: &mut HashMap<String, Vec<u8>>, id: String, state: Vec<u8>) {
    use runtara_core::persistence::checkpoint_scope::{closure, scope};
    if let Some(closure) = closure(&id) {
        checkpoints.retain(|stored, _| !scope(stored).is_some_and(|s| closure.covers(&s)));
    }
    checkpoints.insert(id, state);
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn shared_components_dir() -> PathBuf {
    let dir = std::env::var_os("RUNTARA_AGENT_COMPONENTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root().join("target/wasm32-wasip2/release"));
    let missing: Vec<_> = DIRECT_SHARED_COMPONENT_REQUIREMENTS
        .iter()
        .filter_map(|component| {
            let wasm = dir.join(component.bundle_wasm_filename);
            (!wasm.exists()).then_some(wasm)
        })
        .collect();
    assert!(
        missing.is_empty(),
        "direct-wasm-integration-tests requires staged shared components: {missing:?}; run scripts/build-agent-components.sh"
    );
    test_components::with_testkit(dir)
}

/// Every agent in the staged bundle composes under the import allowlist. A
/// bundled agent that grows an unlisted import would otherwise surface only as
/// a compile failure of whichever workflow first uses it.
#[test]
fn bundled_agents_satisfy_import_allowlist() {
    use runtara_workflows::direct_wasm::check_agent_component_imports;
    let dir = shared_components_dir();
    let mut checked = Vec::new();
    for entry in fs::read_dir(&dir).expect("read staged component bundle") {
        let path = entry.expect("bundle entry").path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(agent) = name
            .strip_prefix("runtara_agent_")
            .and_then(|rest| rest.strip_suffix(".wasm"))
        else {
            continue;
        };
        let wasm = fs::read(&path).unwrap_or_else(|error| panic!("read {path:?}: {error}"));
        // Every bundled agent ships a parseable sidecar.
        let _: serde_json::Value = serde_json::from_slice(
            &fs::read(path.with_extension("meta.json"))
                .unwrap_or_else(|error| panic!("read the sidecar of {path:?}: {error}")),
        )
        .expect("bundled sidecar parses");
        check_agent_component_imports(agent, &wasm).unwrap_or_else(|error| {
            panic!("bundled agent `{agent}` breaks the allowlist: {error}")
        });
        checked.push(agent.to_string());
    }
    assert!(
        checked.iter().any(|agent| agent == "http"),
        "the staged bundle at {dir:?} must contain the bundled agents, found {checked:?}"
    );
}

fn direct_e2e_components_dir() -> PathBuf {
    // Composition is in-process via the `wac-graph` crate (see
    // `direct_wasm/compile.rs`) — the `wac` CLI is never invoked, so it must
    // not be required here. A stale `tool_installed("wac")` guard made the
    // whole suite panic in CI environments that stage the components but don't
    // install the (unused) CLI.
    shared_components_dir()
}

/// The runner these tests launch on, shared as the executor they ran in
/// was: its runs reach the fixture outbound service.
fn shared_runner() -> &'static on_runner::OnRunner {
    static RUNNER: std::sync::OnceLock<on_runner::OnRunner> = std::sync::OnceLock::new();
    RUNNER.get_or_init(|| {
        let runner = on_runner::OnRunner::new("direct-wasm-execute");
        runner
            .set_outbound_http(Arc::new(outbound_fixture::PublicHttp::default()))
            .expect("fixture outbound service");
        runner
    })
}

/// The command id of the pause [`CheckpointingRuntimeHost::pause_on_write`]
/// raises.
const CHECKPOINTING_HOST_PAUSE: &str = "pause-on-write";

/// Checkpoint-persisting runtime host: its checkpoint map survives across
/// launches (share one `Arc`), so
/// a store-freeing suspend that checkpoints its deadline on the first launch
/// HITS on the second — the test's stand-in for the wake scheduler
/// relaunching a parked instance. `sleeps` records blocking
/// `durable-sleep-checkpoint` calls (never fired on the store-freeing path).
struct PendingInputMeta {
    signal: String,
    payload: Value,
    context: Option<runtara_core::persistence::inputs::InputAcceptanceContext>,
    note: Option<String>,
    answered_by: Option<String>,
}

struct CheckpointingRuntimeHost {
    custom_events: Mutex<Vec<(String, Vec<u8>)>>,
    advance_clock_on_step_end: Mutex<Option<(String, u64)>>,
    delay_on_step_end: Mutex<Option<(String, u64)>>,
    checkpoints: Mutex<HashMap<String, Vec<u8>>>,
    /// Ids stored by `checkpoint`, in order, rows a later result collapsed
    /// included.
    written: Mutex<Vec<String>>,
    /// A part of a checkpoint id whose next write is answered with a pause,
    /// once (`_e` for the next effect's outcome).
    pause_on_write: Mutex<Option<String>>,
    sleeps: Mutex<Vec<String>>,
    managed_inputs: direct_managed_inputs::ManagedInputs,
    /// Milliseconds added to the wall clock for every `now-ms` the guest asks
    /// for. The wake-scheduler stand-in advances this to a park's deadline so a
    /// 1-hour Delay can be woken without waiting an hour: a resumed park
    /// compares `now-ms` against its stored deadline, so a stand-in that cannot
    /// move the clock can only ever observe a re-park.
    clock_offset_ms: Mutex<u64>,
    /// When set, the exact value `now-ms` returns, ignoring the wall clock and
    /// `clock_offset_ms` entirely. Lets a test place the guest at a precise
    /// distance from a deadline and hold it there.
    pinned_clock_ms: Mutex<Option<u64>>,
    /// One caller response accepted after the next wait registers.
    next_input_response: Mutex<Option<Value>>,
    /// One caller response submitted right before `close_input` executes, to
    /// exercise the `inputs::close` race path.
    accept_on_close: Mutex<Option<PendingInputMeta>>,
    /// What each managed input was registered with, in order.
    input_descriptors: Mutex<Vec<Vec<u8>>>,
    /// The operations and waits released, in order.
    released: Mutex<Vec<String>>,
    /// A lifecycle signal that becomes visible on the next explicit poll. Retry
    /// parks use this after a due wake, before issuing their next attempt.
    pending_signal: std::sync::atomic::AtomicBool,
    /// Whether the run reports its steps. A test that reads them sets it.
    debug_mode: std::sync::atomic::AtomicBool,
    /// What each operation keeps for an agent that suspended, by the
    /// operation's hash and its attempt.
    operation_continuations: Mutex<HashMap<(String, u32), Vec<u8>>>,
    /// The state service the run's published state is kept by: the
    /// server's workflow API serves state from the runtime's own.
    run_state: Mutex<Option<Arc<dyn runtara_component_host::RunStateHost>>>,
    /// When set, refuse writes to `Kind::Capture` checkpoints (simulating
    /// `TooLarge` / store write failure) to verify best-effort drop.
    fail_capture_writes: std::sync::atomic::AtomicBool,
}

impl CheckpointingRuntimeHost {
    fn new() -> Self {
        Self {
            custom_events: Mutex::new(Vec::new()),
            advance_clock_on_step_end: Mutex::new(None),
            delay_on_step_end: Mutex::new(None),
            checkpoints: Mutex::new(HashMap::new()),
            written: Mutex::new(Vec::new()),
            pause_on_write: Mutex::new(None),
            sleeps: Mutex::new(Vec::new()),
            managed_inputs: direct_managed_inputs::ManagedInputs::new("store-freeing-delay"),
            clock_offset_ms: Mutex::new(0),
            pinned_clock_ms: Mutex::new(None),
            next_input_response: Mutex::new(None),
            accept_on_close: Mutex::new(None),
            input_descriptors: Mutex::new(Vec::new()),
            released: Mutex::new(Vec::new()),
            pending_signal: std::sync::atomic::AtomicBool::new(false),
            debug_mode: std::sync::atomic::AtomicBool::new(false),
            operation_continuations: Mutex::new(HashMap::new()),
            run_state: Mutex::new(None),
            fail_capture_writes: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Keep the run's published state in `state`, unless it is kept
    /// somewhere already.
    fn keep_state_in(&self, state: Option<Arc<dyn runtara_component_host::RunStateHost>>) {
        let mut kept = self.run_state.lock().unwrap();
        if kept.is_none() {
            *kept = state;
        }
    }

    fn accept_response(&self, signal: &str, payload: &[u8]) {
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(
                self.managed_inputs
                    .respond(signal, &serde_json::from_slice(payload).unwrap()),
            )
            .unwrap();
    }

    fn accept_response_with_meta(
        &self,
        signal: &str,
        payload: &Value,
        context: Option<&runtara_core::persistence::inputs::InputAcceptanceContext>,
        note: Option<&str>,
        answered_by: Option<String>,
    ) {
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(self.managed_inputs.respond_with_meta(
                signal,
                payload,
                context,
                note,
                answered_by,
            ))
            .unwrap();
    }

    /// Move the guest's clock far enough forward that `deadline_ms` has passed —
    /// what the wake scheduler achieves by simply not relaunching until then.
    fn advance_clock_past(&self, deadline_ms: u64) {
        let wall = now_ms();
        let mut offset = self.clock_offset_ms.lock().unwrap();
        // +1 so the guest sees `now > deadline`, not `now == deadline`.
        *offset = (*offset).max(deadline_ms.saturating_sub(wall).saturating_add(1));
    }

    /// The scheduler may wake a no-deadline wait only after durable acceptance.
    fn has_accepted_response(&self, signal: &str) -> bool {
        let request = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(self.managed_inputs.request(signal));
        matches!(
            request.state,
            runtara_core::persistence::inputs::InputState::Accepted { .. }
        )
    }
}

#[async_trait::async_trait]
impl runtara_component_host::runtime_host::RuntimeHost for CheckpointingRuntimeHost {
    fn instance_id(&self) -> Result<String, String> {
        Ok("store-freeing-delay".to_string())
    }
    fn run_state_override(&self) -> Option<Arc<dyn runtara_component_host::RunStateHost>> {
        self.run_state.lock().unwrap().clone()
    }
    async fn custom_event(&self, kind: String, payload: Vec<u8>) -> Result<(), String> {
        let delay = self.delay_on_step_end.lock().unwrap().clone();
        if kind == "step_debug_end"
            && let Some((step, elapsed)) = delay
            && serde_json::from_slice::<Value>(&payload).unwrap()["step_id"] == step
        {
            tokio::time::sleep(Duration::from_millis(elapsed)).await;
        }
        if kind == "step_debug_end"
            && let Some((step, elapsed)) = self.advance_clock_on_step_end.lock().unwrap().as_ref()
            && serde_json::from_slice::<Value>(&payload).unwrap()["step_id"] == *step
            && let Some(clock) = self.pinned_clock_ms.lock().unwrap().as_mut()
        {
            *clock = clock.saturating_add(*elapsed);
        }
        self.custom_events.lock().unwrap().push((kind, payload));
        Ok(())
    }
    fn debug_mode_enabled(&self) -> Result<bool, String> {
        Ok(self.debug_mode.load(std::sync::atomic::Ordering::SeqCst))
    }
    async fn operation_continuation_load(
        &self,
        op_hash: String,
        attempt: u32,
    ) -> Result<Option<Vec<u8>>, String> {
        Ok(self
            .operation_continuations
            .lock()
            .unwrap()
            .get(&(op_hash, attempt))
            .cloned())
    }
    async fn operation_continuation_store(
        &self,
        op_hash: String,
        attempt: u32,
        state: Vec<u8>,
    ) -> Result<(), String> {
        self.operation_continuations
            .lock()
            .unwrap()
            .insert((op_hash, attempt), state);
        Ok(())
    }
    async fn operation_wait_close(&self, _op_hash: String) -> Result<(), String> {
        Ok(())
    }
    async fn operation_release(&self, op_hash: String) -> Result<(), String> {
        self.released.lock().unwrap().push(op_hash.clone());
        self.operation_continuations
            .lock()
            .unwrap()
            .retain(|(kept, _), _| *kept != op_hash);
        Ok(())
    }
    async fn breakpoint_pause(&self) -> Result<(), String> {
        Ok(())
    }
    async fn heartbeat(&self) -> Result<(), String> {
        Ok(())
    }
    async fn poll_signal(
        &self,
    ) -> Result<Option<runtara_component_host::runtime_host::RuntimeSignalInfo>, String> {
        Ok(None)
    }
    async fn is_cancelled(&self) -> Result<bool, String> {
        Ok(false)
    }
    async fn check_signals(&self) -> Result<bool, String> {
        Ok(self
            .pending_signal
            .load(std::sync::atomic::Ordering::SeqCst))
    }
    async fn register_input(
        &self,
        descriptor: Vec<u8>,
        deadline: Option<u64>,
    ) -> Result<(), String> {
        let signal =
            serde_json::from_slice::<Value>(&descriptor).map_err(|e| e.to_string())?["signal_id"]
                .as_str()
                .ok_or("missing signal id")?
                .to_owned();
        let now = self.now_ms()?;
        self.input_descriptors
            .lock()
            .unwrap()
            .push(descriptor.clone());
        self.managed_inputs
            .register(descriptor, deadline, Some(now))
            .await?;
        let response = self.next_input_response.lock().unwrap().take();
        if let Some(response) = response {
            self.managed_inputs.respond(&signal, &response).await?;
        }
        Ok(())
    }
    async fn poll_input(
        &self,
        signal: String,
    ) -> Result<runtara_component_host::runtime_host::RuntimeInputState, String> {
        self.managed_inputs.poll(&signal).await
    }
    async fn close_input(
        &self,
        signal: String,
    ) -> Result<runtara_component_host::runtime_host::RuntimeInputState, String> {
        let on_close = self.accept_on_close.lock().unwrap().take();
        if let Some(pending) = on_close
            && pending.signal == signal
        {
            self.managed_inputs
                .respond_with_meta(
                    &pending.signal,
                    &pending.payload,
                    pending.context.as_ref(),
                    pending.note.as_deref(),
                    pending.answered_by,
                )
                .await?;
        }
        self.managed_inputs.close(&signal).await
    }
    async fn get_checkpoint(&self, checkpoint_id: String) -> Result<Option<Vec<u8>>, String> {
        Ok(self
            .checkpoints
            .lock()
            .unwrap()
            .get(&checkpoint_id)
            .cloned())
    }
    async fn checkpoint(
        &self,
        checkpoint_id: String,
        state: Vec<u8>,
    ) -> Result<runtara_component_host::runtime_host::RuntimeCheckpointResult, String> {
        // Mirror core `handle_checkpoint`: capture pairs (`Kind::Capture`) are
        // latest-write-wins; all other keys are first-write-wins (hit returns
        // stored state; miss saves only non-empty state).
        let is_capture =
            runtara_core::persistence::checkpoint_scope::is_capture_checkpoint(&checkpoint_id);
        if is_capture
            && self
                .fail_capture_writes
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Err("capture checkpoint too large".into());
        }
        let mut checkpoints = self.checkpoints.lock().unwrap();
        if !is_capture && let Some(existing) = checkpoints.get(&checkpoint_id) {
            return Ok(
                runtara_component_host::runtime_host::RuntimeCheckpointResult {
                    found: true,
                    state: existing.clone(),
                    pending_signal: None,
                    custom_signal: None,
                },
            );
        }
        let mut pause_on_write = self.pause_on_write.lock().unwrap();
        let pending_signal = (!state.is_empty()
            && pause_on_write
                .as_deref()
                .is_some_and(|part| checkpoint_id.contains(part)))
        .then(|| {
            pause_on_write.take();
            runtara_component_host::runtime_host::RuntimeSignalInfo {
                signal_type: "pause".into(),
                command_id: CHECKPOINTING_HOST_PAUSE.into(),
                payload: Vec::new(),
                checkpoint_id: None,
            }
        });
        if !state.is_empty() {
            self.written.lock().unwrap().push(checkpoint_id.clone());
            store_checkpoint(&mut checkpoints, checkpoint_id, state);
        }
        Ok(
            runtara_component_host::runtime_host::RuntimeCheckpointResult {
                found: false,
                state: Vec::new(),
                pending_signal,
                custom_signal: None,
            },
        )
    }
    async fn handle_checkpoint_signal(
        &self,
        _signal_type: String,
        command_id: String,
    ) -> Result<bool, String> {
        Ok(command_id == CHECKPOINTING_HOST_PAUSE)
    }
    fn now_ms(&self) -> Result<u64, String> {
        if let Some(pinned) = *self.pinned_clock_ms.lock().unwrap() {
            return Ok(pinned);
        }
        Ok(now_ms() + *self.clock_offset_ms.lock().unwrap())
    }
    async fn record_retry_attempt(
        &self,
        _checkpoint_id: String,
        _attempt_number: u32,
        _error_message: Option<String>,
    ) -> Result<(), String> {
        Ok(())
    }
    async fn durable_sleep_checkpoint(
        &self,
        checkpoint_id: String,
        state: Vec<u8>,
        _ms: u64,
    ) -> Result<(), String> {
        // Blocking path: record the key and persist the checkpoint exactly as
        // core's `handle_sleep` does — which saves whenever the checkpoint id is
        // non-empty, EMPTY STATE INCLUDED. Skipping the empty case (as this mock
        // used to) hid the fact that the blocking arm leaves a `some([])` behind
        // under the very key the park arm looks up. Only the sleep itself is
        // skipped here, which is what keeps the 1h fixture fast.
        {
            self.checkpoints
                .lock()
                .unwrap()
                .entry(checkpoint_id.clone())
                .or_insert(state);
        }
        self.sleeps.lock().unwrap().push(checkpoint_id);
        Ok(())
    }
}

fn run_invoke_once(
    wasm_path: &Path,
    host: Arc<dyn runtara_component_host::runtime_host::RuntimeHost>,
    input: Vec<u8>,
) -> runtara_component_host::InvokeExit {
    shared_runner().run_path(wasm_path, host, input).exit
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after epoch")
        .as_millis() as u64
}

/// What a parked run did on one leg of a [`drive_wake_scheduler`] loop.
#[derive(Debug)]
enum ParkLeg {
    /// The run exited `suspended`.
    Parked,
    /// The run reached a terminal outcome and the loop stopped.
    Finished(runtara_component_host::InvokeExit),
}

/// The test's stand-in for the wake scheduler: relaunch a parked run until it
/// reaches a terminal outcome, returning every leg in order.
///
/// The harness previously invoked exactly once, which cannot be right once a
/// delay parks — a single invoke sees the suspend and nothing after it. This
/// drives the real production shape: park, decide, relaunch, replay.
///
/// It honours both wake shapes the host supports, refusing to relaunch a park
/// that production would leave parked:
///
/// - `at(deadline)` — a timed park. The scheduler relaunches once the deadline
///   passes, and the GUEST enforces that: a resumed park re-reads its stored
///   deadline and re-parks if it is still in the future, so relaunching early
///   does NOT run the delay out. The loop therefore advances the host's virtual
///   clock past the deadline before relaunching — honouring it exactly, without
///   burning the wall clock on an hour-long fixture.
/// - `on-signal{deadline}` — a signal park. Relaunching is only legitimate once
///   `deliver` has armed the awaited signal or a timeout deadline exists; a park
///   with neither would sit forever in production, so the loop stops rather than
///   spinning and hiding that.
///
/// `deliver` is the custom-signal waker: it runs on each park and may deliver a
/// signal for the id the wake reported.
fn drive_wake_scheduler(
    wasm_path: &Path,
    host: Arc<CheckpointingRuntimeHost>,
    input: Vec<u8>,
    max_relaunches: usize,
    mut deliver: impl FnMut(
        usize,
        &CheckpointingRuntimeHost,
        &[runtara_component_host::lifecycle::WorkflowWake],
    ),
) -> Vec<ParkLeg> {
    use runtara_component_host::lifecycle::WorkflowWake;

    let mut legs = Vec::new();
    for relaunch in 0..=max_relaunches {
        let exit = run_invoke_once(wasm_path, host.clone(), input.clone());
        let runtara_component_host::InvokeExit::Suspended(wakes) = exit else {
            legs.push(ParkLeg::Finished(exit));
            return legs;
        };
        deliver(relaunch, host.as_ref(), &wakes);
        // Honour every timed wake by moving the clock to it, the way the
        // scheduler honours it by waiting.
        for wake in &wakes {
            match wake {
                WorkflowWake::At(ms) => host.advance_clock_past(*ms),
                WorkflowWake::OnSignal(wait) => {
                    if !host.has_accepted_response(&wait.checkpoint_id)
                        && let Some(ms) = wait.deadline_ms
                    {
                        // Managed expiry uses persistence time, independently of
                        // the virtual guest clock used by delay fixtures.
                        thread::sleep(Duration::from_millis(ms.saturating_sub(now_ms()) + 1));
                    }
                }
                WorkflowWake::OnResume | WorkflowWake::Instances(_) => {}
            }
        }
        let wakeable = wakes.iter().any(|wake| match wake {
            WorkflowWake::At(_) => true,
            WorkflowWake::OnSignal(wait) => {
                wait.deadline_ms.is_some() || host.has_accepted_response(&wait.checkpoint_id)
            }
            WorkflowWake::OnResume | WorkflowWake::Instances(_) => false,
        });
        legs.push(ParkLeg::Parked);
        assert!(
            wakeable,
            "leg {relaunch} parked with no wake the scheduler could act on; \
             production would leave this instance parked forever"
        );
    }
    panic!("run did not finish within {max_relaunches} relaunches");
}

impl ParkLeg {
    fn output(&self) -> &[u8] {
        match self {
            ParkLeg::Finished(runtara_component_host::InvokeExit::Completed(output)) => output,
            other => panic!("expected a completed run, got {other:?}"),
        }
    }
}

/// `wf/now`, `wf/random-uuid` and `wf/rand-int` record their value once: a run
/// that parks on a one-hour `wf/delay` and is relaunched with the clock moved
/// an hour on sees the values the first launch recorded, not fresh ones, and
/// each journal key is written exactly once across both launches.
#[test]
fn direct_wasm_execute_lisp_journal_values_replay_across_a_park() {
    let components_dir = direct_e2e_components_dir();
    let temp = tempfile::tempdir().expect("tempdir");
    let source = r#"(ns demo.journal-replay
  (:require [runtara.core :as wf]))

(defn run [_]
  (let [t (wf/now)
        id (wf/random-uuid)
        die (wf/rand-int 1000)
        _ ^{:id "pause"} (wf/delay 3600000)
        later (wf/now)]
    {:t t :id id :die die :later later}))"#;
    let compiled = lisp_compile::compile_lisp_workflow(
        source,
        &HashMap::new(),
        lisp_compile::LispCompileOptions {
            output_dir: temp.path().join("build"),
            runtime_components_dir: components_dir.clone(),
            agents_dirs: Vec::new(),
            workflow_id: "journal-replay".to_string(),
            version: 1,
        },
    )
    .expect("journal workflow compiles");

    let host = Arc::new(CheckpointingRuntimeHost::new());
    let legs = drive_wake_scheduler(
        &compiled.binary_path,
        host.clone(),
        b"{}".to_vec(),
        2,
        |_, _, _| {},
    );
    assert_eq!(
        legs.len(),
        2,
        "one park on the delay, then one completing relaunch"
    );
    let output: Value = serde_json::from_slice(legs[1].output()).expect("output is JSON");

    let t = output["t"].as_i64().expect("t is epoch ms");
    let later = output["later"].as_i64().expect("later is epoch ms");
    assert!(
        later - t >= 3_600_000,
        "`t` must be the value recorded before the park, not re-read after the \
         clock moved an hour: t={t} later={later}"
    );
    let id = output["id"].as_str().expect("id is a string");
    assert_eq!(id.len(), 36, "{id}");
    assert_eq!(&id[14..15], "4", "a v4 UUID: {id}");
    let die = output["die"].as_i64().expect("die is an integer");
    assert!((0..1000).contains(&die), "{die}");

    let written = host.written.lock().unwrap().clone();
    // Compiled by the Runtara Lisp compiler, a value is recorded by the
    // module's plug as an effect of its step (`t_e0`), and the step's own
    // outcome under its step ID (`t`). Every key is a durability key.
    for id in &written {
        assert!(runtara_durable_keys::parse(id).is_ok(), "{id}");
    }
    let recorded: Vec<&String> = written.iter().filter(|id| id.contains("_e")).collect();
    assert_eq!(
        recorded.len(),
        5,
        "four recorded values and the delay, each recorded once across both launches: \
         {written:?}"
    );
    let mut unique = written.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(
        unique.len(),
        written.len(),
        "no key re-recorded on replay: {written:?}"
    );
    let checkpoints = host.checkpoints.lock().unwrap();
    assert!(
        checkpoints
            .iter()
            .any(|(key, value)| key == "t"
                && String::from_utf8_lossy(value).contains(&t.to_string())),
        "the clock reading is kept as its step's outcome, which stands for the \
         call's own record once it is made"
    );
}

/// A Split or While body reads the enclosing `let` bindings — a journaled
/// `wf/now` and a field of the input — as the values they had in the parent
/// scope, not as references resolved in the body's own nested scope (where
/// they used to read `nil`).
#[test]
fn direct_wasm_execute_lisp_loop_bodies_see_enclosing_bindings() {
    let components_dir = direct_e2e_components_dir();
    let temp = tempfile::tempdir().expect("tempdir");
    let source = r#"(ns demo.captures
  (:require [runtara.core :as wf]))

(defn run [data]
  (let [t (wf/now)
        label (:label data)
        each (map-indexed (fn [idx item]
                            (let [_ (wf/log :info "item")]
                              {:t t :label label :item item}))
                          [1 2])
        loops (loop [prev nil idx 0]
                (let [_ ^{:id "tick"} (wf/log :info "tick")]
                  (if (< idx 2) (recur (conj (or prev []) [t label idx]) (inc idx)) prev)))]
    {:t t :each each :loops loops}))"#;
    let compiled = lisp_compile::compile_lisp_workflow(
        source,
        &HashMap::new(),
        lisp_compile::LispCompileOptions {
            output_dir: temp.path().join("build"),
            runtime_components_dir: components_dir.clone(),
            agents_dirs: Vec::new(),
            workflow_id: "captures".to_string(),
            version: 1,
        },
    )
    .expect("capture workflow compiles");
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let exit = run_invoke_once(&compiled.binary_path, host, br#"{"label":"L"}"#.to_vec());
    let runtara_component_host::InvokeExit::Completed(output) = exit else {
        panic!("expected a completed run, got {exit:?}");
    };
    let output: Value = serde_json::from_slice(&output).expect("output is JSON");
    let t = output["t"].clone();
    assert!(t.is_i64(), "{output}");
    assert_eq!(
        output["each"],
        serde_json::json!([
            {"t": t, "label": "L", "item": 1},
            {"t": t, "label": "L", "item": 2}
        ])
    );
    assert_eq!(
        output["loops"],
        serde_json::json!([[t, "L", 0], [t, "L", 1]])
    );
}

/// `:on-timeout` gives its value when a wait's `:timeout-ms` passes with no answer, so the
/// run completes instead of failing with `WAIT_TIMEOUT`.
#[test]
fn direct_wasm_execute_lisp_wait_on_timeout_gives_its_value() {
    let components_dir = direct_e2e_components_dir();
    let temp = tempfile::tempdir().expect("tempdir");
    let source = r#"(ns demo.on-timeout
  (:require [runtara.core :as wf]))

(def config {:name "On timeout" :durable true})

(defn run [data]
  (let [answer (wf/wait-for-signal {:id "approval"
                                    :timeout-ms 1
                                    :response-schema {:decision {:type :string :required true}}
                                    :on-timeout {:decision "auto" :order (:order data)}})]
    {:answer answer}))"#;
    let compiled = lisp_compile::compile_lisp_workflow(
        source,
        &HashMap::new(),
        lisp_compile::LispCompileOptions {
            output_dir: temp.path().join("build"),
            runtime_components_dir: components_dir.clone(),
            agents_dirs: Vec::new(),
            workflow_id: "on-timeout".to_string(),
            version: 1,
        },
    )
    .expect("on-timeout workflow compiles");
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let exit = match run_invoke_once(
        &compiled.binary_path,
        host.clone(),
        br#"{"order":"SO-1"}"#.to_vec(),
    ) {
        // A wait whose millisecond has not passed when it is asked suspends
        // the run: launched again once it has passed, the run goes on.
        runtara_component_host::InvokeExit::Suspended(_) => {
            *host.clock_offset_ms.lock().unwrap() = 1_000;
            run_invoke_once(&compiled.binary_path, host, br#"{"order":"SO-1"}"#.to_vec())
        }
        ended => ended,
    };
    let runtara_component_host::InvokeExit::Completed(output) = exit else {
        panic!("expected a completed run, got {exit:?}");
    };
    let output: Value = serde_json::from_slice(&output).expect("output is JSON");
    assert_eq!(
        output,
        serde_json::json!({"answer": {"decision": "auto", "order": "SO-1"}})
    );
}

/// `(math/round x places)` in a compiled workflow rounds on the digits `x` prints as, as the
/// language cases record it.
#[test]
fn direct_wasm_execute_lisp_math_round_to_places() {
    let components_dir = direct_e2e_components_dir();
    let temp = tempfile::tempdir().expect("tempdir");
    let source = r#"(ns demo.round
  (:require [runtara.core :as wf] [runtara.math :as math]))

(defn run [data]
  (let [_ (wf/log :info "round")]
    {:line (math/round (* (:qty data) (:price data)) 2)
     :half (math/round 1.005 2)
     :whole (math/round 2.5)}))"#;
    let compiled = lisp_compile::compile_lisp_workflow(
        source,
        &HashMap::new(),
        lisp_compile::LispCompileOptions {
            output_dir: temp.path().join("build"),
            runtime_components_dir: components_dir.clone(),
            agents_dirs: Vec::new(),
            workflow_id: "round".to_string(),
            version: 1,
        },
    )
    .expect("round workflow compiles");
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let exit = run_invoke_once(
        &compiled.binary_path,
        host,
        br#"{"qty":12,"price":18.4}"#.to_vec(),
    );
    let runtara_component_host::InvokeExit::Completed(output) = exit else {
        panic!("expected a completed run, got {exit:?}");
    };
    let output: Value = serde_json::from_slice(&output).expect("output is JSON");
    assert_eq!(
        output,
        serde_json::json!({"line": 220.8, "half": 1.01, "whole": 3})
    );
}

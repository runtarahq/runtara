//! Direct Wasm execution smoke test.
//!
//! Gated by `RUNTARA_RUN_DIRECT_WASM_E2E=1` because it needs prebuilt shared
//! workflow components, `wac`, and `wasmtime`.
// The runtime hosts in this file were written for many more tests than are
// left: the ones that drove the emitter with workflows saved as graphs are
// gone with the graph front end. What the remaining tests do not use of
// them stays until the emitter itself goes.
#![allow(dead_code)]

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use runtara_database_contract::*;
use runtara_workflows::direct_wasm::DIRECT_SHARED_COMPONENT_REQUIREMENTS;
use serde_json::Value;

#[path = "../../runtara-component-host/tests/common/outbound.rs"]
mod outbound_fixture;

#[path = "support/managed_inputs.rs"]
mod direct_managed_inputs;
mod lisp_baseline;
mod lisp_component;
mod lisp_module;
#[path = "support/test_components.rs"]
mod test_components;
mod wasm_performance_baseline;

/// Store a new result checkpoint the way the durable stores do: recording a
/// composite step's result also deletes the rows its scope closure names
/// (`runtara_core::persistence::checkpoint_scope`), so every replay test here
/// runs against collapsed scopes.
fn store_checkpoint(checkpoints: &mut HashMap<String, Vec<u8>>, id: String, state: Vec<u8>) {
    use runtara_core::persistence::checkpoint_scope::{closure, scope};
    if let Some(closure) = closure(&id) {
        checkpoints.retain(|stored, _| !scope(stored).is_some_and(|s| closure.covers(&s)));
    }
    checkpoints.insert(id, state);
}

#[derive(Debug)]
struct RuntimeEvent {
    subtype: String,
    payload_json: Value,
}

#[allow(dead_code)]
#[derive(Debug)]
struct SleepRequest {
    checkpoint_id: String,
    duration_ms: u64,
    state: Vec<u8>,
}

#[derive(Debug)]
struct CheckpointRequest {
    checkpoint_id: String,
    state: Vec<u8>,
}

#[derive(Debug)]
enum CapturedMessage {
    Event(RuntimeEvent),
    Sleep(SleepRequest),
    Checkpoint(CheckpointRequest),
}

#[derive(Debug, Default)]
struct ServerState {
    checkpoints: Mutex<HashMap<String, Vec<u8>>>,
    /// Arrival instants of /slow-item proxied requests (the parallel-split
    /// overlap harness) — the load-robust concurrency signal: overlapping
    /// requests arrive within one think-time regardless of machine load.
    slow_item_arrivals: Mutex<Vec<Instant>>,
    /// Scripted provider responses consumed by the injected outbound service.
    /// Each entry is the proxy envelope `{status, headers, body}` the
    /// workflow's `call_agent()` will deserialize into an HttpResponse.
    llm_responses: Mutex<Vec<Value>>,
    /// Typed outbound requests captured by the service, in order.
    llm_requests: Mutex<Vec<Value>>,
    /// Connection ids received on the internal metadata endpoint.
    connection_metadata_requests: Mutex<Vec<String>>,
    /// Scripted native results for the Object Model raw-SQL imports,
    /// served front-to-back. Empty script → generic success, so
    /// unrelated tests are unaffected.
    sql_responses: Mutex<Vec<Result<Value, DatabaseError>>>,
    /// Native SQL operation names received, in order — retry counting.
    sql_requests: Mutex<Vec<String>>,
    /// One validated response per newly registered wait, consumed in order.
    input_responses: Mutex<Vec<Value>>,
    managed_inputs: Arc<direct_managed_inputs::ManagedInputs>,
    /// Accepted-state reads include receipt replay on subsequent invocations.
    accepted_input_polls: Mutex<u32>,
}

impl ServerState {
    async fn register_managed_input(
        &self,
        descriptor: Vec<u8>,
        deadline: Option<u64>,
        host_now_ms: Option<u64>,
    ) -> Result<(), String> {
        let signal =
            serde_json::from_slice::<Value>(&descriptor).map_err(|e| e.to_string())?["signal_id"]
                .as_str()
                .ok_or("missing signal id")?
                .to_owned();
        self.managed_inputs
            .register(descriptor, deadline, host_now_ms)
            .await?;
        if self.managed_inputs.request(&signal).await.state
            == runtara_core::persistence::inputs::InputState::Open
        {
            let response = {
                let mut responses = self.input_responses.lock().unwrap();
                if responses.is_empty() {
                    None
                } else {
                    Some(responses.remove(0))
                }
            };
            if let Some(response) = response {
                self.managed_inputs.respond(&signal, &response).await?;
            }
        }
        Ok(())
    }

    async fn poll_managed_input(
        &self,
        signal: &str,
    ) -> Result<runtara_component_host::runtime_host::RuntimeInputState, String> {
        let state = self.managed_inputs.poll(signal).await?;
        if matches!(
            state,
            runtara_component_host::runtime_host::RuntimeInputState::Accepted(_)
        ) {
            *self.accepted_input_polls.lock().unwrap() += 1;
        }
        Ok(state)
    }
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
    let stdlib_wasm = dir.join("runtara_workflow_stdlib.wasm");
    let stdlib_bytes = std::fs::read(&stdlib_wasm)
        .unwrap_or_else(|error| panic!("read required {stdlib_wasm:?}: {error}"));
    let required_stdlib_markers: &[&[u8]] = &[
        b"split-cache-key",
        b"embed-workflow-cache-key",
        b"embed-workflow-variables",
        b"embed-workflow-result",
        b"embed-workflow-output-from-result",
        b"embed-workflow-error",
        b"runtara:workflow-stdlib/json@1.0.0",
    ];
    assert!(
        required_stdlib_markers.iter().all(|marker| {
            stdlib_bytes
                .windows(marker.len())
                .any(|window| window == *marker)
        }),
        "required shared workflow stdlib is stale: {stdlib_wasm:?}; run scripts/build-agent-components.sh"
    );
    test_components::with_testkit(dir)
}

/// Every agent in the staged bundle composes under the import allowlist. A
/// bundled agent that grows an unlisted import would otherwise surface only as
/// a compile failure of whichever workflow first uses it.
#[test]
fn bundled_agents_satisfy_import_allowlist() {
    use runtara_workflows::direct_wasm::{AgentImportKind, check_agent_component_imports};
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
        check_agent_component_imports(agent, &wasm, AgentImportKind::Agent).unwrap_or_else(
            |error| panic!("bundled agent `{agent}` breaks the allowlist: {error}"),
        );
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

/// RuntimeHost that stands in for core, recording every host call into the
/// shared `ServerState` and capture sink so each run yields one uniform
/// `CapturedRun` shape for the assertions.
struct CapturingRuntimeHost {
    instance_id: String,
    debug_mode: bool,
    /// `mpsc::Sender` is `!Sync`; the host must be `Sync`.
    sink: Mutex<mpsc::Sender<CapturedMessage>>,
    state: Arc<ServerState>,
}

impl CapturingRuntimeHost {
    fn send(&self, message: CapturedMessage) {
        let _ = self.sink.lock().expect("capture sink lock").send(message);
    }
}

#[async_trait::async_trait]
impl runtara_component_host::runtime_host::RuntimeHost for CapturingRuntimeHost {
    fn instance_id(&self) -> Result<String, String> {
        Ok(self.instance_id.clone())
    }
    async fn custom_event(&self, kind: String, payload: Vec<u8>) -> Result<(), String> {
        // Only custom events with JSON payloads are recorded.
        if let Ok(payload_json) = serde_json::from_slice::<Value>(&payload) {
            self.send(CapturedMessage::Event(RuntimeEvent {
                subtype: kind,
                payload_json,
            }));
        }
        Ok(())
    }
    fn debug_mode_enabled(&self) -> Result<bool, String> {
        Ok(self.debug_mode)
    }
    async fn breakpoint_pause(&self) -> Result<(), String> {
        // The mock records nothing for signals/ack + /suspended.
        Ok(())
    }
    async fn heartbeat(&self) -> Result<(), String> {
        // Heartbeats are not recorded.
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
        // No drain is injected in these tests.
        Ok(false)
    }
    async fn poll_custom_signal(&self, _checkpoint_id: String) -> Result<Option<Vec<u8>>, String> {
        Err("compiled managed waits must not poll raw signals".into())
    }
    async fn register_input(
        &self,
        descriptor: Vec<u8>,
        deadline: Option<u64>,
    ) -> Result<(), String> {
        let now = self.now_ms()?;
        self.state
            .register_managed_input(descriptor, deadline, Some(now))
            .await
    }
    async fn poll_input(
        &self,
        signal: String,
    ) -> Result<runtara_component_host::runtime_host::RuntimeInputState, String> {
        self.state.poll_managed_input(&signal).await
    }
    async fn close_input(
        &self,
        signal: String,
    ) -> Result<runtara_component_host::runtime_host::RuntimeInputState, String> {
        self.state.managed_inputs.close(&signal).await
    }
    async fn get_checkpoint(&self, checkpoint_id: String) -> Result<Option<Vec<u8>>, String> {
        // Recorded as an empty-state Checkpoint capture, then a read-only
        // lookup.
        self.send(CapturedMessage::Checkpoint(CheckpointRequest {
            checkpoint_id: checkpoint_id.clone(),
            state: Vec::new(),
        }));
        Ok(self
            .state
            .checkpoints
            .lock()
            .expect("checkpoint state lock")
            .get(&checkpoint_id)
            .cloned())
    }
    async fn checkpoint(
        &self,
        checkpoint_id: String,
        state: Vec<u8>,
    ) -> Result<runtara_component_host::runtime_host::RuntimeCheckpointResult, String> {
        // Always capture; a hit returns the stored state, a miss saves only
        // non-empty state (the read-only-probe rule).
        self.send(CapturedMessage::Checkpoint(CheckpointRequest {
            checkpoint_id: checkpoint_id.clone(),
            state: state.clone(),
        }));
        let mut checkpoints = self
            .state
            .checkpoints
            .lock()
            .expect("checkpoint state lock");
        if let Some(existing) = checkpoints.get(&checkpoint_id) {
            return Ok(
                runtara_component_host::runtime_host::RuntimeCheckpointResult {
                    found: true,
                    state: existing.clone(),
                    pending_signal: None,
                    custom_signal: None,
                },
            );
        }
        if !state.is_empty() {
            store_checkpoint(&mut checkpoints, checkpoint_id, state);
        }
        Ok(
            runtara_component_host::runtime_host::RuntimeCheckpointResult {
                found: false,
                state: Vec::new(),
                pending_signal: None,
                custom_signal: None,
            },
        )
    }
    async fn handle_checkpoint_signal(
        &self,
        _signal_type: String,
        _command_id: String,
    ) -> Result<bool, String> {
        Ok(false)
    }
    async fn record_retry_attempt(
        &self,
        _checkpoint_id: String,
        _attempt_number: u32,
        _error_message: Option<String>,
    ) -> Result<(), String> {
        // Retry attempts are not recorded.
        Ok(())
    }
    async fn durable_sleep_checkpoint(
        &self,
        checkpoint_id: String,
        state: Vec<u8>,
        ms: u64,
    ) -> Result<(), String> {
        // Mirror production `handle_sleep`: SAVE the
        // checkpoint, then sleep. The save is not optional the way it reads —
        // it moves the instance's current checkpoint — so a mock that skipped it
        // diverged from production on every durable Delay. The sleep itself is
        // still skipped, which is what keeps delay-heavy fixtures fast; that is
        // a timing shortcut, not a persistence one.
        self.state
            .checkpoints
            .lock()
            .expect("checkpoint state lock")
            .insert(checkpoint_id.clone(), state.clone());
        self.send(CapturedMessage::Sleep(SleepRequest {
            checkpoint_id,
            duration_ms: ms,
            state,
        }));
        Ok(())
    }
}

// ===========================================================================
// Tier B — fixture execution smoke battery.
//
// Replaces the behavioral half of the deleted A/B parity suite: every fixture
// listed here is composed and run end-to-end under wasmtime, and we assert it
// reaches its expected terminal outcome (completes / fails). Durable-delay
// fixtures complete after the invoke harness relaunches their parked execution. Pure
// control-flow fixtures are driven with a minimal input; the exact branch
// taken doesn't matter — only that the workflow reaches the expected terminus.
// Gated on the same prerequisites as the rest of this file
// (`RUNTARA_RUN_DIRECT_WASM_E2E=1` + wac + wasmtime + staged components).
//
// AI-agent, embed/child-workflow, and signal-suspension fixtures are NOT here:
// driving them needs bespoke LLM/child/signal mocks. They are covered
// structurally by the Tier A battery in `fixture_smoke.rs` and, where they
// execute, by the dedicated tests above.
// ===========================================================================

fn embedded_executor() -> &'static runtara_component_host::WorkflowExecutor {
    static EXECUTOR: std::sync::OnceLock<runtara_component_host::WorkflowExecutor> =
        std::sync::OnceLock::new();
    EXECUTOR.get_or_init(|| {
        let engine = runtara_component_host::build_engine(&runtara_component_host::EngineConfig {
            incremental_cache: true,
            ..Default::default()
        })
        .expect("build embedded engine");
        runtara_component_host::spawn_epoch_ticker(Arc::clone(&engine));
        let executor =
            runtara_component_host::WorkflowExecutor::new(engine).expect("build workflow executor");
        executor
            .set_outbound_http(Arc::new(outbound_fixture::PublicHttp::default()))
            .expect("fixture outbound service");
        executor
    })
}

// ===========================================================================
// Regression: large per-iteration scope state exhausts the workflow guest heap.
//
// The hand-emitted workflow core module allocates via a bump pointer that never
// frees (compile/core_module.rs `export_realloc`) and its canonical-ABI
// post-return is a no-op, so every `list<u8>` a host call returns into workflow
// memory is leaked for the life of the run. A Split copies the whole parent
// scope into each iteration (`split_iteration_variables`) and rebuilds the
// iteration source (`build_source`); when the scope carries a large value, every
// iteration leaks several multi-MB buffers, so guest heap climbs ~linearly with
// iteration count and eventually crosses the per-instance memory cap — a guest
// OOM trap surfaced as `InvokeExit::Trapped { "guest memory limit exceeded" }`.
//
// Same graph, same iteration count, same cap: a large scope variable traps while
// a tiny one completes — isolating the per-iteration scope buffers as the cause.
// ===========================================================================

// ============================================================================
// Raw SQL retry semantics (query-sql / execute-sql)
// ============================================================================

// ===========================================================================
// Invoke ABI (Phase 3 of the agent/workflow unification): the workflow
// exports the workflow entry's invoke — input as the call argument, terminal
// result as the lifted return value. These are the Spike-E acceptance tests:
// the emitter's param-fold + result-area writer, the WIT
// world, ComponentEncoder validation, wac composition, and wasmtime's typed
// lift all have to agree for a single byte to come back.
// ===========================================================================

/// The command id of the pause [`CheckpointingRuntimeHost::pause_on_write`]
/// raises.
const CHECKPOINTING_HOST_PAUSE: &str = "pause-on-write";

/// Checkpoint-persisting runtime host: unlike [`RecordingRuntimeHost`] its
/// checkpoint map survives across `execute_invoke` calls (share one `Arc`), so
/// a store-freeing suspend that checkpoints its deadline on the first invoke
/// HITS on the second — the in-process stand-in for the wake scheduler
/// relaunching a parked instance. `sleeps` records blocking
/// `durable-sleep-checkpoint` calls (never fired on the store-freeing path).
struct CheckpointingRuntimeHost {
    custom_events: Mutex<Vec<(String, Vec<u8>)>>,
    advance_clock_on_step_end: Mutex<Option<(String, u64)>>,
    delay_on_step_end: Mutex<Option<(String, u64)>>,
    checkpoints: Mutex<HashMap<String, Vec<u8>>>,
    /// Ids stored by `checkpoint`, in order, rows a later result collapsed
    /// included.
    written: Mutex<Vec<String>>,
    /// A checkpoint id prefix whose next write is answered with a pause, once.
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
            input_descriptors: Mutex::new(Vec::new()),
            released: Mutex::new(Vec::new()),
            pending_signal: std::sync::atomic::AtomicBool::new(false),
            debug_mode: std::sync::atomic::AtomicBool::new(false),
            operation_continuations: Mutex::new(HashMap::new()),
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

    /// PIN the guest's clock exactly `remaining_ms` short of `deadline_ms` — an
    /// early wake, which [`advance_clock_past`](Self::advance_clock_past)
    /// cannot express. Models a database clock running ahead of the host's: the
    /// due scan fires while the host still reads `now` as before the deadline.
    ///
    /// Pinned rather than offset from the wall clock so the guest sees this
    /// value however long instantiation and the entry-step replay take. An
    /// offset would let real time between here and the guest's `now-ms` eat
    /// into `remaining_ms` — and on a loaded machine push past it entirely, at
    /// which point the test still passes, but because the wait genuinely
    /// elapsed rather than because the tolerance let it through. It would have
    /// quietly stopped testing the guard.
    fn pin_clock_before(&self, deadline_ms: u64, remaining_ms: u64) {
        *self.pinned_clock_ms.lock().unwrap() = Some(deadline_ms.saturating_sub(remaining_ms));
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

    fn respond_to_next_request(&self, payload: &[u8]) {
        *self.next_input_response.lock().unwrap() = Some(serde_json::from_slice(payload).unwrap());
    }

    fn request_signal(&self) {
        self.pending_signal
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

#[async_trait::async_trait]
impl runtara_component_host::runtime_host::RuntimeHost for CheckpointingRuntimeHost {
    fn instance_id(&self) -> Result<String, String> {
        Ok("store-freeing-delay".to_string())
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
    async fn poll_custom_signal(&self, _checkpoint_id: String) -> Result<Option<Vec<u8>>, String> {
        Err("compiled managed waits must not poll raw signals".into())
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
        // Mirror core `handle_checkpoint`: hit returns the stored state; a miss
        // saves only non-empty state (empty state is a read-only probe).
        let mut checkpoints = self.checkpoints.lock().unwrap();
        if let Some(existing) = checkpoints.get(&checkpoint_id) {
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
                .is_some_and(|prefix| checkpoint_id.starts_with(prefix)))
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
    run_invoke_once_with_env(wasm_path, host, input, HashMap::new())
}

fn run_invoke_once_with_env(
    wasm_path: &Path,
    host: Arc<dyn runtara_component_host::runtime_host::RuntimeHost>,
    input: Vec<u8>,
    env: HashMap<String, String>,
) -> runtara_component_host::InvokeExit {
    let executor = embedded_executor();
    let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
    runtime
        .block_on(async {
            let pre = executor
                .load_instance_pre(wasm_path)
                .await
                .expect("load invoke-shaped artifact");
            executor
                .execute_invoke(
                    &pre,
                    runtara_component_host::WorkflowRunSpec {
                        trusted_instance: None,
                        trusted_tenant: Some("direct-wasm-execute".into()),
                        env,
                        stderr: None,
                        timeout: Duration::from_secs(60),
                        cancel: None,
                        limits: runtara_component_host::WorkflowLimits::default(),
                        runtime: Some(host),
                    },
                    input,
                )
                .await
        })
        .exit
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
    /// The run exited `suspended`, carrying these wakes.
    Parked(Vec<runtara_component_host::lifecycle::WorkflowWake>),
    /// The run reached a terminal outcome and the loop stopped.
    Finished(runtara_component_host::InvokeExit),
}

/// In-process stand-in for the wake scheduler: relaunch a parked run until it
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
        legs.push(ParkLeg::Parked(wakes));
        assert!(
            wakeable,
            "leg {relaunch} parked with no wake the scheduler could act on; \
             production would leave this instance parked forever"
        );
    }
    panic!("run did not finish within {max_relaunches} relaunches");
}

impl ParkLeg {
    fn wakes(&self) -> &[runtara_component_host::lifecycle::WorkflowWake] {
        match self {
            ParkLeg::Parked(wakes) => wakes,
            ParkLeg::Finished(exit) => panic!("expected a park, got {exit:?}"),
        }
    }

    fn output(&self) -> &[u8] {
        match self {
            ParkLeg::Finished(runtara_component_host::InvokeExit::Completed(output)) => output,
            other => panic!("expected a completed run, got {other:?}"),
        }
    }
}

// ── Parallel Split overlap (Phase 3) ──────────────

// ============================================================================
// Native-free agents: compression + xlsx run inside the composed workflow.wasm
// ============================================================================
//
// Both agents used to forward every capability call to a native handler in the
// server process over HTTP. They now do the work in
// the sandbox, so these two runs prove the real implementations survive
// composition into a workflow component — not just standalone invocation.
// Nothing here stands up an agent service; a surviving forwarder would fail.

// WASM emitter regression reproductions and controls.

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
        _ (wf/delay 3600000 {:id "pause"})
        later (wf/now)]
    {:t t :id id :die die :later later}))"#;
    let compiled = runtara_workflows::lisp_compile::compile_lisp_workflow(
        source,
        &HashMap::new(),
        runtara_workflows::lisp_compile::LispCompileOptions {
            output_dir: temp.path().join("build"),
            runtime_components_dir: components_dir.clone(),
            agents_dirs: Vec::new(),
            workflow_id: "journal-replay".to_string(),
            tenant_id: "direct-wasm-execute".to_string(),
            version: 1,
            track_events: false,
            stdlib: None,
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
    if runtara_workflows::lisp_module::LispLowering::current()
        == runtara_workflows::lisp_module::LispLowering::Module
    {
        // Compiled by the Runtara Lisp compiler, a value is recorded by the
        // module's plug under the place of its call (`e/<site>`), and the
        // step around it under `g/<site>`: other keys, the same promise.
        let recorded: Vec<&String> = written.iter().filter(|id| id.starts_with("e/")).collect();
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
                .any(|(key, value)| key.starts_with("g/0@")
                    && String::from_utf8_lossy(value).contains(&t.to_string())),
            "the clock reading is kept as its step's outcome, which stands for the \
             call's own record once it is made"
        );
        return;
    }
    let is_journal = |key: &str| key.starts_with("runtara:v2:[\"journal\"");
    let journal: Vec<&String> = written.iter().filter(|id| is_journal(id)).collect();
    assert_eq!(
        journal.len(),
        4,
        "four journal steps, each recorded once across both launches: {written:?}"
    );
    let mut unique = journal.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(
        unique.len(),
        4,
        "no journal key re-recorded on replay: {journal:?}"
    );
    let checkpoints = host.checkpoints.lock().unwrap();
    assert!(
        checkpoints
            .iter()
            .any(|(key, value)| is_journal(key) && value.as_slice() == t.to_string().as_bytes()),
        "the clock reading is checkpointed as its JSON number"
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
                (let [_ (wf/log :info "tick")]
                  (if (< idx 2) (recur (conj (or prev []) [t label idx]) (inc idx)) prev)))]
    {:t t :each each :loops loops}))"#;
    let compiled = runtara_workflows::lisp_compile::compile_lisp_workflow(
        source,
        &HashMap::new(),
        runtara_workflows::lisp_compile::LispCompileOptions {
            output_dir: temp.path().join("build"),
            runtime_components_dir: components_dir.clone(),
            agents_dirs: Vec::new(),
            workflow_id: "captures".to_string(),
            tenant_id: "direct-wasm-execute".to_string(),
            version: 1,
            track_events: false,
            stdlib: None,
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
    let compiled = runtara_workflows::lisp_compile::compile_lisp_workflow(
        source,
        &HashMap::new(),
        runtara_workflows::lisp_compile::LispCompileOptions {
            output_dir: temp.path().join("build"),
            runtime_components_dir: components_dir.clone(),
            agents_dirs: Vec::new(),
            workflow_id: "on-timeout".to_string(),
            tenant_id: "direct-wasm-execute".to_string(),
            version: 1,
            track_events: false,
            stdlib: None,
        },
    )
    .expect("on-timeout workflow compiles");
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let exit = match run_invoke_once(
        &compiled.binary_path,
        host.clone(),
        br#"{"order":"SO-1"}"#.to_vec(),
    ) {
        // Compiled by the Runtara Lisp compiler, a wait whose millisecond
        // has not passed when it is asked suspends the run, where the way
        // in use waits it out inside the launch: launched again once it has
        // passed, the run goes on.
        runtara_component_host::InvokeExit::Suspended(_)
            if runtara_workflows::lisp_module::LispLowering::current()
                == runtara_workflows::lisp_module::LispLowering::Module =>
        {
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
    let compiled = runtara_workflows::lisp_compile::compile_lisp_workflow(
        source,
        &HashMap::new(),
        runtara_workflows::lisp_compile::LispCompileOptions {
            output_dir: temp.path().join("build"),
            runtime_components_dir: components_dir.clone(),
            agents_dirs: Vec::new(),
            workflow_id: "round".to_string(),
            tenant_id: "direct-wasm-execute".to_string(),
            version: 1,
            track_events: false,
            stdlib: None,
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

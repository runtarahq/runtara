//! A workflow compiled by the Runtara Lisp compiler into a component of the
//! workflow's world, run on a runner as any workflow is: the route by which
//! a real run uses the module lowering (`docs/lisp-module.md`).
//!
//! `compile_lisp_workflow` makes the artifact, with the agents it calls
//! composed into it, and nothing but the ordinary component path runs it.
//!
//! Needs the staged components (`scripts/build-agent-components.sh`), which
//! include the runtime module such a workflow is linked with, and
//! `runtara-run` (`cargo build -p runtara-run`), which runs each launch.
// The AI agent template (`docs/examples/ai-agent.rt`), run as written.
mod ai_agent_template;
mod document_eval;

use super::lisp_compile::{LispCompileOptions, compile_lisp_workflow};
use super::on_runner::OnRunner;
use super::*;
use runtara_component_host::InstanceWaitHost;
use runtara_component_host::instance_wait_host::{
    InstanceWaitAuthority, InstanceWaitError, InstanceWaitErrorCode, InstanceWaitMode,
    InstanceWaitOutcome, InstanceWaitPoll, InstanceWaitRequest, InstanceWaitResolution,
    InstanceWaitStatus,
};
use runtara_component_host::lifecycle::WorkflowWake;
use runtara_component_host::outbound_http::{
    Destination, OutboundContext, OutboundError, OutboundHttpHost, RequestOptions, Response,
};
use runtara_component_host::{InvokeExit, InvokeRunResult};
use runtara_workflows::compile::NativeCompilationResult;
use serde_json::json;

/// A model provider (and optional MCP server), where the host sends an
/// agent's outbound HTTP requests: answers with what a test gave it in order,
/// and keeps what it was sent. A queued `Value::Null` (or empty queue) answers
/// HTTP 500 so tests can exercise transient retries.
#[derive(Default)]
struct Provider {
    answers: Mutex<std::collections::VecDeque<Value>>,
    requests: Mutex<Vec<Value>>,
    timeouts_ms: Mutex<Vec<Option<u64>>>,
    mcp_requests: Mutex<Vec<(Value, Option<u64>)>>,
}

#[async_trait::async_trait]
impl OutboundHttpHost for Provider {
    async fn request(
        &self,
        _context: &OutboundContext,
        request: RequestOptions,
    ) -> Result<Response, OutboundError> {
        let is_mcp = matches!(
            &request.destination,
            Destination::Connection(conn) if conn.connection_id.starts_with("mcp:")
        );
        let sent = request.body.as_deref().unwrap_or(b"null");
        let body: Value = serde_json::from_slice(sent).unwrap_or(Value::Null);
        if is_mcp {
            let method = body["method"].as_str().unwrap_or_default().to_string();
            self.mcp_requests
                .lock()
                .unwrap()
                .push((body.clone(), request.timeout_ms));
            return Ok(match method.as_str() {
                "initialize" => Response {
                    status: 200,
                    headers: vec![
                        ("Content-Type".into(), "application/json".into()),
                        ("Mcp-Session-Id".into(), "sess-1".into()),
                    ],
                    body: json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "result": {
                            "protocolVersion": "2025-03-26",
                            "capabilities": {"tools": {}},
                            "serverInfo": {"name": "crm", "version": "1.0"}
                        }
                    })
                    .to_string()
                    .into_bytes(),
                },
                "notifications/initialized" => Response {
                    status: 202,
                    headers: Vec::new(),
                    body: Vec::new(),
                },
                "tools/list" => Response {
                    status: 200,
                    headers: vec![("Content-Type".into(), "application/json".into())],
                    body: json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "result": {
                            "tools": [{
                                "name": "list_orders",
                                "description": "List open orders",
                                "inputSchema": {
                                    "type": "object",
                                    "properties": {"open": {"type": "boolean"}}
                                }
                            }]
                        }
                    })
                    .to_string()
                    .into_bytes(),
                },
                "tools/call" => Response {
                    status: 200,
                    headers: vec![("Content-Type".into(), "application/json".into())],
                    body: json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "result": {
                            "content": [{"type": "text", "text": "{\"orders\":2}"}]
                        }
                    })
                    .to_string()
                    .into_bytes(),
                },
                _ => Response {
                    status: 400,
                    headers: vec![("Content-Type".into(), "application/json".into())],
                    body: json!({"error": format!("unexpected MCP method {method}")})
                        .to_string()
                        .into_bytes(),
                },
            });
        }
        self.requests.lock().unwrap().push(body);
        self.timeouts_ms.lock().unwrap().push(request.timeout_ms);
        let answer = self.answers.lock().unwrap().pop_front();
        match answer {
            Some(val) if !val.is_null() => Ok(Response {
                status: 200,
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: val.to_string().into_bytes(),
            }),
            _ => Ok(Response {
                status: 500,
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: json!({"error": {"message": "transient provider error"}})
                    .to_string()
                    .into_bytes(),
            }),
        }
    }
}

/// The host's connection service, as a test has it: every connection is of
/// the integration its id names, and one named `absent` does not exist.
struct Connections;

#[async_trait::async_trait]
impl runtara_component_host::ConnectionResolverHost for Connections {
    async fn describe(&self, _tenant: &str, connection_id: String) -> Result<Vec<u8>, String> {
        if connection_id == "absent" {
            return Err("there is no such connection".to_string());
        }
        let integration = match connection_id.split_once(':') {
            Some((integration, _)) => integration.to_string(),
            None => format!("kind-of-{connection_id}"),
        };
        Ok(json!({
            "connectionId": connection_id,
            "integrationId": integration,
        })
        .to_string()
        .into_bytes())
    }
}

/// The runs a workflow waits on, as a test says they ended: a wait is open
/// until every run it names has, or any of them under `:mode :any`.
#[derive(Default)]
struct OtherRuns {
    ended: Mutex<Vec<InstanceWaitOutcome>>,
    waits: Mutex<HashMap<String, InstanceWaitRequest>>,
    refused: Mutex<HashMap<String, InstanceWaitError>>,
    /// Every wait's deadline has passed: an open wait resolves `deadline`.
    expired: Mutex<bool>,
}

impl OtherRuns {
    fn refuse(&self, instance_id: &str, error: InstanceWaitError) {
        self.refused
            .lock()
            .unwrap()
            .insert(instance_id.to_string(), error);
    }

    fn admit(&self, instance_id: &str) {
        self.refused.lock().unwrap().remove(instance_id);
    }

    /// Every wait's deadline passes now.
    fn expire(&self) {
        *self.expired.lock().unwrap() = true;
    }

    fn forget_waits(&self) {
        self.waits.lock().unwrap().clear();
    }

    fn end(&self, instance_id: &str, output: Value) {
        self.end_as(
            instance_id,
            InstanceWaitStatus::Completed,
            Some(output),
            None,
        );
    }

    /// A run ended as `status`, with its output or its error: what a wait on
    /// it sees.
    fn end_as(
        &self,
        instance_id: &str,
        status: InstanceWaitStatus,
        output: Option<Value>,
        error: Option<Value>,
    ) {
        self.ended.lock().unwrap().push(InstanceWaitOutcome {
            instance_id: instance_id.to_string(),
            status,
            finished_at_ms: Some(1),
            output: output.map(|output| output.to_string().into_bytes()),
            output_bytes: None,
            output_omitted: false,
            error: error.map(|error| error.to_string().into_bytes()),
            error_omitted: false,
        });
    }

    fn read(&self, request: &InstanceWaitRequest) -> InstanceWaitPoll {
        let ended = self.ended.lock().unwrap();
        let finished: Vec<InstanceWaitOutcome> = ended
            .iter()
            .filter(|run| request.instance_ids.contains(&run.instance_id))
            .cloned()
            .collect();
        let remaining: Vec<String> = request
            .instance_ids
            .iter()
            .filter(|id| !finished.iter().any(|run| &run.instance_id == *id))
            .cloned()
            .collect();
        let settled = match request.mode {
            InstanceWaitMode::All => remaining.is_empty(),
            InstanceWaitMode::Any => !finished.is_empty(),
        };
        let expired = *self.expired.lock().unwrap() && request.deadline_ms.is_some();
        InstanceWaitPoll {
            mode: request.mode,
            resolution: if settled {
                Some(InstanceWaitResolution::Satisfied)
            } else if expired {
                Some(InstanceWaitResolution::Deadline)
            } else {
                None
            },
            finished,
            remaining,
            deadline_ms: request.deadline_ms,
        }
    }
}

#[async_trait::async_trait]
impl InstanceWaitHost for OtherRuns {
    async fn register(
        &self,
        _authority: &InstanceWaitAuthority,
        wait_id: &str,
        request: InstanceWaitRequest,
    ) -> Result<InstanceWaitPoll, InstanceWaitError> {
        let refused = self.refused.lock().unwrap();
        if let Some(error) = request.instance_ids.iter().find_map(|id| refused.get(id)) {
            return Err(error.clone());
        }
        drop(refused);
        let poll = self.read(&request);
        self.waits
            .lock()
            .unwrap()
            .insert(wait_id.to_string(), request);
        Ok(poll)
    }

    async fn poll(
        &self,
        _authority: &InstanceWaitAuthority,
        wait_id: &str,
    ) -> Result<InstanceWaitPoll, InstanceWaitError> {
        let request = self.waits.lock().unwrap().get(wait_id).cloned();
        match request {
            Some(request) => Ok(self.read(&request)),
            None => Err(InstanceWaitError::new(
                InstanceWaitErrorCode::NotFound,
                "no such wait",
            )),
        }
    }
}

fn wrapped_input(data: Value) -> Value {
    json!({"data": data, "variables": {}})
}

/// A runner of this test's own, with a state service: the run's state is
/// kept by the runner's, and a test must not read another's.
fn executor() -> OnRunner {
    executor_keeping_state_in(Arc::new(
        runtara_component_host::run_state_host::EphemeralRunStateHost::new(Default::default()),
    ))
}

/// [`executor`], with the state service a test gives it.
fn executor_keeping_state_in(state: Arc<dyn runtara_component_host::RunStateHost>) -> OnRunner {
    OnRunner::keeping_state_in("lisp-component", state)
}

/// Compile `source` under the module lowering, as the entry that makes a
/// workflow's artifact does when asked to.
fn compile_in(
    source: &str,
    build: &Path,
    agents_dirs: Vec<PathBuf>,
) -> Result<NativeCompilationResult, String> {
    let options = LispCompileOptions {
        output_dir: build.to_path_buf(),
        runtime_components_dir: shared_components_dir(),
        agents_dirs,
        workflow_id: "lisp-component".to_string(),
        version: 1,
    };
    compile_lisp_workflow(source, &HashMap::new(), options)
}

/// A compiled workflow and where it was built.
struct Built {
    _temp: tempfile::TempDir,
    compiled: NativeCompilationResult,
}

fn build(source: &str) -> Built {
    let temp = tempfile::tempdir().expect("tempdir");
    let compiled = compile_in(source, &temp.path().join("build"), Vec::new())
        .unwrap_or_else(|error| panic!("{error}\n{source}"));
    Built {
        _temp: temp,
        compiled,
    }
}

/// Why `source` is not compiled.
fn refused(source: &str, agents_dirs: Vec<PathBuf>) -> String {
    let temp = tempfile::tempdir().expect("tempdir");
    match compile_in(source, &temp.path().join("build"), agents_dirs) {
        Ok(_) => panic!("compiled:\n{source}"),
        Err(error) => error,
    }
}

/// One launch through the ordinary component path: the artifact placed on
/// the runner as a workflow and run through its entry.
fn launch(
    executor: &OnRunner,
    built: &Built,
    host: Arc<CheckpointingRuntimeHost>,
    input: Value,
) -> InvokeExit {
    run(executor, built, host, input).exit
}

/// [`launch`], with what the runner reports beside how the run ended.
fn run(
    executor: &OnRunner,
    built: &Built,
    host: Arc<CheckpointingRuntimeHost>,
    input: Value,
) -> InvokeRunResult {
    host.keep_state_in(executor.run_state());
    executor.run_path(
        &built.compiled.binary_path,
        host,
        input.to_string().into_bytes(),
    )
}

fn completed(exit: InvokeExit) -> Value {
    match exit {
        InvokeExit::Completed(bytes) => serde_json::from_slice(&bytes).expect("output is JSON"),
        other => panic!("the run did not complete: {other:?}"),
    }
}

fn events_of(host: &CheckpointingRuntimeHost, kind: &str) -> Vec<Value> {
    host.custom_events
        .lock()
        .unwrap()
        .iter()
        .filter(|(event, _)| event == kind)
        .map(|(_, payload)| serde_json::from_slice(payload).expect("an event is JSON"))
        .collect()
}

#[test]
fn pure_code_and_control_flow_give_the_runs_result() {
    let executor = executor();
    let built = build(
        r#"(ns demo.totals (:require [runtara.core :as wf] [runtara.string :as str]))
(def config {:name "totals" :variables {:rate {:type :number :value 2}}})
(defn run [data ctx]
  (let [lines (mapv (fn [line] (* (:qty line) (:price line))) (:lines data))
        total (reduce + 0 lines)
        tier (cond (> total 100) "large" (> total 10) "medium" :else "small")
        counted (loop [prev nil idx 0]
                  (let [_ (wf/log :info "pass")]
                    (if (< idx 3) (recur (conj (or prev []) (* idx idx)) (inc idx)) prev)))]
    {:total total
     :tier tier
     :label (str/upper-case (:name data))
     :squares counted
     :rate (:rate (:variables ctx))}))"#,
    );

    // The artifact is a component with the entry every workflow's has, and
    // carries the metadata a workflow's artifact does.
    let wasm = fs::read(&built.compiled.binary_path).unwrap();
    assert!(wasmparser::Parser::is_component(&wasm));
    assert!(
        runtara_component_host::lifecycle::require_workflow_entry(&wasm).is_ok(),
        "the artifact exports the workflow's entry"
    );
    assert_eq!(built.compiled.binary_size, wasm.len());
    assert_eq!(built.compiled.default_variables, json!({"rate": 2}));
    let metadata: Value = serde_json::from_slice(
        &fs::read(
            built
                .compiled
                .build_dir
                .join(runtara_workflows::direct_wasm::DIRECT_WORKFLOW_ARTIFACT_METADATA_FILENAME),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(metadata["agentComponents"], json!([]));
    assert_eq!(
        metadata["composedWasm"]["sha256"],
        json!(built.compiled.binary_checksum)
    );
    assert!(metadata["memoryFloorBytes"].as_u64().unwrap() > 0);

    // Input as the API stores it: the data, and the variables beside it.
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let output = completed(launch(
        &executor,
        &built,
        host,
        json!({
            "data": {"name": "order", "lines": [{"qty": 2, "price": 5}, {"qty": 1, "price": 7}]},
            "variables": {"rate": 3},
        }),
    ));
    assert_eq!(
        output,
        json!({"total": 17, "tier": "medium", "label": "ORDER", "squares": [0, 1, 4], "rate": 3})
    );

    // Input that is the data itself.
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let output = completed(launch(
        &executor,
        &built,
        host,
        json!({"name": "big", "lines": [{"qty": 20, "price": 50}]}),
    ));
    assert_eq!(output["total"], 1000);
    assert_eq!(output["tier"], "large");
    assert_eq!(output["rate"], Value::Null);
}

#[test]
fn a_failure_is_the_runs_error() {
    let executor = executor();
    let built = build(
        r#"(ns demo.fail)
(def config {:name "fail"})
(defn run [data]
  (if (:ok data)
    {:ok true}
    (fail {:code "ORDER_REJECTED" :message (str "order " (:id data) " was rejected")
           :category "permanent"})))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    match launch(&executor, &built, host.clone(), json!({"id": 7})) {
        InvokeExit::Failed(error) => {
            assert_eq!(error.code, "ORDER_REJECTED");
            assert_eq!(error.message, "order 7 was rejected");
            assert_eq!(error.category, "permanent");
        }
        other => panic!("the run did not fail: {other:?}"),
    }
    // A failure caught is no failure of the run, and an operator's refusal
    // is one.
    assert_eq!(
        completed(launch(&executor, &built, host, json!({"ok": true}))),
        json!({"ok": true})
    );
    let caught = build(
        r#"(ns demo.caught)
(def config {:name "caught"})
(defn run [data]
  {:caught (try (fn [] (fail {:code "INNER" :message "inside"})) (fn [err] (:code err)))
   :ratio (/ 1 (:by data))})"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    assert_eq!(
        completed(launch(&executor, &caught, host.clone(), json!({"by": 4}))),
        json!({"caught": "INNER", "ratio": 0.25})
    );
    match launch(&executor, &caught, host, json!({"by": 0})) {
        InvokeExit::Failed(error) => {
            assert!(error.message.contains("zero"), "{error:?}");
        }
        other => panic!("the run did not fail: {other:?}"),
    }
}

#[test]
fn a_log_line_is_an_event_of_the_run() {
    let executor = executor();
    let built = build(
        r#"(ns demo.log (:require [runtara.core :as wf]))
(def config {:name "log"})
(defn run [data]
  (let [_ ^{:id "note" :context {:n (:n data)}} (wf/log :warning (str "saw " (:n data)))]
    {:logged true}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    assert_eq!(
        completed(launch(&executor, &built, host.clone(), json!({"n": 3}))),
        json!({"logged": true})
    );
    let logs = events_of(&host, "workflow_log");
    assert_eq!(logs.len(), 1, "{logs:?}");
    assert_eq!(logs[0]["message"], "saw 3");
    assert_eq!(logs[0]["level"], "warn");
    assert_eq!(logs[0]["step_id"], "note");
    assert_eq!(logs[0]["step_type"], "Log");
    assert_eq!(logs[0]["context"], json!({"n": 3}));
    assert!(logs[0]["timestamp_ms"].as_u64().unwrap() > 0);
    // Every step is reported, the log's among them.
    assert_eq!(events_of(&host, "step_debug_start").len(), 1);

    // Launched again over the same checkpoints, the line is not written
    // twice: the step's outcome was recorded.
    assert_eq!(
        completed(launch(&executor, &built, host.clone(), json!({"n": 3}))),
        json!({"logged": true})
    );
    assert_eq!(events_of(&host, "workflow_log").len(), 1);
}

/// Every run reports its steps, whatever it was compiled with: there is no
/// switch.
#[test]
fn a_run_reports_its_steps() {
    const SOURCE: &str = r#"(ns demo.steps (:require [runtara.core :as wf]))
(def config {:name "steps"})
(defn run [data]
  (let [at ^{:id "clock"} (wf/now {})]
    {:at at}))"#;
    let executor = executor();
    for built in [build(SOURCE), build(SOURCE)] {
        // The run is not debugged.
        let host = Arc::new(CheckpointingRuntimeHost::new());
        let output = completed(launch(&executor, &built, host.clone(), json!({})));
        let started = events_of(&host, "step_debug_start");
        let ended = events_of(&host, "step_debug_end");
        assert_eq!(started.len(), 1, "{started:?}");
        assert_eq!(started[0]["step_id"], "clock");
        assert_eq!(started[0]["step_type"], "Journal");
        assert_eq!(ended.len(), 1, "{ended:?}");
        assert_eq!(ended[0]["step_id"], "clock");
        assert_eq!(ended[0]["outputs"], output["at"]);
    }
}

#[test]
fn recorded_values_are_the_same_on_a_relaunch_over_the_same_checkpoints() {
    let executor = executor();
    let built = build(
        r#"(ns demo.recorded (:require [runtara.core :as wf]))
(def config {:name "recorded"})
(defn run [data]
  (let [at (wf/now)
        id (wf/random-uuid)
        die (wf/rand-int 1000000)
        chance (wf/rand)]
    {:at at :id id :die die :chance chance}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let first = completed(launch(&executor, &built, host.clone(), json!({})));
    let at = first["at"]
        .as_u64()
        .expect("the clock is epoch milliseconds");
    assert!(at > 1_600_000_000_000, "{at}");
    let id = first["id"].as_str().expect("an id is a string");
    assert_eq!(id.len(), 36, "{id}");
    assert_eq!(&id[14..15], "4", "a version 4 UUID: {id}");
    assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"), "{id}");
    assert!((0..1_000_000).contains(&first["die"].as_i64().unwrap()));
    let chance = first["chance"].as_f64().unwrap();
    assert!((0.0..1.0).contains(&chance), "{chance}");

    // The values went to the run's checkpoints, through `runtara:api`.
    let written = host.written.lock().unwrap().len();
    assert!(written >= 4, "{written}");

    // The clock moves an hour; a relaunch over the same checkpoints sees what
    // the first launch recorded, and records nothing more.
    *host.clock_offset_ms.lock().unwrap() = 3_600_000;
    let second = completed(launch(&executor, &built, host.clone(), json!({})));
    assert_eq!(second, first);
    assert_eq!(host.written.lock().unwrap().len(), written);

    // A run of its own records values of its own.
    let other = Arc::new(CheckpointingRuntimeHost::new());
    let third = completed(launch(&executor, &built, other, json!({})));
    assert_ne!(third["id"], first["id"]);
}

#[test]
fn state_is_written_and_read_back() {
    let executor = executor();
    let built = build(
        r#"(ns demo.state (:require [runtara.core :as wf]))
(def config {:name "state" :state {:phase {:type :string} :count {:type :integer}}})
(defn run [data]
  (let [before ^{:id "before"} (wf/get-state {})
        _ ^{:id "first"} (wf/set-state {:phase "started" :count (:n data)})
        _ ^{:id "second"} (wf/set-state {:phase "done"})
        after ^{:id "after"} (wf/get-state {})]
    {:before before :after after}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let output = completed(launch(&executor, &built, host.clone(), json!({"n": 5})));
    assert_eq!(
        output,
        json!({"before": {}, "after": {"phase": "done", "count": 5}})
    );
    // A relaunch reads what the first launch read, and writes nothing twice.
    assert_eq!(
        completed(launch(&executor, &built, host, json!({"n": 5}))),
        output
    );
}

// ---------------------------------------------------------------------------
// Agents
// ---------------------------------------------------------------------------

/// The service an agent's requests reach, where the host sends them: it
/// answers each with the next status a test gave it (200 when it gave none),
/// after a wait when the test asked for one, and keeps what it was sent.
#[derive(Default)]
struct Service {
    statuses: Mutex<std::collections::VecDeque<u16>>,
    wait: Mutex<Duration>,
    /// When set, only a request whose address has this text waits.
    wait_only_for: Mutex<Option<&'static str>>,
    requests: Mutex<Vec<RequestOptions>>,
    /// How many requests are being answered now, and the most there were at
    /// once.
    in_flight: std::sync::atomic::AtomicUsize,
    most_in_flight: std::sync::atomic::AtomicUsize,
    /// When above one: a request is not answered until that many have been
    /// in flight at once. Calls that overlap pass; calls made one after
    /// another are held, and the count shows it.
    together: std::sync::atomic::AtomicUsize,
    /// The requests given up before they were answered: the agent that sent
    /// one was asked to stop.
    given_up: std::sync::atomic::AtomicUsize,
}

/// One request while the service answers it.
struct InFlight<'a> {
    service: &'a Service,
    answered: bool,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering::SeqCst;
        self.service.in_flight.fetch_sub(1, SeqCst);
        if !self.answered {
            self.service.given_up.fetch_add(1, SeqCst);
        }
    }
}

impl Service {
    fn answer_with(&self, statuses: &[u16]) {
        *self.statuses.lock().unwrap() = statuses.iter().copied().collect();
    }

    /// How many requests it was sent since this was last asked.
    fn sent(&self) -> usize {
        std::mem::take(&mut *self.requests.lock().unwrap()).len()
    }
}

#[async_trait::async_trait]
impl OutboundHttpHost for Service {
    async fn request(
        &self,
        _context: &OutboundContext,
        request: RequestOptions,
    ) -> Result<Response, OutboundError> {
        use std::sync::atomic::Ordering::SeqCst;
        let now = self.in_flight.fetch_add(1, SeqCst) + 1;
        self.most_in_flight.fetch_max(now, SeqCst);
        let mut in_flight = InFlight {
            service: self,
            answered: false,
        };
        // Held until as many requests as the test expects have been in
        // flight at once, and not for ever: a test that expects what does
        // not happen reads the count and fails.
        let held = std::time::Instant::now();
        while self.most_in_flight.load(SeqCst) < self.together.load(SeqCst)
            && held.elapsed() < Duration::from_secs(20)
        {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let url = match &request.destination {
            Destination::Public(url) => url.clone(),
            Destination::Connection(connection) => connection.url.clone(),
        };
        let wait = *self.wait.lock().unwrap();
        let waits = self
            .wait_only_for
            .lock()
            .unwrap()
            .is_none_or(|text| url.contains(text));
        if waits && !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        in_flight.answered = true;
        self.requests.lock().unwrap().push(request);
        let status = self.statuses.lock().unwrap().pop_front().unwrap_or(200);
        Ok(Response {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: json!({"asked": url}).to_string().into_bytes(),
        })
    }
}

/// A test's runner and what stands behind it: the service its agents'
/// requests reach, and the runs a workflow may wait on.
struct Harness {
    executor: OnRunner,
    service: Arc<Service>,
    other_runs: Arc<OtherRuns>,
    /// The runs a workflow starts as children of its own.
    children: Arc<Children>,
    /// A directory of agents, as a compile is given one.
    agents: tempfile::TempDir,
}

impl Harness {
    fn new() -> Self {
        let service = Arc::new(Service::default());
        Self::over(service.clone(), service)
    }

    /// A harness whose agents' requests reach `outbound`.
    fn over(outbound: Arc<dyn OutboundHttpHost>, service: Arc<Service>) -> Self {
        Self::with(executor(), outbound, service)
    }

    /// A harness over a runner a test made.
    fn with(
        executor: OnRunner,
        outbound: Arc<dyn OutboundHttpHost>,
        service: Arc<Service>,
    ) -> Self {
        executor
            .set_outbound_http(outbound)
            .expect("the outbound service is set once");
        executor
            .set_connection_resolver(Arc::new(Connections))
            .expect("the connection service is set once");
        let other_runs = Arc::new(OtherRuns::default());
        executor
            .set_instance_wait_host(other_runs.clone())
            .expect("the wait host is set once");
        let children = Arc::new(Children {
            waits: other_runs.clone(),
            ..Default::default()
        });
        executor
            .set_control_host(children.clone())
            .expect("the control host is set once");
        // A directory of agents holds agents only.
        let agents = tempfile::tempdir().expect("tempdir");
        for agent in ["testkit", "http", "ai_tools", "mcp"] {
            for extension in ["wasm", "meta.json"] {
                let file = format!("runtara_agent_{agent}.{extension}");
                fs::copy(
                    shared_components_dir().join(&file),
                    agents.path().join(&file),
                )
                .unwrap_or_else(|error| panic!("{file}: {error}"));
            }
        }
        Self {
            executor,
            service,
            other_runs,
            children,
            agents,
        }
    }

    fn build(&self, source: &str) -> Built {
        self.build_with(source, &HashMap::new())
    }

    /// [`Self::build`], with the source of each workflow `source` may run.
    fn build_with(&self, source: &str, children: &HashMap<String, String>) -> Built {
        let temp = tempfile::tempdir().expect("tempdir");
        let options = LispCompileOptions {
            output_dir: temp.path().join("build"),
            runtime_components_dir: shared_components_dir(),
            agents_dirs: vec![self.agents.path().to_path_buf()],
            workflow_id: "lisp-component".to_string(),
            version: 1,
        };
        let compiled = compile_lisp_workflow(source, children, options)
            .unwrap_or_else(|error| panic!("{error}\n{source}"));
        Built {
            _temp: temp,
            compiled,
        }
    }

    fn launch(
        &self,
        built: &Built,
        host: &Arc<CheckpointingRuntimeHost>,
        input: Value,
    ) -> InvokeExit {
        launch(&self.executor, built, host.clone(), input)
    }
}

fn suspended(exit: InvokeExit) -> Vec<WorkflowWake> {
    match exit {
        InvokeExit::Suspended(wakes) => wakes,
        other => panic!("the run did not suspend: {other:?}"),
    }
}

fn failed(exit: InvokeExit) -> (runtara_component_host::lifecycle::WorkflowErrorInfo, Value) {
    match exit {
        InvokeExit::Failed(error) => {
            let details = serde_json::from_str(error.details.as_deref().unwrap_or("null"))
                .expect("an error's details are JSON");
            (error, details)
        }
        other => panic!("the run did not fail: {other:?}"),
    }
}

fn wall_clock_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

#[test]
fn an_agent_is_composed_in_and_called_once_however_often_the_run_is_launched() {
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.call (:require [testkit :as tk] [http :as http]))
(def config {:name "call"})
(defn run [data]
  (let [echo (tk/return-input {:value (:x data)})
        slept (tk/delay-in-ms {:delay_value 300})
        page ^{:id "fetch"} (http/http-request {:url "https://service.test/orders" :method "GET"})]
    {:echo echo :slept slept :status (:status_code page) :asked (:asked (:body page))
     :twice (* 2 (:n data))}))"#,
    );

    // The artifact is one component, with the agents it calls recorded as
    // the server reads them.
    let wasm = fs::read(&built.compiled.binary_path).unwrap();
    assert!(wasmparser::Parser::is_component(&wasm));
    assert!(runtara_component_host::lifecycle::require_workflow_entry(&wasm).is_ok());
    let metadata: Value = serde_json::from_slice(
        &fs::read(
            built
                .compiled
                .build_dir
                .join(runtara_workflows::direct_wasm::DIRECT_WORKFLOW_ARTIFACT_METADATA_FILENAME),
        )
        .unwrap(),
    )
    .unwrap();
    let agents = metadata["agentComponents"].as_array().unwrap();
    let mut ids: Vec<&str> = agents
        .iter()
        .map(|agent| agent["agentId"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, ["http", "testkit"]);
    for agent in agents {
        assert_eq!(agent["kind"], "agent");
        assert_eq!(agent["wasm"]["sha256"].as_str().map(str::len), Some(64));
        assert_eq!(
            agent["meta"]["file"]["sha256"].as_str().map(str::len),
            Some(64)
        );
    }
    assert_eq!(metadata["workflowAgentSafety"]["maySuspendOrSleep"], true);

    let host = Arc::new(CheckpointingRuntimeHost::new());
    let input = json!({"data": {"x": "hello", "n": 21}, "variables": {}});
    let started = std::time::Instant::now();
    let output = completed(harness.launch(&built, &host, input.clone()));
    assert_eq!(
        output,
        json!({"echo": "hello", "slept": 300, "status": 200,
               "asked": "https://service.test/orders", "twice": 42})
    );
    // The workflow waited for the agent that took its time.
    assert!(started.elapsed() >= Duration::from_millis(300));
    assert_eq!(harness.service.sent(), 1);

    // Launched again over the same checkpoints, nothing is called again:
    // the service is sent nothing. (How long the relaunch takes is not
    // asserted: with every test launching components at once it is no
    // measure of whether the agent that sleeps was called.)
    assert_eq!(
        completed(harness.launch(&built, &host, input.clone())),
        output
    );
    assert_eq!(harness.service.sent(), 0);

    // A run of its own makes calls of its own.
    let other = Arc::new(CheckpointingRuntimeHost::new());
    assert_eq!(completed(harness.launch(&built, &other, input)), output);
    assert_eq!(harness.service.sent(), 1);
}

#[test]
fn an_agent_s_error_is_the_step_s_and_try_catches_it() {
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.errors (:require [http :as http]))
(def config {:name "errors"})
(defn run [data]
  (let [caught (try (fn [] ^{:id "first"} (http/http-request {:url "https://service.test/a"}))
                    (fn [err] {:code (:code err) :agent (:agentId err)
                               :capability (:capabilityId err) :step (:stepId err)}))
        page ^{:id "second"} (http/http-request {:url "https://service.test/b"})]
    {:caught caught :status (:status_code page)}))"#,
    );
    // A failure no attempt can fix, caught; then an answer.
    harness.service.answer_with(&[404, 200]);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    assert_eq!(
        completed(harness.launch(&built, &host, json!({}))),
        json!({
            "caught": {"code": "HTTP_4XX", "agent": "http", "capability": "http-request",
                       "step": "first"},
            "status": 200,
        })
    );
    assert_eq!(harness.service.sent(), 2);

    // Not caught, it is the run's error, and says which step and agent.
    harness.service.answer_with(&[200, 404]);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let (error, details) = failed(harness.launch(&built, &host, json!({})));
    assert_eq!(error.code, "HTTP_4XX");
    assert_eq!(error.category, "permanent");
    assert!(error.message.contains("404"), "{error:?}");
    assert_eq!(details["stepId"], "second");
    assert_eq!(details["agentId"], "http");
    assert_eq!(details["attributes"]["status_code"], "404");
    assert_eq!(harness.service.sent(), 2);
}

/// `try` handlers nest as deep as they are written: each handler's own
/// failure is caught by the one inside it, five deep.
#[test]
fn a_failure_in_a_handler_is_caught_by_the_handler_inside_it_five_deep() {
    let harness = Harness::new();
    let fails =
        |code: &str| format!(r#"(fail {{:category :permanent :code "{code}" :message "m"}})"#);
    let mut body = "{:codes [(:code e1) (:code e2) (:code e3) (:code e4) (:code e5)]}".to_string();
    for level in (1..=5).rev() {
        body = format!(
            "(try (fn [] {}) (fn [e{level}] {body}))",
            fails(&format!("L{level}"))
        );
    }
    let built = harness.build(&format!(
        "(ns demo.handlers)\n(def config {{:name \"handlers\"}})\n(defn run [data]\n  {body})"
    ));
    let host = Arc::new(CheckpointingRuntimeHost::new());
    assert_eq!(
        completed(harness.launch(&built, &host, json!({}))),
        json!({"codes": ["L1", "L2", "L3", "L4", "L5"]})
    );
}

const ONE_CALL: &str = r#"(ns demo.retry (:require [http :as http]))
(def config {:name "retry"})
(defn run [data]
  (let [page OPTIONS(http/http-request {:url "https://service.test/flaky"})]
    {:status (:status_code page)}))"#;

#[test]
fn a_call_that_fails_is_made_again_until_it_answers_or_its_retries_run_out() {
    let harness = Harness::new();
    let built = harness.build(&ONE_CALL.replace("OPTIONS", "^{:max-retries 3 :retry-delay-ms 5} "));

    // Two failures another attempt may fix, then an answer.
    harness.service.answer_with(&[503, 503, 200]);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    assert_eq!(
        completed(harness.launch(&built, &host, json!({}))),
        json!({"status": 200})
    );
    assert_eq!(harness.service.sent(), 3);

    // More failures than retries: the last failure is the call's, and names
    // the step the call is.
    harness.service.answer_with(&[503; 10]);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let (error, details) = failed(harness.launch(&built, &host, json!({})));
    assert_eq!(error.code, "HTTP_5XX");
    assert_eq!(details["stepId"], "page");
    assert_eq!(details["agentId"], "http");
    assert_eq!(harness.service.sent(), 4);

    // A failure no attempt can fix is not retried.
    harness.service.answer_with(&[404; 10]);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let (error, _) = failed(harness.launch(&built, &host, json!({})));
    assert_eq!(error.code, "HTTP_4XX");
    assert_eq!(harness.service.sent(), 1);
}

#[test]
fn a_retry_s_delay_suspends_the_run_and_the_failed_attempt_is_not_made_again() {
    let harness = Harness::new();
    // No options: three retries, a second apart at first.
    let built = harness.build(&ONE_CALL.replace("OPTIONS", ""));
    harness.service.answer_with(&[503]);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let due = match suspended(harness.launch(&built, &host, json!({}))).as_slice() {
        [WorkflowWake::At(due)] => *due,
        other => panic!("{other:?}"),
    };
    assert_eq!(harness.service.sent(), 1);
    let now = wall_clock_ms();
    assert!(due > now && due <= now + 1_000, "{due} from {now}");

    *host.clock_offset_ms.lock().unwrap() = 1_001;
    assert_eq!(
        completed(harness.launch(&built, &host, json!({}))),
        json!({"status": 200})
    );
    assert_eq!(harness.service.sent(), 1);
}

#[test]
fn a_call_is_given_its_connection_and_held_to_its_time_limit() {
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.options (:require [http :as http]))
(def config {:name "options"})
(defn run [data]
  (let [page ^{:id "fetch" :connection (:connection data)} (http/http-request {:url "/orders"})
        slow (try (fn [] ^{:id "slow" :timeout-ms (:limit data) :max-retries 0} (http/http-request {:url "https://service.test/slow"}))
                  (fn [err] {:code (:code err) :retryable (:retryable err) :step (:stepId err)}))]
    {:status (:status_code page) :slow (or (:code slow) (:status_code slow))}))"#,
    );
    // The agent is told which connection to use, as the run's connection
    // service describes it, and none of its parameters: the host attaches
    // them to what the agent sends.
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let output = completed(harness.launch(
        &built,
        &host,
        json!({"connection": "http_bearer:orders", "limit": 60000}),
    ));
    assert_eq!(output, json!({"status": 200, "slow": 200}));
    let requests = std::mem::take(&mut *harness.service.requests.lock().unwrap());
    assert_eq!(requests.len(), 2);
    match &requests[0].destination {
        Destination::Connection(connection) => {
            assert_eq!(connection.connection_id, "http_bearer:orders");
            assert_eq!(connection.url, "/orders");
        }
        other => panic!("the request used no connection: {other:?}"),
    }
    assert!(matches!(&requests[1].destination, Destination::Public(_)));

    // A connection the run does not have fails the call, and is not retried.
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let (error, details) = failed(harness.launch(
        &built,
        &host,
        json!({"connection": "absent", "limit": 60000}),
    ));
    assert_eq!(error.code, "CONNECTION_NOT_RESOLVED");
    assert_eq!(details["stepId"], "fetch");
    assert_eq!(harness.service.sent(), 0);

    // A call that takes longer than its limit fails as one that timed out.
    *harness.service.wait.lock().unwrap() = Duration::from_millis(250);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let output = completed(harness.launch(
        &built,
        &host,
        json!({"connection": "http_bearer:orders", "limit": 100}),
    ));
    assert_eq!(output, json!({"status": 200, "slow": "STEP_TIMEOUT"}));
}

/// A call is cut short at its time limit: the agent is asked to stop, and
/// what it was waiting for is given up. The service here would answer in a
/// minute, and the run does not wait for it.
#[test]
fn a_call_past_its_time_limit_is_cut_short() {
    use std::sync::atomic::Ordering::SeqCst;
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.cut (:require [http :as http]))
(def config {:name "cut"})
(defn run [data]
  (let [cut (try (fn [] ^{:id "slow" :timeout-ms 100 :max-retries 0} (http/http-request {:url "https://service.test/slow"}))
                 (fn [err] {:code (:code err) :retryable (:retryable err) :step (:stepId err)}))
        after ^{:id "after"} (http/http-request {:url "https://service.test/after"})]
    {:slow cut :after (:status_code after)}))"#,
    );
    *harness.service.wait.lock().unwrap() = Duration::from_secs(60);
    *harness.service.wait_only_for.lock().unwrap() = Some("/slow");
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let output = completed(harness.launch(&built, &host, json!({})));
    assert_eq!(
        output,
        json!({
            "slow": {"code": "STEP_TIMEOUT", "retryable": true, "step": "slow"},
            "after": 200,
        })
    );
    // The slow request was dropped where the host was holding it, and only
    // the one after it was answered.
    assert_eq!(harness.service.given_up.load(SeqCst), 1);
    assert_eq!(harness.service.sent(), 1);

    // An agent that does not give way while it works cannot be asked to
    // stop: it is found late once it has answered, and fails the same way.
    let built = harness.build(
        r#"(ns demo.late (:require [testkit :as tk]))
(def config {:name "late"})
(defn run [data]
  (try (fn [] ^{:timeout-ms 50 :max-retries 0} (tk/delay-in-ms {:delay_value 300}))
       (fn [err] (:code err))))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    assert_eq!(
        completed(harness.launch(&built, &host, json!({}))),
        json!("STEP_TIMEOUT")
    );
}

// ---------------------------------------------------------------------------
// Suspension
// ---------------------------------------------------------------------------

#[test]
fn a_delay_suspends_the_run_and_a_relaunch_resumes_it_without_calling_again() {
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.park (:require [runtara.core :as wf] [http :as http]))
(def config {:name "park"})
(defn run [data]
  (let [before (http/http-request {:url "https://service.test/before"})
        _ ^{:id "pause"} (wf/delay 3600000)
        short ^{:id "blink"} (wf/delay 20)
        after (http/http-request {:url "https://service.test/after"})]
    {:before (:asked (:body before)) :after (:asked (:body after))}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());

    // The first launch calls one agent and suspends on the delay.
    let started = wall_clock_ms();
    let due = match suspended(harness.launch(&built, &host, json!({}))).as_slice() {
        [WorkflowWake::At(due)] => *due,
        other => panic!("{other:?}"),
    };
    assert!(
        due >= started + 3_600_000 && due < started + 3_700_000,
        "{due}"
    );
    assert_eq!(harness.service.sent(), 1);

    // Launched again before the delay is due, it suspends again until the
    // same moment, and calls nothing.
    assert_eq!(
        suspended(harness.launch(&built, &host, json!({}))),
        [WorkflowWake::At(due)]
    );
    assert_eq!(harness.service.sent(), 0);

    // Launched when it is due, it goes on: the first call is not made again,
    // and the short delay is waited out inside the launch.
    *host.clock_offset_ms.lock().unwrap() = 3_600_001;
    assert_eq!(
        completed(harness.launch(&built, &host, json!({}))),
        json!({"before": "https://service.test/before", "after": "https://service.test/after"})
    );
    assert_eq!(harness.service.sent(), 1);
}

#[test]
fn a_wait_for_a_signal_suspends_the_run_until_someone_answers() {
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.approval (:require [runtara.core :as wf] [http :as http]))
(def config {:name "approval"})
(defn run [data]
  (let [before (http/http-request {:url "https://service.test/before"})
        decision ^{:id "approval"} (wf/wait-for-signal
                   {:timeout-ms 86400000
                    :response-schema {:decision {:type :string :required true}}
                    :action {:key "case_review" :correlation {:caseId (:caseId data)}}})]
    {:decision (:decision decision)}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let signal = match suspended(harness.launch(&built, &host, json!({"caseId": "c-1"}))).as_slice()
    {
        [WorkflowWake::OnSignal(wait)] => {
            assert!(wait.deadline_ms.is_some());
            wait.checkpoint_id.clone()
        }
        other => panic!("{other:?}"),
    };
    assert!(signal.contains("approval"), "{signal}");
    // Launched again with no answer, it waits on the same request.
    match suspended(harness.launch(&built, &host, json!({"caseId": "c-1"}))).as_slice() {
        [WorkflowWake::OnSignal(wait)] => assert_eq!(wait.checkpoint_id, signal),
        other => panic!("{other:?}"),
    }
    host.accept_response(&signal, br#"{"decision":"approve"}"#);
    assert_eq!(
        completed(harness.launch(&built, &host, json!({"caseId": "c-1"}))),
        json!({"decision": "approve"})
    );
    assert_eq!(harness.service.sent(), 1);
}

#[test]
fn a_wait_for_a_signal_keeps_raw_payload_by_default_and_surfaces_meta_when_opted_in() {
    use runtara_core::persistence::inputs::InputAcceptanceContext;

    let harness = Harness::new();
    let payload = json!({"decision": "approve"});
    let user_ctx = InputAcceptanceContext::new(
        "user",
        "user-1",
        &json!({
            "tenantId": "secret-tenant",
            "userId": "user-1",
            "name": "Alice",
            "email": "alice@example.com"
        }),
        &payload,
    )
    .unwrap();

    // 1. Default wait without :include-meta returns raw payload unchanged even when metadata exists.
    let built_default = harness.build(
        r#"(ns demo.default-wait (:require [runtara.core :as wf]))
(def config {:name "default wait"})
(defn run [_data]
  (let [answer ^{:id "approval"} (wf/wait-for-signal
                 {:timeout-ms 86400000
                  :response-schema {:decision {:type :string :required true}}})]
    answer))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let signal = match suspended(harness.launch(&built_default, &host, json!({}))).as_slice() {
        [WorkflowWake::OnSignal(wait)] => wait.checkpoint_id.clone(),
        other => panic!("{other:?}"),
    };
    host.accept_response_with_meta(
        &signal,
        &payload,
        Some(&user_ctx),
        Some("LGTM"),
        Some("user-1".into()),
    );
    assert_eq!(
        completed(harness.launch(&built_default, &host, json!({}))),
        json!({"decision": "approve"})
    );

    // 2. Opt-in :include-meta true (both 1-map and 2-map) returns {value, note, answeredBy, acceptedAt}
    //    and never leaks tenantId or raw acceptance_context.
    for spell in [
        r#"^{:id "approval"} (wf/wait-for-signal {:timeout-ms 86400000 :include-meta true})"#,
        r#"^{:id "approval" :include-meta true} (wf/wait-for-signal {:timeout-ms 86400000})"#,
    ] {
        let built = harness.build(&format!(
            "(ns demo.meta-wait (:require [runtara.core :as wf]))\n\
             (def config {{:name \"meta wait\"}})\n\
             (defn run [_data]\n  {spell})"
        ));
        let host = Arc::new(CheckpointingRuntimeHost::new());
        let signal = match suspended(harness.launch(&built, &host, json!({}))).as_slice() {
            [WorkflowWake::OnSignal(wait)] => wait.checkpoint_id.clone(),
            other => panic!("{other:?}"),
        };
        host.accept_response_with_meta(
            &signal,
            &payload,
            Some(&user_ctx),
            Some("approved with note"),
            None,
        );
        let output = completed(harness.launch(&built, &host, json!({})));
        assert_eq!(output["value"], json!({"decision": "approve"}), "{spell}");
        assert_eq!(output["note"], json!("approved with note"), "{spell}");
        assert_eq!(
            output["answeredBy"],
            json!({
                "id": "user-1",
                "name": "Alice",
                "email": "alice@example.com",
            }),
            "{spell}"
        );
        assert!(
            output["acceptedAt"]
                .as_str()
                .is_some_and(|s| s.contains('T')),
            "expected RFC3339 acceptedAt: {output:?}"
        );
        let serialized = output.to_string();
        assert!(!serialized.contains("secret-tenant"), "{serialized}");
        assert!(!serialized.contains("caller_payload"), "{serialized}");
    }

    // 3. inputs::close race path: answer arrives right before close after deadline.
    let built_race = harness.build(
        r#"(ns demo.meta-close-race (:require [runtara.core :as wf]))
(def config {:name "meta close race"})
(defn run [_data]
  ^{:id "approval"} (wf/wait-for-signal {:timeout-ms 5000 :include-meta true}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let signal = match suspended(harness.launch(&built_race, &host, json!({}))).as_slice() {
        [WorkflowWake::OnSignal(wait)] => wait.checkpoint_id.clone(),
        other => panic!("{other:?}"),
    };
    *host.accept_on_close.lock().unwrap() = Some(PendingInputMeta {
        signal,
        payload: payload.clone(),
        context: Some(user_ctx.clone()),
        note: Some("just in time".into()),
        answered_by: Some("user-1".into()),
    });
    *host.clock_offset_ms.lock().unwrap() = 10_000;
    let output = completed(harness.launch(&built_race, &host, json!({})));
    assert_eq!(output["value"], json!({"decision": "approve"}));
    assert_eq!(output["note"], json!("just in time"));
    assert_eq!(
        output["answeredBy"],
        json!({
            "id": "user-1",
            "name": "Alice",
            "email": "alice@example.com",
        })
    );
    assert!(output["acceptedAt"].as_str().is_some());

    // 4. Non-user acceptance_context with answered_by exposes only id (name/email null).
    let non_user_ctx = InputAcceptanceContext::new(
        "control",
        "svc-1",
        &json!({
            "tenantId": "secret-tenant",
            "name": "Should Not Leak",
            "email": "no@example.com"
        }),
        &payload,
    )
    .unwrap();
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let built_non_user = harness.build(
        r#"(ns demo.meta-non-user (:require [runtara.core :as wf]))
(def config {:name "meta non-user"})
(defn run [_data]
  ^{:id "approval"} (wf/wait-for-signal {:timeout-ms 86400000 :include-meta true}))"#,
    );
    let signal = match suspended(harness.launch(&built_non_user, &host, json!({}))).as_slice() {
        [WorkflowWake::OnSignal(wait)] => wait.checkpoint_id.clone(),
        other => panic!("{other:?}"),
    };
    host.accept_response_with_meta(
        &signal,
        &payload,
        Some(&non_user_ctx),
        None,
        Some("svc-1".into()),
    );
    let output = completed(harness.launch(&built_non_user, &host, json!({})));
    assert_eq!(output["value"], json!({"decision": "approve"}));
    assert_eq!(output["note"], Value::Null);
    assert_eq!(
        output["answeredBy"],
        json!({"id": "svc-1", "name": null, "email": null})
    );
    assert!(output["acceptedAt"].as_str().is_some());
}

#[test]
fn a_wait_tells_someone_it_is_waiting_and_gives_its_timeout_s_value() {
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.handlers (:require [runtara.core :as wf] [http :as http]))
(def config {:name "handlers"})
(defn run [data]
  (let [decision ^{:id "approval"
                    :on-wait (fn [request]
                               ^{:id "tell"} (http/http-request {:url "https://service.test/tell" :method "POST"
                                                   :body {:signal (:signalId request)
                                                          :decision (:decisionId request)
                                                          :instance (:instanceId request)}}))
                    :on-timeout (fn [] {:decision "nobody"})} (wf/wait-for-signal
                   {:timeout-ms 60000 :action {:key "review"}})]
    {:decision (:decision decision)}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let signal = match suspended(harness.launch(&built, &host, json!({}))).as_slice() {
        [WorkflowWake::OnSignal(wait)] => wait.checkpoint_id.clone(),
        other => panic!("{other:?}"),
    };
    // Someone was told, once, before the run suspended, and told how the
    // wait is answered.
    let told = std::mem::take(&mut *harness.service.requests.lock().unwrap());
    assert_eq!(told.len(), 1);
    let body: Value = serde_json::from_slice(told[0].body.as_deref().unwrap()).unwrap();
    assert_eq!(body["signal"], json!(signal));
    let instance_id = body["instance"].as_str().expect("instanceId in :on-wait");
    let decision_id = body["decision"].as_str().expect("decisionId in :on-wait");
    assert_eq!(decision_id.len(), 64);
    assert!(
        decision_id
            .chars()
            .all(|c| matches!(c, '0'..='9' | 'a'..='f')),
        "decisionId must be lowercase hex: {decision_id}"
    );
    assert_eq!(
        decision_id,
        runtara_core::persistence::inputs::request_id(instance_id, &signal)
    );

    // Nobody answers before the wait ends: the timeout's value is the wait's.
    *host.clock_offset_ms.lock().unwrap() = 60_001;
    assert_eq!(
        completed(harness.launch(&built, &host, json!({}))),
        json!({"decision": "nobody"})
    );
    assert_eq!(harness.service.sent(), 0);
}

#[test]
fn a_wait_s_timeout_value_may_be_written_as_the_way_in_use_reads_it() {
    // As a value, and as a key of the wait's map: both spellings the way in
    // use takes beside `(fn [] ..)` as an option.
    let executor = executor();
    for wait in [
        r#"(wf/wait-for-signal {:timeout-ms 1 :on-timeout {:decision "auto" :order (:order data)}})"#,
        r#"^{:on-timeout {:decision "auto" :order (:order data)}} (wf/wait-for-signal {:timeout-ms 1})"#,
        r#"^{:on-timeout (fn [] {:decision "auto" :order (:order data)})} (wf/wait-for-signal {:timeout-ms 1})"#,
    ] {
        let built = build(&format!(
            "(ns demo.on-timeout (:require [runtara.core :as wf]))\n\
             (def config {{:name \"On timeout\"}})\n\
             (defn run [data] (let [answer {wait}] {{:answer answer}}))"
        ));
        // Where the wait's millisecond has not passed when it is asked, the
        // run suspends on it, and is launched again once it has.
        let host = Arc::new(CheckpointingRuntimeHost::new());
        let input = json!({"order": "SO-1"});
        let exit = match launch(&executor, &built, host.clone(), input.clone()) {
            InvokeExit::Suspended(_) => {
                *host.clock_offset_ms.lock().unwrap() = 1_000;
                launch(&executor, &built, host, input)
            }
            ended => ended,
        };
        assert_eq!(
            completed(exit),
            json!({"answer": {"decision": "auto", "order": "SO-1"}}),
            "{wait}"
        );
    }
}

#[test]
fn a_wait_for_other_runs_suspends_until_they_have_ended() {
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.fanin (:require [runtara.core :as wf] [http :as http]))
(def config {:name "fan in"})
(defn run [data]
  (let [before (http/http-request {:url "https://service.test/before"})
        ended ^{:id "others"} (wf/wait-for-instances (:runs data))]
    {:resolution (:resolution ended)
     :finished (count (:finished ended))}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let runs = json!({"runs": ["run-a", "run-b"]});
    // A wait for runs is reported apart from the run's other wakes: it is
    // what wakes the run when one of them ends.
    let first = run(&harness.executor, &built, host.clone(), runs.clone());
    assert!(
        matches!(&first.exit, InvokeExit::Suspended(wakes) if wakes.is_empty()),
        "{:?}",
        first.exit
    );
    assert_eq!(first.instance_waits.len(), 1, "{:?}", first.instance_waits);
    // One of the two has ended: the wait is for both.
    harness.other_runs.end("run-a", json!({"ok": true}));
    suspended(harness.launch(&built, &host, runs.clone()));
    harness.other_runs.end("run-b", json!({"ok": true}));
    assert_eq!(
        completed(harness.launch(&built, &host, runs.clone())),
        json!({"resolution": "satisfied", "finished": 2})
    );
    // What the wait gave is kept: a relaunch does not ask again, and the
    // call before it is not made again.
    assert_eq!(
        completed(harness.launch(&built, &host, runs)),
        json!({"resolution": "satisfied", "finished": 2})
    );
    assert_eq!(harness.service.sent(), 1);
    // The settled wait was released, once: the host keeps nothing of it,
    // and the relaunch, which replayed its result, asked for it no more.
    assert_eq!(*host.released.lock().unwrap(), first.instance_waits);
}

/// A wait the host refuses fails its step with the host's reason in the
/// code, `INSTANCE_WAIT_<REASON>`, and the reason itself among the error's
/// attributes. Only `unavailable` may be tried again, and says when.
#[test]
fn a_wait_the_host_refuses_fails_with_the_host_s_reason() {
    use runtara_component_host::instance_wait_host::{
        InstanceWaitError, InstanceWaitErrorCode as C,
    };
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.refused (:require [runtara.core :as wf]))
(def config {:name "refused"})
(defn run [data]
  (try (fn [] ^{:id "others"} (wf/wait-for-instances (:runs data)))
       (fn [err] {:code (:code err) :category (:category err) :retryable (:retryable err)
                  :reason (get-in err [:attributes :wait_error]) :message (:message err)
                  :after (:retryAfterMs err)})))"#,
    );
    for (reason, code) in [
        (C::Invalid, "INSTANCE_WAIT_INVALID"),
        (C::Denied, "INSTANCE_WAIT_DENIED"),
        (C::NotChild, "INSTANCE_WAIT_NOT_CHILD"),
        (C::NotFound, "INSTANCE_WAIT_NOT_FOUND"),
        (C::TooLarge, "INSTANCE_WAIT_TOO_LARGE"),
        (C::ReplayConflict, "INSTANCE_WAIT_REPLAY_CONFLICT"),
        (C::Closed, "INSTANCE_WAIT_CLOSED"),
        (C::Unavailable, "INSTANCE_WAIT_UNAVAILABLE"),
    ] {
        let target = format!("run-{}", reason.as_str());
        let refusal = if reason == C::Unavailable {
            InstanceWaitError::unavailable("not now")
        } else {
            InstanceWaitError::new(reason, format!("{target} is refused"))
        };
        harness.other_runs.refuse(&target, refusal);
        let host = Arc::new(CheckpointingRuntimeHost::new());
        let caught = completed(harness.launch(&built, &host, json!({"runs": [target]})));
        let transient = reason == C::Unavailable;
        assert_eq!(caught["code"], code, "{caught}");
        assert_eq!(
            caught["category"],
            if transient { "transient" } else { "permanent" },
            "{caught}"
        );
        assert_eq!(caught["retryable"], transient, "{caught}");
        assert_eq!(caught["reason"], reason.as_str(), "{caught}");
        let message = caught["message"].as_str().unwrap_or_default();
        assert!(
            message.starts_with("WaitForInstances step 'others': "),
            "{caught}"
        );
        if transient {
            assert_eq!(caught["after"], 1_000, "{caught}");
            assert!(message.contains("not now"), "{caught}");
        } else {
            assert!(caught["after"].is_null(), "{caught}");
            assert!(message.contains(&target), "{caught}");
        }
    }
}

/// A wait the host has no record of is registered again when the run comes
/// back to it: registering is idempotent at the host, and the module keeps
/// no record that a registration succeeded. A poll of a wait never
/// registered would fail the run with `INSTANCE_WAIT_NOT_FOUND`.
#[test]
fn a_wait_the_host_has_no_record_of_is_registered_again_on_a_relaunch() {
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.again (:require [runtara.core :as wf]))
(def config {:name "again"})
(defn run [data]
  (let [ended ^{:id "others"} (wf/wait-for-instances (:runs data))]
    {:resolution (:resolution ended) :finished (count (:finished ended))}))"#,
    );

    // The registration's outcome is lost: the module fixed the wait's
    // deadline, but the host kept nothing of the wait.
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let runs = json!({"runs": ["run-lost"]});
    suspended(harness.launch(&built, &host, runs.clone()));
    harness.other_runs.forget_waits();
    suspended(harness.launch(&built, &host, runs.clone()));
    harness.other_runs.end("run-lost", json!({"ok": true}));
    assert_eq!(
        completed(harness.launch(&built, &host, runs)),
        json!({"resolution": "satisfied", "finished": 1})
    );
}

/// A wait the host refused as `unavailable`, where the launch ended before
/// the refusal was recorded, is registered when the run is launched again:
/// the refused launch fixed the wait's deadline, and the relaunch must not
/// take that for a registration.
#[test]
fn a_wait_refused_once_is_registered_when_the_run_is_launched_again() {
    use runtara_component_host::instance_wait_host::InstanceWaitError;
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.refused-once (:require [runtara.core :as wf]))
(def config {:name "refused once"})
(defn run [data]
  (let [ended ^{:id "others"} (wf/wait-for-instances (:runs data))]
    {:resolution (:resolution ended) :finished (count (:finished ended))}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let runs = json!({"runs": ["run-busy"]});
    harness
        .other_runs
        .refuse("run-busy", InstanceWaitError::unavailable("not now"));
    let (error, _) = failed(harness.launch(&built, &host, runs.clone()));
    assert_eq!(error.code, "INSTANCE_WAIT_UNAVAILABLE");
    // The launch ended before it recorded the refusal: what is left of it
    // is the wait's deadline, which the module keeps under its own key.
    host.checkpoints
        .lock()
        .unwrap()
        .retain(|key, _| key.ends_with("_w"));
    harness.other_runs.admit("run-busy");
    suspended(harness.launch(&built, &host, runs.clone()));
    harness.other_runs.end("run-busy", json!({"ok": true}));
    assert_eq!(
        completed(harness.launch(&built, &host, runs)),
        json!({"resolution": "satisfied", "finished": 1})
    );
}

#[test]
fn a_pause_seen_at_a_checkpoint_suspends_the_run_until_it_is_resumed() {
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.pause (:require [http :as http]))
(def config {:name "pause"})
(defn run [_]
  (let [a (http/http-request {:url "https://service.test/a"})
        b (http/http-request {:url "https://service.test/b"})]
    [(:asked (:body a)) (:asked (:body b))]))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    // The pause is waiting when the first call's outcome is recorded.
    *host.pause_on_write.lock().unwrap() = Some("_e".into());
    assert_eq!(
        suspended(harness.launch(&built, &host, json!({}))),
        [WorkflowWake::OnResume]
    );
    assert_eq!(harness.service.sent(), 1);
    assert_eq!(
        completed(harness.launch(&built, &host, json!({}))),
        json!(["https://service.test/a", "https://service.test/b"])
    );
    assert_eq!(harness.service.sent(), 1);
}

// ---------------------------------------------------------------------------
// Forms over calls
// ---------------------------------------------------------------------------

#[test]
fn a_child_workflow_runs_in_place_with_calls_of_its_own() {
    let harness = Harness::new();
    let parent = r#"(ns demo.parent (:require [workflow.pricing :as pricing]))
(def config {:name "parent" :variables {:rate {:type :integer :value 2}}})
(defn run [data]
  (let [first (pricing/run {:n (:n data)})
        second (pricing/run {:n 10})]
    [(:doubled first) (:doubled second) (:asked first)]))"#;
    let child = r#"(ns workflow.pricing (:require [http :as http]))
(def config {:name "pricing"})
(defn run [data]
  (let [page (http/http-request {:url (str "https://service.test/price/" (:n data))})]
    {:doubled (* 2 (:n data)) :asked (:asked (:body page))}))"#;
    let children: HashMap<String, String> = [("pricing".to_string(), child.to_string())].into();
    let built = harness.build_with(parent, &children);
    assert_eq!(built.compiled.default_variables, json!({"rate": 2}));
    // The child is compiled into the module: nothing depends on it after.
    assert!(built.compiled.child_dependencies.is_empty());

    let host = Arc::new(CheckpointingRuntimeHost::new());
    assert_eq!(
        completed(harness.launch(&built, &host, json!({"n": 4}))),
        json!([8, 20, "https://service.test/price/4"])
    );
    // Each copy of the child made its own call, and none on a relaunch.
    assert_eq!(harness.service.sent(), 2);
    assert_eq!(
        completed(harness.launch(&built, &host, json!({"n": 4}))),
        json!([8, 20, "https://service.test/price/4"])
    );
    assert_eq!(harness.service.sent(), 0);
}

// ---------------------------------------------------------------------------
// Steps, as a server's views of a run name them
// ---------------------------------------------------------------------------

use runtara_component_host::lisp_module::{ModuleDescription, ModuleStep};

/// The description the artifact carries: read out of the artifact itself, as
/// the engine reads it when it registers the image, and the same as the
/// description the compile wrote beside it.
fn description_of(built: &Built) -> ModuleDescription {
    let artifact = fs::read(&built.compiled.binary_path).expect("the artifact is readable");
    let description = runtara_component_host::workflow_manifest::lisp_description(&artifact)
        .expect("the artifact carries the compiler's description");
    let beside: Value = serde_json::from_slice(
        &fs::read(built.compiled.build_dir.join("description.json")).expect("description.json"),
    )
    .expect("the description is JSON");
    assert_eq!(description, beside);
    ModuleDescription::keyed(&description).expect("the description reads")
}

/// The steps the artifact says it has.
fn steps_of(built: &Built) -> Vec<ModuleStep> {
    description_of(built).steps
}

/// The step each node of the canvas says a run compiled to a module reports
/// for it.
fn canvas_steps(source: &str) -> std::collections::BTreeSet<String> {
    use runtara_dsl::lisp_steps::flow_projection::{
        FlowProjectionOptions, project_flow_graph_with_options,
    };
    let workflow = runtara_dsl::lisp_steps::parse_workflow(source).expect("parses");
    let options = FlowProjectionOptions::default();
    project_flow_graph_with_options(&workflow, Some(source), None, &options)
        .nodes
        .into_iter()
        .filter_map(|node| node.runtime_step_id)
        .collect()
}

/// One step event of a run: what it was, the step, and the pass it was in.
type Reported = (&'static str, String, Option<String>);

/// Every step event the run made, in order, each checked against the steps
/// the artifact names:
///
/// - the step is one of them, with that step's kind;
/// - the pass is the frame path the step's place and the event's indices
///   give, and the pass around it is that with its innermost pass gone;
/// - the pass is matched to the step's loops by the rule the server matches
///   a scope to a step by.
fn reported(host: &CheckpointingRuntimeHost, description: &ModuleDescription) -> Vec<Reported> {
    let steps = &description.steps;
    let events: Vec<(String, Vec<u8>)> = host.custom_events.lock().unwrap().clone();
    let mut reported = Vec::new();
    for (kind, payload) in events {
        let what = match kind.as_str() {
            "step_debug_start" => "start",
            "step_debug_end" => "end",
            "workflow_log" => "log",
            _ => continue,
        };
        let event: Value = serde_json::from_slice(&payload).expect("an event is JSON");
        let step_id = event["step_id"].as_str().expect("an event names its step");
        let group = steps
            .iter()
            .position(|step| step.step_id == step_id)
            .unwrap_or_else(|| {
                panic!("the run reports `{step_id}`, which is no step of {steps:?}")
            });
        let step = &steps[group];
        if what != "log" {
            assert_eq!(event["step_type"], step.kind.as_str(), "{event}");
        }
        let indices: Vec<u32> = event["loop_indices"]
            .as_array()
            .expect("an event has its path")
            .iter()
            .map(|index| index.as_u64().expect("an index") as u32)
            .collect();
        let (scope, parent) = description.scopes(group as u32, &indices);
        assert_eq!(event["scope_id"], json!(scope), "{event}");
        assert_eq!(event["parent_scope_id"], json!(parent), "{event}");
        if what != "log" {
            assert_eq!(indices.len(), step.path.len(), "{event}");
        }
        if let Some(scope) = &scope {
            // An entry no step counts is in no scope.
            let loops: Vec<(String, String)> = step
                .path
                .iter()
                .flatten()
                .map(|counted_in| ("While".to_string(), counted_in.clone()))
                .collect();
            assert!(
                runtara_core::persistence::checkpoint_scope::scope_id_matches_loop_path(
                    scope, &loops, None, None
                ),
                "{scope} against {loops:?}"
            );
            assert!(runtara_durable_keys::parse(scope).is_ok(), "{scope}");
        }
        reported.push((what, step_id.to_string(), scope));
    }
    reported
}

/// Each step that started in a pass ended in it, once: a start and an end
/// are paired by the step and the pass, as the store pairs them.
fn assert_paired(reported: &[Reported]) {
    let of = |what: &str| -> Vec<(String, Option<String>)> {
        reported
            .iter()
            .filter(|(kind, ..)| *kind == what)
            .map(|(_, step, scope)| (step.clone(), scope.clone()))
            .collect()
    };
    let (mut started, mut ended) = (of("start"), of("end"));
    started.sort();
    ended.sort();
    assert_eq!(started, ended);
    let unique: std::collections::BTreeSet<_> = started.iter().cloned().collect();
    assert_eq!(unique.len(), started.len(), "{started:?}");
}

const VIEWED: &str = r#"(ns demo.views (:require [runtara.core :as wf]))
(def config {:name "views" :state {:k {:type :integer}}})
(defn run [data]
  (do
    (if (:flag data)
      (wf/log :info "a")
      ^{:id "b"} (wf/log :info "b"))
    (let [rows ^{:name "Every row"} (mapv (fn [n]
                       (loop [k 0]
                         (if (< k n)
                           (do ^{:id "note"} (wf/set-state {:k k}) (recur (inc k)))
                           k)))
                     (:items data))
          caught (try
                   (fn [] (fail {:code "BOOM" :message "boom" :category :permanent}))
                   (fn [err] ^{:id "caught"} (wf/log :error "caught")))
          last ^{:id "last"} (wf/rand-int (:bound data))]
      {:rows rows})))"#;

#[test]
fn a_run_reports_its_steps_as_its_artifact_and_the_canvas_name_them() {
    let executor = executor();
    let built = build(VIEWED);
    let description = description_of(&built);
    let steps = &description.steps;
    let named: Vec<(&str, &str, Option<&str>)> = steps
        .iter()
        .map(|step| {
            (
                step.step_id.as_str(),
                step.kind.as_str(),
                step.name.as_deref(),
            )
        })
        .collect();
    // A conditional, a `try` and a `fail` are no steps; a loop and a mapping
    // form are, and each step knows the steps whose passes it is inside.
    assert_eq!(
        named,
        [
            ("log", "Log", None),
            ("b", "Log", None),
            ("rows", "Each", Some("Every row")),
            ("while", "Loop", None),
            ("note", "SetState", None),
            ("caught", "Log", None),
            ("last", "Journal", None),
        ]
    );
    let path = |id: &str| {
        steps
            .iter()
            .find(|step| step.step_id == id)
            .map(|step| step.path.clone())
            .unwrap()
    };
    assert_eq!(path("rows"), []);
    assert_eq!(path("while"), [Some("rows".to_string())]);
    assert_eq!(
        path("note"),
        [Some("rows".to_string()), Some("while".to_string())]
    );
    // Whether an ID was made from a name, or from what the step does.
    let named_ids: Vec<&str> = steps
        .iter()
        .filter(|step| step.id_from_name)
        .map(|step| step.step_id.as_str())
        .collect();
    assert_eq!(named_ids, ["b", "rows", "note", "caught", "last"]);
    // The canvas names the same steps and `fail` sites as the artifact, and no other.
    let ids: std::collections::BTreeSet<String> = steps
        .iter()
        .map(|step| step.step_id.clone())
        .chain(description.fails.iter().map(|fail| fail.id.clone()))
        .collect();
    assert_eq!(canvas_steps(VIEWED), ids);

    let host = Arc::new(CheckpointingRuntimeHost::new());
    let input = json!({"flag": true, "items": [2, 1], "bound": 10});
    assert_eq!(
        completed(launch(&executor, &built, host.clone(), input)),
        json!({"rows": [2, 1]})
    );
    let reported = reported(&host, &description);
    assert_paired(&reported);
    let started: Vec<(&str, Option<&str>)> = reported
        .iter()
        .filter(|(what, ..)| *what == "start")
        .map(|(_, step, scope)| (step.as_str(), scope.as_deref()))
        .collect();
    assert_eq!(
        started,
        [
            ("log", None),
            ("rows", None),
            ("while", Some("rows~0")),
            ("note", Some("rows~0.while~0")),
            ("note", Some("rows~0.while~1")),
            ("while", Some("rows~1")),
            ("note", Some("rows~1.while~0")),
            ("caught", None),
            ("last", None),
        ]
    );
    // A log line is in the pass its step is in.
    let logged: Vec<&str> = reported
        .iter()
        .filter(|(what, ..)| *what == "log")
        .map(|(_, step, _)| step.as_str())
        .collect();
    assert_eq!(logged, ["log", "caught"]);
}

/// The step a run failed at ends with its error, under the id the artifact
/// names it by: what a server reads the failed step from.
#[test]
fn the_step_a_run_fails_at_is_reported_failed_under_its_own_id() {
    let executor = executor();
    let built = build(VIEWED);
    let description = description_of(&built);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    // The last step is given no bound to draw under: it fails, and the run
    // with it.
    let input = json!({"flag": false, "items": [], "bound": 0});
    let (error, _) = failed(launch(&executor, &built, host.clone(), input));
    assert_eq!(error.code, "RAND_INT_INVALID_BOUND");
    let reported = reported(&host, &description);
    assert_paired(&reported);
    let ended = events_of(&host, "step_debug_end");
    let failed_steps: Vec<&str> = ended
        .iter()
        .filter(|event| event["outputs"]["_error"] == true)
        .map(|event| event["step_id"].as_str().unwrap())
        .collect();
    assert_eq!(failed_steps, ["last"]);
    assert_eq!(
        ended.last().unwrap()["outputs"]["error"]["code"],
        "RAND_INT_INVALID_BOUND"
    );
    // The branch not taken and the loop's body were not run, and say nothing.
    let ran: std::collections::BTreeSet<&str> =
        reported.iter().map(|(_, step, _)| step.as_str()).collect();
    assert_eq!(ran, ["b", "caught", "last", "rows"].into());
}

#[test]
fn a_child_s_steps_and_a_retried_call_are_reported_under_the_ids_the_artifact_names() {
    let harness = Harness::new();
    let parent = r#"(ns demo.parent (:require [runtara.core :as wf] [workflow.pricing :as pricing]))
(def config {:name "parent"})
(defn run [data]
  (let [first (pricing/run {:n 1})
        rest (mapv (fn [n] ^{:id "each-price"} (pricing/run {:n n})) (:ns data))]
    {:first (:doubled first) :rest (count rest)}))"#;
    let child = r#"(ns workflow.pricing (:require [runtara.core :as wf] [http :as http]))
(def config {:name "pricing"})
(defn run [data]
  (let [page (http/http-request {:url (str "https://service.test/price/" (:n data))})]
    (do (wf/log :info "priced") {:doubled (* 2 (:n data))})))"#;
    let children: HashMap<String, String> = [("pricing".to_string(), child.to_string())].into();
    let built = harness.build_with(parent, &children);
    let description = description_of(&built);
    let steps = &description.steps;
    let named: Vec<(&str, &str)> = steps
        .iter()
        .map(|step| (step.step_id.as_str(), step.kind.as_str()))
        .collect();
    assert_eq!(
        named,
        [
            ("first", "workflow.pricing/run"),
            ("first-page", "Agent"),
            ("first-log", "Log"),
            ("rest", "Each"),
            ("each-price", "workflow.pricing/run"),
            ("each-price-page", "Agent"),
            ("each-price-log", "Log"),
        ]
    );
    // The canvas draws the calls of the child and the mapping form; a
    // child's own steps are under its call.
    assert_eq!(
        canvas_steps(parent),
        ["each-price", "first", "rest"].map(str::to_string).into()
    );

    let host = Arc::new(CheckpointingRuntimeHost::new());
    assert_eq!(
        completed(harness.launch(&built, &host, json!({"ns": [5, 6]}))),
        json!({"first": 2, "rest": 2})
    );
    let reported = reported(&host, &description);
    assert_paired(&reported);
    let started: Vec<(&str, Option<&str>)> = reported
        .iter()
        .filter(|(what, ..)| *what == "start")
        .map(|(_, step, scope)| (step.as_str(), scope.as_deref()))
        .collect();
    assert_eq!(
        started,
        [
            ("first", None),
            ("first-page", None),
            ("first-log", None),
            ("rest", None),
            ("each-price", Some("rest~0")),
            ("each-price-page", Some("rest~0")),
            ("each-price-log", Some("rest~0")),
            ("each-price", Some("rest~1")),
            ("each-price-page", Some("rest~1")),
            ("each-price-log", Some("rest~1")),
        ]
    );
}

#[test]
fn parallel_bodies_and_pmap_replay_their_results() {
    let source = r#"(ns demo.fanout (:require [testkit :as tk]))
(def config {:name "fan out"})
(defn run [data]
  (let [a (future (tk/return-input {:value (:x data)}))
        b (future (tk/calculate {:expression "x * 2" :variables {:x (:n data)}}))
        c (future (try
                    (fn [] (tk/calculate {:expression "1 +" :variables {}}))
                    (fn [err] {:agent (:agentId err) :capability (:capabilityId err)})))]
    {:futures [@a @b @c]
     :each ^{:parallelism 2 :id "each"} (pmap (fn [x] ^{:id "square"} (tk/return-input {:value (* x x)})) (:items data))
     :none ^{:parallelism 4 :id "none"} (pmap (fn [x] ^{:id "same"} (tk/return-input {:value x})) [])}))"#;
    let data = json!({"x": "hello", "n": 21, "items": [1, 2, 3, 4, 5]});

    let harness = Harness::new();
    let built = harness.build(source);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let output = completed(harness.launch(&built, &host, wrapped_input(data.clone())));
    assert_eq!(output["futures"][0], "hello");
    assert_eq!(output["futures"][1], json!(42.0));
    assert_eq!(
        output["futures"][2],
        json!({"agent": "testkit", "capability": "calculate"})
    );
    assert_eq!(output["each"], json!([1, 4, 9, 16, 25]));
    assert_eq!(output["none"], json!([]));

    // Launched again over the same checkpoints, it gives the same.
    assert_eq!(
        completed(harness.launch(&built, &host, wrapped_input(data))),
        output
    );
}

/// The calls of parallel bodies overlap: two of one agent are in flight at
/// once, in the one copy of the agent the artifact has. The service holds
/// each request until two are in flight, so calls made one after another
/// would be held and counted as one at a time.
#[test]
fn the_calls_of_parallel_bodies_overlap_and_a_relaunch_makes_none() {
    use std::sync::atomic::Ordering::SeqCst;
    let harness = Harness::new();
    harness.service.together.store(2, SeqCst);
    let built = harness.build(
        r#"(ns demo.overlap (:require [http :as http]))
(def config {:name "overlap"})
(defn run [data]
  (let [a (future (http/http-request {:url "https://service.test/a"}))
        b (future (http/http-request {:url "https://service.test/b"}))
        ;; Both futures answered before the mapping form starts: what is in
        ;; flight together is then the futures' two, and the form's two.
        futures [(:asked (:body @a)) (:asked (:body @b))]
        each ^{:parallelism 2} (pmap (fn [x] (http/http-request {:url (str "https://service.test/item/" x)}))
                                     (:items data))]
    {:futures futures
     :each (mapv (fn [page] (:asked (:body page))) each)}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let input = json!({"data": {"items": [1, 2, 3]}, "variables": {}});
    let output = completed(harness.launch(&built, &host, input.clone()));
    assert_eq!(
        output,
        json!({
            "futures": ["https://service.test/a", "https://service.test/b"],
            "each": ["https://service.test/item/1", "https://service.test/item/2",
                     "https://service.test/item/3"],
        })
    );
    // The futures' calls were in flight together, and so were the items' of
    // the mapping form, two at a time: never more than its `:parallelism`.
    let most = harness.service.most_in_flight.load(SeqCst);
    assert_eq!(most, 2, "the most requests in flight at once");
    // Each call was made once. Those that overlap are answered in no order.
    let mut asked: Vec<String> = std::mem::take(&mut *harness.service.requests.lock().unwrap())
        .into_iter()
        .map(|request| match request.destination {
            Destination::Public(url) => url,
            Destination::Connection(connection) => connection.url,
        })
        .collect();
    asked.sort();
    assert_eq!(
        asked,
        [
            "https://service.test/a",
            "https://service.test/b",
            "https://service.test/item/1",
            "https://service.test/item/2",
            "https://service.test/item/3",
        ]
    );

    // Launched again over the same checkpoints, every call is answered by
    // what was recorded.
    assert_eq!(completed(harness.launch(&built, &host, input)), output);
    assert_eq!(harness.service.sent(), 0);
}

#[test]
fn a_parallel_body_that_suspends_does_not_stop_the_others() {
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.held (:require [runtara.core :as wf] [http :as http]))
(def config {:name "held"})
(defn run [data]
  (let [a (future (let [_ ^{:id "pause"} (wf/delay 3600000)
                        late (http/http-request {:url "https://service.test/late"})]
                    (:asked (:body late))))
        b (future (http/http-request {:url "https://service.test/early"}))]
    {:a @a :b (:asked (:body @b))}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());

    // The first body suspends on its delay; the second still makes its call.
    let wakes = suspended(harness.launch(&built, &host, json!({})));
    assert!(
        matches!(wakes.as_slice(), [WorkflowWake::At(_)]),
        "{wakes:?}"
    );
    assert_eq!(harness.service.sent(), 1);

    // Launched when the delay is due, the first body goes on, and the second
    // body's call is not made again.
    *host.clock_offset_ms.lock().unwrap() = 3_600_001;
    assert_eq!(
        completed(harness.launch(&built, &host, json!({}))),
        json!({"a": "https://service.test/late", "b": "https://service.test/early"})
    );
    assert_eq!(harness.service.sent(), 1);
}

#[test]
fn a_workflow_that_calls_an_agent_that_suspends_says_where_its_run_may_suspend() {
    let agents = tempfile::tempdir().unwrap();
    fs::copy(
        shared_components_dir().join("runtara_agent_testkit.wasm"),
        agents.path().join("runtara_agent_testkit.wasm"),
    )
    .unwrap();
    let mut meta: Value = serde_json::from_slice(
        &fs::read(shared_components_dir().join("runtara_agent_testkit.meta.json")).unwrap(),
    )
    .unwrap();
    for capability in meta["capabilities"].as_array_mut().unwrap() {
        if capability["id"] == "return-input" {
            capability["suspends"] = json!(true);
        }
    }
    fs::write(
        agents.path().join("runtara_agent_testkit.meta.json"),
        meta.to_string(),
    )
    .unwrap();
    // An agent that suspends was refused, and is not any more: given the
    // timeout a step that suspends must have (E029), it compiles, and the
    // artifact says its run may suspend at the call
    // (`an_agent_that_suspends_is_given_back_what_it_kept_when_the_run_is_launched_again`
    // runs one).
    let temp = tempfile::tempdir().expect("tempdir");
    let compiled = compile_in(
        r#"(ns demo.parks (:require [testkit :as tk]))
(def config {:name "parks"})
(defn run [data]
  {:echo ^{:id "echo" :timeout-ms 60000} (tk/return-input {:value (:x data)})})"#,
        &temp.path().join("build"),
        vec![agents.path().to_path_buf()],
    )
    .expect("a workflow that calls an agent that suspends compiles");
    let metadata: Value = serde_json::from_slice(
        &fs::read(compiled.build_dir.join("artifact-metadata.json")).expect("metadata"),
    )
    .expect("metadata is JSON");
    assert_eq!(metadata["workflowAgentSafety"]["maySuspendOrSleep"], true);
    assert_eq!(
        metadata["workflowAgentSafety"]["parkingSites"][0]["stepId"], "echo",
        "{metadata}"
    );
}

// ---------------------------------------------------------------------------
// An agent that suspends
// ---------------------------------------------------------------------------

/// An agent that suspends is called inside an operation of the run's, which
/// keeps the state the agent asks to be given back: the run suspends until
/// the time the agent named, and launched again it gives the agent that
/// state, where the agent completes.
#[test]
fn an_agent_that_suspends_is_given_back_what_it_kept_when_the_run_is_launched_again() {
    const SOURCE: &str = r#"(ns demo.parked (:require [testkit :as tk] [http :as http]))
(def config {:name "parked"})
(defn run [data]
  (let [before ^{:id "before"} (http/http-request {:url "https://service.test/before"})
        parked ^{:id "parked" :timeout-ms (:limit data)} (tk/park {:value {:n (:n data)} :wake_at (:at data)})
        after ^{:id "after"} (http/http-request {:url "https://service.test/after"})]
    {:parked parked :after (:status_code after)}))"#;
    let harness = Harness::new();
    let built = harness.build(SOURCE);
    // The artifact says where its run may suspend.
    let metadata: Value = serde_json::from_slice(
        &fs::read(built.compiled.build_dir.join("artifact-metadata.json")).expect("metadata"),
    )
    .expect("metadata is JSON");
    let parks: Vec<&str> = metadata["workflowAgentSafety"]["parkingSites"]
        .as_array()
        .expect("parking sites")
        .iter()
        .filter_map(|site| site["stepId"].as_str())
        .collect();
    assert!(parks.contains(&"parked"), "{parks:?}");

    let host = Arc::new(CheckpointingRuntimeHost::new());
    let at = wall_clock_ms() + 600_000;
    let input = json!({"n": 7, "at": at, "limit": 3_600_000});
    // The agent suspends: the run suspends until the time it named, and the
    // run keeps what the agent asked to be given back.
    let wakes = suspended(harness.launch(&built, &host, input.clone()));
    assert!(
        matches!(wakes.as_slice(), [WorkflowWake::At(due)] if *due == at),
        "{wakes:?}"
    );
    assert_eq!(harness.service.sent(), 1);
    let kept: Vec<Vec<u8>> = host
        .operation_continuations
        .lock()
        .unwrap()
        .values()
        .cloned()
        .collect();
    assert_eq!(kept, [br#"{"n":7}"#.to_vec()]);

    // Launched again, as when the time has come: the agent is given what it
    // kept and completes, and the call before it is not made again.
    assert_eq!(
        completed(harness.launch(&built, &host, input.clone())),
        json!({"parked": {"value": {"n": 7}, "resumed": true}, "after": 200})
    );
    assert_eq!(harness.service.sent(), 1);
    // Its outcome is recorded, and the operation keeps nothing more.
    assert!(host.operation_continuations.lock().unwrap().is_empty());
    assert_eq!(
        completed(harness.launch(&built, &host, input)),
        json!({"parked": {"value": {"n": 7}, "resumed": true}, "after": 200})
    );
    assert_eq!(harness.service.sent(), 0);

    // A suspension that would only wake to find the call's time up fails
    // the call instead, and keeps nothing.
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let (error, details) =
        failed(harness.launch(&built, &host, json!({"n": 7, "at": at, "limit": 500})));
    assert_eq!(error.code, "AGENT_TIMEOUT");
    assert_eq!(details["stepId"], "parked");
    assert!(host.operation_continuations.lock().unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// A retry from a step
// ---------------------------------------------------------------------------

/// A state service that keeps each write under its operation id, as the
/// store does, so that a retry can clear the writes it names.
#[derive(Default)]
struct StateWrites {
    writes: Mutex<Vec<(String, serde_json::Map<String, Value>)>>,
}

impl StateWrites {
    fn state(&self) -> Value {
        let mut state = serde_json::Map::new();
        for (_, patch) in self.writes.lock().unwrap().iter() {
            for (key, value) in patch {
                if value.is_null() {
                    state.remove(key);
                } else {
                    state.insert(key.clone(), value.clone());
                }
            }
        }
        Value::Object(state)
    }
}

#[async_trait::async_trait]
impl runtara_component_host::RunStateHost for StateWrites {
    async fn set(
        &self,
        _authority: &runtara_component_host::run_state_host::RunStateAuthority,
        operation_id: &str,
        patch: serde_json::Map<String, Value>,
    ) -> Result<(), runtara_component_host::run_state_host::RunStateError> {
        let mut writes = self.writes.lock().unwrap();
        if !writes.iter().any(|(written, _)| written == operation_id) {
            writes.push((operation_id.to_string(), patch));
        }
        Ok(())
    }

    async fn get(
        &self,
        _authority: &runtara_component_host::run_state_host::RunStateAuthority,
    ) -> Result<serde_json::Map<String, Value>, runtara_component_host::run_state_host::RunStateError>
    {
        match self.state() {
            Value::Object(state) => Ok(state),
            _ => unreachable!(),
        }
    }
}

/// What a retry from the step `from` clears of a run of `built`, as a server
/// names it from the image's record of the same description
/// (`runtara-server`'s `lisp_module_steps::ModuleRecord::retry`): the first
/// step run again, and the steps whose records are cleared.
fn retried_from(
    built: &Built,
    from: &str,
) -> (String, Vec<runtara_core::persistence::RetryRecordTarget>) {
    use runtara_component_host::lisp_module::{first_retried_step, retried_records};
    let steps = steps_of(built);
    let parents: Vec<Option<u32>> = steps.iter().map(|step| step.parent).collect();
    let step_ids: Vec<String> = steps.iter().map(|step| step.step_id.clone()).collect();
    let from = step_ids
        .iter()
        .position(|id| id == from)
        .unwrap_or_else(|| panic!("no step `{from}` in {step_ids:?}"));
    let first = first_retried_step(&parents, from);
    let targets = retried_records(&step_ids, &parents, first)
        .into_iter()
        .map(runtara_core::persistence::RetryRecordTarget::new)
        .collect();
    (step_ids[first].clone(), targets)
}

/// A run that failed is retried from a step by clearing what it recorded of
/// the outermost step around that one and of every step after it, as the
/// store does when a server asks (`Persistence::prepare_retry_from_step`
/// with the plan's `record_targets`): launched again, the run replays what
/// is left and runs the rest again.
#[test]
fn a_retry_from_a_step_runs_again_what_was_cleared_and_replays_what_was_not() {
    use runtara_core::persistence::RetryRecordsCleared;
    let service = Arc::new(Service::default());
    let state = Arc::new(StateWrites::default());
    let harness = Harness::with(
        executor_keeping_state_in(state.clone()),
        service.clone(),
        service,
    );
    let built = harness.build(
        r#"(ns demo.retried (:require [runtara.core :as wf] [http :as http]))
(def config {:name "retried" :state {:n {:type :integer} :done {:type :boolean}}})
(defn run [data]
  (let [before ^{:id "before" :max-retries 0} (http/http-request {:url "https://service.test/before"})
        _ ^{:id "began"} (wf/set-state {:done false})
        rows (mapv (fn [n]
                     (let [_ ^{:id "note"} (wf/set-state {:n n})
                           page ^{:id "page" :max-retries 0} (http/http-request {:url (str "https://service.test/row/" n)})]
                       (:status_code page)))
                   (:items data))
        after ^{:id "after" :max-retries 0} (http/http-request {:url "https://service.test/after"})]
    {:rows rows :after (:status_code after)}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let input = json!({"items": [1, 2]});

    // The call of the second row fails, and the run with it.
    harness.service.answer_with(&[200, 200, 500]);
    let (error, details) = failed(harness.launch(&built, &host, input.clone()));
    assert_eq!(error.code, "HTTP_5XX");
    assert_eq!(details["stepId"], "page");
    assert_eq!(harness.service.sent(), 3);
    assert_eq!(state.state(), json!({"done": false, "n": 2}));
    assert_eq!(state.writes.lock().unwrap().len(), 3);
    // Launched again as it is, it replays what it recorded to the same
    // failure, and calls nothing.
    let (error, _) = failed(harness.launch(&built, &host, input.clone()));
    assert_eq!(error.code, "HTTP_5XX");
    assert_eq!(harness.service.sent(), 0);

    // Retried from the call that failed: the mapping form it is in is run
    // again whole, and the step after it. What was recorded before is kept.
    let (first, targets) = retried_from(&built, "page");
    assert_eq!(first, "rows");
    let mut cleared = RetryRecordsCleared::default();
    let mut gone = Vec::new();
    host.checkpoints.lock().unwrap().retain(|id, _| {
        if !RetryRecordsCleared::is_target(&targets, id) {
            return true;
        }
        cleared.note(&targets, id);
        gone.push(id.clone());
        false
    });
    gone.sort();
    let kept: std::collections::BTreeSet<String> =
        host.checkpoints.lock().unwrap().keys().cloned().collect();
    // The steps before: the outcome of the call's step and of the first
    // write's, and the record of that write, which is kept when its step is
    // done. What else was recorded of a step went when the step's outcome
    // was recorded.
    assert_eq!(
        kept,
        ["before", "began", "began_s"].map(str::to_string).into(),
        "cleared {gone:?}"
    );
    // The mapping form's outcome, which is its failure, and the record of
    // each pass's write. What else its passes recorded went when the form's
    // outcome was recorded.
    assert_eq!(gone, ["rows", "rows~0.note_s", "rows~1.note_s"]);
    // The state each pass wrote is named by the pass, under the operation id
    // the state service kept it by.
    assert_eq!(cleared.state_operation_ids.len(), 2);
    {
        let mut writes = state.writes.lock().unwrap();
        writes.retain(|(operation, _)| !cleared.state_operation_ids.contains(operation));
        assert_eq!(writes.len(), 1, "{writes:?}");
    }
    assert_eq!(state.state(), json!({"done": false}));

    harness.service.answer_with(&[200, 200, 200]);
    assert_eq!(
        completed(harness.launch(&built, &host, input.clone())),
        json!({"rows": [200, 200], "after": 200})
    );
    // Both rows and the step after them: the call before them was not made
    // again.
    let asked: Vec<String> = harness
        .service
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| match &request.destination {
            Destination::Public(url) => url.clone(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        asked,
        [
            "https://service.test/row/1",
            "https://service.test/row/2",
            "https://service.test/after"
        ]
    );
    assert_eq!(harness.service.sent(), 3);
    assert_eq!(state.state(), json!({"done": false, "n": 2}));
    assert_eq!(state.writes.lock().unwrap().len(), 3);
}

/// The request a wait for a signal makes, and the wait a wait for other runs
/// makes, are under the ids a retry names them by for the pass they were
/// made on.
#[test]
fn a_retry_names_a_pass_s_waits_by_the_ids_the_run_gave_them() {
    use runtara_core::persistence::RetryRecordsCleared;
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.waits (:require [runtara.core :as wf]))
(def config {:name "waits"})
(defn run [data]
  (mapv (fn [n]
          (let [ended ^{:id "others"} (wf/wait-for-instances (:runs data))
                answer ^{:id "ask"} (wf/wait-for-signal {:timeout-ms 60000 :action {:key "review"}})]
            n))
        (:items data)))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let input = json!({"items": [7, 8], "runs": ["run-a"]});
    let first = run(&harness.executor, &built, host.clone(), input.clone());
    let [wait_id] = first.instance_waits.as_slice() else {
        panic!("{:?}", first.instance_waits);
    };
    harness.other_runs.end("run-a", json!({"ok": true}));
    let signal = match suspended(harness.launch(&built, &host, input)).as_slice() {
        [WorkflowWake::OnSignal(wait)] => wait.checkpoint_id.clone(),
        other => panic!("{other:?}"),
    };
    // A request is the wait's own key: a durability key, which names no run.
    assert!(signal.ends_with(".ask_w"), "{signal}");
    assert!(runtara_durable_keys::parse(&signal).is_ok(), "{signal}");

    let (_, targets) = retried_from(&built, "ask");
    let mut cleared = RetryRecordsCleared::default();
    let recorded: Vec<String> = host.checkpoints.lock().unwrap().keys().cloned().collect();
    for id in &recorded {
        cleared.note(&targets, id);
    }
    // A wait's record names its request and its wait for other runs alike:
    // each step has one, and the other is not there to clear.
    assert!(cleared.signal_ids.contains(&signal), "{recorded:?}");
    assert!(cleared.wait_ids.contains(wait_id), "{recorded:?}");

    // The same holds for a wait at the root, on no pass, and for one two
    // loops deep: whatever the run kept of the wait is one of the records a
    // retry clears.
    for (source, items) in [
        (
            r#"(ns demo.root (:require [runtara.core :as wf]))
(def config {:name "root"})
(defn run [data]
  ^{:id "ask"} (wf/wait-for-signal {:timeout-ms 60000 :action {:key "review"}}))"#,
            json!(null),
        ),
        (
            r#"(ns demo.deep (:require [runtara.core :as wf]))
(def config {:name "deep"})
(defn run [data]
  (mapv (fn [row]
          ^{:id "cells"} (mapv (fn [n] ^{:id "ask"} (wf/wait-for-signal {:timeout-ms 60000 :action {:key "review"}}))
                row))
        (:items data)))"#,
            json!([[1, 2], [3]]),
        ),
    ] {
        let built = harness.build(source);
        let host = Arc::new(CheckpointingRuntimeHost::new());
        let signal =
            match suspended(harness.launch(&built, &host, json!({"items": items}))).as_slice() {
                [WorkflowWake::OnSignal(wait)] => wait.checkpoint_id.clone(),
                other => panic!("{other:?}"),
            };
        let (_, targets) = retried_from(&built, "ask");
        let recorded: Vec<String> = host.checkpoints.lock().unwrap().keys().cloned().collect();
        let mut cleared = RetryRecordsCleared::default();
        for id in &recorded {
            assert!(RetryRecordsCleared::is_target(&targets, id), "{id}");
            cleared.note(&targets, id);
        }
        assert!(recorded.contains(&signal), "{recorded:?}");
        assert_eq!(cleared.signal_ids, [signal].into(), "{recorded:?}");
    }
}

// ---------------------------------------------------------------------------
// Where Runtara compiles: `compile_request`
// ---------------------------------------------------------------------------

/// A parent and the child it runs, as a server hands them to a compile.
fn request_input() -> runtara_workflows::compile_request::LispCompilationInput {
    use runtara_workflows::compile_request::{LispCompilationInput, RequestLispChild};
    let catalog = runtara_dsl::agent_meta::AgentCatalog::from_meta_dir(&shared_components_dir())
        .expect("the staged agents' metadata reads");
    LispCompilationInput {
        tenant_id: "lisp-component".into(),
        workflow_id: "parent".into(),
        version: 3,
        lisp_source: r#"(ns demo.parent (:require [workflow.pricing :as pricing] [testkit :as tk]))
(def config {:name "parent" :variables {:rate {:type :integer :value 2}}})
(defn run [data ctx]
  (let [priced ^{:id "price"} (pricing/run {:n (:n data)})
        echo (tk/return-input {:value (:rate (:variables ctx))})]
    {:doubled (:doubled priced) :asked (:asked priced) :rate echo}))"#
            .into(),
        child_workflows: vec![RequestLispChild {
            step_id: "price".into(),
            workflow_id: "pricing".into(),
            version_requested: "latest".into(),
            version_resolved: 4,
            lisp_source: r#"(ns workflow.pricing (:require [http :as http]))
(def config {:name "pricing"})
(defn run [data]
  (let [page (http/http-request {:url (str "https://service.test/price/" (:n data))})]
    {:doubled (* 2 (:n data)) :asked (:asked (:body page))}))"#
                .into(),
        }],
        agent_catalog: Some(Arc::new(catalog)),
        agent_slug: None,
    }
}

fn request_options(output: &Path) -> runtara_workflows::DirectWorkflowCompileOptions {
    runtara_workflows::DirectWorkflowCompileOptions {
        output_dir: output.to_path_buf(),
        components_dir: shared_components_dir(),
        extra_component_dirs: Vec::new(),
        source_checksum: Some("the-source".into()),
    }
}

fn metadata_of(compiled: &NativeCompilationResult) -> Value {
    serde_json::from_slice(
        &fs::read(
            compiled
                .build_dir
                .join(runtara_workflows::direct_wasm::DIRECT_WORKFLOW_ARTIFACT_METADATA_FILENAME),
        )
        .expect("the build has its metadata"),
    )
    .expect("the metadata is JSON")
}

#[test]
fn the_compile_a_server_makes_goes_the_module_way_under_the_switch() {
    use runtara_workflows::compile_request::compile_lisp_workflow_direct;
    let temp = tempfile::tempdir().expect("tempdir");
    let compiled = compile_lisp_workflow_direct(request_input(), request_options(temp.path()))
        .expect("compiles under the module lowering");

    // The build is where the way in use puts its own, with what the server
    // reads of it.
    assert_eq!(compiled.build_dir, temp.path().join("parent-v3-direct"));
    assert_eq!(
        compiled.binary_path,
        compiled.build_dir.join("workflow.wasm")
    );
    assert_eq!(compiled.default_variables, json!({"rate": 2}));
    let [child] = compiled.child_dependencies.as_slice() else {
        panic!("{:?}", compiled.child_dependencies);
    };
    assert_eq!(child.step_id, "price");
    assert_eq!(child.child_workflow_id, "pricing");
    assert_eq!(child.child_version_requested, "latest");
    assert_eq!(child.child_version_resolved, 4);

    let metadata = metadata_of(&compiled);
    assert_eq!(metadata["workflowId"], "parent");
    assert_eq!(metadata["workflowVersion"], 3);
    assert_eq!(metadata["sourceChecksum"], "the-source");
    assert_eq!(metadata["entryAbi"], "invoke");
    assert_eq!(
        metadata["composedWasm"]["sha256"],
        json!(compiled.binary_checksum)
    );
    assert!(metadata["memoryFloorBytes"].as_u64().unwrap() > 0);
    // The agents of the parent and of the child compiled into it.
    let mut agents: Vec<&str> = metadata["agentComponents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|agent| agent["agentId"].as_str().unwrap())
        .collect();
    agents.sort_unstable();
    assert_eq!(agents, ["http", "testkit"]);
    assert_eq!(metadata["childWorkflows"][0]["workflowId"], "pricing");
    assert_eq!(metadata["childWorkflows"][0]["versionResolved"], 4);
    // No manifest and no support report: the description stands there.
    assert!(compiled.build_dir.join("description.json").exists());
    assert!(!compiled.build_dir.join("manifest.json").exists());

    // The host reads of the artifact what it reads of any: its entry, and
    // that no step shares a child's checkpoints.
    let wasm = fs::read(&compiled.binary_path).unwrap();
    assert!(runtara_component_host::lifecycle::require_workflow_entry(&wasm).is_ok());
    assert_eq!(
        runtara_component_host::workflow_manifest::shared_child_steps(&wasm),
        Some(Default::default())
    );

    // A runner runs it, as it runs any workflow.
    let harness = Harness::new();
    let built = Built {
        _temp: temp,
        compiled,
    };
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let input = json!({"data": {"n": 4}, "variables": {"rate": 7}});
    let output = completed(harness.launch(&built, &host, input.clone()));
    assert_eq!(
        output,
        json!({"doubled": 8, "asked": "https://service.test/price/4", "rate": 7})
    );
    assert_eq!(harness.service.sent(), 1);
    // The run, which is not debugged, reports its steps.
    let reported: Vec<String> = events_of(&host, "step_debug_start")
        .iter()
        .map(|event| event["step_id"].as_str().unwrap_or_default().to_string())
        .collect();
    assert!(reported.contains(&"price".to_string()), "{reported:?}");
    assert_eq!(completed(harness.launch(&built, &host, input)), output);
    assert_eq!(harness.service.sent(), 0);
}

#[test]
fn a_compile_request_is_compiled_by_a_compiler_elsewhere() {
    use runtara_workflows::compile_request::{
        CompileRequest, apply, compile, compile_lisp_workflow_direct, request_lisp,
    };
    let here = tempfile::tempdir().expect("tempdir");
    let options = request_options(here.path());

    // A request carries the runtime module with the other components the
    // compile may read.
    let (request, by_digest) = request_lisp(&request_input(), &options).expect("a request");
    assert!(
        request
            .components
            .contains_key(runtara_workflows::lisp_component::RUNTIME_MODULE_FILE)
    );
    let wire: CompileRequest =
        serde_json::from_slice(&serde_json::to_vec(&request).unwrap()).unwrap();

    // The compiler elsewhere is this thread, with no filesystem but what it
    // fetches.
    let fetched = Arc::new(Mutex::new(Vec::new()));
    let seen = fetched.clone();
    let paths = by_digest.clone();
    let (outcome, wasm) = compile(wire, move |digest| {
        let path = paths
            .get(digest)
            .ok_or_else(|| std::io::Error::other(digest.to_owned()))?;
        seen.lock()
            .unwrap()
            .push(path.file_name().unwrap().to_string_lossy().into_owned());
        fs::read(path)
    })
    .unwrap_or_else(|failure| panic!("{failure:?}"));
    // It read the runtime module, and no stdlib.
    let fetched = fetched.lock().unwrap().clone();
    assert!(
        fetched.contains(&runtara_workflows::lisp_component::RUNTIME_MODULE_FILE.to_string()),
        "{fetched:?}"
    );
    assert!(
        !fetched.iter().any(|file| file.contains("workflow_stdlib")),
        "{fetched:?}"
    );
    assert!(
        outcome.files.contains_key(
            runtara_workflows::direct_wasm::DIRECT_WORKFLOW_ARTIFACT_METADATA_FILENAME
        ),
        "{:?}",
        outcome.files.keys().collect::<Vec<_>>()
    );
    assert_eq!(outcome.child_dependencies.len(), 1);
    assert_eq!(outcome.default_variables, json!({"rate": 2}));

    // What it made is what a compile in this process makes, and the host
    // writes it as it writes any build.
    let native_dir = tempfile::tempdir().expect("tempdir");
    let native = compile_lisp_workflow_direct(request_input(), request_options(native_dir.path()))
        .expect("compiles in this process");
    assert_eq!(outcome.binary_checksum, native.binary_checksum);
    let applied = apply(outcome, &wasm, "parent", 3, &options).expect("the build is written");
    assert_eq!(applied.binary_checksum, native.binary_checksum);
    assert_eq!(metadata_of(&applied), metadata_of(&native));

    let harness = Harness::new();
    let built = Built {
        _temp: here,
        compiled: applied,
    };
    let host = Arc::new(CheckpointingRuntimeHost::new());
    assert_eq!(
        completed(harness.launch(
            &built,
            &host,
            json!({"data": {"n": 5}, "variables": {"rate": 2}})
        )),
        json!({"doubled": 10, "asked": "https://service.test/price/5", "rate": 2})
    );
}

#[test]
fn what_does_not_compile_fails_a_compile_request_and_says_why() {
    use runtara_workflows::compile_request::compile_lisp_workflow_direct;
    let temp = tempfile::tempdir().expect("tempdir");

    // A source that does not compile is the author's to fix.
    let mut broken = request_input();
    broken.lisp_source = "(ns broken)\n(defn run [_] (no-such-form 1))\n".into();
    let error = compile_lisp_workflow_direct(broken, request_options(temp.path()))
        .expect_err("the source does not compile");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);

    // A components directory without the runtime module says what is missing.
    let mut nowhere = request_options(temp.path());
    nowhere.components_dir = temp.path().join("no-components");
    let error = compile_lisp_workflow_direct(request_input(), nowhere)
        .expect_err("there is no runtime module");
    assert!(
        error.to_string().contains("runtara_lisp_component.wasm"),
        "{error}"
    );
}

// ---------------------------------------------------------------------------
// A workflow published as an agent
// ---------------------------------------------------------------------------

/// A child run: its parent, how it stands, and what it ended with.
type ChildRun = (
    String,
    runtara_component_host::control_host::InstanceStatus,
    runtara_component_host::control_host::TerminalResult,
);

/// The runs a workflow starts as children of its own, kept in memory and
/// started once for each operation, as a server admits them. A test says how
/// each ends.
#[derive(Default)]
struct Children {
    by_operation: Mutex<HashMap<String, String>>,
    runs: Mutex<HashMap<String, ChildRun>>,
    /// What each child was started with, in the order they were started. A
    /// start that finds a child started before adds nothing.
    started: Mutex<Vec<runtara_component_host::control_host::StartRequest>>,
    cancelled: Mutex<Vec<String>>,
    /// The operation each start was made under, replays among them.
    operations: Mutex<Vec<String>>,
    /// How many starts to come are refused for want of room.
    full_for: Mutex<u32>,
    /// The waits a parent registers on its children are told when one ends.
    waits: Arc<OtherRuns>,
    /// What `list-workflows` answers, and the scopes it was asked with.
    tools: Mutex<Value>,
    scopes: Mutex<Vec<Value>>,
}

impl Children {
    /// `list-workflows` answers `workflows`, whatever its scope.
    fn offer(&self, workflows: Value) {
        *self.tools.lock().unwrap() = workflows;
    }

    fn started(&self) -> Vec<runtara_component_host::control_host::StartRequest> {
        self.started.lock().unwrap().clone()
    }

    /// The input the `n`th child was started with.
    fn input_of(&self, n: usize) -> Value {
        serde_json::from_slice(&self.started()[n].input).expect("a child's input is JSON")
    }

    fn end(
        &self,
        id: &str,
        status: runtara_component_host::control_host::InstanceStatus,
        output: Option<Value>,
        error: Option<Value>,
    ) {
        let mut runs = self.runs.lock().unwrap();
        let run = runs.get_mut(id).unwrap_or_else(|| panic!("no child {id}"));
        run.1 = status;
        run.2.output = output
            .as_ref()
            .map(|output| output.to_string().into_bytes());
        run.2.error = error.as_ref().map(|error| error.to_string().into_bytes());
        use runtara_component_host::control_host::InstanceStatus as Child;
        let seen = match status {
            Child::Failed => InstanceWaitStatus::Failed,
            Child::Cancelled => InstanceWaitStatus::Cancelled,
            Child::NotStarted => InstanceWaitStatus::NotStarted,
            _ => InstanceWaitStatus::Completed,
        };
        self.waits.end_as(id, seen, output, error);
    }

    fn complete(&self, id: &str, output: Value) {
        use runtara_component_host::control_host::InstanceStatus;
        self.end(id, InstanceStatus::Completed, Some(output), None);
    }

    fn fail(&self, id: &str, error: Value) {
        use runtara_component_host::control_host::InstanceStatus;
        self.end(id, InstanceStatus::Failed, None, Some(error));
    }
}

#[async_trait::async_trait]
impl runtara_component_host::control_host::ControlHost for Children {
    async fn start(
        &self,
        authority: &runtara_component_host::control_host::ControlAuthority,
        request: runtara_component_host::control_host::StartRequest,
    ) -> Result<
        runtara_component_host::control_host::StartResult,
        runtara_component_host::control_host::ControlError,
    > {
        use runtara_component_host::control_host::{
            ControlError, ControlErrorCode, InstanceStatus, StartResult, TerminalResult,
        };
        let operation = authority.operation.clone().expect("a start names its call");
        self.operations.lock().unwrap().push(operation.clone());
        let mut by_operation = self.by_operation.lock().unwrap();
        let replayed = by_operation.contains_key(&operation);
        if !replayed {
            let mut full_for = self.full_for.lock().unwrap();
            if *full_for > 0 {
                *full_for -= 1;
                let mut refused = ControlError::new(ControlErrorCode::Capacity, "no room");
                refused.retry_after_ms = Some(2_000);
                return Err(refused);
            }
            self.started.lock().unwrap().push(request.clone());
        }
        let next = by_operation.len() + 1;
        let id = by_operation
            .entry(operation)
            .or_insert_with(|| format!("child-{next}"))
            .clone();
        self.runs
            .lock()
            .unwrap()
            .entry(id.clone())
            .or_insert_with(|| {
                (
                    authority.caller.clone().expect("a child has a parent"),
                    InstanceStatus::Running,
                    TerminalResult {
                        output: None,
                        output_bytes: None,
                        output_omitted: false,
                        error: None,
                        error_omitted: false,
                    },
                )
            });
        Ok(StartResult {
            instance_id: id,
            workflow_id: request.workflow_id,
            version: request.version.unwrap_or(1),
            run_label: None,
            replayed,
        })
    }

    async fn get(
        &self,
        _: &runtara_component_host::control_host::ControlAuthority,
        instance_id: String,
    ) -> Result<
        runtara_component_host::control_host::InstanceDetail,
        runtara_component_host::control_host::ControlError,
    > {
        use runtara_component_host::control_host::{InstanceDetail, InstanceSummary};
        let runs = self.runs.lock().unwrap();
        let (parent, status, terminal) = runs
            .get(&instance_id)
            .cloned()
            .unwrap_or_else(|| panic!("no child {instance_id}"));
        Ok(InstanceDetail {
            instance: InstanceSummary {
                instance_id,
                workflow_id: "child".into(),
                version: None,
                run_label: None,
                parent_instance_id: Some(parent),
                status,
                suspension_reason: None,
                termination_reason: None,
                created_at_ms: 0,
                started_at_ms: None,
                finished_at_ms: None,
            },
            terminal,
        })
    }

    async fn list_workflows(
        &self,
        _: &runtara_component_host::control_host::ControlAuthority,
        request: Value,
    ) -> Result<Value, runtara_component_host::control_host::ControlError> {
        self.scopes.lock().unwrap().push(request["scope"].clone());
        let workflows = self.tools.lock().unwrap().clone();
        let workflows = if workflows.is_null() {
            json!([])
        } else {
            workflows
        };
        let total = workflows.as_array().map_or(0, Vec::len);
        Ok(json!({"workflows": workflows, "total": total, "truncated": false}))
    }

    async fn cancel(
        &self,
        _: &runtara_component_host::control_host::ControlAuthority,
        request: runtara_component_host::control_host::CancelRequest,
    ) -> Result<
        runtara_component_host::control_host::CommandResult,
        runtara_component_host::control_host::ControlError,
    > {
        use runtara_component_host::control_host::{CommandOutcome, CommandResult, InstanceStatus};
        self.cancelled
            .lock()
            .unwrap()
            .push(request.instance_id.clone());
        if let Some(run) = self.runs.lock().unwrap().get_mut(&request.instance_id) {
            run.1 = InstanceStatus::Cancelled;
        }
        Ok(CommandResult {
            instance_id: request.instance_id,
            outcome: CommandOutcome::Requested,
            replayed: false,
        })
    }
}

/// A workflow that sleeps as long as it is told, to publish as an agent.
const NAP: &str = r#"(ns workflow.nap (:require [runtara.core :as wf]))
(def config {:name "nap" :inputs {:ms {:type :integer :required true}}})
(defn run [data]
  (do ^{:id "sleep"} (wf/delay (:ms data))
      {:slept (:ms data)}))"#;

/// What a server stages for a workflow it publishes as an agent, written to
/// `staging`: the artifact the publish compile made, and the metadata that
/// says which workflow a call of the agent runs.
fn stage_published(
    staging: &Path,
    slug: &str,
    workflow_id: &str,
    version: u32,
    published: &runtara_workflows::compile_request::PublishedAgent,
    inputs: Value,
) -> runtara_dsl::agent_meta::AgentInfo {
    use runtara_dsl::agent_meta::{WorkflowRunTarget, with_workflow_run, workflow_agent_info};
    let snake = slug.replace('-', "_");
    fs::copy(
        &published.wasm_path,
        staging.join(format!("runtara_agent_{snake}.wasm")),
    )
    .expect("the published artifact is staged");
    let inputs = serde_json::from_value(inputs).expect("an input schema");
    let info = with_workflow_run(
        workflow_agent_info(slug, slug, "", &inputs, &Default::default()),
        WorkflowRunTarget {
            workflow_id: workflow_id.to_string(),
            version,
            parks: true,
        },
    );
    fs::write(
        staging.join(format!("runtara_agent_{snake}.meta.json")),
        serde_json::to_vec(&info).expect("metadata serializes"),
    )
    .expect("the metadata is staged");
    info
}

/// What publishing a workflow as an agent compiles, in this process.
fn publish_compile(
    slug: &str,
    workflow_id: &str,
    version: u32,
    source: &str,
    catalog: runtara_dsl::agent_meta::AgentCatalog,
    options: runtara_workflows::DirectWorkflowCompileOptions,
) -> std::io::Result<runtara_workflows::compile_request::PublishedAgent> {
    use runtara_workflows::compile_request::{
        LispCompilationInput, compile_lisp_published_agent_as_component,
    };
    compile_lisp_published_agent_as_component(
        LispCompilationInput {
            tenant_id: "lisp-component".into(),
            workflow_id: workflow_id.into(),
            version,
            lisp_source: source.into(),
            child_workflows: Vec::new(),
            agent_catalog: Some(Arc::new(catalog)),
            agent_slug: Some(slug.into()),
        },
        options,
    )
}

impl Harness {
    /// Publish `source` as the agent `slug`, which runs version `version` of
    /// the workflow `workflow_id`: compiled as a server compiles a workflow
    /// it publishes, and staged among the agents.
    fn publish(&self, slug: &str, workflow_id: &str, version: u32, source: &str) {
        let temp = tempfile::tempdir().expect("tempdir");
        let catalog =
            runtara_dsl::agent_meta::AgentCatalog::from_meta_dir(&shared_components_dir())
                .expect("the staged agents' metadata reads");
        let published = publish_compile(
            slug,
            workflow_id,
            version,
            source,
            catalog,
            request_options(temp.path()),
        )
        .unwrap_or_else(|error| panic!("{error}\n{source}"));
        stage_published(
            self.agents.path(),
            slug,
            workflow_id,
            version,
            &published,
            json!({"ms": {"type": "integer", "required": true}}),
        );
    }
}

/// A call of a workflow published as an agent starts the published workflow
/// as a child run, once, and the run suspends on a wait for it until it has
/// ended. Nothing of the published workflow is composed into the caller.
#[test]
fn a_workflow_published_as_an_agent_runs_as_a_child_run_started_once() {
    let harness = Harness::new();
    harness.publish("nap", "wf-nap", 3, NAP);
    let built = harness.build(
        r#"(ns demo.calls (:require [runtara.core :as wf] [nap :as nap] [http :as http]))
(def config {:name "calls"})
(defn run [data]
  (let [before (http/http-request {:url "https://service.test/before"})
        call ^{:id "rest" :max-retries 0} (nap/run {:ms (:ms data)})]
    {:slept (:slept call)}))"#,
    );
    let metadata: Value = serde_json::from_slice(
        &fs::read(built.compiled.build_dir.join("artifact-metadata.json")).expect("metadata"),
    )
    .expect("metadata is JSON");
    let composed: Vec<&str> = metadata["agentComponents"]
        .as_array()
        .expect("the agents composed")
        .iter()
        .filter_map(|agent| agent["agentId"].as_str())
        .collect();
    assert_eq!(composed, ["http"], "{metadata}");
    assert_eq!(metadata["workflowAgentSafety"]["maySuspendOrSleep"], true);
    let may_suspend_at: Vec<&str> = metadata["workflowAgentSafety"]["parkingSites"]
        .as_array()
        .expect("where the run may suspend")
        .iter()
        .filter_map(|site| site["stepId"].as_str())
        .collect();
    assert!(may_suspend_at.contains(&"rest"), "{metadata}");

    // The child is started with the call's input, as a run of the version
    // that was published, and the run suspends on a wait for it.
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let input = json!({"ms": 7200000});
    let first = run(&harness.executor, &built, host.clone(), input.clone());
    assert!(
        matches!(&first.exit, InvokeExit::Suspended(wakes) if wakes.is_empty()),
        "{:?}",
        first.exit
    );
    assert_eq!(first.instance_waits.len(), 1, "{:?}", first.instance_waits);
    let started = harness.children.started();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].workflow_id, "wf-nap");
    assert_eq!(started[0].version, Some(3));
    assert_eq!(
        harness.children.input_of(0),
        json!({"data": {"ms": 7200000}, "variables": {}})
    );

    // Launched again while the child runs, the run finds the same child and
    // waits on.
    let again = run(&harness.executor, &built, host.clone(), input.clone());
    assert!(matches!(again.exit, InvokeExit::Suspended(_)));
    assert_eq!(again.instance_waits, first.instance_waits);
    assert_eq!(harness.children.started().len(), 1);

    // The child's output is the call's value.
    harness
        .children
        .complete("child-1", json!({"slept": 7200000}));
    assert_eq!(
        completed(harness.launch(&built, &host, input.clone())),
        json!({"slept": 7200000})
    );
    // It is recorded: a relaunch asks for no child, and the call before it
    // is not made again.
    assert_eq!(
        completed(harness.launch(&built, &host, input)),
        json!({"slept": 7200000})
    );
    assert_eq!(harness.children.started().len(), 1);
    assert!(harness.children.cancelled.lock().unwrap().is_empty());
    assert_eq!(harness.service.sent(), 1);
}

/// A child that fails gives the call its error, which `try` catches; an
/// error another attempt may fix is retried with a child of its own.
#[test]
fn a_child_run_s_failure_is_the_call_s_and_a_retry_starts_another_child() {
    let harness = Harness::new();
    harness.publish("nap", "wf-nap", 1, NAP);
    let built = harness.build(
        r#"(ns demo.fails (:require [runtara.core :as wf] [nap :as nap]))
(def config {:name "fails"})
(defn run [data]
  (try
    (fn [] ^{:id "rest" :max-retries 1 :retry-delay-ms 1} (nap/run {:ms 1}))
    (fn [err] {:caught (:code err) :agent (:agentId err) :step (:stepId err)})))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    suspended(harness.launch(&built, &host, json!({})));
    // The first child fails in a way another attempt may fix: a second child
    // is started for the retry.
    harness.children.fail(
        "child-1",
        json!({"code": "BUSY", "message": "try again", "category": "transient",
               "severity": "error", "retryable": true}),
    );
    suspended(harness.launch(&built, &host, json!({})));
    assert_eq!(harness.children.started().len(), 2);
    // The second fails for good: its error is the call's.
    harness.children.fail(
        "child-2",
        json!({"code": "BROKEN", "message": "no", "category": "permanent",
               "severity": "error", "retryable": false}),
    );
    assert_eq!(
        completed(harness.launch(&built, &host, json!({}))),
        json!({"caught": "BROKEN", "agent": "nap", "step": "rest"})
    );
    assert_eq!(harness.children.started().len(), 2);
}

/// A child still running when the call's time is up is cancelled, and the
/// call fails as one that timed out. The time counts from the first launch.
#[test]
fn a_child_run_past_the_call_s_time_limit_is_cancelled() {
    let harness = Harness::new();
    harness.publish("nap", "wf-nap", 1, NAP);
    let built = harness.build(
        r#"(ns demo.late (:require [runtara.core :as wf] [nap :as nap]))
(def config {:name "late"})
(defn run [data]
  (let [call ^{:id "rest" :max-retries 0 :timeout-ms 60000} (nap/run {:ms 7200000})]
    {:slept (:slept call)}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    // The run is to be woken when the call's time is up, not only when the
    // child ends: it names that time among what wakes it.
    let asked = wall_clock_ms();
    let wakes = suspended(harness.launch(&built, &host, json!({})));
    let [WorkflowWake::At(due)] = wakes.as_slice() else {
        panic!("{wakes:?}");
    };
    assert!(*due >= asked + 60_000 && *due <= wall_clock_ms() + 60_000);
    // Before its time is up the call waits on.
    *host.clock_offset_ms.lock().unwrap() = 30_000;
    suspended(harness.launch(&built, &host, json!({})));
    assert!(harness.children.cancelled.lock().unwrap().is_empty());

    *host.clock_offset_ms.lock().unwrap() = 60_001;
    let (error, details) = failed(harness.launch(&built, &host, json!({})));
    assert_eq!(error.code, "AGENT_TIMEOUT");
    assert_eq!(details["stepId"], "rest");
    assert_eq!(details["agentId"], "nap");
    assert_eq!(*harness.children.cancelled.lock().unwrap(), ["child-1"]);
    assert_eq!(harness.children.started().len(), 1);

    // A deadline around the call is its limit too.
    let under = harness.build(
        r#"(ns demo.under (:require [runtara.core :as wf] [nap :as nap]))
(def config {:name "under"})
(defn run [data]
  ^{:timeout-ms 60000 :id "all"} (mapv (fn [ms] ^{:max-retries 0} (nap/run {:ms ms})) (:naps data)))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let naps = json!({"naps": [7200000]});
    suspended(harness.launch(&under, &host, naps.clone()));
    *host.clock_offset_ms.lock().unwrap() = 60_001;
    // It fails as the form's timeout, as the way in use fails it.
    let (error, _) = failed(harness.launch(&under, &host, naps));
    assert_eq!(error.code, "SPLIT_TIMEOUT");
    // The form's children are not cancelled by the call: those still
    // running are cancelled when the run ends, by the host, and one that
    // ends in the meantime has completed.
    assert_eq!(*harness.children.cancelled.lock().unwrap(), ["child-1"]);
}

/// The children of parallel bodies are all started before the run suspends
/// on any of them, and each is waited for apart: the run goes on when all
/// have ended, with each body's value in its place.
#[test]
fn the_children_of_parallel_bodies_run_at_once() {
    let harness = Harness::new();
    harness.publish("nap", "wf-nap", 1, NAP);
    let built = harness.build(
        r#"(ns demo.fan (:require [runtara.core :as wf] [nap :as nap]))
(def config {:name "fan"})
(defn run [data]
  (let [each ^{:parallelism 3 :id "each"} (map-indexed (fn [i ms] (let [call ^{:max-retries 0} (nap/run {:ms ms})] (:slept call))) (:naps data))
        a (future ^{:max-retries 0} (nap/run {:ms 1}))
        b (future ^{:max-retries 0} (nap/run {:ms 2}))]
    {:each each :a (:slept @a) :b (:slept @b)}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let naps = json!({"naps": [10, 20, 30]});
    let first = run(&harness.executor, &built, host.clone(), naps.clone());
    assert!(matches!(first.exit, InvokeExit::Suspended(_)));
    // All three were started in the one launch, each with its own item.
    assert_eq!(harness.children.started().len(), 3);
    assert_eq!(first.instance_waits.len(), 3, "{:?}", first.instance_waits);
    let asked: Vec<Value> = (0..3)
        .map(|n| harness.children.input_of(n)["data"]["ms"].clone())
        .collect();
    assert_eq!(asked, [json!(10), json!(20), json!(30)]);

    // One has ended: the run waits for the other two, and starts none again.
    harness.children.complete("child-2", json!({"slept": 20}));
    let second = run(&harness.executor, &built, host.clone(), naps.clone());
    assert!(matches!(second.exit, InvokeExit::Suspended(_)));
    assert_eq!(second.instance_waits.len(), 2);
    assert_eq!(harness.children.started().len(), 3);

    // With all three ended the futures' children are started, both at once.
    harness.children.complete("child-1", json!({"slept": 10}));
    harness.children.complete("child-3", json!({"slept": 30}));
    let third = run(&harness.executor, &built, host.clone(), naps.clone());
    assert!(matches!(third.exit, InvokeExit::Suspended(_)));
    assert_eq!(harness.children.started().len(), 5);
    assert_eq!(third.instance_waits.len(), 2);

    harness.children.complete("child-5", json!({"slept": 2}));
    harness.children.complete("child-4", json!({"slept": 1}));
    assert_eq!(
        completed(harness.launch(&built, &host, naps)),
        json!({"each": [10, 20, 30], "a": 1, "b": 2})
    );
    assert_eq!(harness.children.started().len(), 5);
}

/// A start the tenant has no room for suspends the run until the host says
/// to try again, and the child is then started once.
#[test]
fn a_child_run_there_is_no_room_for_is_started_when_there_is() {
    let harness = Harness::new();
    harness.publish("nap", "wf-nap", 1, NAP);
    let built = harness.build(
        r#"(ns demo.full (:require [runtara.core :as wf] [nap :as nap]))
(def config {:name "full"})
(defn run [data]
  (let [call ^{:max-retries 0} (nap/run {:ms 5})]
    {:slept (:slept call)}))"#,
    );
    *harness.children.full_for.lock().unwrap() = 1;
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let wakes = suspended(harness.launch(&built, &host, json!({})));
    assert!(
        matches!(wakes.as_slice(), [WorkflowWake::At(_)]),
        "{wakes:?}"
    );
    assert!(harness.children.started().is_empty());

    *host.clock_offset_ms.lock().unwrap() = 2_001;
    suspended(harness.launch(&built, &host, json!({})));
    assert_eq!(harness.children.started().len(), 1);
    harness.children.complete("child-1", json!({"slept": 5}));
    assert_eq!(
        completed(harness.launch(&built, &host, json!({}))),
        json!({"slept": 5})
    );
    assert_eq!(harness.children.started().len(), 1);
}

// ---------------------------------------------------------------------------
// A dry run
// ---------------------------------------------------------------------------

/// A dry run of `wasm` to its end, as a runner drives one: launched again
/// after each suspension with the clock moved to when the run would wake.
fn dry_run(
    executor: &OnRunner,
    wasm: Vec<u8>,
    input: Value,
    setup: runtara_component_host::dry_run::DryRunSetup,
) -> (InvokeExit, Arc<runtara_component_host::dry_run::DryRunHost>) {
    use runtara_component_host::dry_run::DryRunHost;
    let host = Arc::new(DryRunHost::new(
        setup,
        None,
        runtara_component_host::api_launches::StandaloneControl::Denied,
    ));
    let artifact = executor.put(&wasm);
    for _ in 0..8 {
        let run = executor.run(&artifact, host.clone(), input.to_string().into_bytes());
        match run.exit {
            InvokeExit::Suspended(wakes) if run.instance_waits.is_empty() => {
                for wake in wakes {
                    if let WorkflowWake::At(at) = wake {
                        host.advance_clock_to(at);
                    }
                }
                host.next_round();
            }
            exit => return (exit, host),
        }
    }
    panic!("the dry run suspended again and again");
}

/// A dry run of the artifact a real run runs: the run says it is a dry run,
/// and the runtime module asks its host for each agent call's answer under
/// the id of the call's step, a workflow published as an agent's among them.
/// Parallel calls are started together, and an agent with no side effects is
/// called for real when the host says to.
#[test]
fn a_dry_run_of_the_real_artifact_is_answered_by_mocks() {
    use runtara_component_host::dry_run::{DryRunCapability, DryRunSetup, UnmockedMode};
    use runtara_dsl::agent_meta::AgentCatalog;
    use runtara_dsl::lisp_steps::dry_run::dry_run_prepare;
    use runtara_workflows::compile_request::{
        LispCompilationInput, RequestLispChild, compile_lisp_workflow_direct,
    };
    const CHILD: &str = r#"(ns workflow.pricing (:require [http :as http]))
(def config {:name "pricing"})
(defn run [data]
  (let [page (http/http-request {:url (str "https://service.test/price/" (:n data))})]
    {:price (:price page)}))"#;
    const SOURCE: &str = r#"(ns demo.dry (:require [runtara.core :as wf] [http :as http]
                           [workflow.pricing :as pricing] [nap :as nap]))
(def config {:name "dry"})
(defn run [data]
  (let [before (wf/now)
        first (pricing/run {:n 1})
        pages ^{:parallelism 2 :id "pages"}
              (mapv (fn [n] (let [page (http/http-request {:url (str "https://service.test/" n)})]
                              (:n page)))
                    (:ns data))
        rest ^{:max-retries 0} (nap/run {:ms 5})
        pause (wf/delay 3600000)
        answer (wf/wait-for-signal {:timeout-ms 60000})
        after (wf/now)]
    {:price (:price first) :pages pages :slept (:slept rest)
     :approved (:approved answer) :waited (- after before)
     :held (http/http-request {:url "https://service.test/held"})}))"#;

    let harness = Harness::new();
    harness.publish("nap", "wf-nap", 1, NAP);
    let staged = AgentCatalog::from_meta_dir(harness.agents.path()).expect("the staged agents");
    // Compiled as a save compiles it: no dry-run build.
    let temp = tempfile::tempdir().expect("tempdir");
    let mut options = request_options(temp.path());
    options.extra_component_dirs = vec![harness.agents.path().to_path_buf()];
    let compiled = compile_lisp_workflow_direct(
        LispCompilationInput {
            tenant_id: "lisp-component".into(),
            workflow_id: "dry".into(),
            version: 1,
            lisp_source: SOURCE.into(),
            child_workflows: vec![RequestLispChild {
                step_id: "first".into(),
                workflow_id: "pricing".into(),
                version_requested: "latest".into(),
                version_resolved: 1,
                lisp_source: CHILD.into(),
            }],
            agent_catalog: Some(Arc::new(AgentCatalog::from_agents(
                staged.agents().to_vec(),
            ))),
            agent_slug: None,
        },
        options,
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let wasm = fs::read(&compiled.binary_path).expect("the artifact");

    let setup = |mocks: Value, unmocked: UnmockedMode| DryRunSetup {
        mocks: mocks.as_object().cloned().unwrap_or_default(),
        clock_ms: 1_700_000_000_000,
        unmocked,
        capabilities: [(
            "http/http-request".to_string(),
            DryRunCapability {
                has_side_effects: false,
                ..Default::default()
            },
        )]
        .into(),
        child_workflows: Default::default(),
        blob_fixtures: Default::default(),
    };
    let root = runtara_lisp::parse_workflow(SOURCE).expect("parses");
    let children = [(
        "pricing".to_string(),
        (
            CHILD.to_string(),
            runtara_lisp::parse_workflow(CHILD).expect("the child parses"),
        ),
    )]
    .into();
    let plan = dry_run_prepare(SOURCE, &root, Some(&staged), &children);
    let held = plan
        .effects
        .iter()
        .find(|effect| effect.arguments.get("url") == Some(&json!("\"https://service.test/held\"")))
        .expect("the call held inside the result")
        .key
        .clone();

    // Answered with the plan's own mocks, no effect is left unmocked.
    let (exit, host) = dry_run(
        &harness.executor,
        wasm.clone(),
        json!({"ns": [1, 2, 3]}),
        setup(Value::Object(plan.mocks.clone()), UnmockedMode::Error),
    );
    assert_eq!(host.failure(), None, "{:?}", host.trace());
    completed(exit);

    let mut mocks = json!({
        "first-page": {"price": 12},
        "page": {"n": "https://service.test/page"},
        "rest": {"slept": 5},
        "answer": {"approved": true},
    });
    mocks[held.as_str()] = json!({"error": {"code": "GONE", "message": "no such page"}});
    let (exit, _) = dry_run(
        &harness.executor,
        wasm.clone(),
        json!({"ns": [1, 2, 3]}),
        setup(mocks.clone(), UnmockedMode::Error),
    );
    let (error, details) = failed(exit);
    assert_eq!(error.code, "GONE");
    assert_eq!(details["stepId"], held);

    mocks[held.as_str()] = json!({"status": 200});
    let (exit, host) = dry_run(
        &harness.executor,
        wasm.clone(),
        json!({"ns": [1, 2, 3]}),
        setup(mocks, UnmockedMode::Error),
    );
    assert_eq!(
        completed(exit),
        json!({
            "price": 12,
            "pages": ["https://service.test/page", "https://service.test/page", "https://service.test/page"],
            "slept": 5,
            "approved": true,
            "waited": 3_600_000,
            "held": {"status": 200},
        })
    );
    let trace = host.trace();
    let mut answered: Vec<(&str, &str, Option<u64>)> = trace
        .iter()
        .filter(|entry| entry.kind != "journal")
        .map(|entry| (entry.key.as_str(), entry.mocked.as_str(), entry.iteration))
        .collect();
    // The pages' calls are started together: in no promised order.
    answered[1..4].sort();
    assert_eq!(
        answered,
        [
            ("first-page", "value", None),
            ("page", "value", Some(0)),
            ("page", "value", Some(1)),
            ("page", "value", Some(2)),
            ("rest", "value", None),
            ("pause", "skipped", None),
            ("answer", "value", None),
            (held.as_str(), "value", None),
        ],
        "{trace:?}"
    );
    assert!(harness.children.started().is_empty());
    assert_eq!(harness.service.sent(), 0);

    // Unmocked under `real`: `http` has no side effects, and its calls are
    // made; the rest are still answered by their mocks.
    let (exit, host) = dry_run(
        &harness.executor,
        wasm,
        json!({"ns": [1, 2]}),
        setup(
            json!({"rest": {"slept": 5}, "answer": {"approved": false}}),
            UnmockedMode::Real,
        ),
    );
    let output = completed(exit);
    assert_eq!(output["slept"], 5);
    assert_eq!(harness.service.sent(), 4);
    let trace = host.trace();
    let real: Vec<&str> = trace
        .iter()
        .filter(|entry| entry.mocked == "real")
        .map(|entry| {
            if entry.key == held {
                "held"
            } else {
                entry.key.as_str()
            }
        })
        .collect();
    assert_eq!(real, ["first-page", "page", "page", "held"]);
}

/// A dry run's events are sent together, as a run's are, and its host still
/// names every wait and every call by the step it is in: a signal, an action
/// and a wait for other runs inside a loop and inside a child workflow run in
/// place are keyed by their steps on their passes, and what was recorded
/// before an agent's call (a clock read, a delay of no length) is traced
/// before it.
#[test]
fn a_dry_run_names_its_waits_by_their_steps_with_events_sent_together() {
    use runtara_component_host::dry_run::{DryRunCapability, DryRunSetup, UnmockedMode};
    use runtara_dsl::agent_meta::AgentCatalog;
    use runtara_workflows::compile_request::{
        LispCompilationInput, RequestLispChild, compile_lisp_workflow_direct,
    };
    const CHILD: &str = r#"(ns workflow.review (:require [runtara.core :as wf]))
(def config {:name "review"})
(defn run [data]
  (let [verdict (wf/wait-for-signal {:timeout-ms 60000})]
    {:ok (:ok verdict)}))"#;
    const SOURCE: &str = r#"(ns demo.waits (:require [runtara.core :as wf] [http :as http]
                             [workflow.review :as review]))
(def config {:name "waits"})
(defn run [data]
  (let [at (wf/now)
        zero (wf/delay 0)
        page (http/http-request {:url "https://service.test/page"})
        rows ^{:id "rows"}
             (mapv (fn [n]
                     (let [ask (wf/wait-for-signal {:timeout-ms 60000})
                           act (wf/wait-for-signal {:timeout-ms 60000 :action {:key "review"}})
                           others (wf/wait-for-instances [(str "run-" n)])
                           reviewed (review/run {:n n})]
                       [(:yes ask) (:done act) (:ok reviewed)]))
                   (:ns data))]
    {:at? (number? at) :page (:status page) :rows rows}))"#;

    let harness = Harness::new();
    let temp = tempfile::tempdir().expect("tempdir");
    let mut options = request_options(temp.path());
    options.extra_component_dirs = vec![harness.agents.path().to_path_buf()];
    let compiled = compile_lisp_workflow_direct(
        LispCompilationInput {
            tenant_id: "lisp-component".into(),
            workflow_id: "waits".into(),
            version: 1,
            lisp_source: SOURCE.into(),
            child_workflows: vec![RequestLispChild {
                step_id: "reviewed".into(),
                workflow_id: "review".into(),
                version_requested: "latest".into(),
                version_resolved: 1,
                lisp_source: CHILD.into(),
            }],
            agent_catalog: Some(Arc::new(
                AgentCatalog::from_meta_dir(harness.agents.path()).expect("the staged agents"),
            )),
            agent_slug: None,
        },
        options,
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let wasm = fs::read(&compiled.binary_path).expect("the artifact");

    let mocks = json!({
        "page": {"status": 200},
        "ask": {"yes": true},
        "act": {"done": true},
        "others": {"finished": [{"status": "completed", "output": 1}]},
        "reviewed-verdict": {"ok": true},
    });
    let (exit, host) = dry_run(
        &harness.executor,
        wasm,
        json!({"ns": [1, 2]}),
        DryRunSetup {
            mocks: mocks.as_object().cloned().unwrap_or_default(),
            clock_ms: 1_700_000_000_000,
            unmocked: UnmockedMode::Error,
            capabilities: [("http/http-request".to_string(), DryRunCapability::default())].into(),
            child_workflows: Default::default(),
            blob_fixtures: Default::default(),
        },
    );
    let trace = host.trace();
    assert_eq!(host.failure(), None, "{trace:?}");
    assert_eq!(
        completed(exit),
        json!({"at?": true, "page": 200, "rows": [[true, true, true], [true, true, true]]})
    );
    let traced: Vec<(&str, &str, Option<u64>)> = trace
        .iter()
        .map(|entry| (entry.key.as_str(), entry.kind.as_str(), entry.iteration))
        .collect();
    assert_eq!(
        traced,
        [
            ("at", "journal", None),
            ("zero", "delay", None),
            ("page", "agent", None),
            ("ask", "signal", Some(0)),
            ("act", "action", Some(0)),
            ("others", "wait-instances", Some(0)),
            ("reviewed-verdict", "signal", Some(0)),
            ("ask", "signal", Some(1)),
            ("act", "action", Some(1)),
            ("others", "wait-instances", Some(1)),
            ("reviewed-verdict", "signal", Some(1)),
        ],
        "{trace:?}"
    );
}

/// A call a dry run refuses (it has no mock) ends the run there, as its
/// host recorded: a `try` around it gives no other outcome, and no call
/// after it, in the handler or past the `try`, reaches the host. (The
/// runtime module aborts the run at the refusal, so the handler does not
/// run at all; from outside, that is seen in no more than this.)
#[test]
fn a_dry_run_s_refusal_is_caught_by_no_try() {
    use runtara_component_host::dry_run::{DryRunCapability, DryRunSetup, UnmockedMode};
    use runtara_dsl::agent_meta::AgentCatalog;
    use runtara_workflows::compile_request::{LispCompilationInput, compile_lisp_workflow_direct};
    const SOURCE: &str = r#"(ns demo.refused (:require [runtara.core :as wf] [http :as http]))
(def config {:name "refused"})
(defn run [data]
  (let [page (try
               (fn [] ^{:id "page"} (http/http-request {:url "https://service.test/page"}))
               (fn [err] ^{:id "fallback"} (http/http-request {:url "https://service.test/fallback"})))
        after (http/http-request {:url "https://service.test/after"})]
    {:page page :after after}))"#;

    let harness = Harness::new();
    let temp = tempfile::tempdir().expect("tempdir");
    let mut options = request_options(temp.path());
    options.extra_component_dirs = vec![harness.agents.path().to_path_buf()];
    let compiled = compile_lisp_workflow_direct(
        LispCompilationInput {
            tenant_id: "lisp-component".into(),
            workflow_id: "refused".into(),
            version: 1,
            lisp_source: SOURCE.into(),
            child_workflows: Vec::new(),
            agent_catalog: Some(Arc::new(
                AgentCatalog::from_meta_dir(harness.agents.path()).expect("the staged agents"),
            )),
            agent_slug: None,
        },
        options,
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let wasm = fs::read(&compiled.binary_path).expect("the artifact");

    let (exit, host) = dry_run(
        &harness.executor,
        wasm,
        json!({}),
        DryRunSetup {
            mocks: json!({"fallback": {"status": 299}, "after": {"status": 200}})
                .as_object()
                .cloned()
                .unwrap_or_default(),
            clock_ms: 1_700_000_000_000,
            unmocked: UnmockedMode::Error,
            capabilities: [("http/http-request".to_string(), DryRunCapability::default())].into(),
            child_workflows: Default::default(),
            blob_fixtures: Default::default(),
        },
    );
    let failure = host.failure().expect("the dry run failed of itself");
    assert_eq!(failure.code, "DRY_RUN_UNMOCKED", "{failure:?}");
    failed(exit);
    // The handler's call and the one after the `try` were never made.
    assert!(host.trace().is_empty(), "{:?}", host.trace());
}

// ---------------------------------------------------------------------------
// The control agent
// ---------------------------------------------------------------------------

/// A call of the control agent is made inside an operation of the run's,
/// which is what names the run it starts: launched again, the run starts no
/// second one.
#[test]
fn a_control_call_is_made_inside_an_operation_of_the_run_s() {
    let harness = Harness::new();
    for extension in ["wasm", "meta.json"] {
        let file = format!("runtara_agent_control.{extension}");
        fs::copy(
            shared_components_dir().join(&file),
            harness.agents.path().join(&file),
        )
        .unwrap_or_else(|error| panic!("{file}: {error}"));
    }
    let built = harness.build(
        r#"(ns demo.starts (:require [runtara.core :as wf] [control :as control] [http :as http]))
(def config {:name "starts"})
(defn run [data]
  (let [start ^{:id "begin" :max-retries 0} (control/start {:workflowId "wf-other" :parentClosePolicy "leave_running" :inputs {:data {:n 1} :variables {}}})
        after (http/http-request {:url "https://service.test/after"})]
    {:started (:instanceId start)}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    assert_eq!(
        completed(harness.launch(&built, &host, json!({}))),
        json!({"started": "child-1"})
    );
    let started = harness.children.started();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].workflow_id, "wf-other");
    // What the call gave is recorded: a relaunch starts nothing.
    assert_eq!(
        completed(harness.launch(&built, &host, json!({}))),
        json!({"started": "child-1"})
    );
    assert_eq!(harness.children.started().len(), 1);
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// A state value is checked against the field the header declares for it and
/// kept in canonical form, as the way in use keeps it: a date-time in UTC
/// with milliseconds. A value of another type, one outside the field's
/// `enum`, and a field that is not declared fail the step with
/// `STATE_INVALID_VALUE`.
#[test]
fn a_state_value_is_checked_against_its_field_and_kept_in_canonical_form() {
    const SOURCE: &str = r#"(ns demo.approval (:require [runtara.core :as wf]))
(def config
  {:name "approval"
   :state {:order {:type :string}
           :stage {:type :string :enum ["received" "approval" "approved"]}
           :count {:type :integer}
           :dueAt {:type :string :format "datetime"}}})
(defn run [data]
  (let [open (wf/set-state {:order (:order data) :stage (:stage data) :dueAt (:dueAt data)
                            :count (:count data)})
        read (wf/get-state)]
    read))"#;
    let executor = executor();
    let built = build(SOURCE);
    let run = |input: Value| {
        launch(
            &executor,
            &built,
            Arc::new(CheckpointingRuntimeHost::new()),
            input,
        )
    };
    assert_eq!(
        completed(run(json!({
            "order": "o-1", "stage": "approval", "count": 3,
            "dueAt": "2026-09-29T10:00:00+02:00"
        }))),
        json!({
            "order": "o-1", "stage": "approval", "count": 3,
            "dueAt": "2026-09-29T08:00:00.000Z"
        })
    );
    for refused in [
        json!({"order": "o-1", "stage": "approval", "count": "three"}),
        json!({"order": "o-1", "stage": "elsewhere"}),
        json!({"order": "o-1", "stage": "approval", "dueAt": "next week"}),
    ] {
        let (error, details) = failed(run(refused.clone()));
        assert_eq!(error.code, "STATE_INVALID_VALUE", "{refused}: {error:?}");
        assert_eq!(details["stepId"], "open");
        assert!(
            error
                .message
                .starts_with("SetState step 'open': state field")
        );
    }

    // A field the header does not declare is refused when the workflow is
    // checked, before it runs.
    let undeclared = refused(
        r#"(ns demo.undeclared (:require [runtara.core :as wf]))
(def config {:name "undeclared" :state {:stage {:type :string}}})
(defn run [data]
  (let [open (wf/set-state {:priority (:n data)})]
    open))"#,
        Vec::new(),
    );
    assert!(undeclared.contains("E135"), "{undeclared}");
}

/// A child workflow run in place has state of its own, which the run does
/// not publish, and a relaunch has it as the launch before left it. A
/// workflow that is not durable keeps its state to itself too.
#[test]
fn a_child_s_state_and_a_state_that_is_not_durable_are_local() {
    const CHILD: &str = r#"(ns workflow.trail (:require [runtara.core :as wf]))
(def config {:name "trail" :state {:trail {:type :string}}})
(defn run [data]
  (let [looped (loop [idx 0]
                 (if (< idx 3)
                   (recur (let [current (wf/get-state)
                                put (wf/set-state {:trail (str (if (:trail current) (:trail current) "") "x")})
                                nap (wf/delay 2000)]
                            (inc idx)))
                   idx))
        final (wf/get-state)]
    {:trail (:trail final)}))"#;
    let state = Arc::new(StateWrites::default());
    let harness = Harness::with(
        executor_keeping_state_in(state.clone()),
        Arc::new(Service::default()),
        Arc::new(Service::default()),
    );
    let children: HashMap<String, String> = [("trail".to_string(), CHILD.to_string())].into();
    let built = harness.build_with(
        r#"(ns demo.parent (:require [runtara.core :as wf] [workflow.trail :as trail]))
(def config {:name "parent"})
(defn run [data]
  (let [first (trail/run {})
        second (trail/run {})]
    {:first (:trail first) :second (:trail second)}))"#,
        &children,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    // Each delay suspends the run: every launch replays what came before.
    let mut output = None;
    for round in 0..8 {
        *host.clock_offset_ms.lock().unwrap() = round * 2_001;
        match harness.launch(&built, &host, json!({})) {
            InvokeExit::Suspended(_) => continue,
            exit => {
                output = Some(completed(exit));
                break;
            }
        }
    }
    // Each run of the child began with a state of its own.
    assert_eq!(
        output.expect("the run completed"),
        json!({"first": "xxx", "second": "xxx"})
    );
    assert_eq!(state.state(), json!({}), "nothing is published");

    // Not durable: the workflow's own state is local.
    let built = harness.build(
        r#"(ns demo.local (:require [runtara.core :as wf]))
(def config {:name "local" :durable false :state {:trail {:type :string}}})
(defn run [data]
  (let [one (wf/set-state {:trail "x"})
        current (wf/get-state)
        two (wf/set-state {:trail (str (:trail current) "x")})
        final (wf/get-state)]
    {:trail (:trail final)}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    assert_eq!(
        completed(harness.launch(&built, &host, json!({}))),
        json!({"trail": "xx"})
    );
    assert_eq!(state.state(), json!({}), "nothing is published");
}

// ---------------------------------------------------------------------------
// A workflow that is not durable
// ---------------------------------------------------------------------------

/// A workflow whose header says it is not durable keeps its launch while it
/// waits: a retry's delay is waited out through the host, which is what
/// reports the run waiting in process, and the run does not suspend.
#[test]
fn a_retry_s_delay_is_waited_out_in_the_launch_when_the_workflow_is_not_durable() {
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.flaky (:require [runtara.core :as wf] [http :as http]))
(def config {:name "flaky" :durable false})
(defn run [data]
  (let [page ^{:name "Call" :max-retries 2 :retry-delay-ms 1200} (http/http-request {:url "https://service.test/flaky"})]
    {:status (:status_code page)}))"#,
    );
    // Two failures another attempt may fix, then an answer: one launch.
    harness.service.answer_with(&[503, 503, 200]);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    assert_eq!(
        completed(harness.launch(&built, &host, json!({}))),
        json!({"status": 200})
    );
    assert_eq!(harness.service.sent(), 3);
    // Nothing of the delays was kept with the run.
    let kept: Vec<String> = host
        .checkpoints
        .lock()
        .unwrap()
        .keys()
        .filter(|key| key.ends_with("_l"))
        .cloned()
        .collect();
    assert!(kept.is_empty(), "{kept:?}");

    // With its retries run out the run fails with the call's error.
    harness.service.answer_with(&[503; 10]);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let (error, _) = failed(harness.launch(&built, &host, json!({})));
    assert_eq!(error.code, "HTTP_5XX");
}

/// A wait is named by its map's `:name`, as the way in use reads it: that is
/// what whoever is asked sees it waits for.
#[test]
fn a_wait_says_what_it_waits_for() {
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.talker (:require [runtara.core :as wf]))
(def config {:name "talker"})
(defn run [data]
  (let [said (wf/wait-for-signal {:name "What next?" :response-schema {:message {:type :string :required true}}})]
    said))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    suspended(harness.launch(&built, &host, json!({})));
    let requests = host.input_descriptors.lock().unwrap();
    let [descriptor] = requests.as_slice() else {
        panic!("one request is made: {}", requests.len());
    };
    let descriptor: Value = serde_json::from_slice(descriptor).expect("a descriptor is JSON");
    assert_eq!(descriptor["step_name"], "What next?", "{descriptor}");
}

/// Every call of the control agent is made inside an operation, a read as
/// much as a command, and a wait for the runs it started goes on when they
/// have ended.
#[test]
fn a_run_starts_reads_waits_for_and_cancels_its_children_through_control() {
    let harness = Harness::new();
    for extension in ["wasm", "meta.json"] {
        let file = format!("runtara_agent_control.{extension}");
        fs::copy(
            shared_components_dir().join(&file),
            harness.agents.path().join(&file),
        )
        .unwrap_or_else(|error| panic!("{file}: {error}"));
    }
    let built = harness.build(
        r#"(ns demo.parent (:require [runtara.core :as wf] [control :as control]))
(def config {:name "parent"})
(defn run [data]
  (let [a ^{:max-retries 0} (control/start {:workflowId "wf-a" :runLabel "a" :parentClosePolicy "cancel"
                          :inputs {:data {} :variables {}}})
        b ^{:max-retries 0} (control/start {:workflowId "wf-b" :runLabel "b" :parentClosePolicy "cancel"
                          :inputs {:data {} :variables {}}})
        look ^{:max-retries 0} (control/get {:instanceId (:instanceId a)})
        ended ^{:id "joined"} (wf/wait-for-instances [(:instanceId a)])
        stop ^{:max-retries 0} (control/cancel {:instanceId (:instanceId b) :graceMs 0})]
    {:a (:instanceId a) :b (:instanceId b)
     :seen (get-in look [:instance :status])
     :resolution (:resolution ended)
     :outcome (:outcome stop)}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let first = run(&harness.executor, &built, host.clone(), json!({}));
    assert!(
        matches!(first.exit, InvokeExit::Suspended(_)),
        "{:?}",
        first.exit
    );
    assert_eq!(first.instance_waits.len(), 1);
    let started: Vec<String> = harness
        .children
        .started()
        .iter()
        .map(|start| start.workflow_id.clone())
        .collect();
    assert_eq!(started, ["wf-a", "wf-b"]);

    harness.children.complete("child-1", json!({"ok": true}));
    assert_eq!(
        completed(harness.launch(&built, &host, json!({}))),
        json!({"a": "child-1", "b": "child-2", "seen": "running",
               "resolution": "satisfied", "outcome": "requested"})
    );
    assert_eq!(*harness.children.cancelled.lock().unwrap(), ["child-2"]);
    // Nothing is started or cancelled again when the run is launched again.
    completed(harness.launch(&built, &host, json!({})));
    assert_eq!(harness.children.started().len(), 2);
    assert_eq!(harness.children.cancelled.lock().unwrap().len(), 1);
}

/// `:parallelism` bounds how many children run at once: a child that is
/// still running holds its place, and the items after its group are begun
/// when the group's children have ended.
#[test]
fn no_more_children_run_at_once_than_the_parallelism_allows() {
    let harness = Harness::new();
    harness.publish("nap", "wf-nap", 1, NAP);
    let built = harness.build(
        r#"(ns demo.bounded (:require [runtara.core :as wf] [nap :as nap]))
(def config {:name "bounded"})
(defn run [data]
  ^{:parallelism 2 :id "each"} (mapv (fn [ms] (let [call ^{:max-retries 0} (nap/run {:ms ms})] (:slept call))) (:naps data)))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let naps = json!({"naps": [10, 20, 30, 40]});
    let first = run(&harness.executor, &built, host.clone(), naps.clone());
    assert!(matches!(first.exit, InvokeExit::Suspended(_)));
    assert_eq!(harness.children.started().len(), 2);
    assert_eq!(first.instance_waits.len(), 2);

    // One of the two has ended: the other still holds its place.
    harness.children.complete("child-1", json!({"slept": 10}));
    suspended(harness.launch(&built, &host, naps.clone()));
    assert_eq!(harness.children.started().len(), 2);

    // Both have: the next two are started.
    harness.children.complete("child-2", json!({"slept": 20}));
    suspended(harness.launch(&built, &host, naps.clone()));
    assert_eq!(harness.children.started().len(), 4);
    harness.children.complete("child-3", json!({"slept": 30}));
    harness.children.complete("child-4", json!({"slept": 40}));
    assert_eq!(
        completed(harness.launch(&built, &host, naps)),
        json!([10, 20, 30, 40])
    );
    assert_eq!(harness.children.started().len(), 4);
}

// ---------------------------------------------------------------------------
// What a run keeps of a step that is done
// ---------------------------------------------------------------------------

/// What a run recorded inside a step goes when the step's outcome is
/// recorded: a mapping form leaves one record however many items it had, as
/// the way in use leaves a Split's result alone. A relaunch replays from it.
#[test]
fn a_step_that_is_done_keeps_its_outcome_and_nothing_recorded_inside_it() {
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.rows (:require [runtara.core :as wf] [http :as http]))
(def config {:name "rows"})
(defn run [data]
  ^{:id "each"} (mapv (fn [n] (let [page (http/http-request {:url (str "https://service.test/" n)})
                                    pace (wf/delay 5)]
                                (:status_code page)))
                      (:ns data)))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let input = json!({"ns": (0..20).collect::<Vec<u32>>()});
    let output = completed(harness.launch(&built, &host, input.clone()));
    assert_eq!(output, json!(vec![200; 20]));
    assert_eq!(harness.service.sent(), 20);
    let kept: Vec<String> = host.checkpoints.lock().unwrap().keys().cloned().collect();
    assert_eq!(kept, ["each"], "one record, the mapping form's own");
    // Launched again, the run has its result from that record alone.
    assert_eq!(completed(harness.launch(&built, &host, input)), output);
    assert_eq!(harness.service.sent(), 0);
}

/// More parallel bodies may wait at once than a suspension may name wakes:
/// the run still suspends, on as many as it may name, and the host wakes it
/// for any wait it registered. Twenty children are all started in the one
/// launch.
#[test]
fn twenty_children_are_started_at_once_and_the_run_suspends_on_them() {
    let harness = Harness::new();
    harness.publish("nap", "wf-nap", 1, NAP);
    let built = harness.build(
        r#"(ns demo.twenty (:require [runtara.core :as wf] [nap :as nap]))
(def config {:name "twenty"})
(defn run [data]
  ^{:parallelism 20 :id "each"} (map-indexed (fn [idx ms] (let [call ^{:max-retries 0 :timeout-ms 600000} (nap/run {:ms ms})] (:slept call))) (:naps data)))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let naps = json!({"naps": (0..20).collect::<Vec<u32>>()});
    let first = run(&harness.executor, &built, host.clone(), naps.clone());
    assert!(
        matches!(first.exit, InvokeExit::Suspended(_)),
        "{:?}",
        first.exit
    );
    assert_eq!(harness.children.started().len(), 20);
    assert_eq!(first.instance_waits.len(), 20);

    // The even ones end: the run waits for the rest, and starts none again.
    for n in (1..=20).filter(|n| n % 2 == 1) {
        harness
            .children
            .complete(&format!("child-{n}"), json!({"slept": n - 1}));
    }
    let second = run(&harness.executor, &built, host.clone(), naps.clone());
    assert!(matches!(second.exit, InvokeExit::Suspended(_)));
    assert_eq!(second.instance_waits.len(), 10);
    for n in (1..=20).filter(|n| n % 2 == 0) {
        harness
            .children
            .complete(&format!("child-{n}"), json!({"slept": n - 1}));
    }
    assert_eq!(
        completed(harness.launch(&built, &host, naps)),
        json!((0..20).collect::<Vec<u32>>())
    );
    assert_eq!(harness.children.started().len(), 20);
}

/// A call that says it is not durable is made again when the run is
/// launched again, under the same operation: the host answers it from what
/// it kept of the operation, and says the answer is a replay.
#[test]
fn a_control_call_that_is_not_durable_is_made_again_under_the_same_operation() {
    let harness = Harness::new();
    for extension in ["wasm", "meta.json"] {
        let file = format!("runtara_agent_control.{extension}");
        fs::copy(
            shared_components_dir().join(&file),
            harness.agents.path().join(&file),
        )
        .unwrap_or_else(|error| panic!("{file}: {error}"));
    }
    let built = harness.build(
        r#"(ns demo.sender (:require [runtara.core :as wf] [control :as control]))
(def config {:name "sender"})
(defn run [data]
  (let [child ^{:max-retries 0 :durable false} (control/start {:workflowId "wf-other" :parentClosePolicy "leave_running"
                              :inputs {:data {} :variables {}}})
        hold (wf/delay 8000)]
    {:started (:instanceId child) :replayed (:replayed child)}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    suspended(harness.launch(&built, &host, json!({})));
    assert_eq!(harness.children.started().len(), 1);
    let operations = harness.children.operations.lock().unwrap().clone();
    // Launched again, the run makes the call again, under the operation it
    // made it under before.
    *host.clock_offset_ms.lock().unwrap() = 8_001;
    assert_eq!(
        completed(harness.launch(&built, &host, json!({}))),
        json!({"started": "child-1", "replayed": true})
    );
    assert_eq!(harness.children.started().len(), 1);
    let again = harness.children.operations.lock().unwrap().clone();
    assert_eq!(again.len(), 2);
    assert_eq!(again[0], again[1], "{operations:?}");
}

// ---------------------------------------------------------------------------
// A model's answers, as an OpenAI-compatible provider gives them (the AI
// agent template's test, `ai_agent_template.rs`)
// ---------------------------------------------------------------------------

fn openai_answer(text: &str) -> Value {
    json!({
        "choices": [{"message": {"role": "assistant", "content": text}}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
    })
}

fn openai_tools(calls: &[(&str, &str, Value)]) -> Value {
    let tool_calls: Vec<Value> = calls
        .iter()
        .map(|(id, name, args)| {
            json!({
                "id": id,
                "type": "function",
                "function": {"name": name, "arguments": args.to_string()},
            })
        })
        .collect();
    json!({
        "choices": [{"message": {"role": "assistant", "content": null, "tool_calls": tool_calls}}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
    })
}

// ---------------------------------------------------------------------------
// Durable boundaries, unread failing futures, and effectful `if` truthiness
// (migrated from runtara-lisp-cli/tests/differential_wasm.rs)
// ---------------------------------------------------------------------------

#[test]
fn futures_fail_when_dereferenced_or_unread_and_durable_boundaries_preserve_values() {
    let executor = executor();
    let built = build(
        r#"(ns demo.boundaries
  (:require [runtara.core :as wf]))

(def config {:name "Boundaries" :state {:stage {:type :string} :tags {:type :array}}})

(defn run [data]
  (let [_        ^{:id "save"} (wf/set-state {:stage :shipped :tags #{"b" "a" "c"}})
        st       (wf/get-state)
        nested   (let [_ (wf/log :info "n")] {:z #{3 1 2} :a :kw :l (map inc [1 2]) :v [:x]})
        fut-ok   (future (let [_ ^{:id "in-future"} (wf/log :info "f")] #{1}))
        fut-bad  (future (fail {:category :permanent :code "FUT" :message "bad"}))
        between  (let [_ ^{:id "between"} (wf/log :info "between")] :kw)
        caught   (try (fn [] @fut-bad) (fn [err] (:code err)))
        nontail  (try (fn [] (let [_ (when (:z data) (fail {:category :permanent :code "NT" :message "x"}))] 1))
                      (fn [err] (:code err)))
        t1       (try (fn [] (fail {:category :permanent :code "T1" :message "a"})) (fn [err] (:code err)))
        t2       (try (fn [] (fail {:category :permanent :code "T2" :message "b"})) (fn [err] (:code err)))]
    {:stageIsShipped (= (:stage st) :shipped)
     :stage (:stage st)
     :nestedTypes [(set? (:z nested)) (string? (:a nested)) (vector? (:l nested)) (string? (first (:v nested)))]
     :futures [(set? @fut-ok) (string? between) caught nontail]
     :tries [t1 t2]}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let output = completed(launch(&executor, &built, host, json!({"z": 1})));
    assert_eq!(output["stageIsShipped"], json!(true), "{output}");
    assert_eq!(output["stage"], json!("shipped"));
    assert_eq!(output["nestedTypes"], json!([true, true, true, true]));
    assert_eq!(output["futures"], json!([true, true, "FUT", "NT"]));
    assert_eq!(output["tries"], json!(["T1", "T2"]));

    // A future's failure that nothing reads fails its `let` when the `let` ends.
    let unread = build(
        r#"(ns demo.unread
  (:require [runtara.core :as wf]))

(def config {:name "Unread"})

(defn run [data]
  (let [_unread (future (fail {:category :permanent :code "UNREAD" :message "never read"}))
        done    ^{:id "done"} (wf/log :info "done")]
    {:done true}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    match launch(&executor, &unread, host, json!({})) {
        InvokeExit::Failed(error) => assert_eq!(error.code, "UNREAD", "{error:?}"),
        other => panic!("an unread future's failure fails the run: {other:?}"),
    }
}

#[test]
fn effectful_if_truthiness_treats_only_false_and_nil_as_falsy() {
    let harness = Harness::new();
    let src = r#"(ns demo.truthiness
  (:require [runtara.core :as wf]
            [testkit :as testkit]))

(def config
  {:name "Truthiness"})

(defn run [data]
  (let [chosen (if (:flag data)
                 ^{:id "t-branch"} (testkit/return-input-string {:value (str "truthy:" (:msg data))})
                 ^{:id "f-branch"} (testkit/return-input-string {:value (str "falsy:" (:msg data))}))
        final  ^{:id "wrap"} (testkit/return-input-string {:value (str "wrapped:" chosen)})]
    {:chosen chosen :final final}))"#;

    let built = harness.build(src);
    assert!(built.compiled.build_dir.join("description.json").exists());
    assert!(!built.compiled.build_dir.join("manifest.json").exists());

    for (flag, msg, prefix) in [
        (json!(true), "hi", "truthy"),
        (json!(0), "zero", "truthy"),
        (json!(""), "empty", "truthy"),
        (json!([]), "vec", "truthy"),
        (json!(false), "no", "falsy"),
        (json!(null), "nil", "falsy"),
    ] {
        let host = Arc::new(CheckpointingRuntimeHost::new());
        let output = completed(harness.launch(&built, &host, json!({"flag": flag, "msg": msg})));
        let expected_chosen = format!("{prefix}:{msg}");
        assert_eq!(
            output,
            json!({
                "chosen": expected_chosen,
                "final": format!("wrapped:{prefix}:{msg}"),
            }),
            "flag={flag}"
        );
    }
}

#[test]
fn wait_descriptor_preserves_context_order_and_on_timeout_fallback() {
    let harness = Harness::new();

    // 1. Plain wait (no :on-wait) with :context and :on-timeout preserves fact order and fallback hint.
    let plain = harness.build(
        r#"(ns demo.wait-plain (:require [runtara.core :as wf]))
(def config {:name "wait-plain"})
(defn run [_]
  ^{:on-timeout (fn [] {:decision "auto"})} (wf/wait-for-signal
    {:timeout-ms 1000
     :action {:key "review" :context {:z 1 :a 2 :m 3}}}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    suspended(harness.launch(&plain, &host, json!({})));
    {
        let requests = host.input_descriptors.lock().unwrap();
        let [descriptor] = requests.as_slice() else {
            panic!("expected one descriptor, got {}", requests.len());
        };
        let descriptor: Value = serde_json::from_slice(descriptor).expect("descriptor JSON");
        assert_eq!(descriptor["context_order"], json!(["z", "a", "m"]));
        assert_eq!(descriptor["on_timeout"], json!("fallback"));
    }
    // Verify the wait still expires at deadline and evaluates :on-timeout fallback.
    *host.clock_offset_ms.lock().unwrap() = 1_001;
    assert_eq!(
        completed(harness.launch(&plain, &host, json!({}))),
        json!({"decision": "auto"})
    );

    // 2. Wait with :on-wait and explicit :context-order override (as keywords).
    let with_override = harness.build(
        r#"(ns demo.wait-override (:require [runtara.core :as wf] [http :as http]))
(def config {:name "wait-override"})
(defn run [_]
  ^{:on-wait (fn [request]
                (http/http-request {:url "https://service.test/tell" :method "POST"
                                    :body {:decision (:decisionId request)}}))
     :on-timeout {:decision "fallback"}} (wf/wait-for-signal
    {:timeout-ms 1000
     :action {:key "review"
              :context {:z 1 :a 2 :m 3}
              :context-order [:m :z]}}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    suspended(harness.launch(&with_override, &host, json!({})));
    {
        let requests = host.input_descriptors.lock().unwrap();
        let [descriptor] = requests.as_slice() else {
            panic!("expected one descriptor, got {}", requests.len());
        };
        let descriptor: Value = serde_json::from_slice(descriptor).expect("descriptor JSON");
        assert_eq!(descriptor["context_order"], json!(["m", "z"]));
        assert_eq!(descriptor["on_timeout"], json!("fallback"));
    }
    *host.clock_offset_ms.lock().unwrap() = 1_001;
    assert_eq!(
        completed(harness.launch(&with_override, &host, json!({}))),
        json!({"decision": "fallback"})
    );

    // 3. Wait without :on-timeout emits "fail" and still preserves auto-extracted context_order.
    let no_timeout_handler = harness.build(
        r#"(ns demo.wait-fail (:require [runtara.core :as wf]))
(def config {:name "wait-fail"})
(defn run [_]
  (wf/wait-for-signal
    {:timeout-ms 1000
     :action {:key "review" :context {:z 1 :a 2 :m 3}}}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    suspended(harness.launch(&no_timeout_handler, &host, json!({})));
    let requests = host.input_descriptors.lock().unwrap();
    let [descriptor] = requests.as_slice() else {
        panic!("expected one descriptor, got {}", requests.len());
    };
    let descriptor: Value = serde_json::from_slice(descriptor).expect("descriptor JSON");
    assert_eq!(descriptor["context_order"], json!(["z", "a", "m"]));
    assert_eq!(descriptor["on_timeout"], json!("fail"));
}

// ---------------------------------------------------------------------------
// Step input capture (`step_debug_start.inputs`)
// ---------------------------------------------------------------------------

#[test]
fn step_debug_start_captures_inputs_and_connection_id() {
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.step-inputs (:require [runtara.core :as wf] [http :as http]))
(def config {:name "step-inputs"})
(defn run [data]
  (let [page ^{:id "post-order" :connection "http:prod"} (http/http-request
               {:url "https://service.test/orders" :method "POST" :body {:order (:id data)}})]
    {:status (:status_code page)}))"#,
    );
    let description = description_of(&built);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let output = completed(harness.launch(&built, &host, json!({"id": "ord-42"})));
    assert_eq!(output, json!({"status": 200}));

    let reported = reported(&host, &description);
    assert_paired(&reported);

    let starts = events_of(&host, "step_debug_start");
    let step = starts
        .iter()
        .find(|e| e["step_id"] == "post-order")
        .expect("step_debug_start for post-order");
    assert_eq!(
        step["inputs"],
        json!({
            "url": "https://service.test/orders",
            "method": "POST",
            "body": {"order": "ord-42"},
            "connectionId": "http:prod",
        })
    );
    assert!(step["inputs"].get("_connection").is_none());
}

#[test]
fn step_debug_start_flushes_on_arg_eval_error_before_effect() {
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.arg-error (:require [http :as http]))
(def config {:name "arg-error"})
(defn run [data]
  ^{:id "bad-arg"} (http/http-request
    {:url (str "https://service.test/" (/ 1 (:by data)))}))"#,
    );
    let description = description_of(&built);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let _ = failed(harness.launch(&built, &host, json!({"by": 0})));

    let events = reported(&host, &description);
    assert_paired(&events);
    assert_eq!(
        events,
        [
            ("start", "bad-arg".to_string(), None),
            ("end", "bad-arg".to_string(), None),
        ]
    );

    let starts = events_of(&host, "step_debug_start");
    assert_eq!(starts.len(), 1);
    assert!(
        starts[0].get("inputs").is_none() || starts[0]["inputs"].is_null(),
        "arg-eval error should flush step_debug_start with no inputs: {}",
        starts[0]
    );
    let ends = events_of(&host, "step_debug_end");
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0]["outputs"]["_error"], true);

    // A nested step evaluated while computing an outer step's arguments
    // flushes the pending parent start first so parent start precedes child start.
    let nested = harness.build(
        r#"(ns demo.nested-arg (:require [http :as http]))
(def config {:name "nested-arg"})
(defn run [_]
  ^{:id "outer"} (http/http-request
    {:url (str "https://service.test/outer/"
               (:status_code ^{:id "inner"} (http/http-request {:url "https://service.test/inner"})))}))"#,
    );
    let nested_desc = description_of(&nested);
    let nested_host = Arc::new(CheckpointingRuntimeHost::new());
    let out = completed(harness.launch(&nested, &nested_host, json!({})));
    assert_eq!(out["status_code"], 200);
    let nested_reported = reported(&nested_host, &nested_desc);
    assert_paired(&nested_reported);
    assert_eq!(
        nested_reported,
        [
            ("start", "outer".to_string(), None),
            ("start", "inner".to_string(), Some("outer~0".to_string())),
            ("end", "inner".to_string(), Some("outer~0".to_string())),
            ("end", "outer".to_string(), None),
        ]
    );
    let nested_starts = events_of(&nested_host, "step_debug_start");
    assert_eq!(nested_starts[0]["step_id"], "outer");
    assert!(nested_starts[0].get("inputs").is_none());
    assert_eq!(nested_starts[1]["step_id"], "inner");
    assert_eq!(
        nested_starts[1]["inputs"],
        json!({"url": "https://service.test/inner"})
    );
}

#[test]
fn step_debug_start_captures_per_iteration_and_wave_inputs() {
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.nested-loops (:require [http :as http]))
(def config {:name "nested-loops"})
(defn run [data]
  (let [rows ^{:id "rows"} (mapv (fn [row]
                                   (loop [i 0 acc []]
                                     (if (< i (:count row))
                                       (let [resp ^{:id "fetch"} (http/http-request
                                                    {:url (str "https://service.test/" (:name row) "/" i)})]
                                         (recur (inc i) (conj acc (:status_code resp))))
                                       acc)))
                                 (:rows data))
        wave ^{:parallelism 2 :id "wave"} (pmap (fn [item]
                                                  ^{:id "branch"} (http/http-request
                                                    {:url (str "https://service.test/wave/" item)}))
                                                (:items data))
        retried ^{:id "flaky" :max-retries 2 :retry-delay-ms 5} (http/http-request {:url "https://service.test/flaky"})]
    {:rows rows :waveCount (count wave) :retried (:status_code retried)}))"#,
    );
    let description = description_of(&built);
    harness
        .service
        .answer_with(&[200, 200, 200, 200, 200, 503, 200]);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let output = completed(harness.launch(
        &built,
        &host,
        json!({
            "rows": [{"name": "a", "count": 2}, {"name": "b", "count": 1}],
            "items": [10, 20],
        }),
    ));
    assert_eq!(
        output,
        json!({"rows": [[200, 200], [200]], "waveCount": 2, "retried": 200})
    );

    let reported = reported(&host, &description);
    assert_paired(&reported);

    let starts = events_of(&host, "step_debug_start");
    let fetch_inputs: Vec<(Option<&str>, &str)> = starts
        .iter()
        .filter(|e| e["step_id"] == "fetch")
        .map(|e| {
            (
                e["scope_id"].as_str(),
                e["inputs"]["url"].as_str().expect("fetch inputs.url"),
            )
        })
        .collect();
    assert_eq!(
        fetch_inputs,
        [
            (Some("rows~0.while~0"), "https://service.test/a/0"),
            (Some("rows~0.while~1"), "https://service.test/a/1"),
            (Some("rows~1.while~0"), "https://service.test/b/0"),
        ]
    );

    let mut branch_inputs: Vec<(Option<&str>, &str)> = starts
        .iter()
        .filter(|e| e["step_id"] == "branch")
        .map(|e| {
            (
                e["scope_id"].as_str(),
                e["inputs"]["url"].as_str().expect("branch inputs.url"),
            )
        })
        .collect();
    branch_inputs.sort();
    assert_eq!(
        branch_inputs,
        [
            (Some("wave~0"), "https://service.test/wave/10"),
            (Some("wave~1"), "https://service.test/wave/20"),
        ]
    );

    let flaky_starts: Vec<&Value> = starts.iter().filter(|e| e["step_id"] == "flaky").collect();
    assert_eq!(flaky_starts.len(), 1);
    assert_eq!(
        flaky_starts[0]["inputs"]["url"],
        "https://service.test/flaky"
    );
}

#[test]
fn step_debug_start_enforces_step_input_size_caps() {
    let harness = Harness::new();

    // 1. Per-string 4 KiB cap preserves scalar fields and UTF-8 preview.
    let per_string = harness.build(
        r#"(ns demo.cap-string (:require [http :as http]))
(def config {:name "cap-string"})
(defn run [data]
  ^{:id "capped-str" :connection "openai:prod"} (http/http-request
    {:url "https://service.test/ai"
     :method "POST"
     :body {:model "gpt-4o"
            :prompt (:prompt data)
            :blob (:blob data)}}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let prompt = "🦀".repeat(1200); // 4800 UTF-8 bytes > 4 KiB
    let blob = "B".repeat(10_000);
    completed(harness.launch(&per_string, &host, json!({"prompt": prompt, "blob": blob})));
    let starts = events_of(&host, "step_debug_start");
    let step = starts
        .iter()
        .find(|e| e["step_id"] == "capped-str")
        .expect("capped-str start");
    assert_eq!(step["inputs"]["connectionId"], "openai:prod");
    assert_eq!(step["inputs"]["url"], "https://service.test/ai");
    assert_eq!(step["inputs"]["method"], "POST");
    assert_eq!(step["inputs"]["body"]["model"], "gpt-4o");
    assert_eq!(step["inputs"]["body"]["prompt"]["_truncated"], true);
    assert_eq!(step["inputs"]["body"]["prompt"]["originalBytes"], 4800);
    assert_eq!(
        step["inputs"]["body"]["prompt"]["preview"],
        "🦀".repeat(256)
    );
    assert_eq!(step["inputs"]["body"]["blob"]["_truncated"], true);
    assert_eq!(step["inputs"]["body"]["blob"]["originalBytes"], 10_000);
    assert_eq!(step["inputs"]["body"]["blob"]["preview"], "B".repeat(256));
    assert!(serde_json::to_vec(&step["inputs"]).unwrap().len() <= 32 * 1024);

    // 2. Total 32 KiB cap emits compact summary with keys and connectionId.
    let total_cap = harness.build(
        r#"(ns demo.cap-total (:require [http :as http]))
(def config {:name "cap-total"})
(defn run [data]
  ^{:id "capped-total" :connection "http:big"} (http/http-request
    {:url "https://service.test/big"
     :method "POST"
     :body {:f00 (:s data) :f01 (:s data) :f02 (:s data) :f03 (:s data)
            :f04 (:s data) :f05 (:s data) :f06 (:s data) :f07 (:s data)
            :f08 (:s data) :f09 (:s data) :f10 (:s data) :f11 (:s data)}}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let chunk = "x".repeat(3_000); // Under 4 KiB individually, > 32 KiB across 12 fields.
    completed(harness.launch(&total_cap, &host, json!({"s": chunk})));
    let starts = events_of(&host, "step_debug_start");
    let step = starts
        .iter()
        .find(|e| e["step_id"] == "capped-total")
        .expect("capped-total start");
    assert_eq!(step["inputs"]["_truncated"], true);
    assert!(step["inputs"]["originalBytes"].as_u64().unwrap() > 32 * 1024);
    assert_eq!(step["inputs"]["connectionId"], "http:big");
    let keys = step["inputs"]["keys"].as_array().expect("keys array");
    assert!(keys.contains(&json!("body")));
    assert!(keys.contains(&json!("url")));
    assert!(keys.contains(&json!("connectionId")));
    assert!(serde_json::to_vec(&step["inputs"]).unwrap().len() <= 32 * 1024);
}

#[test]
fn event_horizon_capture_pair_overwrites_across_suspensions_and_resumes() {
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.event-horizon (:require [runtara.core :as wf] [http :as http]))
(def config {:name "event-horizon"})
(defn run [data]
  (let [first ^{:id "first" :max-retries 0} (http/http-request {:url "https://service.test/1"})
        _ ^{:id "pause-1"} (wf/delay 5000)
        second ^{:id "second" :max-retries 0} (http/http-request {:url "https://service.test/2"})
        _ ^{:id "pause-2"} (wf/delay 5000)
        third ^{:id "third" :max-retries 0} (http/http-request {:url "https://service.test/3"})]
    {:statuses [(:status_code first) (:status_code second) (:status_code third)]}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());

    // First launch: runs `first`, suspends at `pause-1`, writes `_c`.
    suspended(harness.launch(&built, &host, json!({})));
    assert_eq!(harness.service.sent(), 1);
    let first_capture = host
        .checkpoints
        .lock()
        .unwrap()
        .get("_c")
        .cloned()
        .expect("first suspension must persist `_c` capture pair");

    // Second launch after first delay: restores from `_c`, runs `second`,
    // suspends at `pause-2`, and overwrites `_c` with a newer capture pair.
    *host.clock_offset_ms.lock().unwrap() = 5_001;
    suspended(harness.launch(&built, &host, json!({})));
    assert_eq!(harness.service.sent(), 1);
    let second_capture = host
        .checkpoints
        .lock()
        .unwrap()
        .get("_c")
        .cloned()
        .expect("second suspension must persist `_c` capture pair");
    assert_ne!(
        first_capture, second_capture,
        "subsequent suspension must overwrite `_c` with the newer pair"
    );

    // Third launch after second delay: restores from updated `_c`, runs only `third`.
    *host.clock_offset_ms.lock().unwrap() = 10_002;
    assert_eq!(
        completed(harness.launch(&built, &host, json!({}))),
        json!({"statuses": [200, 200, 200]})
    );
    assert_eq!(harness.service.sent(), 1);
}

#[test]
fn event_horizon_capture_write_failure_is_best_effort_and_falls_back_to_replay() {
    let harness = Harness::new();
    let built = harness.build(
        r#"(ns demo.capture-drop (:require [runtara.core :as wf] [http :as http]))
(def config {:name "capture-drop"})
(defn run [data]
  (let [first ^{:id "first" :max-retries 0} (http/http-request {:url "https://service.test/1"})
        _ ^{:id "pause"} (wf/delay 5000)
        second ^{:id "second" :max-retries 0} (http/http-request {:url "https://service.test/2"})]
    {:statuses [(:status_code first) (:status_code second)]}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    host.fail_capture_writes
        .store(true, std::sync::atomic::Ordering::Relaxed);

    // Even when `put_pair` fails (e.g. TooLarge), the run does not fault; it
    // drops `_c` best-effort and suspends cleanly.
    suspended(harness.launch(&built, &host, json!({})));
    assert_eq!(harness.service.sent(), 1);
    assert!(
        !host.checkpoints.lock().unwrap().contains_key("_c"),
        "failed capture write must not be stored"
    );

    // On wake, with no `_c`, the run replays from `pc = 0` using recorded step
    // results and completes without repeating `first`.
    *host.clock_offset_ms.lock().unwrap() = 5_001;
    assert_eq!(
        completed(harness.launch(&built, &host, json!({}))),
        json!({"statuses": [200, 200]})
    );
    assert_eq!(harness.service.sent(), 1);
}

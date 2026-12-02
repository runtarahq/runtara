//! A workflow compiled by the Runtara Lisp compiler, run by the host: the
//! boundary between the two, end to end. The module is a plain core module;
//! an agent call is an import the host answers by calling the agent's
//! component; a delay suspends the run, and a relaunch over the same
//! checkpoints resumes it.
//!
//! Needs the staged components (`scripts/build-agent-components.sh`), which
//! include Runtara's runtime module.
use super::*;
use runtara_component_host::InstanceWaitHost;
use runtara_component_host::dispatcher::AgentEnded;
use runtara_component_host::instance_wait_host::{
    InstanceWaitAuthority, InstanceWaitError, InstanceWaitMode, InstanceWaitOutcome,
    InstanceWaitPoll, InstanceWaitRequest, InstanceWaitResolution, InstanceWaitStatus,
};
use runtara_component_host::lisp_effects::{AgentCall, AgentCalls};
use runtara_component_host::lisp_module::is_lisp_module;
use runtara_component_host::{
    ComponentDispatcherService, EngineConfig, InvokeExit, WorkflowExecutor, WorkflowRunSpec,
};
use runtara_dsl::agent_meta::AgentCatalog;
use runtara_workflows::lisp_module::{RUNTIME_MODULE_FILE, compile_lisp_module};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Runtara's runtime module: among the staged components, or where Cargo
/// leaves it.
fn runtime_module(components: &Path) -> Vec<u8> {
    let built = workspace_root()
        .join("target/wasm32-unknown-unknown/lisp-module")
        .join(RUNTIME_MODULE_FILE);
    [components.join(RUNTIME_MODULE_FILE), built]
        .iter()
        .find_map(|path| fs::read(path).ok())
        .unwrap_or_else(|| {
            panic!(
                "{RUNTIME_MODULE_FILE} is not built: run scripts/build-agent-components.sh, or \
                 cargo build -p runtara-lisp-module --target wasm32-unknown-unknown --profile lisp-module"
            )
        })
}

/// The host's agents, counting the calls made of them.
struct Counting {
    agents: Arc<ComponentDispatcherService>,
    calls: AtomicUsize,
    /// How many calls from now fail, and whether another attempt may fix
    /// the failure.
    failing: Mutex<(usize, bool)>,
    /// What stands in for the agents an AI agent needs.
    scripted: Scripted,
}

/// What a test's model says in one turn.
enum ModelSays {
    /// Its answer: the turn that ends the agent.
    Answer(Value),
    /// The tools it asks for, each by name with its arguments.
    Tools(Vec<(&'static str, Value)>),
}

/// One call of an agent a test stands in for.
#[derive(Debug, Clone)]
struct Asked {
    capability: String,
    input: Value,
    connection: Option<String>,
    timeout: Duration,
}

/// Stand-ins for the agents an AI agent calls that need a service outside
/// the test: the model (`ai-tools`), a memory (`object-model`) and an MCP
/// server (`mcp`). Each keeps what it was asked.
#[derive(Default)]
struct Scripted {
    /// What the model says, a turn at a time.
    turns: Mutex<std::collections::VecDeque<ModelSays>>,
    /// Every call made of a stand-in, in order.
    asked: Mutex<Vec<Asked>>,
    /// The conversations the memory keeps, by id.
    conversations: Mutex<HashMap<String, Vec<Value>>>,
}

fn said(role: &str, text: &str) -> Value {
    json!({"role": role, "content": [{"type": "text", "text": text}]})
}

impl Scripted {
    fn script(&self, turns: Vec<ModelSays>) {
        *self.turns.lock().unwrap() = turns.into();
    }

    /// The calls made of `capability`, in order.
    fn asked(&self, capability: &str) -> Vec<Asked> {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .filter(|asked| asked.capability == capability)
            .cloned()
            .collect()
    }

    /// One turn, as the `ai-tools` agent's `chat-turn` keeps a conversation:
    /// what the tools answered and the model's own message are added to it.
    fn turn(&self, input: &Value) -> Result<Value, String> {
        let says = self
            .turns
            .lock()
            .unwrap()
            .pop_front()
            .ok_or("the test's model was asked for a turn it has no answer for")?;
        let list = |key: &str| input[key].as_array().cloned().unwrap_or_default();
        let mut history = list("chat_history");
        for answered in list("pending_tool_results") {
            history.push(json!({"role": "user", "content": [{
                "type": "toolresult",
                "id": answered["tool_call_id"],
                "content": [{"type": "text", "text": answered["content"].to_string()}],
            }]}));
        }
        let iterations = input["iterations"].as_u64().unwrap_or(0) + 1;
        if iterations == 1 {
            history.push(said(
                "user",
                input["user_prompt"].as_str().unwrap_or_default(),
            ));
        }
        let mut log = list("tool_call_log");
        Ok(match says {
            ModelSays::Answer(response) => {
                history.push(said("assistant", &response.to_string()));
                json!({
                    "action": "complete",
                    "chat_history": history,
                    "iterations": iterations,
                    "tool_call_log": log,
                    "response": response,
                })
            }
            ModelSays::Tools(tools) => {
                let offered = list("tools");
                let calls: Vec<Value> = tools
                    .iter()
                    .enumerate()
                    .map(|(index, (name, arguments))| {
                        log.push(json!({"tool_name": name, "arguments": arguments}));
                        json!({
                            "tool_call_id": format!("call-{iterations}-{index}"),
                            "name": name,
                            "tool_index": offered
                                .iter()
                                .position(|tool| tool["name"] == *name)
                                .unwrap_or(offered.len()),
                            "arguments": arguments,
                        })
                    })
                    .collect();
                history.push(json!({"role": "assistant", "content": calls
                    .iter()
                    .map(|call| json!({"type": "toolcall", "id": call["tool_call_id"]}))
                    .collect::<Vec<_>>()}));
                json!({
                    "action": "tools",
                    "chat_history": history,
                    "iterations": iterations,
                    "tool_call_log": log,
                    "tool_calls": calls,
                })
            }
        })
    }

    /// The answer of a stand-in to `call`, when it is a call of one.
    fn answer(&self, call: &AgentCall<'_>) -> Option<Result<Value, String>> {
        let input = &call.input;
        let answer = match (call.agent, call.capability) {
            ("ai-tools", "chat-turn") => self.turn(input),
            // The oldest messages over the limit become one.
            ("ai-tools", "summarize-memory") => {
                let mut state = input["state"].clone();
                let history = state["chat_history"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let max = input["max_messages"].as_u64().unwrap_or(0) as usize;
                if history.len() > max {
                    let mut kept = vec![said("user", "[Previous conversation summary]: short")];
                    kept.extend_from_slice(&history[history.len() - max..]);
                    state["chat_history"] = json!(kept);
                }
                Ok(json!({"state": state}))
            }
            ("object-model", "load-memory") => {
                let id = input["conversation_id"].as_str().unwrap_or_default();
                let kept = self.conversations.lock().unwrap().get(id).cloned();
                Ok(json!({"messages": kept.unwrap_or_default()}))
            }
            ("object-model", "save-memory") => {
                let id = input["conversation_id"].as_str().unwrap_or_default();
                let messages = input["messages"].as_array().cloned().unwrap_or_default();
                self.conversations
                    .lock()
                    .unwrap()
                    .insert(id.to_string(), messages);
                Ok(json!({"success": true}))
            }
            ("mcp", "mcp-tool-search") => Ok(json!({"tools": [{"name": "list_orders"}]})),
            ("mcp", "mcp-tool-invoke") => Ok(json!({"result": {"orders": 2}})),
            _ => return None,
        };
        self.asked.lock().unwrap().push(Asked {
            capability: call.capability.to_string(),
            input: input.clone(),
            connection: call.connection.clone(),
            timeout: call.timeout,
        });
        Some(answer)
    }
}

#[async_trait::async_trait]
impl AgentCalls for Counting {
    fn has_agent(&self, agent: &str) -> bool {
        self.agents.has_agent(agent)
    }

    async fn call(&self, call: AgentCall<'_>) -> Result<AgentEnded, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        {
            let mut failing = self.failing.lock().unwrap();
            if failing.0 > 0 {
                failing.0 -= 1;
                let transient = failing.1;
                return Ok(AgentEnded::Failed(runtara_component_host::ErrorInfo {
                    code: "FLAKY".into(),
                    message: "the test made this call fail".into(),
                    category: if transient { "transient" } else { "permanent" }.into(),
                    severity: "error".into(),
                    retryable: transient,
                    retry_after_ms: None,
                    attributes: None,
                    details: None,
                }));
            }
        }
        match self.scripted.answer(&call) {
            Some(Ok(answer)) => Ok(AgentEnded::Completed(answer.to_string().into_bytes())),
            Some(Err(reason)) => Ok(AgentEnded::Failed(runtara_component_host::ErrorInfo {
                code: "TEST_MODEL".into(),
                message: reason,
                category: "permanent".into(),
                severity: "error".into(),
                retryable: false,
                retry_after_ms: None,
                attributes: None,
                details: None,
            })),
            None => AgentCalls::call(self.agents.as_ref(), call).await,
        }
    }
}

/// The runs a workflow waits on, as a test says they ended: a wait is open
/// until every run it names has, or any of them under `:mode :any`.
#[derive(Default)]
struct OtherRuns {
    ended: Mutex<Vec<InstanceWaitOutcome>>,
    waits: Mutex<HashMap<String, InstanceWaitRequest>>,
}

impl OtherRuns {
    fn end(&self, instance_id: &str, output: Value) {
        self.ended.lock().unwrap().push(InstanceWaitOutcome {
            instance_id: instance_id.to_string(),
            status: InstanceWaitStatus::Completed,
            finished_at_ms: Some(1),
            output: Some(output.to_string().into_bytes()),
            output_bytes: None,
            output_omitted: false,
            error: None,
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
        InstanceWaitPoll {
            mode: request.mode,
            resolution: settled.then_some(InstanceWaitResolution::Satisfied),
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
        Ok(self.read(&request.expect("a wait is registered before it is polled")))
    }
}

struct Harness {
    other_runs: Arc<OtherRuns>,
    runtime: tokio::runtime::Runtime,
    executor: WorkflowExecutor,
    agents: Arc<Counting>,
    catalog: Arc<AgentCatalog>,
    runtime_module: Vec<u8>,
}

impl Harness {
    fn new() -> Self {
        let components = shared_components_dir();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let engine = runtara_component_host::build_engine(&EngineConfig {
            cache_dir: None,
            ..Default::default()
        })
        .unwrap();
        let dispatcher = Arc::new(
            runtime
                .block_on(ComponentDispatcherService::from_dir(&components))
                .expect("the staged agents load"),
        );
        let executor = WorkflowExecutor::new(engine).expect("the executor builds");
        executor
            .set_run_state_host(Arc::new(
                runtara_component_host::run_state_host::EphemeralRunStateHost::new(
                    Default::default(),
                ),
            ))
            .expect("the run state host is set once");
        let other_runs = Arc::new(OtherRuns::default());
        executor
            .set_instance_wait_host(other_runs.clone())
            .expect("the wait host is set once");
        Self {
            other_runs,
            executor,
            catalog: dispatcher.catalog(),
            agents: Arc::new(Counting {
                agents: dispatcher,
                calls: AtomicUsize::new(0),
                failing: Mutex::new((0, true)),
                scripted: Scripted::default(),
            }),
            runtime_module: runtime_module(&components),
            runtime,
        }
    }

    fn compile(&self, source: &str) -> Vec<u8> {
        self.compile_with(source, &HashMap::new())
    }

    /// [`Self::compile`], with the source of each workflow `source` may run.
    fn compile_with(&self, source: &str, children: &HashMap<String, String>) -> Vec<u8> {
        compile_lisp_module(source, children, &self.catalog, &self.runtime_module)
            .unwrap_or_else(|error| panic!("{error}\n{source}"))
            .module
    }

    /// Why `source` does not compile.
    fn refused(&self, source: &str) -> String {
        match compile_lisp_module(source, &HashMap::new(), &self.catalog, &self.runtime_module) {
            Ok(_) => panic!("compiled:\n{source}"),
            Err(error) => error.to_string(),
        }
    }

    /// The calls made so far of everything but the stand-ins.
    fn model_turns(&self) -> usize {
        self.agents.scripted.asked("chat-turn").len()
    }

    fn launch(
        &self,
        module: &[u8],
        host: Arc<CheckpointingRuntimeHost>,
        input: Value,
    ) -> InvokeExit {
        self.run(module, host, input).exit
    }

    /// One launch, with what the executor reports beside how it ended.
    fn run(
        &self,
        module: &[u8],
        host: Arc<CheckpointingRuntimeHost>,
        input: Value,
    ) -> runtara_component_host::InvokeRunResult {
        let prepared = self
            .executor
            .prepare_lisp_module(module)
            .expect("the module prepares");
        self.runtime.block_on(self.executor.execute_lisp_module(
            &prepared,
            self.agents.clone(),
            WorkflowRunSpec {
                trusted_instance: Some("lisp-module-run".into()),
                trusted_tenant: Some("lisp-module".into()),
                env: HashMap::new(),
                stderr: None,
                timeout: Duration::from_secs(30),
                cancel: None,
                limits: Default::default(),
                runtime: Some(host),
            },
            input.to_string().into_bytes(),
        ))
    }
}

fn completed(exit: InvokeExit) -> Value {
    match exit {
        InvokeExit::Completed(bytes) => serde_json::from_slice(&bytes).expect("output is JSON"),
        other => panic!("the run did not complete: {other:?}"),
    }
}

#[test]
fn a_compiled_module_calls_an_agent_through_a_plain_import() {
    let harness = Harness::new();
    let module = harness.compile(
        r#"(ns demo.call (:require [testkit :as tk]))
(def config {:name "call"})
(defn run [data]
  (let [echo (tk/return-input {:value (:x data)})]
    {:echo echo :twice (* 2 (:n data))}))"#,
    );
    assert!(is_lisp_module(&module));
    assert!(wasmparser::Parser::is_core_wasm(&module));

    let host = Arc::new(CheckpointingRuntimeHost::new());
    let output = completed(harness.launch(
        &module,
        host.clone(),
        json!({"data": {"x": "hello", "n": 21}, "variables": {}}),
    ));
    let direct = harness
        .runtime
        .block_on(harness.agents.agents.invoke_agent(
            &runtara_component_host::TestCapabilityRequest {
                tenant_id: "lisp-module".into(),
                agent_id: "testkit".into(),
                capability_id: "return-input".into(),
                input: json!({"value": "hello"}),
                connection: None,
            },
            Duration::from_secs(30),
        ))
        .unwrap()
        .ended;
    let AgentEnded::Completed(direct) = direct else {
        panic!("{direct:?}")
    };
    let direct: Value = serde_json::from_slice(&direct).unwrap();
    assert_eq!(output, json!({"echo": direct, "twice": 42}));
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn a_delay_suspends_the_run_and_a_relaunch_resumes_it_without_calling_again() {
    let harness = Harness::new();
    let module = harness.compile(
        r#"(ns demo.park (:require [runtara.core :as wf] [testkit :as tk]))
(def config {:name "park"})
(defn run [data]
  (let [before (tk/return-input {:value "before"})
        _ (wf/delay 3600000 {:id "pause"})
        after (tk/return-input {:value "after"})]
    {:before before :after after}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let input = json!({"data": {}, "variables": {}});

    // The first launch calls one agent and parks on the delay.
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let due = match harness.launch(&module, host.clone(), input.clone()) {
        InvokeExit::Suspended(wakes) => match wakes.as_slice() {
            [runtara_component_host::lifecycle::WorkflowWake::At(due)] => *due,
            other => panic!("{other:?}"),
        },
        other => panic!("the run did not park: {other:?}"),
    };
    assert!(
        due >= started + 3_600_000 && due < started + 3_700_000,
        "{due}"
    );
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 1);

    // Launched again before the delay is due, it parks again until the same
    // moment, and calls nothing.
    match harness.launch(&module, host.clone(), input.clone()) {
        InvokeExit::Suspended(wakes) => assert_eq!(
            wakes,
            [runtara_component_host::lifecycle::WorkflowWake::At(due)]
        ),
        other => panic!("{other:?}"),
    }
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 1);

    // Launched when it is due, it goes on: the first call is not made again.
    *host.clock_offset_ms.lock().unwrap() = 3_600_001;
    let output = completed(harness.launch(&module, host.clone(), input));
    assert!(
        !output["before"].is_null() && !output["after"].is_null(),
        "{output}"
    );
    assert_ne!(output["before"], output["after"]);
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 2);
}

fn input(data: Value) -> Value {
    json!({"data": data, "variables": {}})
}

#[test]
fn a_log_line_is_an_event_of_the_run_and_a_failure_is_the_run_s_error() {
    let harness = Harness::new();
    let module = harness.compile(
        r#"(ns demo.log (:require [runtara.core :as wf]))
(def config {:name "log"})
(defn run [data]
  (let [_ (wf/log :warning (str "saw " (:n data)) {:id "note" :context {:n (:n data)}})]
    (if (> (:n data) 1)
      (fail {:code "TOO_MANY" :message "more than one" :category "permanent"})
      {:ok true})))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    assert_eq!(
        completed(harness.launch(&module, host.clone(), input(json!({"n": 1})))),
        json!({"ok": true})
    );
    let events = host.custom_events.lock().unwrap().clone();
    let logs: Vec<Value> = events
        .iter()
        .filter(|(kind, _)| kind == "workflow_log")
        .map(|(_, payload)| serde_json::from_slice(payload).unwrap())
        .collect();
    assert_eq!(logs.len(), 1, "{events:?}");
    assert_eq!(logs[0]["level"], "warn");
    assert_eq!(logs[0]["message"], "saw 1");
    assert_eq!(logs[0]["step_id"], "note");
    assert_eq!(logs[0]["context"], json!({"n": 1}));

    let host = Arc::new(CheckpointingRuntimeHost::new());
    match harness.launch(&module, host, input(json!({"n": 2}))) {
        InvokeExit::Failed(error) => {
            assert_eq!(error.code, "TOO_MANY");
            assert_eq!(error.message, "more than one");
            assert_eq!(error.category, "permanent");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn recorded_values_are_the_same_on_a_relaunch() {
    let harness = Harness::new();
    let module = harness.compile(
        r#"(ns demo.journal (:require [runtara.core :as wf]))
(def config {:name "journal"})
(defn run [_]
  (let [t (wf/now)
        id (wf/random-uuid)
        die (wf/rand-int 1000)
        r (wf/rand)
        _ (wf/delay 3600000 {:id "pause"})
        later (wf/now)]
    {:t t :id id :die die :r r :later later}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    assert!(matches!(
        harness.launch(&module, host.clone(), input(json!({}))),
        InvokeExit::Suspended(_)
    ));
    *host.clock_offset_ms.lock().unwrap() = 3_600_001;
    let first = completed(harness.launch(&module, host.clone(), input(json!({}))));
    assert!(first["later"].as_u64().unwrap() >= first["t"].as_u64().unwrap() + 3_600_000);
    assert_eq!(first["id"].as_str().unwrap().len(), 36);
    assert!((0..1000).contains(&first["die"].as_i64().unwrap()));
    assert!((0.0..1.0).contains(&first["r"].as_f64().unwrap()));
    // A third launch replays everything, the values after the delay too.
    *host.clock_offset_ms.lock().unwrap() = 7_200_000;
    assert_eq!(
        completed(harness.launch(&module, host, input(json!({})))),
        first
    );
}

#[test]
fn try_loops_and_mapping_forms_run_as_compiled_code() {
    let harness = Harness::new();
    let module = harness.compile(
        r#"(ns demo.control (:require [runtara.core :as wf] [testkit :as tk]))
(def config {:name "control"})
(defn run [data]
  (let [caught (try
                 (fn [] (tk/calculate {:expression "1 +" :variables {}}))
                 (fn [err] {:code (:code err) :agent (:agentId err) :step (:stepId err)}))
        total (loop [i 0 acc 0]
                (if (< i 3)
                  (let [echo (tk/return-input {:value i})]
                    (recur (+ i 1) (+ acc 1)))
                  acc))
        each (mapv (fn [x] (let [echo (tk/return-input {:value x})] x)) (:items data))]
    {:caught caught :total total :each each}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let output = completed(harness.launch(&module, host, input(json!({"items": [7, 8]}))));
    assert_eq!(output["total"], 3);
    assert_eq!(output["each"], json!([7, 8]));
    assert_eq!(output["caught"]["agent"], "testkit");
    // The step is the call inside the `try`, which has no name of its own.
    assert!(output["caught"]["step"].is_string(), "{output}");
    assert!(output["caught"]["code"].is_string(), "{output}");
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 6);
}

#[test]
fn the_calls_of_parallel_bodies_overlap() {
    let harness = Harness::new();
    let module = harness.compile(
        r#"(ns demo.parallel (:require [testkit :as tk]))
(def config {:name "parallel"})
(defn run [_]
  (let [a (future (tk/delay-in-ms {:delay_value 400}))
        b (future (tk/delay-in-ms {:delay_value 400}))
        c (future (tk/delay-in-ms {:delay_value 400}))]
    [@a @b @c]))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let started = Instant::now();
    let output = completed(harness.launch(&module, host, input(json!({}))));
    let elapsed = started.elapsed();
    assert_eq!(output.as_array().map(Vec::len), Some(3), "{output}");
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 3);
    assert!(
        elapsed < Duration::from_millis(1_000),
        "three 400 ms calls took {elapsed:?}: they did not overlap"
    );
}

#[test]
fn a_run_s_state_is_written_once_and_read_back() {
    let harness = Harness::new();
    let module = harness.compile(
        r#"(ns demo.state (:require [runtara.core :as wf]))
(def config {:name "state"})
(defn run [data]
  (let [before (wf/get-state)
        _ (wf/set-state {:stage (:stage data) :n 1} {:id "mark"})
        after (wf/get-state)]
    {:before before :after after}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let output = completed(harness.launch(&module, host.clone(), input(json!({"stage": "done"}))));
    assert_eq!(output["before"], json!({}));
    assert_eq!(output["after"], json!({"stage": "done", "n": 1}));
    // A relaunch replays the reads as they were, and writes nothing again.
    assert_eq!(
        completed(harness.launch(&module, host, input(json!({"stage": "other"})))),
        output
    );
}

#[test]
fn a_pause_seen_at_a_checkpoint_suspends_the_run_until_it_is_resumed() {
    let harness = Harness::new();
    let module = harness.compile(
        r#"(ns demo.pause (:require [testkit :as tk]))
(def config {:name "pause"})
(defn run [_]
  (let [a (tk/return-input {:value 1})
        b (tk/return-input {:value 2})]
    [a b]))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    // The pause is waiting when the first call's outcome is recorded.
    *host.pause_on_write.lock().unwrap() = Some("e/".into());
    match harness.launch(&module, host.clone(), input(json!({}))) {
        InvokeExit::Suspended(wakes) => assert_eq!(
            wakes,
            [runtara_component_host::lifecycle::WorkflowWake::OnResume]
        ),
        other => panic!("the run did not pause: {other:?}"),
    }
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 1);
    let output = completed(harness.launch(&module, host, input(json!({}))));
    assert_eq!(output.as_array().map(Vec::len), Some(2));
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 2);
}

const ONE_CALL: &str = r#"(ns demo.retry (:require [testkit :as tk]))
(def config {:name "retry"})
(defn run [data]
  (let [echo (tk/return-input {:value "x"} OPTIONS)]
    {:echo echo}))"#;

#[test]
fn a_call_that_fails_is_made_again_until_it_answers_or_its_retries_run_out() {
    let harness = Harness::new();
    let module =
        harness.compile(&ONE_CALL.replace("OPTIONS", "{:max-retries 3 :retry-delay-ms 5}"));

    // Two failures another attempt may fix, then an answer.
    *harness.agents.failing.lock().unwrap() = (2, true);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let output = completed(harness.launch(&module, host, input(json!({}))));
    assert!(!output["echo"].is_null(), "{output}");
    assert_eq!(harness.agents.calls.swap(0, Ordering::SeqCst), 3);

    // More failures than retries: the last failure is the call's, and names
    // the step the call is.
    *harness.agents.failing.lock().unwrap() = (10, true);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    match harness.launch(&module, host, input(json!({}))) {
        InvokeExit::Failed(error) => {
            assert_eq!(error.code, "FLAKY");
            let details: Value = serde_json::from_str(error.details.as_deref().unwrap()).unwrap();
            assert_eq!(details["stepId"], "echo");
            assert_eq!(details["agentId"], "testkit");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(harness.agents.calls.swap(0, Ordering::SeqCst), 4);

    // A failure no attempt can fix is not retried.
    *harness.agents.failing.lock().unwrap() = (10, false);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    assert!(matches!(
        harness.launch(&module, host, input(json!({}))),
        InvokeExit::Failed(_)
    ));
    assert_eq!(harness.agents.calls.swap(0, Ordering::SeqCst), 1);
    *harness.agents.failing.lock().unwrap() = (0, true);
}

#[test]
fn a_retry_s_delay_parks_the_run_and_the_failed_attempt_is_not_made_again() {
    let harness = Harness::new();
    // No options: three retries, a second apart at first.
    let module = harness.compile(&ONE_CALL.replace(" OPTIONS", ""));
    *harness.agents.failing.lock().unwrap() = (1, true);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let due = match harness.launch(&module, host.clone(), input(json!({}))) {
        InvokeExit::Suspended(wakes) => match wakes.as_slice() {
            [runtara_component_host::lifecycle::WorkflowWake::At(due)] => *due,
            other => panic!("{other:?}"),
        },
        other => panic!("the run did not park on the retry's delay: {other:?}"),
    };
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 1);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    assert!(due > now && due <= now + 1_000, "{due} from {now}");

    *host.clock_offset_ms.lock().unwrap() = 1_001;
    let output = completed(harness.launch(&module, host, input(json!({}))));
    assert!(!output["echo"].is_null(), "{output}");
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn a_child_workflow_runs_in_place_and_the_lowering_is_chosen_where_lisp_is_compiled() {
    let harness = Harness::new();
    let parent = r#"(ns demo.parent (:require [workflow.pricing :as pricing]))
(def config {:name "parent" :variables {:rate {:type :integer :value 2}}})
(defn run [data]
  (let [first (pricing/run {:n (:n data)})
        second (pricing/run {:n 10})]
    [(:doubled first) (:doubled second)]))"#;
    let child = r#"(ns workflow.pricing (:require [testkit :as tk]))
(def config {:name "pricing"})
(defn run [data]
  (let [echo (tk/return-input {:value (:n data)})]
    {:doubled (* 2 (:n data)) :echo echo}))"#;
    let children: HashMap<String, String> = [("pricing".to_string(), child.to_string())].into();
    let temp = tempfile::tempdir().unwrap();
    // A directory of agents holds agents only.
    let agents = temp.path().join("agents");
    fs::create_dir_all(&agents).unwrap();
    for file in [
        "runtara_agent_testkit.wasm",
        "runtara_agent_testkit.meta.json",
    ] {
        fs::copy(shared_components_dir().join(file), agents.join(file)).unwrap();
    }
    let options = || runtara_workflows::lisp_compile::LispCompileOptions {
        output_dir: temp.path().join("build"),
        runtime_components_dir: shared_components_dir(),
        agents_dirs: vec![agents.clone()],
        workflow_id: "parent".to_string(),
        tenant_id: "lisp-module".to_string(),
        version: 1,
        track_events: false,
        stdlib: None,
    };
    // The same entry that makes a component makes a module when asked to.
    let compiled = runtara_workflows::lisp_module::LispLowering::Module
        .scope(|| {
            runtara_workflows::lisp_compile::compile_lisp_workflow(parent, &children, options())
        })
        .expect("the parent compiles to a module");
    let module = fs::read(&compiled.binary_path).unwrap();
    assert!(is_lisp_module(&module));
    assert_eq!(compiled.default_variables, json!({"rate": 2}));

    let host = Arc::new(CheckpointingRuntimeHost::new());
    assert_eq!(
        completed(harness.launch(&module, host, input(json!({"n": 4})))),
        json!([8, 20])
    );
    // Each copy of the child made its own call.
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn a_wait_for_a_signal_suspends_the_run_until_someone_answers() {
    let harness = Harness::new();
    let module = harness.compile(
        r#"(ns demo.approval (:require [runtara.core :as wf] [testkit :as tk]))
(def config {:name "approval"})
(defn run [data]
  (let [before (tk/return-input {:value 1})
        decision (wf/wait-for-signal
                   {:timeout-ms 86400000
                    :response-schema {:decision {:type :string :required true}}
                    :action {:key "case_review" :correlation {:caseId (:caseId data)}}}
                   {:id "approval"})]
    {:decision (:decision decision)}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let signal = match harness.launch(&module, host.clone(), input(json!({"caseId": "c-1"}))) {
        InvokeExit::Suspended(wakes) => match wakes.as_slice() {
            [runtara_component_host::lifecycle::WorkflowWake::OnSignal(wait)] => {
                assert!(wait.deadline_ms.is_some());
                wait.checkpoint_id.clone()
            }
            other => panic!("{other:?}"),
        },
        other => panic!("the run did not wait: {other:?}"),
    };
    // Launched again with no answer, it waits on the same request.
    assert!(matches!(
        harness.launch(&module, host.clone(), input(json!({"caseId": "c-1"}))),
        InvokeExit::Suspended(_)
    ));
    host.accept_response(&signal, br#"{"decision":"approve"}"#);
    assert_eq!(
        completed(harness.launch(&module, host, input(json!({"caseId": "c-1"})))),
        json!({"decision": "approve"})
    );
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn a_wait_tells_someone_it_is_waiting_and_gives_its_timeout_s_value() {
    let harness = Harness::new();
    let module = harness.compile(
        r#"(ns demo.handlers (:require [runtara.core :as wf] [testkit :as tk]))
(def config {:name "handlers"})
(defn run [data]
  (let [decision (wf/wait-for-signal
                   {:timeout-ms 60000 :action {:key "review"}}
                   {:id "approval"
                    :on-wait (fn [request] (tk/return-input {:value (:signalId request)} {:id "tell"}))
                    :on-timeout (fn [] {:decision "nobody"})})]
    {:decision (:decision decision)}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let signal = match harness.launch(&module, host.clone(), input(json!({}))) {
        InvokeExit::Suspended(wakes) => match wakes.as_slice() {
            [runtara_component_host::lifecycle::WorkflowWake::OnSignal(wait)] => {
                wait.checkpoint_id.clone()
            }
            other => panic!("{other:?}"),
        },
        other => panic!("the run did not wait: {other:?}"),
    };
    // Someone was told, once, before the run suspended.
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 1);
    assert!(signal.contains("approval"), "{signal}");

    // Nobody answers before the wait ends: the timeout's value is the wait's.
    *host.clock_offset_ms.lock().unwrap() = 60_001;
    assert_eq!(
        completed(harness.launch(&module, host, input(json!({})))),
        json!({"decision": "nobody"})
    );
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn a_wait_for_other_runs_suspends_until_they_have_ended() {
    let harness = Harness::new();
    let module = harness.compile(
        r#"(ns demo.fanin (:require [runtara.core :as wf] [testkit :as tk]))
(def config {:name "fan in"})
(defn run [data]
  (let [before (tk/return-input {:value 1})
        ended (wf/wait-for-instances (:runs data) {:id "others"})]
    {:resolution (:resolution ended)
     :finished (count (:finished ended))}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let runs = input(json!({"runs": ["run-a", "run-b"]}));
    // A wait for runs is reported apart from the run's other wakes: it is
    // what wakes the run when one of them ends.
    let first = harness.run(&module, host.clone(), runs.clone());
    assert!(matches!(&first.exit, InvokeExit::Suspended(wakes) if wakes.is_empty()));
    assert_eq!(first.instance_waits.len(), 1, "{:?}", first.instance_waits);
    // One of the two has ended: the wait is for both.
    harness.other_runs.end("run-a", json!({"ok": true}));
    assert!(matches!(
        harness.launch(&module, host.clone(), runs.clone()),
        InvokeExit::Suspended(_)
    ));
    harness.other_runs.end("run-b", json!({"ok": true}));
    assert_eq!(
        completed(harness.launch(&module, host.clone(), runs.clone())),
        json!({"resolution": "satisfied", "finished": 2})
    );
    // What the wait gave is kept: a relaunch does not ask again, and the
    // call before it is not made again.
    assert_eq!(
        completed(harness.launch(&module, host, runs)),
        json!({"resolution": "satisfied", "finished": 2})
    );
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 1);
}

/// An AI agent's workflow: `AGENT` is the map `wf/ai-agent` is called with.
fn ai_workflow(agent: &str) -> String {
    format!(
        r#"(ns demo.ai (:require [runtara.core :as wf]))
(def config {{:name "ai"}})
(defn run [data]
  (let [reply (wf/ai-agent {agent})]
    reply))"#
    )
}

#[test]
fn the_ai_agent_asks_a_model_once_and_a_relaunch_does_not_ask_it_again() {
    let harness = Harness::new();
    let module = harness.compile(&ai_workflow(
        r#"{:id "triage" :connection (:llm data) :model "model-a" :temperature 0.2 :max-tokens 100
            :system "Be brief." :user (:prompt data)}"#,
    ));
    let model = &harness.agents.scripted;
    model.script(vec![ModelSays::Answer(json!("hello"))]);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let asked_with = input(json!({"prompt": "say hello", "llm": "conn-llm"}));
    let output = completed(harness.launch(&module, host.clone(), asked_with.clone()));
    assert_eq!(
        output,
        json!({"response": "hello", "iterations": 1, "toolCalls": []})
    );
    let turns = model.asked("chat-turn");
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].connection.as_deref(), Some("conn-llm"));
    let asked = &turns[0].input;
    assert_eq!(asked["system_prompt"], "Be brief.");
    assert_eq!(asked["user_prompt"], "say hello");
    assert_eq!(asked["model"], "model-a");
    assert_eq!(asked["temperature"], 0.2);
    assert_eq!(asked["max_tokens"], 100);
    assert_eq!(asked["chat_history"], json!([]));
    assert_eq!(asked["iterations"], 0);
    assert_eq!(asked["pending_tool_results"], json!([]));

    // The turn is in the run's record: a relaunch has the answer, and the
    // model, which has nothing more to say, is not asked.
    assert_eq!(completed(harness.launch(&module, host, asked_with)), output);
    assert_eq!(harness.model_turns(), 1);
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn the_ai_agent_calls_the_tools_a_model_asks_for_until_it_answers() {
    let harness = Harness::new();
    let module = harness.compile(&ai_workflow(
        r#"{:connection "conn-llm" :system "Use the tools." :user (:prompt data)
            :tools {:compute {:tool-type :agent :agent-id "testkit" :capability-id "calculate"
                              :description "Work out an expression"
                              :fixed-inputs {:variables {:x (:x data)}}
                              :max-retries 0}}}
           {:id "helper"}"#,
    ));
    let model = &harness.agents.scripted;
    model.script(vec![
        ModelSays::Tools(vec![
            ("compute", json!({"expression": "x + 1"})),
            (
                "compute",
                json!({"expression": "x * 2", "variables": {"x": 100}}),
            ),
        ]),
        ModelSays::Answer(json!("11 and 20")),
    ]);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let asked_with = input(json!({"prompt": "compute", "x": 10}));

    // A pause is waiting when the first turn is recorded: the run stops with
    // the model asked once and no tool called.
    *host.pause_on_write.lock().unwrap() = Some("e/".into());
    assert!(matches!(
        harness.launch(&module, host.clone(), asked_with.clone()),
        InvokeExit::Suspended(_)
    ));
    assert_eq!(harness.model_turns(), 1);
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 1);

    // Resumed, it calls the tools the recorded turn asked for, and asks the
    // model for the next turn only.
    let output = completed(harness.launch(&module, host.clone(), asked_with.clone()));
    assert_eq!(
        output,
        json!({
            "response": "11 and 20",
            "iterations": 2,
            "toolCalls": [
                {"tool_name": "compute", "arguments": {"expression": "x + 1"}},
                {"tool_name": "compute", "arguments": {"expression": "x * 2", "variables": {"x": 100}}},
            ],
        })
    );
    let turns = model.asked("chat-turn");
    assert_eq!(turns.len(), 2);
    // Two turns and two tool calls.
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 4);

    // The model is offered the tool with the inputs it may give: not the one
    // the workflow fixes.
    let offered = &turns[0].input["tools"];
    assert_eq!(offered.as_array().map(Vec::len), Some(1), "{offered}");
    assert_eq!(offered[0]["name"], "compute");
    assert_eq!(offered[0]["description"], "Work out an expression");
    let properties = offered[0]["parameters"]["properties"].as_object().unwrap();
    assert!(properties.contains_key("expression"), "{offered}");
    assert!(!properties.contains_key("variables"), "{offered}");

    // The next turn is given the conversation and what each tool answered,
    // with the fixed input over the model's own.
    let second = &turns[1].input;
    assert_eq!(second["iterations"], 1);
    assert_eq!(second["chat_history"].as_array().map(Vec::len), Some(2));
    assert_eq!(
        second["pending_tool_results"],
        json!([
            {"tool_call_id": "call-1-0", "content": 11.0},
            {"tool_call_id": "call-1-1", "content": 20.0},
        ])
    );

    // Launched again, nothing is asked or called.
    assert_eq!(completed(harness.launch(&module, host, asked_with)), output);
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 4);
}

#[test]
fn a_tool_s_failure_is_the_model_s_to_read_and_its_turns_run_out() {
    let harness = Harness::new();
    let module = harness.compile(&ai_workflow(
        r#"{:connection "conn-llm" :system "Use the tools." :user "go" :max-iterations 2
            :tools {:compute {:tool-type :agent :agent-id "testkit" :capability-id "calculate"
                              :fixed-inputs {:variables {}}}}}"#,
    ));
    let model = &harness.agents.scripted;
    model.script(vec![
        ModelSays::Tools(vec![
            ("compute", json!({"expression": "1 +"})),
            ("another", json!({})),
        ]),
        ModelSays::Tools(vec![("compute", json!({"expression": "1 + 1"}))]),
        // Never said: the agent has two turns.
        ModelSays::Answer(json!("unreachable")),
    ]);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let output = completed(harness.launch(&module, host.clone(), input(json!({}))));
    assert_eq!(output["response"], Value::Null);
    assert_eq!(output["iterations"], 2);
    assert_eq!(output["toolCalls"].as_array().map(Vec::len), Some(3));

    let turns = model.asked("chat-turn");
    assert_eq!(turns.len(), 2);
    // The failed call's error is its answer, and a tool the model was never
    // offered answers nothing.
    let answered = &turns[1].input["pending_tool_results"];
    assert_eq!(answered[0]["tool_call_id"], "call-1-0");
    assert!(answered[0]["content"]["code"].is_string(), "{answered}");
    assert_eq!(answered[0]["content"]["agentId"], "testkit");
    assert_eq!(
        answered[1],
        json!({"tool_call_id": "call-1-1", "content": []})
    );

    assert_eq!(
        completed(harness.launch(&module, host, input(json!({})))),
        output
    );
    assert_eq!(harness.model_turns(), 2);
}

#[test]
fn the_ai_agent_s_answer_is_held_to_its_output_schema() {
    let harness = Harness::new();
    let module = harness.compile(&ai_workflow(
        r#"{:connection "conn-llm" :system "Decide." :user "refund?"
            :output-schema {:decision {:type :string :required true :enum ["yes" "no"]}
                            :reason {:type :string}}}"#,
    ));
    let model = &harness.agents.scripted;
    model.script(vec![ModelSays::Answer(json!({"decision": "yes"}))]);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let output = completed(harness.launch(&module, host.clone(), input(json!({}))));
    assert_eq!(output["response"], json!({"decision": "yes"}));
    // The model's agent is given the schema, which it holds the answer to.
    assert_eq!(
        model.asked("chat-turn")[0].input["output_schema"],
        json!({
            "type": "object",
            "properties": {
                "decision": {"type": "string", "enum": ["yes", "no"]},
                "reason": {"type": "string"},
            },
            "required": ["decision"],
            "additionalProperties": false,
        })
    );
    assert_eq!(
        completed(harness.launch(&module, host, input(json!({})))),
        output
    );
    assert_eq!(harness.model_turns(), 1);
}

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
    InstanceWaitAuthority, InstanceWaitError, InstanceWaitErrorCode, InstanceWaitMode,
    InstanceWaitOutcome, InstanceWaitPoll, InstanceWaitRequest, InstanceWaitResolution,
    InstanceWaitStatus,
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
    /// Calls made and not yet answered, and the most there were at once.
    in_flight: AtomicUsize,
    most_in_flight: AtomicUsize,
    /// How many calls from now fail, and whether another attempt may fix
    /// the failure.
    failing: Mutex<(usize, bool)>,
    /// What stands in for the agents an AI agent needs.
    scripted: Scripted,
}

/// A call no longer in flight once it is answered, however it ends.
struct Answered<'a>(&'a AtomicUsize);

impl Drop for Answered<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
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
    /// What the host's connection service said of the connection.
    described: Option<Value>,
    timeout: Duration,
}

/// A model provider, where the host sends an agent's requests: it answers
/// with what a test gave it, in order, and keeps what it was sent.
#[derive(Default)]
pub(super) struct Provider {
    pub(super) answers: Mutex<std::collections::VecDeque<Value>>,
    pub(super) requests: Mutex<Vec<Value>>,
}

#[async_trait::async_trait]
impl runtara_component_host::outbound_http::OutboundHttpHost for Provider {
    async fn request(
        &self,
        _context: &runtara_component_host::outbound_http::OutboundContext,
        request: runtara_component_host::outbound_http::RequestOptions,
    ) -> Result<
        runtara_component_host::outbound_http::Response,
        runtara_component_host::outbound_http::OutboundError,
    > {
        let sent = request.body.as_deref().unwrap_or(b"null");
        self.requests
            .lock()
            .unwrap()
            .push(serde_json::from_slice(sent).expect("a request's body is JSON"));
        let answer = self.answers.lock().unwrap().pop_front();
        Ok(runtara_component_host::outbound_http::Response {
            status: if answer.is_some() { 200 } else { 500 },
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: answer.unwrap_or(Value::Null).to_string().into_bytes(),
        })
    }
}

/// The host's connection service, as a test has it: every connection is of
/// the integration its id names, and one named `absent` does not exist.
pub(super) struct Connections;

#[async_trait::async_trait]
impl runtara_component_host::ConnectionResolverHost for Connections {
    async fn describe(&self, _tenant: &str, connection_id: String) -> Result<Vec<u8>, String> {
        if connection_id == "absent" {
            return Err("there is no such connection".to_string());
        }
        // `<integration>:<name>` is a connection of that integration.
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

    async fn resolve_resource(
        &self,
        _tenant: &str,
        _connection_id: String,
        _request: Vec<u8>,
    ) -> Result<Vec<u8>, String> {
        Err("a test's connections have no resources".to_string())
    }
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
    /// Whether the model's own agent is called, and not its stand-in.
    real_model: std::sync::atomic::AtomicBool,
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
        if call.agent == "ai-tools" && self.real_model.load(Ordering::SeqCst) {
            return None;
        }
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
            described: call.described.clone(),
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
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.most_in_flight.fetch_max(now, Ordering::SeqCst);
        let _answered = Answered(&self.in_flight);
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
pub(super) struct OtherRuns {
    ended: Mutex<Vec<InstanceWaitOutcome>>,
    waits: Mutex<HashMap<String, InstanceWaitRequest>>,
    /// The runs a wait may not name, and what the host says of a wait that
    /// names one.
    refused: Mutex<HashMap<String, InstanceWaitError>>,
}

impl OtherRuns {
    /// A wait that names `instance_id` is refused with `error`.
    pub(super) fn refuse(&self, instance_id: &str, error: InstanceWaitError) {
        self.refused
            .lock()
            .unwrap()
            .insert(instance_id.to_string(), error);
    }

    /// A wait that names `instance_id` is no longer refused.
    pub(super) fn admit(&self, instance_id: &str) {
        self.refused.lock().unwrap().remove(instance_id);
    }

    /// The host keeps none of the waits registered so far, as when a
    /// registration never reached its store.
    pub(super) fn forget_waits(&self) {
        self.waits.lock().unwrap().clear();
    }

    pub(super) fn end(&self, instance_id: &str, output: Value) {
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
        // A wait the host never registered is not found, as the store says.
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

pub(super) struct Harness {
    other_runs: Arc<OtherRuns>,
    provider: Arc<Provider>,
    runtime: tokio::runtime::Runtime,
    executor: WorkflowExecutor,
    agents: Arc<Counting>,
    catalog: Arc<AgentCatalog>,
    runtime_module: Vec<u8>,
}

impl Harness {
    pub(super) fn new() -> Self {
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
        executor
            .set_connection_resolver(Arc::new(Connections))
            .expect("the connection service is set once");
        let provider = Arc::new(Provider::default());
        executor
            .set_outbound_http(provider.clone())
            .expect("the outbound service is set once");
        let other_runs = Arc::new(OtherRuns::default());
        executor
            .set_instance_wait_host(other_runs.clone())
            .expect("the wait host is set once");
        Self {
            other_runs,
            provider,
            executor,
            catalog: dispatcher.catalog(),
            agents: Arc::new(Counting {
                agents: dispatcher,
                calls: AtomicUsize::new(0),
                in_flight: AtomicUsize::new(0),
                most_in_flight: AtomicUsize::new(0),
                failing: Mutex::new((0, true)),
                scripted: Scripted::default(),
            }),
            runtime_module: runtime_module(&components),
            runtime,
        }
    }

    pub(super) fn compile(&self, source: &str) -> Vec<u8> {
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

    pub(super) fn launch(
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

pub(super) fn completed(exit: InvokeExit) -> Value {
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

pub(super) fn input(data: Value) -> Value {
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
    let output = completed(harness.launch(&module, host, input(json!({}))));
    assert_eq!(output.as_array().map(Vec::len), Some(3), "{output}");
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 3);
    // Counted, not timed: a loaded runner stretches the calls' wall clock.
    assert_eq!(
        harness.agents.most_in_flight.load(Ordering::SeqCst),
        3,
        "the three calls were not in flight together"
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
    };
    // The entry that writes a bare module as a build's artifact. Under the
    // module lowering `compile_lisp_workflow` makes a component
    // (`lisp_component`).
    let compiled = runtara_workflows::lisp_compile::compile_lisp_workflow_to_module(
        parent,
        &children,
        options(),
    )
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

/// A wait the host refuses fails its step with the host's reason in the
/// code, as the component's runtime module names it.
#[test]
fn a_wait_the_host_refuses_fails_with_the_host_s_reason() {
    use runtara_component_host::instance_wait_host::InstanceWaitErrorCode;
    let harness = Harness::new();
    let module = harness.compile(
        r#"(ns demo.refused (:require [runtara.core :as wf]))
(def config {:name "refused"})
(defn run [data]
  (try (fn [] (wf/wait-for-instances (:runs data) {:id "others"}))
       (fn [err] {:code (:code err) :category (:category err)
                  :reason (get-in err [:attributes :wait_error])})))"#,
    );
    harness.other_runs.refuse(
        "outsider",
        InstanceWaitError::new(InstanceWaitErrorCode::NotChild, "not yours"),
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    assert_eq!(
        completed(harness.launch(&module, host, input(json!({"runs": ["outsider"]})))),
        json!({"code": "INSTANCE_WAIT_NOT_CHILD", "category": "permanent", "reason": "not-child"})
    );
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
fn an_ai_agent_whose_name_begins_with_an_underscore_or_that_asks_for_a_shape_is_not_streamed() {
    let harness = Harness::new();
    let model = &harness.agents.scripted;
    for agent in [
        r#"{:name "_think" :connection (:llm data) :system "Be brief." :user (:prompt data)}"#,
        r#"{:name "Answer" :connection (:llm data) :system "Be brief." :user (:prompt data)
            :output-schema {:mood {:type :string}}}"#,
    ] {
        let module = harness.compile(&ai_workflow(agent));
        model.script(vec![ModelSays::Answer(json!({"mood": "fine"}))]);
        let host = Arc::new(CheckpointingRuntimeHost::new());
        completed(harness.launch(
            &module,
            host,
            input(json!({"prompt": "say hello", "llm": "conn-llm"})),
        ));
        let turns = model.asked("chat-turn");
        let asked = &turns.last().unwrap().input;
        assert!(asked.get("stream").is_none(), "{agent}: {asked}");
    }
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
    // The model's agent is given the connection, and which integration it
    // is of: that is how it knows which provider to ask.
    assert_eq!(turns[0].connection.as_deref(), Some("conn-llm"));
    assert_eq!(
        turns[0].described,
        Some(json!({"connectionId": "conn-llm", "integrationId": "kind-of-conn-llm"}))
    );
    let asked = &turns[0].input;
    assert_eq!(asked["system_prompt"], "Be brief.");
    assert_eq!(asked["user_prompt"], "say hello");
    assert_eq!(asked["model"], "model-a");
    assert_eq!(asked["temperature"], 0.2);
    assert_eq!(asked["max_tokens"], 100);
    // A step that is shown says its answer as it is written.
    assert_eq!(asked["stream"], true);
    assert_eq!(asked["chat_history"], json!([]));
    assert_eq!(asked["iterations"], 0);
    assert_eq!(asked["pending_tool_results"], json!([]));

    // The turn is in the run's record: a relaunch has the answer, and the
    // model, which has nothing more to say, is not asked.
    assert_eq!(completed(harness.launch(&module, host, asked_with)), output);
    assert_eq!(harness.model_turns(), 1);
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 1);

    // A connection the host does not have fails the turn before the model's
    // agent is called.
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let absent = input(json!({"prompt": "say hello", "llm": "absent"}));
    match harness.launch(&module, host, absent) {
        InvokeExit::Failed(error) => {
            assert_eq!(error.code, "CONNECTION_NOT_RESOLVED", "{error:?}");
        }
        other => panic!("{other:?}"),
    }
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
    host.debug_mode.store(true, Ordering::SeqCst);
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
    assert_eq!(
        completed(harness.launch(&module, host.clone(), asked_with)),
        output
    );
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 4);

    // The steps that ended, in order: each turn, each tool call under the
    // turn that asked for it, and the agent.
    let ended: Vec<Value> = host
        .custom_events
        .lock()
        .unwrap()
        .iter()
        .filter(|(kind, _)| kind == "step_debug_end")
        .map(|(_, payload)| {
            let step: Value = serde_json::from_slice(payload).unwrap();
            json!([step["step_id"], step["step_type"], step["loop_indices"]])
        })
        .collect();
    assert_eq!(
        json!(ended),
        json!([
            ["helper.turn", "Agent", [0]],
            ["helper.tool.compute", "Agent", [0, 0]],
            ["helper.tool.compute", "Agent", [0, 1]],
            ["helper.turn", "Agent", [1]],
            ["helper", "AiAgent", []],
        ])
    );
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

#[test]
fn a_child_workflow_is_a_tool_of_the_ai_agent() {
    let harness = Harness::new();
    let child = r#"(ns workflow.pricing (:require [testkit :as tk]))
(def config {:name "pricing"
             :description "Price a quantity"
             :inputs {:n {:type :integer :required true :description "How many"}
                      :rate {:type :integer :required true}}})
(defn run [data]
  (let [echo (tk/return-input {:value (:n data)})]
    {:total (* (:n data) (:rate data)) :echo echo}))"#;
    let children: HashMap<String, String> = [("pricing".to_string(), child.to_string())].into();
    let module = harness.compile_with(
        &ai_workflow(
            r#"{:connection "conn-llm" :system "Price things." :user "how much for 4?"
                :tools {:price {:tool-type :embed-workflow :child-workflow-id "pricing"
                                :fixed-inputs {:rate (:rate data)}}}}"#,
        ),
        &children,
    );
    let model = &harness.agents.scripted;
    model.script(vec![
        ModelSays::Tools(vec![("price", json!({"n": 4, "rate": 1000}))]),
        ModelSays::Answer(json!("12")),
    ]);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let asked_with = input(json!({"rate": 3}));
    let output = completed(harness.launch(&module, host.clone(), asked_with.clone()));
    assert_eq!(output["response"], "12");
    assert_eq!(output["iterations"], 2);

    let turns = model.asked("chat-turn");
    // The model is asked for the child's inputs, less the one that is fixed,
    // and told what the child says of itself.
    let offered = &turns[0].input["tools"][0];
    assert_eq!(offered["name"], "price");
    assert_eq!(offered["description"], "Price a quantity");
    assert_eq!(
        offered["parameters"]["properties"],
        json!({"n": {"type": "integer", "description": "How many"}})
    );
    assert_eq!(offered["parameters"]["required"], json!(["n"]));
    // The child ran in place, with the fixed input over the model's, and its
    // result is the tool's answer.
    let answered = &turns[1].input["pending_tool_results"][0]["content"];
    assert_eq!(answered["total"], 12, "{answered}");
    // Two turns, and the child's one call.
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 3);

    assert_eq!(completed(harness.launch(&module, host, asked_with)), output);
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 3);
}

const REMEMBERING: &str = r#"{:connection "conn-llm" :model "model-a" :system "Remember." :user (:prompt data)
            :memory {:agent-id "object-model" :connection "conn-db"
                     :conversation-id (:session data)
                     :compaction COMPACTION}}"#;

fn remembered() -> Vec<Value> {
    vec![said("user", "my name is Ada"), said("assistant", "noted")]
}

#[test]
fn the_ai_agent_starts_from_the_conversation_its_memory_kept_and_saves_what_was_said() {
    let harness = Harness::new();
    let module = harness.compile(&ai_workflow(
        &REMEMBERING.replace("COMPACTION", "{:max-messages 3 :strategy :sliding-window}"),
    ));
    let model = &harness.agents.scripted;
    model
        .conversations
        .lock()
        .unwrap()
        .insert("s-1".to_string(), remembered());
    model.script(vec![ModelSays::Answer(json!("Ada"))]);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let asked_with = input(json!({"prompt": "what is my name?", "session": "s-1"}));
    let output = completed(harness.launch(&module, host.clone(), asked_with.clone()));
    assert_eq!(output["response"], "Ada");

    // The conversation is loaded by its id, over the memory's connection,
    // and is what the model's first turn starts from.
    let loads = model.asked("load-memory");
    assert_eq!(loads.len(), 1);
    assert_eq!(loads[0].input["conversation_id"], "s-1");
    assert_eq!(loads[0].connection.as_deref(), Some("conn-db"));
    assert_eq!(
        model.asked("chat-turn")[0].input["chat_history"],
        json!(remembered())
    );
    // What is saved is the conversation with this turn's two messages, less
    // the oldest over the limit of three.
    let saves = model.asked("save-memory");
    assert_eq!(saves.len(), 1);
    assert_eq!(saves[0].connection.as_deref(), Some("conn-db"));
    assert_eq!(
        saves[0].input,
        json!({
            "conversation_id": "s-1",
            "messages": [
                said("assistant", "noted"),
                said("user", "what is my name?"),
                said("assistant", "\"Ada\""),
            ],
        })
    );
    assert!(model.asked("summarize-memory").is_empty());

    // A relaunch neither asks the model nor loads or saves again.
    assert_eq!(completed(harness.launch(&module, host, asked_with)), output);
    assert_eq!(model.asked.lock().unwrap().len(), 3);
}

#[test]
fn a_conversation_over_its_limit_is_summarized_by_a_model_before_it_is_saved() {
    let harness = Harness::new();
    let module = harness.compile(&ai_workflow(
        &REMEMBERING.replace("COMPACTION", "{:max-messages 3 :strategy :summarize}"),
    ));
    let model = &harness.agents.scripted;
    model
        .conversations
        .lock()
        .unwrap()
        .insert("s-1".to_string(), remembered());
    model.script(vec![ModelSays::Answer(json!("Ada"))]);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let asked_with = input(json!({"prompt": "what is my name?", "session": "s-1"}));

    // A pause is waiting when the summary is recorded: the third call the
    // run records, after the load and the turn.
    *host.pause_on_write.lock().unwrap() = Some("e/".into());
    assert!(matches!(
        harness.launch(&module, host.clone(), asked_with.clone()),
        InvokeExit::Suspended(_)
    ));
    let output = completed(harness.launch(&module, host.clone(), asked_with.clone()));
    assert_eq!(output["response"], "Ada");

    // The summary is asked of the model's agent, with the model, the limit
    // and the conversation, over the model's connection.
    let summaries = model.asked("summarize-memory");
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].connection.as_deref(), Some("conn-llm"));
    assert_eq!(summaries[0].input["model"], "model-a");
    assert_eq!(summaries[0].input["max_messages"], 3);
    assert_eq!(
        summaries[0].input["state"]["chat_history"]
            .as_array()
            .map(Vec::len),
        Some(4)
    );
    // What it gave is what is saved: the summary, and the newest three.
    let saved = &model.asked("save-memory")[0].input["messages"];
    assert_eq!(saved.as_array().map(Vec::len), Some(4), "{saved}");
    assert_eq!(
        saved[0],
        said("user", "[Previous conversation summary]: short")
    );

    // Nothing is asked twice, across the pause or after the run has ended:
    // one load, one turn, one summary, one save.
    assert_eq!(completed(harness.launch(&module, host, asked_with)), output);
    assert_eq!(model.asked.lock().unwrap().len(), 4);
}

#[test]
fn an_mcp_server_is_two_tools_of_the_ai_agent() {
    let harness = Harness::new();
    let module = harness.compile(&ai_workflow(
        r#"{:connection "conn-llm" :system "Use the CRM." :user "how many orders?"
            :mcp {:crm {:connection (:crm data)}}}"#,
    ));
    let model = &harness.agents.scripted;
    model.script(vec![
        ModelSays::Tools(vec![("crm_search", json!({"query": "orders", "limit": 3}))]),
        ModelSays::Tools(vec![(
            "crm_invoke",
            json!({"tool_name": "list_orders", "args": {"open": true}}),
        )]),
        ModelSays::Answer(json!("2")),
    ]);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let asked_with = input(json!({"crm": "conn-mcp"}));
    let output = completed(harness.launch(&module, host.clone(), asked_with.clone()));
    assert_eq!(output["response"], "2");
    assert_eq!(output["iterations"], 3);

    let turns = model.asked("chat-turn");
    // The model is offered a tool that finds the server's tools and one that
    // calls a tool it found, and is told how to use them.
    let offered: Vec<&str> = turns[0].input["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(offered, ["crm_search", "crm_invoke"]);
    let told = turns[0].input["system_prompt_suffix"].as_str().unwrap();
    assert!(told.contains("`crm`"), "{told}");
    // Each is the MCP agent's capability, over the server's connection, with
    // what the model gave.
    let searches = model.asked("mcp-tool-search");
    assert_eq!(searches.len(), 1);
    assert_eq!(searches[0].connection.as_deref(), Some("conn-mcp"));
    assert_eq!(searches[0].input, json!({"query": "orders", "limit": 3}));
    let invokes = model.asked("mcp-tool-invoke");
    assert_eq!(invokes.len(), 1);
    assert_eq!(invokes[0].connection.as_deref(), Some("conn-mcp"));
    assert_eq!(
        invokes[0].input,
        json!({"tool_name": "list_orders", "args": {"open": true}})
    );
    assert_eq!(
        turns[2].input["pending_tool_results"][0]["content"],
        json!({"result": {"orders": 2}})
    );

    assert_eq!(completed(harness.launch(&module, host, asked_with)), output);
    assert_eq!(model.asked.lock().unwrap().len(), 5);
}

#[test]
fn a_wait_for_a_signal_is_a_tool_of_the_ai_agent_and_its_turn_is_not_asked_again() {
    let harness = Harness::new();
    let module = harness.compile(&ai_workflow(
        r#"{:id "clerk" :connection "conn-llm" :system "Ask before refunds." :user "refund order 7"
            :tools {:ask-human {:tool-type :wait-for-signal
                                :description "Ask a person to approve"
                                :response-schema {:approved {:type :boolean :required true}}
                                :action {:key "refund_approval" :correlation {:order (:order data)}}}}}"#,
    ));
    let model = &harness.agents.scripted;
    model.script(vec![
        ModelSays::Tools(vec![("ask-human", json!({}))]),
        ModelSays::Answer(json!("refunded")),
    ]);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let asked_with = input(json!({"order": 7}));
    let signal = match harness.launch(&module, host.clone(), asked_with.clone()) {
        InvokeExit::Suspended(wakes) => match wakes.as_slice() {
            [runtara_component_host::lifecycle::WorkflowWake::OnSignal(wait)] => {
                // A tool's wait has no time limit unless it is given one.
                assert_eq!(wait.deadline_ms, None);
                wait.checkpoint_id.clone()
            }
            other => panic!("{other:?}"),
        },
        other => panic!("the run did not wait: {other:?}"),
    };
    assert!(signal.contains("clerk.tool.ask-human"), "{signal}");
    let offered = &model.asked("chat-turn")[0].input["tools"][0];
    assert_eq!(offered["name"], "ask-human");
    assert_eq!(offered["description"], "Ask a person to approve");

    // Launched again with no answer, it waits on the same request, and the
    // turn that asked for the tool is not asked of the model again.
    assert!(matches!(
        harness.launch(&module, host.clone(), asked_with.clone()),
        InvokeExit::Suspended(_)
    ));
    assert_eq!(harness.model_turns(), 1);

    host.accept_response(&signal, br#"{"approved":true}"#);
    let output = completed(harness.launch(&module, host, asked_with));
    assert_eq!(output["response"], "refunded");
    let turns = model.asked("chat-turn");
    assert_eq!(turns.len(), 2);
    assert_eq!(
        turns[1].input["pending_tool_results"],
        json!([{
            "tool_call_id": "call-1-0",
            "content": {"status": "received", "human_response": {"approved": true}},
        }])
    );
}

#[test]
fn a_turn_a_tool_and_the_whole_agent_have_time_limits() {
    let harness = Harness::new();
    let module = harness.compile(&ai_workflow(
        r#"{:connection "conn-llm" :system "Use the tools." :user "go"
            :turn-timeout-ms 60000 :timeout-ms 600000
            :tools {:find {:tool-type :agent :agent-id "mcp" :capability-id "mcp-tool-search"
                           :connection "conn-mcp" :timeout-ms 7000}
                    :wait {:tool-type :wait-for-signal}}}"#,
    ));
    let model = &harness.agents.scripted;
    model.script(vec![
        ModelSays::Tools(vec![("find", json!({"query": "x"})), ("wait", json!({}))]),
        ModelSays::Answer(json!("never said")),
    ]);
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
    // The model's agent is told the turn's limit, and the host waits a
    // little longer than that for it.
    let turns = model.asked("chat-turn");
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].input["timeout_ms"], 60_000);
    assert_eq!(turns[0].timeout, Duration::from_millis(65_000));
    // A tool's call has the tool's own limit.
    let found = model.asked("mcp-tool-search");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].timeout, Duration::from_millis(7_000));
    assert_eq!(found[0].connection.as_deref(), Some("conn-mcp"));

    // Answered after the agent's own limit has passed, the next turn fails
    // as late without the model being asked, and so does the agent.
    *host.clock_offset_ms.lock().unwrap() = 600_001;
    host.accept_response(&signal, b"{}");
    match harness.launch(&module, host, input(json!({}))) {
        InvokeExit::Failed(error) => assert_eq!(error.code, "STEP_TIMEOUT", "{error:?}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(harness.model_turns(), 1);
}

#[test]
fn a_turn_that_fails_is_asked_again_only_when_the_agent_has_retries() {
    let harness = Harness::new();
    let model = &harness.agents.scripted;
    let agent = r#"{:connection "conn-llm" :system "Be brief." :user "hi" OPTIONS}"#;

    // With none, the first failure is the agent's.
    let module = harness.compile(&ai_workflow(&agent.replace("OPTIONS", "")));
    model.script(vec![ModelSays::Answer(json!("hello"))]);
    *harness.agents.failing.lock().unwrap() = (1, true);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    match harness.launch(&module, host, input(json!({}))) {
        InvokeExit::Failed(error) => {
            assert_eq!(error.code, "FLAKY");
            let details: Value = serde_json::from_str(error.details.as_deref().unwrap()).unwrap();
            assert_eq!(details["stepId"], "reply.turn");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(harness.agents.calls.swap(0, Ordering::SeqCst), 1);

    // With two, a turn that fails twice is asked a third time.
    let module = harness.compile(&ai_workflow(
        &agent.replace("OPTIONS", ":max-retries 2 :retry-delay-ms 5"),
    ));
    *harness.agents.failing.lock().unwrap() = (2, true);
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let output = completed(harness.launch(&module, host, input(json!({}))));
    assert_eq!(output["response"], "hello");
    assert_eq!(harness.agents.calls.load(Ordering::SeqCst), 3);
    assert_eq!(harness.model_turns(), 1);
}

#[test]
fn what_the_ai_agent_cannot_do_is_refused_when_it_is_compiled() {
    let harness = Harness::new();
    let refused = |agent: &str| harness.refused(&ai_workflow(agent));
    let base = r#":connection "c" :system "s" :user "u""#;
    for (agent, why) in [
        (format!("{{{base} :durable false}}"), "`:durable false`"),
        (format!("{{{base} :breakpoint true}}"), "`:breakpoint true`"),
        (format!("{{{base} :stream true}}"), "`:stream`"),
        (r#"{:system "s"}"#.to_string(), "`:user`"),
        (
            format!(
                "{{{base} :tools {{:t {{:tool-type :agent :agent-id \"testkit\" :capability-id \"nothing\"}}}}}}"
            ),
            "the tool `t` is `testkit/nothing`, which no agent has",
        ),
        (
            format!(
                "{{{base} :tools {{:t {{:tool-type :embed-workflow :child-workflow-id \"absent\"}}}}}}"
            ),
            "the workflow `absent`, whose source was not given",
        ),
        (
            format!(
                "{{{base} :tools {{:t {{:tool-type :embed-workflow :child-workflow-id \"a] [b\"}}}}}}"
            ),
            "which is not a workflow's id",
        ),
        (
            format!(
                "{{{base} :tools {{:t {{:tool-type :embed-workflow :child-workflow-id \"absent\" :timeout-ms 5}}}}}}"
            ),
            "`:timeout-ms`, which a child workflow run in place does not have yet",
        ),
        (
            format!(
                "{{{base} :mcp {{:crm {{:connection \"m\"}}}} :tools {{:crm_search {{:tool-type :wait-for-signal}}}}}}"
            ),
            "two tools named `crm_search`",
        ),
        (
            format!("{{{base} :memory {{:agent-id \"testkit\" :conversation-id \"s\"}}}}"),
            "the memory is `testkit/load-memory`, which no agent has",
        ),
    ] {
        let refusal = refused(&agent);
        assert!(
            refusal.contains("runtara.core/ai-agent") && refusal.contains(why),
            "{agent}\n{refusal}"
        );
    }
}

#[test]
fn the_model_s_own_agent_keeps_the_conversation_the_loop_carries_between_turns() {
    let harness = Harness::new();
    let module = harness.compile(&ai_workflow(
        r#"{:connection (:llm data) :model "model-a" :system "Use the tools." :user "echo seven"
            :output-schema {:answer {:type :string :required true}}
            :tools {:echo {:tool-type :agent :agent-id "testkit" :capability-id "return-input"
                           :description "Say a value back"}}}"#,
    ));
    // The `ai-tools` agent itself is called, and a provider stands in where
    // it sends its requests: one that asks for a tool, then answers.
    let model = &harness.agents.scripted;
    model.real_model.store(true, Ordering::SeqCst);
    let message = |message: Value| {
        json!({
            "choices": [{"message": message}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
        })
    };
    *harness.provider.answers.lock().unwrap() = [
        message(
            json!({"role": "assistant", "content": null, "tool_calls": [{
                "id": "call_1",
                "type": "function",
                "function": {"name": "echo", "arguments": "{\"value\":7}"},
            }]}),
        ),
        message(json!({"role": "assistant", "content": "{\"answer\":\"seven\"}"})),
    ]
    .into();
    let host = Arc::new(CheckpointingRuntimeHost::new());
    let asked_with = input(json!({"llm": "openai_api_key:test"}));
    let output = completed(harness.launch(&module, host.clone(), asked_with.clone()));
    assert_eq!(
        output,
        json!({
            "response": {"answer": "seven"},
            "iterations": 2,
            "toolCalls": [{"tool_name": "echo", "arguments": {"value": 7}}],
        })
    );

    let requests = harness.provider.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2, "{requests:?}");
    // The first request offers the tool and says what the agent was told.
    assert_eq!(requests[0]["model"], "model-a");
    assert_eq!(requests[0]["tools"][0]["function"]["name"], "echo");
    assert_eq!(
        requests[0]["tools"][0]["function"]["description"],
        "Say a value back"
    );
    let roles = |request: &Value| -> Vec<String> {
        request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|message| message["role"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(roles(&requests[0]), ["system", "user"]);
    // The second carries the conversation the loop was given back: the
    // model's call of the tool, and what the tool answered.
    assert_eq!(
        roles(&requests[1])[..4],
        ["system", "user", "assistant", "tool"],
        "{}",
        requests[1]
    );
    let conversation = requests[1]["messages"].as_array().unwrap();
    assert_eq!(conversation[2]["tool_calls"][0]["id"], "call_1");
    assert_eq!(conversation[3]["tool_call_id"], "call_1");
    assert_eq!(conversation[3]["content"], "7");

    // A relaunch sends the provider nothing.
    assert_eq!(completed(harness.launch(&module, host, asked_with)), output);
    assert_eq!(harness.provider.requests.lock().unwrap().len(), 2);
}

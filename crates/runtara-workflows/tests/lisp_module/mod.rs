//! A workflow compiled by the Runtara Lisp compiler, run by the host: the
//! boundary between the two, end to end. The module is a plain core module;
//! an agent call is an import the host answers by calling the agent's
//! component; a delay suspends the run, and a relaunch over the same
//! checkpoints resumes it.
//!
//! Needs the staged components (`scripts/build-agent-components.sh`), which
//! include Runtara's runtime module.
use super::*;
use runtara_component_host::dispatcher::AgentEnded;
use runtara_component_host::lisp_effects::{AgentCalls, RuntaraEffects};
use runtara_component_host::lisp_module::{LispModuleExecutor, LispModuleRun, is_lisp_module};
use runtara_component_host::{ComponentDispatcherService, EngineConfig, InvokeExit};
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
}

#[async_trait::async_trait]
impl AgentCalls for Counting {
    fn has_agent(&self, agent: &str) -> bool {
        self.agents.has_agent(agent)
    }

    async fn call(
        &self,
        tenant: &str,
        agent: &str,
        capability: &str,
        input: Value,
        connection: Option<String>,
        timeout: Duration,
    ) -> Result<AgentEnded, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        AgentCalls::call(
            self.agents.as_ref(),
            tenant,
            agent,
            capability,
            input,
            connection,
            timeout,
        )
        .await
    }
}

struct Harness {
    runtime: tokio::runtime::Runtime,
    executor: LispModuleExecutor,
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
        Self {
            executor: LispModuleExecutor::new(engine),
            catalog: dispatcher.catalog(),
            agents: Arc::new(Counting {
                agents: dispatcher,
                calls: AtomicUsize::new(0),
            }),
            runtime_module: runtime_module(&components),
            runtime,
        }
    }

    fn compile(&self, source: &str) -> Vec<u8> {
        compile_lisp_module(source, &self.catalog, &self.runtime_module)
            .unwrap_or_else(|error| panic!("{error}\n{source}"))
            .module
    }

    fn launch(
        &self,
        module: &[u8],
        host: Arc<CheckpointingRuntimeHost>,
        input: Value,
    ) -> InvokeExit {
        let prepared = self.executor.prepare(module).expect("the module prepares");
        self.runtime
            .block_on(self.executor.execute(
                &prepared,
                LispModuleRun {
                    effects: Arc::new(RuntaraEffects {
                        runtime: host.clone(),
                        agents: self.agents.clone(),
                        tenant_id: "lisp-module".into(),
                        default_agent_timeout: Duration::from_secs(30),
                    }),
                    runtime: host,
                    input: input.to_string().into_bytes(),
                    timeout: Duration::from_secs(30),
                    memory_max_bytes: 256 << 20,
                },
            ))
            .exit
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
        .block_on(AgentCalls::call(
            harness.agents.agents.as_ref(),
            "lisp-module",
            "testkit",
            "return-input",
            json!({"value": "hello"}),
            None,
            Duration::from_secs(30),
        ))
        .unwrap();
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

//! A workflow compiled by the Runtara Lisp compiler into a component of the
//! workflow's world, run by the executor as any workflow is: the first stage
//! of the route by which a real run uses the module lowering
//! (`docs/lisp-module.md`).
//!
//! `lisp_module` runs the same lowering as a bare core module, with a host
//! answering its imports. Here `compile_lisp_workflow` under that lowering
//! makes the artifact, and nothing but the ordinary component path runs it.
//!
//! Needs the staged components (`scripts/build-agent-components.sh`), which
//! include the runtime module such a workflow is linked with.
use super::*;
use runtara_component_host::{InvokeExit, WorkflowExecutor, WorkflowRunSpec};
use runtara_workflows::compile::NativeCompilationResult;
use runtara_workflows::lisp_compile::{LispCompileOptions, compile_lisp_workflow};
use runtara_workflows::lisp_module::LispLowering;
use serde_json::json;

/// An executor of this module's own, with a state service: the run's state
/// is kept by the executor's, and a test must not read another's.
fn executor() -> WorkflowExecutor {
    let engine = runtara_component_host::build_engine(&runtara_component_host::EngineConfig {
        incremental_cache: true,
        ..Default::default()
    })
    .expect("the engine builds");
    runtara_component_host::spawn_epoch_ticker(Arc::clone(&engine));
    let executor = WorkflowExecutor::new(engine).expect("the executor builds");
    executor
        .set_run_state_host(Arc::new(
            runtara_component_host::run_state_host::EphemeralRunStateHost::new(Default::default()),
        ))
        .expect("the run state host is set once");
    executor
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
        tenant_id: "lisp-component".to_string(),
        version: 1,
        track_events: false,
        stdlib: None,
    };
    LispLowering::Module.scope(|| compile_lisp_workflow(source, &HashMap::new(), options))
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

/// One launch through the ordinary component path: the artifact prepared as
/// a workflow component and run through its entry.
fn launch(
    executor: &WorkflowExecutor,
    built: &Built,
    host: Arc<CheckpointingRuntimeHost>,
    input: Value,
) -> InvokeExit {
    let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
    runtime
        .block_on(async {
            let prepared = executor
                .prepare_path(&built.compiled.binary_path)
                .await
                .expect("the artifact prepares as a workflow component");
            executor
                .execute_prepared_invoke(
                    &prepared,
                    WorkflowRunSpec {
                        trusted_instance: None,
                        trusted_tenant: Some("lisp-component".into()),
                        env: HashMap::new(),
                        stderr: None,
                        timeout: Duration::from_secs(60),
                        cancel: None,
                        limits: Default::default(),
                        runtime: Some(host),
                    },
                    input.to_string().into_bytes(),
                )
                .await
        })
        .exit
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
    assert!(built.compiled.trusted_pins.is_empty());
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
  (let [_ (wf/log :warning (str "saw " (:n data)) {:id "note" :context {:n (:n data)}})]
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
    // The run was not debugged: its steps were not reported.
    assert!(events_of(&host, "step_debug_start").is_empty());

    // Launched again over the same checkpoints, the line is not written
    // twice: the step's outcome was recorded.
    assert_eq!(
        completed(launch(&executor, &built, host.clone(), json!({"n": 3}))),
        json!({"logged": true})
    );
    assert_eq!(events_of(&host, "workflow_log").len(), 1);
}

#[test]
fn a_debugged_run_reports_its_steps() {
    let executor = executor();
    let built = build(
        r#"(ns demo.steps (:require [runtara.core :as wf]))
(def config {:name "steps"})
(defn run [data]
  (let [at (wf/now {} {:id "clock"})]
    {:at at}))"#,
    );
    let host = Arc::new(CheckpointingRuntimeHost::new());
    host.debug_mode
        .store(true, std::sync::atomic::Ordering::SeqCst);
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
  (let [before (wf/get-state {} {:id "before"})
        _ (wf/set-state {:phase "started" :count (:n data)} {:id "first"})
        _ (wf/set-state {:phase "done"} {:id "second"})
        after (wf/get-state {} {:id "after"})]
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

#[test]
fn what_a_component_cannot_do_yet_is_refused_when_it_is_compiled() {
    // A directory of agents holds agents only.
    let temp = tempfile::tempdir().unwrap();
    let agents = temp.path().join("agents");
    fs::create_dir_all(&agents).unwrap();
    for file in [
        "runtara_agent_testkit.wasm",
        "runtara_agent_testkit.meta.json",
    ] {
        fs::copy(shared_components_dir().join(file), agents.join(file)).unwrap();
    }

    let agent = refused(
        r#"(ns demo.call (:require [testkit :as tk]))
(def config {:name "call"})
(defn run [data]
  {:echo (tk/return-input {:value (:x data)})})"#,
        vec![agents.clone()],
    );
    assert_eq!(
        agent,
        "compilation failed: a workflow compiled to a component by the module lowering cannot \
         yet call an agent (`testkit/return-input`)"
    );

    let delay = refused(
        r#"(ns demo.park (:require [runtara.core :as wf]))
(def config {:name "park"})
(defn run [data]
  (let [_ (wf/delay 5)] {:done true}))"#,
        Vec::new(),
    );
    assert_eq!(
        delay,
        "compilation failed: a workflow compiled to a component by the module lowering cannot \
         yet use `runtara.core/delay`, which suspends the run"
    );

    let wait = refused(
        r#"(ns demo.wait (:require [runtara.core :as wf]))
(def config {:name "wait"})
(defn run [data]
  {:answer (wf/wait-for-signal {:timeout-ms 1000} {:id "approval"})})"#,
        Vec::new(),
    );
    assert!(
        wait.contains("cannot yet use `runtara.core/wait-for-signal`, which suspends the run"),
        "{wait}"
    );

    let overlap = refused(
        r#"(ns demo.overlap (:require [runtara.core :as wf] [testkit :as tk]))
(def config {:name "overlap"})
(defn run [data]
  (let [a (future (tk/return-input {:value 1}))
        b (future (wf/now))]
    [@a @b]))"#,
        vec![agents],
    );
    assert!(
        overlap.contains("cannot yet call an agent (`testkit/return-input`)")
            && overlap.contains("run calls that overlap"),
        "{overlap}"
    );
}

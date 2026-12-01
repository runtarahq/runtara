//! Manual release baseline for workflows written in Runtara Lisp, as they are
//! compiled and run today: the figures a new compiler is compared with. Not a
//! timing gate.
//!
//! ```sh
//! RUNTARA_AGENT_COMPONENTS_DIR=target/agent-components cargo test --release \
//!   -p runtara-workflows --features direct-wasm-integration-tests \
//!   --test direct_wasm_execute lisp_performance_baseline -- --ignored --nocapture
//! ```
use super::*;
use runtara_component_host::{EngineConfig, InvokeExit, WorkflowExecutor, WorkflowRunSpec};
use runtara_workflows::lisp_compile::{LispCompileOptions, compile_lisp_workflow};
use serde_json::json;

fn stats(mut times: Vec<f64>) -> Value {
    times.sort_by(f64::total_cmp);
    let percentile = |p: f64| times[((times.len() - 1) as f64 * p).ceil() as usize];
    json!({"samples":times.len(),"p50_us":percentile(0.5),"p95_us":percentile(0.95),
        "min_us":times[0],"max_us":times[times.len()-1]})
}

fn micros(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1e6
}

struct Case {
    name: &'static str,
    source: String,
    input: Value,
    /// How many steps the run takes, for the time per step.
    steps: usize,
}

/// `count` recorded random values, one step each, bound in sequence.
fn chain(count: usize, durable: bool) -> String {
    let bindings: String = (0..count)
        .map(|i| format!("        r{i} (wf/rand)\n"))
        .collect();
    let names: String = (0..count).map(|i| format!("r{i} ")).collect();
    format!(
        "(ns baseline.chain (:require [runtara.core :as wf]))\n\
         (def config {{:name \"chain\" :durable {durable}}})\n\
         (defn run [_]\n  (let [\n{bindings}        ]\n    [{names}]))"
    )
}

fn cases() -> Vec<Case> {
    let mut cases = vec![Case {
        name: "pure_only",
        source: "(ns baseline.pure)\n(def config {:name \"pure\" :durable false})\n\
                 (defn run [data] {:result (:value data)})"
            .into(),
        input: json!({"data":{"value":"x"},"variables":{}}),
        steps: 0,
    }];
    for (name, count, durable) in [
        ("chain_1", 1, false),
        ("chain_1_durable", 1, true),
        ("chain_10", 10, false),
        ("chain_100", 100, false),
        ("chain_100_durable", 100, true),
    ] {
        cases.push(Case {
            name,
            source: chain(count, durable),
            input: json!({"data":{},"variables":{}}),
            steps: count,
        });
    }
    cases.push(Case {
        name: "split_100",
        source: "(ns baseline.split (:require [runtara.core :as wf]))\n\
                 (def config {:name \"split\" :durable false})\n\
                 (defn run [data]\n  (let [all (mapv (fn [x] (let [r (wf/rand)] r)) (:items data))] all))"
            .into(),
        input: json!({"data":{"items":vec![0;100]},"variables":{}}),
        steps: 100,
    });
    // Pure work and no step: what an expression costs where it is evaluated
    // today, by the walker inside the guest.
    cases.push(Case {
        name: "pure_reduce_10000",
        source: "(ns baseline.reduce)\n(def config {:name \"reduce\" :durable false})\n\
                 (defn run [data]\n  {:sum (reduce (fn [acc x] (+ acc (* x x))) 0 (range 10000))\n   \
                 :evens (count (filter (fn [x] (= 0 (mod x 2))) (range 10000)))})"
            .into(),
        input: json!({"data":{},"variables":{}}),
        steps: 0,
    });
    cases.push(Case {
        name: "payload_1mib",
        source: "(ns baseline.payload)\n(def config {:name \"payload\" :durable false})\n\
                 (defn run [data] {:result (:value data)})"
            .into(),
        input: json!({"data":{"value":"x".repeat(1024 * 1024)},"variables":{}}),
        steps: 0,
    });
    cases
}

async fn run(
    executor: &WorkflowExecutor,
    pre: &wasmtime::component::InstancePre<runtara_component_host::workflow::WorkflowState>,
    host: Arc<CapturingRuntimeHost>,
    input: &[u8],
) -> (Vec<u8>, u64) {
    let result = executor
        .execute_invoke(
            pre,
            WorkflowRunSpec {
                trusted_instance: None,
                trusted_tenant: None,
                env: HashMap::new(),
                stderr: None,
                timeout: Duration::from_secs(60),
                cancel: None,
                limits: Default::default(),
                runtime: Some(host),
            },
            input.to_vec(),
        )
        .await;
    match result.exit {
        InvokeExit::Completed(bytes) => (bytes, result.memory_peak_bytes),
        other => panic!("baseline did not complete: {other:?}"),
    }
}

#[test]
#[ignore = "manual release benchmark; requires staged release components"]
#[allow(clippy::assertions_on_constants)]
fn lisp_performance_baseline() {
    assert!(!cfg!(debug_assertions), "benchmark requires --release");
    let components = shared_components_dir();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();
    let engine = runtara_component_host::build_engine(&EngineConfig {
        cache_dir: None,
        ..Default::default()
    })
    .unwrap();
    let executor = WorkflowExecutor::new(engine.clone()).unwrap();
    let ticker_engine = engine.clone();
    let ticker = runtime.spawn(async move {
        let mut tick = tokio::time::interval(runtara_component_host::EPOCH_TICK);
        loop {
            tick.tick().await;
            ticker_engine.increment_epoch();
        }
    });
    let mut reports = Vec::new();
    for case in cases() {
        let input = serde_json::to_vec(&case.input).unwrap();
        let mut build_times = Vec::new();
        let mut native_times = Vec::new();
        let mut final_pre = None;
        let mut sizes = Value::Null;
        for _ in 0..3 {
            let temp = tempfile::tempdir().unwrap();
            let start = Instant::now();
            let compiled = compile_lisp_workflow(
                &case.source,
                &HashMap::new(),
                LispCompileOptions {
                    output_dir: temp.path().join("build"),
                    runtime_components_dir: components.clone(),
                    agents_dirs: Vec::new(),
                    workflow_id: case.name.to_string(),
                    tenant_id: "baseline".to_string(),
                    version: 1,
                    track_events: false,
                    stdlib: None,
                },
            )
            .unwrap_or_else(|e| panic!("{}: {e}\n{}", case.name, case.source));
            build_times.push(micros(start));
            let bytes = fs::read(&compiled.binary_path).unwrap();
            let start = Instant::now();
            let component = wasmtime::component::Component::new(&engine, &bytes).unwrap();
            native_times.push(micros(start));
            let pre = runtime
                .block_on(executor.prepare_precompiled(component.clone()))
                .unwrap();
            let gzip = Command::new("gzip")
                .args(["-n", "-c"])
                .arg(&compiled.binary_path)
                .output()
                .expect("gzip installed");
            sizes = json!({"workflow_wasm_bytes":bytes.len(),
                "workflow_wasm_gzip_bytes":gzip.stdout.len(),
                "serialized_native_bytes":component.serialize().unwrap().len()});
            final_pre = Some(pre);
        }
        let pre = final_pre.unwrap();
        let mut warm = Vec::new();
        let mut peaks = Vec::new();
        let n = if case.steps >= 100 || input.len() > 65536 {
            30
        } else {
            100
        };
        let mut checkpoints = 0;
        for i in 0..n + 5 {
            let (host, _rx) = wasm_performance_baseline::host();
            let start = Instant::now();
            let (_, peak) =
                runtime.block_on(run(&executor, pre.instance_pre(), host.clone(), &input));
            let elapsed = micros(start);
            checkpoints = host.state.checkpoints.lock().unwrap().len();
            if i >= 5 {
                warm.push(elapsed);
                peaks.push(peak);
            }
        }
        reports.push(
            json!({"name":case.name,"steps":case.steps,"input_bytes":input.len(),
            "sizes":sizes,"source_to_wasm":stats(build_times),"native_compile":stats(native_times),
            "run":stats(warm),"largest_guest_memory_bytes":peaks.into_iter().max(),
            "checkpoint_count":checkpoints}),
        );
    }
    // The same cases compiled by the Runtara Lisp compiler to a core module
    // and run by the module host. Every effect is recorded there: there is
    // no run that is not durable.
    let module_reports = module_reports(&runtime, &engine, &components);
    ticker.abort();
    let _ = runtime.block_on(ticker);
    println!(
        "LISP_MODULE_JSON={}",
        json!({"format_version":1,"backend":"runtara-compiler core module","profile":"release",
        "os":std::env::consts::OS,"arch":std::env::consts::ARCH,"reports":module_reports})
    );
    println!(
        "LISP_BASELINE_JSON={}",
        json!({"format_version":1,"backend":"direct-wasm, stdlib as the environment decides","profile":"release",
        "os":std::env::consts::OS,"arch":std::env::consts::ARCH,"workers":4,"disk_cache":false,
        "runtime":"in-memory CapturingRuntimeHost; no database, network or queue","reports":reports})
    );
}

/// No agent: the baseline's cases call none.
struct NoAgents;

#[async_trait::async_trait]
impl runtara_component_host::lisp_effects::AgentCalls for NoAgents {
    fn has_agent(&self, _: &str) -> bool {
        false
    }

    async fn call(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: Value,
        _: Option<String>,
        _: Duration,
    ) -> Result<runtara_component_host::dispatcher::AgentEnded, String> {
        Err("the baseline has no agents".into())
    }
}

fn module_reports(
    runtime: &tokio::runtime::Runtime,
    engine: &Arc<wasmtime::Engine>,
    components: &Path,
) -> Vec<Value> {
    use runtara_component_host::lisp_effects::RuntaraEffects;
    use runtara_component_host::lisp_module::{LispModuleExecutor, LispModuleRun};
    use runtara_workflows::lisp_module::{RUNTIME_MODULE_FILE, compile_lisp_module};

    let built = workspace_root()
        .join("target/wasm32-unknown-unknown/lisp-module")
        .join(RUNTIME_MODULE_FILE);
    let runtime_module = [components.join(RUNTIME_MODULE_FILE), built]
        .iter()
        .find_map(|path| fs::read(path).ok())
        .expect("Runtara's runtime module is built");
    let catalog = runtara_dsl::agent_meta::AgentCatalog::new();
    let executor = LispModuleExecutor::new(engine.clone());
    let mut reports = Vec::new();
    for case in cases() {
        let input = serde_json::to_vec(&case.input).unwrap();
        let mut build_times = Vec::new();
        let mut native_times = Vec::new();
        let mut prepared = None;
        let mut sizes = Value::Null;
        for _ in 0..3 {
            let start = Instant::now();
            let compiled = compile_lisp_module(&case.source, &catalog, &runtime_module)
                .unwrap_or_else(|e| panic!("{}: {e}\n{}", case.name, case.source));
            build_times.push(micros(start));
            let start = Instant::now();
            let module = wasmtime::Module::new(engine, &compiled.module).unwrap();
            native_times.push(micros(start));
            let temp = tempfile::NamedTempFile::new().unwrap();
            fs::write(temp.path(), &compiled.module).unwrap();
            let gzip = Command::new("gzip")
                .args(["-n", "-c"])
                .arg(temp.path())
                .output()
                .expect("gzip installed");
            sizes = json!({"workflow_wasm_bytes":compiled.module.len(),
                "workflow_wasm_gzip_bytes":gzip.stdout.len(),
                "serialized_native_bytes":module.serialize().unwrap().len()});
            prepared = Some(executor.prepare(&compiled.module).unwrap());
        }
        let prepared = prepared.unwrap();
        let mut warm = Vec::new();
        let mut peaks = Vec::new();
        let n = if case.steps >= 100 || input.len() > 65536 {
            30
        } else {
            100
        };
        let mut checkpoints = 0;
        for i in 0..n + 5 {
            let (host, _rx) = wasm_performance_baseline::host();
            let start = Instant::now();
            let result = runtime.block_on(executor.execute(
                &prepared,
                LispModuleRun {
                    effects: Arc::new(RuntaraEffects {
                        runtime: host.clone(),
                        agents: Arc::new(NoAgents),
                        tenant_id: "baseline".into(),
                        default_agent_timeout: Duration::from_secs(30),
                    }),
                    runtime: host.clone(),
                    input: input.clone(),
                    timeout: Duration::from_secs(60),
                    memory_max_bytes: 1 << 30,
                },
            ));
            let elapsed = micros(start);
            assert!(
                matches!(result.exit, InvokeExit::Completed(_)),
                "{}: {:?}",
                case.name,
                result.exit
            );
            checkpoints = host.state.checkpoints.lock().unwrap().len();
            if i >= 5 {
                warm.push(elapsed);
                peaks.push(result.memory_peak_bytes);
            }
        }
        reports.push(
            json!({"name":case.name,"steps":case.steps,"input_bytes":input.len(),
            "sizes":sizes,"source_to_wasm":stats(build_times),"native_compile":stats(native_times),
            "run":stats(warm),"largest_guest_memory_bytes":peaks.into_iter().max(),
            "checkpoint_count":checkpoints}),
        );
    }
    reports
}

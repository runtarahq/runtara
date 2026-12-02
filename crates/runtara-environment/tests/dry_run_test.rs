// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Dry runs on the embedded runner: Lisp workflows compiled as deploy compiles
//! them, with the mock agent in place of every agent not kept real, run
//! through `Runner::test_elsewhere` with a `DryRunSetup`.
//!
//! Needs the built components (`scripts/build-agent-components.sh`):
//! `RUNTARA_AGENT_COMPONENTS_DIR`, else `target/wasm32-wasip2/release`. No
//! database: the runner's persistence is core's in-memory one, and a dry run
//! writes nothing to it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use runtara_artifact_store::{ArtifactStore, FilesystemArtifactStore};
use runtara_environment::runner::{
    DryRunCapability, DryRunSetup, DryRunTraceEntry, EmbeddedWasmRunner, Runner, TestElsewhere,
    TestedElsewhere, UnmockedMode, WorkflowRunnerConfig,
};
use runtara_workflows::compile_request::{
    DryRunCompile, LispCompilationInput, compile_lisp_workflow_direct,
};
use runtara_workflows::direct_wasm::DirectStdlibMode;
use serde_json::{Value, json};

fn components_dir() -> PathBuf {
    std::env::var_os("RUNTARA_AGENT_COMPONENTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/wasm32-wasip2/release")
        })
}

struct Harness {
    runner: Arc<EmbeddedWasmRunner>,
    artifacts: Arc<FilesystemArtifactStore>,
    dir: tempfile::TempDir,
}

fn harness() -> Harness {
    let dir = tempfile::tempdir().expect("tempdir");
    let artifacts = Arc::new(FilesystemArtifactStore::new(dir.path().join("artifacts")));
    let persistence: Arc<dyn runtara_core::persistence::Persistence> =
        Arc::new(runtara_core::persistence::memory::InMemoryPersistence::new());
    let runner = EmbeddedWasmRunner::new(
        WorkflowRunnerConfig {
            data_dir: dir.path().join("data"),
            default_timeout: Duration::from_secs(60),
            skip_cert_verification: false,
        },
        persistence,
        artifacts.clone(),
    )
    .expect("embedded runner");
    Harness {
        runner: Arc::new(runner),
        artifacts,
        dir,
    }
}

impl Harness {
    /// Compile `source` for a dry run keeping `real` agents real, and store it.
    ///
    /// A dry-run build is made the way in use. Compiled by the Runtara Lisp
    /// compiler (`RUNTARA_LISP_LOWERING=module`, `docs/lisp-module.md`) one
    /// is refused, which is checked here, and the build is then made the way
    /// in use, so that what a dry run does is tested whatever the switch
    /// says.
    async fn build(&self, source: &str, real: &[&str]) -> runtara_artifact_store::Digest {
        use runtara_workflows::lisp_module::LispLowering;
        let dry_run = DryRunCompile {
            real_agents: real.iter().map(|agent| agent.to_string()).collect(),
        };
        if LispLowering::current() == LispLowering::Module {
            let refused = self
                .compile(source, Some(dry_run.clone()))
                .expect_err("a dry-run build is refused under the module lowering");
            assert_eq!(refused.kind(), std::io::ErrorKind::Unsupported, "{refused}");
        }
        let built = LispLowering::Manifest
            .scope(|| self.compile(source, Some(dry_run)))
            .expect("the dry-run build compiles");
        self.store(&built).await
    }

    /// Compile `source` as deploy compiles it, in the lowering the process
    /// is set to, and store it.
    async fn build_for_a_run(&self, source: &str) -> runtara_artifact_store::Digest {
        let built = self.compile(source, None).expect("the workflow compiles");
        self.store(&built).await
    }

    fn compile(
        &self,
        source: &str,
        dry_run: Option<DryRunCompile>,
    ) -> std::io::Result<runtara_workflows::NativeCompilationResult> {
        let components = components_dir();
        let catalog = runtara_dsl::agent_meta::AgentCatalog::from_meta_dir(&components)
            .expect("the built agents' catalog");
        let output = self
            .dir
            .path()
            .join(format!("build-{}", uuid::Uuid::new_v4().simple()));
        compile_lisp_workflow_direct(
            LispCompilationInput {
                tenant_id: "tenant-dry".into(),
                workflow_id: "dry".into(),
                version: 1,
                lisp_source: source.to_owned(),
                track_events: false,
                child_workflows: Vec::new(),
                agent_catalog: Some(Arc::new(catalog)),
                agent_slug: None,
                dry_run,
            },
            runtara_workflows::DirectWorkflowCompileOptions {
                output_dir: output,
                components_dir: components,
                extra_component_dirs: Vec::new(),
                source_checksum: None,
                stdlib: Some(DirectStdlibMode::Fused),
            },
        )
    }

    async fn store(
        &self,
        built: &runtara_workflows::NativeCompilationResult,
    ) -> runtara_artifact_store::Digest {
        let bytes = std::fs::read(&built.binary_path).expect("the composed workflow");
        self.artifacts
            .put(&bytes)
            .await
            .expect("store the artifact")
    }

    async fn run(
        &self,
        artifact: runtara_artifact_store::Digest,
        data: Value,
        setup: Option<DryRunSetup>,
    ) -> Result<TestedElsewhere, String> {
        self.runner
            .test_elsewhere(TestElsewhere {
                tenant_id: "tenant-dry".into(),
                artifact,
                input: serde_json::to_vec(&json!({"data": data, "variables": {}})).unwrap(),
                acts_for_tenant: false,
                memory_bytes: 256 * 1024 * 1024,
                timeout: Duration::from_secs(60),
                initial_state: None,
                track_events: false,
                dry_run: setup,
            })
            .await
            .expect("the embedded runner runs calls with no run")
    }
}

fn setup(mocks: Value) -> DryRunSetup {
    DryRunSetup {
        mocks: mocks.as_object().cloned().unwrap_or_default(),
        clock_ms: 1_700_000_000_000,
        seed: 42,
        unmocked: UnmockedMode::Error,
        capabilities: BTreeMap::new(),
        child_workflows: BTreeMap::new(),
    }
}

fn completed(tested: TestedElsewhere) -> (Value, Vec<DryRunTraceEntry>) {
    match tested {
        TestedElsewhere::Completed {
            output,
            dry_run_trace,
            ..
        } => (
            serde_json::from_slice(&output).expect("the output is JSON"),
            dry_run_trace,
        ),
        TestedElsewhere::Failed {
            code,
            message,
            dry_run_trace,
        } => panic!("the dry run failed: {code}: {message}\ntrace: {dry_run_trace:?}"),
    }
}

const HASH_ONE: &str = r#"(ns dry.value
  (:require [runtara.core :as wf]
            [crypto :as crypto]))

(defn run [data]
  (let [digest (crypto/hash {:data (:text data) :algorithm "sha256"})]
    {:hash (:hash digest)}))"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_value_mock_answers_the_agent_call() {
    let h = harness();
    let artifact = h.build(HASH_ONE, &[]).await;
    let tested = h
        .run(
            artifact,
            json!({"text": "abc"}),
            Some(setup(
                json!({"digest": {"hash": "mocked", "algorithm": "sha256"}}),
            )),
        )
        .await
        .unwrap();
    let (output, trace) = completed(tested);
    assert_eq!(output["hash"], "mocked", "{output}");
    assert_eq!(trace.len(), 1, "{trace:?}");
    assert_eq!(trace[0].key, "digest");
    assert_eq!(trace[0].kind, "agent");
    assert_eq!(trace[0].mocked, "value");
    assert_eq!(
        trace[0].input,
        json!({"data": "abc", "algorithm": "sha256"})
    );
}

/// A workflow that is no dry run, compiled in the lowering the process is
/// set to, runs on the embedded runner: under `RUNTARA_LISP_LOWERING=module`
/// that is an artifact of the Runtara Lisp compiler, run unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workflow_compiled_as_deploy_compiles_it_runs_on_the_embedded_runner() {
    let h = harness();
    let artifact = h.build_for_a_run(HASH_ONE).await;
    let tested = h.run(artifact, json!({"text": "abc"}), None).await.unwrap();
    let (output, trace) = completed(tested);
    assert_eq!(
        output["hash"], "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "{output}"
    );
    assert!(trace.is_empty(), "{trace:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dry_run_build_does_not_run_as_a_normal_call() {
    let h = harness();
    let artifact = h.build(HASH_ONE, &[]).await;
    let refused = h.run(artifact, json!({"text": "abc"}), None).await;
    let error = refused.expect_err("only a dry run links the mocks");
    assert!(error.contains("dry-run"), "{error}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_function_mock_answers_each_split_item() {
    let h = harness();
    let artifact = h
        .build(
            r#"(ns dry.split
  (:require [runtara.core :as wf]
            [crypto :as crypto]))

(defn run [data]
  (let [hashes ^{:parallelism 4} (mapv (fn [item] (let [h (crypto/hash {:data item :algorithm "md5"})]
                     (:hash h))) (:items data))]
    {:hashes hashes}))"#,
            &[],
        )
        .await;
    let tested = h
        .run(
            artifact,
            json!({"items": ["a", "b", "c"]}),
            Some(setup(json!({
                "h": {"fn": "(fn [input] {:hash (str \"h-\" (:data input)) :algorithm (:algorithm input)})"}
            }))),
        )
        .await
        .unwrap();
    let (output, trace) = completed(tested);
    let text = output.to_string();
    for item in ["h-a", "h-b", "h-c"] {
        assert!(text.contains(item), "{item} in {output}");
    }
    let iterations: Vec<_> = trace.iter().map(|entry| entry.iteration).collect();
    assert_eq!(iterations, [Some(0), Some(1), Some(2)], "{trace:?}");
    assert!(
        trace
            .iter()
            .all(|entry| entry.key == "h" && entry.mocked == "fn")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_error_mock_is_caught_by_wf_try() {
    let h = harness();
    let artifact = h
        .build(
            r#"(ns dry.try
  (:require [runtara.core :as wf]
            [crypto :as crypto]))

(defn run [data]
  (try
    (fn []
      (let [digest (crypto/hash {:data "x" :algorithm "sha256"})]
        {:ok (:hash digest)}))
    (fn [err] {:caught (:code err) :message (:message err)})))"#,
            &[],
        )
        .await;
    let tested = h
        .run(
            artifact,
            json!({}),
            Some(setup(json!({
                "digest": {"error": {"code": "UPSTREAM_DOWN", "message": "the store is down"}}
            }))),
        )
        .await
        .unwrap();
    let (output, trace) = completed(tested);
    assert!(
        output.to_string().contains("UPSTREAM_DOWN"),
        "the handler sees the mocked error: {output}"
    );
    assert_eq!(trace[0].mocked, "error");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unmocked_effect_fails_the_run_by_default() {
    let h = harness();
    let artifact = h.build(HASH_ONE, &[]).await;
    let tested = h
        .run(artifact, json!({"text": "abc"}), Some(setup(json!({}))))
        .await
        .unwrap();
    let TestedElsewhere::Failed { code, message, .. } = tested else {
        panic!("an unmocked effect fails the run: {tested:?}");
    };
    assert_eq!(code, "DRY_RUN_UNMOCKED");
    assert!(message.contains("digest"), "{message}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unmocked_effect_is_synthesized_when_asked() {
    let h = harness();
    let artifact = h.build(HASH_ONE, &[]).await;
    let mut setup = setup(json!({}));
    setup.unmocked = UnmockedMode::Synthesize;
    setup.capabilities.insert(
        "crypto/hash".into(),
        DryRunCapability {
            input_schema: None,
            output_schema: Some(json!({
                "type": "object", "required": ["hash"],
                "properties": {"hash": {"type": "string"}}
            })),
            example_output: Some(json!({"hash": "example-hash", "algorithm": "sha256"})),
            has_side_effects: false,
        },
    );
    let tested = h
        .run(artifact, json!({"text": "abc"}), Some(setup))
        .await
        .unwrap();
    let (output, trace) = completed(tested);
    assert_eq!(output["hash"], "example-hash", "{output}");
    assert_eq!(trace[0].mocked, "synthesized");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_kept_real_runs_for_real() {
    let h = harness();
    let artifact = h.build(HASH_ONE, &["crypto"]).await;
    let mut setup = setup(json!({}));
    setup.unmocked = UnmockedMode::Real;
    let tested = h
        .run(artifact, json!({"text": "abc"}), Some(setup))
        .await
        .unwrap();
    let (output, trace) = completed(tested);
    assert_eq!(
        output["hash"], "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "the real agent hashed it: {output}"
    );
    assert!(trace.is_empty(), "a real call is not mocked: {trace:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_input_that_breaks_its_schema_is_reported_not_failed() {
    let h = harness();
    let artifact = h.build(HASH_ONE, &[]).await;
    let mut setup = setup(json!({"digest": {"hash": 7}}));
    setup.capabilities.insert(
        "crypto/hash".into(),
        DryRunCapability {
            input_schema: Some(json!({
                "type": "object", "required": ["data", "algorithm"],
                "properties": {"data": {"type": "string"},
                               "algorithm": {"enum": ["sha512"]}}
            })),
            output_schema: Some(json!({
                "type": "object", "properties": {"hash": {"type": "string"}}
            })),
            example_output: None,
            has_side_effects: false,
        },
    );
    let tested = h
        .run(artifact, json!({"text": "abc"}), Some(setup))
        .await
        .unwrap();
    let (output, trace) = completed(tested);
    assert_eq!(output["hash"], 7);
    assert_eq!(trace[0].input_check.len(), 1, "{:?}", trace[0].input_check);
    assert!(trace[0].input_check[0].starts_with("$.algorithm"));
    assert_eq!(
        trace[0].output_check,
        ["$.hash: expected string, got integer"]
    );
}

const JOURNAL: &str = r#"(ns dry.journal
  (:require [runtara.core :as wf]))

(defn run [_]
  (let [t (wf/now)
        die (wf/rand-int 1000000)
        id (wf/random-uuid)
        x (wf/rand)]
    {:t t :die die :id id :x x}))"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_same_clock_and_seed_give_the_same_run() {
    let h = harness();
    let artifact = h.build(JOURNAL, &[]).await;
    let (first, first_trace) = completed(
        h.run(artifact.clone(), json!({}), Some(setup(json!({}))))
            .await
            .unwrap(),
    );
    let (second, second_trace) = completed(
        h.run(artifact.clone(), json!({}), Some(setup(json!({}))))
            .await
            .unwrap(),
    );
    assert_eq!(first, second, "same clock and seed, same values");
    assert_eq!(first_trace, second_trace);
    assert_eq!(first["t"], 1_700_000_000_000_u64, "{first}");
    assert!(first_trace.iter().any(|entry| entry.kind == "journal"));

    let mut other = setup(json!({}));
    other.seed = 43;
    let (third, _) = completed(h.run(artifact, json!({}), Some(other)).await.unwrap());
    assert_eq!(third["t"], first["t"]);
    assert_ne!(third["id"], first["id"], "another seed draws otherwise");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signal_takes_its_mock_as_the_response() {
    let h = harness();
    let artifact = h
        .build(
            r#"(ns dry.signal
  (:require [runtara.core :as wf]))

(defn run [data]
  (let [decision (wf/wait-for-signal
                   {:timeout-ms 86400000
                    :response-schema {:approved {:type :boolean :required true}}})]
    {:approved (:approved decision)}))"#,
            &[],
        )
        .await;
    let tested = h
        .run(
            artifact,
            json!({}),
            Some(setup(json!({"decision": {"approved": true}}))),
        )
        .await
        .unwrap();
    let (output, trace) = completed(tested);
    assert_eq!(output["approved"], true, "{output}");
    let signal = trace
        .iter()
        .find(|entry| entry.kind == "signal")
        .expect("the signal is in the trace");
    assert_eq!(signal.key, "decision");
    assert!(signal.output_check.is_empty(), "{signal:?}");
}

/// A wait's mock `{"error": {"code": "WAIT_TIMEOUT"}}` times it out, as its deadline would:
/// the run sees `WAIT_TIMEOUT`, so a wait's `:on-timeout` value is what it gives.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signal_mocked_to_time_out_gives_its_on_timeout_value() {
    let h = harness();
    let artifact = h
        .build(
            r#"(ns dry.timeout
  (:require [runtara.core :as wf]))

(defn run [data]
  (let [decision (wf/wait-for-signal
                   {:timeout-ms 86400000
                    :response-schema {:approved {:type :boolean :required true}}
                    :on-timeout {:approved true :auto true}})]
    decision))"#,
            &[],
        )
        .await;
    let tested = h
        .run(
            artifact,
            json!({}),
            Some(setup(
                json!({"decision": {"error": {"code": "WAIT_TIMEOUT"}}}),
            )),
        )
        .await
        .unwrap();
    let (output, trace) = completed(tested);
    assert_eq!(output, json!({"approved": true, "auto": true}));
    let signal = trace
        .iter()
        .find(|entry| entry.kind == "signal")
        .expect("the signal is in the trace");
    assert_eq!(signal.mocked, "timeout", "{signal:?}");
}

/// Any other error is not a way a wait ends: its mock is refused, naming the two it may be.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signal_mocked_with_another_error_is_refused() {
    let h = harness();
    let artifact = h
        .build(
            r#"(ns dry.badmock
  (:require [runtara.core :as wf]))

(defn run [data]
  (let [decision (wf/wait-for-signal {:timeout-ms 86400000})]
    decision))"#,
            &[],
        )
        .await;
    let tested = h
        .run(
            artifact,
            json!({}),
            Some(setup(json!({"decision": {"error": {"code": "BOOM"}}}))),
        )
        .await
        .unwrap();
    let TestedElsewhere::Failed { code, message, .. } = tested else {
        panic!("another error is refused: {tested:?}");
    };
    assert_eq!(code, "DRY_RUN_BAD_MOCK");
    assert!(message.contains("WAIT_TIMEOUT"), "{message}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wait_for_instances_settles_from_its_mock() {
    let h = harness();
    let artifact = h
        .build(
            r#"(ns dry.instances
  (:require [runtara.core :as wf]))

(def config
  {:name "Wait for children"
   :durable true
   :inputs {:ids {:type :array :required true}}})

(defn run [data]
  (let [settled (wf/wait-for-instances (:ids data) {:mode :all})]
    {:resolution (:resolution settled)
     :outputs (mapv (fn [f] (:output f)) (:finished settled))}))"#,
            &[],
        )
        .await;
    let ids = json!(["child-a", "child-b"]);

    // One output per waited-on run, in the request's order.
    let tested = h
        .run(
            artifact.clone(),
            json!({"ids": ids}),
            Some(setup(json!({"settled": [{"n": 1}, {"n": 2}]}))),
        )
        .await
        .unwrap();
    let (output, trace) = completed(tested);
    assert_eq!(output["resolution"], "satisfied", "{output}");
    assert_eq!(output["outputs"], json!([{"n": 1}, {"n": 2}]), "{output}");
    let wait = trace
        .iter()
        .find(|entry| entry.kind == "wait-instances")
        .expect("the wait is in the trace");
    assert_eq!(wait.key, "settled");
    assert_eq!(wait.mocked, "value");

    // The step's own shape: a failed child is reported, not raised.
    let tested = h
        .run(
            artifact,
            json!({"ids": ids}),
            Some(setup(json!({"settled": {"finished": [
                {"status": "completed", "output": {"n": 1}},
                {"status": "failed", "error": {"code": "BOOM"}}
            ]}}))),
        )
        .await
        .unwrap();
    let (output, _) = completed(tested);
    assert_eq!(output["outputs"], json!([{"n": 1}, null]), "{output}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delay_completes_at_once() {
    let h = harness();
    let artifact = h
        .build(
            r#"(ns dry.delay
  (:require [runtara.core :as wf]))

(defn run [_]
  (let [before (wf/now)
        _ (wf/delay 3600000 {:id "pause"})
        after (wf/now)]
    {:before before :after after}))"#,
            &[],
        )
        .await;
    let started = Instant::now();
    let (output, trace) = completed(
        h.run(artifact, json!({}), Some(setup(json!({}))))
            .await
            .unwrap(),
    );
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "an hour's delay takes no time"
    );
    let before = output["before"].as_u64().expect("before");
    let after = output["after"].as_u64().expect("after");
    assert_eq!(before, 1_700_000_000_000);
    assert!(after >= before + 3_600_000, "{output}");
    assert!(
        trace
            .iter()
            .any(|entry| entry.kind == "delay" && entry.key == "pause"),
        "{trace:?}"
    );
}

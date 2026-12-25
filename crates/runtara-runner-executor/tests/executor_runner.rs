// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The whole path of a run on an executor, with nothing faked but the
//! database: real executors tell the server's run channel they are here,
//! runtara's provider runner places the probe workflow with one of them over
//! mutual TLS, the executor fetches the workflow, a real `runtara-run`
//! (sandboxed on Linux) runs it, and its workflow API calls come back over
//! the run channel to the launch's real router.
//!
//! Needs the probe component (`scripts/build-agent-components.sh`) and the
//! runner: `cargo build -p runtara-run`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use runtara_artifact_store::{ArtifactStore, FilesystemArtifactStore};
use runtara_core::domain::InstanceStatus;
use runtara_core::persistence::Persistence;
use runtara_core::persistence::memory::InMemoryPersistence;
use runtara_environment::runner::{
    HostServices, LaunchOptions, Provider, ProviderEnd, RunExitReport, Runner, RunnerError,
    RunnerHandle, RunnerParts,
};
use runtara_runner_executor::registry::Registry;
use serde_json::{Value, json};

fn probe() -> Vec<u8> {
    let path = std::env::var_os("RUNTARA_WORKFLOW_API_PROBE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/wasm32-wasip2/release/runtara_workflow_api_probe.wasm")
        });
    std::fs::read(&path).unwrap_or_else(|_| {
        panic!(
            "missing {}: build runtara-workflow-api-probe for wasm32-wasip2",
            path.display()
        )
    })
}

fn run_binary() -> PathBuf {
    let path = std::env::var_os("RUNTARA_EXECUTOR_RUN_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .with_file_name("runtara-run")
        });
    assert!(
        path.exists(),
        "missing {}: cargo build -p runtara-run",
        path.display()
    );
    path
}

/// One executor of a deployment.
struct AnExecutor {
    runs: Arc<runtara_executor::runs::Runs>,
    registrar: Arc<runtara_executor::registration::Registrars>,
    state: PathBuf,
    serving: tokio::task::JoinHandle<()>,
}

impl AnExecutor {
    /// Whether it holds a compiled workflow.
    fn holds_a_workflow(&self) -> bool {
        std::fs::read_dir(self.state.join("compiled"))
            .map(|tenants| tenants.count() > 0)
            .unwrap_or(false)
    }
}

struct Deployment {
    runner: Arc<dyn Runner>,
    persistence: Arc<dyn Persistence>,
    workflow: runtara_artifact_store::Digest,
    artifacts: Arc<FilesystemArtifactStore>,
    registry: Arc<Registry>,
    executors: Vec<AnExecutor>,
    executor_tls: PathBuf,
    run_channel: std::net::SocketAddr,
    dir: tempfile::TempDir,
}

/// A server and one executor that takes four runs at once.
async fn deployment() -> Deployment {
    deployment_of(&[4]).await
}

/// A server and an executor for each of `max_runs`, all registered.
async fn deployment_of(max_runs: &[usize]) -> Deployment {
    let mut deployment = deployment_grouped(Vec::new()).await;
    for max_runs in max_runs {
        deployment.add_executor(*max_runs).await;
    }
    deployment
}

/// A server that places by `groups`, and no executor yet.
async fn deployment_grouped(
    groups: Vec<runtara_runner_executor::registry::PlacementGroup>,
) -> Deployment {
    let dir = tempfile::tempdir().unwrap();
    let server_tls = dir.path().join("server-tls");
    let executor_tls = dir.path().join("executor-tls");
    runtara_executor::pki::init(&server_tls, &executor_tls, None, false).unwrap();

    // A port for the run channel: taken, read and given back.
    let run_channel = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let prepared = runtara_runner_executor::prepare(runtara_runner_executor::Config {
        tls_dir: server_tls,
        run_channel_listen: run_channel,
        run_channel_endpoint: format!("https://{run_channel}"),
        runner_limit: 4,
        warm_compilers: None,
        prewarm: false,
        placement_groups: groups,
        guest: None,
    })
    .await
    .unwrap();

    let persistence: Arc<dyn Persistence> = Arc::new(InMemoryPersistence::new());
    let artifacts = Arc::new(FilesystemArtifactStore::new(dir.path().join("artifacts")));
    let workflow = artifacts.put(&probe()).await.unwrap();
    let runner = (prepared.factory)(RunnerParts {
        persistence: persistence.clone(),
        event_observer: None,
        services: HostServices::default(),
        artifacts: artifacts.clone(),
    })
    .unwrap();
    Deployment {
        runner,
        persistence,
        workflow,
        artifacts,
        registry: prepared.executors,
        executors: Vec::new(),
        executor_tls,
        run_channel,
        dir,
    }
}

impl Deployment {
    /// Starts another executor and waits until the server has heard from it.
    async fn add_executor(&mut self, max_runs: usize) {
        self.add_named_executor(max_runs, None).await;
    }

    /// Starts another executor, known to placement groups as `name`, and
    /// waits until the server has heard from it.
    async fn add_named_executor(&mut self, max_runs: usize, name: Option<&str>) {
        self.add_runner(max_runs, name, false).await;
    }

    /// Starts another executor, pulling its calls when `pull`, and waits
    /// until the server has heard from it.
    async fn add_runner(&mut self, max_runs: usize, name: Option<&str>, pull: bool) {
        let state = self
            .dir
            .path()
            .join(format!("executor-state-{}", self.executors.len()));
        let executor = runtara_executor::Executor::bind(&runtara_executor::Config {
            listen: "127.0.0.1:0".parse().unwrap(),
            tls_dir: self.executor_tls.clone(),
            server_url: format!("https://{}", self.run_channel),
            advertise_url: None,
            state_dir: state.clone(),
            max_runs,
            run_binary: run_binary(),
            no_landlock: std::env::var_os("RUNTARA_RUN_TEST_NO_LANDLOCK").is_some(),
            unsandboxed: !cfg!(target_os = "linux"),
            name: name.map(str::to_owned),
            pull,
        })
        .await
        .unwrap();
        let (runs, registrar) = (executor.runs(), executor.registrar());
        let serving = tokio::spawn(executor.serve());
        let boot = registrar.boot().to_owned();
        tokio::time::timeout(Duration::from_secs(20), async {
            while self.registry.get(&boot).is_none() || !runs.told() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the executor registers and is told what it serves");
        self.executors.push(AnExecutor {
            runs,
            registrar,
            state,
            serving,
        });
    }

    /// Launches the probe in `mode` as `instance`.
    async fn launch(&self, instance: &str, mode: &str, timeout: Duration) -> RunnerHandle {
        self.launch_as(instance, "tenant-x", mode, timeout).await
    }

    /// Launches the probe in `mode` as `instance` of `tenant`.
    async fn launch_as(
        &self,
        instance: &str,
        tenant: &str,
        mode: &str,
        timeout: Duration,
    ) -> RunnerHandle {
        self.try_launch_as(instance, tenant, mode, timeout)
            .await
            .unwrap()
    }

    /// Offers the probe in `mode` as `instance` of `tenant` to the runner,
    /// which may refuse it.
    async fn try_launch_as(
        &self,
        instance: &str,
        tenant: &str,
        mode: &str,
        timeout: Duration,
    ) -> Result<RunnerHandle, RunnerError> {
        let input = json!({"data": {"mode": mode, "from": "executor-test"}, "variables": {}});
        assert!(
            self.persistence
                .try_register_instance(instance, tenant, Some(&serde_json::to_vec(&input).unwrap()))
                .await
                .unwrap()
        );
        self.runner
            .try_launch_detached(&LaunchOptions {
                launch_id: format!("launch-{instance}"),
                instance_id: instance.into(),
                tenant_id: tenant.into(),
                workflow_digest: self.workflow.clone(),
                preparation_attempt: None,
                preparation_deadline: None,
                input: Value::Null,
                timeout,
                checkpoint_id: None,
                env: HashMap::new(),
                prepersisted_input: None,
                launch_kind: runtara_environment::launch_queue::LaunchKind::Start,
                start_gate: None,
                memory_limit_bytes: Some(64 * 1024 * 1024),
                permissions: None,
            })
            .await
    }

    async fn ended(&self, handle: &RunnerHandle) {
        tokio::time::timeout(
            Duration::from_secs(120),
            self.runner.wait_for_exit(handle, Duration::from_millis(50)),
        )
        .await
        .expect("the run ends");
    }

    /// Launches the probe in `mode` as `instance` and waits for it to end.
    async fn run(&self, instance: &str, mode: &str, timeout: Duration) {
        let handle = self.launch(instance, mode, timeout).await;
        self.ended(&handle).await;
    }

    /// Runs the probe to completion as `instance` of `tenant`.
    async fn complete_as(&self, instance: &str, tenant: &str) {
        let handle = self
            .launch_as(instance, tenant, "complete", Duration::from_secs(60))
            .await;
        self.ended(&handle).await;
        let (status, output) = self.status(instance).await;
        assert_eq!(status, InstanceStatus::Completed, "{instance}: {output:?}");
        assert_eq!(output.unwrap()["tenantId"], tenant);
    }

    async fn status(&self, instance: &str) -> (InstanceStatus, Option<Value>) {
        let record = self
            .persistence
            .get_instance(instance)
            .await
            .unwrap()
            .unwrap();
        let output = record
            .output
            .as_deref()
            .and_then(|output| serde_json::from_slice(output).ok());
        (record.status, output)
    }

    /// Waits until the executors hold `running` runs, in that order.
    async fn until_running(&self, running: &[usize]) {
        let now = || -> Vec<usize> {
            self.executors
                .iter()
                .map(|executor| executor.runs.running())
                .collect()
        };
        tokio::time::timeout(Duration::from_secs(30), async {
            while now() != running {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("expected {running:?} running, have {:?}", now()));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workflow_runs_on_the_executor_and_completes() {
    let deployment = deployment().await;
    assert_eq!(deployment.runner.runner_type(), "executor");
    deployment
        .run("inst-1", "complete", Duration::from_secs(60))
        .await;
    let (status, output) = deployment.status("inst-1").await;
    assert_eq!(status, InstanceStatus::Completed, "{output:?}");
    let output = output.unwrap();
    assert_eq!(output["instanceId"], "inst-1");
    assert_eq!(output["tenantId"], "tenant-x");
    assert_eq!(output["echo"]["from"], "executor-test");

    // Held by the executor now: a second run of the workflow starts at once.
    deployment
        .run("inst-2", "complete", Duration::from_secs(60))
        .await;
    assert_eq!(
        deployment.status("inst-2").await.0,
        InstanceStatus::Completed
    );

    // An executor that lost what it held fetches it again, though the server
    // staged the workflow moments ago.
    std::fs::remove_dir_all(deployment.executors[0].state.join("compiled")).unwrap();
    deployment
        .run("inst-3", "complete", Duration::from_secs(60))
        .await;
    assert_eq!(
        deployment.status("inst-3").await.0,
        InstanceStatus::Completed
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_guest_that_traps_fails_its_instance() {
    let deployment = deployment().await;
    deployment
        .run("inst-trap", "trap", Duration::from_secs(60))
        .await;
    let (status, _) = deployment.status("inst-trap").await;
    assert_eq!(status, InstanceStatus::Failed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_guest_that_never_ends_is_stopped_at_its_timeout() {
    let deployment = deployment().await;
    // `run` returns only once the runner says the launch ended.
    deployment
        .run("inst-spin", "spin", Duration::from_secs(2))
        .await;
    // Its process is gone from the executor. (What the instance becomes after
    // a timeout is the environment's to record, as for a local run.)
    deployment.until_running(&[0]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_its_executor_does_not_hold_is_lost() {
    let deployment = deployment().await;
    let provider = runtara_runner_executor::ExecutorProvider::new(deployment.registry.clone());
    let boot = deployment.executors[0].registrar.boot();
    for run in [format!("{boot}:no-such-run"), "no-such-executor:run".into()] {
        match provider.ended(&run, Duration::from_millis(50)).await {
            Some(ProviderEnd::Lost(_)) => {}
            other => panic!("expected {run} lost, got {other:?}"),
        }
    }
}

/// With nobody registered there is nowhere to run: the runner says so, and
/// a run is refused before it is placed, to stay queued: not failed, not
/// lost (which would spend one of its restarts).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_no_executor_a_run_is_refused_and_not_failed() {
    let mut deployment = deployment_of(&[]).await;
    assert!(deployment.runner.nowhere_to_run());
    assert!(matches!(
        deployment
            .try_launch_as(
                "inst-early",
                "tenant-x",
                "complete",
                Duration::from_secs(60)
            )
            .await,
        Err(RunnerError::NowhereToRun)
    ));
    assert_ne!(
        deployment.status("inst-early").await.0,
        InstanceStatus::Failed
    );
    // An executor that comes later is used without anything being told.
    deployment.add_executor(4).await;
    assert!(!deployment.runner.nowhere_to_run());
    deployment
        .run("inst-later", "complete", Duration::from_secs(60))
        .await;
    assert_eq!(
        deployment.status("inst-later").await.0,
        InstanceStatus::Completed
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runs_go_to_every_executor_and_each_fetches_the_workflow() {
    let deployment = deployment_of(&[4, 4]).await;
    for index in 0..6 {
        let instance = format!("inst-{index}");
        deployment
            .run(&instance, "complete", Duration::from_secs(60))
            .await;
        assert_eq!(
            deployment.status(&instance).await.0,
            InstanceStatus::Completed
        );
    }
    for executor in &deployment.executors {
        assert!(executor.holds_a_workflow());
    }
}

/// Two executors of one run each take two runs at once, the second without
/// waiting for the first executor's slot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_executor_is_passed_over_for_one_with_room() {
    let deployment = deployment_of(&[1, 1]).await;
    let started = std::time::Instant::now();
    let first = deployment
        .launch("inst-a", "spin", Duration::from_secs(4))
        .await;
    let second = deployment
        .launch("inst-b", "spin", Duration::from_secs(4))
        .await;
    deployment.until_running(&[1, 1]).await;
    // Well inside the 5 seconds a full executor would have had it wait.
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    deployment.ended(&first).await;
    deployment.ended(&second).await;
    deployment.until_running(&[0, 0]).await;
}

/// An executor that says it is stopping loses the runs it holds at once, and
/// only those.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_executor_that_leaves_loses_its_runs_and_no_others() {
    let deployment = deployment_of(&[1, 1]).await;
    let first = deployment
        .launch("inst-a", "spin", Duration::from_secs(60))
        .await;
    let second = deployment
        .launch("inst-b", "spin", Duration::from_secs(60))
        .await;
    deployment.until_running(&[1, 1]).await;

    let leaving = &deployment.executors[0];
    leaving.serving.abort();
    leaving.registrar.leave().await;
    assert_eq!(deployment.registry.active(), 1);

    // One of the two was there: it is lost, long before 30 seconds without
    // an answer would have said so. The other runs on.
    let lost = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            for handle in [&first, &second] {
                if !deployment.runner.is_running(handle).await {
                    return handle.clone();
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the run of the executor that left is lost");
    assert!(matches!(
        deployment.runner.take_exit_report(&lost).await,
        Some(RunExitReport::Lost { .. })
    ));
    let kept = if lost.handle_id == first.handle_id {
        &second
    } else {
        &first
    };
    assert!(deployment.runner.is_running(kept).await);
    assert_eq!(deployment.executors[1].runs.running(), 1);
    deployment.runner.stop(kept).await.unwrap();
    deployment.ended(kept).await;
}

/// An executor whose host is gone answers nothing. While the server still
/// counts it as here, a run offered to it goes to another within seconds:
/// it is not held for the whole call and then handed to recovery.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_executor_whose_host_is_gone_is_passed_over_soon() {
    let deployment = deployment().await;
    // Registered with all the room there is, at an address nothing is at.
    deployment
        .registry
        .register(
            "gone",
            "127.0.0.1".parse().unwrap(),
            &runtara_executor::protocol::Registration {
                address: Some("https://10.255.255.1:7443".to_owned()),
                port: 7443,
                max_runs: 1024,
                running: 0,
                name: None,
                pull: false,
                runner: None,
            },
        )
        .unwrap();
    let started = std::time::Instant::now();
    let handle = deployment
        .launch("inst-1", "complete", Duration::from_secs(60))
        .await;
    deployment.ended(&handle).await;
    assert_eq!(
        deployment.status("inst-1").await.0,
        InstanceStatus::Completed
    );
    assert!(deployment.runner.take_exit_report(&handle).await.is_none());
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
}

// ---- A compile placed on an executor (docs/compiler-on-an-executor.md) ----

/// The directory the built components are in.
fn components_dir() -> PathBuf {
    std::env::var_os("RUNTARA_AGENT_COMPONENTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/wasm32-wasip2/release")
        })
}

impl Deployment {}

// ---- Save-time validation placed on an executor ----

/// The validator that takes its request and gives its report over the
/// workflow API.
fn validator() -> Vec<u8> {
    let path = components_dir().join("runtara-validate-placed.wasm");
    std::fs::read(&path).unwrap_or_else(|_| {
        panic!(
            "missing {}: scripts/build-agent-components.sh builds it",
            path.display()
        )
    })
}

impl Deployment {
    /// Places a validation of `source` with an executor and answers its
    /// report.
    async fn validate_elsewhere(
        &self,
        source: &str,
    ) -> Result<runtara_workflows::ClosureValidationReport, String> {
        let validator = self.artifacts.put(&validator()).await.unwrap();
        let catalog = runtara_dsl::agent_meta::AgentCatalog::from_meta_dir(&components_dir())
            .expect("catalog");
        let request = runtara_workflows::ClosureValidationRequest {
            root_workflow_id: "placed".into(),
            catalog,
            lisp: runtara_workflows::LispClosureValidationInput {
                root_source: source.to_owned(),
                children: vec![],
            },
        };
        let answered = self
            .runner
            .compile_elsewhere(runtara_environment::runner::CompileElsewhere {
                tenant_id: "tenant-x".into(),
                compiler: validator,
                request: serde_json::to_vec(&request).unwrap(),
                components: Default::default(),
                memory_bytes: 256 * 1024 * 1024,
                timeout: Duration::from_secs(30),
                warm: false,
            })
            .await
            .expect("a runner over executors places guests")?;
        assert!(
            answered.made.is_none(),
            "a validator hands back no component"
        );
        serde_json::from_slice(&answered.outcome).map_err(|error| error.to_string())
    }
}

/// The validator runs as a guest of `runtara-run` on an executor, is given
/// the closure and the whole agent catalog over the run channel, and reports
/// what validating in this process does.
#[tokio::test(flavor = "multi_thread")]
async fn a_validation_placed_on_an_executor_reports_what_one_in_process_does() {
    let deployment = deployment().await;
    let catalog =
        runtara_dsl::agent_meta::AgentCatalog::from_meta_dir(&components_dir()).expect("catalog");
    let good = r#"(ns workflow.placed-ok
  (:require [testkit :as testkit]))
(def config {:name "placed-ok"})
(defn run [data] (testkit/return-input {:value 1}))"#;
    let broken = r#"(ns workflow.placed-bad
  (:require [an-agent-that-is-not-there :as missing]))
(def config {:name "placed-bad"})
(defn run [data] (missing/return-input {:value 1}))"#;
    for source in [good, broken] {
        let local =
            runtara_workflows::validate_lisp_workflow_closure("placed", source, &catalog, &[]);
        let placed = deployment
            .validate_elsewhere(source)
            .await
            .expect("validated on an executor");
        assert_eq!(placed.is_ok(), local.is_ok());
        assert_eq!(
            serde_json::to_value(&placed).unwrap(),
            serde_json::to_value(&local).unwrap(),
            "the same report as validating in this process"
        );
    }
}

// ---- A test of an agent's capability, placed on an executor ----

/// An ephemeral Lisp REPL workflow is compiled, placed on a real executor via
/// `test_elsewhere`, and returns output + state + trace events with zero
/// persisted instance. Its artifact has no stdlib to link.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lisp_repl_workflow_runs_on_the_executor() {
    use runtara_dsl::lisp_steps::repl_wrap::{
        ReplSessionContext, unwrap_repl_output, wrap_repl_input,
    };
    use runtara_environment::runner::{TestElsewhere, TestedElsewhere};
    use runtara_workflows::compile_request::{LispCompilationInput, compile_lisp_workflow_direct};

    let deployment = deployment().await;

    let ctx = ReplSessionContext {
        data: json!({"x": 1}),
        ..Default::default()
    };
    let wrapped = wrap_repl_input(
        "(do (wf/set-state {:count 41}) (let [st (wf/get-state)] {:sum (+ (:x data) (:count st))}))",
        &ctx,
    )
    .expect("wrap REPL snippet");

    let catalog =
        runtara_dsl::agent_meta::AgentCatalog::from_meta_dir(&components_dir()).expect("catalog");
    let temp = tempfile::tempdir().unwrap();
    let built = compile_lisp_workflow_direct(
        LispCompilationInput {
            tenant_id: "tenant-x".into(),
            workflow_id: "__repl__".into(),
            version: 1,
            lisp_source: wrapped.lisp_source.clone(),
            child_workflows: Vec::new(),
            agent_catalog: Some(Arc::new(catalog)),
            agent_slug: None,
        },
        runtara_workflows::DirectWorkflowCompileOptions {
            output_dir: temp.path().join("repl"),
            components_dir: components_dir(),
            extra_component_dirs: vec![],
            source_checksum: None,
        },
    )
    .expect("compile REPL workflow");

    let artifact_bytes = std::fs::read(&built.binary_path).unwrap();
    let artifact = deployment.artifacts.put(&artifact_bytes).await.unwrap();

    let tested = deployment
        .runner
        .test_elsewhere(TestElsewhere {
            tenant_id: "tenant-x".into(),
            artifact,
            input: serde_json::to_vec(&json!({
                "data": wrapped.input_data,
                "variables": {},
            }))
            .unwrap(),
            acts_for_tenant: false,
            memory_bytes: 128 * 1024 * 1024,
            timeout: Duration::from_secs(60),
            initial_state: None,
            dry_run: None,
            permissions: None,
        })
        .await
        .expect("runner supports test_elsewhere")
        .expect("REPL eval succeeded on executor");

    let TestedElsewhere::Completed {
        output,
        state,
        events: _,
        dry_run_trace: _,
    } = tested
    else {
        panic!("expected Completed, got {tested:?}");
    };
    let raw_output: Value = serde_json::from_slice(&output).expect("JSON output");
    let host_state = state.map(|m| m.into_iter().collect());
    let outcome = unwrap_repl_output(raw_output, &wrapped, host_state).expect("unwrap REPL output");
    assert_eq!(outcome.value, json!({"sum": 42}));
    assert_eq!(
        outcome.state.as_ref().and_then(|s| s.get("count")),
        Some(&json!(41))
    );
    assert!(
        deployment
            .persistence
            .list_instances(Some("tenant-x"), None, 10, 0)
            .await
            .map(|instances| instances.is_empty())
            .unwrap_or(true),
        "ephemeral REPL eval must not persist any instance"
    );
}

// ---- A dry run placed on an executor ----

/// A dry run on the executor runner: the artifact a real run runs, its agent
/// calls answered by the server's dry-run host over the run's workflow API
/// (the mocks never reach `runtara-run`), its delay ended at once by placing
/// it again on a moved clock. The same clock gives the same times; its
/// randomness is real.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dry_run_is_answered_from_its_mocks_on_the_executor() {
    use runtara_environment::runner::{DryRunSetup, TestElsewhere, TestedElsewhere, UnmockedMode};
    use runtara_workflows::compile_request::{LispCompilationInput, compile_lisp_workflow_direct};

    let deployment = deployment().await;
    let catalog =
        runtara_dsl::agent_meta::AgentCatalog::from_meta_dir(&components_dir()).expect("catalog");
    let temp = tempfile::tempdir().unwrap();
    let built = compile_lisp_workflow_direct(
        LispCompilationInput {
            tenant_id: "tenant-x".into(),
            workflow_id: "dry".into(),
            version: 1,
            lisp_source: r#"(ns dry.executor
  (:require [runtara.core :as wf]
            [utils :as utils]))

(defn run [data]
  (let [digest (utils/country-name-to-iso-code {:country_name (:text data)})
        t (wf/now)
        _ ^{:id "pause"} (wf/delay 3600000)
        later (wf/now)
        id (wf/random-uuid)]
    {:hash digest :t t :later later :id id}))"#
                .into(),
            child_workflows: Vec::new(),
            agent_catalog: Some(Arc::new(catalog)),
            agent_slug: None,
        },
        runtara_workflows::DirectWorkflowCompileOptions {
            output_dir: temp.path().join("dry"),
            components_dir: components_dir(),
            extra_component_dirs: vec![],
            source_checksum: None,
        },
    )
    .expect("the workflow compiles");
    let artifact = deployment
        .artifacts
        .put(&std::fs::read(&built.binary_path).unwrap())
        .await
        .unwrap();

    let dry_run = || async {
        let tested = deployment
            .runner
            .test_elsewhere(TestElsewhere {
                tenant_id: "tenant-x".into(),
                artifact: artifact.clone(),
                input: serde_json::to_vec(&json!({"data": {"text": "Germany"}, "variables": {}}))
                    .unwrap(),
                acts_for_tenant: false,
                memory_bytes: 256 * 1024 * 1024,
                timeout: Duration::from_secs(60),
                initial_state: None,
                dry_run: Some(DryRunSetup {
                    mocks: json!({"digest": "mocked"}).as_object().cloned().unwrap(),
                    clock_ms: 1_700_000_000_000,
                    unmocked: UnmockedMode::Error,
                    capabilities: Default::default(),
                    child_workflows: Default::default(),
                    blob_fixtures: Default::default(),
                }),
                permissions: None,
            })
            .await
            .expect("a runner over executors places dry runs")
            .expect("the dry run was run");
        match tested {
            TestedElsewhere::Completed {
                output,
                dry_run_trace,
                ..
            } => (
                serde_json::from_slice::<Value>(&output).unwrap(),
                dry_run_trace,
            ),
            TestedElsewhere::Failed { code, message, .. } => {
                panic!("the dry run failed: {code}: {message}")
            }
        }
    };
    let (output, trace) = dry_run().await;
    assert_eq!(output["hash"], "mocked", "{output}");
    assert_eq!(output["t"], 1_700_000_000_000_u64);
    assert!(output["later"].as_u64().unwrap() >= 1_700_000_000_000 + 3_600_000);
    assert!(
        trace
            .iter()
            .any(|entry| entry.key == "digest" && entry.mocked == "value"),
        "{trace:?}"
    );
    assert!(trace.iter().any(|entry| entry.kind == "delay"), "{trace:?}");
    let (again, _) = dry_run().await;
    assert_eq!(
        (&again["hash"], &again["t"], &again["later"]),
        (&output["hash"], &output["t"], &output["later"]),
        "the same clock gives the same times"
    );
    assert_ne!(again["id"], output["id"], "randomness is real");
    assert!(
        deployment
            .persistence
            .list_instances(Some("tenant-x"), None, 10, 0)
            .await
            .map(|instances| instances.is_empty())
            .unwrap_or(true),
        "a dry run persists no instance"
    );
}

/// One group, `acme` and `acme-eu` on runner `acme-1`; every other tenant on
/// the runners in no group.
fn acme_group() -> Vec<runtara_runner_executor::registry::PlacementGroup> {
    serde_json::from_value(json!([
        {"name": "acme", "tenants": ["acme", "acme-eu"], "runners": ["acme-1"]},
    ]))
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_grouped_tenant_runs_on_its_group_alone_and_others_on_shared_executors() {
    let mut deployment = deployment_grouped(acme_group()).await;
    deployment.add_named_executor(4, Some("acme-1")).await;
    deployment.add_named_executor(4, Some("shared-1")).await;
    for index in 0..3 {
        deployment
            .complete_as(&format!("acme-{index}"), "acme")
            .await;
    }
    deployment.complete_as("acme-eu-0", "acme-eu").await;
    // Only the group's executor fetched the workflow.
    assert!(deployment.executors[0].holds_a_workflow());
    assert!(!deployment.executors[1].holds_a_workflow());
    for index in 0..3 {
        deployment
            .complete_as(&format!("other-{index}"), "other")
            .await;
    }
    assert!(deployment.executors[1].holds_a_workflow());
    // Each executor was told what it serves.
    assert!(deployment.executors[0].runs.serves("acme"));
    assert!(!deployment.executors[0].runs.serves("other"));
    assert!(!deployment.executors[1].runs.serves("acme"));
    assert!(deployment.executors[1].runs.serves("other"));
}

/// A grouped tenant whose executors are not here waits for them: its run is
/// refused for now, not failed and not placed with a shared executor.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_grouped_tenant_whose_executors_are_away_waits_rather_than_runs_elsewhere() {
    let mut deployment = deployment_grouped(acme_group()).await;
    deployment.add_named_executor(4, Some("shared-1")).await;
    assert!(matches!(
        deployment
            .try_launch_as("acme-early", "acme", "complete", Duration::from_secs(60))
            .await,
        Err(RunnerError::NowhereToRun)
    ));
    assert_ne!(
        deployment.status("acme-early").await.0,
        InstanceStatus::Failed
    );
    assert!(!deployment.executors[0].holds_a_workflow());
    // Its executor comes, and takes its runs.
    deployment.add_named_executor(4, Some("acme-1")).await;
    deployment.complete_as("acme-later", "acme").await;
    assert!(deployment.executors[1].holds_a_workflow());
    assert!(!deployment.executors[0].holds_a_workflow());
}

/// An executor refuses a placement or a prewarm for a tenant it does not
/// serve, whoever asks: the server's filter is not the only guard.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_executor_refuses_work_for_a_tenant_it_does_not_serve() {
    let mut deployment = deployment_grouped(acme_group()).await;
    deployment.add_named_executor(4, Some("acme-1")).await;
    let runs = deployment.executors[0].runs.clone();
    let spec = || {
        serde_json::from_value::<runtara_executor::protocol::RunSpec>(json!({
            "protocol": runtara_executor::protocol::RUN_PROTOCOL,
            "run": {"execution": "forged", "generation": 1},
            "channel": {"endpoint": "https://127.0.0.1:1", "credential": "c", "trust": {"ca_pem": ""}},
            "wasm_memory_bytes": 64 * 1024 * 1024,
            "lifetime_seconds": 10,
        }))
        .unwrap()
    };
    let place = |tenant: &str, for_tenant: Option<&str>| runtara_executor::protocol::Place {
        tenant: tenant.to_owned(),
        artifact: "0a".repeat(32),
        spec: spec(),
        for_tenant: for_tenant.map(str::to_owned),
        slot_wait_ms: Some(0),
        limits: None,
    };
    for (tenant, for_tenant) in [("other", None), ("runtara-compiler", Some("other"))] {
        match runs.place(place(tenant, for_tenant)).await {
            Err(runtara_executor::runs::PlaceError::NotServed(refused)) => {
                assert_eq!(refused, "other");
            }
            other => panic!("expected refused for not serving other, got {other:?}"),
        }
    }
    let prewarm = runtara_executor::protocol::Prewarm {
        tenant: "other".to_owned(),
        artifact: "0a".repeat(32),
        channel: spec().channel,
    };
    assert!(matches!(
        runs.prewarm(prewarm),
        Err(runtara_executor::runs::PlaceError::NotServed(_))
    ));
    assert_eq!(runs.running(), 0);
}

/// An executor that pulls its calls (it listens for nothing the server could
/// reach) takes runs, follows them to their end, and is stopped, all over
/// the calls it asks for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_executor_that_pulls_its_calls_runs_workflows_as_one_that_listens() {
    let mut deployment = deployment_grouped(Vec::new()).await;
    deployment.add_runner(4, None, true).await;
    let boot = deployment.executors[0].registrar.boot().to_owned();
    let executor = deployment.registry.get(&boot).unwrap();
    assert!(executor.tunnel.is_some(), "registered as pulling");
    assert_eq!(executor.address, format!("pull://{boot}"));
    for index in 0..3 {
        deployment
            .complete_as(&format!("pulled-{index}"), "tenant-x")
            .await;
    }
    assert!(deployment.executors[0].holds_a_workflow());
    // Stopped at its timeout: the stop is a pulled call too.
    deployment
        .run("pulled-spin", "spin", Duration::from_secs(2))
        .await;
    deployment.until_running(&[0]).await;
}

/// Runs go to executors that pull and to ones that listen alike.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runs_go_to_pulling_and_listening_executors_alike() {
    let mut deployment = deployment_grouped(Vec::new()).await;
    deployment.add_runner(4, None, true).await;
    deployment.add_runner(4, None, false).await;
    for index in 0..6 {
        deployment
            .complete_as(&format!("mixed-{index}"), "tenant-x")
            .await;
    }
    for executor in &deployment.executors {
        assert!(executor.holds_a_workflow());
    }
}

// ---- A connection type's hook placed on an executor ----

/// Answers a hook's requests as Xero would, and keeps what it was asked.
struct XeroAnswers(std::sync::Mutex<Vec<String>>);

#[async_trait::async_trait]
impl runtara_component_host::api_launches::ConnectionHookHttp for XeroAnswers {
    async fn send(
        &self,
        meta: runtara_workflow_api::OutboundMeta,
        _body: Option<Vec<u8>>,
    ) -> Result<
        runtara_workflow_api::server::OutboundReply,
        (runtara_workflow_api::OutboundFailure, Vec<u8>),
    > {
        let runtara_workflow_api::OutboundDestination::Connection(target) = meta.destination else {
            panic!("a hook sends only its connection's requests");
        };
        self.0.lock().unwrap().push(target.url.clone());
        Ok(runtara_workflow_api::server::OutboundReply {
            status: 200,
            headers: Vec::new(),
            body: serde_json::to_vec(&serde_json::json!([{
                "tenantId": "3f2a1c4e-8b7d-4e6f-9a0b-1c2d3e4f5a6b",
                "tenantName": "Acme",
                "tenantType": "ORGANISATION",
                "authEventId": "event-1",
            }]))
            .unwrap(),
        })
    }
}

/// A connection type's hook (Xero's, from runtara-integrations: set
/// `RUNTARA_TEST_CONNECTION_HOOK_WASM` to its `runtara_connection_xero_oauth.wasm`)
/// runs as a guest of `runtara-run` on an executor: it reads its input, asks
/// its connection's provider through the launch, and posts what it found.
#[tokio::test(flavor = "multi_thread")]
async fn a_connection_hook_placed_on_an_executor_finds_its_account() {
    let Some(path) = std::env::var_os("RUNTARA_TEST_CONNECTION_HOOK_WASM") else {
        eprintln!("skipped: RUNTARA_TEST_CONNECTION_HOOK_WASM names no hook");
        return;
    };
    let deployment = deployment().await;
    let component = deployment
        .artifacts
        .put(&std::fs::read(&path).expect("the hook"))
        .await
        .unwrap();
    let answers = Arc::new(XeroAnswers(std::sync::Mutex::default()));
    let input = serde_json::json!({
        "hookApi": 1,
        "phase": "authorized",
        "integrationId": "xero_oauth",
        "connectionId": "conn-1",
        "params": {"client_id": "cid"},
        "callback": {},
        "claims": {"authentication_event_id": "event-1"},
        "confirmedLater": true,
    });
    let outcome = deployment
        .runner
        .connection_hook_elsewhere(runtara_environment::runner::ConnectionHookElsewhere {
            tenant_id: "tenant-x".into(),
            component,
            input: serde_json::to_vec(&input).unwrap(),
            http: answers.clone(),
            max_requests: 4,
            memory_bytes: 128 * 1024 * 1024,
            timeout: Duration::from_secs(30),
        })
        .await
        .expect("a runner over executors places guests")
        .expect("the hook posted its outcome");
    let outcome: serde_json::Value = serde_json::from_slice(&outcome).unwrap();
    assert_eq!(
        outcome["fields"]["tenant_id"],
        "3f2a1c4e-8b7d-4e6f-9a0b-1c2d3e4f5a6b"
    );
    assert_eq!(outcome["account"]["display"], "Xero organisation Acme");
    assert_eq!(
        *answers.0.lock().unwrap(),
        ["https://api.xero.com/connections"]
    );
}

/// Real end-to-end mTLS certificate hot-reload: server run channel behind
/// `tls.pem -> runtara-server.pem` symlink + real `runtara-executor` + real
/// sandboxed `runtara-run` executing the compiled WASM probe workflow before
/// and after zero-restart rotation of both server and executor certificates.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hot_reloads_symlinked_mtls_certs_and_keeps_running_real_guests() {
    use rcgen::{
        BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer,
        KeyPair, KeyUsagePurpose, SerialNumber,
    };
    use runtara_executor::protocol::{EXECUTOR_NAME, SERVER_NAME};
    use runtara_executor::tls::{CA_FILE, CERTIFICATE_FILE, Identity, KEY_FILE};

    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "runtara e2e CA");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let now = time::OffsetDateTime::now_utc();
    ca_params.not_before = now - time::Duration::days(1);
    ca_params.not_after = now + time::Duration::days(30);
    let ca_pem = ca_params.self_signed(&ca_key).unwrap().pem();
    let issuer = Issuer::from_params(&ca_params, &ca_key);

    let sign = |name: &str, key: &KeyPair, hours: i64, serial: u64| {
        let mut params = CertificateParams::new(vec![name.to_owned()]).unwrap();
        params.distinguished_name.push(DnType::CommonName, name);
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ];
        params.serial_number = Some(SerialNumber::from_slice(&serial.to_be_bytes()));
        params.not_before = now - time::Duration::hours(1);
        params.not_after = now + time::Duration::hours(hours);
        let cert = params.signed_by(key, &issuer).unwrap();
        (cert.pem(), cert.der().to_vec())
    };

    let server_key = KeyPair::generate().unwrap();
    let (server_cert_a, server_der_a) = sign(SERVER_NAME, &server_key, 12, 1);
    let (server_cert_b, server_der_b) = sign(SERVER_NAME, &server_key, 36, 2);

    let executor_key = KeyPair::generate().unwrap();
    let (executor_cert_a, _) = sign(EXECUTOR_NAME, &executor_key, 12, 3);
    let (executor_cert_b, _) = sign(EXECUTOR_NAME, &executor_key, 36, 4);

    let dir = tempfile::tempdir().unwrap();
    let server_tls = dir.path().join("server-tls");
    let executor_tls = dir.path().join("executor-tls");
    std::fs::create_dir_all(&server_tls).unwrap();
    std::fs::create_dir_all(&executor_tls).unwrap();

    let server_target_cert = server_tls.join("runtara-server.pem");
    let server_target_key = server_tls.join("runtara-server.key");
    std::fs::write(server_tls.join(CA_FILE), &ca_pem).unwrap();
    std::fs::write(&server_target_cert, &server_cert_a).unwrap();
    std::fs::write(&server_target_key, server_key.serialize_pem()).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("runtara-server.pem", server_tls.join(CERTIFICATE_FILE))
            .unwrap();
        std::os::unix::fs::symlink("runtara-server.key", server_tls.join(KEY_FILE)).unwrap();
    }
    #[cfg(not(unix))]
    {
        std::fs::write(server_tls.join(CERTIFICATE_FILE), &server_cert_a).unwrap();
        std::fs::write(server_tls.join(KEY_FILE), server_key.serialize_pem()).unwrap();
    }

    std::fs::write(executor_tls.join(CA_FILE), &ca_pem).unwrap();
    std::fs::write(executor_tls.join(CERTIFICATE_FILE), &executor_cert_a).unwrap();
    std::fs::write(executor_tls.join(KEY_FILE), executor_key.serialize_pem()).unwrap();

    let run_channel = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let prepared = runtara_runner_executor::prepare(runtara_runner_executor::Config {
        tls_dir: server_tls.clone(),
        run_channel_listen: run_channel,
        run_channel_endpoint: format!("https://{run_channel}"),
        runner_limit: 4,
        warm_compilers: None,
        prewarm: false,
        placement_groups: Vec::new(),
        guest: None,
    })
    .await
    .unwrap();

    let persistence: Arc<dyn Persistence> = Arc::new(InMemoryPersistence::new());
    let artifacts = Arc::new(FilesystemArtifactStore::new(dir.path().join("artifacts")));
    let workflow = artifacts.put(&probe()).await.unwrap();
    let runner = (prepared.factory)(RunnerParts {
        persistence: persistence.clone(),
        event_observer: None,
        services: HostServices::default(),
        artifacts: artifacts.clone(),
    })
    .unwrap();
    let mut deployment = Deployment {
        runner,
        persistence,
        workflow,
        artifacts,
        registry: prepared.executors,
        executors: Vec::new(),
        executor_tls: executor_tls.clone(),
        run_channel,
        dir,
    };

    // Start first real executor and run a real WASM guest before rotation.
    deployment.add_executor(4).await;
    deployment.complete_as("before-rotation", "tenant-x").await;

    let probe_identity = Identity::from_pem(
        ca_pem.clone(),
        executor_cert_a.as_bytes(),
        executor_key.serialize_pem().as_bytes(),
    )
    .unwrap();
    let inspect_server_cert = || {
        let client_config = probe_identity
            .client_config(&probe_identity.ca_pem(), None)
            .unwrap();
        async move {
            let tcp = tokio::net::TcpStream::connect(run_channel).await.unwrap();
            let connector = tokio_rustls::TlsConnector::from(Arc::new(client_config));
            let name = rustls::pki_types::ServerName::try_from(SERVER_NAME.to_owned()).unwrap();
            let stream = connector.connect(name, tcp).await.unwrap();
            stream.get_ref().1.peer_certificates().unwrap()[0]
                .as_ref()
                .to_vec()
        }
    };
    assert_eq!(inspect_server_cert().await, server_der_a);

    // Atomically rotate server cert behind the symlink and executor cert on disk.
    #[cfg(unix)]
    {
        let staged = server_tls.join(".runtara-server.pem.new");
        std::fs::write(&staged, &server_cert_b).unwrap();
        std::fs::rename(&staged, &server_target_cert).unwrap();
    }
    #[cfg(not(unix))]
    {
        let staged = server_tls.join(".tls.pem.new");
        std::fs::write(&staged, &server_cert_b).unwrap();
        std::fs::rename(&staged, server_tls.join(CERTIFICATE_FILE)).unwrap();
    }
    let staged_exec = executor_tls.join(".tls.pem.new");
    std::fs::write(&staged_exec, &executor_cert_b).unwrap();
    std::fs::rename(&staged_exec, executor_tls.join(CERTIFICATE_FILE)).unwrap();

    // Wait for the server's in-process 5s watcher to hot-reload the new cert.
    tokio::time::timeout(Duration::from_secs(10), async {
        while deployment.registry.identity().reload_stats().ok < 1 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("server run channel should hot-reload symlinked cert");

    // Verify new TLS handshakes present cert B with zero restarts.
    assert_eq!(inspect_server_cert().await, server_der_b);

    // Start a second real executor (fresh mTLS handshake after server cert rotation)
    // and execute real WASM probe workflows across the fleet.
    deployment.add_executor(4).await;
    for idx in 0..3 {
        deployment
            .complete_as(&format!("after-rotation-{idx}"), "tenant-x")
            .await;
    }

    for executor in &deployment.executors {
        executor.serving.abort();
    }
}

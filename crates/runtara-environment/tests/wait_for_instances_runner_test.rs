//! A compiled `WaitForInstances` step parks a real run runner-free and
//! resumes it: DSL -> composed WASM -> EmbeddedWasmRunner ->
//! `runtara:workflow/waits` -> durable instance waits on PostgreSQL.
//!
//! The instance wait service is a minimal stand-in for the server's
//! `InstanceWaits` over the store's own waits (register, then read), so the
//! park, the finish trigger, the deadline and the relaunch are the
//! production ones. A parked parent also keeps its bound image across a
//! recompile and cleanup, and a control call after the wake runs the control
//! bytes composed into its own artifact. Requires staged components and an
//! isolated TEST_ENVIRONMENT_DATABASE_URL.
use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

use runtara_component_host::control_host::{
    ControlAuthority, ControlError, ControlHost, InstanceDetail, InstanceStatus as ControlStatus,
    InstanceSummary, TerminalResult,
};
use runtara_component_host::instance_wait_host::{
    InstanceWaitAuthority, InstanceWaitError, InstanceWaitErrorCode, InstanceWaitHost,
    InstanceWaitMode, InstanceWaitOutcome, InstanceWaitPoll, InstanceWaitRequest,
    InstanceWaitResolution, InstanceWaitStatus,
};
use runtara_core::domain::{InstanceStatus, WakeReason};
use runtara_core::persistence::waits::{
    TargetState, WaitError, WaitMode, WaitResolution, WaitSpec, WaitView,
};
use runtara_core::persistence::{CompleteInstanceParams, ParentLink, Persistence};
use runtara_environment::runner::{
    EmbeddedWasmRunner, LaunchOptions, Runner, WorkflowRunnerConfig,
};
use runtara_store_postgres::PostgresPersistence;
use serde_json::{Value, json};

/// The store's waits behind `runtara:workflow/waits`: a wait is keyed by the
/// host-derived wait id of the waiting run, as the native service keys it.
struct StoreWaits {
    persistence: Arc<PostgresPersistence>,
}

fn store_error(error: WaitError) -> InstanceWaitError {
    let code = match error {
        WaitError::NotFound => InstanceWaitErrorCode::NotFound,
        WaitError::Closed => InstanceWaitErrorCode::Closed,
        WaitError::Conflict => InstanceWaitErrorCode::ReplayConflict,
        WaitError::TooLarge => InstanceWaitErrorCode::TooLarge,
        _ => InstanceWaitErrorCode::Unavailable,
    };
    InstanceWaitError::new(code, "wait store")
}

fn poll_of(view: WaitView) -> InstanceWaitPoll {
    let outcome = |target: &runtara_core::persistence::waits::WaitTarget| InstanceWaitOutcome {
        instance_id: target.instance_id.clone(),
        status: match &target.state {
            TargetState::Instance { status, .. } if *status == InstanceStatus::Failed => {
                InstanceWaitStatus::Failed
            }
            TargetState::Instance { status, .. } if *status == InstanceStatus::Cancelled => {
                InstanceWaitStatus::Cancelled
            }
            _ => InstanceWaitStatus::Completed,
        },
        finished_at_ms: target
            .state
            .finished_at()
            .map(|at| at.timestamp_millis() as u64),
        output: None,
        output_bytes: None,
        output_omitted: false,
        error: None,
        error_omitted: false,
    };
    InstanceWaitPoll {
        mode: match view.record.mode {
            WaitMode::All => InstanceWaitMode::All,
            WaitMode::Any => InstanceWaitMode::Any,
        },
        resolution: view.resolution().map(|resolution| match resolution {
            WaitResolution::Satisfied => InstanceWaitResolution::Satisfied,
            WaitResolution::Deadline => InstanceWaitResolution::Deadline,
            WaitResolution::Empty => InstanceWaitResolution::Empty,
        }),
        finished: view.finished.iter().map(outcome).collect(),
        remaining: view
            .remaining
            .iter()
            .map(|target| target.instance_id.clone())
            .collect(),
        deadline_ms: view
            .record
            .deadline
            .map(|deadline| deadline.timestamp_millis() as u64),
    }
}

#[async_trait::async_trait]
impl InstanceWaitHost for StoreWaits {
    async fn register(
        &self,
        authority: &InstanceWaitAuthority,
        wait_id: &str,
        request: InstanceWaitRequest,
    ) -> Result<InstanceWaitPoll, InstanceWaitError> {
        let mode = match request.mode {
            InstanceWaitMode::All => WaitMode::All,
            InstanceWaitMode::Any => WaitMode::Any,
        };
        let deadline = request
            .deadline_ms
            .and_then(|ms| chrono::DateTime::from_timestamp_millis(ms as i64));
        let spec = WaitSpec::new(request.instance_ids, mode, deadline);
        self.persistence
            .instance_waits()
            .unwrap()
            .register_or_evaluate(&authority.tenant, &authority.caller, wait_id, &spec)
            .await
            .map(poll_of)
            .map_err(store_error)
    }

    async fn poll(
        &self,
        authority: &InstanceWaitAuthority,
        wait_id: &str,
    ) -> Result<InstanceWaitPoll, InstanceWaitError> {
        self.persistence
            .instance_waits()
            .unwrap()
            .poll_wait(&authority.tenant, &authority.caller, wait_id)
            .await
            .map(poll_of)
            .map_err(store_error)
    }
}

/// The control service behind `/v1/instances`: `get` answers every
/// run as completed, which is all a control call after the wake needs.
struct Reads;

#[async_trait::async_trait]
impl ControlHost for Reads {
    async fn get(
        &self,
        _authority: &ControlAuthority,
        instance_id: String,
    ) -> Result<InstanceDetail, ControlError> {
        Ok(InstanceDetail {
            instance: InstanceSummary {
                instance_id,
                workflow_id: "child".into(),
                version: None,
                run_label: None,
                parent_instance_id: None,
                status: ControlStatus::Completed,
                suspension_reason: None,
                termination_reason: None,
                created_at_ms: 0,
                started_at_ms: None,
                finished_at_ms: None,
            },
            terminal: TerminalResult {
                output: None,
                output_bytes: None,
                output_omitted: false,
                error: None,
                error_omitted: false,
            },
        })
    }
}

struct Harness {
    pool: sqlx::PgPool,
    dir: tempfile::TempDir,
    persistence: Arc<PostgresPersistence>,
    tenant: String,
}

impl Harness {
    async fn new() -> Self {
        let url = std::env::var("TEST_ENVIRONMENT_DATABASE_URL")
            .expect("isolated test database required");
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
        runtara_environment::migrations::run(&pool).await.unwrap();
        let persistence = Arc::new(PostgresPersistence::new(pool.clone()));
        Self {
            pool,
            dir: tempfile::tempdir().unwrap(),
            persistence,
            tenant: format!("wait-for-instances-{}", uuid::Uuid::new_v4()),
        }
    }

    /// A fresh runner, as after a restart. It serves `control:get` from
    /// [`Reads`].
    fn runner(&self) -> EmbeddedWasmRunner {
        EmbeddedWasmRunner::new(
            WorkflowRunnerConfig {
                data_dir: self.dir.path().join("data"),
                default_timeout: Duration::from_secs(30),
                skip_cert_verification: false,
            },
            self.persistence.clone(),
            artifacts().clone(),
        )
        .unwrap()
        .with_in_process_precompiler_for_tests()
        .with_instance_wait_host(Arc::new(StoreWaits {
            persistence: self.persistence.clone(),
        }))
        .unwrap()
        .with_control_host(Arc::new(Reads))
        .unwrap()
    }

    fn options(&self, wasm: &std::path::Path, id: &str, input: Option<Vec<u8>>) -> LaunchOptions {
        LaunchOptions {
            launch_id: format!("launch-{}", uuid::Uuid::new_v4()),
            instance_id: id.to_owned(),
            tenant_id: self.tenant.clone(),
            workflow_digest: artifacts().add(wasm),
            preparation_attempt: None,
            preparation_deadline: None,
            input: json!({}),
            timeout: Duration::from_secs(30),
            checkpoint_id: None,
            env: HashMap::new(),
            prepersisted_input: input,
            launch_kind: runtara_environment::launch_queue::LaunchKind::Start,
            start_gate: None,
            memory_limit_bytes: None,
        }
    }

    async fn run_to_exit(&self, runner: &EmbeddedWasmRunner, options: &LaunchOptions) {
        let handle = runner.try_launch_detached(options).await.unwrap();
        tokio::time::timeout(
            Duration::from_secs(30),
            runner.wait_for_exit(&handle, Duration::from_millis(10)),
        )
        .await
        .unwrap();
        assert_eq!(runner.occupancy().unwrap().held, 0, "the slot is freed");
    }

    /// Finish every child, which wakes the parked parent.
    async fn finish(&self, children: &[String]) {
        for child in children {
            self.persistence
                .complete_instance(CompleteInstanceParams::new(
                    child,
                    InstanceStatus::Completed,
                ))
                .await
                .unwrap();
        }
    }

    async fn waits_of(&self, parent: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM instance_waits WHERE waiter_instance_id = $1")
            .bind(parent)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

/// A run on the workflow API ABI waits for its children over the API: it
/// registers the wait, suspends on the read's `waitId`, parks runner-free,
/// and, woken when the children finish, finds the same wait settled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workflow_api_run_parks_on_its_wait_and_resumes_when_children_finish() {
    let h = Harness::new().await;
    let probe = std::env::var_os("RUNTARA_WORKFLOW_API_PROBE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/wasm32-wasip2/release/runtara_workflow_api_probe.wasm")
        });
    assert!(
        probe.exists(),
        "missing {}: run scripts/build-agent-components.sh",
        probe.display()
    );
    // The probe reads `data.mode`; the harness puts the children in `data`.
    let wasm = h.dir.path().join("probe.wasm");
    std::fs::copy(&probe, &wasm).unwrap();
    let runner = h.runner();
    let parent = format!("{}-api", h.tenant);
    let children = [format!("{parent}-a"), format!("{parent}-b")];
    let input = serde_json::to_vec(
        &json!({"data": {"mode": "wait", "children": children}, "variables": {}}),
    )
    .unwrap();
    assert!(
        h.persistence
            .try_register_instance(&parent, &h.tenant, Some(&input))
            .await
            .unwrap()
    );
    for child in &children {
        let link = ParentLink {
            parent_instance_id: parent.clone(),
            parent_close_policy: "cancel".into(),
            admitted_at: chrono::Utc::now(),
        };
        assert!(
            h.persistence
                .try_register_child_instance(child, &h.tenant, None, None, &link)
                .await
                .unwrap()
        );
        h.persistence
            .update_instance_status(child, InstanceStatus::Running, None)
            .await
            .unwrap();
    }
    h.run_to_exit(&runner, &h.options(&wasm, &parent, Some(input)))
        .await;
    let parked = h.persistence.get_instance(&parent).await.unwrap().unwrap();
    assert_eq!(
        parked.status,
        InstanceStatus::Suspended,
        "{:?}",
        parked.error
    );
    assert_eq!(
        parked.termination_reason.as_deref(),
        Some("waiting_instances")
    );
    assert_eq!(h.waits_of(&parent).await, 1, "one wait, kept while parked");

    h.finish(&children).await;
    let woken = h.persistence.get_instance(&parent).await.unwrap().unwrap();
    assert_eq!(woken.wake_reason, Some(WakeReason::InstancesTerminal));

    drop(runner);
    h.run_to_exit(&h.runner(), &h.options(&wasm, &parent, None))
        .await;
    let done = h.persistence.get_instance(&parent).await.unwrap().unwrap();
    assert_eq!(done.status, InstanceStatus::Completed, "{:?}", done.error);
    let output: Value = serde_json::from_slice(done.output.as_deref().unwrap()).unwrap();
    assert_eq!(output["result"]["resolution"], "satisfied", "{output}");
    assert_eq!(output["result"]["finished"].as_array().unwrap().len(), 2);
    assert_eq!(
        h.waits_of(&parent).await,
        0,
        "the probe released the settled wait"
    );
}

/// Where this binary's launches find the components they wrote.
fn artifacts() -> &'static std::sync::Arc<runtara_artifact_store::test_support::FileMapStore> {
    static STORE: std::sync::OnceLock<
        std::sync::Arc<runtara_artifact_store::test_support::FileMapStore>,
    > = std::sync::OnceLock::new();
    STORE.get_or_init(Default::default)
}

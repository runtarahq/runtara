// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runs on a runner, used as a server uses it: the provider runner over a
//! real `runtara-executor` and a real `runtara-run` process per run
//! (`runtara-test-runner`), driven through `try_launch_detached`,
//! `wait_for_exit` and `stop`, and checked by what persistence holds.
//!
//! The guest is the workflow API probe (`runtara-workflow-api-probe`, built
//! by `scripts/build-agent-components.sh`), which does what its input's
//! `data.mode` asks. Persistence is the real database
//! (`TEST_ENVIRONMENT_DATABASE_URL`): several tests read and seed its tables.
//! Needs `runtara-run` built beside the test binary (`cargo build -p
//! runtara-run`). These are `multi_thread` and not serialised, so every
//! instance id is minted fresh: the database is shared with the rest of the
//! suite.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use runtara_artifact_store::Digest;
use runtara_core::persistence::Persistence;
use runtara_environment::runner::{
    HostServices, LaunchOptions, Result as RunnerResult, RunExitReport, Runner, RunnerError,
    RunnerHandle, StartGate, StartGateConfirmation,
};
use runtara_store_postgres::PostgresPersistence;
use runtara_test_runner::{Settings, TestRunner};
use serde_json::{Value, json};
use uuid::Uuid;

/// The tenant every run of this suite is for.
const TENANT: &str = "runner-test";

/// An instance id no concurrently-running test can also be using.
fn unique(prefix: &str) -> String {
    format!("{prefix}-{}", Uuid::new_v4())
}

/// The probe workflow on the workflow API ABI (`wasi:cli/run` over
/// `wasi:http@0.3`), built by `scripts/build-agent-components.sh`.
fn probe_bytes() -> Vec<u8> {
    let path = std::env::var_os("RUNTARA_WORKFLOW_API_PROBE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/wasm32-wasip2/release/runtara_workflow_api_probe.wasm")
        });
    std::fs::read(&path).unwrap_or_else(|_| {
        panic!(
            "missing {}: run scripts/build-agent-components.sh",
            path.display()
        )
    })
}

struct Harness {
    runner: Arc<dyn Runner>,
    persistence: Arc<dyn Persistence>,
    pool: sqlx::PgPool,
    /// The probe, stored for the runner.
    probe: Digest,
    dir: tempfile::TempDir,
    _runner: TestRunner,
}

async fn harness() -> Harness {
    harness_with(HostServices::default()).await
}

/// A runner whose runs reach `services`, over the real database.
async fn harness_with(services: HostServices) -> Harness {
    let database_url = std::env::var("TEST_ENVIRONMENT_DATABASE_URL")
        .or_else(|_| std::env::var("RUNTARA_ENVIRONMENT_DATABASE_URL"))
        .expect(
            "db-integration-tests requires TEST_ENVIRONMENT_DATABASE_URL \
             or RUNTARA_ENVIRONMENT_DATABASE_URL",
        );
    let pool = sqlx::PgPool::connect(&database_url)
        .await
        .expect("required environment test database must accept connections");
    runtara_environment::migrations::run(&pool)
        .await
        .expect("required combined core/environment migrations must succeed");
    let persistence: Arc<dyn Persistence> = Arc::new(PostgresPersistence::new(pool.clone()));
    let test =
        TestRunner::start_with(Settings::default(), services, Some(persistence.clone())).await;
    let probe = test.put(&probe_bytes()).await;
    Harness {
        runner: test.runner().clone(),
        persistence,
        pool,
        probe,
        dir: tempfile::tempdir().expect("tempdir"),
        _runner: test,
    }
}

impl Harness {
    /// A launch of the probe as `instance_id`, as the dispatcher hands one
    /// to its runner.
    fn options(&self, instance_id: &str) -> LaunchOptions {
        LaunchOptions {
            launch_id: format!("launch-{instance_id}"),
            instance_id: instance_id.to_string(),
            tenant_id: TENANT.to_string(),
            workflow_digest: self.probe.clone(),
            preparation_attempt: None,
            preparation_deadline: None,
            input: Value::Null,
            timeout: Duration::from_secs(30),
            checkpoint_id: None,
            env: HashMap::new(),
            prepersisted_input: None,
            launch_kind: runtara_environment::launch_queue::LaunchKind::Start,
            start_gate: None,
            memory_limit_bytes: None,
        }
    }

    /// Registers `instance_id` with the probe input asking for `mode`.
    async fn register(&self, instance_id: &str, mode: &str) {
        let input = serde_json::to_vec(&json!({"data": {"mode": mode}, "variables": {}})).unwrap();
        assert!(
            self.persistence
                .try_register_instance(instance_id, TENANT, Some(&input))
                .await
                .expect("register instance"),
            "the freshly generated test instance id must be claimed"
        );
    }

    /// Registers `instance_id` in `mode` and launches it.
    async fn launch(&self, instance_id: &str, mode: &str) -> RunnerHandle {
        self.register(instance_id, mode).await;
        self.runner
            .try_launch_detached(&self.options(instance_id))
            .await
            .expect("launch")
    }

    /// Waits until the runner says `handle` ended.
    async fn ended(&self, handle: &RunnerHandle) {
        tokio::time::timeout(
            Duration::from_secs(30),
            self.runner.wait_for_exit(handle, Duration::from_millis(10)),
        )
        .await
        .expect("wait_for_exit hung");
    }

    /// Waits until `instance_id`'s run is in its guest: it has read its
    /// input over the workflow API, so its process is up.
    async fn in_guest(&self, instance_id: &str) {
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let instance = self
                    .persistence
                    .get_instance(instance_id)
                    .await
                    .unwrap()
                    .unwrap();
                if instance.status == runtara_core::domain::InstanceStatus::Running {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the run starts");
    }
}

async fn public_stop_aborts_non_cooperative_guest(grace: u64, peer: bool) {
    use runtara_core::domain::InstanceStatus;
    use runtara_environment::container_registry::{ContainerInfo, ContainerRegistry};
    use runtara_environment::handlers::{
        EnvironmentHandlerState, StopInstanceRequest, handle_stop_instance,
    };

    let h = harness().await;
    let inst_id = unique("public-stop-spin");
    let handle = h.launch(&inst_id, "spin").await;
    let registry = ContainerRegistry::new(h.pool.clone());
    registry
        .register(&ContainerInfo {
            container_id: handle.handle_id.clone(),
            launch_id: handle.launch_id.clone(),
            instance_id: inst_id.clone(),
            tenant_id: handle.tenant_id.clone(),
            binary_path: h.probe.to_string(),
            started_at: handle.started_at,
            timeout_seconds: Some(30),
        })
        .await
        .unwrap();
    let peer_delivery = if peer {
        // Seed the existing running launch claim. The fixture's peer shares
        // persistence but has no access to the owner's runner.
        let image_id = unique("remote-abort-image");
        sqlx::query(
            "INSERT INTO images (image_id, tenant_id, name, binary_path) VALUES ($1, $2, $1, $3)",
        )
        .bind(&image_id)
        .bind(&handle.tenant_id)
        .bind(h.probe.to_string())
        .execute(&h.pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO instance_launches (launch_id, instance_id, tenant_id, image_id, kind, state, deadline_at, lease_owner, lease_expires_at, attempt_count) VALUES ($1, $2, $3, $4, 'start', 'running', NOW() + INTERVAL '60 seconds', 'spinning-owner', NOW() + INTERVAL '60 seconds', 1)")
            .bind(&handle.launch_id).bind(&inst_id).bind(&handle.tenant_id).bind(image_id)
            .execute(&h.pool).await.unwrap();
        let pool = h.pool.clone();
        let runner = h.runner.clone();
        let physical = handle.clone();
        Some(tokio::spawn(async move {
            while runner.is_running(&physical).await {
                tokio::time::sleep(Duration::from_millis(250)).await;
                ContainerRegistry::new(pool.clone())
                    .deliver_abort_requests("spinning-owner", runner.as_ref(), 32)
                    .await
                    .unwrap();
            }
        }))
    } else {
        None
    };
    let control_runner: Arc<dyn Runner> = if peer {
        Arc::new(runtara_environment::runner::MockRunner::never_completing())
    } else {
        h.runner.clone()
    };
    let state = EnvironmentHandlerState::new(
        h.pool.clone(),
        h.persistence.clone(),
        control_runner,
        h.dir.path().into(),
    );
    h.in_guest(&inst_id).await;
    assert!(h.runner.is_running(&handle).await);
    assert_eq!(
        h.persistence
            .get_instance_meta(&inst_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        InstanceStatus::Running
    );
    let before = tokio::time::Instant::now();
    let response = handle_stop_instance(
        &state,
        StopInstanceRequest {
            instance_id: inst_id.clone(),
            reason: "clicked Cancel".into(),
            grace_period_seconds: grace,
        },
    )
    .await
    .unwrap();
    assert!(response.success, "{:?}", response.error);
    if grace > 0 {
        assert!(
            h.runner.is_running(&handle).await,
            "Stop must return before grace expires"
        );
        assert_eq!(
            h.persistence
                .get_instance_meta(&inst_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            InstanceStatus::Running
        );
        assert!(registry.get(&inst_id).await.unwrap().is_some());
        // A repeated request cannot keep an uncooperative run alive by
        // extending an already accepted cancellation grace period.
        let response = handle_stop_instance(
            &state,
            StopInstanceRequest {
                instance_id: inst_id.clone(),
                reason: "Cancel again".into(),
                grace_period_seconds: 60,
            },
        )
        .await
        .unwrap();
        assert!(response.success, "{:?}", response.error);
    }
    tokio::time::timeout(
        Duration::from_secs(10),
        h.runner.wait_for_exit(&handle, Duration::from_millis(10)),
    )
    .await
    .expect("grace must abort before the 30-second execution timeout");
    let clock_margin = if peer {
        Duration::from_millis(50)
    } else {
        Duration::ZERO
    };
    assert!(before.elapsed() + clock_margin >= Duration::from_secs(grace));
    if let Some(delivery) = peer_delivery {
        tokio::time::timeout(Duration::from_secs(2), delivery)
            .await
            .unwrap()
            .unwrap();
    }
    assert!(!h.runner.is_running(&handle).await);
    let instance = h.persistence.get_instance(&inst_id).await.unwrap().unwrap();
    assert_eq!(instance.status, InstanceStatus::Cancelled, "{instance:?}");
    assert_eq!(instance.termination_reason.as_deref(), Some("aborted"));
    let command = h
        .persistence
        .get_pending_signal(&inst_id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        command.acknowledged_at.is_none(),
        "emergency abort must not claim guest cleanup"
    );
    assert_eq!(h.runner.occupancy().unwrap().held, 0);
    assert!(
        !h.runner
            .schedule_abort(&handle, tokio::time::Instant::now())
            .await
            .unwrap()
    );

    // A fresh run on this runner remains healthy after forced teardown.
    let next_id = unique("after-public-stop");
    let next = h.launch(&next_id, "complete").await;
    h.ended(&next).await;
    assert_eq!(
        h.persistence
            .get_instance(&next_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        InstanceStatus::Completed
    );
    assert_eq!(h.runner.occupancy().unwrap().held, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn public_stop_grace_aborts_spinning_invocation() {
    public_stop_aborts_non_cooperative_guest(1, false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn public_stop_zero_grace_aborts_spinning_invocation() {
    public_stop_aborts_non_cooperative_guest(0, false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_stop_grace_aborts_spinning_invocation() {
    public_stop_aborts_non_cooperative_guest(1, true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_stop_zero_grace_aborts_spinning_invocation() {
    public_stop_aborts_non_cooperative_guest(0, true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_over_its_memory_setting_reports_the_limit() {
    let h = harness().await;
    let id = unique("memory-setting");
    h.register(&id, "complete").await;
    let mut launch = h.options(&id);
    // One page: the least a runner takes, and less than the probe needs.
    launch.memory_limit_bytes = Some(65_536);
    let handle = h.runner.try_launch_detached(&launch).await.unwrap();
    h.ended(&handle).await;
    // A runner whose guest died posts a failed outcome with the reason: the
    // run's error, not an exit report, carries it.
    let instance = h.persistence.get_instance(&id).await.unwrap().unwrap();
    assert_eq!(
        instance.status,
        runtara_core::domain::InstanceStatus::Failed,
        "{instance:?}"
    );
    let error = instance.error.as_deref().unwrap_or_default();
    assert!(error.contains("exceeds memory limits"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn blocked_lease_database_cannot_keep_a_physical_guest_running() {
    use runtara_environment::{
        container_registry::{ContainerInfo, ContainerRegistry},
        execution_lease::ExecutionLease,
        handlers::{DrainController, spawn_container_monitor},
        launch_dispatcher::LaunchLifecycleObservers,
    };
    let h = harness().await;
    let id = unique("lease-database-blocked");
    let handle = h.launch(&id, "spin").await;
    let registry = ContainerRegistry::new(h.pool.clone());
    registry
        .register(&ContainerInfo {
            container_id: handle.handle_id.clone(),
            launch_id: handle.launch_id.clone(),
            instance_id: id.clone(),
            tenant_id: handle.tenant_id.clone(),
            binary_path: h.probe.to_string(),
            started_at: handle.started_at,
            timeout_seconds: Some(30),
        })
        .await
        .unwrap();
    // Exhaust only the monitor's private pool. Runner/Core work retains its
    // independent pool, so this specifically blocks renewal, not guest start.
    let blocked_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*h.pool.connect_options()).clone())
        .await
        .unwrap();
    let held_connection = blocked_pool.acquire().await.unwrap();
    let lease_deadline = tokio::time::Instant::now() + Duration::from_millis(100);
    spawn_container_monitor(
        blocked_pool.clone(),
        h.runner.clone(),
        handle.clone(),
        h.persistence.clone(),
        Duration::from_secs(30),
        DrainController::new(),
        LaunchLifecycleObservers::default(),
        None,
        Some(ExecutionLease::new("blocked-owner", 1, lease_deadline)),
    );
    let exited = tokio::time::timeout(
        Duration::from_secs(3),
        h.runner.wait_for_exit(&handle, Duration::from_millis(10)),
    )
    .await;
    drop(held_connection);
    if exited.is_err() {
        h.runner.stop(&handle).await.unwrap();
    }
    assert!(
        exited.is_ok(),
        "a blocked lease query must not outlive the execution's ownership bound"
    );
    assert!(tokio::time::Instant::now() >= lease_deadline);
    assert_eq!(h.runner.occupancy().unwrap().held, 0);
    assert!(
        h.persistence
            .get_pending_signal(&id)
            .await
            .unwrap()
            .is_none()
    );
    tokio::time::timeout(Duration::from_secs(3), async {
        while registry.get(&id).await.unwrap().is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("normal monitor cleanup must resume once the pool is released");
    blocked_pool.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retired_handle_cannot_control_a_reused_durable_launch() {
    let h = harness().await;
    let id = unique("reused-launch");
    let old = h.launch(&id, "spin").await;
    let options = h.options(&id);
    h.runner.stop(&old).await.unwrap();
    tokio::time::timeout(
        Duration::from_secs(10),
        h.runner.wait_for_exit(&old, Duration::from_millis(10)),
    )
    .await
    .expect("old physical execution must exit");

    let current = h.runner.try_launch_detached(&options).await.unwrap();
    // Exercise each old-handle operation before asserting, so failure still
    // tears down the controlled spinning guest below.
    let old_looks_live = h.runner.is_running(&old).await;
    let old_armed = h
        .runner
        .schedule_abort(&old, tokio::time::Instant::now())
        .await
        .unwrap();
    h.runner.stop(&old).await.unwrap();
    let old_wait = tokio::time::timeout(
        Duration::from_millis(250),
        h.runner.wait_for_exit(&old, Duration::from_millis(10)),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    let current_live = h.runner.is_running(&current).await;
    h.runner.stop(&current).await.unwrap();
    tokio::time::timeout(
        Duration::from_secs(10),
        h.runner.wait_for_exit(&current, Duration::from_millis(10)),
    )
    .await
    .expect("current physical execution must exit");
    assert_eq!(old.launch_id, current.launch_id);
    assert_eq!(
        (old_looks_live, old_armed, old_wait.is_ok(), current_live),
        (false, false, true, true),
        "old handle must be retired without observing, waiting for, or aborting its replacement"
    );
    assert_ne!(old.handle_id, current.handle_id);
    assert_eq!(h.runner.occupancy().unwrap().held, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn overlapping_handoffs_keep_separate_physical_handles_and_occupancy() {
    let h = harness().await;
    let id = unique("overlapping-handoff");
    h.register(&id, "complete").await;
    let mut first_options = h.options(&id);
    let first_gate = StartGate::new(Duration::from_secs(30));
    first_options.start_gate = Some(first_gate.clone());
    let first = h.runner.try_launch_detached(&first_options).await.unwrap();
    let mut next_options = first_options.clone();
    let next_gate = StartGate::new(Duration::from_secs(30));
    next_options.start_gate = Some(next_gate.clone());
    let next = h.runner.try_launch_detached(&next_options).await.unwrap();
    let both_held = h.runner.occupancy().unwrap().held;

    // Model a cancelled old handoff unwinding after a replacement has already
    // installed its closed gate. Neither fixture executes guest work.
    h.runner.stop(&first).await.unwrap();
    first_gate.open();
    let first_exited = tokio::time::timeout(
        Duration::from_secs(1),
        h.runner.wait_for_exit(&first, Duration::from_millis(10)),
    )
    .await;
    let next_live = h.runner.is_running(&next).await;
    let occupancy = h.runner.occupancy().unwrap();
    next_gate.cancel();
    tokio::time::timeout(
        Duration::from_secs(10),
        h.runner.wait_for_exit(&next, Duration::from_millis(10)),
    )
    .await
    .expect("replacement closed gate must retire");

    assert_eq!(first.launch_id, next.launch_id);
    assert_ne!(first.handle_id, next.handle_id);
    assert_eq!(both_held, 2);
    assert!(
        first_exited.is_ok(),
        "old wait must not follow the replacement"
    );
    assert!(next_live);
    assert_eq!(occupancy.held, 1);
    let finished = h.runner.occupancy().unwrap();
    assert_eq!(finished.held, 0);
}

/// A durable confirmation held by the test to prove the guest cannot run
/// past a merely opened in-memory start gate.
struct BlockingGateConfirmation {
    release: Arc<tokio::sync::Notify>,
    calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl StartGateConfirmation for BlockingGateConfirmation {
    async fn confirm(&self) -> RunnerResult<()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.release.notified().await;
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn try_launch_detached_completes_and_clears_registry() {
    let h = harness().await;
    let inst_id = unique("inst-detached");
    let handle = h.launch(&inst_id, "complete").await;
    h.ended(&handle).await;

    assert!(!h.runner.is_running(&handle).await);
    let (_output, _stderr, metrics) = h.runner.collect_result(&handle).await;
    assert!(metrics.memory_peak_bytes.is_some());
    assert_eq!(
        h.persistence
            .get_instance(&inst_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        runtara_core::domain::InstanceStatus::Completed
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_cancels_spinning_instance_without_faking_cleanup() {
    let h = harness().await;
    let inst_id = unique("inst-spin");
    let handle = h.launch(&inst_id, "spin").await;

    // Give the run a moment to actually enter the guest loop.
    h.in_guest(&inst_id).await;
    assert!(
        h.runner.is_running(&handle).await,
        "guest should be spinning"
    );

    // The lifecycle request remains pending while the uncooperative guest is
    // aborted via the runner's existing whole-execution stop mechanism.
    h.persistence
        .insert_signal(
            &inst_id,
            runtara_core::domain::SignalType::Cancel,
            b"request",
        )
        .await
        .unwrap();
    let command = h
        .persistence
        .get_pending_signal(&inst_id)
        .await
        .unwrap()
        .unwrap();
    h.runner.stop(&handle).await.expect("stop");
    tokio::time::timeout(
        Duration::from_secs(10),
        h.runner.wait_for_exit(&handle, Duration::from_millis(50)),
    )
    .await
    .expect("cancel did not end the spinning guest");
    assert!(!h.runner.is_running(&handle).await);
    let instance = h.persistence.get_instance(&inst_id).await.unwrap().unwrap();
    assert_eq!(
        instance.status,
        runtara_core::domain::InstanceStatus::Cancelled,
        "{instance:?}"
    );
    assert_eq!(instance.termination_reason.as_deref(), Some("aborted"));
    let pending = h
        .persistence
        .get_pending_signal(&inst_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.command_id, command.command_id);
    assert!(pending.acknowledged_at.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn detached_gate_blocks_the_guest_until_the_durable_start_is_confirmed() {
    let h = harness().await;
    let inst_id = unique("inst-gated");
    h.register(&inst_id, "spin").await;
    let confirmation_release = Arc::new(tokio::sync::Notify::new());
    let confirmation_calls = Arc::new(AtomicUsize::new(0));
    let gate = StartGate::new(Duration::from_secs(5)).with_confirmation(Arc::new(
        BlockingGateConfirmation {
            release: Arc::clone(&confirmation_release),
            calls: Arc::clone(&confirmation_calls),
        },
    ));
    // Stand in for the dispatcher's promotion: the run is running and its
    // root lease, claimed in that transaction, is bound into the gate.
    h.persistence
        .update_instance_status(
            &inst_id,
            runtara_core::domain::InstanceStatus::Running,
            None,
        )
        .await
        .unwrap();
    let lease = h
        .persistence
        .invocation_fences()
        .unwrap()
        .claim_invocation_lease(TENANT, &inst_id, "supervised", None)
        .await
        .unwrap();
    assert!(gate.bind_root_lease(lease));
    let mut launch = h.options(&inst_id);
    launch.start_gate = Some(gate.clone());

    let handle = h.runner.try_launch_detached(&launch).await.expect("launch");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        h.runner.is_running(&handle).await,
        "the closed gate must keep the launch alive without running a guest"
    );
    assert_eq!(
        confirmation_calls.load(Ordering::SeqCst),
        0,
        "nothing may clear the durable marker before the gate opens"
    );

    assert!(gate.open());
    tokio::time::timeout(Duration::from_secs(30), async {
        while confirmation_calls.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("runner must reach the durable start confirmation");
    assert!(
        h.runner.is_running(&handle).await,
        "a supervisor-opened gate must still wait for runner-owned durable confirmation"
    );

    confirmation_release.notify_one();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        h.runner.is_running(&handle).await,
        "the spinning guest must not complete before the test can stop it"
    );
    h.runner.stop(&handle).await.expect("stop spinning guest");
    tokio::time::timeout(
        Duration::from_secs(10),
        h.runner.wait_for_exit(&handle, Duration::from_millis(50)),
    )
    .await
    .expect("stopped gated guest must exit");
}

/// An artifact that is not a component is refused, and its run never
/// completes.
#[tokio::test(flavor = "multi_thread")]
async fn an_invalid_component_never_runs() {
    let h = harness().await;
    let inst_id = unique("inst-invalid");
    h.register(&inst_id, "complete").await;
    let mut launch = h.options(&inst_id);
    launch.workflow_digest = h._runner.put(b"not a wasm component").await;
    match h.runner.try_launch_detached(&launch).await {
        Err(error) => assert!(
            matches!(error, RunnerError::StartFailed(_)),
            "an invalid component is refused as a start failure: {error}"
        ),
        Ok(handle) => {
            h.ended(&handle).await;
            let instance = h.persistence.get_instance(&inst_id).await.unwrap().unwrap();
            assert_ne!(
                instance.status,
                runtara_core::domain::InstanceStatus::Completed,
                "{instance:?}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_component_is_binary_not_found() {
    let h = harness().await;
    let inst_id = unique("inst-missing");
    h.register(&inst_id, "complete").await;
    let mut launch = h.options(&inst_id);
    launch.workflow_digest = Digest::of(b"never stored");
    let err = h
        .runner
        .try_launch_detached(&launch)
        .await
        .expect_err("must fail");
    assert!(matches!(err, RunnerError::BinaryNotFound(_)), "{err}");
}

async fn root_lease_row(pool: &sqlx::PgPool, instance_id: &str) -> Option<(String, i64, bool)> {
    sqlx::query_as("SELECT owner, epoch, active FROM invocation_root_leases WHERE instance_id = $1")
        .bind(instance_id)
        .fetch_optional(pool)
        .await
        .unwrap()
}

/// An ordinary (non-scoped) root run owns its root execution lease while
/// it runs, under its own runner registration, and holds none once it ends.
#[tokio::test(flavor = "multi_thread")]
async fn an_ordinary_root_run_owns_its_root_lease_only_while_running() {
    let h = harness().await;
    let inst_id = unique("inst-root-lease");
    let handle = h.launch(&inst_id, "spin").await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while root_lease_row(&h.pool, &inst_id).await.is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the run must claim its root lease");
    assert_eq!(
        root_lease_row(&h.pool, &inst_id).await,
        Some((handle.handle_id.clone(), 1, true)),
        "the running root must hold an active lease under its own registration"
    );

    h.runner.stop(&handle).await.expect("stop");
    tokio::time::timeout(
        Duration::from_secs(10),
        h.runner.wait_for_exit(&handle, Duration::from_millis(50)),
    )
    .await
    .expect("stopped guest must exit");
    let (_, _, active) = root_lease_row(&h.pool, &inst_id).await.unwrap();
    assert!(!active, "an ended run must not keep its root lease");
}

/// A run promoted by the durable supervisor adopts the lease bound into its
/// start gate instead of claiming another epoch.
#[tokio::test(flavor = "multi_thread")]
async fn a_supervised_run_adopts_the_lease_bound_into_its_gate() {
    use runtara_core::persistence::invocations::InvocationLease;
    let h = harness().await;
    let inst_id = unique("inst-adopted-lease");
    h.register(&inst_id, "spin").await;
    // Stand in for the supervisor's promotion transaction.
    h.persistence
        .update_instance_status(
            &inst_id,
            runtara_core::domain::InstanceStatus::Running,
            None,
        )
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO invocation_root_leases (instance_id, owner, epoch, active) VALUES ($1, 'supervised', 4, TRUE)",
    )
    .bind(&inst_id)
    .execute(&h.pool)
    .await
    .unwrap();
    let gate = StartGate::new(Duration::from_secs(5));
    assert!(gate.bind_root_lease(InvocationLease {
        tenant_id: TENANT.into(),
        instance_id: inst_id.clone(),
        owner: "supervised".into(),
        epoch: 4,
    }));
    let mut launch = h.options(&inst_id);
    launch.start_gate = Some(gate.clone());
    let handle = h.runner.try_launch_detached(&launch).await.expect("launch");
    assert!(gate.open());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(h.runner.is_running(&handle).await);
    assert_eq!(
        root_lease_row(&h.pool, &inst_id).await,
        Some(("supervised".into(), 4, true)),
        "the run must adopt the supervisor's lease, not claim a new epoch"
    );
    h.runner.stop(&handle).await.expect("stop");
    tokio::time::timeout(
        Duration::from_secs(10),
        h.runner.wait_for_exit(&handle, Duration::from_millis(50)),
    )
    .await
    .expect("stopped guest must exit");
    let (_, epoch, active) = root_lease_row(&h.pool, &inst_id).await.unwrap();
    assert_eq!(epoch, 4);
    assert!(!active, "the run releases the adopted lease when it ends");
}

/// A run on the workflow API ABI reads its input from the instance and its
/// identity from its root lease over the API, and the outcome it posts is the
/// persisted terminal.
#[tokio::test(flavor = "multi_thread")]
async fn a_workflow_api_run_persists_the_outcome_it_posted() {
    let h = harness().await;
    for mode in ["complete", "fail"] {
        let inst_id = unique(&format!("inst-workflow-api-{mode}"));
        let input = serde_json::to_vec(&serde_json::json!({
            "data": {"mode": mode, "greeting": "hello"},
            "variables": {}
        }))
        .unwrap();
        assert!(
            h.persistence
                .try_register_instance(inst_id.as_str(), TENANT, Some(&input))
                .await
                .expect("register instance")
        );
        let handle = h
            .runner
            .try_launch_detached(&h.options(inst_id.as_str()))
            .await
            .expect("launch");
        tokio::time::timeout(
            Duration::from_secs(30),
            h.runner.wait_for_exit(&handle, Duration::from_millis(50)),
        )
        .await
        .expect("wait_for_exit hung");
        let instance = h
            .persistence
            .get_instance(inst_id.as_str())
            .await
            .unwrap()
            .unwrap();
        assert!(instance.termination_reason.is_none(), "{instance:?}");
        if mode == "complete" {
            assert_eq!(
                instance.status,
                runtara_core::domain::InstanceStatus::Completed,
                "{instance:?}"
            );
            let output: serde_json::Value =
                serde_json::from_slice(instance.output.as_deref().unwrap()).unwrap();
            assert_eq!(output["instanceId"], inst_id.as_str());
            assert_eq!(output["tenantId"], TENANT);
            assert_eq!(output["echo"]["greeting"], "hello");
        } else {
            assert_eq!(
                instance.status,
                runtara_core::domain::InstanceStatus::Failed,
                "{instance:?}"
            );
            // The failure's details are recorded verbatim.
            let error: serde_json::Value =
                serde_json::from_str(instance.error.as_deref().unwrap_or_default()).unwrap();
            assert_eq!(error, serde_json::json!({"instanceId": inst_id}));
        }
    }
}

/// A run that never posts an outcome, because it traps or runs out its
/// timeout, stops being served by the workflow API all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_workflow_api_run_that_never_posts_is_released() {
    let h = harness().await;
    for mode in ["trap", "spin"] {
        let inst_id = unique(&format!("inst-workflow-api-{mode}"));
        let input =
            serde_json::to_vec(&serde_json::json!({"data": {"mode": mode}, "variables": {}}))
                .unwrap();
        assert!(
            h.persistence
                .try_register_instance(inst_id.as_str(), TENANT, Some(&input))
                .await
                .expect("register instance")
        );
        let mut launch = h.options(inst_id.as_str());
        launch.timeout = Duration::from_secs(2);
        let handle = h.runner.try_launch_detached(&launch).await.expect("launch");
        tokio::time::timeout(
            Duration::from_secs(30),
            h.runner.wait_for_exit(&handle, Duration::from_millis(50)),
        )
        .await
        .expect("wait_for_exit hung");
        let instance = h
            .persistence
            .get_instance(inst_id.as_str())
            .await
            .unwrap()
            .unwrap();
        assert_ne!(
            instance.status,
            runtara_core::domain::InstanceStatus::Completed,
            "{mode}: {instance:?}"
        );
        assert!(!h.runner.is_running(&handle).await, "{mode}");
    }
}

/// Run services over the workflow API go through the run's own runtime host:
/// the checkpoint and the event the probe wrote are in persistence.
#[tokio::test(flavor = "multi_thread")]
async fn workflow_api_run_services_reach_persistence() {
    let h = harness().await;
    let inst_id = unique("inst-workflow-api-durable");
    let input =
        serde_json::to_vec(&serde_json::json!({"data": {"mode": "durable"}, "variables": {}}))
            .unwrap();
    assert!(
        h.persistence
            .try_register_instance(inst_id.as_str(), TENANT, Some(&input))
            .await
            .expect("register instance")
    );
    let handle = h
        .runner
        .try_launch_detached(&h.options(inst_id.as_str()))
        .await
        .expect("launch");
    tokio::time::timeout(
        Duration::from_secs(30),
        h.runner.wait_for_exit(&handle, Duration::from_millis(50)),
    )
    .await
    .expect("wait_for_exit hung");
    let instance = h
        .persistence
        .get_instance(inst_id.as_str())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        instance.status,
        runtara_core::domain::InstanceStatus::Completed,
        "{instance:?}"
    );
    let output: serde_json::Value =
        serde_json::from_slice(instance.output.as_deref().unwrap()).unwrap();
    assert_eq!(output["firstStored"], true);
    assert_eq!(output["secondStored"], false);
    assert_eq!(output["secondState"], "first");
    assert_eq!(output["read"], "first");
    assert_eq!(output["missing"], true);
    assert!(output["nowMs"].as_u64().unwrap() > 1_700_000_000_000);

    let checkpoint = h
        .persistence
        .load_checkpoint(inst_id.as_str(), "probe~1.step")
        .await
        .unwrap()
        .expect("the probe's checkpoint is persisted");
    assert_eq!(checkpoint.state, b"first");

    let events = h
        .persistence
        .list_events(
            inst_id.as_str(),
            &runtara_core::persistence::ListEventsFilter {
                subtype: Some("probe".into()),
                ..Default::default()
            },
            10,
            0,
        )
        .await
        .unwrap();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(
        events[0].payload.as_deref(),
        Some(br#"{"step":1}"#.as_slice())
    );
}

/// Published state over the workflow API goes through the runner's state
/// service: what the probe set is what persistence holds, and a malformed
/// step key is refused.
#[tokio::test(flavor = "multi_thread")]
async fn workflow_api_published_state_reaches_persistence() {
    let h = harness().await;
    let inst_id = unique("inst-workflow-api-state");
    let input =
        serde_json::to_vec(&serde_json::json!({"data": {"mode": "state"}, "variables": {}}))
            .unwrap();
    assert!(
        h.persistence
            .try_register_instance(inst_id.as_str(), TENANT, Some(&input))
            .await
            .expect("register instance")
    );
    let handle = h
        .runner
        .try_launch_detached(&h.options(inst_id.as_str()))
        .await
        .expect("launch");
    tokio::time::timeout(
        Duration::from_secs(30),
        h.runner.wait_for_exit(&handle, Duration::from_millis(50)),
    )
    .await
    .expect("wait_for_exit hung");
    let instance = h
        .persistence
        .get_instance(inst_id.as_str())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        instance.status,
        runtara_core::domain::InstanceStatus::Completed,
        "{instance:?}"
    );
    let output: serde_json::Value =
        serde_json::from_slice(instance.output.as_deref().unwrap()).unwrap();
    assert_eq!(output["state"], serde_json::json!({"stage": "probed"}));
    assert_eq!(output["refused"], "invalid");

    let stored = h
        .persistence
        .run_state()
        .expect("postgres persistence keeps run state")
        .get_state(TENANT, inst_id.as_str())
        .await
        .unwrap()
        .expect("the probe published state");
    assert_eq!(
        stored.state.get("stage"),
        Some(&serde_json::json!("probed")),
        "{stored:?}"
    );
}

/// Managed inputs over the workflow API go through the run's runtime host: a
/// registered input reads open, a replayed registration finds it again, and
/// closing it reports it closed.
#[tokio::test(flavor = "multi_thread")]
async fn workflow_api_managed_inputs_open_and_close() {
    let h = harness().await;
    let inst_id = unique("inst-workflow-api-input");
    let input =
        serde_json::to_vec(&serde_json::json!({"data": {"mode": "input"}, "variables": {}}))
            .unwrap();
    assert!(
        h.persistence
            .try_register_instance(inst_id.as_str(), TENANT, Some(&input))
            .await
            .expect("register instance")
    );
    let handle = h
        .runner
        .try_launch_detached(&h.options(inst_id.as_str()))
        .await
        .expect("launch");
    tokio::time::timeout(
        Duration::from_secs(30),
        h.runner.wait_for_exit(&handle, Duration::from_millis(50)),
    )
    .await
    .expect("wait_for_exit hung");
    let instance = h
        .persistence
        .get_instance(inst_id.as_str())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        instance.status,
        runtara_core::domain::InstanceStatus::Completed,
        "{instance:?}"
    );
    let output: serde_json::Value =
        serde_json::from_slice(instance.output.as_deref().unwrap()).unwrap();
    assert_eq!(output["open"], serde_json::json!({"state": "open"}));
    assert_eq!(output["closed"]["state"], "closed", "{output}");
}

/// `PUT /v1/run/deadline` brings the run's deadline forward: a probe that
/// sets 200ms and then spins ends long before its 30s launch timeout.
#[tokio::test(flavor = "multi_thread")]
async fn a_workflow_api_run_can_shorten_its_deadline() {
    let h = harness().await;
    let inst_id = unique("inst-workflow-api-deadline");
    let input =
        serde_json::to_vec(&serde_json::json!({"data": {"mode": "deadline"}, "variables": {}}))
            .unwrap();
    assert!(
        h.persistence
            .try_register_instance(inst_id.as_str(), TENANT, Some(&input))
            .await
            .expect("register instance")
    );
    let started = std::time::Instant::now();
    let handle = h
        .runner
        .try_launch_detached(&h.options(inst_id.as_str()))
        .await
        .expect("launch");
    tokio::time::timeout(
        Duration::from_secs(30),
        h.runner.wait_for_exit(&handle, Duration::from_millis(50)),
    )
    .await
    .expect("wait_for_exit hung");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "ended after {:?}",
        started.elapsed()
    );
    let instance = h
        .persistence
        .get_instance(inst_id.as_str())
        .await
        .unwrap()
        .unwrap();
    assert_ne!(
        instance.status,
        runtara_core::domain::InstanceStatus::Completed,
        "{instance:?}"
    );
    assert!(!h.runner.is_running(&handle).await);
}

mod workflow_api_connections {
    use super::*;
    use runtara_component_host::outbound_http::{
        Destination, OutboundContext, OutboundError, RequestOptions, Response,
    };
    use runtara_database_contract::{
        BatchRequest, BatchResult, DatabaseError, ExecutionResult, QueryRequest, RowSet, Statement,
    };
    use std::sync::Mutex;

    #[derive(Default)]
    struct Seen {
        http: Mutex<Vec<(String, RequestOptions)>>,
        sql: Mutex<Vec<(String, String, String)>>,
        resolved: Mutex<Vec<(String, String)>>,
    }

    struct Http(Arc<Seen>);

    #[async_trait::async_trait]
    impl runtara_component_host::OutboundHttpHost for Http {
        async fn request(
            &self,
            context: &OutboundContext,
            request: RequestOptions,
        ) -> Result<Response, OutboundError> {
            let public = matches!(request.destination, Destination::Public(_));
            self.0
                .http
                .lock()
                .unwrap()
                .push((context.tenant_id.clone(), request));
            if public {
                Err(OutboundError {
                    code: "HTTP_DESTINATION_DENIED".into(),
                    message: "blocked".into(),
                    status: Some(403),
                    body: b"nope".to_vec(),
                    retry_after_ms: None,
                })
            } else {
                Ok(Response {
                    status: 201,
                    headers: vec![("x-upstream".into(), "1".into())],
                    body: b"pong".to_vec(),
                })
            }
        }
    }

    struct Database(Arc<Seen>);

    #[async_trait::async_trait]
    impl runtara_component_host::DatabaseHost for Database {
        async fn query(
            &self,
            tenant: &str,
            connection_id: &str,
            request: QueryRequest,
        ) -> Result<RowSet, DatabaseError> {
            self.0.sql.lock().unwrap().push((
                tenant.to_string(),
                connection_id.to_string(),
                request.sql,
            ));
            Ok(RowSet {
                columns: Vec::new(),
                rows: Vec::new(),
            })
        }
        async fn execute(
            &self,
            _: &str,
            _: &str,
            _: Statement,
        ) -> Result<ExecutionResult, DatabaseError> {
            Err(DatabaseError::invalid("not in this test"))
        }
        async fn execute_batch(
            &self,
            _: &str,
            _: &str,
            _: BatchRequest,
        ) -> Result<BatchResult, DatabaseError> {
            Err(DatabaseError::invalid("not in this test"))
        }
    }

    /// An outbound host whose answers stream: three pieces, 300 ms apart.
    struct Streaming;

    #[async_trait::async_trait]
    impl runtara_component_host::OutboundHttpHost for Streaming {
        async fn request(
            &self,
            _: &OutboundContext,
            _: RequestOptions,
        ) -> Result<Response, OutboundError> {
            unreachable!("asked to stream")
        }

        async fn request_streamed(
            &self,
            _: &OutboundContext,
            request: RequestOptions,
        ) -> Result<runtara_component_host::outbound_http::StreamedResponse, OutboundError>
        {
            // Asked for `/stalls`: one piece, then nothing for 3 s.
            let stalls = matches!(
                &request.destination,
                Destination::Connection(target) if target.url.ends_with("/stalls")
            );
            let pause = if stalls { 3_000 } else { 300 };
            let pieces = futures_util::stream::unfold(0, move |n| async move {
                if n == 3 {
                    return None;
                }
                if n > 0 {
                    tokio::time::sleep(Duration::from_millis(pause)).await;
                }
                Some((
                    Ok::<_, std::io::Error>(bytes::Bytes::from(format!("piece {n}"))),
                    n + 1,
                ))
            });
            Ok(runtara_component_host::outbound_http::StreamedResponse {
                status: 200,
                headers: Vec::new(),
                body: axum::body::Body::from_stream(pieces),
            })
        }
    }

    /// A run reads an outbound answer that streams a piece at a time, as the
    /// host has them: through the workflow API, into the guest.
    #[tokio::test(flavor = "multi_thread")]
    async fn workflow_api_hands_a_streamed_answer_to_the_run_as_it_arrives() {
        let h = harness_with(HostServices {
            outbound_http: Some(Arc::new(Streaming)),
            ..Default::default()
        })
        .await;
        let inst_id = unique("inst-workflow-api-streaming");
        let input =
            serde_json::to_vec(&serde_json::json!({"data": {"mode": "stream"}, "variables": {}}))
                .unwrap();
        assert!(
            h.persistence
                .try_register_instance(inst_id.as_str(), TENANT, Some(&input))
                .await
                .expect("register instance")
        );
        let handle = h
            .runner
            .try_launch_detached(&h.options(inst_id.as_str()))
            .await
            .expect("launch");
        tokio::time::timeout(
            Duration::from_secs(30),
            h.runner.wait_for_exit(&handle, Duration::from_millis(50)),
        )
        .await
        .expect("wait_for_exit hung");
        let instance = h
            .persistence
            .get_instance(inst_id.as_str())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            instance.status,
            runtara_core::domain::InstanceStatus::Completed,
            "{instance:?}"
        );
        let output: serde_json::Value =
            serde_json::from_slice(instance.output.as_deref().unwrap()).unwrap();
        let pieces = output["pieces"].as_array().expect("pieces");
        let texts: Vec<&str> = pieces
            .iter()
            .map(|piece| piece["text"].as_str().unwrap())
            .collect();
        assert_eq!(texts, ["piece 0", "piece 1", "piece 2"], "{output}");
        let at: Vec<u64> = pieces
            .iter()
            .map(|piece| piece["at"].as_u64().unwrap())
            .collect();
        eprintln!("the guest read the pieces at {at:?} (host ms)");
        assert!(
            at[2] - at[0] >= 450,
            "the pieces reached the guest together: {at:?}"
        );
    }

    /// A streamed answer that stops coming is cut, and the run is told it
    /// was cut, not handed what came as if it were whole.
    #[tokio::test(flavor = "multi_thread")]
    async fn workflow_api_tells_the_run_when_a_streamed_answer_is_cut() {
        // Stopped for 1 s is stopped, in this test binary.
        unsafe { std::env::set_var("RUNTARA_STREAM_STALL_SECS", "1") };
        let h = harness_with(HostServices {
            outbound_http: Some(Arc::new(Streaming)),
            ..Default::default()
        })
        .await;
        let inst_id = unique("inst-workflow-api-stalled");
        let input = serde_json::to_vec(&serde_json::json!({
            "data": {"mode": "stream", "url": "https://model.example/stalls"},
            "variables": {},
        }))
        .unwrap();
        assert!(
            h.persistence
                .try_register_instance(inst_id.as_str(), TENANT, Some(&input))
                .await
                .expect("register instance")
        );
        let handle = h
            .runner
            .try_launch_detached(&h.options(inst_id.as_str()))
            .await
            .expect("launch");
        tokio::time::timeout(
            Duration::from_secs(30),
            h.runner.wait_for_exit(&handle, Duration::from_millis(50)),
        )
        .await
        .expect("wait_for_exit hung");
        let instance = h
            .persistence
            .get_instance(inst_id.as_str())
            .await
            .unwrap()
            .unwrap();
        let output: serde_json::Value =
            serde_json::from_slice(instance.output.as_deref().unwrap()).unwrap();
        assert_eq!(
            output["pieces"].as_array().map(Vec::len),
            Some(1),
            "{output}"
        );
        assert!(
            output["cut"].as_str().is_some(),
            "the run was not told: {output}"
        );
    }

    struct Resolver(Arc<Seen>);

    #[async_trait::async_trait]
    impl runtara_component_host::ConnectionResolverHost for Resolver {
        async fn describe(&self, tenant: &str, connection_id: String) -> Result<Vec<u8>, String> {
            self.0
                .resolved
                .lock()
                .unwrap()
                .push((tenant.to_string(), connection_id.clone()));
            Ok(
                serde_json::to_vec(&serde_json::json!({"id": connection_id, "tenant": tenant}))
                    .unwrap(),
            )
        }
    }

    /// Connection metadata, resources, SQL and outbound HTTP over the workflow
    /// API reach the runner's connection services with the binding's tenant,
    /// and their failures come back in the API's shapes.
    #[tokio::test(flavor = "multi_thread")]
    async fn workflow_api_connections_reach_the_connection_services() {
        let seen = Arc::new(Seen::default());
        let h = harness_with(HostServices {
            outbound_http: Some(Arc::new(Http(seen.clone()))),
            database: Some(Arc::new(Database(seen.clone()))),
            connections: Some(Arc::new(Resolver(seen.clone()))),
            ..Default::default()
        })
        .await;
        let inst_id = unique("inst-workflow-api-connections");
        let input = serde_json::to_vec(
            &serde_json::json!({"data": {"mode": "connections"}, "variables": {}}),
        )
        .unwrap();
        assert!(
            h.persistence
                .try_register_instance(inst_id.as_str(), TENANT, Some(&input))
                .await
                .expect("register instance")
        );
        let handle = h
            .runner
            .try_launch_detached(&h.options(inst_id.as_str()))
            .await
            .expect("launch");
        tokio::time::timeout(
            Duration::from_secs(30),
            h.runner.wait_for_exit(&handle, Duration::from_millis(50)),
        )
        .await
        .expect("wait_for_exit hung");
        let instance = h
            .persistence
            .get_instance(inst_id.as_str())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            instance.status,
            runtara_core::domain::InstanceStatus::Completed,
            "{instance:?}"
        );
        let output: serde_json::Value =
            serde_json::from_slice(instance.output.as_deref().unwrap()).unwrap();
        assert_eq!(
            output["describe"],
            serde_json::json!({"id": "conn-1", "tenant": TENANT})
        );
        assert_eq!(
            output["rows"],
            serde_json::json!({"columns": [], "rows": []})
        );
        assert_eq!(output["refused"], "database-error");
        assert_eq!(output["reply"]["status"], 201);
        assert_eq!(output["reply"]["body"], "pong");
        assert_eq!(
            output["reply"]["headers"],
            serde_json::json!([["x-upstream", "1"]])
        );
        assert_eq!(output["failed"]["code"], "HTTP_DESTINATION_DENIED");
        assert_eq!(output["failed"]["status"], 403);
        assert_eq!(output["failed"]["body"], "nope");

        let http = seen.http.lock().unwrap();
        assert_eq!(http.len(), 2);
        assert!(http.iter().all(|(tenant, _)| tenant == TENANT));
        assert_eq!(http[0].1.method, "POST");
        assert_eq!(http[0].1.body.as_deref(), Some(b"ping".as_slice()));
        assert_eq!(
            seen.sql.lock().unwrap().as_slice(),
            &[(
                TENANT.to_string(),
                "conn-1".to_string(),
                "select 1".to_string()
            )]
        );
        assert!(
            seen.resolved
                .lock()
                .unwrap()
                .iter()
                .all(|(tenant, connection)| tenant == TENANT && connection == "conn-1")
        );
    }
}

/// An operation-scoped call site over the workflow API: entering yields a
/// stable id, a suspension keeps its continuation in persistence, re-entering
/// with `load` reads it back, and a suspension an agent may not make is
/// refused with the suspension caps' error.
#[tokio::test(flavor = "multi_thread")]
async fn workflow_api_operations_keep_their_continuation() {
    let h = harness().await;
    let inst_id = unique("inst-workflow-api-operation");
    let input =
        serde_json::to_vec(&serde_json::json!({"data": {"mode": "operation"}, "variables": {}}))
            .unwrap();
    assert!(
        h.persistence
            .try_register_instance(inst_id.as_str(), TENANT, Some(&input))
            .await
            .expect("register instance")
    );
    let handle = h
        .runner
        .try_launch_detached(&h.options(inst_id.as_str()))
        .await
        .expect("launch");
    tokio::time::timeout(
        Duration::from_secs(30),
        h.runner.wait_for_exit(&handle, Duration::from_millis(50)),
    )
    .await
    .expect("wait_for_exit hung");
    let instance = h
        .persistence
        .get_instance(inst_id.as_str())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        instance.status,
        runtara_core::domain::InstanceStatus::Completed,
        "{instance:?}"
    );
    let output: serde_json::Value =
        serde_json::from_slice(instance.output.as_deref().unwrap()).unwrap();
    assert_eq!(output["sameId"], true);
    assert_eq!(output["first"], serde_json::Value::Null);
    assert_eq!(output["loaded"], "saved");
    assert_eq!(output["refused"], "agent-invalid-suspension");
}

mod workflow_api_control {
    use super::*;
    use runtara_component_host::control_host::{
        CancelRequest, CommandOutcome, CommandResult, ControlAuthority, ControlError,
        ControlErrorCode, ControlHost, InstanceDetail, InstancePage, InstanceStatus,
        InstanceSummary, QueryRequest, StartRequest, StartResult, TerminalResult,
    };
    use std::sync::Mutex;

    /// A control service with today's mutation rules (a mutation needs an
    /// operation; only `child-1` is a child), recording who each call was for.
    #[derive(Default)]
    struct Control {
        calls: Mutex<Vec<(&'static str, ControlAuthority)>>,
        started: Mutex<Option<StartRequest>>,
    }

    fn summary(id: &str) -> InstanceSummary {
        InstanceSummary {
            instance_id: id.into(),
            workflow_id: "child-wf".into(),
            version: Some(1),
            run_label: None,
            parent_instance_id: Some("parent".into()),
            status: InstanceStatus::Running,
            suspension_reason: None,
            termination_reason: None,
            created_at_ms: 1,
            started_at_ms: Some(2),
            finished_at_ms: None,
        }
    }

    impl Control {
        fn record(&self, call: &'static str, authority: &ControlAuthority) {
            self.calls.lock().unwrap().push((call, authority.clone()));
        }
        fn mutation(&self, authority: &ControlAuthority, target: &str) -> Result<(), ControlError> {
            if authority.operation.is_none() {
                return Err(ControlError::new(
                    ControlErrorCode::RequiresOperation,
                    "needs an operation",
                ));
            }
            if target != "child-1" {
                return Err(ControlError::new(ControlErrorCode::NotChild, "not a child"));
            }
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl ControlHost for Control {
        async fn start(
            &self,
            authority: &ControlAuthority,
            request: StartRequest,
        ) -> Result<StartResult, ControlError> {
            self.record("start", authority);
            self.mutation(authority, "child-1")?;
            *self.started.lock().unwrap() = Some(request);
            Ok(StartResult {
                instance_id: "child-1".into(),
                workflow_id: "child-wf".into(),
                version: 1,
                run_label: None,
                replayed: false,
            })
        }
        async fn get(
            &self,
            authority: &ControlAuthority,
            instance_id: String,
        ) -> Result<InstanceDetail, ControlError> {
            self.record("get", authority);
            Ok(InstanceDetail {
                instance: summary(&instance_id),
                terminal: TerminalResult {
                    output: None,
                    output_bytes: None,
                    output_omitted: false,
                    error: None,
                    error_omitted: false,
                },
            })
        }
        async fn query(
            &self,
            authority: &ControlAuthority,
            request: QueryRequest,
        ) -> Result<InstancePage, ControlError> {
            self.record("query", authority);
            assert_eq!(request.statuses, vec![InstanceStatus::Running]);
            Ok(InstancePage {
                items: vec![summary("child-1")],
                total: 1,
                next_page_token: None,
            })
        }
        async fn cancel(
            &self,
            authority: &ControlAuthority,
            request: CancelRequest,
        ) -> Result<CommandResult, ControlError> {
            self.record("cancel", authority);
            self.mutation(authority, &request.instance_id)?;
            Ok(CommandResult {
                instance_id: request.instance_id,
                outcome: CommandOutcome::Requested,
                replayed: false,
            })
        }
        async fn pause(
            &self,
            authority: &ControlAuthority,
            instance_id: String,
        ) -> Result<CommandResult, ControlError> {
            self.record("pause", authority);
            self.mutation(authority, &instance_id)?;
            Ok(CommandResult {
                instance_id,
                outcome: CommandOutcome::Applied,
                replayed: false,
            })
        }
    }

    /// Control calls over the workflow API reach the runner's control service
    /// as the run itself: the binding's tenant and instance, and the operation
    /// only when the run entered it. Control refusals keep their codes.
    #[tokio::test(flavor = "multi_thread")]
    async fn workflow_api_control_calls_act_as_the_run() {
        let control = Arc::new(Control::default());
        let h = harness_with(HostServices {
            control_host: Some(control.clone()),
            ..Default::default()
        })
        .await;
        let inst_id = unique("inst-workflow-api-control");
        let input =
            serde_json::to_vec(&serde_json::json!({"data": {"mode": "control"}, "variables": {}}))
                .unwrap();
        assert!(
            h.persistence
                .try_register_instance(inst_id.as_str(), TENANT, Some(&input))
                .await
                .expect("register instance")
        );
        let handle = h
            .runner
            .try_launch_detached(&h.options(inst_id.as_str()))
            .await
            .expect("launch");
        tokio::time::timeout(
            Duration::from_secs(30),
            h.runner.wait_for_exit(&handle, Duration::from_millis(50)),
        )
        .await
        .expect("wait_for_exit hung");
        let instance = h
            .persistence
            .get_instance(inst_id.as_str())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            instance.status,
            runtara_core::domain::InstanceStatus::Completed,
            "{instance:?}"
        );
        let output: serde_json::Value =
            serde_json::from_slice(instance.output.as_deref().unwrap()).unwrap();
        assert_eq!(output["started"]["instanceId"], "child-1");
        assert_eq!(output["detail"]["instance"]["status"], "running");
        assert_eq!(output["page"]["items"][0]["instanceId"], "child-1");
        assert_eq!(output["page"]["total"], 1);
        assert_eq!(output["outside"], "requires-operation");
        assert_eq!(output["stranger"], "not-found");
        assert_eq!(output["notChild"], "not-child");

        let started = control.started.lock().unwrap().clone().expect("start");
        assert_eq!(started.workflow_id, "child-wf");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&started.input).unwrap(),
            serde_json::json!({"data": {"n": 1}, "variables": {}})
        );
        let calls = control.calls.lock().unwrap();
        let names: Vec<_> = calls.iter().map(|(name, _)| *name).collect();
        // The stranger operation never reaches the service.
        assert_eq!(names, ["start", "get", "query", "pause", "cancel"]);
        let operation = calls[0]
            .1
            .operation
            .clone()
            .expect("start runs in the operation");
        for (name, authority) in calls.iter() {
            assert_eq!(authority.tenant, TENANT, "{name}");
            assert_eq!(
                authority.caller.as_deref(),
                Some(inst_id.as_str()),
                "{name}"
            );
        }
        assert_eq!(calls[1].1.operation, None);
        assert_eq!(calls[3].1.operation, None, "pause went without one");
        assert_eq!(calls[4].1.operation.as_ref(), Some(&operation));
    }
}

mod workflow_api_presign {
    use super::*;
    use runtara_component_host::{PresignError, PresignHost};
    use runtara_workflow_api::{PresignRequest, PresignResponse};

    struct FakePresignHost;

    #[async_trait::async_trait]
    impl PresignHost for FakePresignHost {
        async fn presign(
            &self,
            tenant_id: &str,
            connection_id: &str,
            request: PresignRequest,
        ) -> std::result::Result<PresignResponse, PresignError> {
            Ok(PresignResponse {
                url: format!(
                    "https://storage.example/{tenant_id}/{connection_id}{}?method={}",
                    request.path, request.method
                ),
                expires_in_seconds: request.expires_in_seconds,
            })
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn workflow_api_presign_forwards_to_host() {
        let h = harness_with(HostServices {
            presign: Some(Arc::new(FakePresignHost)),
            ..Default::default()
        })
        .await;
        let inst_id = unique("inst-workflow-api-presign");
        let input =
            serde_json::to_vec(&serde_json::json!({"data": {"mode": "presign"}, "variables": {}}))
                .unwrap();
        assert!(
            h.persistence
                .try_register_instance(inst_id.as_str(), TENANT, Some(&input))
                .await
                .expect("register instance")
        );
        let handle = h
            .runner
            .try_launch_detached(&h.options(inst_id.as_str()))
            .await
            .expect("launch");
        tokio::time::timeout(
            Duration::from_secs(30),
            h.runner.wait_for_exit(&handle, Duration::from_millis(50)),
        )
        .await
        .expect("wait_for_exit hung");
        let instance = h
            .persistence
            .get_instance(inst_id.as_str())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            instance.status,
            runtara_core::domain::InstanceStatus::Completed,
            "{instance:?}"
        );
        let output: serde_json::Value =
            serde_json::from_slice(instance.output.as_deref().unwrap()).unwrap();
        assert_eq!(
            output["presign"],
            serde_json::json!({
                "url": "https://storage.example/runner-test/s3/b/k?method=GET",
                "expiresInSeconds": 60,
            })
        );
    }
}

/// Migrated from `e2e/test_lost_executor_fenced.sh`: a lost executor is
/// reported `RunExitReport::Lost` while its guest is still running, recovery
/// revokes its root lease, the zombie guest's next checkpoint write is fenced
/// (superseded) and its guest stopped, and launch 2 replays checkpoint 1 and
/// finishes the run once.
mod lost_executor_fenced {
    use super::*;
    use runtara_component_host::outbound_http::{
        OutboundContext, OutboundError, OutboundHttpHost, RequestOptions, Response,
    };
    use runtara_core::domain::InstanceStatus;
    use runtara_environment::launch_dispatcher::{LaunchDispatcher, LaunchLifecycleObservers};
    use runtara_environment::launch_queue::{EnqueueRequest, LaunchKind, LaunchRepository};
    use runtara_environment::runner::ContainerMetrics;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::sync::Notify;

    /// Holds launch 1's outbound HTTP call so the test can deterministically
    /// report launch 1 lost while the guest is live, then release launch 1 so
    /// it hits its next checkpoint and proves fencing.
    struct GateHttp {
        calls: AtomicUsize,
        first_entered: Notify,
        release_first: Notify,
        released: AtomicBool,
    }

    impl GateHttp {
        fn new() -> Self {
            Self {
                calls: AtomicUsize::new(0),
                first_entered: Notify::new(),
                release_first: Notify::new(),
                released: AtomicBool::new(false),
            }
        }
    }

    #[async_trait::async_trait]
    impl OutboundHttpHost for GateHttp {
        async fn request(
            &self,
            _context: &OutboundContext,
            _request: RequestOptions,
        ) -> Result<Response, OutboundError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 1 {
                self.first_entered.notify_waiters();
                while !self.released.load(Ordering::SeqCst) {
                    self.release_first.notified().await;
                }
            }
            Ok(Response {
                status: 200,
                headers: Vec::new(),
                body: b"ok".to_vec(),
            })
        }
    }

    /// Wraps the test's runner and reports the 1st launch lost when
    /// `lose_first` fires while keeping the inner guest running (`stop` is a
    /// no-op for the lost handle, as on an unreachable node).
    struct LosingRunner {
        inner: Arc<dyn Runner>,
        launches: AtomicUsize,
        lost_handle: Mutex<Option<RunnerHandle>>,
        lose_requested: AtomicBool,
        lose_now: Notify,
        lost_reported: AtomicBool,
    }

    impl LosingRunner {
        fn new(inner: Arc<dyn Runner>) -> Self {
            Self {
                inner,
                launches: AtomicUsize::new(0),
                lost_handle: Mutex::new(None),
                lose_requested: AtomicBool::new(false),
                lose_now: Notify::new(),
                lost_reported: AtomicBool::new(false),
            }
        }

        fn lose_first(&self) {
            self.lose_requested.store(true, Ordering::SeqCst);
            self.lose_now.notify_waiters();
        }

        fn is_lost(&self, handle: &RunnerHandle) -> bool {
            self.lost_reported.load(Ordering::SeqCst)
                && self
                    .lost_handle
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|h| h.handle_id == handle.handle_id)
        }
    }

    #[async_trait::async_trait]
    impl Runner for LosingRunner {
        fn runner_type(&self) -> &'static str {
            "losing-test"
        }

        async fn try_launch_detached(&self, options: &LaunchOptions) -> RunnerResult<RunnerHandle> {
            let count = self.launches.fetch_add(1, Ordering::SeqCst) + 1;
            let handle = self.inner.try_launch_detached(options).await?;
            if count == 1 {
                *self.lost_handle.lock().unwrap() = Some(handle.clone());
            }
            Ok(handle)
        }

        async fn is_running(&self, handle: &RunnerHandle) -> bool {
            !self.is_lost(handle) && self.inner.is_running(handle).await
        }

        async fn stop(&self, handle: &RunnerHandle) -> RunnerResult<()> {
            if self.is_lost(handle) {
                return Ok(());
            }
            self.inner.stop(handle).await
        }

        async fn take_exit_report(&self, handle: &RunnerHandle) -> Option<RunExitReport> {
            if self.is_lost(handle) {
                return Some(RunExitReport::Lost {
                    reason: "simulated lost executor".into(),
                });
            }
            self.inner.take_exit_report(handle).await
        }

        async fn collect_result(
            &self,
            handle: &RunnerHandle,
        ) -> (Option<serde_json::Value>, Option<String>, ContainerMetrics) {
            self.inner.collect_result(handle).await
        }

        async fn wait_for_exit(&self, handle: &RunnerHandle, poll_interval: Duration) {
            let is_first = self
                .lost_handle
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|h| h.handle_id == handle.handle_id);
            if !is_first {
                return self.inner.wait_for_exit(handle, poll_interval).await;
            }
            let notified = self.lose_now.notified();
            if self.lose_requested.load(Ordering::SeqCst) {
                self.lost_reported.store(true, Ordering::SeqCst);
                return;
            }
            tokio::select! {
                _ = self.inner.wait_for_exit(handle, poll_interval) => {}
                _ = notified => {
                    self.lost_reported.store(true, Ordering::SeqCst);
                }
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_lost_executor_is_fenced_and_its_run_finishes_once() {
        let gate_http = Arc::new(GateHttp::new());
        let h = harness_with(HostServices {
            outbound_http: Some(gate_http.clone()),
            ..Default::default()
        })
        .await;
        let inner = h.runner.clone();
        let runner = Arc::new(LosingRunner::new(inner.clone()));

        let inst_id = unique("lost-fenced");
        let image_id = unique("lost-fenced-img");
        let tenant = TENANT;
        let input = serde_json::to_vec(&serde_json::json!({
            "data": {"mode": "fenced-steps"},
            "variables": {}
        }))
        .unwrap();
        assert!(
            h.persistence
                .try_register_instance(&inst_id, tenant, Some(&input))
                .await
                .unwrap()
        );
        let digest = h.probe.clone();
        sqlx::query(
            "INSERT INTO images (image_id, tenant_id, name, binary_path, binary_digest) VALUES ($1, $2, $1, $3, $4)",
        )
        .bind(&image_id)
        .bind(tenant)
        .bind(digest.to_string())
        .bind(digest.as_str())
        .execute(&h.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO instance_images (instance_id, image_id, tenant_id, env, timeout_seconds, created_at) VALUES ($1, $2, $3, NULL, 30, NOW())",
        )
        .bind(&inst_id)
        .bind(&image_id)
        .bind(tenant)
        .execute(&h.pool)
        .await
        .unwrap();

        let repo = LaunchRepository::new(h.pool.clone());
        let launch_1 = unique("launch-1");
        repo.enqueue(EnqueueRequest::immediate(
            launch_1,
            &inst_id,
            tenant,
            &image_id,
            LaunchKind::Start,
            Duration::from_secs(60),
        ))
        .await
        .unwrap();

        let dispatcher = LaunchDispatcher::new(
            h.pool.clone(),
            Arc::clone(&h.persistence),
            runner.clone(),
            Arc::new(Notify::new()),
            LaunchLifecycleObservers::default(),
        );

        // 1. RUN: launch 1 writes checkpoint step-1 and pauses in GateHttp.
        let entered = gate_http.first_entered.notified();
        assert_eq!(dispatcher.dispatch_once().await.unwrap(), 1);
        tokio::time::timeout(Duration::from_secs(15), entered)
            .await
            .expect("launch 1 did not reach step HTTP call");
        assert!(
            !h.persistence
                .list_checkpoints(&inst_id, Some("probe~0.step-1"), 10, 0, None, None)
                .await
                .unwrap()
                .is_empty(),
            "launch 1 must have checkpointed step-1 before losing executor"
        );

        // 2. LOSE: report launch 1 lost; dispatcher suspends with executor_lost
        //    (revoking launch 1's root lease).
        runner.lose_first();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let meta = h.persistence.get_instance(&inst_id).await.unwrap().unwrap();
                if meta.status == InstanceStatus::Suspended
                    && meta.termination_reason.as_deref() == Some("executor_lost")
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("lost launch was not handed to recovery as executor_lost");

        // 3. FENCE: unblock zombie launch 1; its next checkpoint (step-2) must
        //    be refused (superseded) and its inner guest stopped without writing step-2.
        let first_handle = runner.lost_handle.lock().unwrap().clone().unwrap();
        gate_http.released.store(true, Ordering::SeqCst);
        gate_http.release_first.notify_waiters();
        tokio::time::timeout(
            Duration::from_secs(15),
            inner.wait_for_exit(&first_handle, Duration::from_millis(25)),
        )
        .await
        .expect("zombie launch 1 guest was not stopped by fencing");
        assert!(
            h.persistence
                .list_checkpoints(&inst_id, Some("probe~0.step-2"), 10, 0, None, None)
                .await
                .unwrap()
                .is_empty(),
            "fenced zombie guest must NOT write step-2"
        );
        let meta = h.persistence.get_instance(&inst_id).await.unwrap().unwrap();
        assert_eq!(meta.status, InstanceStatus::Suspended);

        // 4. ONCE: relaunch as launch 2, which replays step-1, writes step-2, and completes.
        let launch_2 = unique("launch-2");
        repo.enqueue(EnqueueRequest::immediate(
            launch_2,
            &inst_id,
            tenant,
            &image_id,
            LaunchKind::Resume,
            Duration::from_secs(60),
        ))
        .await
        .unwrap();
        assert_eq!(dispatcher.dispatch_once().await.unwrap(), 1);
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let meta = h.persistence.get_instance(&inst_id).await.unwrap().unwrap();
                if meta.status == InstanceStatus::Completed {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("launch 2 did not complete the run");

        assert_eq!(runner.launches.load(Ordering::SeqCst), 2);
        let final_inst = h.persistence.get_instance(&inst_id).await.unwrap().unwrap();
        let output: serde_json::Value =
            serde_json::from_slice(final_inst.output.as_deref().unwrap()).unwrap();
        assert_eq!(output["step2Stored"], serde_json::json!(true), "{output}");
        assert_eq!(output["step2"], serde_json::json!("2"), "{output}");
    }
}

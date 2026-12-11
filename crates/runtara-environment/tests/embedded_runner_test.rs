// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! EmbeddedWasmRunner integration tests: what only the embedded runner does.
//!
//! The run semantics these tests once covered are in `runner_test.rs`, on a
//! runner. What remains here is the embedded runner's own: aborting a guest
//! still in its instantiation, its prepare phase, and the legacy
//! capabilities-ABI entry whose return value is the run's terminal. They go
//! with the embedded runner (docs/runner-only.md, step 5).
//!
//! Components are authored in WAT (no SDK, no HTTP) and persistence is the real
//! database. What the SDK would normally report to runtara-core is pre-seeded so
//! `run()`'s output/error mapping is exercised end to end without a server
//! stack.
//!
//! Feature-gated on `db-integration-tests` via `required-features` in
//! Cargo.toml. These are `multi_thread` and not serialised, so every instance id
//! is minted fresh — the database is shared with the rest of the suite.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use runtara_core::persistence::Persistence;
use runtara_environment::runner::{
    EmbeddedWasmRunner, LaunchOptions, Runner, RunnerError, WorkflowRunnerConfig,
};
use runtara_store_postgres::PostgresPersistence;
use uuid::Uuid;

/// An instance id no concurrently-running test can also be using.
fn unique(prefix: &str) -> String {
    format!("{prefix}-{}", Uuid::new_v4())
}

/// `invoke` body returning `Ok(completed("{\"ok\":1}"))`.
const COMPLETED: &str = r#"(i32.store8 (i32.const 2048) (i32.const 0))
      (i32.store8 (i32.const 2056) (i32.const 0))
      (i32.store (i32.const 2060) (i32.const 1088)) (i32.store (i32.const 2064) (i32.const 8))
      (i32.const 2048)"#;

/// A workflow entry that completes — the embedded analogue of exit code 0.
fn run_ok() -> String {
    entry_wat(COMPLETED)
}

struct Harness {
    runner: Arc<EmbeddedWasmRunner>,
    persistence: Arc<dyn Persistence>,
    pool: sqlx::PgPool,
    dir: tempfile::TempDir,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().expect("tempdir");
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
    let config = WorkflowRunnerConfig {
        data_dir: dir.path().join("data"),
        default_timeout: Duration::from_secs(30),
        skip_cert_verification: false,
    };
    let runner = EmbeddedWasmRunner::new(config, Arc::clone(&persistence), artifacts().clone())
        .expect("embedded runner")
        // The integration binary is not `runtara-server`, so it cannot serve
        // the production hidden precompile-child command. Opt in explicitly
        // to the protocol-compatible test helper instead.
        .with_in_process_precompiler_for_tests();
    Harness {
        runner: Arc::new(runner),
        persistence,
        pool,
        dir,
    }
}

/// Unlike a looping `invoke`, this never reaches an exported function.
/// Emergency grace must cover instantiation as well as a non-cooperative
/// invocation.
fn initializer_spin() -> String {
    entry_core_wat(
        "(func $init (loop $spin (br $spin))) (start $init)",
        COMPLETED,
    )
}

async fn public_stop_aborts_non_cooperative_guest(wat: &str, grace: u64, peer: bool) {
    use runtara_core::domain::InstanceStatus;
    use runtara_environment::container_registry::{ContainerInfo, ContainerRegistry};
    use runtara_environment::handlers::{
        EnvironmentHandlerState, StopInstanceRequest, handle_stop_instance,
    };

    let h = harness().await;
    let inst_id = unique("public-stop-spin");
    let wasm = write_component(h.dir.path(), "spin.wasm", wat);
    seed_detached_instance(&h, &inst_id).await;
    let handle = h
        .runner
        .try_launch_detached(&options(&inst_id, &wasm))
        .await
        .unwrap();
    let registry = ContainerRegistry::new(h.pool.clone());
    registry
        .register(&ContainerInfo {
            container_id: handle.handle_id.clone(),
            launch_id: handle.launch_id.clone(),
            instance_id: inst_id.clone(),
            tenant_id: handle.tenant_id.clone(),
            binary_path: wasm.to_string_lossy().into_owned(),
            started_at: handle.started_at,
            timeout_seconds: Some(30),
        })
        .await
        .unwrap();
    let peer_delivery = if peer {
        // Seed the existing running launch claim. The fixture's peer shares
        // persistence but has no access to the owner's native task registry.
        let image_id = unique("remote-abort-image");
        sqlx::query(
            "INSERT INTO images (image_id, tenant_id, name, binary_path) VALUES ($1, $2, $1, $3)",
        )
        .bind(&image_id)
        .bind(&handle.tenant_id)
        .bind(wasm.to_string_lossy().as_ref())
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
    tokio::time::sleep(Duration::from_millis(200)).await;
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
    assert_eq!(instance.status, InstanceStatus::Cancelled);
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

    // A fresh invocation in this runner remains healthy after forced teardown.
    let next_id = unique("after-public-stop");
    let next_wasm = write_component(h.dir.path(), "next.wasm", &run_ok());
    seed_detached_instance(&h, &next_id).await;
    let next = h
        .runner
        .try_launch_detached(&options(&next_id, &next_wasm))
        .await
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(10),
        h.runner.wait_for_exit(&next, Duration::from_millis(10)),
    )
    .await
    .unwrap();
    assert_eq!(h.runner.occupancy().unwrap().held, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn public_stop_grace_aborts_infinite_initializer() {
    public_stop_aborts_non_cooperative_guest(&initializer_spin(), 1, false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_stop_zero_grace_aborts_infinite_initializer() {
    public_stop_aborts_non_cooperative_guest(&initializer_spin(), 0, true).await;
}

fn write_component(dir: &Path, name: &str, wat: &str) -> PathBuf {
    let path = dir.join(name);
    let bytes = wat::parse_str(wat).expect("compile WAT component");
    std::fs::write(&path, bytes).expect("write component");
    path
}

fn options(instance_id: &str, wasm_path: &Path) -> LaunchOptions {
    LaunchOptions {
        launch_id: format!("launch-{instance_id}"),
        instance_id: instance_id.to_string(),
        tenant_id: "embedded-test".to_string(),
        workflow_digest: artifacts().add(wasm_path),
        preparation_attempt: None,
        preparation_deadline: None,
        input: serde_json::Value::Null,
        timeout: Duration::from_secs(30),
        checkpoint_id: None,
        env: HashMap::new(),
        prepersisted_input: None,
        launch_kind: runtara_environment::launch_queue::LaunchKind::Start,
        start_gate: None,
        memory_limit_bytes: None,
    }
}

/// Durable preparation must read the same canonical input envelope that a
/// production launch persists before it reaches the runner.
async fn seed_detached_instance(harness: &Harness, instance_id: &str) {
    const INPUT: &[u8] = br#"{\"data\":{},\"variables\":{}}"#;

    assert!(
        harness
            .persistence
            .try_register_instance(instance_id, "embedded-test", Some(INPUT))
            .await
            .expect("register detached instance"),
        "the freshly generated test instance id must be claimed"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_component_fails_during_preparation() {
    let h = harness().await;
    let inst_id = unique("inst-invalid-preparation");
    let invalid = h.dir.path().join("invalid.wasm");
    std::fs::write(&invalid, b"not a wasm component").expect("write invalid artifact");

    let error = h
        .runner
        .try_prepare_launch(&options(inst_id.as_str(), &invalid))
        .await
        .expect_err("invalid artifact must fail before a run permit or gate handoff");
    assert!(
        matches!(error, RunnerError::StartFailed(_)),
        "invalid preparation must be reported as a pre-start failure: {error}"
    );
}

/// A workflow entry whose `invoke` returns `result` (a WAT body that leaves
/// the result area's address on the stack), with no runtime import: the
/// return value is the run's only terminal channel.
fn entry_wat(result: &str) -> String {
    entry_core_wat("", result)
}

/// [`entry_wat`] with `core_items` added to its core module.
fn entry_core_wat(core_items: &str, result: &str) -> String {
    format!(
        r#"(component
  (core module $m
    (memory (export "memory") 1)
    (data (i32.const 1024) "BOOM")
    (data (i32.const 1040) "it failed")
    (data (i32.const 1056) "{{\"stepId\":\"s\"}}")
    (data (i32.const 1088) "{{\"ok\":1}}")
    (func (export "realloc") (param i32 i32 i32 i32) (result i32) i32.const 4096)
    {core_items}
    (func (export "invoke") (param i32 i32 i32 i32) (result i32)
      {result}))
  (core instance $i (instantiate $m))
  (type $error (record (field "code" string) (field "message" string)
    (field "category" string) (field "severity" string) (field "retryable" bool)
    (field "retry-after-ms" (option u64)) (field "attributes" (option string))
    (field "details" (option string))))
  (type $signal (record (field "checkpoint-id" string) (field "deadline-ms" (option u64))))
  (type $wake (variant (case "at" u64) (case "on-signal" $signal) (case "on-resume")
    (case "instances" string)))
  (type $suspension (record (field "wakes" (list $wake)) (field "state" (list u8))))
  (type $outcome (variant (case "completed" (list u8)) (case "suspended" $suspension)))
  (func $invoke async (param "capability-id" string) (param "input" (list u8))
    (result (result $outcome (error $error)))
    (canon lift (core func $i "invoke") (memory (core memory $i "memory")) (realloc (core func $i "realloc"))))
  (instance $entry (export "error-info" (type $error)) (export "signal-wait" (type $signal))
    (export "wake" (type $wake)) (export "suspension" (type $suspension))
    (export "outcome" (type $outcome)) (export "invoke" (func $invoke)))
  (export "runtara:agent-workflow-agent/capabilities@1.0.0" (instance $entry)))"#
    )
}

/// The runner persists a run's terminal result once, from the value its
/// entry returned. A failure records `details` verbatim: before, a guest
/// that returned an error without calling `fail` was later recorded as
/// crashed with no error.
#[tokio::test(flavor = "multi_thread")]
async fn the_returned_result_is_the_persisted_terminal() {
    let h = harness().await;
    let failed = r#"(i32.store8 (i32.const 2048) (i32.const 1))
      (i32.store (i32.const 2056) (i32.const 1024)) (i32.store (i32.const 2060) (i32.const 4))
      (i32.store (i32.const 2064) (i32.const 1040)) (i32.store (i32.const 2068) (i32.const 9))
      (i32.store8 (i32.const 2124) (i32.const 1))
      (i32.store (i32.const 2128) (i32.const 1056)) (i32.store (i32.const 2132) (i32.const 14))
      (i32.const 2048)"#;
    let completed = r#"(i32.store8 (i32.const 2048) (i32.const 0))
      (i32.store8 (i32.const 2056) (i32.const 0))
      (i32.store (i32.const 2060) (i32.const 1088)) (i32.store (i32.const 2064) (i32.const 8))
      (i32.const 2048)"#;
    for (name, body) in [("failed", failed), ("completed", completed)] {
        let inst_id = unique(&format!("inst-terminal-{name}"));
        let wasm = write_component(h.dir.path(), &format!("{name}.wasm"), &entry_wat(body));
        seed_detached_instance(&h, inst_id.as_str()).await;
        let handle = h
            .runner
            .try_launch_detached(&options(inst_id.as_str(), &wasm))
            .await
            .expect("launch");
        tokio::time::timeout(
            Duration::from_secs(10),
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
        if name == "failed" {
            assert_eq!(
                instance.status,
                runtara_core::domain::InstanceStatus::Failed
            );
            assert_eq!(instance.error.as_deref(), Some(r#"{"stepId":"s"}"#));
        } else {
            assert_eq!(
                instance.status,
                runtara_core::domain::InstanceStatus::Completed
            );
            assert_eq!(instance.output.as_deref(), Some(br#"{"ok":1}"#.as_slice()));
        }
    }
}

/// The built components: `RUNTARA_AGENT_COMPONENTS_DIR` when set (the same
/// directory the runner takes the stdlib from), else the workspace's
/// `target/wasm32-wasip2/release`.
/// Where this binary's launches find the components they wrote.
fn artifacts() -> &'static std::sync::Arc<runtara_artifact_store::test_support::FileMapStore> {
    static STORE: std::sync::OnceLock<
        std::sync::Arc<runtara_artifact_store::test_support::FileMapStore>,
    > = std::sync::OnceLock::new();
    STORE.get_or_init(Default::default)
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Database tests for durable launch queue state transitions.

mod common;

use std::{sync::Arc, time::Duration};

use common::TestContext;
use runtara_core::persistence::Persistence;
use runtara_environment::instance_repository::InstanceRepository;
use runtara_environment::runner::{MockRunner, Runner, RunnerHandle};
use runtara_environment::{
    launch_dispatcher::LaunchDispatcher,
    launch_queue::{
        CancelOutcome, EnqueueOutcome, EnqueueRequest, InitialLaunchOutcome, InitialLaunchRequest,
        LAUNCH_QUEUE_TIMEOUT, LaunchKind, LaunchQueueError, LaunchRepository, LaunchState,
    },
};
use runtara_store_postgres::PostgresPersistence;
use sqlx::PgPool;
use uuid::Uuid;

struct LaunchFixture {
    tenant_id: String,
    instance_id: String,
    image_id: String,
}

async fn fixture(context: &TestContext) -> LaunchFixture {
    let tenant_id = format!("launch-queue-{}", Uuid::new_v4());
    context.cleanup_tenant(&tenant_id).await;

    let image_id = context
        .create_test_image(&tenant_id, "durable-launch")
        .await
        .to_string();
    let instance_id = Uuid::new_v4().to_string();
    // Seed the pending instance and its image binding the way
    // `LaunchRepository::claim_initial` does, without going through the
    // repository this file is testing.
    let persistence = PostgresPersistence::new(context.pool.clone());
    persistence
        .register_instance(&instance_id, &tenant_id)
        .await
        .expect("instance must register");
    // The dispatcher's preflight reads the durable input before it will hand a
    // generation to a runner, so a fixture that registers without one leaves the
    // launch stuck in the queue rather than failing loudly.
    persistence
        .store_instance_input(&instance_id, br#"{}"#)
        .await
        .expect("durable input must persist");
    sqlx::query(
        "INSERT INTO instance_images \
             (instance_id, image_id, tenant_id, env, timeout_seconds, created_at) \
         VALUES ($1, $2, $3, NULL, NULL, NOW())",
    )
    .bind(&instance_id)
    .bind(&image_id)
    .bind(&tenant_id)
    .execute(&context.pool)
    .await
    .expect("image binding must persist");

    LaunchFixture {
        tenant_id,
        instance_id,
        image_id,
    }
}

fn request(
    fixture: &LaunchFixture,
    launch_id: impl Into<String>,
    kind: LaunchKind,
    queue_timeout: Duration,
) -> EnqueueRequest {
    EnqueueRequest::immediate(
        launch_id,
        &fixture.instance_id,
        &fixture.tenant_id,
        &fixture.image_id,
        kind,
        queue_timeout,
    )
}

async fn set_instance_status(pool: &PgPool, instance_id: &str, status: &str) {
    sqlx::query(
        r#"
        UPDATE instances
        SET status = $2::instance_status,
            finished_at = NULL,
            termination_reason = NULL
        WHERE instance_id = $1
        "#,
    )
    .bind(instance_id)
    .bind(status)
    .execute(pool)
    .await
    .expect("instance status update must succeed");
}

async fn instance_result(
    pool: &PgPool,
    instance_id: &str,
) -> (String, Option<String>, Option<String>) {
    sqlx::query_as(
        r#"
        SELECT status::TEXT, termination_reason::TEXT, error
        FROM instances
        WHERE instance_id = $1
        "#,
    )
    .bind(instance_id)
    .fetch_one(pool)
    .await
    .expect("instance must exist")
}

async fn owned_running_registration(
    context: &TestContext,
) -> (
    LaunchFixture,
    runtara_environment::launch_queue::RunningLaunch,
    runtara_environment::container_registry::ContainerInfo,
) {
    use runtara_environment::container_registry::{ContainerInfo, ContainerRegistry};
    let fixture = fixture(context).await;
    let repository = LaunchRepository::new(context.pool.clone());
    let id = Uuid::new_v4().to_string();
    repository
        .enqueue(request(
            &fixture,
            &id,
            LaunchKind::Start,
            Duration::from_secs(60),
        ))
        .await
        .unwrap();
    let claim = repository
        .claim_ready("live-owner", Duration::from_secs(60), 1)
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(claim.launch_id, id);
    repository
        .begin_start(&id, "live-owner", claim.attempt_count)
        .await
        .unwrap()
        .unwrap();
    let container = ContainerInfo {
        container_id: Uuid::new_v4().to_string(),
        launch_id: id.clone(),
        instance_id: fixture.instance_id.clone(),
        tenant_id: fixture.tenant_id.clone(),
        binary_path: "/fixture/owned.wasm".into(),
        started_at: chrono::Utc::now(),
        timeout_seconds: Some(60),
    };
    ContainerRegistry::new(context.pool.clone())
        .register(&container)
        .await
        .unwrap();
    // The dispatcher promotes under the runner registration it registered.
    let running = repository
        .mark_running(
            &id,
            "live-owner",
            claim.attempt_count,
            &container.container_id,
        )
        .await
        .unwrap()
        .unwrap();
    repository
        .confirm_gate_open(&id, claim.attempt_count)
        .await
        .unwrap()
        .unwrap();
    (fixture, running, container)
}

#[tokio::test]
async fn live_running_owner_is_retained_and_cannot_be_recovered_by_a_peer() {
    use runtara_environment::{
        container_registry::ContainerRegistry,
        recovery::{RecoveryPolicy, recover_registered_with},
    };
    let context = TestContext::new().await.unwrap();
    let (fixture, running, container) = owned_running_registration(&context).await;
    assert_eq!(running.lease_owner.as_deref(), Some("live-owner"));
    assert!(running.lease_expires_at.is_some());
    let persistence = PostgresPersistence::new(context.pool.clone());
    assert!(
        recover_registered_with(
            &context.pool,
            &persistence,
            &container,
            RecoveryPolicy::default(),
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(
        instance_result(&context.pool, &fixture.instance_id).await.0,
        "running"
    );
    assert!(
        ContainerRegistry::new(context.pool.clone())
            .get(&fixture.instance_id)
            .await
            .unwrap()
            .is_some()
    );
    let repository = LaunchRepository::new(context.pool.clone());
    for (owner, attempt, handle) in [
        (
            "peer",
            running.attempt_count,
            container.container_id.as_str(),
        ),
        (
            "live-owner",
            running.attempt_count + 1,
            container.container_id.as_str(),
        ),
        ("live-owner", running.attempt_count, "stale-physical-handle"),
    ] {
        assert!(
            !repository
                .renew_running_lease(
                    &running.launch_id,
                    owner,
                    attempt,
                    handle,
                    Duration::from_secs(90)
                )
                .await
                .unwrap()
        );
    }
    assert!(
        repository
            .renew_running_lease(
                &running.launch_id,
                "live-owner",
                running.attempt_count,
                &container.container_id,
                Duration::from_secs(90)
            )
            .await
            .unwrap()
    );
    let renewed = repository.get(&running.launch_id).await.unwrap().unwrap();
    assert!(renewed.lease_expires_at > running.lease_expires_at);
    context.cleanup_tenant(&fixture.tenant_id).await;
}

#[tokio::test]
async fn expired_running_owner_cannot_renew_and_is_recovered_once() {
    use runtara_environment::{
        container_registry::ContainerRegistry,
        recovery::{RecoveryOutcome, RecoveryPolicy, recover_registered_with},
    };
    let context = TestContext::new().await.unwrap();
    let (fixture, running, container) = owned_running_registration(&context).await;
    sqlx::query("UPDATE instance_launches SET lease_expires_at = clock_timestamp() - INTERVAL '1 second' WHERE launch_id = $1")
        .bind(&running.launch_id).execute(&context.pool).await.unwrap();
    let repository = LaunchRepository::new(context.pool.clone());
    assert!(
        !repository
            .renew_running_lease(
                &running.launch_id,
                "live-owner",
                running.attempt_count,
                &container.container_id,
                Duration::from_secs(90)
            )
            .await
            .unwrap()
    );
    let persistence = PostgresPersistence::new(context.pool.clone());
    let fences = persistence.invocation_fences().unwrap();
    // Promotion claimed the run's root lease under its registration.
    let old_lease = running.root_lease.clone();
    assert_eq!(old_lease.owner, container.container_id);
    let inputs = persistence.input_requests().unwrap();
    let spec = runtara_core::persistence::inputs::InputRequestSpec {
        signal_id: "waiting/input".into(),
        response_schema: None,
        metadata: serde_json::json!({}),
        deadline: None,
        on_timeout: Default::default(),
    };
    inputs
        .register_input(
            &runtara_core::persistence::inputs::InputAuthority::LeasedRoot(old_lease.clone()),
            &spec,
        )
        .await
        .unwrap();
    assert_eq!(
        recover_registered_with(
            &context.pool,
            &persistence,
            &container,
            RecoveryPolicy::default(),
        )
        .await
        .unwrap(),
        Some(RecoveryOutcome::Recovered)
    );
    let revoked = fences
        .get_invocation_lease(&fixture.tenant_id, &fixture.instance_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(revoked.lease, old_lease);
    assert!(
        !revoked.active,
        "orphan recovery must revoke the execution fence before relaunch"
    );
    assert_eq!(
        inputs
            .list_inputs(
                &fixture.tenant_id,
                std::slice::from_ref(&fixture.instance_id),
                0,
                10
            )
            .await
            .unwrap()
            .total_count,
        1
    );
    runtara_core::persistence::inputs::submit_input(
        inputs,
        &fixture.tenant_id,
        &fixture.instance_id,
        &spec.request_id(&fixture.instance_id),
        "after-crash",
        &serde_json::json!({"value":42}),
    )
    .await
    .unwrap();
    assert_eq!(
        instance_result(&context.pool, &fixture.instance_id).await.0,
        "suspended"
    );
    assert!(
        ContainerRegistry::new(context.pool.clone())
            .get(&fixture.instance_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        recover_registered_with(
            &context.pool,
            &persistence,
            &container,
            RecoveryPolicy::default(),
        )
        .await
        .unwrap()
        .is_none()
    );
    context.cleanup_tenant(&fixture.tenant_id).await;
}

#[tokio::test]
async fn observed_failure_survives_owner_expiry_without_reopening_its_wait() {
    use runtara_core::persistence::inputs::{
        InputAuthority, InputClosure, InputRequestSpec, InputState,
    };
    use runtara_environment::{
        container_registry::ContainerRegistry,
        recovery::{RecoveryOutcome, RecoveryPolicy, recover_registered_with},
    };
    let context = TestContext::new().await.unwrap();
    let (fixture, running, container) = owned_running_registration(&context).await;
    let persistence = PostgresPersistence::new(context.pool.clone());
    let inputs = persistence.input_requests().unwrap();
    let request = inputs
        .register_input(
            &InputAuthority::LeasedRoot(running.root_lease.clone()),
            &InputRequestSpec {
                signal_id: "abandoned-wait".into(),
                response_schema: None,
                metadata: serde_json::json!({}),
                deadline: None,
                on_timeout: Default::default(),
            },
        )
        .await
        .unwrap();
    // The process died after persisting the exit intent, before terminal cleanup.
    sqlx::query("UPDATE container_registry SET observed_exit = $2 WHERE instance_id = $1")
        .bind(&fixture.instance_id)
        .bind(
            serde_json::json!({"kind":"crash", "error":"mandatory closure failed", "stderr":null}),
        )
        .execute(&context.pool)
        .await
        .unwrap();
    assert!(
        recover_registered_with(
            &context.pool,
            &persistence,
            &container,
            RecoveryPolicy::default()
        )
        .await
        .unwrap()
        .is_none(),
        "a peer cannot take a live owner's registration"
    );
    assert_eq!(
        inputs
            .get_input(
                &fixture.tenant_id,
                &fixture.instance_id,
                &request.request_id
            )
            .await
            .unwrap()
            .state,
        InputState::Open
    );
    sqlx::query("UPDATE instance_launches SET lease_expires_at = clock_timestamp() - INTERVAL '1 second' WHERE launch_id = $1")
        .bind(&running.launch_id).execute(&context.pool).await.unwrap();
    assert_eq!(
        recover_registered_with(
            &context.pool,
            &persistence,
            &container,
            RecoveryPolicy::default()
        )
        .await
        .unwrap(),
        Some(RecoveryOutcome::Failed)
    );
    assert!(matches!(
        inputs
            .get_input(
                &fixture.tenant_id,
                &fixture.instance_id,
                &request.request_id
            )
            .await
            .unwrap()
            .state,
        InputState::Closed {
            reason: InputClosure::InstanceTerminated,
            ..
        }
    ));
    let root = persistence
        .get_instance_meta(&fixture.instance_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(root.status, runtara_core::domain::InstanceStatus::Failed);
    assert!(root.sleep_until.is_none());
    assert!(
        ContainerRegistry::new(context.pool.clone())
            .get(&fixture.instance_id)
            .await
            .unwrap()
            .is_none()
    );
    context.cleanup_tenant(&fixture.tenant_id).await;
}

#[tokio::test]
async fn expired_owner_snapshot_cannot_recover_a_replacement_handle() {
    use runtara_environment::{
        container_registry::ContainerRegistry,
        recovery::{RecoveryPolicy, recover_registered_with},
    };
    let context = TestContext::new().await.unwrap();
    let (fixture, running, old) = owned_running_registration(&context).await;
    sqlx::query("UPDATE instance_launches SET lease_expires_at = clock_timestamp() - INTERVAL '1 second' WHERE launch_id = $1")
        .bind(&running.launch_id).execute(&context.pool).await.unwrap();
    let mut current = old.clone();
    current.container_id = Uuid::new_v4().to_string();
    let registry = ContainerRegistry::new(context.pool.clone());
    registry.register(&current).await.unwrap();
    let persistence = PostgresPersistence::new(context.pool.clone());
    assert!(
        recover_registered_with(&context.pool, &persistence, &old, RecoveryPolicy::default(),)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        instance_result(&context.pool, &fixture.instance_id).await.0,
        "running"
    );
    assert_eq!(
        registry
            .get(&fixture.instance_id)
            .await
            .unwrap()
            .unwrap()
            .container_id,
        current.container_id
    );
    context.cleanup_tenant(&fixture.tenant_id).await;
}

#[tokio::test]
async fn launch_is_idempotent_and_parking_releases_the_active_generation() {
    let context = TestContext::new().await.expect("test database must start");
    let fixture = fixture(&context).await;
    let repository = LaunchRepository::new(context.pool.clone());
    let first_id = Uuid::new_v4().to_string();
    let competing_id = Uuid::new_v4().to_string();
    let barrier = Arc::new(tokio::sync::Barrier::new(3));
    let first_task = {
        let repository = repository.clone();
        let request = request(
            &fixture,
            &first_id,
            LaunchKind::Start,
            Duration::from_secs(60),
        );
        let barrier = barrier.clone();
        tokio::spawn(async move {
            barrier.wait().await;
            repository.enqueue(request).await
        })
    };
    let competing_task = {
        let repository = repository.clone();
        let request = request(
            &fixture,
            &competing_id,
            LaunchKind::Start,
            Duration::from_secs(60),
        );
        let barrier = barrier.clone();
        tokio::spawn(async move {
            barrier.wait().await;
            repository.enqueue(request).await
        })
    };
    barrier.wait().await;

    let first = match (
        first_task.await.expect("first enqueue task must not panic"),
        competing_task
            .await
            .expect("competing enqueue task must not panic"),
    ) {
        (Ok(EnqueueOutcome::Enqueued(launch)), Ok(EnqueueOutcome::Existing(existing)))
        | (Ok(EnqueueOutcome::Existing(existing)), Ok(EnqueueOutcome::Enqueued(launch))) => {
            assert_eq!(existing.launch_id, launch.launch_id);
            launch
        }
        outcomes => panic!("concurrent enqueues must converge, got {outcomes:?}"),
    };
    assert!(first.launch_id == first_id || first.launch_id == competing_id);
    assert_eq!(first.state, LaunchState::Queued);

    let duplicate = repository
        .enqueue(request(
            &fixture,
            &first.launch_id,
            LaunchKind::Start,
            Duration::from_secs(60),
        ))
        .await
        .expect("idempotent enqueue must succeed");
    assert!(matches!(
        duplicate,
        EnqueueOutcome::Existing(ref launch) if launch.launch_id == first.launch_id
    ));

    let claimed = repository
        .claim_ready("dispatcher-a", Duration::from_secs(30), 1)
        .await
        .expect("claim must succeed");
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].state, LaunchState::Leased);
    assert_eq!(claimed[0].attempt_count, 1);
    assert!(
        repository
            .begin_start(&first.launch_id, "dispatcher-a", claimed[0].attempt_count)
            .await
            .expect("start transition must succeed")
            .is_some()
    );
    assert!(
        repository
            .mark_running(
                &first.launch_id,
                "dispatcher-a",
                claimed[0].attempt_count,
                "root-owner"
            )
            .await
            .expect("running transition must succeed")
            .is_some()
    );
    assert_eq!(
        instance_result(&context.pool, &fixture.instance_id).await.0,
        "running",
        "the start gate promotion must update Core in the same durable handoff"
    );
    assert!(matches!(
        repository
            .mark_terminal(&first.launch_id, LaunchState::Suspended, None)
            .await,
        Err(runtara_environment::launch_queue::LaunchQueueError::SuspensionRequiresParkingTransaction)
    ));

    let parked = repository
        .mark_suspended(&first.launch_id)
        .await
        .expect("parking transition must succeed")
        .expect("running generation must be parked");
    assert_eq!(parked.state, LaunchState::Suspended);
    assert_eq!(
        instance_result(&context.pool, &fixture.instance_id).await.0,
        "suspended"
    );

    let resumed = repository
        .enqueue(request(
            &fixture,
            Uuid::new_v4().to_string(),
            LaunchKind::Resume,
            Duration::from_secs(60),
        ))
        .await
        .expect("parked instance must accept its next generation");
    assert!(matches!(resumed, EnqueueOutcome::Enqueued(_)));

    context.cleanup().await;
}

#[tokio::test]
async fn expired_dispatcher_leases_are_recovered_once_and_reclaimed() {
    let context = TestContext::new().await.expect("test database must start");
    let first_fixture = fixture(&context).await;
    let repository = LaunchRepository::new(context.pool.clone());
    let launch_id = Uuid::new_v4().to_string();

    repository
        .enqueue(request(
            &first_fixture,
            &launch_id,
            LaunchKind::Start,
            Duration::from_secs(60),
        ))
        .await
        .expect("enqueue must succeed");
    let claimed = repository
        .claim_ready("dispatcher-a", Duration::from_secs(60), 1)
        .await
        .expect("claim must succeed");
    assert_eq!(claimed[0].state, LaunchState::Leased);

    sqlx::query(
        "UPDATE instance_launches SET lease_expires_at = NOW() - INTERVAL '1 second' WHERE launch_id = $1",
    )
    .bind(&launch_id)
    .execute(&context.pool)
    .await
    .expect("test lease expiry must be writable");

    let recovered = repository
        .recover_expired_leases(1)
        .await
        .expect("expired lease recovery must succeed");
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].state, LaunchState::Queued);
    assert_eq!(recovered[0].attempt_count, 1);
    assert!(recovered[0].lease_owner.is_none());

    let reclaimed = repository
        .claim_ready("dispatcher-b", Duration::from_secs(60), 1)
        .await
        .expect("reclaim must succeed");
    assert_eq!(reclaimed.len(), 1);
    assert_eq!(reclaimed[0].state, LaunchState::Leased);
    assert_eq!(reclaimed[0].lease_owner.as_deref(), Some("dispatcher-b"));
    assert_eq!(reclaimed[0].attempt_count, 2);
    assert!(
        repository
            .recover_expired_leases(1)
            .await
            .expect("a live lease scan must succeed")
            .is_empty()
    );

    // A `starting` row is still behind its closed in-process gate. Once its
    // shared handoff lease expires it is safe to reclaim just like a plain
    // claim; no guest could have crossed into execution under the old owner.
    assert!(
        repository
            .begin_start(&launch_id, "dispatcher-b", reclaimed[0].attempt_count)
            .await
            .expect("starting transition must succeed")
            .is_some()
    );
    sqlx::query(
        "UPDATE instance_launches SET lease_expires_at = NOW() - INTERVAL '1 second' WHERE launch_id = $1",
    )
    .bind(&launch_id)
    .execute(&context.pool)
    .await
    .expect("test start-gate expiry must be writable");
    let recovered_starting = repository
        .recover_expired_leases(1)
        .await
        .expect("expired gated start must be recoverable");
    assert_eq!(recovered_starting.len(), 1);
    assert_eq!(recovered_starting[0].state, LaunchState::Queued);
    assert_eq!(
        instance_result(&context.pool, &first_fixture.instance_id)
            .await
            .0,
        "pending",
        "recovering an unopened gate must not fabricate a Core running state"
    );

    // Rows made by a pre-gate binary carry no marker. Even if their short
    // lease is old, a newly deployed dispatcher must leave them to the legacy
    // recovery/monitor path rather than risk duplicating an already-running
    // guest during a rolling deployment.
    let legacy_fixture = fixture(&context).await;
    let legacy_id = Uuid::new_v4().to_string();
    repository
        .enqueue(request(
            &legacy_fixture,
            &legacy_id,
            LaunchKind::Start,
            Duration::from_secs(60),
        ))
        .await
        .expect("legacy-shaped launch must enqueue");
    let legacy_claimed = repository
        .claim_ready("legacy-dispatcher", Duration::from_secs(60), 2)
        .await
        .expect("legacy-shaped launch must claim");
    let legacy_attempt = legacy_claimed
        .iter()
        .find(|launch| launch.launch_id == legacy_id)
        .expect("legacy-shaped launch must be claimed")
        .attempt_count;
    assert!(
        repository
            .begin_start(&legacy_id, "legacy-dispatcher", legacy_attempt)
            .await
            .expect("test setup start must succeed")
            .is_some()
    );
    sqlx::query(
        r#"
        UPDATE instance_launches
        SET lease_expires_at = NOW() - INTERVAL '1 second',
            start_gate_deadline_at = NULL
        WHERE launch_id = $1
        "#,
    )
    .bind(&legacy_id)
    .execute(&context.pool)
    .await
    .expect("legacy-shaped marker must be removable for rollout test");
    assert!(
        repository
            .recover_expired_leases(1)
            .await
            .expect("rollout-fenced recovery scan must succeed")
            .is_empty(),
        "an unmarked pre-gate start must never be reclaimed as safely unopened"
    );
    assert_eq!(
        repository
            .get(&legacy_id)
            .await
            .expect("legacy-shaped launch read must succeed")
            .expect("legacy-shaped launch must remain")
            .state,
        LaunchState::Starting
    );

    context.cleanup().await;
}

#[tokio::test]
async fn expired_preparation_incarnation_cannot_mutate_a_reclaimed_same_owner_launch() {
    let context = TestContext::new().await.expect("test database must start");
    let fixture = fixture(&context).await;
    let repository = LaunchRepository::new(context.pool.clone());
    let launch_id = Uuid::new_v4().to_string();
    let owner = "preparation-owner";

    repository
        .enqueue(request(
            &fixture,
            &launch_id,
            LaunchKind::Start,
            Duration::from_secs(60),
        ))
        .await
        .expect("launch must enqueue");
    let first = repository
        .claim_ready_for_preparation(owner, Duration::from_secs(60), 1)
        .await
        .expect("preparation claim must succeed")
        .pop()
        .expect("one preparation launch must be claimed");
    assert_eq!(first.state, LaunchState::Preparing);

    sqlx::query(
        "UPDATE instance_launches \
         SET lease_expires_at = clock_timestamp() - INTERVAL '1 second' \
         WHERE launch_id = $1",
    )
    .bind(&launch_id)
    .execute(&context.pool)
    .await
    .expect("test preparation lease must be expirable");

    // An expired compiler may complete after recovery starts. Neither a
    // success, capacity retry, nor hard failure from that old incarnation may
    // mutate the row, even though this dispatcher owner will be reused.
    assert!(
        repository
            .promote_prepared(
                &launch_id,
                owner,
                first.attempt_count,
                Duration::from_secs(30)
            )
            .await
            .expect("stale promotion check must succeed")
            .is_none()
    );
    assert!(
        repository
            .requeue_owned(
                &launch_id,
                owner,
                first.attempt_count,
                Duration::ZERO,
                Some("stale_capacity"),
            )
            .await
            .expect("stale requeue check must succeed")
            .is_none()
    );
    assert!(
        repository
            .fail_before_runner(&launch_id, owner, first.attempt_count, "stale_failure")
            .await
            .expect("stale failure check must succeed")
            .is_none()
    );

    let recovered = repository
        .recover_expired_preparations(Duration::ZERO, 1)
        .await
        .expect("expired preparation must recover");
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].state, LaunchState::Queued);

    let second = repository
        .claim_ready_for_preparation(owner, Duration::from_secs(60), 1)
        .await
        .expect("same owner may reclaim with a fresh incarnation")
        .pop()
        .expect("reclaimed preparation must exist");
    assert!(second.attempt_count > first.attempt_count);
    assert_eq!(second.state, LaunchState::Preparing);

    assert!(
        repository
            .promote_prepared(
                &launch_id,
                owner,
                first.attempt_count,
                Duration::from_secs(30)
            )
            .await
            .expect("old completion after same-owner reclaim must be harmless")
            .is_none()
    );
    assert!(
        repository
            .requeue_owned(
                &launch_id,
                owner,
                first.attempt_count,
                Duration::ZERO,
                Some("stale_capacity"),
            )
            .await
            .expect("old retry after same-owner reclaim must be harmless")
            .is_none()
    );
    assert!(
        repository
            .fail_before_runner(&launch_id, owner, first.attempt_count, "stale_failure")
            .await
            .expect("old failure after same-owner reclaim must be harmless")
            .is_none()
    );
    assert_eq!(
        repository
            .get(&launch_id)
            .await
            .expect("launch must remain readable")
            .expect("launch must remain present")
            .attempt_count,
        second.attempt_count,
        "only the fresh preparation incarnation remains authoritative"
    );

    context.cleanup().await;
}

#[tokio::test]
async fn gate_confirmation_is_fenced_by_attempt_and_real_database_time() {
    let context = TestContext::new().await.expect("test database must start");
    let fixture = fixture(&context).await;
    let repository = LaunchRepository::new(context.pool.clone());
    let launch_id = Uuid::new_v4().to_string();
    let owner = "gate-owner";

    repository
        .enqueue(request(
            &fixture,
            &launch_id,
            LaunchKind::Start,
            Duration::from_secs(60),
        ))
        .await
        .expect("launch must enqueue");
    let claimed = repository
        .claim_ready(owner, Duration::from_secs(60), 1)
        .await
        .expect("launch must claim")
        .pop()
        .expect("one launch must claim");
    repository
        .begin_start(&launch_id, owner, claimed.attempt_count)
        .await
        .expect("start transition must succeed")
        .expect("launch must enter starting");
    let running = repository
        .mark_running(&launch_id, owner, claimed.attempt_count, "root-owner")
        .await
        .expect("running transition must succeed")
        .expect("launch must become running");

    // Model a later recovery incarnation. An old runner must not clear that
    // later attempt's durable marker or terminalize its Core instance.
    let later_attempt = running.attempt_count + 1;
    sqlx::query(
        r#"
        UPDATE instance_launches
        SET attempt_count = $2,
            start_gate_deadline_at = clock_timestamp() + INTERVAL '30 seconds'
        WHERE launch_id = $1
        "#,
    )
    .bind(&launch_id)
    .bind(later_attempt)
    .execute(&context.pool)
    .await
    .expect("test later attempt must be writable");
    assert!(
        repository
            .confirm_gate_open(&launch_id, running.attempt_count)
            .await
            .expect("stale confirmation query must succeed")
            .is_none(),
        "an old runner cannot clear a newer attempt's marker"
    );
    assert!(
        repository
            .fail_unconfirmed_running(
                &launch_id,
                running.attempt_count,
                "stale monitor must not win",
            )
            .await
            .expect("stale terminalization query must succeed")
            .is_none(),
        "an old monitor cannot terminalize a newer attempt"
    );
    let later_marker_is_present: bool = sqlx::query_scalar(
        "SELECT start_gate_deadline_at IS NOT NULL FROM instance_launches WHERE launch_id = $1",
    )
    .bind(&launch_id)
    .fetch_one(&context.pool)
    .await
    .expect("launch must remain readable");
    assert!(
        later_marker_is_present,
        "the later attempt remains recoverably marked"
    );
    assert!(
        repository
            .confirm_gate_open(&launch_id, later_attempt)
            .await
            .expect("current confirmation query must succeed")
            .is_some(),
        "the matching attempt may clear its own marker"
    );

    // Hold the row lock until after its marker deadline. PostgreSQL `NOW()`
    // is transaction-stable, so this regression specifically proves the
    // confirmation predicate uses real `clock_timestamp()` after lock wait.
    sqlx::query(
        "UPDATE instance_launches \
         SET start_gate_deadline_at = clock_timestamp() + INTERVAL '500 milliseconds' \
         WHERE launch_id = $1",
    )
    .bind(&launch_id)
    .execute(&context.pool)
    .await
    .expect("test short gate deadline must be writable");
    let mut transaction = context
        .pool
        .begin()
        .await
        .expect("lock transaction must begin");
    sqlx::query("SELECT launch_id FROM instance_launches WHERE launch_id = $1 FOR UPDATE")
        .bind(&launch_id)
        .execute(&mut *transaction)
        .await
        .expect("test row lock must succeed");
    let delayed_confirmation = {
        let repository = repository.clone();
        let launch_id = launch_id.clone();
        tokio::spawn(async move {
            repository
                .confirm_gate_open(&launch_id, later_attempt)
                .await
        })
    };
    // Do not rely on scheduling the spawned query before the sleep below: it
    // must actually be waiting on this row lock. The test database is single
    // threaded here, and PostgreSQL exposes a blocked UPDATE as a Lock wait.
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let blocked: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) \
                 FROM pg_stat_activity \
                 WHERE datname = current_database() \
                   AND wait_event_type = 'Lock' \
                   AND query LIKE '%UPDATE instance_launches%'",
            )
            .fetch_one(&context.pool)
            .await
            .expect("observe blocked confirmation query");
            if blocked > 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("confirmation query must block on the test row lock");
    tokio::time::sleep(Duration::from_millis(600)).await;
    transaction
        .commit()
        .await
        .expect("test row lock must release");
    assert!(
        delayed_confirmation
            .await
            .expect("confirmation task must not panic")
            .expect("confirmation query must succeed")
            .is_none(),
        "a confirmation blocked past its marker deadline must not clear it"
    );

    context.cleanup().await;
}

/// A runner that never durably crossed the start gate ends its run as
/// `start_gate_failed`. The label was written but missing from the enum, so
/// the terminal write failed with 22P02 and the run only ended later, as a
/// launch-queue timeout.
#[tokio::test]
async fn a_failed_start_gate_ends_the_run_as_start_gate_failed() {
    let context = TestContext::new().await.expect("test database must start");
    let fixture = fixture(&context).await;
    let repository = LaunchRepository::new(context.pool.clone());
    let launch_id = Uuid::new_v4().to_string();
    let owner = "gate-owner";

    repository
        .enqueue(request(
            &fixture,
            &launch_id,
            LaunchKind::Start,
            Duration::from_secs(60),
        ))
        .await
        .expect("launch must enqueue");
    let claimed = repository
        .claim_ready(owner, Duration::from_secs(60), 1)
        .await
        .expect("launch must claim")
        .pop()
        .expect("one launch must claim");
    repository
        .begin_start(&launch_id, owner, claimed.attempt_count)
        .await
        .expect("start transition must succeed")
        .expect("launch must enter starting");
    let running = repository
        .mark_running(&launch_id, owner, claimed.attempt_count, "root-owner")
        .await
        .expect("running transition must succeed")
        .expect("launch must become running");

    let message = "runner did not durably cross start gate";
    let failed = repository
        .fail_unconfirmed_running(&launch_id, running.attempt_count, message)
        .await
        .expect("the terminal write must succeed")
        .expect("the matching attempt terminalizes its own launch");
    assert_eq!(failed.state, LaunchState::Failed);

    let launch_state: String =
        sqlx::query_scalar("SELECT state FROM instance_launches WHERE launch_id = $1")
            .bind(&launch_id)
            .fetch_one(&context.pool)
            .await
            .expect("launch must remain readable");
    assert_eq!(launch_state, "failed");
    assert_eq!(
        instance_result(&context.pool, &fixture.instance_id).await,
        (
            "failed".to_string(),
            Some("start_gate_failed".to_string()),
            Some(message.to_string()),
        )
    );

    context.cleanup().await;
}

/// A runner that accepts a gated handoff but never crosses the gate: it
/// either cancels the gate before the dispatcher can open it, or leaves it for
/// the monitor to time out. The inner mock never sees the gate, so it never
/// confirms it.
struct GateBreakingRunner {
    inner: MockRunner,
    cancel_before_open: bool,
}

#[async_trait::async_trait]
impl Runner for GateBreakingRunner {
    fn runner_type(&self) -> &'static str {
        "gate-breaking"
    }

    async fn try_launch_detached(
        &self,
        options: &runtara_environment::runner::LaunchOptions,
    ) -> runtara_environment::runner::Result<RunnerHandle> {
        let mut options = options.clone();
        let gate = options
            .start_gate
            .take()
            .expect("the dispatcher gates Start");
        if self.cancel_before_open {
            assert!(gate.cancel(), "the gate is still closed during launch");
        }
        self.inner.try_launch_detached(&options).await
    }

    async fn is_running(&self, handle: &RunnerHandle) -> bool {
        self.inner.is_running(handle).await
    }

    async fn stop(&self, handle: &RunnerHandle) -> runtara_environment::runner::Result<()> {
        self.inner.stop(handle).await
    }

    async fn collect_result(
        &self,
        handle: &RunnerHandle,
    ) -> (
        Option<serde_json::Value>,
        Option<String>,
        runtara_environment::runner::ContainerMetrics,
    ) {
        self.inner.collect_result(handle).await
    }
}

#[derive(Default)]
struct RecordingObserver {
    released: std::sync::Mutex<Vec<(String, String)>>,
}

#[async_trait::async_trait]
impl runtara_environment::launch_dispatcher::LaunchLifecycleObserver for RecordingObserver {
    async fn release_admission(
        &self,
        _tenant_id: &str,
        instance_id: &str,
        reason: &str,
    ) -> std::result::Result<(), String> {
        self.released
            .lock()
            .unwrap()
            .push((instance_id.to_string(), reason.to_string()));
        Ok(())
    }
}

/// Drive a Start through the dispatcher with a runner that never crosses the
/// start gate, and check what production writes: the run ends
/// `start_gate_failed`, the launch `failed`, the observer releases admission
/// with that reason, and a later expiry sweep leaves it alone.
async fn a_failed_gate_through_the_dispatcher(cancel_before_open: bool) {
    use runtara_environment::launch_dispatcher::{
        LaunchDispatcherConfig, LaunchLifecycleObservers,
    };
    let context = TestContext::new().await.expect("test database must start");
    let fixture = fixture(&context).await;
    std::fs::write(context.data_dir.join("test_binary"), b"mock workflow")
        .expect("test artifact must be writable");
    let repository = LaunchRepository::new(context.pool.clone());
    let launch_id = Uuid::new_v4().to_string();
    let queue_timeout = Duration::from_secs(3);
    repository
        .enqueue(request(
            &fixture,
            &launch_id,
            LaunchKind::Start,
            queue_timeout,
        ))
        .await
        .expect("queue row must be inserted");
    let enqueued_at = tokio::time::Instant::now();

    let observer = Arc::new(RecordingObserver::default());
    let observers = LaunchLifecycleObservers::default();
    observers.install(observer.clone()).await;
    let runner = Arc::new(GateBreakingRunner {
        inner: MockRunner::never_completing(),
        cancel_before_open,
    });
    // The gate shares the start lease's deadline; a short lease bounds how
    // long the monitor waits for a confirmation that never comes.
    let dispatcher = LaunchDispatcher::new(
        context.pool.clone(),
        Arc::new(PostgresPersistence::new(context.pool.clone())),
        runner.clone(),
        Arc::new(tokio::sync::Notify::new()),
        observers,
    )
    .with_config(LaunchDispatcherConfig {
        lease_duration: Duration::from_secs(2),
        ..Default::default()
    });
    assert_eq!(
        dispatcher
            .dispatch_once()
            .await
            .expect("dispatch scan must succeed"),
        1
    );

    let label = if cancel_before_open {
        "closed before open"
    } else {
        "never confirmed"
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let (_, reason, _) = instance_result(&context.pool, &fixture.instance_id).await;
            let released = observer.released.lock().unwrap().clone();
            if reason.is_some() && !released.is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{label}: the failed gate must terminalize the run"));

    let (status, reason, _) = instance_result(&context.pool, &fixture.instance_id).await;
    assert_eq!(
        (status.as_str(), reason.as_deref()),
        ("failed", Some("start_gate_failed")),
        "{label}"
    );
    let launch = repository
        .get(&launch_id)
        .await
        .expect("launch read must succeed")
        .expect("launch must exist");
    assert_eq!(launch.state, LaunchState::Failed, "{label}");
    assert_eq!(
        observer.released.lock().unwrap().as_slice(),
        [(fixture.instance_id.clone(), "start_gate_failed".to_string())],
        "{label}: exactly one release, with the run's own reason"
    );

    // Past the queue timeout and the gate deadline, the sweeps that used to
    // end this run as `launch_queue_timeout` find nothing to do.
    tokio::time::sleep_until(enqueued_at + queue_timeout + Duration::from_millis(200)).await;
    let expired = repository
        .expire_due(16)
        .await
        .expect("expiry must succeed");
    assert!(
        expired.iter().all(|launch| launch.launch_id != launch_id),
        "{label}: a failed launch must not expire again"
    );
    repository
        .recover_expired_leases(16)
        .await
        .expect("lease recovery must succeed");
    let (status, reason, _) = instance_result(&context.pool, &fixture.instance_id).await;
    assert_eq!(
        (status.as_str(), reason.as_deref()),
        ("failed", Some("start_gate_failed")),
        "{label}: the terminal reason must survive later sweeps"
    );
    assert_eq!(observer.released.lock().unwrap().len(), 1, "{label}");

    context.cleanup().await;
}

#[tokio::test]
async fn a_start_gate_the_runner_never_confirms_ends_start_gate_failed() {
    a_failed_gate_through_the_dispatcher(false).await;
}

#[tokio::test]
async fn a_start_gate_closed_before_open_ends_start_gate_failed() {
    a_failed_gate_through_the_dispatcher(true).await;
}

/// A runner that cannot place its run: once the dispatcher opens the gate it
/// declines to start, having reported the run lost, as the provider runner
/// does when its provider refuses a placement.
#[derive(Default)]
struct RefusedPlacementRunner {
    launches: std::sync::atomic::AtomicUsize,
    declined: Arc<std::sync::atomic::AtomicBool>,
    reported: std::sync::Mutex<Option<runtara_environment::runner::RunExitReport>>,
}

#[async_trait::async_trait]
impl Runner for RefusedPlacementRunner {
    fn runner_type(&self) -> &'static str {
        "refused-placement"
    }

    async fn try_launch_detached(
        &self,
        options: &runtara_environment::runner::LaunchOptions,
    ) -> runtara_environment::runner::Result<RunnerHandle> {
        self.launches
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let gate = options
            .start_gate
            .clone()
            .expect("the dispatcher gates Start");
        *self.reported.lock().unwrap() = Some(runtara_environment::runner::RunExitReport::Lost {
            reason: "the provider refused the run: no room".to_string(),
        });
        let declined = self.declined.clone();
        tokio::spawn(async move {
            gate.wait().await;
            gate.decline();
            declined.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        Ok(RunnerHandle {
            launch_id: options.launch_id.clone(),
            handle_id: format!("refused_{}", Uuid::new_v4()),
            instance_id: options.instance_id.clone(),
            tenant_id: options.tenant_id.clone(),
            started_at: chrono::Utc::now(),
            metrics: None,
        })
    }

    async fn is_running(&self, _handle: &RunnerHandle) -> bool {
        !self.declined.load(std::sync::atomic::Ordering::SeqCst)
    }

    async fn stop(&self, _handle: &RunnerHandle) -> runtara_environment::runner::Result<()> {
        Ok(())
    }

    async fn take_exit_report(
        &self,
        _handle: &RunnerHandle,
    ) -> Option<runtara_environment::runner::RunExitReport> {
        self.reported.lock().unwrap().take()
    }

    async fn collect_result(
        &self,
        _handle: &RunnerHandle,
    ) -> (
        Option<serde_json::Value>,
        Option<String>,
        runtara_environment::runner::ContainerMetrics,
    ) {
        (None, None, Default::default())
    }
}

/// A run whose runner could not place it (its provider had no room) never
/// started. It is handed to recovery as a lost run, promptly, and is not
/// ended `start_gate_failed` when the gate's deadline passes.
#[tokio::test]
async fn a_run_its_runner_could_not_place_is_recovered_not_failed() {
    use runtara_environment::launch_dispatcher::{
        LaunchDispatcherConfig, LaunchLifecycleObservers,
    };
    let context = TestContext::new().await.expect("test database must start");
    let fixture = fixture(&context).await;
    std::fs::write(context.data_dir.join("test_binary"), b"mock workflow")
        .expect("test artifact must be writable");
    let repository = LaunchRepository::new(context.pool.clone());
    let launch_id = Uuid::new_v4().to_string();
    repository
        .enqueue(request(
            &fixture,
            &launch_id,
            LaunchKind::Start,
            Duration::from_secs(30),
        ))
        .await
        .expect("queue row must be inserted");

    let observers = LaunchLifecycleObservers::default();
    let runner = Arc::new(RefusedPlacementRunner::default());
    // A lease long enough that only the runner's decline, not the gate's
    // deadline, can explain a prompt answer.
    let lease = Duration::from_secs(20);
    let dispatcher = LaunchDispatcher::new(
        context.pool.clone(),
        Arc::new(PostgresPersistence::new(context.pool.clone())),
        runner.clone(),
        Arc::new(tokio::sync::Notify::new()),
        observers,
    )
    .with_config(LaunchDispatcherConfig {
        lease_duration: lease,
        ..Default::default()
    });
    let dispatched_at = tokio::time::Instant::now();
    assert_eq!(
        dispatcher
            .dispatch_once()
            .await
            .expect("dispatch scan must succeed"),
        1
    );

    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let (_, reason, _) = instance_result(&context.pool, &fixture.instance_id).await;
            if reason.is_some() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the lost run must be settled well before the gate's deadline");
    assert!(dispatched_at.elapsed() < lease);

    let (status, reason, error) = instance_result(&context.pool, &fixture.instance_id).await;
    assert_eq!(
        (status.as_str(), reason.as_deref()),
        ("suspended", Some("executor_lost")),
        "{error:?}"
    );

    // Its start is offered again: sweeps do not end it as a failed start.
    repository
        .recover_expired_leases(16)
        .await
        .expect("lease recovery must succeed");
    let (status, reason, _) = instance_result(&context.pool, &fixture.instance_id).await;
    assert_ne!(status, "failed", "{reason:?}");
    assert_ne!(reason.as_deref(), Some("start_gate_failed"));

    context.cleanup().await;
}

#[tokio::test]
async fn expiry_and_pre_start_cancellation_terminalize_the_matching_instance() {
    let context = TestContext::new().await.expect("test database must start");
    let expiry_fixture = fixture(&context).await;
    let repository = LaunchRepository::new(context.pool.clone());
    let expiry_id = Uuid::new_v4().to_string();

    repository
        .enqueue(request(
            &expiry_fixture,
            &expiry_id,
            LaunchKind::Start,
            Duration::ZERO,
        ))
        .await
        .expect("enqueue must succeed");
    let expired = repository.expire_due(1).await.expect("expiry must succeed");
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].kind, LaunchKind::Start);
    assert_eq!(expired[0].state, LaunchState::Failed);
    assert_eq!(expired[0].last_error.as_deref(), Some(LAUNCH_QUEUE_TIMEOUT));
    assert_eq!(
        instance_result(&context.pool, &expiry_fixture.instance_id).await,
        (
            "failed".to_string(),
            Some(LAUNCH_QUEUE_TIMEOUT.to_string()),
            Some(LAUNCH_QUEUE_TIMEOUT.to_string()),
        )
    );
    assert!(
        repository
            .expire_due(1)
            .await
            .expect("repeat expiry must be idempotent")
            .is_empty()
    );

    let cancel_fixture = fixture(&context).await;
    set_instance_status(&context.pool, &cancel_fixture.instance_id, "suspended").await;
    PostgresPersistence::new(context.pool.clone())
        .schedule_wake(
            &cancel_fixture.instance_id,
            chrono::Utc::now(),
            runtara_core::domain::WakeReason::Timer,
        )
        .await
        .unwrap();
    let cancel_id = Uuid::new_v4().to_string();
    repository
        .enqueue(request(
            &cancel_fixture,
            &cancel_id,
            LaunchKind::Wake,
            Duration::from_secs(60),
        ))
        .await
        .expect("enqueue must succeed");
    repository
        .claim_ready("dispatcher-a", Duration::from_secs(60), 1)
        .await
        .expect("claim must succeed");

    let cancelled = repository
        .cancel_before_start(&cancel_id)
        .await
        .expect("leased launch cancellation must succeed");
    assert!(matches!(
        cancelled,
        CancelOutcome::Cancelled(ref launch)
            if launch.kind == LaunchKind::Wake && launch.state == LaunchState::Cancelled
    ));
    assert_eq!(
        instance_result(&context.pool, &cancel_fixture.instance_id).await,
        ("cancelled".to_string(), Some("cancelled".to_string()), None)
    );
    assert!(matches!(
        repository
            .cancel_before_start(&cancel_id)
            .await
            .expect("repeat cancellation must be idempotent"),
        CancelOutcome::Cancelled(ref launch)
            if launch.kind == LaunchKind::Wake && launch.state == LaunchState::Cancelled
    ));

    let starting_fixture = fixture(&context).await;
    let starting_id = Uuid::new_v4().to_string();
    repository
        .enqueue(request(
            &starting_fixture,
            &starting_id,
            LaunchKind::Start,
            Duration::from_secs(60),
        ))
        .await
        .expect("starting launch must enqueue");
    let starting_claimed = repository
        .claim_ready("dispatcher-gated", Duration::from_secs(60), 1)
        .await
        .expect("starting launch must claim");
    assert!(
        repository
            .begin_start(
                &starting_id,
                "dispatcher-gated",
                starting_claimed[0].attempt_count,
            )
            .await
            .expect("starting transition must succeed")
            .is_some()
    );
    assert!(matches!(
        repository
            .cancel_before_start(&starting_id)
            .await
            .expect("closed start gate cancellation must succeed"),
        CancelOutcome::Cancelled(ref launch) if launch.state == LaunchState::Cancelled
    ));
    assert_eq!(
        instance_result(&context.pool, &starting_fixture.instance_id)
            .await
            .0,
        "cancelled",
        "cancelling a gated start must terminalize its still-pre-start Core row"
    );

    context.cleanup().await;
}

#[tokio::test]
async fn enqueue_requires_the_bound_image_and_matching_pre_launch_state() {
    let context = TestContext::new().await.expect("test database must start");
    let fixture = fixture(&context).await;
    let repository = LaunchRepository::new(context.pool.clone());
    let wrong_image = context
        .create_test_image(&fixture.tenant_id, "unbound-image")
        .await
        .to_string();

    let wrong_image_request = EnqueueRequest::immediate(
        Uuid::new_v4().to_string(),
        &fixture.instance_id,
        &fixture.tenant_id,
        wrong_image,
        LaunchKind::Start,
        Duration::from_secs(60),
    );
    assert!(matches!(
        repository.enqueue(wrong_image_request).await,
        Err(runtara_environment::launch_queue::LaunchQueueError::InvalidLaunchTarget { .. })
    ));
    assert!(matches!(
        repository
            .enqueue(request(
                &fixture,
                Uuid::new_v4().to_string(),
                LaunchKind::Resume,
                Duration::from_secs(60),
            ))
            .await,
        Err(runtara_environment::launch_queue::LaunchQueueError::InvalidLaunchTarget { .. })
    ));

    context.cleanup().await;
}

#[tokio::test]
async fn initial_claim_never_commits_a_pending_instance_without_its_launch() {
    let context = TestContext::new().await.expect("test database must start");
    let tenant_id = format!("initial-launch-{}", Uuid::new_v4());
    let image_id = context
        .create_test_image(&tenant_id, "initial-launch")
        .await
        .to_string();
    let repository = LaunchRepository::new(context.pool.clone());
    let instance_id = Uuid::new_v4().to_string();
    let launch_id = Uuid::new_v4().to_string();
    let request = InitialLaunchRequest {
        run_label: Some(" Order_123:/?% ".into()),
        parent: None,
        launch: EnqueueRequest::immediate(
            &launch_id,
            &instance_id,
            &tenant_id,
            &image_id,
            LaunchKind::Start,
            Duration::from_secs(60),
        ),
        input: Some(br#"{"amount":42}"#.to_vec()),
        env: Some(
            [("MODE".to_string(), "test".to_string())]
                .into_iter()
                .collect(),
        ),
        timeout_seconds: Some(30),
        lifetime_seconds: None,
        shared_child_steps: Default::default(),
        permissions: None,
    };

    let queued = repository
        .claim_initial(request.clone())
        .await
        .expect("initial claim must commit");
    assert!(matches!(
        queued,
        InitialLaunchOutcome::Enqueued(ref launch)
            if launch.launch_id == launch_id && launch.state == LaunchState::Queued
    ));
    assert_eq!(
        instance_result(&context.pool, &instance_id).await.0,
        "pending",
        "the queue row and Core instance must be visible together"
    );
    assert_eq!(
        InstanceRepository::new(context.pool.clone())
            .image_binding(&instance_id)
            .await
            .expect("image binding read must succeed")
            .map(|binding| binding.image_id),
        Some(image_id.clone())
    );

    let persistence = PostgresPersistence::new(context.pool.clone());
    assert_eq!(
        persistence
            .get_instance(&instance_id)
            .await
            .unwrap()
            .unwrap()
            .run_label,
        request.run_label,
        "the label must be visible with the pending instance and queued launch"
    );
    let mut conflicting = request.clone();
    conflicting.run_label = Some("replacement".into());
    let replay = repository
        .claim_initial(conflicting)
        .await
        .expect("idempotent initial claim must succeed");
    assert!(matches!(
        replay,
        InitialLaunchOutcome::ExistingLaunch(ref launch) if launch.launch_id == launch_id
    ));
    assert_eq!(
        persistence
            .get_instance(&instance_id)
            .await
            .unwrap()
            .unwrap()
            .run_label,
        request.run_label,
        "a losing initial claim cannot overwrite the start label"
    );

    let invalid_label_id = Uuid::new_v4().to_string();
    let mut invalid_label = request;
    invalid_label.launch.instance_id = invalid_label_id.clone();
    invalid_label.run_label = Some("bad\nlabel".into());
    assert!(matches!(
        repository.claim_initial(invalid_label).await,
        Err(LaunchQueueError::InvalidRunLabel(_))
    ));
    assert!(
        persistence
            .get_instance(&invalid_label_id)
            .await
            .unwrap()
            .is_none()
    );

    let invalid_instance = Uuid::new_v4().to_string();
    let invalid = InitialLaunchRequest {
        run_label: None,
        parent: None,
        launch: EnqueueRequest::immediate(
            Uuid::new_v4().to_string(),
            &invalid_instance,
            &tenant_id,
            "missing-image",
            LaunchKind::Start,
            Duration::from_secs(60),
        ),
        input: None,
        env: None,
        timeout_seconds: Some(30),
        lifetime_seconds: None,
        shared_child_steps: Default::default(),
        permissions: None,
    };
    assert!(matches!(
        repository.claim_initial(invalid).await,
        Err(LaunchQueueError::InvalidLaunchTarget { .. })
    ));
    let missing: Option<(String,)> =
        sqlx::query_as("SELECT instance_id FROM instances WHERE instance_id = $1")
            .bind(&invalid_instance)
            .fetch_optional(&context.pool)
            .await
            .expect("invalid initial claim lookup must succeed");
    assert!(
        missing.is_none(),
        "a rejected image must roll back the pending instance insertion"
    );

    context.cleanup().await;
}

#[tokio::test]
async fn dispatcher_hands_off_a_durable_row_without_a_runner_waiter() {
    let context = TestContext::new().await.expect("test database must start");
    let fixture = fixture(&context).await;
    // TestContext's image points at this path; a mock runner accepts any file,
    // while dispatcher preflight still verifies that the durable artifact exists.
    std::fs::write(context.data_dir.join("test_binary"), b"mock workflow")
        .expect("test artifact must be writable");
    let repository = LaunchRepository::new(context.pool.clone());
    let launch_id = Uuid::new_v4().to_string();
    repository
        .enqueue(request(
            &fixture,
            &launch_id,
            LaunchKind::Start,
            Duration::from_secs(60),
        ))
        .await
        .expect("queue row must be inserted");

    let runner = Arc::new(MockRunner::never_completing());
    let dispatcher = LaunchDispatcher::new(
        context.pool.clone(),
        Arc::new(PostgresPersistence::new(context.pool.clone())),
        runner.clone(),
        Arc::new(tokio::sync::Notify::new()),
        Default::default(),
    );
    assert_eq!(
        dispatcher
            .dispatch_once()
            .await
            .expect("dispatch scan must succeed"),
        1
    );
    // Preparation deliberately runs in a bounded detached worker so a slow
    // compile cannot stall the dispatcher/reaper loop. Wait for its durable
    // handoff rather than assuming `dispatch_once` synchronously reaches a
    // runner permit.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = repository
                .get(&launch_id)
                .await
                .expect("launch read must succeed")
                .expect("launch must exist")
                .state;
            if runner.launch_count() == 1 && state == LaunchState::Running {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("one durable generation must be handed off without an in-memory waiter");

    // End the detached mock so the background monitor cannot outlive this
    // test. The database cleanup below removes the generation after the task
    // observes the stop.
    let options = runner
        .last_launch()
        .expect("runner launch must be recorded");
    runner
        .stop(&RunnerHandle {
            launch_id: options.launch_id.clone(),
            handle_id: format!("mock_{}", &options.launch_id[..8]),
            instance_id: options.instance_id,
            tenant_id: options.tenant_id,
            started_at: chrono::Utc::now(),
            metrics: None,
        })
        .await
        .expect("mock runner stop must succeed");

    context.cleanup().await;
}

#[tokio::test]
async fn parked_cancellation_and_launch_start_are_serialized() {
    use runtara_core::{
        domain::{InstanceStatus, SignalType},
        persistence::Persistence,
    };
    let context = TestContext::new().await.expect("test database must start");
    let repository = LaunchRepository::new(context.pool.clone());
    let persistence = PostgresPersistence::new(context.pool.clone());
    for turn in 0..12 {
        let fixture = fixture(&context).await;
        set_instance_status(&context.pool, &fixture.instance_id, "suspended").await;
        persistence
            .schedule_wake(
                &fixture.instance_id,
                chrono::Utc::now(),
                runtara_core::domain::WakeReason::Timer,
            )
            .await
            .unwrap();
        let launch_id = Uuid::new_v4().to_string();
        repository
            .enqueue(request(
                &fixture,
                &launch_id,
                LaunchKind::Wake,
                Duration::from_secs(60),
            ))
            .await
            .unwrap();
        let claim = repository
            .claim_ready("cancel-race", Duration::from_secs(60), 1)
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(claim.launch_id, launch_id);
        repository
            .begin_start(&launch_id, "cancel-race", claim.attempt_count)
            .await
            .unwrap()
            .unwrap();
        persistence
            .insert_signal(&fixture.instance_id, SignalType::Cancel, b"")
            .await
            .unwrap();
        // Also force the cancellation-first ordering; the other iterations race.
        if turn == 0 {
            assert_eq!(
                persistence
                    .cancel_suspended_instances(Some(&fixture.instance_id), 1)
                    .await
                    .unwrap()
                    .len(),
                1
            );
        }
        let (cancelled, started) = tokio::join!(
            persistence.cancel_suspended_instances(Some(&fixture.instance_id), 1),
            repository.mark_running(&launch_id, "cancel-race", claim.attempt_count, "root-owner"),
        );
        let cancelled = cancelled.unwrap();
        let instance = persistence
            .get_instance(&fixture.instance_id)
            .await
            .unwrap()
            .unwrap();
        if turn == 0 || !cancelled.is_empty() {
            assert_eq!(instance.status, InstanceStatus::Cancelled);
            assert!(matches!(
                started,
                Err(LaunchQueueError::InstanceNoLongerPreStart { .. })
            ));
            assert!(
                persistence
                    .get_pending_signal(&fixture.instance_id)
                    .await
                    .unwrap()
                    .is_none()
            );
        } else {
            assert!(started.unwrap().is_some());
            assert_eq!(instance.status, InstanceStatus::Running);
            assert_eq!(
                persistence
                    .get_pending_signal(&fixture.instance_id)
                    .await
                    .unwrap()
                    .unwrap()
                    .signal_type,
                SignalType::Cancel,
                "a start that wins must retain the cancellation for its guest"
            );
        }
        context.cleanup_tenant(&fixture.tenant_id).await;
    }
}

async fn owned_mock_execution(
    context: &TestContext,
) -> (LaunchFixture, Arc<MockRunner>, RunnerHandle) {
    let (fixture, _, mut container) = owned_running_registration(context).await;
    let runner = Arc::new(MockRunner::never_completing());
    let handle = runner
        .try_launch_detached(&runtara_environment::runner::LaunchOptions {
            launch_id: container.launch_id.clone(),
            instance_id: fixture.instance_id.clone(),
            tenant_id: fixture.tenant_id.clone(),
            workflow_digest: runtara_environment::artifacts::Digest::of(b"workflow"),
            preparation_attempt: None,
            preparation_deadline: None,
            input: serde_json::json!({}),
            timeout: Duration::from_secs(60),
            checkpoint_id: None,
            env: Default::default(),
            prepersisted_input: None,
            launch_kind: runtara_environment::launch_queue::LaunchKind::Start,
            start_gate: None,
            memory_limit_bytes: None,
            permissions: None,
        })
        .await
        .unwrap();
    container.container_id = handle.handle_id.clone();
    runtara_environment::container_registry::ContainerRegistry::new(context.pool.clone())
        .register(&container)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while !runner.is_running(&handle).await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    (fixture, runner, handle)
}

#[tokio::test]
async fn peer_stop_waits_for_physical_owner_to_arm_emergency_grace() {
    use runtara_environment::{
        container_registry::ContainerRegistry,
        handlers::{EnvironmentHandlerState, StopInstanceRequest, handle_stop_instance},
    };
    let context = TestContext::new().await.unwrap();
    let (fixture, runner, handle) = owned_mock_execution(&context).await;
    let persistence = Arc::new(PostgresPersistence::new(context.pool.clone()));
    let peer_runner = Arc::new(MockRunner::never_completing());
    let peer = EnvironmentHandlerState::new(
        context.pool.clone(),
        persistence.clone(),
        peer_runner.clone(),
        std::env::temp_dir(),
    );
    let instance_id = fixture.instance_id.clone();
    let stop = tokio::spawn(async move {
        handle_stop_instance(
            &peer,
            StopInstanceRequest {
                instance_id,
                reason: "peer Stop".into(),
                grace_period_seconds: 1,
            },
        )
        .await
        .unwrap()
    });
    let registry = ContainerRegistry::new(context.pool.clone());
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let requested: bool = sqlx::query_scalar("SELECT abort_deadline_at IS NOT NULL FROM container_registry WHERE instance_id = $1")
                .bind(&fixture.instance_id).fetch_one(&context.pool).await.unwrap();
            if requested { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert!(
        !stop.is_finished(),
        "persisting a request cannot establish delivery"
    );
    assert_eq!(
        registry
            .deliver_abort_requests("wrong-owner", runner.as_ref(), 32)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        registry
            .deliver_abort_requests("live-owner", peer_runner.as_ref(), 32)
            .await
            .unwrap(),
        0
    );
    assert!(
        !stop.is_finished(),
        "a peer without the physical handle cannot acknowledge"
    );
    assert_eq!(
        registry
            .deliver_abort_requests("live-owner", runner.as_ref(), 32)
            .await
            .unwrap(),
        1
    );
    assert!(stop.await.unwrap().success);
    assert_eq!(
        registry
            .deliver_abort_requests("live-owner", runner.as_ref(), 32)
            .await
            .unwrap(),
        0
    );
    tokio::time::timeout(
        Duration::from_secs(2),
        runner.wait_for_exit(&handle, Duration::from_millis(10)),
    )
    .await
    .unwrap();
    // The mock ignores cooperative signals. Native timer delivery must not
    // fabricate the guest's acknowledgement or publish a cooperative outcome.
    assert_eq!(
        instance_result(&context.pool, &fixture.instance_id).await.0,
        "running"
    );
    assert!(
        persistence
            .get_pending_signal(&fixture.instance_id)
            .await
            .unwrap()
            .is_some()
    );
    context.cleanup_tenant(&fixture.tenant_id).await;
}

#[tokio::test]
async fn remote_grace_never_extends_and_cannot_follow_a_replacement_handle() {
    use runtara_environment::container_registry::ContainerRegistry;
    let context = TestContext::new().await.unwrap();
    let (fixture, runner, handle) = owned_mock_execution(&context).await;
    let registry = ContainerRegistry::new(context.pool.clone());
    let now = tokio::time::Instant::now();
    let first = registry
        .request_abort(&handle, now + Duration::from_secs(30))
        .await
        .unwrap()
        .unwrap();
    let earlier = registry
        .request_abort(&handle, now + Duration::from_millis(50))
        .await
        .unwrap()
        .unwrap();
    assert!(earlier < first);
    assert_eq!(
        registry
            .request_abort(&handle, now + Duration::from_secs(60))
            .await
            .unwrap(),
        Some(earlier)
    );
    // Updating the same registration cannot erase an accepted control request.
    let mut container = registry.get(&fixture.instance_id).await.unwrap().unwrap();
    registry.register(&container).await.unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        registry
            .deliver_abort_requests("live-owner", runner.as_ref(), 32)
            .await
            .unwrap(),
        1
    );
    tokio::time::timeout(
        Duration::from_millis(250),
        runner.wait_for_exit(&handle, Duration::from_millis(5)),
    )
    .await
    .unwrap();
    assert!(registry.abort_is_armed(&handle, earlier).await.unwrap());
    // Reuse the durable launch but replace the physical registration. Old
    // requests and acknowledgements must no longer address this execution.
    container.container_id = Uuid::new_v4().to_string();
    registry.register(&container).await.unwrap();
    assert!(!registry.abort_is_armed(&handle, earlier).await.unwrap());
    assert_eq!(registry.request_abort(&handle, now).await.unwrap(), None);
    let empty: bool = sqlx::query_scalar("SELECT abort_deadline_at IS NULL AND abort_armed_deadline_at IS NULL FROM container_registry WHERE instance_id = $1")
        .bind(&fixture.instance_id).fetch_one(&context.pool).await.unwrap();
    assert!(empty);
    context.cleanup_tenant(&fixture.tenant_id).await;
}

#[tokio::test]
async fn peer_stop_does_not_claim_delivery_when_owner_never_confirms() {
    use runtara_environment::handlers::{
        EnvironmentHandlerState, StopInstanceRequest, handle_stop_instance,
    };
    let context = TestContext::new().await.unwrap();
    let (fixture, runner, handle) = owned_mock_execution(&context).await;
    let peer = EnvironmentHandlerState::new(
        context.pool.clone(),
        Arc::new(PostgresPersistence::new(context.pool.clone())),
        Arc::new(MockRunner::never_completing()),
        std::env::temp_dir(),
    );
    let response = handle_stop_instance(
        &peer,
        StopInstanceRequest {
            instance_id: fixture.instance_id.clone(),
            reason: "owner unavailable".into(),
            grace_period_seconds: 0,
        },
    )
    .await
    .unwrap();
    assert!(!response.success);
    assert!(response.error.unwrap().contains("did not confirm"));
    assert!(runner.is_running(&handle).await);
    runner.stop(&handle).await.unwrap();
    context.cleanup_tenant(&fixture.tenant_id).await;
}

#[tokio::test]
async fn pause_invalidates_claimed_and_queued_wakes_without_failing_the_root() {
    use runtara_core::domain::{InstanceStatus, SignalType, WakeReason};
    let context = TestContext::new().await.unwrap();
    let repository = LaunchRepository::new(context.pool.clone());
    let persistence = PostgresPersistence::new(context.pool.clone());
    for enqueue_first in [false, true] {
        let fixture = fixture(&context).await;
        set_instance_status(&context.pool, &fixture.instance_id, "suspended").await;
        persistence
            .schedule_wake(
                &fixture.instance_id,
                chrono::Utc::now(),
                WakeReason::CustomSignal,
            )
            .await
            .unwrap();
        let launch_id = Uuid::new_v4().to_string();
        let claim = if enqueue_first {
            repository
                .enqueue(request(
                    &fixture,
                    &launch_id,
                    LaunchKind::Wake,
                    Duration::from_secs(60),
                ))
                .await
                .unwrap();
            let claim = repository
                .claim_ready("pause-race", Duration::from_secs(60), 1)
                .await
                .unwrap()
                .pop()
                .unwrap();
            repository
                .begin_start(&launch_id, "pause-race", claim.attempt_count)
                .await
                .unwrap()
                .unwrap();
            Some(claim)
        } else {
            None
        };
        persistence
            .insert_signal(&fixture.instance_id, SignalType::Pause, b"")
            .await
            .unwrap();
        let command = persistence
            .get_pending_signal(&fixture.instance_id)
            .await
            .unwrap()
            .unwrap();
        assert!(
            persistence
                .acknowledge_signal(&fixture.instance_id, &command.command_id, SignalType::Pause)
                .await
                .unwrap()
        );
        if let Some(claim) = claim {
            assert!(
                repository
                    .mark_running(&launch_id, "pause-race", claim.attempt_count, "root-owner")
                    .await
                    .unwrap()
                    .is_none()
            );
            let launch = repository.get(&launch_id).await.unwrap().unwrap();
            assert_eq!(launch.state, LaunchState::Suspended);
            assert_eq!(launch.last_error.as_deref(), Some("wake_invalidated"));
        } else {
            assert!(matches!(
                repository
                    .enqueue(request(
                        &fixture,
                        &launch_id,
                        LaunchKind::Wake,
                        Duration::from_secs(60)
                    ))
                    .await,
                Err(LaunchQueueError::ObsoleteWake { .. })
            ));
        }
        let root = persistence
            .get_instance(&fixture.instance_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(root.status, InstanceStatus::Suspended);
        assert!(root.sleep_until.is_none());
        assert!(root.wake_reason.is_none());
        assert!(root.error.is_none());
        // The refused wake released its generation; an explicit resume can
        // enqueue independently and pass the start gate.
        let resume_id = Uuid::new_v4().to_string();
        assert!(matches!(
            repository
                .enqueue(request(
                    &fixture,
                    &resume_id,
                    LaunchKind::Resume,
                    Duration::from_secs(60)
                ))
                .await
                .unwrap(),
            EnqueueOutcome::Enqueued(_)
        ));
        let claim = repository
            .claim_ready("resume-owner", Duration::from_secs(60), 1)
            .await
            .unwrap()
            .pop()
            .unwrap();
        repository
            .begin_start(&resume_id, "resume-owner", claim.attempt_count)
            .await
            .unwrap()
            .unwrap();
        assert!(
            repository
                .mark_running(
                    &resume_id,
                    "resume-owner",
                    claim.attempt_count,
                    "root-owner"
                )
                .await
                .unwrap()
                .is_some()
        );
    }
    context.cleanup().await;
}

#[tokio::test]
async fn explicit_resume_authorizes_a_queued_wake_invalidated_by_pause() {
    use runtara_core::domain::{InstanceStatus, SignalType, WakeReason};
    let context = TestContext::new().await.unwrap();
    let fixture = fixture(&context).await;
    let repository = LaunchRepository::new(context.pool.clone());
    let persistence = PostgresPersistence::new(context.pool.clone());
    set_instance_status(&context.pool, &fixture.instance_id, "suspended").await;
    persistence
        .schedule_wake(
            &fixture.instance_id,
            chrono::Utc::now(),
            WakeReason::CustomSignal,
        )
        .await
        .unwrap();
    let wake_id = Uuid::new_v4().to_string();
    repository
        .enqueue(request(
            &fixture,
            &wake_id,
            LaunchKind::Wake,
            Duration::from_secs(60),
        ))
        .await
        .unwrap();
    persistence
        .insert_signal(&fixture.instance_id, SignalType::Pause, b"")
        .await
        .unwrap();
    let pause = persistence
        .get_pending_signal(&fixture.instance_id)
        .await
        .unwrap()
        .unwrap();
    persistence
        .acknowledge_signal(&fixture.instance_id, &pause.command_id, SignalType::Pause)
        .await
        .unwrap();
    assert!(matches!(
        repository
            .enqueue(request(
                &fixture,
                Uuid::new_v4().to_string(),
                LaunchKind::Resume,
                Duration::from_secs(60)
            ))
            .await
            .unwrap(),
        EnqueueOutcome::Existing(_)
    ));
    let claim = repository
        .claim_ready("resume-queued", Duration::from_secs(60), 1)
        .await
        .unwrap()
        .pop()
        .unwrap();
    repository
        .begin_start(&wake_id, "resume-queued", claim.attempt_count)
        .await
        .unwrap()
        .unwrap();
    assert!(
        repository
            .mark_running(&wake_id, "resume-queued", claim.attempt_count, "root-owner")
            .await
            .unwrap()
            .is_some()
    );
    let root = persistence
        .get_instance(&fixture.instance_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(root.status, InstanceStatus::Running);
    assert_eq!(root.wake_reason, Some(WakeReason::ManualResume));
    context.cleanup().await;
}

#[tokio::test]
async fn obsolete_wake_cleanup_preserves_explicit_pause() {
    use runtara_core::domain::{InstanceStatus, SignalType, WakeReason};
    let context = TestContext::new().await.unwrap();
    let repository = LaunchRepository::new(context.pool.clone());
    let persistence = PostgresPersistence::new(context.pool.clone());
    for expire in [false, true] {
        let fixture = fixture(&context).await;
        set_instance_status(&context.pool, &fixture.instance_id, "suspended").await;
        persistence
            .schedule_wake(
                &fixture.instance_id,
                chrono::Utc::now(),
                WakeReason::CustomSignal,
            )
            .await
            .unwrap();
        let wake_id = Uuid::new_v4().to_string();
        repository
            .enqueue(request(
                &fixture,
                &wake_id,
                LaunchKind::Wake,
                if expire {
                    Duration::ZERO
                } else {
                    Duration::from_secs(60)
                },
            ))
            .await
            .unwrap();
        let claim = if expire {
            None
        } else {
            Some(
                repository
                    .claim_ready("cleanup-paused", Duration::from_secs(60), 1)
                    .await
                    .unwrap()
                    .pop()
                    .unwrap(),
            )
        };
        persistence
            .insert_signal(&fixture.instance_id, SignalType::Pause, b"")
            .await
            .unwrap();
        let command = persistence
            .get_pending_signal(&fixture.instance_id)
            .await
            .unwrap()
            .unwrap();
        persistence
            .acknowledge_signal(&fixture.instance_id, &command.command_id, SignalType::Pause)
            .await
            .unwrap();
        if let Some(claim) = claim {
            assert!(
                repository
                    .fail_before_runner(
                        &wake_id,
                        "cleanup-paused",
                        claim.attempt_count,
                        "artifact failure"
                    )
                    .await
                    .unwrap()
                    .is_none()
            );
        } else {
            assert!(repository.expire_due(10).await.unwrap().is_empty());
        }
        let launch = repository.get(&wake_id).await.unwrap().unwrap();
        assert_eq!(launch.state, LaunchState::Suspended);
        assert_eq!(launch.last_error.as_deref(), Some("wake_invalidated"));
        let root = persistence
            .get_instance(&fixture.instance_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(root.status, InstanceStatus::Suspended);
        assert!(root.error.is_none());
        assert!(root.wake_reason.is_none());
        assert!(root.sleep_until.is_none());
    }
    context.cleanup().await;
}

/// The latest of a pause and a resume wins: a pause applied while a resume
/// generation is still queued discards that resume at the start gate without
/// failing the root, and a resume after the pause launches.
/// Parks a run on a signal wait: suspended with `waiting_signal`, as a run's
/// park leaves it.
async fn park_on_signal(pool: &PgPool, instance_id: &str) {
    sqlx::query(
        "UPDATE instances SET status = 'suspended', termination_reason = 'waiting_signal', \
         finished_at = NULL WHERE instance_id = $1",
    )
    .bind(instance_id)
    .execute(pool)
    .await
    .unwrap();
}

/// A pause that raced a run's park (the run was still running, or locked by
/// its park) stays pending. A resume after it is the latest request: it
/// launches, and the stale pause is spent, not inherited by the resumed
/// launch, which would otherwise apply it through its own lease and pause the
/// run again.
#[tokio::test]
async fn a_resume_spends_a_pause_left_pending_by_a_park() {
    use runtara_core::domain::{InstanceStatus, SignalType};
    let context = TestContext::new().await.unwrap();
    let fixture = fixture(&context).await;
    let repository = LaunchRepository::new(context.pool.clone());
    let persistence = PostgresPersistence::new(context.pool.clone());
    park_on_signal(&context.pool, &fixture.instance_id).await;
    // The pause missed the park: delivered, never applied.
    persistence
        .insert_signal(&fixture.instance_id, SignalType::Pause, b"")
        .await
        .unwrap();

    let resume_id = Uuid::new_v4().to_string();
    assert!(matches!(
        repository
            .enqueue(request(
                &fixture,
                &resume_id,
                LaunchKind::Resume,
                Duration::from_secs(60)
            ))
            .await
            .unwrap(),
        EnqueueOutcome::Enqueued(_)
    ));
    assert!(
        persistence
            .get_pending_signal(&fixture.instance_id)
            .await
            .unwrap()
            .is_none(),
        "the resume spent the earlier pause"
    );
    // The scheduler's recovery pass finds nothing left to pause.
    assert!(
        persistence
            .pause_suspended_instances(None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    let claim = repository
        .claim_ready("resume-after-pause", Duration::from_secs(60), 1)
        .await
        .unwrap()
        .pop()
        .unwrap();
    repository
        .begin_start(&resume_id, "resume-after-pause", claim.attempt_count)
        .await
        .unwrap()
        .unwrap();
    assert!(
        repository
            .mark_running(
                &resume_id,
                "resume-after-pause",
                claim.attempt_count,
                "root-owner"
            )
            .await
            .unwrap()
            .is_some(),
        "the resume launches"
    );
    let root = persistence
        .get_instance(&fixture.instance_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(root.status, InstanceStatus::Running);
}

#[tokio::test]
async fn a_pause_after_a_queued_resume_wins_and_a_later_resume_launches() {
    use runtara_core::domain::{InstanceStatus, SignalType, WakeReason};
    let context = TestContext::new().await.unwrap();
    let fixture = fixture(&context).await;
    let repository = LaunchRepository::new(context.pool.clone());
    let persistence = PostgresPersistence::new(context.pool.clone());
    // Explicitly paused: suspended with no reason and no wake.
    set_instance_status(&context.pool, &fixture.instance_id, "suspended").await;

    let resume_id = Uuid::new_v4().to_string();
    assert!(matches!(
        repository
            .enqueue(request(
                &fixture,
                &resume_id,
                LaunchKind::Resume,
                Duration::from_secs(60)
            ))
            .await
            .unwrap(),
        EnqueueOutcome::Enqueued(_)
    ));
    let claim = repository
        .claim_ready("resume-race", Duration::from_secs(60), 1)
        .await
        .unwrap()
        .pop()
        .unwrap();
    repository
        .begin_start(&resume_id, "resume-race", claim.attempt_count)
        .await
        .unwrap()
        .unwrap();

    // The pause lands while the resume waits at its start gate.
    persistence
        .insert_signal(&fixture.instance_id, SignalType::Pause, b"")
        .await
        .unwrap();
    assert_eq!(
        persistence
            .pause_suspended_instances(Some(&fixture.instance_id), 1)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        repository
            .mark_running(&resume_id, "resume-race", claim.attempt_count, "root-owner")
            .await
            .unwrap()
            .is_none(),
        "the earlier resume is discarded"
    );
    let launch = repository.get(&resume_id).await.unwrap().unwrap();
    assert_eq!(launch.state, LaunchState::Suspended);
    let root = persistence
        .get_instance(&fixture.instance_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(root.status, InstanceStatus::Suspended);
    assert!(root.wake_reason.is_none() && root.error.is_none());

    // A resume after the pause is the latest request and launches.
    let later = Uuid::new_v4().to_string();
    repository
        .enqueue(request(
            &fixture,
            &later,
            LaunchKind::Resume,
            Duration::from_secs(60),
        ))
        .await
        .unwrap();
    let claim = repository
        .claim_ready("resume-race", Duration::from_secs(60), 1)
        .await
        .unwrap()
        .pop()
        .unwrap();
    repository
        .begin_start(&later, "resume-race", claim.attempt_count)
        .await
        .unwrap()
        .unwrap();
    assert!(
        repository
            .mark_running(&later, "resume-race", claim.attempt_count, "root-owner")
            .await
            .unwrap()
            .is_some()
    );
    let root = persistence
        .get_instance(&fixture.instance_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(root.status, InstanceStatus::Running);
    assert_eq!(root.wake_reason, Some(WakeReason::ManualResume));
    context.cleanup().await;
}

/// The launch queue terminalizes runs with raw SQL (queue expiry, pre-start
/// cancellation). A run parked on an instance wait over such a run is woken
/// by that very commit, through the finish trigger.
#[tokio::test]
async fn launch_queue_terminal_writers_wake_instance_waiters() {
    use runtara_core::domain::{InstanceStatus, WakeReason};
    use runtara_core::lifecycle::{ParkReason, ParkRequest};
    use runtara_core::persistence::ParkTargets;
    use runtara_core::persistence::waits::{WaitMode, WaitSpec};
    let context = TestContext::new().await.expect("test database must start");
    let repository = LaunchRepository::new(context.pool.clone());
    let persistence = PostgresPersistence::new(context.pool.clone());

    async fn parked_waiter(persistence: &PostgresPersistence, target: &LaunchFixture) -> String {
        let waiter = format!("{}-waiter", target.instance_id);
        persistence
            .register_instance(&waiter, &target.tenant_id)
            .await
            .unwrap();
        persistence
            .update_instance_status(&waiter, InstanceStatus::Running, None)
            .await
            .unwrap();
        persistence
            .instance_waits()
            .unwrap()
            .register_or_evaluate(
                &target.tenant_id,
                &waiter,
                "op",
                &WaitSpec::new([target.instance_id.clone()], WaitMode::All, None),
            )
            .await
            .unwrap();
        persistence
            .park_instance_on_targets(
                &waiter,
                ParkRequest {
                    reason: ParkReason::Instances,
                    deadline: Some(chrono::Utc::now() + chrono::Duration::hours(1)),
                },
                ParkTargets {
                    signal_ids: &[],
                    wait_ids: &["op".to_string()],
                },
            )
            .await
            .unwrap();
        waiter
    }
    async fn woken(persistence: &PostgresPersistence, waiter: &str) -> bool {
        let row = persistence.get_instance(waiter).await.unwrap().unwrap();
        row.wake_reason == Some(WakeReason::InstancesTerminal)
            && row.sleep_until.is_some_and(|at| at <= chrono::Utc::now())
    }

    // Queue expiry.
    let expiring = fixture(&context).await;
    let waiter = parked_waiter(&persistence, &expiring).await;
    repository
        .enqueue(request(
            &expiring,
            Uuid::new_v4().to_string(),
            LaunchKind::Start,
            Duration::ZERO,
        ))
        .await
        .unwrap();
    assert!(!woken(&persistence, &waiter).await);
    assert_eq!(repository.expire_due(16).await.unwrap().len(), 1);
    assert_eq!(
        instance_result(&context.pool, &expiring.instance_id)
            .await
            .0,
        "failed"
    );
    assert!(
        woken(&persistence, &waiter).await,
        "expiry wakes the waiter"
    );

    // Cancellation before start.
    let cancelled = fixture(&context).await;
    let waiter = parked_waiter(&persistence, &cancelled).await;
    let launch_id = Uuid::new_v4().to_string();
    repository
        .enqueue(request(
            &cancelled,
            &launch_id,
            LaunchKind::Start,
            Duration::from_secs(60),
        ))
        .await
        .unwrap();
    assert!(matches!(
        repository.cancel_before_start(&launch_id).await.unwrap(),
        CancelOutcome::Cancelled(_)
    ));
    assert!(
        woken(&persistence, &waiter).await,
        "a pre-start cancel wakes the waiter"
    );
}

async fn root_lease(pool: &PgPool, instance_id: &str) -> Option<(String, i64, bool)> {
    sqlx::query_as("SELECT owner, epoch, active FROM invocation_root_leases WHERE instance_id = $1")
        .bind(instance_id)
        .fetch_optional(pool)
        .await
        .unwrap()
}

async fn promote(
    repository: &LaunchRepository,
    fixture: &LaunchFixture,
    kind: LaunchKind,
    root_owner: &str,
) -> Result<Option<runtara_environment::launch_queue::RunningLaunch>, LaunchQueueError> {
    let id = Uuid::new_v4().to_string();
    repository
        .enqueue(request(fixture, &id, kind, Duration::from_secs(60)))
        .await
        .unwrap();
    let claim = repository
        .claim_ready("lease-owner", Duration::from_secs(60), 1)
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(claim.launch_id, id);
    repository
        .begin_start(&id, "lease-owner", claim.attempt_count)
        .await
        .unwrap()
        .unwrap();
    repository
        .mark_running(&id, "lease-owner", claim.attempt_count, root_owner)
        .await
}

/// Promotion to `running` claims the root execution lease in the same
/// transaction, and each later generation claims the next epoch once the
/// previous one left `running`.
#[tokio::test]
async fn promotion_claims_the_root_lease_and_each_generation_supersedes_the_last() {
    let context = TestContext::new().await.unwrap();
    let fixture = fixture(&context).await;
    let repository = LaunchRepository::new(context.pool.clone());

    let first = promote(&repository, &fixture, LaunchKind::Start, "handle-one")
        .await
        .unwrap()
        .expect("start must promote");
    assert_eq!(first.root_lease.instance_id, fixture.instance_id);
    assert_eq!(first.root_lease.tenant_id, fixture.tenant_id);
    assert_eq!(first.root_lease.owner, "handle-one");
    assert_eq!(first.root_lease.epoch, 1);
    assert_eq!(
        root_lease(&context.pool, &fixture.instance_id).await,
        Some(("handle-one".into(), 1, true))
    );

    // Leaving `running` revokes it; the next generation claims epoch 2.
    set_instance_status(&context.pool, &fixture.instance_id, "suspended").await;
    assert_eq!(
        root_lease(&context.pool, &fixture.instance_id).await,
        Some(("handle-one".into(), 1, false))
    );
    repository
        .reconcile_released_instance(&fixture.instance_id)
        .await
        .unwrap();
    let second = promote(&repository, &fixture, LaunchKind::Resume, "handle-two")
        .await
        .unwrap()
        .expect("resume must promote");
    assert_eq!(second.root_lease.owner, "handle-two");
    assert_eq!(second.root_lease.epoch, 2);
    assert_eq!(
        root_lease(&context.pool, &fixture.instance_id).await,
        Some(("handle-two".into(), 2, true))
    );
    context.cleanup_tenant(&fixture.tenant_id).await;
}

/// A run is either `running` and owned, or neither: an instance whose root
/// lease is still active refuses promotion and the whole transaction rolls
/// back, leaving the instance pending and the lease untouched.
#[tokio::test]
async fn promotion_refuses_an_active_root_lease_and_rolls_back() {
    let context = TestContext::new().await.unwrap();
    let fixture = fixture(&context).await;
    let repository = LaunchRepository::new(context.pool.clone());
    sqlx::query(
        "INSERT INTO invocation_root_leases (instance_id, owner, epoch, active) VALUES ($1, 'squatter', 7, TRUE)",
    )
    .bind(&fixture.instance_id)
    .execute(&context.pool)
    .await
    .unwrap();

    let refused = promote(&repository, &fixture, LaunchKind::Start, "handle-one").await;
    assert!(
        matches!(refused, Err(LaunchQueueError::RootLeaseHeld { .. })),
        "{refused:?}"
    );
    let (status, _, _) = instance_result(&context.pool, &fixture.instance_id).await;
    assert_eq!(status, "pending", "promotion must roll back with the claim");
    assert_eq!(
        root_lease(&context.pool, &fixture.instance_id).await,
        Some(("squatter".into(), 7, true))
    );
    context.cleanup_tenant(&fixture.tenant_id).await;
}

/// A preparation claim scoped to some tenants takes only their launches, so a
/// process serving those tenants of a shared store never launches another's.
#[tokio::test]
async fn a_claim_scoped_to_tenants_takes_only_their_launches() {
    let context = TestContext::new().await.expect("test database must start");
    let (mine, theirs) = (fixture(&context).await, fixture(&context).await);
    let repository = LaunchRepository::new(context.pool.clone());
    for fixture in [&mine, &theirs] {
        repository
            .enqueue(request(
                fixture,
                Uuid::new_v4().to_string(),
                LaunchKind::Start,
                Duration::from_secs(60),
            ))
            .await
            .expect("launch must enqueue");
    }
    let claim = |tenant: &str| {
        let tenants = vec![tenant.to_owned()];
        let repository = &repository;
        async move {
            repository
                .claim_ready_for_preparation_of(
                    "scoped-owner",
                    Duration::from_secs(60),
                    10,
                    Some(&tenants),
                )
                .await
                .expect("scoped preparation claim must succeed")
        }
    };

    assert!(claim("launch-queue-nobody").await.is_empty());
    let claimed = claim(&mine.tenant_id).await;
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].instance_id, mine.instance_id);
    let claimed = claim(&theirs.tenant_id).await;
    assert_eq!(
        claimed.len(),
        1,
        "the other tenant's launch was left for it"
    );
    assert_eq!(claimed[0].instance_id, theirs.instance_id);

    context.cleanup().await;
}

/// A mock runner whose run slots the test fills and frees.
struct SlotRunner {
    inner: MockRunner,
    limit: u64,
    held: std::sync::atomic::AtomicU64,
}

#[async_trait::async_trait]
impl Runner for SlotRunner {
    fn runner_type(&self) -> &'static str {
        "slots"
    }

    async fn try_launch_detached(
        &self,
        options: &runtara_environment::runner::LaunchOptions,
    ) -> runtara_environment::runner::Result<RunnerHandle> {
        self.inner.try_launch_detached(options).await
    }

    async fn is_running(&self, handle: &RunnerHandle) -> bool {
        self.inner.is_running(handle).await
    }

    async fn stop(&self, handle: &RunnerHandle) -> runtara_environment::runner::Result<()> {
        self.inner.stop(handle).await
    }

    async fn collect_result(
        &self,
        handle: &RunnerHandle,
    ) -> (
        Option<serde_json::Value>,
        Option<String>,
        runtara_environment::runner::ContainerMetrics,
    ) {
        self.inner.collect_result(handle).await
    }

    fn occupancy(&self) -> Option<runtara_environment::runner::RunnerOccupancy> {
        Some(runtara_environment::runner::RunnerOccupancy {
            limit: self.limit,
            held: self.held.load(std::sync::atomic::Ordering::SeqCst),
        })
    }
}

/// While every run slot is taken, the dispatcher leaves a ready launch queued
/// instead of claiming, preparing and requeueing it each pass; it claims the
/// launch once a slot is free.
#[tokio::test]
async fn a_launch_waits_unclaimed_while_the_runner_has_no_free_slot() {
    let context = TestContext::new().await.expect("test database must start");
    let fixture = fixture(&context).await;
    std::fs::write(context.data_dir.join("test_binary"), b"mock workflow")
        .expect("test artifact must be writable");
    let repository = LaunchRepository::new(context.pool.clone());
    let launch_id = Uuid::new_v4().to_string();
    repository
        .enqueue(request(
            &fixture,
            &launch_id,
            LaunchKind::Start,
            Duration::from_secs(30),
        ))
        .await
        .expect("queue row must be inserted");

    let runner = Arc::new(SlotRunner {
        inner: MockRunner::never_completing(),
        limit: 2,
        held: std::sync::atomic::AtomicU64::new(2),
    });
    let dispatcher = LaunchDispatcher::new(
        context.pool.clone(),
        Arc::new(PostgresPersistence::new(context.pool.clone())),
        runner.clone(),
        Arc::new(tokio::sync::Notify::new()),
        Default::default(),
    );

    let state = || async {
        sqlx::query_as::<_, (String, i32)>(
            "SELECT state, attempt_count FROM instance_launches WHERE launch_id = $1",
        )
        .bind(&launch_id)
        .fetch_one(&context.pool)
        .await
        .expect("launch row must exist")
    };
    let before = state().await;
    for _ in 0..3 {
        assert_eq!(
            dispatcher.dispatch_once().await.expect("dispatch scan"),
            0,
            "no slot is free, so nothing is claimed"
        );
    }
    assert_eq!(
        state().await,
        before,
        "the launch was not leased, prepared or requeued meanwhile"
    );

    runner.held.store(1, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        dispatcher.dispatch_once().await.expect("dispatch scan"),
        1,
        "a freed slot lets the launch be claimed"
    );
    context.cleanup().await;
}

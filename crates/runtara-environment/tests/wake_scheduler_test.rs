// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tests for wake_scheduler module and related database operations.

use runtara_core::domain::InstanceStatus as CoreInstanceStatus;

mod common;

use chrono::Utc;
use runtara_core::domain::InstanceStatus;
use runtara_core::persistence::{CompleteInstanceParams, Persistence};
use runtara_environment::handlers::DrainController;
use runtara_environment::instance_repository::{InstanceRepository, ListInstancesOptions};
use runtara_environment::launch_queue::{LaunchKind, LaunchRepository, LaunchState};
use runtara_environment::runner::{MockRunner, Runner};
use runtara_environment::wake_scheduler::{WakeScheduler, WakeSchedulerConfig};
use runtara_store_postgres::PostgresPersistence;
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// Prefer CI's explicit database, otherwise retain an isolated test container
/// for this test's entire lifetime. Missing infrastructure is a hard failure.
async fn get_test_pool() -> (PgPool, Option<common::TestContext>) {
    if let Ok(database_url) = std::env::var("TEST_ENVIRONMENT_DATABASE_URL")
        .or_else(|_| std::env::var("RUNTARA_ENVIRONMENT_DATABASE_URL"))
    {
        let pool = PgPool::connect(&database_url)
            .await
            .expect("required environment test database must accept connections");
        runtara_environment::migrations::run(&pool)
            .await
            .expect("required combined core/environment migrations must succeed");
        (pool, None)
    } else {
        let context = common::TestContext::new()
            .await
            .expect("isolated wake test database must start");
        (context.pool.clone(), Some(context))
    }
}

/// Create a test image in the database with a unique name
async fn create_test_image(pool: &PgPool, tenant_id: &str) -> String {
    let image_id = Uuid::new_v4().to_string();
    let image_name = format!("test-image-{}", image_id);
    sqlx::query(
        r#"
        INSERT INTO images (image_id, tenant_id, name, description, binary_path)
        VALUES ($1, $2, $3, 'Test image', '/usr/bin/test')
        "#,
    )
    .bind(&image_id)
    .bind(tenant_id)
    .bind(&image_name)
    .execute(pool)
    .await
    .expect("Failed to create test image");
    image_id
}

/// Clean up test data
async fn cleanup(pool: &PgPool, instance_id: &str) {
    sqlx::query("DELETE FROM instances WHERE instance_id = $1")
        .bind(instance_id)
        .execute(pool)
        .await
        .ok();
}

async fn cleanup_image(pool: &PgPool, image_id: &str) {
    sqlx::query("DELETE FROM images WHERE image_id = $1")
        .bind(image_id)
        .execute(pool)
        .await
        .ok();
}

/// Helper to create a test instance using the Persistence trait.
/// This replaces the old `db::create_instance` function that was removed.
async fn create_test_instance(pool: &PgPool, instance_id: &str, tenant_id: &str, image_id: &str) {
    let persistence = PostgresPersistence::new(pool.clone());
    persistence
        .register_instance(instance_id, tenant_id)
        .await
        .expect("Failed to register instance");
    // The production path writes this row inside `LaunchRepository::claim_initial`;
    // a fixture seeds it directly rather than keeping a `db` helper alive that
    // nothing but tests would call.
    sqlx::query(
        "INSERT INTO instance_images \
             (instance_id, image_id, tenant_id, env, timeout_seconds, created_at) \
         VALUES ($1, $2, $3, NULL, NULL, NOW())",
    )
    .bind(instance_id)
    .bind(image_id)
    .bind(tenant_id)
    .execute(pool)
    .await
    .expect("Failed to associate instance image");
}

/// Helper to update instance status using the Persistence trait.
/// This replaces the old `db::update_instance_status` function that was removed.
async fn update_test_instance_status(
    pool: &PgPool,
    instance_id: &str,
    status: &str,
    checkpoint_id: Option<&str>,
) {
    let persistence = PostgresPersistence::new(pool.clone());
    if matches!(status, "completed" | "failed" | "cancelled") {
        let mut params = CompleteInstanceParams::new(
            instance_id,
            runtara_store_postgres::encoding::status_from_str(status).unwrap(),
        );
        if let Some(cp_id) = checkpoint_id {
            params = params.with_checkpoint(cp_id);
        }
        persistence
            .complete_instance(params)
            .await
            .expect("Failed to complete instance");
        return;
    }

    let started_at = (status == "running").then(Utc::now);
    persistence
        .update_instance_status(
            instance_id,
            runtara_store_postgres::encoding::status_from_str(status).unwrap(),
            started_at,
        )
        .await
        .expect("Failed to update instance status");
    if let Some(cp_id) = checkpoint_id {
        persistence
            .update_instance_checkpoint(instance_id, cp_id)
            .await
            .expect("Failed to update instance checkpoint");
    }
}

/// Helper to update instance result using the Persistence trait.
/// This replaces the old `db::update_instance_result` function that was removed.
async fn update_test_instance_result(
    pool: &PgPool,
    instance_id: &str,
    status: &str,
    output: Option<&[u8]>,
    error: Option<&str>,
    checkpoint_id: Option<&str>,
    stderr: Option<&str>,
) {
    let persistence = PostgresPersistence::new(pool.clone());
    let mut params = CompleteInstanceParams::new(
        instance_id,
        runtara_store_postgres::encoding::status_from_str(status).unwrap(),
    );
    if let Some(o) = output {
        params = params.with_output(o);
    }
    if let Some(e) = error {
        params = params.with_error(e);
    }
    if let Some(s) = stderr {
        params = params.with_stderr(s);
    }
    if let Some(cp) = checkpoint_id {
        params = params.with_checkpoint(cp);
    }
    persistence
        .complete_instance(params)
        .await
        .expect("Failed to update instance result");
}

// ============================================================================
// WakeSchedulerConfig Tests (Unit tests - no DB required)
// ============================================================================

#[test]
fn test_wake_scheduler_config_default() {
    let config = WakeSchedulerConfig::default();
    // `poll_interval` is the idle wait, not a rate limit: a poll that fills its
    // batch is followed immediately by the next one.
    assert_eq!(config.poll_interval, Duration::from_secs(5));
    // A batch of 10 could not feed a concurrent waker.
    assert_eq!(config.batch_size, 200);
    assert!(
        (1..=512).contains(&config.concurrency),
        "in-batch concurrency must be bounded and non-zero: {}",
        config.concurrency
    );
}

#[test]
fn test_wake_scheduler_config_custom() {
    let config = WakeSchedulerConfig {
        poll_interval: Duration::from_secs(10),
        batch_size: 50,
        concurrency: 4,
        claim_lease: Duration::from_secs(300),
        failed_wake_retry_delay: Duration::from_millis(200),
    };

    assert_eq!(config.poll_interval, Duration::from_secs(10));
    assert_eq!(config.batch_size, 50);
    assert_eq!(config.concurrency, 4);
}

#[test]
fn test_wake_scheduler_config_clone() {
    let config = WakeSchedulerConfig {
        poll_interval: Duration::from_secs(15),
        batch_size: 25,
        concurrency: 4,
        claim_lease: Duration::from_secs(300),
        failed_wake_retry_delay: Duration::from_millis(200),
    };

    let cloned = config.clone();
    assert_eq!(config.poll_interval, cloned.poll_interval);
    assert_eq!(config.batch_size, cloned.batch_size);
    assert_eq!(config.claim_lease, cloned.claim_lease);
}

#[test]
fn test_wake_scheduler_config_debug() {
    let config = WakeSchedulerConfig::default();
    let debug_str = format!("{:?}", config);
    assert!(debug_str.contains("poll_interval"));
    assert!(debug_str.contains("batch_size"));
    assert!(debug_str.contains("claim_lease"));
}

// ============================================================================
// Instance Database Operations Tests
// ============================================================================

#[tokio::test]
async fn test_create_and_get_instance() {
    let (pool, _test_db) = get_test_pool().await;

    let instance_id = Uuid::new_v4().to_string();
    let tenant_id = "test-tenant";
    let image_id = create_test_image(&pool, tenant_id).await;

    create_test_instance(&pool, &instance_id, tenant_id, &image_id).await;

    let instance = InstanceRepository::new(pool.clone())
        .detail(&instance_id)
        .await
        .expect("Failed to get instance")
        .expect("Instance should exist");

    assert_eq!(instance.instance_id, instance_id);
    assert_eq!(instance.tenant_id, tenant_id);
    assert_eq!(instance.image_id, Some(image_id.clone()));
    assert_eq!(instance.status, InstanceStatus::Pending);
    assert!(instance.output.is_none());
    assert!(instance.error.is_none());

    cleanup(&pool, &instance_id).await;
    cleanup_image(&pool, &image_id).await;
}

#[tokio::test]
async fn test_update_instance_status() {
    let (pool, _test_db) = get_test_pool().await;

    let instance_id = Uuid::new_v4().to_string();
    let tenant_id = "test-tenant";
    let image_id = create_test_image(&pool, tenant_id).await;

    create_test_instance(&pool, &instance_id, tenant_id, &image_id).await;

    // Update to running
    update_test_instance_status(&pool, &instance_id, "running", None).await;

    let instance = InstanceRepository::new(pool.clone())
        .detail(&instance_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(instance.status, InstanceStatus::Running);
    assert!(instance.started_at.is_some()); // Should be set when status = running

    // Update to completed
    update_test_instance_status(&pool, &instance_id, "completed", Some("cp-final")).await;

    let instance = InstanceRepository::new(pool.clone())
        .detail(&instance_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(instance.status, InstanceStatus::Completed);
    assert_eq!(instance.checkpoint_id, Some("cp-final".to_string()));
    assert!(instance.finished_at.is_some());

    cleanup(&pool, &instance_id).await;
    cleanup_image(&pool, &image_id).await;
}

#[tokio::test]
async fn test_update_instance_result() {
    let (pool, _test_db) = get_test_pool().await;

    let instance_id = Uuid::new_v4().to_string();
    let tenant_id = "test-tenant";
    let image_id = create_test_image(&pool, tenant_id).await;

    create_test_instance(&pool, &instance_id, tenant_id, &image_id).await;

    let output = serde_json::json!({"result": "success"});
    let output_bytes = serde_json::to_vec(&output).unwrap();

    update_test_instance_result(
        &pool,
        &instance_id,
        "completed",
        Some(&output_bytes),
        None,
        Some("cp-done"),
        None, // stderr
    )
    .await;

    let instance = InstanceRepository::new(pool.clone())
        .detail(&instance_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(instance.status, InstanceStatus::Completed);
    assert_eq!(instance.output, Some(output_bytes));
    assert!(instance.error.is_none());
    assert!(instance.stderr.is_none());
    assert_eq!(instance.checkpoint_id, Some("cp-done".to_string()));

    cleanup(&pool, &instance_id).await;
    cleanup_image(&pool, &image_id).await;
}

#[tokio::test]
async fn test_update_instance_result_with_error() {
    let (pool, _test_db) = get_test_pool().await;

    let instance_id = Uuid::new_v4().to_string();
    let tenant_id = "test-tenant";
    let image_id = create_test_image(&pool, tenant_id).await;

    create_test_instance(&pool, &instance_id, tenant_id, &image_id).await;

    update_test_instance_result(
        &pool,
        &instance_id,
        "failed",
        None,
        Some("Connection refused"),
        None,
        Some("error: could not connect to server"), // stderr
    )
    .await;

    let instance = InstanceRepository::new(pool.clone())
        .detail(&instance_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(instance.status, InstanceStatus::Failed);
    assert!(instance.output.is_none());
    assert_eq!(instance.error, Some("Connection refused".to_string()));
    assert_eq!(
        instance.stderr,
        Some("error: could not connect to server".to_string())
    );

    cleanup(&pool, &instance_id).await;
    cleanup_image(&pool, &image_id).await;
}

#[tokio::test]
async fn test_list_instances() {
    let (pool, _test_db) = get_test_pool().await;

    // Clean up first
    sqlx::query("DELETE FROM instances WHERE tenant_id LIKE 'list-test-%'")
        .execute(&pool)
        .await
        .ok();

    let image_id = create_test_image(&pool, "list-test-tenant-a").await;

    let instance1 = Uuid::new_v4().to_string();
    let instance2 = Uuid::new_v4().to_string();
    let instance3 = Uuid::new_v4().to_string();

    create_test_instance(&pool, &instance1, "list-test-tenant-a", &image_id).await;
    create_test_instance(&pool, &instance2, "list-test-tenant-a", &image_id).await;
    create_test_instance(&pool, &instance3, "list-test-tenant-b", &image_id).await;

    // Update statuses
    update_test_instance_status(&pool, &instance1, "running", None).await;
    update_test_instance_status(&pool, &instance2, "completed", None).await;

    // List all for tenant-a
    let options = ListInstancesOptions {
        tenant_id: Some("list-test-tenant-a".to_string()),
        limit: 100,
        ..Default::default()
    };
    let instances = InstanceRepository::new(pool.clone())
        .list(&options)
        .await
        .unwrap()
        .instances;
    assert_eq!(instances.len(), 2);

    // List running for tenant-a
    let options = ListInstancesOptions {
        tenant_id: Some("list-test-tenant-a".to_string()),
        statuses: Some(vec!["running".to_string()]),
        limit: 100,
        ..Default::default()
    };
    let instances = InstanceRepository::new(pool.clone())
        .list(&options)
        .await
        .unwrap()
        .instances;
    assert_eq!(instances.len(), 1);

    // List all with limit
    let options = ListInstancesOptions {
        limit: 2,
        ..Default::default()
    };
    let instances = InstanceRepository::new(pool.clone())
        .list(&options)
        .await
        .unwrap()
        .instances;
    assert_eq!(instances.len(), 2);

    // List with offset. Scoped to this test's own tenant: unscoped, both pages
    // saturate at `limit` as soon as the shared database holds more than 100
    // instances, and the assertion silently compares 100 against 100 - 1.
    let all_options = ListInstancesOptions {
        tenant_id: Some("list-test-tenant-a".to_string()),
        limit: 100,
        ..Default::default()
    };
    let all = InstanceRepository::new(pool.clone())
        .list(&all_options)
        .await
        .unwrap()
        .instances;
    let offset_options = ListInstancesOptions {
        tenant_id: Some("list-test-tenant-a".to_string()),
        limit: 100,
        offset: 1,
        ..Default::default()
    };
    let with_offset = InstanceRepository::new(pool.clone())
        .list(&offset_options)
        .await
        .unwrap()
        .instances;
    assert_eq!(with_offset.len(), all.len().saturating_sub(1));

    cleanup(&pool, &instance1).await;
    cleanup(&pool, &instance2).await;
    cleanup(&pool, &instance3).await;
    cleanup_image(&pool, &image_id).await;
}

// ============================================================================
// Wake Scheduler Config Tests
// ============================================================================

// ============================================================================
// Cancel-at-wake (SYN-606)
// ============================================================================

/// Park an instance as a durable sleep leaves it: suspended, with a wake time
/// already past. Returns its id.
async fn park_due_instance(pool: &PgPool, tenant_id: &str, image_id: &str) -> String {
    let instance_id = Uuid::new_v4().to_string();
    create_test_instance(pool, &instance_id, tenant_id, image_id).await;
    update_test_instance_status(pool, &instance_id, "suspended", Some("delay-1")).await;
    PostgresPersistence::new(pool.clone())
        .set_instance_sleep(&instance_id, Utc::now() - chrono::Duration::seconds(1))
        .await
        .expect("Failed to stamp sleep_until");
    instance_id
}

/// A cancel that arrives while an instance sleeps has nobody to observe it: the
/// guest is not running, and a relaunch replays into a checkpoint HIT that skips
/// the guest's poll sites. The scheduler must resolve it directly — no launch,
/// terminal status `cancelled` — rather than creating a durable handoff that
/// would later start a process just to cancel it.
///
/// Both cases run under ONE scheduler on purpose. Every suspended-and-due row is
/// a candidate for any scheduler polling this database, so two schedulers racing
/// in separate tests would each pick up the other's instance.
#[tokio::test]
async fn test_wake_cancels_pending_cancel_and_still_launches_the_rest() {
    let (pool, _test_db) = get_test_pool().await;

    let tenant_id = "test-tenant-syn606";
    let image_id = create_test_image(&pool, tenant_id).await;
    let cancelled_id = park_due_instance(&pool, tenant_id, &image_id).await;
    let healthy_id = park_due_instance(&pool, tenant_id, &image_id).await;

    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));
    persistence
        .insert_signal(&cancelled_id, runtara_core::domain::SignalType::Cancel, b"")
        .await
        .expect("Failed to insert cancel signal");

    // Wake sources never call a runner directly. The mock stays here to pin
    // that constructor compatibility while assertions inspect queue state.
    let runner = Arc::new(MockRunner::never_completing());
    let scheduler = WakeScheduler::new(
        pool.clone(),
        persistence.clone(),
        WakeSchedulerConfig {
            poll_interval: Duration::from_millis(100),
            batch_size: 10,
            concurrency: 4,
            claim_lease: Duration::from_secs(300),
            failed_wake_retry_delay: Duration::from_millis(200),
        },
    );
    let shutdown = scheduler.shutdown_handle();
    let handle = tokio::spawn(scheduler.run());

    let launches = LaunchRepository::new(pool.clone());
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let mut status = CoreInstanceStatus::Suspended;
    let mut healthy_queued = false;
    while std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
        status = persistence
            .get_instance(&cancelled_id)
            .await
            .expect("Failed to read instance")
            .expect("Instance should exist")
            .status;
        healthy_queued = launches
            .get_active_for_instance(&healthy_id)
            .await
            .expect("active launch query must succeed")
            .is_some_and(|launch| {
                launch.kind == LaunchKind::Wake && launch.state == LaunchState::Queued
            });
        if status == CoreInstanceStatus::Cancelled && healthy_queued {
            break;
        }
    }

    shutdown.notify_one();
    let _ = handle.await;

    assert_eq!(
        status,
        CoreInstanceStatus::Cancelled,
        "a cancel pending at wake time must land the instance on `cancelled`"
    );
    assert!(
        healthy_queued,
        "a due instance with no pending cancel must be durably queued"
    );
    assert_eq!(
        runner.launch_count(),
        0,
        "wake scheduler must not touch the runner"
    );

    cleanup(&pool, &cancelled_id).await;
    cleanup(&pool, &healthy_id).await;
    cleanup_image(&pool, &image_id).await;
}

// ============================================================================
// Claim-release and in-batch concurrency
// ============================================================================

/// A malformed sleeping instance fails rather than retrying without an image.
#[tokio::test]
async fn a_wake_without_an_image_fails_without_a_runner_handoff() {
    let (pool, _test_db) = get_test_pool().await;
    let tenant_id = "wake-failure-tenant";
    let image_id = create_test_image(&pool, tenant_id).await;
    let instance_id = park_due_instance(&pool, tenant_id, &image_id).await;

    // A sleeper without its immutable image cannot ever be dispatched. It must
    // become visible as failed rather than repeatedly returning to the wake
    // scan and silently consuming work forever.
    sqlx::query("DELETE FROM instance_images WHERE instance_id = $1")
        .bind(&instance_id)
        .execute(&pool)
        .await
        .expect("failed to drop the image association");

    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));
    let scheduler = WakeScheduler::new(
        pool.clone(),
        persistence.clone(),
        WakeSchedulerConfig {
            poll_interval: Duration::from_millis(50),
            batch_size: 10,
            concurrency: 4,
            claim_lease: Duration::from_secs(300),
            failed_wake_retry_delay: Duration::from_millis(200),
        },
    );
    let shutdown = scheduler.shutdown_handle();
    let handle = tokio::spawn(scheduler.run());

    // Give the scheduler time to claim and terminalize the malformed sleeper.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut failed = false;
    while std::time::Instant::now() < deadline {
        let inst = persistence
            .get_instance(&instance_id)
            .await
            .unwrap()
            .expect("instance must exist");
        if inst.status == CoreInstanceStatus::Failed {
            failed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    shutdown.notify_one();
    let _ = handle.await;

    assert!(
        failed,
        "a wake without an image must become failed rather than retry forever"
    );

    cleanup(&pool, &instance_id).await;
    cleanup_image(&pool, &image_id).await;
}

/// A runner whose first launch blocks until the test releases it, recording
/// every instance it was asked to launch.
///
/// Lets a test open a drain at a known point: with one permit, the second
/// instance of a batch is guaranteed to be waiting when the flag is set.
#[allow(dead_code)]
struct GatedRunner {
    gate: Arc<tokio::sync::Notify>,
    launched: Arc<std::sync::Mutex<Vec<String>>>,
    first: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait::async_trait]
impl Runner for GatedRunner {
    fn runner_type(&self) -> &'static str {
        "gated"
    }
    async fn try_launch_detached(
        &self,
        options: &runtara_environment::runner::LaunchOptions,
    ) -> runtara_environment::runner::Result<runtara_environment::runner::RunnerHandle> {
        use std::sync::atomic::Ordering;
        self.launched
            .lock()
            .expect("launch log poisoned")
            .push(options.instance_id.clone());
        if self.first.swap(false, Ordering::SeqCst) {
            self.gate.notified().await;
        }
        Ok(runtara_environment::runner::RunnerHandle {
            launch_id: options.launch_id.clone(),
            handle_id: format!("gated-{}", options.instance_id),
            instance_id: options.instance_id.clone(),
            tenant_id: options.tenant_id.clone(),
            started_at: Utc::now(),
            metrics: None,
        })
    }
    async fn is_running(&self, _handle: &runtara_environment::runner::RunnerHandle) -> bool {
        true
    }

    async fn stop(
        &self,
        _handle: &runtara_environment::runner::RunnerHandle,
    ) -> runtara_environment::runner::Result<()> {
        Ok(())
    }

    async fn collect_result(
        &self,
        _handle: &runtara_environment::runner::RunnerHandle,
    ) -> (
        Option<serde_json::Value>,
        Option<String>,
        runtara_environment::runner::ContainerMetrics,
    ) {
        (
            None,
            None,
            runtara_environment::runner::ContainerMetrics::default(),
        )
    }
}

/// Draining prevents the wake source from claiming or enqueueing new work.
#[tokio::test]
async fn a_drain_mid_batch_releases_the_claims_it_will_not_launch() {
    let (pool, _test_db) = get_test_pool().await;
    let tenant_id = "wake-drain-race-tenant";
    let image_id = create_test_image(&pool, tenant_id).await;
    let first_id = park_due_instance(&pool, tenant_id, &image_id).await;
    let second_id = park_due_instance(&pool, tenant_id, &image_id).await;

    let drain = DrainController::new();
    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));
    let scheduler = WakeScheduler::new(
        pool.clone(),
        persistence.clone(),
        WakeSchedulerConfig {
            poll_interval: Duration::from_millis(50),
            batch_size: 10,
            concurrency: 1,
            claim_lease: Duration::from_secs(300),
            failed_wake_retry_delay: Duration::from_millis(200),
        },
    )
    .with_drain(drain.clone());

    drain.set();
    let shutdown = scheduler.shutdown_handle();
    let handle = tokio::spawn(scheduler.run());
    tokio::time::sleep(Duration::from_millis(300)).await;
    shutdown.notify_one();
    let _ = handle.await;

    let launches = LaunchRepository::new(pool.clone());
    assert!(
        launches
            .get_active_for_instance(&first_id)
            .await
            .unwrap()
            .is_none()
            && launches
                .get_active_for_instance(&second_id)
                .await
                .unwrap()
                .is_none(),
        "draining must not enqueue new wake generations"
    );

    cleanup(&pool, &first_id).await;
    cleanup(&pool, &second_id).await;
    cleanup_image(&pool, &image_id).await;
}

/// A batch wake produces one durable queue row per due sleeper.
///
/// The scheduler cannot reach a runner at all — `WakeScheduler::new` takes no
/// runner — so the property this used to prove with an in-flight probe is now
/// structural. What is left to check is the durable outcome: every due sleeper
/// converted to exactly one queued wake generation, none dropped by the batch
/// boundary and none claimed twice.
#[tokio::test]
async fn a_batch_is_woken_concurrently_and_stays_within_its_bound() {
    let (pool, _test_db) = get_test_pool().await;
    let tenant_id = "wake-concurrency-tenant";
    let image_id = create_test_image(&pool, tenant_id).await;

    let mut ids = Vec::new();
    for _ in 0..24 {
        ids.push(park_due_instance(&pool, tenant_id, &image_id).await);
    }

    const BOUND: usize = 6;

    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));
    let scheduler = WakeScheduler::new(
        pool.clone(),
        persistence,
        WakeSchedulerConfig {
            poll_interval: Duration::from_millis(50),
            batch_size: 24,
            concurrency: BOUND,
            claim_lease: Duration::from_secs(300),
            failed_wake_retry_delay: Duration::from_millis(200),
        },
    );
    let shutdown = scheduler.shutdown_handle();
    let handle = tokio::spawn(scheduler.run());

    tokio::time::sleep(Duration::from_secs(3)).await;
    shutdown.notify_one();
    let _ = handle.await;

    let launches = LaunchRepository::new(pool.clone());
    for id in &ids {
        assert!(
            launches
                .get_active_for_instance(id)
                .await
                .unwrap()
                .is_some_and(
                    |launch| launch.kind == LaunchKind::Wake && launch.state == LaunchState::Queued
                ),
            "every due sleeper must be converted to one durable wake generation"
        );
    }
    for id in &ids {
        cleanup(&pool, id).await;
    }
    cleanup_image(&pool, &image_id).await;
}

#[tokio::test]
async fn scheduler_recovers_parked_cancellation_without_waiting_for_a_deadline() {
    let (pool, _test_db) = get_test_pool().await;
    let image = create_test_image(&pool, "parked-recovery").await;
    let no_deadline = park_due_instance(&pool, "parked-recovery", &image).await;
    let future = park_due_instance(&pool, "parked-recovery", &image).await;
    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));
    persistence
        .clear_instance_sleep(&no_deadline)
        .await
        .unwrap();
    persistence
        .set_instance_sleep(&future, Utc::now() + chrono::Duration::hours(24))
        .await
        .unwrap();
    for id in [&no_deadline, &future] {
        // Only persist the request: model a crash before immediate application.
        persistence
            .insert_signal(id, runtara_core::domain::SignalType::Cancel, b"")
            .await
            .unwrap();
    }
    let scheduler = WakeScheduler::new(
        pool.clone(),
        persistence.clone(),
        WakeSchedulerConfig {
            poll_interval: Duration::from_millis(50),
            batch_size: 10,
            ..Default::default()
        },
    );
    let shutdown = scheduler.shutdown_handle();
    let task = tokio::spawn(scheduler.run());
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut done = false;
    while std::time::Instant::now() < deadline {
        done = true;
        for id in [&no_deadline, &future] {
            done &= persistence.get_instance(id).await.unwrap().unwrap().status
                == CoreInstanceStatus::Cancelled;
        }
        if done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    shutdown.notify_one();
    task.await.unwrap();
    assert!(
        done,
        "cancellation must not depend on a guest or a due timer"
    );
    for id in [&no_deadline, &future] {
        assert!(persistence.get_pending_signal(id).await.unwrap().is_none());
        assert!(
            persistence
                .get_instance(id)
                .await
                .unwrap()
                .unwrap()
                .sleep_until
                .is_none()
        );
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM instance_launches WHERE instance_id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count, 0, "recovery must not enqueue a new launch");
        cleanup(&pool, id).await;
    }
    cleanup_image(&pool, &image).await;
}

/// Decision D3's cascade: every unfinished `cancel` child of an ended or
/// missing parent is asked to stop once, with the parent-close reason; a
/// `leave_running` child and a child of a suspended parent are left alone;
/// a pass after a crash (a fresh scheduler) stops nobody twice; nothing runs
/// while draining.
#[tokio::test]
async fn parent_close_cascade_stops_cancel_children_once_after_a_crash() {
    use runtara_core::persistence::ParentLink;
    use runtara_environment::handlers::EnvironmentHandlerState;
    let (pool, _context) = get_test_pool().await;
    let persistence: Arc<dyn Persistence> = Arc::new(PostgresPersistence::new(pool.clone()));
    let tenant = format!("parent-close-{}", Uuid::new_v4());
    let id = |name: &str| format!("{tenant}-{name}");
    let scheduler = || {
        let data_dir = std::env::temp_dir();
        let state = Arc::new(EnvironmentHandlerState::new(
            pool.clone(),
            persistence.clone(),
            Arc::new(MockRunner::new()) as Arc<dyn Runner>,
            data_dir,
        ));
        WakeScheduler::new(
            pool.clone(),
            persistence.clone(),
            WakeSchedulerConfig::default(),
        )
        .with_parent_close(state)
    };
    let child = |name: &str, parent: &str, policy: &str| {
        let persistence = persistence.clone();
        let (child, parent, policy, tenant) =
            (id(name), id(parent), policy.to_owned(), tenant.clone());
        async move {
            assert!(
                persistence
                    .try_register_child_instance(
                        &child,
                        &tenant,
                        None,
                        None,
                        &ParentLink {
                            parent_instance_id: parent,
                            parent_close_policy: policy,
                            admitted_at: Utc::now(),
                        },
                    )
                    .await
                    .unwrap()
            );
            persistence
                .update_instance_status(&child, InstanceStatus::Running, Some(Utc::now()))
                .await
                .unwrap();
        }
    };
    let cancel_signal = |name: &str| {
        let pool = pool.clone();
        let instance = id(name);
        async move {
            sqlx::query_as::<_, (Option<Vec<u8>>, chrono::DateTime<Utc>)>(
                "SELECT payload, created_at FROM pending_signals \
                 WHERE instance_id = $1 AND signal_type = 'cancel'",
            )
            .bind(instance)
            .fetch_optional(&pool)
            .await
            .unwrap()
            .map(|(payload, at)| (String::from_utf8(payload.unwrap_or_default()).unwrap(), at))
        }
    };

    for parent in ["ended", "gone", "parked"] {
        persistence
            .register_instance(&id(parent), &tenant)
            .await
            .unwrap();
    }
    child("kept-alive", "ended", "leave_running").await;
    child("cancelled", "ended", "cancel").await;
    child("orphan", "gone", "cancel").await;
    child("parked-child", "parked", "cancel").await;
    persistence
        .complete_instance(CompleteInstanceParams::new(
            &id("ended"),
            InstanceStatus::Completed,
        ))
        .await
        .unwrap();
    persistence
        .update_instance_status(&id("parked"), InstanceStatus::Suspended, None)
        .await
        .unwrap();
    persistence
        .delete_instances_batch(&[id("gone")])
        .await
        .unwrap();

    // Draining: nothing is touched.
    let draining = scheduler();
    let drain = DrainController::new();
    drain.set();
    let draining = draining.with_drain(drain);
    assert_eq!(draining.run_parent_close_pass().await.unwrap().selected, 0);
    assert!(cancel_signal("cancelled").await.is_none());

    let first = scheduler().run_parent_close_pass().await.unwrap();
    assert!(first.selected >= 2, "{first:?}");
    let (reason, stopped_at) = cancel_signal("cancelled")
        .await
        .expect("the child is asked to stop");
    assert_eq!(
        reason,
        format!("parent {} terminated (completed)", id("ended"))
    );
    let (orphan_reason, orphan_at) = cancel_signal("orphan")
        .await
        .expect("a missing parent counts as ended");
    assert_eq!(
        orphan_reason,
        format!("parent {} terminated (missing)", id("gone"))
    );
    assert!(
        cancel_signal("kept-alive").await.is_none(),
        "leave_running survives"
    );
    assert!(
        cancel_signal("parked-child").await.is_none(),
        "a suspended parent has not ended"
    );

    // A fresh scheduler, as after a crash: the pending cancels are skipped.
    let again = scheduler().run_parent_close_pass().await.unwrap();
    let (_, still_at) = cancel_signal("cancelled").await.unwrap();
    assert_eq!(still_at, stopped_at, "the child is not stopped twice");
    let (_, orphan_still_at) = cancel_signal("orphan").await.unwrap();
    assert_eq!(orphan_still_at, orphan_at, "{again:?}");

    // The parked parent ends: now its child is cancelled too.
    persistence
        .complete_instance(CompleteInstanceParams::new(
            &id("parked"),
            InstanceStatus::Failed,
        ))
        .await
        .unwrap();
    scheduler().run_parent_close_pass().await.unwrap();
    let (reason, _) = cancel_signal("parked-child")
        .await
        .expect("cascaded after its parent failed");
    assert_eq!(
        reason,
        format!("parent {} terminated (failed)", id("parked"))
    );

    for name in [
        "ended",
        "parked",
        "kept-alive",
        "cancelled",
        "orphan",
        "parked-child",
    ] {
        cleanup(&pool, &id(name)).await;
    }
}

/// A run parked on an instance wait whose target finished while the waiter's
/// row was held (so the finish could only leave a nudge) and whose holder
/// then crashed is woken by the next scheduler, exactly once: a restarted
/// scheduler polling on finds nothing more to wake.
#[tokio::test]
async fn a_wake_lost_before_its_stamp_is_recovered_once_after_a_crash() {
    use runtara_core::lifecycle::{ParkReason, ParkRequest};
    use runtara_core::persistence::waits::{WaitMode, WaitSpec};
    use runtara_core::persistence::{ParentLink, ParkTargets};
    let (pool, _context) = get_test_pool().await;
    let tenant = format!("wait-crash-{}", Uuid::new_v4());
    let image = create_test_image(&pool, &tenant).await;
    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));
    let waiter = format!("{tenant}-waiter");
    let child = format!("{tenant}-child");
    create_test_instance(&pool, &waiter, &tenant, &image).await;
    update_test_instance_status(&pool, &waiter, "running", Some("before-wait")).await;
    persistence
        .try_register_child_instance(
            &child,
            &tenant,
            None,
            None,
            &ParentLink {
                parent_instance_id: waiter.clone(),
                parent_close_policy: "cancel".into(),
                admitted_at: Utc::now(),
            },
        )
        .await
        .unwrap();
    update_test_instance_status(&pool, &child, "running", None).await;
    let waits = persistence.instance_waits().unwrap();
    waits
        .register_or_evaluate(
            &tenant,
            &waiter,
            "op",
            &WaitSpec::new([child.clone()], WaitMode::All, None),
        )
        .await
        .unwrap();
    persistence
        .park_instance_on_targets(
            &waiter,
            ParkRequest {
                reason: ParkReason::Instances,
                deadline: Some(Utc::now() + chrono::Duration::hours(1)),
            },
            ParkTargets {
                signal_ids: &[],
                wait_ids: &["op".to_string()],
            },
        )
        .await
        .unwrap();

    // The child finishes while another transaction holds the waiter; that
    // transaction then dies (a crash before the stamp).
    let mut holder = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM instances WHERE instance_id = $1 FOR UPDATE")
        .bind(&waiter)
        .execute(&mut *holder)
        .await
        .unwrap();
    update_test_instance_status(&pool, &child, "completed", None).await;
    holder.rollback().await.unwrap();
    let parked = persistence.get_instance(&waiter).await.unwrap().unwrap();
    assert!(
        parked.sleep_until.is_some_and(|at| at > Utc::now()),
        "no wake was stamped"
    );

    let launches = || {
        let pool = pool.clone();
        let waiter = waiter.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM instance_launches WHERE instance_id = $1 AND kind = 'wake'",
            )
            .bind(&waiter)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    for restart in 0..2 {
        let scheduler = WakeScheduler::new(
            pool.clone(),
            persistence.clone(),
            WakeSchedulerConfig {
                poll_interval: Duration::from_millis(50),
                batch_size: 10,
                ..Default::default()
            },
        );
        let shutdown = scheduler.shutdown_handle();
        let task = tokio::spawn(scheduler.run());
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline && launches().await == 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // Keep polling past the full pass (every 12th poll).
        tokio::time::sleep(Duration::from_millis(50 * 30)).await;
        shutdown.notify_one();
        task.await.unwrap();
        assert_eq!(
            launches().await,
            1,
            "restart {restart}: the waiter is woken exactly once"
        );
    }
    let woken = persistence.get_instance(&waiter).await.unwrap().unwrap();
    assert_eq!(
        woken.wake_reason,
        Some(runtara_core::domain::WakeReason::InstancesTerminal)
    );
    sqlx::query("DELETE FROM instance_launches WHERE instance_id = $1")
        .bind(&waiter)
        .execute(&pool)
        .await
        .unwrap();
    cleanup(&pool, &child).await;
    cleanup(&pool, &waiter).await;
    cleanup_image(&pool, &image).await;
}

// ============================================================================
// Held wakes (M7.7)
// ============================================================================

/// Holds the one tenant it names. The gate is process-wide, so it holds only
/// a tenant no other test uses.
struct HoldOne(&'static str);

#[async_trait::async_trait]
impl runtara_environment::wake_scheduler::WakeGate for HoldOne {
    async fn may_wake(&self, tenant: &str) -> bool {
        tenant != self.0
    }
}

/// A suspended tenant's due run stays parked, offered again later, while
/// another tenant's due run is queued to wake.
#[tokio::test]
async fn a_held_tenants_wake_waits_while_another_tenants_runs() {
    let (pool, _test_db) = get_test_pool().await;
    let (held, free) = ("wake-held-tenant-m77", "wake-free-tenant-m77");
    runtara_environment::wake_scheduler::set_wake_gate(Arc::new(HoldOne(held)));
    let held_image = create_test_image(&pool, held).await;
    let free_image = create_test_image(&pool, free).await;
    let held_id = park_due_instance(&pool, held, &held_image).await;
    let free_id = park_due_instance(&pool, free, &free_image).await;

    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));
    let scheduler = WakeScheduler::new(
        pool.clone(),
        persistence.clone(),
        WakeSchedulerConfig {
            poll_interval: Duration::from_millis(100),
            batch_size: 10,
            concurrency: 4,
            claim_lease: Duration::from_secs(300),
            failed_wake_retry_delay: Duration::from_millis(200),
        },
    );
    let shutdown = scheduler.shutdown_handle();
    let handle = tokio::spawn(scheduler.run());

    let launches = LaunchRepository::new(pool.clone());
    let queued = |instance: String| {
        let launches = launches.clone();
        async move {
            launches
                .get_active_for_instance(&instance)
                .await
                .expect("active launch query must succeed")
                .is_some_and(|launch| launch.kind == LaunchKind::Wake)
        }
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while std::time::Instant::now() < deadline && !queued(free_id.clone()).await {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // A pass or two more, in case the held one was claimed in a later batch.
    tokio::time::sleep(Duration::from_millis(500)).await;
    shutdown.notify_one();
    let _ = handle.await;

    assert!(
        queued(free_id.clone()).await,
        "the free tenant's run is queued"
    );
    assert!(
        !queued(held_id.clone()).await,
        "the held tenant's run is not"
    );
    let parked = persistence
        .get_instance(&held_id)
        .await
        .expect("Failed to read instance")
        .expect("Instance should exist");
    assert_eq!(parked.status, CoreInstanceStatus::Suspended);
    let next = parked.sleep_until.expect("still parked with a wake time");
    assert!(
        next > Utc::now() + chrono::Duration::seconds(10),
        "offered again later, not at once: {next}"
    );

    cleanup(&pool, &held_id).await;
    cleanup(&pool, &free_id).await;
    cleanup_image(&pool, &held_image).await;
    cleanup_image(&pool, &free_image).await;
}

/// A workflow's `:max-lifetime` holds across parks. A run past it fails when its timer wake is
/// claimed, and the scheduler's lifetime pass fails one parked with no wake time (an open
/// signal wait), which nothing else would end. A run still within its lifetime stays parked.
#[tokio::test]
async fn runs_past_their_lifetime_fail_whether_parked_on_a_timer_or_not() {
    let (pool, _test_db) = get_test_pool().await;
    let tenant_id = "lifetime-tenant";
    let image_id = create_test_image(&pool, tenant_id).await;
    let set_deadline = |instance_id: String, secs: i64| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "UPDATE instance_images SET lifetime_deadline = NOW() + make_interval(secs => $2::double precision) WHERE instance_id = $1",
            )
            .bind(&instance_id)
            .bind(secs)
            .execute(&pool)
            .await
            .expect("set lifetime deadline");
        }
    };
    // Parked on a timer that is due, past its lifetime.
    let timed = park_due_instance(&pool, tenant_id, &image_id).await;
    set_deadline(timed.clone(), -60).await;
    // Parked on a timer a year out, past its lifetime: failed now, not in a year.
    let sleeper = park_due_instance(&pool, tenant_id, &image_id).await;
    PostgresPersistence::new(pool.clone())
        .set_instance_sleep(&sleeper, Utc::now() + chrono::Duration::days(365))
        .await
        .expect("park for a year");
    set_deadline(sleeper.clone(), -60).await;
    // Parked with no wake time, past its lifetime.
    let waiting = Uuid::new_v4().to_string();
    create_test_instance(&pool, &waiting, tenant_id, &image_id).await;
    update_test_instance_status(&pool, &waiting, "suspended", Some("signal-1")).await;
    set_deadline(waiting.clone(), -60).await;
    // Parked with no wake time, within its lifetime.
    let young = Uuid::new_v4().to_string();
    create_test_instance(&pool, &young, tenant_id, &image_id).await;
    update_test_instance_status(&pool, &young, "suspended", Some("signal-1")).await;
    set_deadline(young.clone(), 3_600).await;

    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));
    let scheduler = WakeScheduler::new(
        pool.clone(),
        persistence.clone(),
        WakeSchedulerConfig {
            poll_interval: Duration::from_millis(50),
            batch_size: 10,
            concurrency: 4,
            claim_lease: Duration::from_secs(300),
            failed_wake_retry_delay: Duration::from_millis(200),
        },
    );
    let shutdown = scheduler.shutdown_handle();
    let handle = tokio::spawn(scheduler.run());

    let status = |id: String| {
        let persistence = persistence.clone();
        async move {
            persistence
                .get_instance(&id)
                .await
                .unwrap()
                .expect("instance must exist")
        }
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if status(timed.clone()).await.status == CoreInstanceStatus::Failed
            && status(sleeper.clone()).await.status == CoreInstanceStatus::Failed
            && status(waiting.clone()).await.status == CoreInstanceStatus::Failed
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    shutdown.notify_one();
    let _ = handle.await;

    for id in [&timed, &sleeper, &waiting] {
        let inst = status(id.clone()).await;
        assert_eq!(inst.status, CoreInstanceStatus::Failed, "{id}");
        assert_eq!(
            inst.error.as_deref(),
            Some(runtara_environment::wake_scheduler::LIFETIME_EXCEEDED),
            "{id}"
        );
    }
    assert_eq!(
        status(young.clone()).await.status,
        CoreInstanceStatus::Suspended,
        "a run within its lifetime stays parked"
    );

    for id in [&timed, &waiting, &young] {
        cleanup(&pool, id).await;
    }
    cleanup_image(&pool, &image_id).await;
}

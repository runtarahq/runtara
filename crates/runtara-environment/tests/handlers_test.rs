// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tests for environment handlers module.

use runtara_core::domain::InstanceStatus as CoreInstanceStatus;

mod common;

use chrono::Utc;
use runtara_core::persistence::{CompleteInstanceParams, Persistence};
use runtara_environment::container_registry::{ContainerInfo, ContainerRegistry};
use runtara_environment::handlers::{
    DrainController, EnvironmentHandlerState, PauseInstanceOutcome, ResumeInstanceRequest,
    ResumeRejection, StartInstanceRequest, StartRejection, StopInstanceRequest,
    handle_pause_instance, handle_resume_instance, handle_start_instance, handle_stop_instance,
    spawn_container_monitor,
};
use runtara_environment::instance_repository::{InstanceRepository, ListInstancesOptions};
use runtara_environment::launch_dispatcher::LaunchLifecycleObservers;
use runtara_environment::launch_queue::{LaunchKind, LaunchRepository, LaunchState};
use runtara_environment::runner::MockRunner;
use runtara_environment::runner::{LaunchOptions, Runner, RunnerHandle};
use runtara_store_postgres::PostgresPersistence;
use sqlx::PgPool;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// Required preflight for the explicitly feature-gated database suite.
macro_rules! skip_if_no_db {
    () => {
        assert!(
            std::env::var("TEST_ENVIRONMENT_DATABASE_URL").is_ok()
                || std::env::var("RUNTARA_ENVIRONMENT_DATABASE_URL").is_ok(),
            "db-integration-tests requires TEST_ENVIRONMENT_DATABASE_URL or RUNTARA_ENVIRONMENT_DATABASE_URL"
        );
    };
}

/// Get an isolated database cloned from the environment template.
async fn get_test_db() -> runtara_store_postgres::test_db::TestDatabase {
    common::isolated_env_db().await
}

/// Create test handler state
fn create_test_state(pool: PgPool, data_dir: PathBuf) -> EnvironmentHandlerState {
    let runner = Arc::new(MockRunner::new());
    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));
    EnvironmentHandlerState::new(pool, persistence, runner, data_dir)
        .with_artifacts(test_artifacts())
}

/// The store the tests' states read image artifacts from, holding
/// [`test_artifact_path`].
fn test_artifacts() -> Arc<runtara_artifact_store::test_support::FileMapStore> {
    static STORE: std::sync::OnceLock<Arc<runtara_artifact_store::test_support::FileMapStore>> =
        std::sync::OnceLock::new();
    STORE
        .get_or_init(|| {
            let store = Arc::new(runtara_artifact_store::test_support::FileMapStore::new());
            store.add(std::path::Path::new(&test_artifact_path()));
            store
        })
        .clone()
}

/// The digest image records name [`test_artifact_path`] by.
fn test_artifact_digest() -> String {
    runtara_environment::artifacts::Digest::of(&std::fs::read(test_artifact_path()).unwrap())
        .to_string()
}

/// A real workflow component for MockRunner image records. Start preflight
/// validates that the registered artifact exists and exports the workflow
/// entry before reserving an ID.
fn test_artifact_path() -> String {
    static PATH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    PATH.get_or_init(|| {
        let path = std::env::temp_dir().join(format!(
            "runtara-handlers-test-{}-workflow.wasm",
            std::process::id()
        ));
        let wasm = wat::parse_str(format!(
            r#"(component
  (core module $m
    (memory (export "memory") 1)
    (func (export "realloc") (param i32 i32 i32 i32) (result i32) i32.const 4096)
    (func (export "invoke") (param i32 i32 i32 i32) (result i32) i32.const 2048))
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
  (export "{}" (instance $entry)))"#,
            runtara_component_host::lifecycle::ENTRY_INTERFACE_NAME
        ))
        .expect("workflow entry fixture");
        std::fs::write(&path, wasm).expect("write workflow entry fixture");
        path
    })
    .to_string_lossy()
    .into_owned()
}

async fn active_launch(
    pool: &PgPool,
    instance_id: &str,
) -> runtara_environment::launch_queue::Launch {
    LaunchRepository::new(pool.clone())
        .get_active_for_instance(instance_id)
        .await
        .expect("active launch query must succeed")
        .expect("instance must have one active durable launch")
}

/// Clean up test data
async fn cleanup(pool: &PgPool, instance_id: Option<&str>, image_id: Option<&str>) {
    if let Some(inst_id) = instance_id {
        sqlx::query("DELETE FROM container_registry WHERE instance_id = $1")
            .bind(inst_id)
            .execute(pool)
            .await
            .ok();
        sqlx::query("DELETE FROM instances WHERE instance_id = $1")
            .bind(inst_id)
            .execute(pool)
            .await
            .ok();
    }
    if let Some(img_id) = image_id {
        sqlx::query("DELETE FROM images WHERE image_id = $1")
            .bind(img_id)
            .execute(pool)
            .await
            .ok();
    }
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
    persistence
        .update_instance_status(
            instance_id,
            runtara_store_postgres::encoding::status_from_str(status).unwrap(),
            None,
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

// ============================================================================
// EnvironmentHandlerState Tests
// ============================================================================

#[tokio::test]
async fn test_handler_state_creation() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let state = create_test_state(pool, temp_dir.path().to_path_buf());

    assert!(!state.version.is_empty());
    assert!(state.uptime_ms() >= 0);
}

/// Every image records the checksum of its exact bytes: a registration whose
/// metadata omits it, or records another binary's, is refused before anything
/// is written.
#[tokio::test]
async fn image_registration_requires_the_binary_checksum() {
    use runtara_environment::handlers::{StoreImageError, StoreImageParams, handle_store_image};
    use sha2::{Digest, Sha256};
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();
    let temp_dir = tempfile::TempDir::new().unwrap();
    let artifacts = temp_dir.path().join("artifacts");
    let state = create_test_state(pool.clone(), temp_dir.path().to_path_buf()).with_artifacts(
        Arc::new(runtara_environment::artifacts::FilesystemArtifactStore::new(&artifacts)),
    );
    let binary = b"checksummed image bytes";
    let checksum = format!("{:x}", Sha256::digest(binary));
    let tenant = format!("checksum-tenant-{}", Uuid::new_v4());
    let params = |metadata: Option<serde_json::Value>| StoreImageParams {
        tenant_id: tenant.clone(),
        name: "checksummed".into(),
        description: None,
        metadata,
    };

    for metadata in [
        None,
        Some(serde_json::json!({ "workflow": {} })),
        Some(serde_json::json!({ "workflow": { "binaryChecksum": "0".repeat(64) } })),
    ] {
        let error = handle_store_image(&state, params(metadata.clone()), binary)
            .await
            .expect_err("an image without its checksum is refused");
        assert!(
            matches!(error, StoreImageError::Invalid(_)),
            "{metadata:?}: {error}"
        );
    }
    assert!(!artifacts.exists(), "a refused registration writes nothing");

    let image_id = handle_store_image(
        &state,
        params(Some(
            serde_json::json!({ "workflow": { "binaryChecksum": checksum } }),
        )),
        binary,
    )
    .await
    .expect("an image with its checksum registers");
    let stored = std::fs::read(artifacts.join("blobs/sha256").join(&checksum)).unwrap();
    assert_eq!(stored, binary, "the bytes are stored under their digest");
    cleanup(&pool, None, Some(&image_id)).await;
}

#[tokio::test]
async fn test_handler_state_uptime() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let state = create_test_state(pool, temp_dir.path().to_path_buf());

    let uptime1 = state.uptime_ms();
    tokio::time::sleep(Duration::from_millis(10)).await;
    let uptime2 = state.uptime_ms();

    assert!(uptime2 >= uptime1);
}

// ============================================================================
// Start Instance Tests
// ============================================================================

#[tokio::test]
async fn test_start_instance_success() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let state = create_test_state(pool.clone(), temp_dir.path().to_path_buf());

    // First register an image
    let image_id = Uuid::new_v4().to_string();
    let image_name = format!("test-image-{}", image_id);
    sqlx::query(
        r#"
        INSERT INTO images (image_id, tenant_id, name, description, binary_digest)
        VALUES ($1, 'test-tenant', $2, 'desc', $3)
        "#,
    )
    .bind(&image_id)
    .bind(&image_name)
    .bind(test_artifact_digest())
    .execute(&pool)
    .await
    .unwrap();

    let request = StartInstanceRequest {
        run_label: None,
        parent: None,
        image_id: image_id.clone(),
        tenant_id: "test-tenant".to_string(),
        instance_id: None,
        input: Some(serde_json::json!({"key": "value"})),
        timeout_seconds: Some(60),
        max_lifetime_seconds: None,
        env: std::collections::HashMap::new(),
        permissions: None,
    };

    let response = handle_start_instance(&state, request)
        .await
        .expect("Start should succeed");

    assert!(response.is_accepted(), "Error: {:?}", response.rejection);
    assert!(!response.instance_id.is_empty());

    // Verify instance was created in DB
    let instance = InstanceRepository::new(pool.clone())
        .detail(&response.instance_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(instance.tenant_id, "test-tenant");
    assert_eq!(instance.status, CoreInstanceStatus::Pending);
    assert_eq!(
        active_launch(&pool, &response.instance_id).await.state,
        LaunchState::Queued,
        "request acceptance must be durable before a runner is touched"
    );

    cleanup(&pool, Some(&response.instance_id), Some(&image_id)).await;
}

#[tokio::test]
async fn test_start_instance_with_custom_id() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let state = create_test_state(pool.clone(), temp_dir.path().to_path_buf());

    // First register an image
    let image_id = Uuid::new_v4().to_string();
    let image_name = format!("test-image-{}", image_id);
    sqlx::query(
        r#"
        INSERT INTO images (image_id, tenant_id, name, description, binary_digest)
        VALUES ($1, 'test-tenant', $2, 'desc', $3)
        "#,
    )
    .bind(&image_id)
    .bind(&image_name)
    .bind(test_artifact_digest())
    .execute(&pool)
    .await
    .unwrap();

    let custom_instance_id = format!("custom-{}", Uuid::new_v4());

    let request = StartInstanceRequest {
        run_label: None,
        parent: None,
        image_id: image_id.clone(),
        tenant_id: "test-tenant".to_string(),
        instance_id: Some(custom_instance_id.clone()),
        input: None,
        timeout_seconds: None,
        max_lifetime_seconds: None,
        env: std::collections::HashMap::new(),
        permissions: None,
    };

    let response = handle_start_instance(&state, request).await.unwrap();

    assert!(response.is_accepted(), "Error: {:?}", response.rejection);
    assert_eq!(response.instance_id, custom_instance_id);

    cleanup(&pool, Some(&response.instance_id), Some(&image_id)).await;
}

#[tokio::test]
async fn test_start_instance_replay_is_deduplicated_without_second_launch() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let runner = Arc::new(MockRunner::never_completing());
    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));
    let state = EnvironmentHandlerState::new(
        pool.clone(),
        persistence,
        runner.clone(),
        temp_dir.path().to_path_buf(),
    )
    .with_artifacts(test_artifacts());

    let image_id = Uuid::new_v4().to_string();
    let image_name = format!("test-image-idempotent-{image_id}");
    sqlx::query(
        r#"
        INSERT INTO images (image_id, tenant_id, name, description, binary_digest)
        VALUES ($1, 'test-tenant', $2, 'desc', $3)
        "#,
    )
    .bind(&image_id)
    .bind(&image_name)
    .bind(test_artifact_digest())
    .execute(&pool)
    .await
    .unwrap();

    let instance_id = format!("idempotent-{}", Uuid::new_v4());
    let request = || StartInstanceRequest {
        run_label: None,
        parent: None,
        image_id: image_id.clone(),
        tenant_id: "test-tenant".to_string(),
        instance_id: Some(instance_id.clone()),
        input: Some(serde_json::json!({"attempt": 1})),
        timeout_seconds: Some(60),
        max_lifetime_seconds: None,
        env: std::collections::HashMap::new(),
        permissions: None,
    };

    let first = handle_start_instance(&state, request()).await.unwrap();
    assert!(
        first.is_accepted(),
        "first start failed: {:?}",
        first.rejection
    );
    assert!(!first.deduplicated);

    let replay = handle_start_instance(&state, request()).await.unwrap();
    assert!(
        replay.is_accepted(),
        "replay failed: {:?}",
        replay.rejection
    );
    assert!(replay.deduplicated);
    assert_eq!(replay.instance_id, instance_id);
    assert_eq!(
        runner.launch_count(),
        0,
        "source handlers never launch directly"
    );
    assert_eq!(
        active_launch(&pool, &instance_id).await.state,
        LaunchState::Queued
    );

    cleanup(&pool, Some(&instance_id), Some(&image_id)).await;
}

/// A first start commits the enriched envelope before it is dispatched.
///
/// The stored envelope is *enriched* (image variable defaults merged, system
/// variables stripped), so the guest must receive that, not the raw request
/// input. Passing the bytes through instead of reading them straight back is
/// only safe while those two are the same thing, which is what this pins.
#[tokio::test]
async fn test_start_instance_hands_runner_the_stored_input() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let runner = Arc::new(MockRunner::never_completing());
    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));
    let state = EnvironmentHandlerState::new(
        pool.clone(),
        persistence.clone(),
        runner.clone(),
        temp_dir.path().to_path_buf(),
    )
    .with_artifacts(test_artifacts());

    let image_id = Uuid::new_v4().to_string();
    let image_name = format!("test-image-input-passthrough-{image_id}");
    sqlx::query(
        r#"
        INSERT INTO images (image_id, tenant_id, name, description, binary_digest)
        VALUES ($1, 'test-tenant', $2, 'desc', $3)
        "#,
    )
    .bind(&image_id)
    .bind(&image_name)
    .bind(test_artifact_digest())
    .execute(&pool)
    .await
    .unwrap();

    let instance_id = format!("input-passthrough-{}", Uuid::new_v4());
    let response = handle_start_instance(
        &state,
        StartInstanceRequest {
            run_label: None,
            parent: None,
            image_id: image_id.clone(),
            tenant_id: "test-tenant".to_string(),
            instance_id: Some(instance_id.clone()),
            // `_internal` must be stripped by enrichment, so a passthrough of
            // the raw request input would be visibly wrong here.
            input: Some(serde_json::json!({
                "data": {"hello": "world"},
                "variables": {"keep": 1, "_internal": "secret"}
            })),
            timeout_seconds: Some(60),
            max_lifetime_seconds: None,
            env: std::collections::HashMap::new(),
            permissions: None,
        },
    )
    .await
    .unwrap();
    assert!(
        response.is_accepted(),
        "start failed: {:?}",
        response.rejection
    );

    let stored = persistence
        .get_instance(&instance_id)
        .await
        .unwrap()
        .expect("instance row")
        .input
        .expect("input should have been stored");

    assert_eq!(
        runner.launch_count(),
        0,
        "start handler must only enqueue work"
    );
    assert_eq!(
        active_launch(&pool, &instance_id).await.kind,
        LaunchKind::Start
    );

    let handed: serde_json::Value = serde_json::from_slice(&stored).unwrap();
    assert!(
        handed["variables"].get("_internal").is_none(),
        "system variables must be stripped before the guest sees the input"
    );
    assert_eq!(handed["variables"]["keep"], serde_json::json!(1));

    cleanup(&pool, Some(&instance_id), Some(&image_id)).await;
}

/// A resume is accepted as a durable handoff before a runner reads input.
///
/// Its request input is a relaunch placeholder, so the runner has to go back to
/// the store for the instance's real envelope. Setting this field on the resume
/// path would silently feed a woken workflow the placeholder instead.
#[tokio::test]
async fn test_resume_instance_does_not_prepersist_placeholder_input() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let runner = Arc::new(MockRunner::never_completing());
    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));
    let state = EnvironmentHandlerState::new(
        pool.clone(),
        persistence,
        runner.clone(),
        temp_dir.path().to_path_buf(),
    )
    .with_artifacts(test_artifacts());

    let image_id = Uuid::new_v4().to_string();
    let image_name = format!("test-image-resume-placeholder-{image_id}");
    sqlx::query(
        r#"
        INSERT INTO images (image_id, tenant_id, name, description, binary_digest)
        VALUES ($1, 'test-tenant', $2, 'desc', $3)
        "#,
    )
    .bind(&image_id)
    .bind(&image_name)
    .bind(test_artifact_digest())
    .execute(&pool)
    .await
    .unwrap();

    let instance_id = format!("resume-placeholder-{}", Uuid::new_v4());
    create_test_instance(&pool, &instance_id, "test-tenant", &image_id).await;
    update_test_instance_status(&pool, &instance_id, "suspended", None).await;

    let resumed = handle_resume_instance(
        &state,
        ResumeInstanceRequest {
            instance_id: instance_id.clone(),
            require_paused: false,
        },
    )
    .await
    .unwrap();
    assert!(resumed.success, "resume failed: {:?}", resumed.error);

    assert_eq!(
        runner.launch_count(),
        0,
        "resume handler must only enqueue work"
    );
    assert_eq!(
        active_launch(&pool, &instance_id).await.kind,
        LaunchKind::Resume
    );
    let reason: Option<String> =
        sqlx::query_scalar("SELECT wake_reason FROM instances WHERE instance_id = $1")
            .bind(&instance_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(reason.as_deref(), Some("manual_resume"));
    let pending: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pending_signals WHERE instance_id = $1 AND acknowledged_at IS NULL",
    )
    .bind(&instance_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        pending, 0,
        "explicit resume must not enqueue a guest command"
    );

    cleanup(&pool, Some(&instance_id), Some(&image_id)).await;
}

/// A replay must stay deduplicated even if the artifact has since vanished.
///
/// The start was already accepted while the wasm was on disk, and the instance
/// is running from a process that no longer needs the file. Letting the
/// artifact check run first would turn an at-least-once retry into a spurious
/// "artifact not found" for a launch that actually succeeded, so the dedup
/// answer has to win over the artifact error on this path.
#[tokio::test]
async fn test_start_instance_replay_is_deduplicated_after_artifact_disappears() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let runner = Arc::new(MockRunner::never_completing());
    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));
    let state = EnvironmentHandlerState::new(
        pool.clone(),
        persistence,
        runner.clone(),
        temp_dir.path().to_path_buf(),
    )
    .with_artifacts(test_artifacts());

    // A real artifact this test owns, in a store of its own, so removing it
    // cannot disturb anything else.
    let artifact = temp_dir.path().join("vanishing.wasm");
    std::fs::copy(test_artifact_path(), &artifact).unwrap();
    let artifacts = Arc::new(runtara_artifact_store::test_support::FileMapStore::new());
    let digest = artifacts.add(&artifact);
    let state = state.with_artifacts(artifacts);

    let image_id = Uuid::new_v4().to_string();
    let image_name = format!("test-image-vanishing-{image_id}");
    sqlx::query(
        r#"
        INSERT INTO images (image_id, tenant_id, name, description, binary_digest)
        VALUES ($1, 'test-tenant', $2, 'desc', $3)
        "#,
    )
    .bind(&image_id)
    .bind(&image_name)
    .bind(digest.as_str())
    .execute(&pool)
    .await
    .unwrap();

    let instance_id = format!("vanishing-{}", Uuid::new_v4());
    let request = || StartInstanceRequest {
        run_label: None,
        parent: None,
        image_id: image_id.clone(),
        tenant_id: "test-tenant".to_string(),
        instance_id: Some(instance_id.clone()),
        input: Some(serde_json::json!({"attempt": 1})),
        timeout_seconds: Some(60),
        max_lifetime_seconds: None,
        env: std::collections::HashMap::new(),
        permissions: None,
    };

    let first = handle_start_instance(&state, request()).await.unwrap();
    assert!(
        first.is_accepted(),
        "first start failed: {:?}",
        first.rejection
    );
    assert!(!first.deduplicated);

    std::fs::remove_file(&artifact).unwrap();

    let replay = handle_start_instance(&state, request()).await.unwrap();
    assert!(
        replay.is_accepted(),
        "replay after the artifact vanished must still be deduplicated, got: {:?}",
        replay.rejection
    );
    assert!(replay.deduplicated);
    assert_eq!(replay.instance_id, instance_id);
    assert_eq!(
        runner.launch_count(),
        0,
        "replay must not launch from the source handler"
    );

    cleanup(&pool, Some(&instance_id), Some(&image_id)).await;
}

#[tokio::test]
async fn test_start_instance_missing_artifact_does_not_reserve_instance_id() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let state = create_test_state(pool.clone(), temp_dir.path().to_path_buf());
    let image_id = Uuid::new_v4().to_string();
    let image_name = format!("test-image-missing-artifact-{image_id}");
    let missing_binary = temp_dir.path().join("missing-image/binary");
    sqlx::query(
        r#"
        INSERT INTO images (image_id, tenant_id, name, description, binary_digest)
        VALUES ($1, 'test-tenant', $2, 'desc', $3)
        "#,
    )
    .bind(&image_id)
    .bind(&image_name)
    .bind(missing_binary.to_string_lossy().as_ref())
    .execute(&pool)
    .await
    .unwrap();

    let instance_id = format!("missing-artifact-{}", Uuid::new_v4());
    let response = handle_start_instance(
        &state,
        StartInstanceRequest {
            run_label: None,
            parent: None,
            image_id: image_id.clone(),
            tenant_id: "test-tenant".to_string(),
            instance_id: Some(instance_id.clone()),
            input: None,
            timeout_seconds: None,
            max_lifetime_seconds: None,
            env: std::collections::HashMap::new(),
            permissions: None,
        },
    )
    .await
    .unwrap();

    assert!(!response.is_accepted());
    assert!(!response.deduplicated);
    assert!(matches!(
        response.rejection,
        Some(StartRejection::ImageNotRunnable { .. })
    ));
    assert!(
        InstanceRepository::new(pool.clone())
            .detail(&instance_id)
            .await
            .unwrap()
            .is_none(),
        "a missing artifact must fail before the instance id is reserved"
    );

    cleanup(&pool, Some(&instance_id), Some(&image_id)).await;
}

/// A transient artifact-store error (such as `EMFILE` under FD pressure or an
/// object-store outage) must return `StartRejection::Internal`, never
/// `StartRejection::ImageNotRunnable`, so the caller does not invalidate and
/// poison a healthy compiled workflow image.
#[tokio::test]
async fn test_start_instance_artifact_store_io_error_is_internal_not_missing() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    struct FailingExistsStore;

    #[async_trait::async_trait]
    impl runtara_artifact_store::ArtifactStore for FailingExistsStore {
        async fn put(
            &self,
            _bytes: &[u8],
        ) -> Result<runtara_artifact_store::Digest, runtara_artifact_store::ArtifactError> {
            unimplemented!()
        }
        async fn exists(
            &self,
            _digest: &runtara_artifact_store::Digest,
        ) -> Result<bool, runtara_artifact_store::ArtifactError> {
            Err(runtara_artifact_store::ArtifactError::Io(
                std::io::Error::other("Too many open files (os error 24)"),
            ))
        }
        async fn get(
            &self,
            _digest: &runtara_artifact_store::Digest,
        ) -> Result<Option<Vec<u8>>, runtara_artifact_store::ArtifactError> {
            unimplemented!()
        }
        async fn local_path(
            &self,
            _digest: &runtara_artifact_store::Digest,
        ) -> Result<Option<PathBuf>, runtara_artifact_store::ArtifactError> {
            unimplemented!()
        }
        async fn delete(
            &self,
            _digest: &runtara_artifact_store::Digest,
        ) -> Result<bool, runtara_artifact_store::ArtifactError> {
            unimplemented!()
        }
        async fn put_manifest(
            &self,
            _key: &str,
            _manifest: &runtara_artifact_store::Manifest,
        ) -> Result<(), runtara_artifact_store::ArtifactError> {
            unimplemented!()
        }
        async fn get_manifest(
            &self,
            _key: &str,
        ) -> Result<Option<runtara_artifact_store::Manifest>, runtara_artifact_store::ArtifactError>
        {
            unimplemented!()
        }
        async fn list_manifests(
            &self,
            _prefix: &str,
        ) -> Result<Vec<String>, runtara_artifact_store::ArtifactError> {
            unimplemented!()
        }
        async fn delete_manifest(
            &self,
            _key: &str,
        ) -> Result<bool, runtara_artifact_store::ArtifactError> {
            unimplemented!()
        }
    }

    let temp_dir = tempfile::TempDir::new().unwrap();
    let runner = Arc::new(MockRunner::new());
    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));
    let state = EnvironmentHandlerState::new(
        pool.clone(),
        persistence,
        runner,
        temp_dir.path().to_path_buf(),
    )
    .with_artifacts(Arc::new(FailingExistsStore));

    let image_id = format!("io-err-image-{}", Uuid::new_v4());
    let image_name = format!("io-err-test-{}", Uuid::new_v4());
    sqlx::query(
        r#"
        INSERT INTO images (image_id, tenant_id, name, description, binary_digest)
        VALUES ($1, 'test-tenant', $2, 'desc', $3)
        "#,
    )
    .bind(&image_id)
    .bind(&image_name)
    .bind(test_artifact_digest())
    .execute(&pool)
    .await
    .unwrap();

    let instance_id = format!("io-err-instance-{}", Uuid::new_v4());
    let response = handle_start_instance(
        &state,
        StartInstanceRequest {
            run_label: None,
            parent: None,
            image_id: image_id.clone(),
            tenant_id: "test-tenant".to_string(),
            instance_id: Some(instance_id.clone()),
            input: None,
            timeout_seconds: None,
            max_lifetime_seconds: None,
            env: std::collections::HashMap::new(),
            permissions: None,
        },
    )
    .await
    .unwrap();

    assert!(!response.is_accepted());
    assert!(
        matches!(response.rejection, Some(StartRejection::Internal(_))),
        "transient artifact-store I/O error must return Internal, not ImageNotRunnable: {:?}",
        response.rejection
    );

    cleanup(&pool, Some(&instance_id), Some(&image_id)).await;
}

/// An image-association failure must roll back the fresh instance claim.
///
/// The image is valid at request validation time, so this deliberately fails
/// only the later `instance_images` write. That is the historical gap: the
/// core row had already been inserted as `pending`, then association failed
/// and left an unlaunchable record that consumed admission capacity forever.
#[tokio::test]
async fn test_start_instance_association_failure_does_not_leave_unbound_pending_instance() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let runner = Arc::new(MockRunner::never_completing());
    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));
    let state = EnvironmentHandlerState::new(
        pool.clone(),
        persistence,
        runner,
        temp_dir.path().to_path_buf(),
    )
    .with_artifacts(test_artifacts());

    let image_id = Uuid::new_v4().to_string();
    sqlx::query(
        r#"
        INSERT INTO images (image_id, tenant_id, name, description, binary_digest)
        VALUES ($1, 'test-tenant', $2, 'desc', $3)
        "#,
    )
    .bind(&image_id)
    .bind(format!("test-image-association-failure-{image_id}"))
    .bind(test_artifact_digest())
    .execute(&pool)
    .await
    .unwrap();

    let instance_id = format!("association-failure-{}", Uuid::new_v4());
    let injector_suffix = Uuid::new_v4().simple().to_string();
    let function_name = format!("fail_instance_image_association_{injector_suffix}");
    let trigger_name = format!("fail_instance_image_association_trigger_{injector_suffix}");

    // This scoped trigger is an explicit failure injector. It only affects the
    // generated ID for this test, so other database tests may keep running
    // normally even if this target uses a shared PostgreSQL database.
    sqlx::query(&format!(
        r#"
        CREATE FUNCTION {function_name}() RETURNS trigger
        LANGUAGE plpgsql
        AS $$
        BEGIN
            IF NEW.instance_id = '{instance_id}' THEN
                RAISE EXCEPTION 'injected instance image association failure';
            END IF;
            RETURN NEW;
        END;
        $$
        "#,
    ))
    .execute(&pool)
    .await
    .expect("failed to install association-failure injector");
    sqlx::query(&format!(
        "CREATE TRIGGER {trigger_name} BEFORE INSERT ON instance_images \
         FOR EACH ROW EXECUTE FUNCTION {function_name}()"
    ))
    .execute(&pool)
    .await
    .expect("failed to install association-failure trigger");

    let request = || StartInstanceRequest {
        run_label: None,
        parent: None,
        image_id: image_id.clone(),
        tenant_id: "test-tenant".to_string(),
        instance_id: Some(instance_id.clone()),
        input: Some(serde_json::json!({"attempt": 1})),
        timeout_seconds: Some(60),
        max_lifetime_seconds: None,
        env: std::collections::HashMap::new(),
        permissions: None,
    };

    let failed = handle_start_instance(&state, request())
        .await
        .expect("the handler should report an association error in its response");
    let after_failed_start = InstanceRepository::new(pool.clone())
        .detail(&instance_id)
        .await
        .expect("failed to inspect instance after injected association failure");

    // Remove the injector before asserting or retrying, so a test failure does
    // not leave an unrelated global database object behind.
    sqlx::query(&format!("DROP TRIGGER {trigger_name} ON instance_images"))
        .execute(&pool)
        .await
        .expect("failed to remove association-failure trigger");
    sqlx::query(&format!("DROP FUNCTION {function_name}()"))
        .execute(&pool)
        .await
        .expect("failed to remove association-failure injector");

    assert!(!failed.is_accepted());
    assert!(!failed.deduplicated);
    assert!(
        after_failed_start.is_none(),
        "a failed image association must roll back the pending claim rather than leave an unbound instance"
    );

    // At-least-once trigger delivery retries the same ID. A rolled-back claim
    // must be available to retry, rather than returning the historical
    // `Instance already exists` response for a poisoned pending row.
    let retried = handle_start_instance(&state, request())
        .await
        .expect("retry should complete normally after the injector is removed");
    assert!(
        retried.is_accepted(),
        "retry failed: {:?}",
        retried.rejection
    );
    assert!(!retried.deduplicated);
    assert_eq!(retried.instance_id, instance_id);
    assert_eq!(
        InstanceRepository::new(pool.clone())
            .image_binding(&instance_id)
            .await
            .expect("failed to inspect retry image association")
            .map(|binding| binding.image_id),
        Some(image_id.clone()),
        "the successful retry must create the immutable image association"
    );

    cleanup(&pool, Some(&instance_id), Some(&image_id)).await;
}

#[tokio::test]
async fn test_start_instance_rejects_same_id_for_different_image() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let state = create_test_state(pool.clone(), temp_dir.path().to_path_buf());
    let first_image_id = Uuid::new_v4().to_string();
    let second_image_id = Uuid::new_v4().to_string();
    for image_id in [&first_image_id, &second_image_id] {
        sqlx::query(
            r#"
            INSERT INTO images (image_id, tenant_id, name, description, binary_digest)
            VALUES ($1, 'test-tenant', $2, 'desc', $3)
            "#,
        )
        .bind(image_id)
        .bind(format!("test-image-conflict-{image_id}"))
        .bind(test_artifact_digest())
        .execute(&pool)
        .await
        .unwrap();
    }

    let instance_id = format!("image-conflict-{}", Uuid::new_v4());
    let start = |image_id: String| StartInstanceRequest {
        run_label: None,
        parent: None,
        image_id,
        tenant_id: "test-tenant".to_string(),
        instance_id: Some(instance_id.clone()),
        input: None,
        timeout_seconds: None,
        max_lifetime_seconds: None,
        env: std::collections::HashMap::new(),
        permissions: None,
    };

    let first = handle_start_instance(&state, start(first_image_id.clone()))
        .await
        .unwrap();
    assert!(first.is_accepted());

    let conflict = handle_start_instance(&state, start(second_image_id.clone()))
        .await
        .unwrap();
    assert!(!conflict.is_accepted());
    assert!(!conflict.deduplicated);
    assert!(matches!(
        conflict.rejection,
        Some(StartRejection::InstanceAlreadyExists { .. })
    ));

    cleanup(&pool, Some(&instance_id), Some(&first_image_id)).await;
    cleanup(&pool, None, Some(&second_image_id)).await;
}

#[tokio::test]
async fn test_start_instance_empty_image_id() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let state = create_test_state(pool, temp_dir.path().to_path_buf());

    let request = StartInstanceRequest {
        run_label: None,
        parent: None,
        image_id: "".to_string(),
        tenant_id: "test-tenant".to_string(),
        instance_id: None,
        input: None,
        timeout_seconds: None,
        max_lifetime_seconds: None,
        env: std::collections::HashMap::new(),
        permissions: None,
    };

    let response = handle_start_instance(&state, request).await.unwrap();

    assert!(!response.is_accepted());
    assert!(matches!(
        response.rejection,
        Some(StartRejection::InvalidRequest(_))
    ));
}

#[tokio::test]
async fn test_start_instance_image_not_found() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let state = create_test_state(pool, temp_dir.path().to_path_buf());

    let request = StartInstanceRequest {
        run_label: None,
        parent: None,
        image_id: "nonexistent-image-id".to_string(),
        tenant_id: "test-tenant".to_string(),
        instance_id: None,
        input: None,
        timeout_seconds: None,
        max_lifetime_seconds: None,
        env: std::collections::HashMap::new(),
        permissions: None,
    };

    let response = handle_start_instance(&state, request).await.unwrap();

    assert!(!response.is_accepted());
    assert!(matches!(
        response.rejection,
        Some(StartRejection::ImageNotFound { .. })
    ));
}

/// A database failure looking up the image must not be reported as a missing
/// image. The server reacts to `ImageNotFound` by deleting the workflow's
/// compilation record and forcing a rebuild, so misreading a transient
/// database error as one discards a compilation that was never at fault.
///
/// This was reachable before the rejection was typed: the caller recovered the
/// category by testing the message for "not found", and a Postgres error
/// mentioning a missing relation matched.
#[tokio::test]
async fn a_database_failure_is_not_reported_as_a_missing_image() {
    skip_if_no_db!();

    // A pool pointed at a port nothing listens on: every query fails, which is
    // the closest stand-in for the transient database trouble at issue.
    let unreachable = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(250))
        .connect_lazy("postgresql://127.0.0.1:1/unreachable")
        .expect("a lazy pool never connects up front");

    let temp_dir = tempfile::TempDir::new().unwrap();
    let state = create_test_state(unreachable, temp_dir.path().to_path_buf());

    let request = StartInstanceRequest {
        run_label: None,
        parent: None,
        image_id: "some-image-id".to_string(),
        tenant_id: "test-tenant".to_string(),
        instance_id: None,
        input: None,
        timeout_seconds: None,
        max_lifetime_seconds: None,
        env: std::collections::HashMap::new(),
        permissions: None,
    };

    let response = handle_start_instance(&state, request).await.unwrap();

    assert!(!response.is_accepted());
    assert!(
        matches!(response.rejection, Some(StartRejection::Internal(_))),
        "a database failure must be Internal, not an image refusal: {:?}",
        response.rejection
    );
}

// ============================================================================
// Stop Instance Tests
// ============================================================================

#[tokio::test]
async fn test_stop_instance_not_found() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let state = create_test_state(pool, temp_dir.path().to_path_buf());

    let request = StopInstanceRequest {
        instance_id: "nonexistent-instance".to_string(),
        reason: "test".to_string(),
        grace_period_seconds: 10,
    };

    let response = handle_stop_instance(&state, request).await.unwrap();

    assert!(!response.success);
    assert!(response.error.as_ref().unwrap().contains("not found"));
}

/// A live runner and persisted handle, without an image/dispatcher fixture: this
/// isolates Stop's signal, grace, and publication contract.
async fn running_stop_fixture(
    pool: &PgPool,
    data_dir: PathBuf,
) -> (EnvironmentHandlerState, Arc<MockRunner>, RunnerHandle) {
    let runner = Arc::new(MockRunner::never_completing());
    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));
    let instance_id = Uuid::new_v4().to_string();
    persistence
        .register_instance(&instance_id, "test-tenant")
        .await
        .unwrap();
    persistence
        .update_instance_status(&instance_id, CoreInstanceStatus::Running, Some(Utc::now()))
        .await
        .unwrap();
    let handle = runner
        .try_launch_detached(&LaunchOptions {
            launch_id: format!("launch-{instance_id}"),
            instance_id: instance_id.clone(),
            tenant_id: "test-tenant".into(),
            workflow_digest: runtara_environment::artifacts::Digest::of(b"workflow"),
            preparation_attempt: None,
            preparation_deadline: None,
            input: serde_json::json!({}),
            timeout: Duration::from_secs(300),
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
    ContainerRegistry::new(pool.clone())
        .register(&ContainerInfo {
            container_id: handle.handle_id.clone(),
            launch_id: handle.launch_id.clone(),
            instance_id,
            tenant_id: handle.tenant_id.clone(),
            binary_path: test_artifact_path(),
            started_at: handle.started_at,
            timeout_seconds: Some(300),
        })
        .await
        .unwrap();
    (
        EnvironmentHandlerState::new(pool.clone(), persistence, runner.clone(), data_dir)
            .with_artifacts(test_artifacts()),
        runner,
        handle,
    )
}

fn stop_request(handle: &RunnerHandle, grace_period_seconds: u64) -> StopInstanceRequest {
    StopInstanceRequest {
        instance_id: handle.instance_id.clone(),
        reason: "user clicked Cancel".into(),
        grace_period_seconds,
    }
}

/// Retire the run exactly after Stop has observed it running and looked up its
/// handle. This exercises the race without relying on database/scheduler timing.
struct RetiresDuringAbort {
    inner: Arc<MockRunner>,
    persistence: Arc<dyn Persistence>,
    status: CoreInstanceStatus,
}

#[async_trait::async_trait]
impl Runner for RetiresDuringAbort {
    fn runner_type(&self) -> &'static str {
        "retiring-test"
    }
    async fn try_launch_detached(
        &self,
        options: &LaunchOptions,
    ) -> runtara_environment::runner::Result<RunnerHandle> {
        self.inner.try_launch_detached(options).await
    }
    async fn is_running(&self, handle: &RunnerHandle) -> bool {
        self.inner.is_running(handle).await
    }
    async fn stop(&self, handle: &RunnerHandle) -> runtara_environment::runner::Result<()> {
        self.inner.stop(handle).await
    }
    async fn schedule_abort(
        &self,
        handle: &RunnerHandle,
        _: tokio::time::Instant,
    ) -> runtara_environment::runner::Result<bool> {
        self.persistence
            .complete_instance(
                CompleteInstanceParams::new(&handle.instance_id, self.status).if_running(),
            )
            .await
            .unwrap();
        self.inner.stop(handle).await?;
        Ok(false)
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

#[tokio::test]
async fn test_stop_instance_resolves_completion_and_parking_during_grace_arming() {
    let _db = get_test_db().await;
    let pool = _db.pool.clone();
    let dir = tempfile::tempdir().unwrap();
    for status in [
        CoreInstanceStatus::Completed,
        CoreInstanceStatus::Failed,
        CoreInstanceStatus::Suspended,
    ] {
        let (mut state, runner, handle) = running_stop_fixture(&pool, dir.path().into()).await;
        state.runner = Arc::new(RetiresDuringAbort {
            inner: runner,
            persistence: state.persistence.clone(),
            status,
        });
        let response = handle_stop_instance(&state, stop_request(&handle, 60))
            .await
            .unwrap();
        assert!(response.success, "{:?}", response.error);
        let expected = if status == CoreInstanceStatus::Suspended {
            CoreInstanceStatus::Cancelled
        } else {
            status
        };
        assert_eq!(
            state
                .persistence
                .get_instance_meta(&handle.instance_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            expected
        );
        cleanup(&pool, Some(&handle.instance_id), None).await;
    }
}

#[tokio::test]
async fn test_stop_instance_cancels_queued_launch_without_starting_a_guest() {
    let _db = get_test_db().await;
    let pool = _db.pool.clone();
    let dir = tempfile::tempdir().unwrap();
    let runner = Arc::new(MockRunner::never_completing());
    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));
    let state =
        EnvironmentHandlerState::new(pool.clone(), persistence, runner.clone(), dir.path().into())
            .with_artifacts(test_artifacts());
    let image = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO images (image_id, tenant_id, name, binary_digest) VALUES ($1, 'test-tenant', $1, $2)")
        .bind(&image).bind(test_artifact_digest()).execute(&pool).await.unwrap();
    let started = handle_start_instance(
        &state,
        StartInstanceRequest {
            run_label: None,
            parent: None,
            image_id: image.clone(),
            tenant_id: "test-tenant".into(),
            instance_id: None,
            input: Some(serde_json::json!({})),
            timeout_seconds: Some(30),
            max_lifetime_seconds: None,
            env: Default::default(),
            permissions: None,
        },
    )
    .await
    .unwrap();
    assert!(started.is_accepted(), "{:?}", started.rejection);
    assert_eq!(
        active_launch(&pool, &started.instance_id).await.state,
        LaunchState::Queued
    );
    let response = handle_stop_instance(
        &state,
        StopInstanceRequest {
            instance_id: started.instance_id.clone(),
            reason: "cancel before launch".into(),
            grace_period_seconds: 60,
        },
    )
    .await
    .unwrap();
    assert!(response.success, "{:?}", response.error);
    assert_eq!(runner.launch_count(), 0);
    assert_eq!(
        state
            .persistence
            .get_instance_meta(&started.instance_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        CoreInstanceStatus::Cancelled
    );
    assert!(
        LaunchRepository::new(pool.clone())
            .get_active_for_instance(&started.instance_id)
            .await
            .unwrap()
            .is_none()
    );
    cleanup(&pool, Some(&started.instance_id), Some(&image)).await;
}

#[tokio::test]
async fn test_stop_instance_signals_without_publishing_terminal_or_releasing_handle() {
    let _db = get_test_db().await;
    let pool = _db.pool.clone();
    let dir = tempfile::tempdir().unwrap();
    let (state, runner, handle) = running_stop_fixture(&pool, dir.path().into()).await;
    let response = tokio::time::timeout(
        Duration::from_secs(3),
        handle_stop_instance(&state, stop_request(&handle, 60)),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(response.success, "{:?}", response.error);
    assert!(runner.is_running(&handle).await);
    let meta = state
        .persistence
        .get_instance(&handle.instance_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(meta.status, CoreInstanceStatus::Running);
    assert!(meta.finished_at.is_none());
    let command = state
        .persistence
        .get_pending_signal(&handle.instance_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        command.signal_type,
        runtara_core::domain::SignalType::Cancel
    );
    assert!(command.acknowledged_at.is_none());
    assert!(
        ContainerRegistry::new(pool.clone())
            .get(&handle.instance_id)
            .await
            .unwrap()
            .is_some()
    );

    // A guest cleanup acknowledgement, not acceptance of the Stop request,
    // transitions Core. The live registry remains until actual execution exit.
    assert!(
        state
            .persistence
            .acknowledge_signal(
                &handle.instance_id,
                &command.command_id,
                command.signal_type
            )
            .await
            .unwrap()
    );
    assert_eq!(
        state
            .persistence
            .get_instance_meta(&handle.instance_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        CoreInstanceStatus::Cancelled
    );
    assert!(runner.is_running(&handle).await);
    runner
        .complete_instance(&handle.instance_id, serde_json::json!({}))
        .await;
    cleanup(&pool, Some(&handle.instance_id), None).await;
}

#[tokio::test]
async fn test_stop_instance_zero_grace_aborts_without_faking_guest_acknowledgement() {
    let _db = get_test_db().await;
    let pool = _db.pool.clone();
    let dir = tempfile::tempdir().unwrap();
    let (state, runner, handle) = running_stop_fixture(&pool, dir.path().into()).await;
    let response = handle_stop_instance(&state, stop_request(&handle, 0))
        .await
        .unwrap();
    assert!(response.success, "{:?}", response.error);
    tokio::time::timeout(
        Duration::from_secs(3),
        runner.wait_for_exit(&handle, Duration::from_millis(10)),
    )
    .await
    .unwrap();
    assert!(!runner.is_running(&handle).await);
    let command = state
        .persistence
        .get_pending_signal(&handle.instance_id)
        .await
        .unwrap()
        .unwrap();
    assert!(command.acknowledged_at.is_none());
    // MockRunner deliberately does not perform the real runner's post-exit
    // persistence. Stop must not invent that terminal publication itself.
    assert_eq!(
        state
            .persistence
            .get_instance_meta(&handle.instance_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        CoreInstanceStatus::Running
    );
    assert!(
        ContainerRegistry::new(pool.clone())
            .get(&handle.instance_id)
            .await
            .unwrap()
            .is_some()
    );
    cleanup(&pool, Some(&handle.instance_id), None).await;
}

#[tokio::test]
async fn test_stop_instance_stale_or_missing_handle_does_not_claim_grace_enforcement() {
    let _db = get_test_db().await;
    let pool = _db.pool.clone();
    let dir = tempfile::tempdir().unwrap();
    for registered in [true, false] {
        let (state, runner, handle) = running_stop_fixture(&pool, dir.path().into()).await;
        runner.stop(&handle).await.unwrap();
        if !registered {
            ContainerRegistry::new(pool.clone())
                .cleanup_handle(&handle.instance_id, &handle.launch_id, &handle.handle_id)
                .await
                .unwrap();
        }
        let response = handle_stop_instance(&state, stop_request(&handle, 60))
            .await
            .unwrap();
        assert!(!response.success);
        assert!(
            response
                .error
                .unwrap()
                .contains("does not own an active handle")
        );
        assert_eq!(
            state
                .persistence
                .get_instance_meta(&handle.instance_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            CoreInstanceStatus::Running
        );
        assert!(
            state
                .persistence
                .get_pending_signal(&handle.instance_id)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            ContainerRegistry::new(pool.clone())
                .get(&handle.instance_id)
                .await
                .unwrap()
                .is_some(),
            registered
        );
        cleanup(&pool, Some(&handle.instance_id), None).await;
    }
}

#[tokio::test]
async fn test_stop_instance_preserves_terminal_outcomes() {
    let _db = get_test_db().await;
    let pool = _db.pool.clone();
    let dir = tempfile::tempdir().unwrap();
    for status in [
        CoreInstanceStatus::Completed,
        CoreInstanceStatus::Failed,
        CoreInstanceStatus::Cancelled,
    ] {
        let (state, runner, handle) = running_stop_fixture(&pool, dir.path().into()).await;
        state
            .persistence
            .complete_instance(
                CompleteInstanceParams::new(&handle.instance_id, status)
                    .with_output(br#"{"preserved":true}"#)
                    .with_error("original"),
            )
            .await
            .unwrap();
        let before = state
            .persistence
            .get_instance(&handle.instance_id)
            .await
            .unwrap()
            .unwrap();
        let response = handle_stop_instance(&state, stop_request(&handle, 0))
            .await
            .unwrap();
        assert!(response.success);
        let after = state
            .persistence
            .get_instance(&handle.instance_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.status, status);
        assert_eq!(after.finished_at, before.finished_at);
        assert_eq!(after.output, before.output);
        assert_eq!(after.error, before.error);
        assert!(
            state
                .persistence
                .get_pending_signal(&handle.instance_id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(runner.is_running(&handle).await);
        runner.stop(&handle).await.unwrap();
        cleanup(&pool, Some(&handle.instance_id), None).await;
    }
}

#[tokio::test]
async fn test_stop_instance_overflow_is_rejected_before_signalling() {
    let _db = get_test_db().await;
    let pool = _db.pool.clone();
    let dir = tempfile::tempdir().unwrap();
    let (state, runner, handle) = running_stop_fixture(&pool, dir.path().into()).await;
    let response = handle_stop_instance(&state, stop_request(&handle, u64::MAX))
        .await
        .unwrap();
    assert!(!response.success);
    assert!(response.error.unwrap().contains("monotonic clock range"));
    assert!(
        state
            .persistence
            .get_pending_signal(&handle.instance_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(runner.is_running(&handle).await);
    runner.stop(&handle).await.unwrap();
    cleanup(&pool, Some(&handle.instance_id), None).await;
}

#[tokio::test]
async fn test_stop_instance_cancels_parked_execution_without_runner_handle() {
    let _db = get_test_db().await;
    let pool = _db.pool.clone();
    let dir = tempfile::tempdir().unwrap();
    let state = create_test_state(pool.clone(), dir.path().into());
    let id = Uuid::new_v4().to_string();
    state
        .persistence
        .register_instance(&id, "test-tenant")
        .await
        .unwrap();
    state
        .persistence
        .update_instance_status(&id, CoreInstanceStatus::Suspended, None)
        .await
        .unwrap();
    let response = handle_stop_instance(
        &state,
        StopInstanceRequest {
            instance_id: id.clone(),
            reason: "user".into(),
            grace_period_seconds: 60,
        },
    )
    .await
    .unwrap();
    assert!(response.success, "{:?}", response.error);
    assert_eq!(
        state
            .persistence
            .get_instance_meta(&id)
            .await
            .unwrap()
            .unwrap()
            .status,
        CoreInstanceStatus::Cancelled
    );
    cleanup(&pool, Some(&id), None).await;
}

// ============================================================================
// Pause Instance Tests (decision D4)
// ============================================================================

async fn registered(
    pool: &PgPool,
    status: CoreInstanceStatus,
) -> (Arc<PostgresPersistence>, String) {
    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));
    let id = Uuid::new_v4().to_string();
    persistence
        .register_instance(&id, "test-tenant")
        .await
        .unwrap();
    persistence
        .update_instance_status(&id, status, Some(Utc::now()))
        .await
        .unwrap();
    (persistence, id)
}

/// A run parked on a signal wait pauses at once: it stays suspended, loses
/// its wake, and no pending command waits for a checkpoint it would reach
/// only after the wait. A running run is asked; a paused run is unchanged; a
/// finished one is not pausable.
#[tokio::test]
async fn pausing_a_waiting_run_pauses_it_immediately() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (persistence, waiting) = registered(&pool, CoreInstanceStatus::Suspended).await;
    sqlx::query("UPDATE instances SET termination_reason = 'waiting_signal', sleep_until = NOW() + INTERVAL '1 hour', wake_reason = 'timer' WHERE instance_id = $1")
        .bind(&waiting).execute(&pool).await.unwrap();
    let state = EnvironmentHandlerState::new(
        pool.clone(),
        persistence.clone(),
        Arc::new(MockRunner::new()),
        temp_dir.path().to_path_buf(),
    )
    .with_artifacts(test_artifacts());

    assert_eq!(
        handle_pause_instance(&state, &waiting).await.unwrap(),
        PauseInstanceOutcome::Applied
    );
    let instance = persistence.get_instance(&waiting).await.unwrap().unwrap();
    assert_eq!(instance.status, CoreInstanceStatus::Suspended);
    assert!(instance.sleep_until.is_none() && instance.wake_reason.is_none());
    assert!(instance.termination_reason.is_none());
    assert!(
        persistence
            .get_pending_signal(&waiting)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        handle_pause_instance(&state, &waiting).await.unwrap(),
        PauseInstanceOutcome::Unchanged
    );

    let (_, running) = registered(&pool, CoreInstanceStatus::Running).await;
    assert_eq!(
        handle_pause_instance(&state, &running).await.unwrap(),
        PauseInstanceOutcome::Requested
    );
    assert!(
        persistence
            .get_pending_signal(&running)
            .await
            .unwrap()
            .is_some()
    );

    let (_, done) = registered(&pool, CoreInstanceStatus::Running).await;
    persistence
        .complete_instance(CompleteInstanceParams::new(
            &done,
            CoreInstanceStatus::Completed,
        ))
        .await
        .unwrap();
    assert_eq!(
        handle_pause_instance(&state, &done).await.unwrap(),
        PauseInstanceOutcome::NotPausable {
            status: "completed".into()
        }
    );
    assert_eq!(
        handle_pause_instance(&state, "no-such-run").await.unwrap(),
        PauseInstanceOutcome::InstanceNotFound
    );
    for id in [&waiting, &running, &done] {
        cleanup(&pool, Some(id), None).await;
    }
}

/// Control `resume` (`require_paused`) relaunches only an explicitly paused
/// run: a run parked on a timer or signal is never woken early by it.
#[tokio::test]
async fn a_paused_only_resume_refuses_a_waiting_run() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();
    let temp_dir = tempfile::TempDir::new().unwrap();
    let state = create_test_state(pool.clone(), temp_dir.path().to_path_buf());
    let image_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO images (image_id, tenant_id, name, description, binary_digest) VALUES ($1, 'test-tenant', $2, 'desc', $3)",
    )
    .bind(&image_id)
    .bind(format!("test-image-{image_id}"))
    .bind(test_artifact_digest())
    .execute(&pool)
    .await
    .unwrap();
    let instance_id = Uuid::new_v4().to_string();
    create_test_instance(&pool, &instance_id, "test-tenant", &image_id).await;
    update_test_instance_status(&pool, &instance_id, "suspended", None).await;
    sqlx::query("UPDATE instances SET termination_reason = 'waiting_signal', sleep_until = NOW() + INTERVAL '1 hour', wake_reason = 'timer' WHERE instance_id = $1")
        .bind(&instance_id).execute(&pool).await.unwrap();

    let refused = handle_resume_instance(
        &state,
        ResumeInstanceRequest {
            instance_id: instance_id.clone(),
            require_paused: true,
        },
    )
    .await
    .unwrap();
    assert!(!refused.success);
    assert_eq!(refused.rejection, Some(ResumeRejection::NotPaused));
    assert!(
        LaunchRepository::new(pool.clone())
            .get_active_for_instance(&instance_id)
            .await
            .unwrap()
            .is_none(),
        "nothing was queued"
    );

    assert_eq!(
        handle_pause_instance(&state, &instance_id).await.unwrap(),
        PauseInstanceOutcome::Applied
    );
    let resumed = handle_resume_instance(
        &state,
        ResumeInstanceRequest {
            instance_id: instance_id.clone(),
            require_paused: true,
        },
    )
    .await
    .unwrap();
    assert!(resumed.success, "{:?}", resumed.error);
    assert_eq!(
        active_launch(&pool, &instance_id).await.kind,
        LaunchKind::Resume
    );
    cleanup(&pool, Some(&instance_id), Some(&image_id)).await;
}

// ============================================================================
// Resume Instance Tests
// ============================================================================

#[tokio::test]
async fn test_resume_instance_not_found() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let state = create_test_state(pool, temp_dir.path().to_path_buf());

    let request = ResumeInstanceRequest {
        instance_id: "nonexistent-instance".to_string(),
        require_paused: false,
    };

    let response = handle_resume_instance(&state, request).await.unwrap();

    assert!(!response.success);
    assert!(response.error.as_ref().unwrap().contains("not found"));
}

#[tokio::test]
async fn test_resume_instance_wrong_status() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let state = create_test_state(pool.clone(), temp_dir.path().to_path_buf());

    let instance_id = Uuid::new_v4().to_string();
    let image_id = Uuid::new_v4().to_string();

    // Create image and instance in "running" state
    let image_name = format!("test-image-{}", image_id);
    sqlx::query(
        r#"
        INSERT INTO images (image_id, tenant_id, name, description, binary_digest)
        VALUES ($1, 'test-tenant', $2, 'desc', $3)
        "#,
    )
    .bind(&image_id)
    .bind(&image_name)
    .bind(test_artifact_digest())
    .execute(&pool)
    .await
    .unwrap();

    create_test_instance(&pool, &instance_id, "test-tenant", &image_id).await;
    update_test_instance_status(&pool, &instance_id, "running", None).await;

    let request = ResumeInstanceRequest {
        instance_id: instance_id.clone(),
        require_paused: false,
    };

    let response = handle_resume_instance(&state, request).await.unwrap();

    assert!(!response.success);
    assert!(
        response
            .error
            .as_ref()
            .unwrap()
            .contains("must be suspended")
    );

    cleanup(&pool, Some(&instance_id), Some(&image_id)).await;
}

#[tokio::test]
async fn test_resume_instance_without_checkpoint_replays_from_start() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let state = create_test_state(pool.clone(), temp_dir.path().to_path_buf());

    let instance_id = Uuid::new_v4().to_string();
    let image_id = Uuid::new_v4().to_string();

    // Create image and instance in "suspended" state but without checkpoint
    let image_name = format!("test-image-{}", image_id);
    sqlx::query(
        r#"
        INSERT INTO images (image_id, tenant_id, name, description, binary_digest)
        VALUES ($1, 'test-tenant', $2, 'desc', $3)
        "#,
    )
    .bind(&image_id)
    .bind(&image_name)
    .bind(test_artifact_digest())
    .execute(&pool)
    .await
    .unwrap();

    create_test_instance(&pool, &instance_id, "test-tenant", &image_id).await;
    update_test_instance_status(&pool, &instance_id, "suspended", None).await;

    let request = ResumeInstanceRequest {
        instance_id: instance_id.clone(),
        require_paused: false,
    };

    let response = handle_resume_instance(&state, request).await.unwrap();

    assert!(response.success, "resume should replay from start");
    assert!(response.error.is_none());

    cleanup(&pool, Some(&instance_id), Some(&image_id)).await;
}

#[tokio::test]
async fn test_resume_instance_success() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let state = create_test_state(pool.clone(), temp_dir.path().to_path_buf());

    let instance_id = Uuid::new_v4().to_string();
    let image_id = Uuid::new_v4().to_string();

    // Create image and instance in proper suspended state with checkpoint
    let image_name = format!("test-image-{}", image_id);
    sqlx::query(
        r#"
        INSERT INTO images (image_id, tenant_id, name, description, binary_digest)
        VALUES ($1, 'test-tenant', $2, 'desc', $3)
        "#,
    )
    .bind(&image_id)
    .bind(&image_name)
    .bind(test_artifact_digest())
    .execute(&pool)
    .await
    .unwrap();

    create_test_instance(&pool, &instance_id, "test-tenant", &image_id).await;
    update_test_instance_status(&pool, &instance_id, "suspended", Some("checkpoint-123")).await;

    // Core parked before the previous runner retired its launch row. Resume
    // must not accept that running generation as its idempotent winner.
    let old_launch = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO instance_launches (launch_id, instance_id, tenant_id, image_id, kind, state, deadline_at) VALUES ($1, $2, 'test-tenant', $3, 'start', 'running', NOW() + INTERVAL '1 minute')")
        .bind(&old_launch).bind(&instance_id).bind(&image_id).execute(&pool).await.unwrap();
    sqlx::query("UPDATE instances SET sleep_until = NOW() + INTERVAL '1 hour', wake_reason = 'timer' WHERE instance_id = $1")
        .bind(&instance_id).execute(&pool).await.unwrap();

    let request = ResumeInstanceRequest {
        instance_id: instance_id.clone(),
        require_paused: false,
    };

    let response = handle_resume_instance(&state, request).await.unwrap();

    assert!(response.success, "Error: {:?}", response.error);

    // The dispatcher, not the request path, promotes the instance to running.
    let instance = InstanceRepository::new(pool.clone())
        .detail(&instance_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(instance.status, CoreInstanceStatus::Suspended);
    assert_eq!(
        active_launch(&pool, &instance_id).await.kind,
        LaunchKind::Resume
    );
    let reason: Option<String> =
        sqlx::query_scalar("SELECT wake_reason FROM instances WHERE instance_id = $1")
            .bind(&instance_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(reason.as_deref(), Some("manual_resume"));
    let pending: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pending_signals WHERE instance_id = $1 AND acknowledged_at IS NULL",
    )
    .bind(&instance_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        pending, 0,
        "explicit resume must not enqueue a guest command"
    );

    let old_state: String =
        sqlx::query_scalar("SELECT state FROM instance_launches WHERE launch_id = $1")
            .bind(&old_launch)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(old_state, "suspended");
    let timer_cleared: bool =
        sqlx::query_scalar("SELECT sleep_until IS NULL FROM instances WHERE instance_id = $1")
            .bind(&instance_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(timer_cleared);

    cleanup(&pool, Some(&instance_id), Some(&image_id)).await;
}

// ============================================================================
// Response Type Tests
// ============================================================================

// ============================================================================
// Multi-Tenant Isolation Tests (Issue #1)
// ============================================================================

/// Test that a tenant cannot start an instance using another tenant's image.
/// This is a critical security test for multi-tenant isolation.
#[tokio::test]
async fn test_start_instance_tenant_isolation() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let state = create_test_state(pool.clone(), temp_dir.path().to_path_buf());

    // Register an image owned by tenant-A
    let image_id = Uuid::new_v4().to_string();
    let image_name = format!("tenant-a-image-{}", image_id);
    sqlx::query(
        r#"
        INSERT INTO images (image_id, tenant_id, name, description, binary_digest)
        VALUES ($1, 'tenant-A', $2, 'Owned by tenant A', $3)
        "#,
    )
    .bind(&image_id)
    .bind(&image_name)
    .bind(test_artifact_digest())
    .execute(&pool)
    .await
    .unwrap();

    // Attempt to start an instance as tenant-B using tenant-A's image
    let request = StartInstanceRequest {
        run_label: None,
        parent: None,
        image_id: image_id.clone(),
        tenant_id: "tenant-B".to_string(), // Different tenant!
        instance_id: None,
        input: None,
        timeout_seconds: None,
        max_lifetime_seconds: None,
        env: std::collections::HashMap::new(),
        permissions: None,
    };

    let response = handle_start_instance(&state, request).await.unwrap();

    // Should fail - tenant-B should not be able to use tenant-A's image
    assert!(
        !response.is_accepted(),
        "Tenant isolation breach: tenant-B should not be able to use tenant-A's image"
    );
    assert!(
        matches!(
            response.rejection,
            Some(StartRejection::ImageNotFound { .. })
        ),
        "A foreign tenant's image must be refused as simply absent, so the \
         refusal cannot confirm that the image exists"
    );

    cleanup(&pool, None, Some(&image_id)).await;
}

/// Test that a tenant CAN start an instance using their own image.
#[tokio::test]
async fn test_start_instance_same_tenant_allowed() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let state = create_test_state(pool.clone(), temp_dir.path().to_path_buf());

    // Register an image owned by tenant-A
    let image_id = Uuid::new_v4().to_string();
    let image_name = format!("tenant-a-image-{}", image_id);
    sqlx::query(
        r#"
        INSERT INTO images (image_id, tenant_id, name, description, binary_digest)
        VALUES ($1, 'tenant-A', $2, 'Owned by tenant A', $3)
        "#,
    )
    .bind(&image_id)
    .bind(&image_name)
    .bind(test_artifact_digest())
    .execute(&pool)
    .await
    .unwrap();

    // Start an instance as tenant-A using tenant-A's image
    let request = StartInstanceRequest {
        run_label: None,
        parent: None,
        image_id: image_id.clone(),
        tenant_id: "tenant-A".to_string(), // Same tenant
        instance_id: None,
        input: None,
        timeout_seconds: None,
        max_lifetime_seconds: None,
        env: std::collections::HashMap::new(),
        permissions: None,
    };

    let response = handle_start_instance(&state, request).await.unwrap();

    // Should succeed
    assert!(response.is_accepted(), "Error: {:?}", response.rejection);
    assert!(!response.instance_id.is_empty());

    cleanup(&pool, Some(&response.instance_id), Some(&image_id)).await;
}

// ============================================================================
// Agent Testing Handler Tests
// ============================================================================

// ============================================================================
// Environment Variable Persistence Tests
// ============================================================================

/// Test that env vars passed to start_instance are stored in the database
#[tokio::test]
async fn test_start_instance_stores_env() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let state = create_test_state(pool.clone(), temp_dir.path().to_path_buf());

    // Register an image
    let image_id = Uuid::new_v4().to_string();
    let image_name = format!("test-image-env-{}", image_id);
    sqlx::query(
        r#"
        INSERT INTO images (image_id, tenant_id, name, description, binary_digest)
        VALUES ($1, 'test-tenant', $2, 'desc', $3)
        "#,
    )
    .bind(&image_id)
    .bind(&image_name)
    .bind(test_artifact_digest())
    .execute(&pool)
    .await
    .unwrap();

    // Create env vars
    let mut env = std::collections::HashMap::new();
    env.insert("API_URL".to_string(), "https://api.example.com".to_string());
    env.insert("SECRET_KEY".to_string(), "my-secret".to_string());

    let request = StartInstanceRequest {
        run_label: None,
        parent: None,
        image_id: image_id.clone(),
        tenant_id: "test-tenant".to_string(),
        instance_id: None,
        input: None,
        timeout_seconds: None,
        max_lifetime_seconds: None,
        env,
        permissions: None,
    };

    let response = handle_start_instance(&state, request).await.unwrap();
    assert!(response.is_accepted(), "Error: {:?}", response.rejection);

    // Verify env vars were stored in the database
    let result = InstanceRepository::new(pool.clone())
        .image_binding(&response.instance_id)
        .await
        .expect("Failed to get instance env");

    let binding = result.expect("Instance not found");
    let (retrieved_image_id, retrieved_env) = (binding.image_id, binding.env);
    assert_eq!(retrieved_image_id, image_id);
    assert_eq!(retrieved_env.len(), 2);
    assert_eq!(
        retrieved_env.get("API_URL").unwrap(),
        "https://api.example.com"
    );
    assert_eq!(retrieved_env.get("SECRET_KEY").unwrap(), "my-secret");

    cleanup(&pool, Some(&response.instance_id), Some(&image_id)).await;
}

/// Test that empty env is handled correctly
#[tokio::test]
async fn test_start_instance_empty_env() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let state = create_test_state(pool.clone(), temp_dir.path().to_path_buf());

    // Register an image
    let image_id = Uuid::new_v4().to_string();
    let image_name = format!("test-image-no-env-{}", image_id);
    sqlx::query(
        r#"
        INSERT INTO images (image_id, tenant_id, name, description, binary_digest)
        VALUES ($1, 'test-tenant', $2, 'desc', $3)
        "#,
    )
    .bind(&image_id)
    .bind(&image_name)
    .bind(test_artifact_digest())
    .execute(&pool)
    .await
    .unwrap();

    let request = StartInstanceRequest {
        run_label: None,
        parent: None,
        image_id: image_id.clone(),
        tenant_id: "test-tenant".to_string(),
        instance_id: None,
        input: None,
        timeout_seconds: None,
        max_lifetime_seconds: None,
        env: std::collections::HashMap::new(), // Empty env
        permissions: None,
    };

    let response = handle_start_instance(&state, request).await.unwrap();
    assert!(response.is_accepted(), "Error: {:?}", response.rejection);

    // Verify empty env is stored correctly (should return empty HashMap)
    let result = InstanceRepository::new(pool.clone())
        .image_binding(&response.instance_id)
        .await
        .expect("Failed to get instance env");

    let retrieved_env = result.expect("Instance not found").env;
    assert!(
        retrieved_env.is_empty(),
        "Expected empty env, got {:?}",
        retrieved_env
    );

    cleanup(&pool, Some(&response.instance_id), Some(&image_id)).await;
}

// ============================================================================
// spawn_container_monitor Timeout Tests
// ============================================================================

async fn register_monitor_handle(pool: &PgPool, handle: &RunnerHandle) {
    ContainerRegistry::new(pool.clone())
        .register(&ContainerInfo {
            container_id: handle.handle_id.clone(),
            launch_id: handle.launch_id.clone(),
            instance_id: handle.instance_id.clone(),
            tenant_id: handle.tenant_id.clone(),
            binary_path: "/test/workflow.wasm".into(),
            started_at: handle.started_at,
            timeout_seconds: None,
        })
        .await
        .unwrap();
}

/// Test that spawn_container_monitor enforces execution timeout.
///
/// This test verifies that:
/// 1. When timeout is exceeded, the container is stopped
/// 2. Instance status is updated to "failed"
/// 3. Error message indicates timeout
#[tokio::test]
async fn test_spawn_container_monitor_timeout_enforcement() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let instance_id = Uuid::new_v4().to_string();
    let tenant_id = "test-tenant-timeout";

    // Create a runner that never completes on its own
    let runner = Arc::new(MockRunner::never_completing());
    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));

    // Register the instance first
    persistence
        .register_instance(&instance_id, tenant_id)
        .await
        .expect("Failed to register instance");

    // Update status to running (required for complete_instance_if_running to work)
    persistence
        .update_instance_status(&instance_id, CoreInstanceStatus::Running, Some(Utc::now()))
        .await
        .expect("Failed to update instance status");

    // Monitor the physical handle the runner actually accepted. A fabricated
    // handle sharing only the durable launch ID must not control this run.
    let handle = runner
        .try_launch_detached(&LaunchOptions {
            launch_id: format!("launch-{instance_id}"),
            instance_id: instance_id.clone(),
            tenant_id: tenant_id.to_string(),
            workflow_digest: runtara_environment::artifacts::Digest::of(b"workflow"),
            preparation_attempt: None,
            preparation_deadline: None,
            input: serde_json::json!({}),
            timeout: Duration::from_millis(100),
            checkpoint_id: None,
            env: std::collections::HashMap::new(),
            prepersisted_input: None,
            launch_kind: runtara_environment::launch_queue::LaunchKind::Start,
            start_gate: None,
            memory_limit_bytes: None,
            permissions: None,
        })
        .await
        .expect("Failed to launch detached");

    // Verify runner shows as running
    assert!(
        runner.is_running(&handle).await,
        "Runner should be running initially"
    );

    // Spawn the monitor with a very short timeout (100ms)
    register_monitor_handle(&pool, &handle).await;
    spawn_container_monitor(
        pool.clone(),
        runner.clone(),
        handle.clone(),
        persistence.clone(),
        Duration::from_millis(100),
        DrainController::new(),
        LaunchLifecycleObservers::default(),
        None,
        None,
    );

    // Poll for the terminal status instead of sleeping a fixed budget. The
    // monitor waits 50ms before it starts watching and only then arms the
    // 100ms timeout, so nothing can land before ~150ms; it then stops the
    // runner and writes the status. A fixed sleep has to cover the DB
    // round-trip too, and on a loaded runner it does not, which read as
    // status "running" and failed the assert. Locally this settles in well
    // under 300ms; give CI runners 5s of headroom.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut timed_out_instance = None;
    while std::time::Instant::now() < deadline {
        let current = persistence
            .get_instance(&instance_id)
            .await
            .expect("Failed to get instance")
            .expect("Instance not found");
        if current.status == CoreInstanceStatus::Failed {
            timed_out_instance = Some(current);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // The monitor stops the runner *before* writing the status, so observing
    // the terminal status means the stop has already happened.
    let runner_stopped = !runner.is_running(&handle).await;

    // Clean up before asserting so a failure does not leak the row.
    cleanup(&pool, Some(&instance_id), None).await;

    let instance = timed_out_instance
        .expect("Instance status never became 'failed' within 5s of the 100ms execution timeout");
    assert!(runner_stopped, "Runner should be stopped after timeout");
    assert!(
        instance
            .error
            .as_ref()
            .is_some_and(|e| e.contains("timed out")),
        "Error should mention timeout, got: {:?}",
        instance.error
    );
}

/// Test that spawn_container_monitor does NOT timeout when container completes quickly.
///
/// This test verifies that:
/// 1. When container completes before timeout, no timeout error occurs
/// 2. Instance can complete successfully
#[tokio::test]
async fn test_spawn_container_monitor_no_timeout_on_quick_completion() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let instance_id = Uuid::new_v4().to_string();
    let tenant_id = "test-tenant-no-timeout";

    // Create a runner that completes quickly (default 10ms)
    let runner = Arc::new(MockRunner::new());
    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));

    // Register the instance first
    persistence
        .register_instance(&instance_id, tenant_id)
        .await
        .expect("Failed to register instance");

    // Update status to running
    persistence
        .update_instance_status(&instance_id, CoreInstanceStatus::Running, Some(Utc::now()))
        .await
        .expect("Failed to update instance status");

    // Launch detached (this will auto-complete in 10ms)
    let handle = runner
        .try_launch_detached(&LaunchOptions {
            launch_id: format!("launch-{instance_id}"),
            instance_id: instance_id.clone(),
            tenant_id: tenant_id.to_string(),
            workflow_digest: runtara_environment::artifacts::Digest::of(b"workflow"),
            preparation_attempt: None,
            preparation_deadline: None,
            input: serde_json::json!({}),
            timeout: Duration::from_secs(10), // Long timeout
            checkpoint_id: None,
            env: std::collections::HashMap::new(),
            prepersisted_input: None,
            launch_kind: runtara_environment::launch_queue::LaunchKind::Start,
            start_gate: None,
            memory_limit_bytes: None,
            permissions: None,
        })
        .await
        .expect("Failed to launch detached");

    // Spawn the monitor with a long timeout (10 seconds - should never trigger)
    register_monitor_handle(&pool, &handle).await;
    spawn_container_monitor(
        pool.clone(),
        runner.clone(),
        handle.clone(),
        persistence.clone(),
        Duration::from_secs(10),
        DrainController::new(),
        LaunchLifecycleObservers::default(),
        None,
        None,
    );

    // Wait for the container to complete (10ms delay + buffer)
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Verify the runner is no longer running (completed naturally)
    assert!(
        !runner.is_running(&handle).await,
        "Runner should have completed"
    );

    // Verify instance status was NOT set to failed due to timeout
    // Note: The monitor doesn't set status to "completed" - that's done by the SDK via Core.
    // It only processes output. So we check that status is NOT "failed" with timeout error.
    let instance = persistence
        .get_instance(&instance_id)
        .await
        .expect("Failed to get instance")
        .expect("Instance not found");

    // The status might still be "running" since we didn't simulate SDK completion,
    // but it should NOT be "failed" with timeout error
    if instance.status == CoreInstanceStatus::Failed {
        assert!(
            !instance
                .error
                .as_ref()
                .is_some_and(|e| e.contains("timed out")),
            "Should not have timeout error on quick completion"
        );
    }

    // Cleanup
    cleanup(&pool, Some(&instance_id), None).await;
}

/// Test that spawn_container_monitor timeout respects race conditions.
///
/// This verifies the race condition handling via complete_instance_if_running:
/// if another process (like Core) already marked the instance as completed,
/// the timeout handler should not overwrite it.
#[tokio::test]
async fn test_spawn_container_monitor_timeout_race_condition() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();

    let instance_id = Uuid::new_v4().to_string();
    let tenant_id = "test-tenant-race";

    // Create a runner that never completes
    let runner = Arc::new(MockRunner::never_completing());
    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));

    // Register the instance
    persistence
        .register_instance(&instance_id, tenant_id)
        .await
        .expect("Failed to register instance");

    // Start with running status
    persistence
        .update_instance_status(&instance_id, CoreInstanceStatus::Running, Some(Utc::now()))
        .await
        .expect("Failed to update instance status");

    let handle = runner
        .try_launch_detached(&LaunchOptions {
            launch_id: format!("launch-{instance_id}"),
            instance_id: instance_id.clone(),
            tenant_id: tenant_id.to_string(),
            workflow_digest: runtara_environment::artifacts::Digest::of(b"workflow"),
            preparation_attempt: None,
            preparation_deadline: None,
            input: serde_json::json!({}),
            timeout: Duration::from_millis(200),
            checkpoint_id: None,
            env: std::collections::HashMap::new(),
            prepersisted_input: None,
            launch_kind: runtara_environment::launch_queue::LaunchKind::Start,
            start_gate: None,
            memory_limit_bytes: None,
            permissions: None,
        })
        .await
        .expect("Failed to launch detached");

    // Spawn the monitor with a 200ms timeout
    register_monitor_handle(&pool, &handle).await;
    spawn_container_monitor(
        pool.clone(),
        runner.clone(),
        handle.clone(),
        persistence.clone(),
        Duration::from_millis(200),
        DrainController::new(),
        LaunchLifecycleObservers::default(),
        None,
        None,
    );

    // Simulate Core marking instance as "completed" BEFORE timeout fires
    tokio::time::sleep(Duration::from_millis(50)).await;
    persistence
        .complete_instance(
            CompleteInstanceParams::new(&instance_id, CoreInstanceStatus::Completed)
                .with_output(b"success"),
        )
        .await
        .expect("Failed to complete instance");

    // Wait for the timeout to fire
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Verify the instance status is still "completed" (not overwritten by timeout)
    let instance = persistence
        .get_instance(&instance_id)
        .await
        .expect("Failed to get instance")
        .expect("Instance not found");

    assert_eq!(
        instance.status,
        CoreInstanceStatus::Completed,
        "Status should remain 'completed' even after timeout fires"
    );
    assert!(
        instance.error.is_none() || !instance.error.as_ref().unwrap().contains("timed out"),
        "Should not have timeout error when completed first"
    );

    // Cleanup
    cleanup(&pool, Some(&instance_id), None).await;
}

/// The container monitor's ownership check, which is now the guarded delete
/// itself rather than a read followed by one.
///
/// Three branches, the same three the previous `detect_stale_monitor` covered:
/// a registry row under a different container id means this monitor is stale,
/// no row at all means stale, and a matching row means it still owns the
/// instance — and claiming it removes it, so the monitor's tail no longer
/// deletes by instance alone.
#[tokio::test]
async fn claiming_the_registry_row_is_the_monitors_ownership_check() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();
    let tenant_id = "monitor-ownership-tenant";
    let instance_id = format!("monitor-ownership-{}", Uuid::new_v4());
    let registry = ContainerRegistry::new(pool.clone());

    // No row at all: nothing to claim, so this monitor is stale.
    assert!(
        !registry
            .cleanup_generation(&instance_id, "monitor-handle")
            .await
            .expect("cleanup_generation failed"),
        "a monitor whose registry row is gone must read as stale"
    );

    // A row belonging to a newer run: not ours, and it must survive.
    registry
        .register(&make_container_info(&instance_id, tenant_id, "newer-run"))
        .await
        .expect("register failed");
    assert!(
        !registry
            .cleanup_generation(&instance_id, "monitor-handle")
            .await
            .expect("cleanup_generation failed"),
        "a monitor must not claim a row registered by the run that replaced it"
    );
    assert!(
        registry
            .get(&instance_id)
            .await
            .expect("registry read failed")
            .is_some(),
        "the newer run's row must survive a stale monitor"
    );

    // Our own row: claimed, and removed by the claim.
    assert!(
        registry
            .cleanup_generation(&instance_id, "launch-newer-run")
            .await
            .expect("cleanup_generation failed"),
        "the owning monitor must claim its own row"
    );
    assert!(
        registry
            .get(&instance_id)
            .await
            .expect("registry read failed")
            .is_none(),
        "claiming the row must also remove it"
    );

    cleanup(&pool, Some(&instance_id), None).await;
}

/// A cached image read must not outlive a re-registration.
///
/// `register` upserts on `(tenant_id, name)`, so recompiling a workflow
/// rewrites the row that a live image id already points at — a cache keyed by
/// id would otherwise keep serving the old digest and the launch would run
/// the previous artifact.
#[tokio::test]
async fn registering_an_image_invalidates_the_cached_read() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();
    let registry = runtara_environment::image_registry::ImageRegistry::new(pool.clone());
    let dir = tempfile::tempdir().unwrap();
    let artifacts = runtara_environment::artifacts::FilesystemArtifactStore::new(dir.path());

    let tenant_id = format!("image-cache-tenant-{}", Uuid::new_v4());
    let image_id = Uuid::new_v4().to_string();
    let name = format!("cache-probe-{}", Uuid::new_v4());
    let image = runtara_environment::image_registry::Image {
        image_id: image_id.clone(),
        tenant_id: tenant_id.clone(),
        name: name.clone(),
        description: None,
        binary_digest: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        metadata: None,
    };
    let digest = |bytes: &[u8]| Some(runtara_environment::artifacts::Digest::of(bytes).to_string());

    registry
        .register(&image, b"first", &artifacts)
        .await
        .unwrap();
    assert_eq!(
        registry
            .get(&image_id)
            .await
            .unwrap()
            .unwrap()
            .binary_digest,
        digest(b"first")
    );

    // Recompile: same tenant and name, new artifact. The read above is cached.
    registry
        .register(&image, b"second", &artifacts)
        .await
        .unwrap();
    assert_eq!(
        registry
            .get(&image_id)
            .await
            .unwrap()
            .unwrap()
            .binary_digest,
        digest(b"second"),
        "a re-registration must invalidate the cached row, or a launch runs the \
         artifact it replaced"
    );

    sqlx::query("DELETE FROM images WHERE image_id = $1")
        .bind(&image_id)
        .execute(&pool)
        .await
        .ok();
}

/// Helper: build a `ContainerInfo` populated with the fields the registry stores.
fn make_container_info(instance_id: &str, tenant_id: &str, container_id: &str) -> ContainerInfo {
    ContainerInfo {
        container_id: container_id.to_string(),
        launch_id: format!("launch-{container_id}"),
        instance_id: instance_id.to_string(),
        tenant_id: tenant_id.to_string(),
        binary_path: "/usr/bin/test".to_string(),
        started_at: Utc::now(),
        timeout_seconds: Some(60),
    }
}

/// Verify the default `Runner::wait_for_exit` impl returns once `is_running`
/// flips to false. Uses the never-completing MockRunner so the exit only
/// happens via an explicit `stop` call from the test.
#[tokio::test]
async fn test_wait_for_exit_default_impl_returns_on_not_running() {
    let runner = Arc::new(MockRunner::never_completing());
    let instance_id = Uuid::new_v4().to_string();
    let tenant_id = "test-tenant-wait-for-exit";

    let handle = runner
        .try_launch_detached(&LaunchOptions {
            launch_id: format!("launch-{instance_id}"),
            instance_id: instance_id.clone(),
            tenant_id: tenant_id.to_string(),
            workflow_digest: runtara_environment::artifacts::Digest::of(b"workflow"),
            preparation_attempt: None,
            preparation_deadline: None,
            input: serde_json::json!({}),
            timeout: Duration::from_secs(10),
            checkpoint_id: None,
            env: std::collections::HashMap::new(),
            prepersisted_input: None,
            launch_kind: runtara_environment::launch_queue::LaunchKind::Start,
            start_gate: None,
            memory_limit_bytes: None,
            permissions: None,
        })
        .await
        .expect("Failed to launch detached");

    assert!(
        runner.is_running(&handle).await,
        "Runner should be running before stop"
    );

    // Drive wait_for_exit concurrently with the stop that flips `running`.
    let runner_for_stop = runner.clone();
    let handle_for_stop = handle.clone();
    let stopper = tokio::spawn(async move {
        // Brief delay so wait_for_exit observes a "running" state first.
        tokio::time::sleep(Duration::from_millis(10)).await;
        runner_for_stop.stop(&handle_for_stop).await.unwrap();
    });

    let waited = tokio::time::timeout(
        Duration::from_millis(200),
        runner.wait_for_exit(&handle, Duration::from_millis(5)),
    )
    .await;

    stopper.await.unwrap();

    assert!(
        waited.is_ok(),
        "wait_for_exit should return promptly once is_running flips to false"
    );
    assert!(
        !runner.is_running(&handle).await,
        "Runner should report not running after wait_for_exit returns"
    );
}

// ============================================================================
// Regression: a run that parks before its launcher returns
// ============================================================================

/// A runner that parks the instance *inside* `try_launch_detached`, before it
/// returns — the deterministic version of what a `Delay` or a no-timeout
/// `WaitForSignal` does in production, where the spawned run reaches
/// `suspended` in a millisecond or two while the launching caller is still
/// doing its post-launch bookkeeping.
struct ParksBeforeReturningRunner {
    persistence: Arc<PostgresPersistence>,
}

#[async_trait::async_trait]
impl Runner for ParksBeforeReturningRunner {
    fn runner_type(&self) -> &'static str {
        "parks-before-returning"
    }

    async fn try_launch_detached(
        &self,
        options: &LaunchOptions,
    ) -> runtara_environment::runner::Result<RunnerHandle> {
        // The guest ran and parked on a signal wait before we returned.
        self.persistence
            .complete_instance(
                CompleteInstanceParams::new(&options.instance_id, CoreInstanceStatus::Suspended)
                    .with_termination("waiting_signal", None),
            )
            .await
            .expect("park write must succeed");
        Ok(RunnerHandle {
            launch_id: options.launch_id.clone(),
            handle_id: format!("handle-{}", options.instance_id),
            instance_id: options.instance_id.clone(),
            tenant_id: options.tenant_id.clone(),
            started_at: Utc::now(),
            metrics: None,
        })
    }

    // Keep the monitor spawned by `handle_start_instance` from concluding
    // anything during the test; the assertion is about the status write.
    async fn is_running(&self, _handle: &RunnerHandle) -> bool {
        true
    }

    async fn stop(&self, _handle: &RunnerHandle) -> runtara_environment::runner::Result<()> {
        Ok(())
    }

    async fn collect_result(
        &self,
        _handle: &RunnerHandle,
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

/// Start acceptance does not let a runner race the durable queue claim.
#[tokio::test]
async fn test_launch_does_not_resurrect_a_run_that_already_parked() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();
    let temp_dir = tempfile::tempdir().unwrap();

    let persistence = Arc::new(PostgresPersistence::new(pool.clone()));
    let state = EnvironmentHandlerState::new(
        pool.clone(),
        persistence.clone(),
        Arc::new(ParksBeforeReturningRunner {
            persistence: persistence.clone(),
        }),
        temp_dir.path().to_path_buf(),
    )
    .with_artifacts(test_artifacts());

    let image_id = Uuid::new_v4().to_string();
    sqlx::query(
        r#"
        INSERT INTO images (image_id, tenant_id, name, description, binary_digest)
        VALUES ($1, 'test-tenant', $2, 'desc', $3)
        "#,
    )
    .bind(&image_id)
    .bind(format!("park-race-image-{}", image_id))
    .bind(test_artifact_digest())
    .execute(&pool)
    .await
    .unwrap();

    let response = handle_start_instance(
        &state,
        StartInstanceRequest {
            run_label: None,
            parent: None,
            image_id: image_id.clone(),
            tenant_id: "test-tenant".to_string(),
            instance_id: None,
            input: Some(serde_json::json!({})),
            timeout_seconds: Some(60),
            max_lifetime_seconds: None,
            env: std::collections::HashMap::new(),
            permissions: None,
        },
    )
    .await
    .expect("start should succeed");
    assert!(response.is_accepted(), "error: {:?}", response.rejection);

    let instance = persistence
        .get_instance(&response.instance_id)
        .await
        .unwrap()
        .expect("instance must exist");

    assert_eq!(instance.status, CoreInstanceStatus::Pending);
    assert_eq!(
        active_launch(&pool, &response.instance_id).await.state,
        LaunchState::Queued,
        "the source must commit a launch row before a runner can observe it"
    );
}

#[tokio::test]
async fn scope_ancestry_uses_custom_event_subtypes() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();
    let temp_dir = tempfile::tempdir().unwrap();
    let state = create_test_state(pool, temp_dir.path().to_path_buf());
    let id = Uuid::new_v4().to_string();
    state
        .persistence
        .register_instance(&id, "scope-types")
        .await
        .unwrap();
    for (scope, parent) in [("root", None), ("child", Some("root"))] {
        state
            .persistence
            .insert_event(&runtara_core::persistence::EventRecord {
                id: None,
                instance_id: id.clone(),
                event_type: runtara_core::domain::EventType::Custom,
                checkpoint_id: None,
                subtype: Some("scope_enter".into()),
                created_at: Utc::now(),
                payload: Some(
                    serde_json::to_vec(&serde_json::json!({
                        "scope_id": scope, "parent_scope_id": parent, "step_id": "step",
                    }))
                    .unwrap(),
                ),
            })
            .await
            .unwrap();
    }
    let ancestors = runtara_environment::handlers::handle_get_scope_ancestors(&state, &id, "child")
        .await
        .unwrap();
    assert_eq!(
        ancestors
            .iter()
            .map(|scope| scope.scope_id.as_str())
            .collect::<Vec<_>>(),
        ["child", "root"]
    );
    state
        .persistence
        .delete_instances_batch(&[id])
        .await
        .unwrap();
}

#[tokio::test]
async fn cancel_signal_terminalizes_a_parked_instance_without_a_guest() {
    use runtara_core::domain::InstanceStatus;
    use runtara_environment::handlers::{SendSignalOutcome, handle_send_signal};
    let _db = get_test_db().await;
    let pool = _db.pool.clone();
    let temp = tempfile::TempDir::new().unwrap();
    let state = create_test_state(pool, temp.path().to_owned());
    let id = Uuid::new_v4().to_string();
    state
        .persistence
        .register_instance(&id, "parked-handler")
        .await
        .unwrap();
    state
        .persistence
        .update_instance_status(&id, InstanceStatus::Suspended, None)
        .await
        .unwrap();
    assert_eq!(
        handle_send_signal(&state, &id, "cancel", None)
            .await
            .unwrap(),
        SendSignalOutcome::Delivered
    );
    assert_eq!(
        state
            .persistence
            .get_instance(&id)
            .await
            .unwrap()
            .unwrap()
            .status,
        InstanceStatus::Cancelled
    );
    assert!(
        state
            .persistence
            .get_pending_signal(&id)
            .await
            .unwrap()
            .is_none()
    );
}

/// Every status the column can hold survives both read paths as itself.
///
/// These crossed as `String` until the reader turned them back into an enum,
/// and that reader carried two arms it could never take — a `"sleeping"` alias
/// belonging to `termination_reason`, and an `_ => Unknown` catch-all. Walking
/// the real enum against the real column is what says the six labels are the
/// whole set, which is the fact those arms got wrong.
#[tokio::test]
async fn every_stored_status_reads_back_as_itself() {
    skip_if_no_db!();
    let _db = get_test_db().await;
    let pool = _db.pool.clone();
    let instances = InstanceRepository::new(pool.clone());
    let persistence = PostgresPersistence::new(pool.clone());
    let tenant_id = format!("status-tenant-{}", Uuid::new_v4());

    // Pending is the state `register_instance` establishes; the rest are
    // reached by moving an instance into them.
    let statuses = [
        CoreInstanceStatus::Pending,
        CoreInstanceStatus::Running,
        CoreInstanceStatus::Suspended,
        CoreInstanceStatus::Completed,
        CoreInstanceStatus::Failed,
        CoreInstanceStatus::Cancelled,
    ];

    let mut created = Vec::new();
    for status in statuses {
        let instance_id = format!("status-{status:?}-{}", Uuid::new_v4());
        persistence
            .register_instance(&instance_id, &tenant_id)
            .await
            .expect("register instance");
        if status != CoreInstanceStatus::Pending {
            persistence
                .update_instance_status(&instance_id, status, None)
                .await
                .expect("move to status");
        }
        created.push((instance_id, status));
    }

    for (instance_id, expected) in &created {
        let one = instances
            .detail(instance_id)
            .await
            .expect("status read must succeed")
            .unwrap_or_else(|| panic!("{instance_id} must exist"));
        assert_eq!(
            one.status, *expected,
            "detail must report the stored status for {instance_id}"
        );
    }

    let page = instances
        .list(&ListInstancesOptions {
            tenant_id: Some(tenant_id.clone()),
            limit: 100,
            ..Default::default()
        })
        .await
        .expect("list must succeed");

    assert_eq!(
        page.instances.len(),
        statuses.len(),
        "the tenant is isolated to this test, so every instance must come back"
    );
    for (instance_id, expected) in &created {
        let listed = page
            .instances
            .iter()
            .find(|i| &i.instance_id == instance_id)
            .expect("every created instance must be listed");
        assert_eq!(
            listed.status, *expected,
            "list must report the stored status for {instance_id}"
        );
    }

    for (instance_id, _) in &created {
        cleanup(&pool, Some(instance_id), None).await;
    }
}

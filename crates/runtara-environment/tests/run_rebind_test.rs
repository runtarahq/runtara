// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A run moved to another image of its workflow while it is parked (a run
//! upgrade). These tests exercise the low-level binding invariants that every
//! rebind (`run_upgrade`) relies on:
//! - a wake or a resume launches the image the run is bound to when the
//!   launch is queued (`LaunchImage::Bound`), not one read before;
//! - the run's key (`run_keys`) names the new image, in the same generation;
//! - a run is never rebound to another workflow's image.

mod common;

use std::time::Duration;

use common::TestContext;
use runtara_dsl::LabelConcurrency;
use runtara_environment::launch_queue::{
    EnqueueOutcome, EnqueueRequest, InitialLaunchOutcome, InitialLaunchRequest, LaunchImage,
    LaunchKind, LaunchQueueError, LaunchRepository,
};
use sqlx::PgPool;
use uuid::Uuid;

struct Fixture {
    tenant_id: String,
    workflow_id: String,
    v1: String,
    v2: String,
}

async fn fixture(context: &TestContext) -> Fixture {
    let tenant_id = format!("run-rebind-{}", Uuid::new_v4());
    let workflow_id = format!("workflow-{}", Uuid::new_v4().simple());
    let v1 = context
        .create_test_image(&tenant_id, &format!("{workflow_id}:1"))
        .await
        .to_string();
    let v2 = context
        .create_test_image(&tenant_id, &format!("{workflow_id}:2"))
        .await
        .to_string();
    Fixture {
        tenant_id,
        workflow_id,
        v1,
        v2,
    }
}

/// Start a run on `v1`, with `label` if given.
async fn start(repository: &LaunchRepository, fixture: &Fixture, label: Option<&str>) -> String {
    let id = Uuid::new_v4().to_string();
    let request = InitialLaunchRequest {
        run_label: label.map(str::to_owned),
        parent: None,
        launch: EnqueueRequest::immediate(
            Uuid::new_v4().to_string(),
            &id,
            &fixture.tenant_id,
            &fixture.v1,
            LaunchKind::Start,
            Duration::from_secs(60),
        )
        .with_workflow_scope(&fixture.workflow_id, false)
        .with_label_policy(LabelConcurrency::Allow, false),
        input: None,
        lifetime_seconds: None,
        env: None,
        timeout_seconds: None,
        shared_child_steps: Default::default(),
        permissions: None,
    };
    let outcome = repository.claim_initial(request).await.expect("claim runs");
    assert!(matches!(outcome, InitialLaunchOutcome::Enqueued(_)));
    id
}

/// The run's first launch is over and the run is parked on a timer.
async fn park(pool: &PgPool, instance_id: &str) {
    sqlx::query("UPDATE instance_launches SET state = 'completed' WHERE instance_id = $1")
        .bind(instance_id)
        .execute(pool)
        .await
        .expect("end the first launch");
    sqlx::query(
        "UPDATE instances SET status = 'suspended'::instance_status, wake_reason = 'timer' \
         WHERE instance_id = $1",
    )
    .bind(instance_id)
    .execute(pool)
    .await
    .expect("park the run");
}

/// What a rebind writes: the run's binding names another image.
async fn rebind(pool: &PgPool, instance_id: &str, image_id: &str) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE instance_images SET image_id = $2 WHERE instance_id = $1")
        .bind(instance_id)
        .bind(image_id)
        .execute(pool)
        .await
        .map(|_| ())
}

async fn bound_image(pool: &PgPool, instance_id: &str) -> String {
    sqlx::query_scalar("SELECT image_id FROM instance_images WHERE instance_id = $1")
        .bind(instance_id)
        .fetch_one(pool)
        .await
        .expect("binding")
}

/// The key's row for `label`: its run, image name and generation.
async fn key(pool: &PgPool, fixture: &Fixture, label: &str) -> Option<(String, String, i32)> {
    sqlx::query_as(
        "SELECT instance_id, image_name, generation FROM run_keys \
         WHERE tenant_id = $1 AND workflow_id = $2 AND run_label = $3",
    )
    .bind(&fixture.tenant_id)
    .bind(&fixture.workflow_id)
    .bind(label)
    .fetch_optional(pool)
    .await
    .expect("run key")
}

async fn label_generation(pool: &PgPool, instance_id: &str) -> i32 {
    sqlx::query_scalar("SELECT label_generation FROM instance_images WHERE instance_id = $1")
        .bind(instance_id)
        .fetch_one(pool)
        .await
        .expect("label generation")
}

fn relaunch(
    fixture: &Fixture,
    instance_id: &str,
    image: LaunchImage,
    kind: LaunchKind,
) -> EnqueueRequest {
    EnqueueRequest::immediate(
        Uuid::new_v4().to_string(),
        instance_id,
        &fixture.tenant_id,
        image,
        kind,
        Duration::from_secs(60),
    )
}

#[tokio::test]
async fn a_wake_after_a_rebind_launches_the_new_image() {
    let context = TestContext::new().await.expect("test database");
    let fixture = fixture(&context).await;
    let launches = LaunchRepository::new(context.pool.clone());
    let pool = &context.pool;

    let run = start(&launches, &fixture, None).await;
    park(pool, &run).await;
    rebind(pool, &run, &fixture.v2).await.expect("rebind");

    let outcome = launches
        .enqueue(relaunch(
            &fixture,
            &run,
            LaunchImage::Bound,
            LaunchKind::Wake,
        ))
        .await
        .expect("wake is queued");
    let EnqueueOutcome::Enqueued(launch) = outcome else {
        panic!("expected a new launch, got {outcome:?}");
    };
    assert_eq!(launch.image_id, fixture.v2);
}

#[tokio::test]
async fn a_resume_after_a_rebind_launches_the_new_image() {
    let context = TestContext::new().await.expect("test database");
    let fixture = fixture(&context).await;
    let launches = LaunchRepository::new(context.pool.clone());
    let pool = &context.pool;

    let run = start(&launches, &fixture, None).await;
    park(pool, &run).await;
    rebind(pool, &run, &fixture.v2).await.expect("rebind");

    let outcome = launches
        .enqueue(relaunch(
            &fixture,
            &run,
            LaunchImage::Bound,
            LaunchKind::Resume,
        ))
        .await
        .expect("resume is queued");
    let EnqueueOutcome::Enqueued(launch) = outcome else {
        panic!("expected a new launch, got {outcome:?}");
    };
    assert_eq!(launch.image_id, fixture.v2);
}

#[tokio::test]
async fn an_exact_image_the_run_is_no_longer_bound_to_is_refused() {
    let context = TestContext::new().await.expect("test database");
    let fixture = fixture(&context).await;
    let launches = LaunchRepository::new(context.pool.clone());
    let pool = &context.pool;

    let run = start(&launches, &fixture, None).await;
    park(pool, &run).await;
    rebind(pool, &run, &fixture.v2).await.expect("rebind");

    let refused = launches
        .enqueue(relaunch(
            &fixture,
            &run,
            LaunchImage::Exact(fixture.v1.clone()),
            LaunchKind::Wake,
        ))
        .await;
    assert!(
        matches!(refused, Err(LaunchQueueError::InvalidLaunchTarget { .. })),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_bound_launch_of_another_tenants_image_is_refused() {
    let context = TestContext::new().await.expect("test database");
    let fixture = fixture(&context).await;
    let launches = LaunchRepository::new(context.pool.clone());
    let pool = &context.pool;

    let run = start(&launches, &fixture, None).await;
    park(pool, &run).await;
    let stranger = context
        .create_test_image(
            &format!("run-rebind-other-{}", Uuid::new_v4()),
            &format!("{}:9", fixture.workflow_id),
        )
        .await
        .to_string();
    rebind(pool, &run, &stranger).await.expect("rebind");

    let refused = launches
        .enqueue(relaunch(
            &fixture,
            &run,
            LaunchImage::Bound,
            LaunchKind::Wake,
        ))
        .await;
    assert!(
        matches!(refused, Err(LaunchQueueError::InvalidLaunchTarget { .. })),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_first_start_must_name_its_image() {
    let context = TestContext::new().await.expect("test database");
    let fixture = fixture(&context).await;
    let launches = LaunchRepository::new(context.pool.clone());

    let request = InitialLaunchRequest {
        run_label: None,
        parent: None,
        launch: relaunch(
            &fixture,
            &Uuid::new_v4().to_string(),
            LaunchImage::Bound,
            LaunchKind::Start,
        ),
        input: None,
        lifetime_seconds: None,
        env: None,
        timeout_seconds: None,
        shared_child_steps: Default::default(),
        permissions: None,
    };
    let refused = launches.claim_initial(request).await;
    assert!(
        matches!(refused, Err(LaunchQueueError::InvalidLaunchTarget { .. })),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_rebind_moves_the_runs_key_to_the_new_image() {
    let context = TestContext::new().await.expect("test database");
    let fixture = fixture(&context).await;
    let launches = LaunchRepository::new(context.pool.clone());
    let pool = &context.pool;

    let run = start(&launches, &fixture, Some("order-1")).await;
    let (holder, image_name, generation) = key(pool, &fixture, "order-1").await.expect("key");
    assert_eq!(holder, run);
    assert_eq!(image_name, format!("{}:1", fixture.workflow_id));
    let joined = label_generation(pool, &run).await;

    rebind(pool, &run, &fixture.v2).await.expect("rebind");

    let (holder, image_name, after) = key(pool, &fixture, "order-1").await.expect("key");
    assert_eq!(holder, run);
    assert_eq!(image_name, format!("{}:2", fixture.workflow_id));
    assert_eq!(after, generation, "a rebind is no new generation");
    assert_eq!(label_generation(pool, &run).await, joined);
}

#[tokio::test]
async fn a_rebind_of_a_run_that_is_not_its_keys_newest_leaves_the_key() {
    let context = TestContext::new().await.expect("test database");
    let fixture = fixture(&context).await;
    let launches = LaunchRepository::new(context.pool.clone());
    let pool = &context.pool;

    let older = start(&launches, &fixture, Some("order-1")).await;
    let newer = start(&launches, &fixture, Some("order-1")).await;
    let (holder, _, _) = key(pool, &fixture, "order-1").await.expect("key");
    assert_eq!(holder, newer);

    rebind(pool, &older, &fixture.v2).await.expect("rebind");

    let (holder, image_name, _) = key(pool, &fixture, "order-1").await.expect("key");
    assert_eq!(holder, newer);
    assert_eq!(image_name, format!("{}:1", fixture.workflow_id));
}

#[tokio::test]
async fn a_rebind_of_an_unlabelled_run_makes_no_key() {
    let context = TestContext::new().await.expect("test database");
    let fixture = fixture(&context).await;
    let launches = LaunchRepository::new(context.pool.clone());
    let pool = &context.pool;

    let run = start(&launches, &fixture, None).await;
    rebind(pool, &run, &fixture.v2).await.expect("rebind");

    let keys: i64 = sqlx::query_scalar("SELECT count(*) FROM run_keys WHERE instance_id = $1")
        .bind(&run)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(keys, 0);
}

#[tokio::test]
async fn a_run_is_not_rebound_to_another_workflows_image() {
    let context = TestContext::new().await.expect("test database");
    let fixture = fixture(&context).await;
    let launches = LaunchRepository::new(context.pool.clone());
    let pool = &context.pool;

    let run = start(&launches, &fixture, Some("order-1")).await;
    let other = context
        .create_test_image(
            &fixture.tenant_id,
            &format!("workflow-{}:1", Uuid::new_v4().simple()),
        )
        .await
        .to_string();

    let refused = rebind(pool, &run, &other).await;
    assert!(refused.is_err(), "a rebind across workflows is refused");
    assert_eq!(bound_image(pool, &run).await, fixture.v1);
    let (_, image_name, _) = key(pool, &fixture, "order-1").await.expect("key");
    assert_eq!(image_name, format!("{}:1", fixture.workflow_id));
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Removing a workflow's records (`record_removal`): a removal starts the
//! label's next generation. It never waits for or is refused by the label's
//! runs; those go on to their end in the generation they started in, which
//! nobody else reads any more, and a run started after the removal begins a
//! new record.

mod common;

use std::time::Duration;

use common::TestContext;
use runtara_dsl::LabelConcurrency;
use runtara_environment::instance_repository::InstanceRepository;
use runtara_environment::launch_queue::{
    EnqueueRequest, InitialLaunchOutcome, InitialLaunchRequest, LaunchKind, LaunchRepository,
};
use runtara_environment::run_query::RunQuery;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

struct Fixture {
    tenant_id: String,
    image_id: String,
    workflow_id: String,
}

async fn fixture(context: &TestContext) -> Fixture {
    let tenant_id = format!("record-removal-{}", Uuid::new_v4());
    let workflow_id = format!("workflow-{}", Uuid::new_v4().simple());
    let image_id = context
        .create_test_image(&tenant_id, &format!("{workflow_id}:1"))
        .await
        .to_string();
    Fixture {
        tenant_id,
        image_id,
        workflow_id,
    }
}

async fn start(
    repository: &LaunchRepository,
    fixture: &Fixture,
    label: &str,
    policy: LabelConcurrency,
) -> (String, InitialLaunchOutcome) {
    let id = Uuid::new_v4().to_string();
    let request = InitialLaunchRequest {
        run_label: Some(label.to_owned()),
        parent: None,
        launch: EnqueueRequest::immediate(
            Uuid::new_v4().to_string(),
            &id,
            &fixture.tenant_id,
            &fixture.image_id,
            LaunchKind::Start,
            Duration::from_secs(60),
        )
        .with_workflow_scope(&fixture.workflow_id, false)
        .with_label_policy(policy, false)
        .with_carry_state(true),
        input: None,
        lifetime_seconds: None,
        env: None,
        timeout_seconds: None,
        shared_child_steps: Default::default(),
        permissions: None,
    };
    let outcome = repository.claim_initial(request).await.expect("claim runs");
    (id, outcome)
}

async fn set_status(pool: &PgPool, instance_id: &str, status: &str) {
    sqlx::query("UPDATE instances SET status = $2::instance_status WHERE instance_id = $1")
        .bind(instance_id)
        .bind(status)
        .execute(pool)
        .await
        .expect("status update");
}

async fn write_state(pool: &PgPool, instance_id: &str, state: Value) {
    sqlx::query(
        "INSERT INTO instance_state (instance_id, state) VALUES ($1, $2) \
         ON CONFLICT (instance_id) DO UPDATE SET state = EXCLUDED.state, \
         state_updated_at = clock_timestamp()",
    )
    .bind(instance_id)
    .bind(state)
    .execute(pool)
    .await
    .unwrap();
}

async fn state_of(pool: &PgPool, instance_id: &str) -> Option<Value> {
    sqlx::query_scalar("SELECT state FROM instance_state WHERE instance_id = $1")
        .bind(instance_id)
        .fetch_optional(pool)
        .await
        .unwrap()
}

async fn launch_state(pool: &PgPool, instance_id: &str) -> String {
    sqlx::query_scalar(
        "SELECT state FROM instance_launches WHERE instance_id = $1 \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(instance_id)
    .fetch_one(pool)
    .await
    .expect("launch state")
}

/// The record as `get-latest-run` reads it: its run and state, if any.
async fn record(
    instances: &InstanceRepository,
    fixture: &Fixture,
    label: &str,
) -> Option<(String, Value)> {
    let result = instances
        .latest_run_for_label(&fixture.tenant_id, &fixture.workflow_id, label)
        .await
        .expect("latest run");
    result.rows.first().map(|row| {
        let at = |name: &str| row[result.columns.iter().position(|c| c == name).unwrap()].clone();
        (at("runId").as_str().unwrap().to_owned(), at("state"))
    })
}

/// The labels `latestPerLabel` lists.
async fn listed(instances: &InstanceRepository, fixture: &Fixture) -> Vec<String> {
    let query: RunQuery = serde_json::from_value(json!({
        "latestPerLabel": true,
        "select": ["label"],
        "orderBy": [{"path": "label"}],
    }))
    .unwrap();
    let result = instances
        .query_runs(&fixture.tenant_id, &fixture.workflow_id, query)
        .await
        .expect("query");
    result
        .rows
        .iter()
        .map(|row| row[0].as_str().unwrap().to_owned())
        .collect()
}

/// The runs history lists for `label`.
async fn history(instances: &InstanceRepository, fixture: &Fixture, label: &str) -> Vec<String> {
    let query: RunQuery = serde_json::from_value(json!({
        "condition": {"op": "EQ", "arguments": ["label", label]},
        "select": ["runId"],
        "orderBy": [{"path": "createdAt"}],
    }))
    .unwrap();
    let result = instances
        .query_runs(&fixture.tenant_id, &fixture.workflow_id, query)
        .await
        .expect("query");
    result
        .rows
        .iter()
        .map(|row| row[0].as_str().unwrap().to_owned())
        .collect()
}

async fn remove(
    instances: &InstanceRepository,
    fixture: &Fixture,
    labels: &[&str],
) -> runtara_environment::record_removal::RemoveRecordsResult {
    instances
        .remove_records(
            &fixture.tenant_id,
            &fixture.workflow_id,
            &labels.iter().map(|l| (*l).to_owned()).collect::<Vec<_>>(),
            false,
        )
        .await
        .expect("removal")
}

/// A run that holds the label when its record is removed is not stopped,
/// and what it writes after does not bring the record back.
#[tokio::test]
async fn a_running_holder_does_not_bring_a_removed_record_back() {
    let context = TestContext::new().await.expect("test database");
    let fixture = fixture(&context).await;
    let (launches, instances) = (
        LaunchRepository::new(context.pool.clone()),
        InstanceRepository::new(context.pool.clone()),
    );
    let pool = &context.pool;

    let (a, outcome) = start(&launches, &fixture, "product-1", LabelConcurrency::Queue).await;
    assert!(matches!(outcome, InitialLaunchOutcome::Enqueued(_)));
    set_status(pool, &a, "running").await;
    write_state(pool, &a, json!({"sku": "A", "stock": 3})).await;
    let (other, _) = start(&launches, &fixture, "product-2", LabelConcurrency::Queue).await;
    write_state(pool, &other, json!({"sku": "B"})).await;
    assert_eq!(
        record(&instances, &fixture, "product-1").await,
        Some((a.clone(), json!({"sku": "A", "stock": 3})))
    );

    let removed = remove(&instances, &fixture, &["product-1"]).await;
    assert_eq!(removed.removed.len(), 1);
    assert_eq!(removed.removed[0].generation, 1);
    assert_eq!(removed.removed[0].draining, 1, "the holder still runs");

    // Gone at once, from every reading, while the holder runs on.
    assert_eq!(record(&instances, &fixture, "product-1").await, None);
    assert_eq!(listed(&instances, &fixture).await, vec!["product-2"]);
    assert!(history(&instances, &fixture, "product-1").await.is_empty());
    assert_eq!(launch_state(pool, &a).await, "queued");

    // The holder writes and ends: still gone. Its own state is its own.
    write_state(pool, &a, json!({"sku": "A", "stock": 2})).await;
    set_status(pool, &a, "completed").await;
    assert_eq!(record(&instances, &fixture, "product-1").await, None);
    assert_eq!(
        state_of(pool, &a).await,
        Some(json!({"sku": "A", "stock": 2}))
    );
    // The other record is untouched.
    assert_eq!(
        record(&instances, &fixture, "product-2").await,
        Some((other, json!({"sku": "B"})))
    );

    // The next run of the label begins a new record, with nothing carried.
    let (b, outcome) = start(&launches, &fixture, "product-1", LabelConcurrency::Queue).await;
    assert!(matches!(outcome, InitialLaunchOutcome::Enqueued(_)));
    assert_eq!(state_of(pool, &b).await, None);
    write_state(pool, &b, json!({"sku": "A2"})).await;
    assert_eq!(
        record(&instances, &fixture, "product-1").await,
        Some((b.clone(), json!({"sku": "A2"})))
    );
    assert_eq!(history(&instances, &fixture, "product-1").await, vec![b]);

    context.cleanup().await;
}

/// Runs waiting for the label when its record is removed belong to the
/// removed record: each still waits its turn and carries what the run before
/// it left, and none of it is seen. A run started after the removal waits
/// behind them, and begins a new record.
#[tokio::test]
async fn waiting_runs_finish_the_removed_record_before_a_new_one_begins() {
    let context = TestContext::new().await.expect("test database");
    let fixture = fixture(&context).await;
    let (launches, instances) = (
        LaunchRepository::new(context.pool.clone()),
        InstanceRepository::new(context.pool.clone()),
    );
    let pool = &context.pool;

    let (a, _) = start(&launches, &fixture, "product-1", LabelConcurrency::Queue).await;
    write_state(pool, &a, json!({"stock": 5})).await;
    let (b, outcome) = start(&launches, &fixture, "product-1", LabelConcurrency::Queue).await;
    assert!(matches!(outcome, InitialLaunchOutcome::Waiting(_)));

    let removed = remove(&instances, &fixture, &["product-1"]).await;
    assert_eq!(
        removed.removed[0].draining, 2,
        "the holder and the run waiting"
    );

    // Started after the removal: waits behind the removed record's runs.
    let (c, outcome) = start(&launches, &fixture, "product-1", LabelConcurrency::Queue).await;
    assert!(matches!(outcome, InitialLaunchOutcome::Waiting(_)));

    // A ends; B is let in with A's state, unseen.
    write_state(pool, &a, json!({"stock": 4})).await;
    set_status(pool, &a, "completed").await;
    assert_eq!(launch_state(pool, &b).await, "queued");
    assert_eq!(launch_state(pool, &c).await, "waiting");
    assert_eq!(state_of(pool, &b).await, Some(json!({"stock": 4})));
    write_state(pool, &b, json!({"stock": 3})).await;
    assert_eq!(record(&instances, &fixture, "product-1").await, None);

    // B ends; C is let in with nothing, and its record is the new one.
    set_status(pool, &b, "completed").await;
    assert_eq!(launch_state(pool, &c).await, "queued");
    assert_eq!(state_of(pool, &c).await, None);
    write_state(pool, &c, json!({"stock": 10})).await;
    assert_eq!(
        record(&instances, &fixture, "product-1").await,
        Some((c.clone(), json!({"stock": 10})))
    );
    assert_eq!(history(&instances, &fixture, "product-1").await, vec![c]);

    context.cleanup().await;
}

/// A removal frees a `once` label, and does not hold back a run of the same
/// workflow on another label.
#[tokio::test]
async fn a_removal_frees_a_once_label() {
    let context = TestContext::new().await.expect("test database");
    let fixture = fixture(&context).await;
    let (launches, instances) = (
        LaunchRepository::new(context.pool.clone()),
        InstanceRepository::new(context.pool.clone()),
    );
    let pool = &context.pool;

    let (a, _) = start(&launches, &fixture, "invoice-1", LabelConcurrency::Once).await;
    set_status(pool, &a, "completed").await;
    let (_, outcome) = start(&launches, &fixture, "invoice-1", LabelConcurrency::Once).await;
    assert!(matches!(outcome, InitialLaunchOutcome::LabelUsed { .. }));

    remove(&instances, &fixture, &["invoice-1"]).await;
    let (b, outcome) = start(&launches, &fixture, "invoice-1", LabelConcurrency::Once).await;
    assert!(matches!(outcome, InitialLaunchOutcome::Enqueued(_)));
    set_status(pool, &b, "completed").await;
    let (_, outcome) = start(&launches, &fixture, "invoice-1", LabelConcurrency::Once).await;
    assert!(
        matches!(outcome, InitialLaunchOutcome::LabelUsed { .. }),
        "the new record's run uses the label up again"
    );

    context.cleanup().await;
}

/// What a removal takes: one workflow, 1 to 1,000 valid labels, each removed
/// once. A label with no record yet is removed all the same.
#[tokio::test]
async fn a_removal_names_one_workflow_and_valid_labels() {
    let context = TestContext::new().await.expect("test database");
    let fixture = fixture(&context).await;
    let instances = InstanceRepository::new(context.pool.clone());
    let remove_raw = |workflow: String, labels: Vec<String>| {
        let instances = &instances;
        let tenant = fixture.tenant_id.clone();
        async move {
            instances
                .remove_records(&tenant, &workflow, &labels, false)
                .await
        }
    };

    assert!(
        remove_raw(fixture.workflow_id.clone(), vec![])
            .await
            .is_err()
    );
    assert!(
        remove_raw(
            fixture.workflow_id.clone(),
            (0..1001).map(|n| format!("l-{n}")).collect()
        )
        .await
        .is_err()
    );
    assert!(
        remove_raw(fixture.workflow_id.clone(), vec!["bad\nlabel".into()])
            .await
            .is_err()
    );
    assert!(
        remove_raw("a:b".into(), vec!["l".into()]).await.is_err(),
        "a workflow id, not an image name"
    );

    let result = remove_raw(
        fixture.workflow_id.clone(),
        vec!["never-ran".into(), "never-ran".into(), "other".into()],
    )
    .await
    .expect("removal");
    let labels: Vec<_> = result.removed.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels, ["never-ran", "other"]);
    assert!(
        result
            .removed
            .iter()
            .all(|r| r.generation == 1 && r.draining == 0)
    );
    // Again: the next generation.
    let again = remove(&instances, &fixture, &["never-ran"]).await;
    assert_eq!(again.removed[0].generation, 2);

    context.cleanup().await;
}

/// Starts and removals racing on one label: at most one record of the label
/// is read at any time, and it is always the current generation's.
#[tokio::test]
async fn starts_and_removals_racing_leave_one_current_record() {
    let context = TestContext::new().await.expect("test database");
    let fixture = std::sync::Arc::new(fixture(&context).await);
    let launches = LaunchRepository::new(context.pool.clone());
    let instances = InstanceRepository::new(context.pool.clone());
    let pool = context.pool.clone();

    let mut tasks = Vec::new();
    for n in 0..24 {
        let (launches, instances, pool, fixture) = (
            launches.clone(),
            instances.clone(),
            pool.clone(),
            fixture.clone(),
        );
        tasks.push(tokio::spawn(async move {
            if n % 4 == 0 {
                remove(&instances, &fixture, &["hot"]).await;
            } else {
                let (id, outcome) =
                    start(&launches, &fixture, "hot", LabelConcurrency::Allow).await;
                assert!(matches!(outcome, InitialLaunchOutcome::Enqueued(_)));
                write_state(&pool, &id, json!({"n": n})).await;
                set_status(&pool, &id, "completed").await;
            }
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }

    let (live, stale): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE k.removed_at IS NULL), \
                count(*) FILTER (WHERE k.removed_at IS NULL \
                                   AND k.generation < runtara_label_generation(k.tenant_id, k.workflow_id, k.run_label)) \
           FROM run_keys k WHERE k.tenant_id = $1 AND k.run_label = 'hot'",
    )
    .bind(&fixture.tenant_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(live <= 1, "{live} records of one label");
    assert_eq!(stale, 0, "a removed generation's record is read");

    context.cleanup().await;
}

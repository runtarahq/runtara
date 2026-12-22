// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Checking and moving a parked run onto another version of its workflow
//! (`run_upgrade`), over a real runtime database.
//!
//! The replays run on a runner that plays each image's guest from a script:
//! it reads records, makes calls and parks through the check's host as a
//! compiled workflow does, so what is checked here is everything around the
//! guest: what the host is seeded with, what each replay is told, the
//! verdict, and what a move writes.

mod common;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use common::TestContext;
use runtara_component_host::runtime_host::{
    AcceptedInput, InputActor, RuntimeHost, RuntimeInputState,
};
use runtara_dsl::LabelConcurrency;
use runtara_environment::artifacts::ArtifactStore;
use runtara_environment::launch_queue::{
    EnqueueRequest, InitialLaunchOutcome, InitialLaunchRequest, LaunchKind, LaunchRepository,
};
use runtara_environment::run_upgrade::{
    ApplyRequest, CheckRequest, RunUpgrades, UpgradeDecision, Verdict,
};
use runtara_environment::run_upgrade_jobs::UpgradeJobState;
use runtara_environment::runner::{
    ContainerMetrics, LaunchOptions, MockRunner, Runner, RunnerHandle, ShadowEnd, ShadowRun,
};
use runtara_workflow_api::Wake;
use runtara_workflow_api::dry_run::{Answer, AnswerRequest, AnswerStep};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

/// Items as text, to compare against what a test expects.
fn texts<T: ToString>(items: &[T]) -> Vec<String> {
    items.iter().map(ToString::to_string).collect()
}

/// One thing a scripted guest does.
#[derive(Clone)]
enum Op {
    /// Look up a step's record; with no record, make its call (agent,
    /// capability) and record what it gave.
    Step(&'static str, &'static str, &'static str),
    /// Wait for a signal: park while it is open.
    Signal(&'static str),
    /// Park until this time.
    ParkAt(u64),
    /// The guest's runtime predates the answer that a call is under way:
    /// told so, it faults, as it does at any answer it does not know.
    OldRuntime,
}

/// A runner whose guests are scripts, by artifact digest.
struct Scripted {
    mock: MockRunner,
    scripts: HashMap<String, Vec<Op>>,
}

async fn play(host: &dyn RuntimeHost, script: &[Op]) -> ShadowEnd {
    // A call answered as under way suspends the guest on it, and its later
    // calls (another parallel body's) go on: the guest parks once it has
    // nothing left to do, on a resume too.
    let mut under_way = false;
    let old_runtime = script.iter().any(|op| matches!(op, Op::OldRuntime));
    let parked = |mut wakes: Vec<Wake>, under_way: bool| {
        if under_way {
            wakes.push(Wake::OnResume);
        }
        ShadowEnd::Parked(wakes)
    };
    for op in script {
        match op {
            Op::Step(step, agent, capability) => {
                match host.get_checkpoint((*step).into()).await {
                    Err(error) => {
                        return ShadowEnd::Failed {
                            code: "TRAPPED".into(),
                            message: error,
                        };
                    }
                    Ok(Some(_)) => continue,
                    Ok(None) => {}
                }
                let answer = host
                    .dry_run_answer(AnswerRequest {
                        agent_id: (*agent).into(),
                        capability_id: (*capability).into(),
                        input: json!({"step": step}),
                        step: Some(AnswerStep {
                            step_id: (*step).into(),
                            step_type: "Agent".into(),
                            scope_id: None,
                            loop_indices: vec![],
                        }),
                    })
                    .await;
                match answer {
                    Err(error) => {
                        return ShadowEnd::Failed {
                            code: "TRAPPED".into(),
                            message: error,
                        };
                    }
                    Ok(Answer::Real(_)) | Ok(Answer::Output(_)) => {
                        let record = runtara_plug_durable::encode_value(
                            &format!("Agent:{agent}/{capability}"),
                            br#"{"~m":[]}"#,
                        );
                        host.checkpoint((*step).into(), record).await.unwrap();
                    }
                    Ok(Answer::Error(error)) => {
                        return ShadowEnd::Failed {
                            code: error.code,
                            message: error.message,
                        };
                    }
                    Ok(Answer::UnderWay(_)) if old_runtime => {
                        return ShadowEnd::Failed {
                            code: "TRAPPED".into(),
                            message: "the dry-run answer is not one this run knows".into(),
                        };
                    }
                    Ok(Answer::UnderWay(_)) => under_way = true,
                }
            }
            Op::Signal(signal) => {
                if host.poll_input((*signal).into()).await.unwrap() == RuntimeInputState::Open {
                    return parked(
                        vec![Wake::OnSignal(runtara_workflow_api::SignalWait {
                            checkpoint_id: (*signal).into(),
                            deadline_ms: None,
                        })],
                        under_way,
                    );
                }
            }
            Op::ParkAt(at) => return parked(vec![Wake::At(*at)], under_way),
            Op::OldRuntime => {}
        }
    }
    if under_way {
        return parked(Vec::new(), true);
    }
    ShadowEnd::Completed(b"{}".to_vec())
}

#[async_trait]
impl Runner for Scripted {
    fn runner_type(&self) -> &'static str {
        "scripted"
    }
    async fn shadow_elsewhere(&self, run: ShadowRun) -> Option<Result<ShadowEnd, String>> {
        let script = self.scripts.get(run.artifact.as_str())?;
        // An image with no script stands for one the runner never finishes
        // replaying: it is lost, or runs past its time.
        if script.is_empty() {
            return Some(Err("the upgrade check ran past its time".into()));
        }
        Some(Ok(play(run.host.as_ref(), script).await))
    }
    async fn try_launch_detached(
        &self,
        options: &LaunchOptions,
    ) -> runtara_environment::runner::Result<RunnerHandle> {
        self.mock.try_launch_detached(options).await
    }
    async fn is_running(&self, handle: &RunnerHandle) -> bool {
        self.mock.is_running(handle).await
    }
    async fn stop(&self, handle: &RunnerHandle) -> runtara_environment::runner::Result<()> {
        self.mock.stop(handle).await
    }
    async fn schedule_abort(
        &self,
        handle: &RunnerHandle,
        deadline: tokio::time::Instant,
    ) -> runtara_environment::runner::Result<bool> {
        self.mock.schedule_abort(handle, deadline).await
    }
    async fn collect_result(
        &self,
        handle: &RunnerHandle,
    ) -> (Option<Value>, Option<String>, ContainerMetrics) {
        self.mock.collect_result(handle).await
    }
}

const DUE: u64 = 4_000_000_000_000;

struct Fixture {
    tenant_id: String,
    workflow: String,
    v1: String,
    v2: String,
    instance_id: String,
    upgrades: RunUpgrades,
    pool: PgPool,
}

fn steps(extra: Value) -> Value {
    let mut steps = vec![
        json!({"stepId": "fetch", "kind": "Agent", "effect": "shop/get"}),
        json!({"stepId": "wait", "kind": "Delay", "effect": "runtara.core/delay"}),
    ];
    if let Value::Array(extra) = extra {
        steps.extend(extra);
    }
    json!({"workflow": {"lispModule": {"steps": steps}}})
}

/// A run of `v1` parked until [`DUE`], with the records `records`.
async fn parked_run(
    pool: &PgPool,
    tenant_id: &str,
    workflow: &str,
    v1: &str,
    records: &[(&str, Vec<u8>)],
) -> String {
    let instance_id = Uuid::new_v4().to_string();
    let outcome = LaunchRepository::new(pool.clone())
        .claim_initial(InitialLaunchRequest {
            run_label: None,
            parent: None,
            launch: EnqueueRequest::immediate(
                Uuid::new_v4().to_string(),
                &instance_id,
                tenant_id,
                v1,
                LaunchKind::Start,
                Duration::from_secs(60),
            )
            .with_workflow_scope(workflow, false)
            .with_label_policy(LabelConcurrency::Allow, false),
            input: None,
            lifetime_seconds: None,
            env: None,
            timeout_seconds: None,
            shared_child_steps: Default::default(),
            permissions: None,
        })
        .await
        .expect("claim");
    assert!(matches!(outcome, InitialLaunchOutcome::Enqueued(_)));
    sqlx::query("UPDATE instance_launches SET state = 'completed' WHERE instance_id = $1")
        .bind(&instance_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE instances SET status = 'suspended'::instance_status, \
             termination_reason = 'sleeping', wake_reason = 'timer', \
             sleep_until = to_timestamp($2::double precision / 1000) \
         WHERE instance_id = $1",
    )
    .bind(&instance_id)
    .bind(DUE as f64)
    .execute(pool)
    .await
    .unwrap();
    for (key, state) in records {
        sqlx::query(
            "INSERT INTO checkpoints (instance_id, checkpoint_id, state) VALUES ($1, $2, $3)",
        )
        .bind(&instance_id)
        .bind(key)
        .bind(state)
        .execute(pool)
        .await
        .unwrap();
    }
    instance_id
}

/// A run of `v1` parked until [`DUE`], with the records `records`, and a
/// runner that plays `v1` and `v2` as given.
async fn fixture(
    context: &TestContext,
    v1_script: Vec<Op>,
    v2_script: Vec<Op>,
    v2_steps: Value,
    records: &[(&str, Vec<u8>)],
) -> Fixture {
    let tenant_id = format!("run-upgrade-{}", Uuid::new_v4());
    let workflow = format!("workflow-{}", Uuid::new_v4().simple());
    let v1 = context
        .create_test_image(&tenant_id, &format!("{workflow}:1"))
        .await
        .to_string();
    let v2 = context
        .create_test_image(&tenant_id, &format!("{workflow}:2"))
        .await
        .to_string();
    let store = runtara_environment::image_registry::default_artifact_store(&context.data_dir);
    let v1_digest = store.put(b"version one").await.unwrap();
    let v2_digest = store.put(b"version two").await.unwrap();
    for (image, digest, metadata) in [
        (&v1, &v1_digest, steps(json!([]))),
        (&v2, &v2_digest, steps(v2_steps)),
    ] {
        sqlx::query("UPDATE images SET binary_digest = $2, metadata = $3 WHERE image_id = $1")
            .bind(image)
            .bind(digest.as_str())
            .bind(metadata)
            .execute(&context.pool)
            .await
            .unwrap();
    }
    let instance_id = parked_run(&context.pool, &tenant_id, &workflow, &v1, records).await;
    let runner = Scripted {
        mock: MockRunner::default(),
        scripts: HashMap::from([
            (v1_digest.as_str().to_owned(), v1_script),
            (v2_digest.as_str().to_owned(), v2_script),
        ]),
    };
    Fixture {
        upgrades: RunUpgrades::new(context.pool.clone(), Arc::new(runner), Arc::new(store)),
        pool: context.pool.clone(),
        tenant_id,
        workflow,
        v1,
        v2,
        instance_id,
    }
}

fn record(effect: &str) -> Vec<u8> {
    runtara_plug_durable::encode_value(effect, br#"{"~m":[["ok",true]]}"#)
}

fn side_effects() -> BTreeMap<String, bool> {
    BTreeMap::from([
        ("shop/get".into(), true),
        ("mail/send".into(), true),
        ("text/upper".into(), false),
    ])
}

impl Fixture {
    fn check(&self, decisions: BTreeMap<String, UpgradeDecision>) -> CheckRequest {
        CheckRequest {
            tenant_id: self.tenant_id.clone(),
            instance_id: self.instance_id.clone(),
            target_image_id: self.v2.clone(),
            side_effects: side_effects(),
            decisions,
        }
    }

    fn apply(
        &self,
        fingerprint: String,
        decisions: BTreeMap<String, UpgradeDecision>,
    ) -> ApplyRequest {
        ApplyRequest {
            tenant_id: self.tenant_id.clone(),
            instance_id: self.instance_id.clone(),
            target_image_id: self.v2.clone(),
            fingerprint,
            decisions,
            asked_by: Some("tester".into()),
            wake_delay: Duration::ZERO,
        }
    }

    async fn bound(&self) -> String {
        sqlx::query_scalar("SELECT image_id FROM instance_images WHERE instance_id = $1")
            .bind(&self.instance_id)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn record(&self, key: &str) -> Option<Vec<u8>> {
        sqlx::query_scalar(
            "SELECT state FROM checkpoints WHERE instance_id = $1 AND checkpoint_id = $2",
        )
        .bind(&self.instance_id)
        .bind(key)
        .fetch_optional(&self.pool)
        .await
        .unwrap()
    }
}

fn base_script() -> Vec<Op> {
    vec![Op::Step("fetch", "shop", "get"), Op::ParkAt(DUE)]
}

#[tokio::test]
async fn a_change_after_the_wait_passes_and_moves() {
    let context = TestContext::new().await.expect("context");
    let fixture = fixture(
        &context,
        base_script(),
        base_script(),
        json!([]),
        &[("fetch", record("Agent:shop/get"))],
    )
    .await;
    let check = fixture
        .upgrades
        .check(fixture.check(BTreeMap::new()))
        .await
        .unwrap();
    assert_eq!(check.verdict, Verdict::Pass, "{:?}", check.reasons);
    assert_eq!(
        texts(&check.baseline.as_ref().unwrap().wakes),
        [format!("at:{DUE}")]
    );
    let applied = fixture
        .upgrades
        .apply(fixture.apply(check.fingerprint, BTreeMap::new()))
        .await
        .unwrap();
    assert_eq!(applied.to_image_id, fixture.v2);
    assert!(!applied.woken);
    assert_eq!(fixture.bound().await, fixture.v2);
    let (from, to, asked_by): (String, String, Option<String>) = sqlx::query_as(
        "SELECT from_image_id, to_image_id, asked_by FROM instance_rebinds WHERE id = $1",
    )
    .bind(applied.rebind_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        (from, to, asked_by.as_deref()),
        (fixture.v1.clone(), fixture.v2.clone(), Some("tester"))
    );
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM instance_events \
         WHERE instance_id = $1 AND subtype = 'instance_rebound'",
    )
    .bind(&fixture.instance_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(events, 1);
    let history = fixture
        .upgrades
        .history(&fixture.tenant_id, &fixture.instance_id)
        .await
        .unwrap();
    assert_eq!(history.len(), 1);
    assert!(history[0].from_image_name.ends_with(":1"));
    assert!(history[0].to_image_name.ends_with(":2"));
    assert_eq!(history[0].asked_by.as_deref(), Some("tester"));
}

#[tokio::test]
async fn a_new_side_effect_needs_a_decision_and_a_skip_moves_it() {
    let context = TestContext::new().await.expect("context");
    let fixture = fixture(
        &context,
        base_script(),
        vec![
            Op::Step("fetch", "shop", "get"),
            Op::Step("shout", "text", "upper"),
            Op::Step("notify", "mail", "send"),
            Op::ParkAt(DUE),
        ],
        json!([
            {"stepId": "shout", "kind": "Agent", "effect": "text/upper"},
            {"stepId": "notify", "kind": "Agent", "effect": "mail/send", "resultUsed": false}
        ]),
        &[("fetch", record("Agent:shop/get"))],
    )
    .await;
    let check = fixture
        .upgrades
        .check(fixture.check(BTreeMap::new()))
        .await
        .unwrap();
    assert_eq!(check.verdict, Verdict::Decision, "{:?}", check.reasons);
    let needed = &check.decisions[0];
    assert_eq!(
        (needed.key.as_str(), needed.capability.as_str()),
        ("notify", "mail/send")
    );
    assert_eq!(texts(&needed.choices), ["run", "skip", "map", "stay"]);
    // A move is refused until the step is decided (even with the check's fingerprint).
    let refused = fixture
        .upgrades
        .apply(fixture.apply(check.fingerprint.clone(), BTreeMap::new()))
        .await
        .unwrap_err();
    assert!(
        matches!(refused, runtara_environment::Error::InvalidRequest(_)),
        "{refused}"
    );
    let skip = BTreeMap::from([("notify".to_owned(), UpgradeDecision::Skip)]);
    let decided = fixture
        .upgrades
        .check(fixture.check(skip.clone()))
        .await
        .unwrap();
    assert_eq!(decided.verdict, Verdict::Pass, "{:?}", decided.reasons);
    fixture
        .upgrades
        .apply(fixture.apply(decided.fingerprint, skip))
        .await
        .unwrap();
    let skipped = fixture.record("notify").await.expect("a skipped record");
    let skipped = runtara_plug_durable::decode_record(&skipped).unwrap();
    assert_eq!(skipped.kind, runtara_plug_durable::RecordKind::Skipped);
    assert_eq!(skipped.meta, "Agent:mail/send");
    // The pure step the target added was computed in the check, and is not
    // written to the run.
    assert!(fixture.record("shout").await.is_none());
    assert_eq!(fixture.bound().await, fixture.v2);
}

#[tokio::test]
async fn a_renamed_step_takes_its_old_record() {
    let context = TestContext::new().await.expect("context");
    let fixture = fixture(
        &context,
        vec![
            Op::Step("fetch", "shop", "get"),
            Op::Step("send-welcome", "mail", "send"),
            Op::ParkAt(DUE),
        ],
        vec![
            Op::Step("fetch", "shop", "get"),
            Op::Step("welcome-email", "mail", "send"),
            Op::ParkAt(DUE),
        ],
        json!([{
            "stepId": "welcome-email",
            "kind": "Agent",
            "name": "Welcome email",
            "effect": "mail/send"
        }]),
        &[
            ("fetch", record("Agent:shop/get")),
            ("send-welcome", record("Agent:mail/send")),
        ],
    )
    .await;
    let check = fixture
        .upgrades
        .check(fixture.check(BTreeMap::new()))
        .await
        .unwrap();
    assert_eq!(check.verdict, Verdict::Decision);
    // The step is named as the target names it; the record it could take,
    // by the step and version that made it.
    assert_eq!(
        check.decisions[0].step_name.as_deref(),
        Some("Welcome email")
    );
    let from = &check.decisions[0].map_from[0];
    assert_eq!(
        (from.step_id.as_deref(), from.version),
        (Some("send-welcome"), 1)
    );
    assert_eq!(
        check.decisions[0]
            .map_from
            .iter()
            .map(|record| record.key.as_str())
            .collect::<Vec<_>>(),
        ["send-welcome"]
    );
    // Its value is read: it may not be skipped.
    assert_eq!(texts(&check.decisions[0].choices), ["run", "map", "stay"]);
    let map = BTreeMap::from([(
        "welcome-email".to_owned(),
        UpgradeDecision::Map {
            from: "send-welcome".into(),
        },
    )]);
    let decided = fixture
        .upgrades
        .check(fixture.check(map.clone()))
        .await
        .unwrap();
    assert_eq!(decided.verdict, Verdict::Pass, "{:?}", decided.reasons);
    fixture
        .upgrades
        .apply(fixture.apply(decided.fingerprint, map))
        .await
        .unwrap();
    assert_eq!(
        fixture.record("welcome-email").await,
        Some(record("Agent:mail/send"))
    );
    assert!(fixture.record("send-welcome").await.is_none());
}

#[tokio::test]
async fn a_step_run_on_wake_wakes_the_run() {
    let context = TestContext::new().await.expect("context");
    let fixture = fixture(
        &context,
        base_script(),
        vec![
            Op::Step("fetch", "shop", "get"),
            Op::Step("notify", "mail", "send"),
            Op::ParkAt(DUE),
        ],
        json!([{"stepId": "notify", "kind": "Agent", "effect": "mail/send"}]),
        &[("fetch", record("Agent:shop/get"))],
    )
    .await;
    let run = BTreeMap::from([("notify".to_owned(), UpgradeDecision::Run)]);
    let check = fixture
        .upgrades
        .check(fixture.check(run.clone()))
        .await
        .unwrap();
    assert_eq!(check.verdict, Verdict::Warn, "{:?}", check.reasons);
    let applied = fixture
        .upgrades
        .apply(fixture.apply(check.fingerprint, run))
        .await
        .unwrap();
    assert!(applied.woken);
    let due: bool =
        sqlx::query_scalar("SELECT sleep_until <= NOW() FROM instances WHERE instance_id = $1")
            .bind(&fixture.instance_id)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert!(due);
}

#[tokio::test]
async fn the_call_the_run_was_making_is_where_it_is() {
    let context = TestContext::new().await.expect("context");
    // Parked in a call (a child run, a call under way): the run's own
    // version reaches it with no record, and so does the target.
    let script = vec![
        Op::Step("fetch", "shop", "get"),
        Op::Step("charge", "mail", "send"),
    ];
    let fixture = fixture(
        &context,
        script.clone(),
        script,
        json!([]),
        &[("fetch", record("Agent:shop/get"))],
    )
    .await;
    let check = fixture
        .upgrades
        .check(fixture.check(BTreeMap::new()))
        .await
        .unwrap();
    assert_eq!(check.verdict, Verdict::Pass, "{:?}", check.reasons);
    assert_eq!(texts(&check.target.unwrap().wakes), ["call:charge"]);
}

/// Parked on two calls of parallel bodies: both are found, and a target
/// that makes only one of them parks elsewhere.
#[tokio::test]
async fn every_call_the_run_was_making_in_parallel_is_compared() {
    let context = TestContext::new().await.expect("context");
    let both = vec![
        Op::Step("fetch", "shop", "get"),
        Op::Step("charge", "mail", "send"),
        Op::Step("ship", "shop", "get"),
    ];
    let fixture = fixture(
        &context,
        both.clone(),
        both,
        json!([]),
        &[("fetch", record("Agent:shop/get"))],
    )
    .await;
    let check = fixture
        .upgrades
        .check(fixture.check(BTreeMap::new()))
        .await
        .unwrap();
    assert_eq!(check.verdict, Verdict::Pass, "{:?}", check.reasons);
    assert_eq!(
        texts(&check.baseline.as_ref().unwrap().wakes),
        ["call:charge", "call:ship"]
    );

    let one = fixture_with_target(
        &context,
        vec![
            Op::Step("fetch", "shop", "get"),
            Op::Step("charge", "mail", "send"),
            Op::Step("ship", "shop", "get"),
        ],
        vec![
            Op::Step("fetch", "shop", "get"),
            Op::Step("charge", "mail", "send"),
        ],
    )
    .await;
    let check = one
        .upgrades
        .check(one.check(BTreeMap::new()))
        .await
        .unwrap();
    assert_eq!(check.verdict, Verdict::Warn, "{:?}", check.reasons);
    assert_eq!(texts(&check.target.unwrap().wakes), ["call:charge"]);
}

async fn fixture_with_target(context: &TestContext, v1: Vec<Op>, v2: Vec<Op>) -> Fixture {
    fixture(
        context,
        v1,
        v2,
        json!([]),
        &[("fetch", record("Agent:shop/get"))],
    )
    .await
}

#[tokio::test]
async fn a_wait_renamed_parks_elsewhere() {
    let context = TestContext::new().await.expect("context");
    let fixture = fixture(
        &context,
        vec![Op::Step("fetch", "shop", "get"), Op::Signal("approve_w")],
        vec![Op::Step("fetch", "shop", "get"), Op::Signal("review_w")],
        json!([]),
        &[("fetch", record("Agent:shop/get"))],
    )
    .await;
    sqlx::query(
        "INSERT INTO instance_input_requests (instance_id, tenant_id, request_id, signal_id, \
             spec, state) \
         VALUES ($1, $2, repeat('a', 64), 'approve_w', '{}', 'open')",
    )
    .bind(&fixture.instance_id)
    .bind(&fixture.tenant_id)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let check = fixture
        .upgrades
        .check(fixture.check(BTreeMap::new()))
        .await
        .unwrap();
    assert_eq!(check.verdict, Verdict::Warn, "{:?}", check.reasons);
    assert_eq!(texts(&check.baseline.unwrap().wakes), ["signal:approve_w"]);
    assert_eq!(texts(&check.target.unwrap().wakes), ["signal:review_w"]);
    // Moving a run whose target parks elsewhere wakes it immediately so it
    // re-parks on the target's waits instead of staying stranded.
    let applied = fixture
        .upgrades
        .apply(fixture.apply(check.fingerprint, BTreeMap::new()))
        .await
        .unwrap();
    assert!(applied.woken);
}

#[tokio::test]
async fn an_acknowledged_pause_signal_does_not_block_upgrading_a_paused_run() {
    let context = TestContext::new().await.expect("context");
    let fixture = fixture(
        &context,
        base_script(),
        base_script(),
        json!([]),
        &[("fetch", record("Agent:shop/get"))],
    )
    .await;
    // Simulate a run paused via `handle_pause_instance`: suspended with no
    // termination/wake reason and an acknowledged `'pause'` row in
    // `pending_signals`.
    sqlx::query(
        "UPDATE instances SET termination_reason = NULL, wake_reason = NULL, sleep_until = NULL \
         WHERE instance_id = $1",
    )
    .bind(&fixture.instance_id)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO pending_signals (instance_id, signal_type, payload, created_at, acknowledged_at) \
         VALUES ($1, 'pause', ''::bytea, NOW(), NOW())",
    )
    .bind(&fixture.instance_id)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let check = fixture
        .upgrades
        .check(fixture.check(BTreeMap::new()))
        .await
        .unwrap();
    assert!(check.paused);
    assert_eq!(check.verdict, Verdict::Pass, "{:?}", check.reasons);
    let applied = fixture
        .upgrades
        .apply(fixture.apply(check.fingerprint, BTreeMap::new()))
        .await
        .unwrap();
    assert!(!applied.woken);
}

#[tokio::test]
async fn a_run_that_changed_since_its_check_is_not_moved() {
    let context = TestContext::new().await.expect("context");
    let fixture = fixture(
        &context,
        base_script(),
        base_script(),
        json!([]),
        &[("fetch", record("Agent:shop/get"))],
    )
    .await;
    let check = fixture
        .upgrades
        .check(fixture.check(BTreeMap::new()))
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checkpoints (instance_id, checkpoint_id, state) VALUES ($1, 'more', '')",
    )
    .bind(&fixture.instance_id)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let refused = fixture
        .upgrades
        .apply(fixture.apply(check.fingerprint, BTreeMap::new()))
        .await
        .unwrap_err();
    assert!(
        matches!(refused, runtara_environment::Error::Conflict(_)),
        "{refused}"
    );
    assert_eq!(fixture.bound().await, fixture.v1);
}

#[tokio::test]
async fn a_run_that_is_not_parked_is_refused() {
    let context = TestContext::new().await.expect("context");
    let fixture = fixture(&context, base_script(), base_script(), json!([]), &[]).await;
    sqlx::query("UPDATE instances SET status = 'running'::instance_status WHERE instance_id = $1")
        .bind(&fixture.instance_id)
        .execute(&fixture.pool)
        .await
        .unwrap();
    let check = fixture
        .upgrades
        .check(fixture.check(BTreeMap::new()))
        .await
        .unwrap();
    assert_eq!(check.verdict, Verdict::Refused);
    assert!(check.reasons[0].contains("running"), "{:?}", check.reasons);
}

#[tokio::test]
async fn a_run_about_to_wake_is_refused() {
    let context = TestContext::new().await.expect("context");
    let fixture = fixture(&context, base_script(), base_script(), json!([]), &[]).await;
    sqlx::query("UPDATE instances SET sleep_until = NOW() WHERE instance_id = $1")
        .bind(&fixture.instance_id)
        .execute(&fixture.pool)
        .await
        .unwrap();
    let check = fixture
        .upgrades
        .check(fixture.check(BTreeMap::new()))
        .await
        .unwrap();
    assert_eq!(check.verdict, Verdict::Refused);
    assert!(check.reasons[0].contains("about to wake"));
}

#[tokio::test]
async fn another_workflows_image_is_refused() {
    let context = TestContext::new().await.expect("context");
    let fixture = fixture(&context, base_script(), base_script(), json!([]), &[]).await;
    let other = context
        .create_test_image(&fixture.tenant_id, "another-workflow:1")
        .await
        .to_string();
    let mut request = fixture.check(BTreeMap::new());
    request.target_image_id = other;
    let check = fixture.upgrades.check(request).await.unwrap();
    assert_eq!(check.verdict, Verdict::Refused);
    assert!(check.reasons[0].contains("another workflow"));
}

/// A workflow whose version 2 adds a step nothing reads, and three runs of
/// version 1 parked before it.
async fn three_runs(context: &TestContext) -> (Fixture, Vec<String>) {
    let fixture = fixture(
        context,
        base_script(),
        vec![
            Op::Step("fetch", "shop", "get"),
            Op::Step("notify", "mail", "send"),
            Op::ParkAt(DUE),
        ],
        json!([{"stepId": "notify", "kind": "Agent", "effect": "mail/send", "resultUsed": false}]),
        &[("fetch", record("Agent:shop/get"))],
    )
    .await;
    let mut runs = vec![fixture.instance_id.clone()];
    for _ in 0..2 {
        runs.push(
            parked_run(
                &fixture.pool,
                &fixture.tenant_id,
                &fixture.workflow,
                &fixture.v1,
                &[("fetch", record("Agent:shop/get"))],
            )
            .await,
        );
    }
    runs.sort();
    (fixture, runs)
}

fn jobs(fixture: &Fixture) -> runtara_environment::run_upgrade_jobs::RunUpgradeJobs {
    runtara_environment::run_upgrade_jobs::RunUpgradeJobs::new(
        fixture.pool.clone(),
        fixture.upgrades.clone(),
    )
}

async fn bound_to(pool: &PgPool, instance_id: &str) -> String {
    sqlx::query_scalar("SELECT image_id FROM instance_images WHERE instance_id = $1")
        .bind(instance_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_job_moves_every_run_the_header_decides_for() {
    use runtara_dsl::OnUpgrade;
    let context = TestContext::new().await.expect("context");
    let (fixture, runs) = three_runs(&context).await;
    let jobs = jobs(&fixture);
    let job = jobs
        .start(
            &fixture.tenant_id,
            &fixture.workflow,
            2,
            &fixture.v2,
            Some(OnUpgrade::Skip),
            Some("tester".into()),
        )
        .await
        .unwrap();
    // One job at a time works on a workflow's runs.
    let second = jobs
        .start(
            &fixture.tenant_id,
            &fixture.workflow,
            2,
            &fixture.v2,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(second, runtara_environment::Error::Conflict(_)),
        "{second}"
    );
    assert!(
        jobs.work(&fixture.tenant_id, &side_effects())
            .await
            .unwrap()
    );
    let view = jobs
        .get(&fixture.tenant_id, job.id, &Default::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(view.job.state, UpgradeJobState::Done);
    assert_eq!(
        (view.job.checked, view.job.moved, view.job.stayed),
        (3, 3, 0)
    );
    for run in &runs {
        assert_eq!(bound_to(&fixture.pool, run).await, fixture.v2);
    }
    // Nothing is left for it.
    assert!(
        !jobs
            .work(&fixture.tenant_id, &side_effects())
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn a_run_needing_a_decision_the_header_does_not_make_stays() {
    let context = TestContext::new().await.expect("context");
    let (fixture, runs) = three_runs(&context).await;
    let jobs = jobs(&fixture);
    let job = jobs
        .start(
            &fixture.tenant_id,
            &fixture.workflow,
            2,
            &fixture.v2,
            None,
            None,
        )
        .await
        .unwrap();
    jobs.work(&fixture.tenant_id, &side_effects())
        .await
        .unwrap();
    let view = jobs
        .get(&fixture.tenant_id, job.id, &Default::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!((view.job.moved, view.job.stayed), (0, 3));
    assert!(
        view.runs
            .iter()
            .all(|run| run.verdict == Verdict::Decision && !run.moved)
    );
    for run in &runs {
        assert_eq!(bound_to(&fixture.pool, run).await, fixture.v1);
    }
}

#[tokio::test]
async fn a_job_wakes_the_runs_it_runs_a_step_for_apart() {
    use runtara_dsl::OnUpgrade;
    let context = TestContext::new().await.expect("context");
    let (fixture, runs) = three_runs(&context).await;
    let jobs = jobs(&fixture);
    jobs.start(
        &fixture.tenant_id,
        &fixture.workflow,
        2,
        &fixture.v2,
        Some(OnUpgrade::Run),
        None,
    )
    .await
    .unwrap();
    jobs.work(&fixture.tenant_id, &side_effects())
        .await
        .unwrap();
    let mut wakes: Vec<f64> = Vec::new();
    for run in &runs {
        wakes.push(
            sqlx::query_scalar(
                "SELECT extract(epoch FROM sleep_until)::double precision FROM instances \
                 WHERE instance_id = $1",
            )
            .bind(run)
            .fetch_one(&fixture.pool)
            .await
            .unwrap(),
        );
    }
    wakes.sort_by(f64::total_cmp);
    assert!(wakes[2] - wakes[0] >= 0.4, "{wakes:?}");
}

#[tokio::test]
async fn a_header_that_pins_its_runs_starts_no_job() {
    use runtara_dsl::OnUpgrade;
    let context = TestContext::new().await.expect("context");
    let (fixture, _) = three_runs(&context).await;
    let pinned = jobs(&fixture)
        .start(
            &fixture.tenant_id,
            &fixture.workflow,
            2,
            &fixture.v2,
            Some(OnUpgrade::Pin),
            None,
        )
        .await
        .unwrap_err();
    assert!(pinned.to_string().contains("pins"), "{pinned}");
}

#[tokio::test]
async fn the_runs_an_upgrade_could_move_are_listed_a_page_at_a_time() {
    let context = TestContext::new().await.expect("context");
    let (fixture, runs) = three_runs(&context).await;
    let first = fixture
        .upgrades
        .upgradable(&fixture.tenant_id, &fixture.workflow, &fixture.v2, None, 2)
        .await
        .unwrap();
    assert_eq!(
        first
            .runs
            .iter()
            .map(|run| run.instance_id.clone())
            .collect::<Vec<_>>(),
        runs[..2]
    );
    assert_eq!(first.runs[0].version, 1);
    assert_eq!(
        first.runs[0].termination_reason.as_deref(),
        Some("sleeping")
    );
    assert!(!first.runs[0].paused);
    // The first page counts them all; no run is about to wake.
    assert_eq!(first.total, Some(3));
    assert!(first.runs.iter().all(|run| !run.wakes_soon));
    let next = fixture
        .upgrades
        .upgradable(
            &fixture.tenant_id,
            &fixture.workflow,
            &fixture.v2,
            first.next_after.as_deref(),
            2,
        )
        .await
        .unwrap();
    assert_eq!(next.runs.len(), 1);
    assert_eq!(next.next_after, None);
    assert_eq!(next.total, None);
    // A run on the target, or not parked, is not listed.
    sqlx::query("UPDATE instance_images SET image_id = $2 WHERE instance_id = $1")
        .bind(&runs[0])
        .bind(&fixture.v2)
        .execute(&fixture.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE instances SET status = 'running'::instance_status WHERE instance_id = $1")
        .bind(&runs[1])
        .execute(&fixture.pool)
        .await
        .unwrap();
    let left = fixture
        .upgrades
        .upgradable(&fixture.tenant_id, &fixture.workflow, &fixture.v2, None, 10)
        .await
        .unwrap();
    assert_eq!(left.runs.len(), 1);
    assert_eq!(left.runs[0].instance_id, runs[2]);
    assert_eq!(left.total, Some(1));
    // A run whose wake the scheduler claimed is about to wake.
    sqlx::query(
        "UPDATE instances SET wake_claimed_until = now() + interval '1 minute' \
         WHERE instance_id = $1",
    )
    .bind(&runs[2])
    .execute(&fixture.pool)
    .await
    .unwrap();
    let claimed = fixture
        .upgrades
        .upgradable(&fixture.tenant_id, &fixture.workflow, &fixture.v2, None, 10)
        .await
        .unwrap();
    assert!(claimed.runs[0].wakes_soon);
}

#[tokio::test]
async fn a_jobs_runs_are_listed_a_page_at_a_time_and_by_what_it_did() {
    use runtara_dsl::OnUpgrade;
    let context = TestContext::new().await.expect("context");
    let (fixture, runs) = three_runs(&context).await;
    sqlx::query("UPDATE instances SET run_label = 'order-7' WHERE instance_id = $1")
        .bind(&runs[0])
        .execute(&fixture.pool)
        .await
        .unwrap();
    let jobs = jobs(&fixture);
    let job = jobs
        .start(
            &fixture.tenant_id,
            &fixture.workflow,
            2,
            &fixture.v2,
            Some(OnUpgrade::Skip),
            None,
        )
        .await
        .unwrap();
    jobs.work(&fixture.tenant_id, &side_effects())
        .await
        .unwrap();
    let page = |after: Option<String>, moved: Option<bool>| {
        runtara_environment::run_upgrade_jobs::JobRunsPage {
            after,
            limit: Some(2),
            moved,
        }
    };
    let first = jobs
        .get(&fixture.tenant_id, job.id, &page(None, None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.runs.len(), 2);
    let next = jobs
        .get(
            &fixture.tenant_id,
            job.id,
            &page(first.next_after.clone(), None),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next.runs.len(), 1);
    assert_eq!(next.next_after, None);
    let mut listed: Vec<String> = first
        .runs
        .iter()
        .chain(&next.runs)
        .map(|run| run.instance_id.clone())
        .collect();
    listed.sort();
    assert_eq!(listed, runs);
    let labelled = first
        .runs
        .iter()
        .chain(&next.runs)
        .find(|run| run.instance_id == runs[0])
        .unwrap();
    assert_eq!(labelled.run_label.as_deref(), Some("order-7"));
    assert!(labelled.run_created_at.is_some());
    // Only the runs it moved, or only those that stay.
    let stayed = jobs
        .get(&fixture.tenant_id, job.id, &page(None, Some(false)))
        .await
        .unwrap()
        .unwrap();
    assert!(stayed.runs.is_empty());
    let moved = jobs
        .get(&fixture.tenant_id, job.id, &page(None, Some(true)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(moved.runs.len(), 2);
    // A cursor that is not one is refused.
    let refused = jobs
        .get(
            &fixture.tenant_id,
            job.id,
            &page(Some("not-a-cursor".into()), None),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(refused, runtara_environment::Error::InvalidRequest(_)),
        "{refused}"
    );
}

#[tokio::test]
async fn a_workflows_jobs_are_listed_latest_first() {
    use runtara_dsl::OnUpgrade;
    let context = TestContext::new().await.expect("context");
    let (fixture, _) = three_runs(&context).await;
    let jobs = jobs(&fixture);
    let first = jobs
        .start(
            &fixture.tenant_id,
            &fixture.workflow,
            2,
            &fixture.v2,
            None,
            None,
        )
        .await
        .unwrap();
    jobs.cancel(&fixture.tenant_id, first.id).await.unwrap();
    let second = jobs
        .start(
            &fixture.tenant_id,
            &fixture.workflow,
            2,
            &fixture.v2,
            Some(OnUpgrade::Skip),
            None,
        )
        .await
        .unwrap();
    let listed = jobs
        .list(&fixture.tenant_id, &fixture.workflow, 10)
        .await
        .unwrap();
    assert_eq!(
        listed.iter().map(|job| job.id).collect::<Vec<_>>(),
        [second.id, first.id]
    );
    assert_eq!(listed[1].state, UpgradeJobState::Cancelled);
    assert!(
        jobs.list(&fixture.tenant_id, "another-workflow", 10)
            .await
            .unwrap()
            .is_empty()
    );
}

/// A run the runner never finishes replaying for the target is tried a few
/// times, then stays: the job goes on and ends.
#[tokio::test]
async fn a_run_that_always_fails_to_replay_stays_and_the_job_ends() {
    use runtara_environment::run_upgrade_jobs::MAX_RUN_ATTEMPTS;
    let context = TestContext::new().await.expect("context");
    let fixture = fixture(
        &context,
        base_script(),
        Vec::new(),
        json!([]),
        &[("fetch", record("Agent:shop/get"))],
    )
    .await;
    let jobs = jobs(&fixture);
    let job = jobs
        .start(
            &fixture.tenant_id,
            &fixture.workflow,
            2,
            &fixture.v2,
            None,
            None,
        )
        .await
        .unwrap();
    let mut passes = 0;
    loop {
        passes += 1;
        assert!(passes <= 10, "the job never ended");
        // A failed attempt is an error of the pass; the job goes on later.
        let _ = jobs.work(&fixture.tenant_id, &side_effects()).await;
        let view = jobs
            .get(&fixture.tenant_id, job.id, &Default::default())
            .await
            .unwrap()
            .unwrap();
        if view.job.state == UpgradeJobState::Done {
            assert_eq!((view.job.moved, view.job.stayed), (0, 1), "{view:#?}");
            assert!(
                view.runs[0]
                    .reasons
                    .iter()
                    .any(|reason| reason.contains("gave up")),
                "{view:#?}"
            );
            break;
        }
    }
    assert_eq!(passes, MAX_RUN_ATTEMPTS as usize);
    assert_eq!(fixture.bound().await, fixture.v1);
}

/// A timer's wake the scheduler claimed and has not launched yet: the claim
/// moved the run's wake to its lease, so it reads as parked, and it is about
/// to wake. A move is refused until the claim lapses.
#[tokio::test]
async fn a_run_whose_wake_was_claimed_is_refused() {
    use runtara_core::persistence::Persistence;
    let context = TestContext::new().await.expect("context");
    let fixture = fixture(
        &context,
        base_script(),
        base_script(),
        json!([]),
        &[("fetch", record("Agent:shop/get"))],
    )
    .await;
    sqlx::query(
        "UPDATE instances SET sleep_until = NOW() - INTERVAL '1 second' WHERE instance_id = $1",
    )
    .bind(&fixture.instance_id)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let store = runtara_store_postgres::PostgresPersistence::new(fixture.pool.clone());
    let claimed = store
        .claim_sleeping_instances_due_of(
            100,
            chrono::Utc::now() + chrono::Duration::seconds(30),
            Some(std::slice::from_ref(&fixture.tenant_id)),
        )
        .await
        .unwrap();
    assert!(
        claimed
            .iter()
            .any(|record| record.instance_id == fixture.instance_id)
    );
    let check = fixture
        .upgrades
        .check(fixture.check(BTreeMap::new()))
        .await
        .unwrap();
    assert_eq!(check.verdict, Verdict::Refused, "{:?}", check.reasons);
    assert!(check.reasons[0].contains("claimed"), "{:?}", check.reasons);
}

/// A run of a version compiled before a call under way could be replayed,
/// parked on two calls of parallel bodies: its replay ends at the first, so
/// the check cannot compare the other, and fails, saying why.
#[tokio::test]
async fn a_run_whose_runtime_replays_only_its_first_call_under_way_fails() {
    let context = TestContext::new().await.expect("context");
    let fixture = fixture(
        &context,
        vec![
            Op::OldRuntime,
            Op::Step("fetch", "shop", "get"),
            Op::Step("charge", "mail", "send"),
            Op::Step("ship", "shop", "get"),
        ],
        vec![
            Op::Step("fetch", "shop", "get"),
            Op::Step("charge", "mail", "send"),
            Op::Step("ship", "shop", "get"),
        ],
        json!([]),
        &[("fetch", record("Agent:shop/get"))],
    )
    .await;
    for op_hash in ["charge-op", "ship-op"] {
        sqlx::query(
            "INSERT INTO instance_agent_continuations (instance_id, op_hash, attempt, state) \
             VALUES ($1, $2, 1, '')",
        )
        .bind(&fixture.instance_id)
        .bind(op_hash)
        .execute(&fixture.pool)
        .await
        .unwrap();
    }
    let check = fixture
        .upgrades
        .check(fixture.check(BTreeMap::new()))
        .await
        .unwrap();
    assert_eq!(check.verdict, Verdict::Fail, "{:?}", check.reasons);
    assert!(check.reasons[0].contains("2 calls"), "{:?}", check.reasons);
    assert!(check.decisions.is_empty());
}

#[tokio::test]
async fn an_accepted_signal_carries_note_safe_actor_and_accepted_at_across_upgrade_check() {
    use std::sync::Mutex;
    struct InspectRunner {
        mock: MockRunner,
        seen: Arc<Mutex<Vec<RuntimeInputState>>>,
    }
    #[async_trait]
    impl Runner for InspectRunner {
        fn runner_type(&self) -> &'static str {
            "inspect"
        }
        async fn shadow_elsewhere(&self, run: ShadowRun) -> Option<Result<ShadowEnd, String>> {
            let state = run.host.poll_input("approve_w".into()).await.unwrap();
            self.seen.lock().unwrap().push(state);
            Some(Ok(ShadowEnd::Parked(vec![Wake::At(DUE)])))
        }
        async fn try_launch_detached(
            &self,
            options: &LaunchOptions,
        ) -> runtara_environment::runner::Result<RunnerHandle> {
            self.mock.try_launch_detached(options).await
        }
        async fn is_running(&self, handle: &RunnerHandle) -> bool {
            self.mock.is_running(handle).await
        }
        async fn stop(&self, handle: &RunnerHandle) -> runtara_environment::runner::Result<()> {
            self.mock.stop(handle).await
        }
        async fn schedule_abort(
            &self,
            handle: &RunnerHandle,
            deadline: tokio::time::Instant,
        ) -> runtara_environment::runner::Result<bool> {
            self.mock.schedule_abort(handle, deadline).await
        }
        async fn collect_result(
            &self,
            handle: &RunnerHandle,
        ) -> (Option<Value>, Option<String>, ContainerMetrics) {
            self.mock.collect_result(handle).await
        }
    }

    let context = TestContext::new().await.expect("context");
    let tenant_id = format!("run-upgrade-meta-{}", Uuid::new_v4());
    let workflow = format!("workflow-{}", Uuid::new_v4().simple());
    let v1 = context
        .create_test_image(&tenant_id, &format!("{workflow}:1"))
        .await
        .to_string();
    let v2 = context
        .create_test_image(&tenant_id, &format!("{workflow}:2"))
        .await
        .to_string();
    let store = runtara_environment::image_registry::default_artifact_store(&context.data_dir);
    let digest = store.put(b"meta-artifact").await.unwrap();
    for image in [&v1, &v2] {
        sqlx::query("UPDATE images SET binary_digest = $2, metadata = $3 WHERE image_id = $1")
            .bind(image)
            .bind(digest.as_str())
            .bind(steps(json!([])))
            .execute(&context.pool)
            .await
            .unwrap();
    }
    let instance_id = parked_run(&context.pool, &tenant_id, &workflow, &v1, &[]).await;
    let acceptance_context = serde_json::to_vec(&json!({
        "source": "user",
        "principal": "user-42",
        "scope": {
            "tenantId": "secret-tenant",
            "userId": "user-42",
            "name": "Bob",
            "email": "bob@example.com"
        },
        "caller_payload": {"secret": "do-not-leak"}
    }))
    .unwrap();
    sqlx::query(
        "INSERT INTO instance_input_requests (
            instance_id, tenant_id, request_id, signal_id, spec, state,
            receipt_id, operation_id, accepted_payload, accepted_at,
            note, answered_by, acceptance_context, wake_pending
        ) VALUES (
            $1, $2, repeat('b', 64), 'approve_w', '{}', 'accepted',
            '11111111-1111-1111-1111-111111111111'::uuid, 'op-upgrade-meta-1',
            $3, '2026-12-14T13:00:00Z'::timestamptz, 'LGTM', 'user-42', $4, FALSE
        )",
    )
    .bind(&instance_id)
    .bind(&tenant_id)
    .bind(br#"{"decision":"approve"}"#.as_slice())
    .bind(&acceptance_context)
    .execute(&context.pool)
    .await
    .unwrap();

    let seen = Arc::new(Mutex::new(Vec::new()));
    let runner = InspectRunner {
        mock: MockRunner::default(),
        seen: seen.clone(),
    };
    let upgrades = RunUpgrades::new(context.pool.clone(), Arc::new(runner), Arc::new(store));
    let check = upgrades
        .check(CheckRequest {
            tenant_id,
            instance_id,
            target_image_id: v2,
            side_effects: side_effects(),
            decisions: BTreeMap::new(),
        })
        .await
        .unwrap();
    assert_eq!(check.verdict, Verdict::Pass, "{:?}", check.reasons);
    let states = seen.lock().unwrap();
    assert_eq!(states.len(), 2);
    for state in states.iter() {
        assert_eq!(
            state,
            &RuntimeInputState::Accepted(AcceptedInput {
                payload: br#"{"decision":"approve"}"#.to_vec(),
                note: Some("LGTM".into()),
                answered_by: Some(InputActor {
                    id: "user-42".into(),
                    name: Some("Bob".into()),
                    email: Some("bob@example.com".into()),
                }),
                accepted_at: Some("2026-12-14T13:00:00+00:00".into()),
            })
        );
    }
}

#[tokio::test]
async fn upgrade_check_ignores_and_apply_clears_capture_checkpoints() {
    let context = TestContext::new().await.unwrap();
    let fix = fixture(
        &context,
        vec![Op::Step("order", "shop", "get"), Op::Signal("approve_w")],
        vec![Op::Step("order", "shop", "get"), Op::Signal("approve_w")],
        json!([
            {"stepId": "order", "kind": "Agent", "effect": "shop/get", "resultUsed": true}
        ]),
        &[
            ("order", record("Agent:shop/get")),
            (
                "_c",
                runtara_plug_durable::encode_capture(
                    br#"{"branch":0,"pc":1,"path":[],"values":[]}"#,
                ),
            ),
            (
                "branch_c",
                runtara_plug_durable::encode_capture(
                    br#"{"branch":1,"pc":2,"path":[],"values":[]}"#,
                ),
            ),
        ],
    )
    .await;

    let check = fix
        .upgrades
        .check(fix.check(BTreeMap::new()))
        .await
        .unwrap();
    assert_eq!(check.verdict, Verdict::Pass, "{:?}", check.reasons);
    assert!(
        check.orphaned.is_empty(),
        "capture checkpoints must never appear as orphaned records: {:?}",
        check.orphaned
    );

    fix.upgrades
        .apply(fix.apply(check.fingerprint, BTreeMap::new()))
        .await
        .unwrap();

    let remaining: Vec<String> = sqlx::query_scalar(
        "SELECT checkpoint_id FROM checkpoints WHERE instance_id = $1 ORDER BY checkpoint_id",
    )
    .bind(&fix.instance_id)
    .fetch_all(&fix.pool)
    .await
    .unwrap();
    assert_eq!(
        remaining,
        vec!["order".to_string()],
        "apply must clear all Kind::Capture rows while preserving step records"
    );
}

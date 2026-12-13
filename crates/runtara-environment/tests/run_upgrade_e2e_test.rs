// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Upgrading a parked run, end to end: Runtara Lisp workflows compiled as
//! deploy compiles them, run on the provider runner over a real
//! `runtara-executor` and `runtara-run` (`runtara-test-runner`), with the
//! real database as persistence.
//!
//! A run of version 1 is launched and parks on a delay. Its upgrade is
//! checked against other versions (each check replays both images on the
//! runner, in the check's locked-down launch), and moved onto one; it is
//! then launched again on that version, as the wake scheduler would, and
//! carries on from its records.
//!
//! Needs the built components (`scripts/build-agent-components.sh`:
//! `RUNTARA_AGENT_COMPONENTS_DIR`, else `target/wasm32-wasip2/release`),
//! `runtara-run` built beside the test binary (`cargo build -p
//! runtara-run`), and `TEST_ENVIRONMENT_DATABASE_URL`.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use runtara_artifact_store::Digest;
use runtara_core::domain::InstanceStatus;
use runtara_core::persistence::Persistence;
use runtara_environment::launch_queue::LaunchKind;
use runtara_environment::run_upgrade::{
    ApplyRequest, CheckRequest, RunUpgrades, UpgradeCheck, UpgradeDecision, Verdict,
};
use runtara_environment::runner::{HostServices, LaunchOptions, Runner};
use runtara_store_postgres::PostgresPersistence;
use runtara_test_runner::{Settings, TestRunner};
use runtara_workflows::compile_request::{LispCompilationInput, compile_lisp_workflow_direct};
use serde_json::{Value, json};
use uuid::Uuid;

/// How long version 1 parks: long enough to check and move the run before
/// it is due.
const PAUSE_MS: u64 = 45_000;

fn components_dir() -> PathBuf {
    std::env::var_os("RUNTARA_AGENT_COMPONENTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/wasm32-wasip2/release")
        })
}

/// Version 1: a hash of the input, then a long pause.
fn version_one() -> String {
    format!(
        r#"(ns up.order
  (:require [runtara.core :as wf]
            [crypto :as crypto]))

(defn run [data]
  (let [digest (crypto/hash {{:data (:text data) :algorithm "sha256"}})
        _ (wf/delay {PAUSE_MS} {{:id "pause"}})]
    {{:hash (:hash digest)}}))"#
    )
}

/// Version 2: version 1 with a new step before the pause, whose value is
/// read after it.
fn version_two() -> String {
    format!(
        r#"(ns up.order
  (:require [runtara.core :as wf]
            [crypto :as crypto]
            [text :as text]))

(defn run [data]
  (let [digest (crypto/hash {{:data (:text data) :algorithm "sha256"}})
        note (text/slugify {{:text "Order Received"}})
        _ (wf/delay {PAUSE_MS} {{:id "pause"}})]
    {{:hash (:hash digest) :note note :version 2}}))"#
    )
}

/// Version 3: version 1 with only what happens after the pause changed.
fn version_three() -> String {
    format!(
        r#"(ns up.order
  (:require [runtara.core :as wf]
            [crypto :as crypto]))

(defn run [data]
  (let [digest (crypto/hash {{:data (:text data) :algorithm "sha256"}})
        _ (wf/delay {PAUSE_MS} {{:id "pause"}})]
    {{:hash (:hash digest) :version 3}}))"#
    )
}

/// Version 4: the step `digest` calls another capability.
fn version_four() -> String {
    format!(
        r#"(ns up.order
  (:require [runtara.core :as wf]
            [crypto :as crypto]))

(defn run [data]
  (let [digest (crypto/hmac {{:data (:text data) :key "k" :algorithm "sha256"}})
        _ (wf/delay {PAUSE_MS} {{:id "pause"}})]
    {{:hash (:hash digest)}}))"#
    )
}

struct Harness {
    runner: Arc<dyn Runner>,
    persistence: Arc<dyn Persistence>,
    pool: sqlx::PgPool,
    tenant: String,
    workflow: String,
    dir: tempfile::TempDir,
    upgrades: RunUpgrades,
    test: TestRunner,
}

async fn harness() -> Harness {
    let database_url = std::env::var("TEST_ENVIRONMENT_DATABASE_URL")
        .expect("this suite needs TEST_ENVIRONMENT_DATABASE_URL");
    let pool = sqlx::PgPool::connect(&database_url)
        .await
        .expect("the test database accepts connections");
    runtara_environment::migrations::run(&pool)
        .await
        .expect("migrations");
    let persistence: Arc<dyn Persistence> = Arc::new(PostgresPersistence::new(pool.clone()));
    let test = TestRunner::start_with(
        Settings::default(),
        HostServices::default(),
        Some(persistence.clone()),
    )
    .await;
    let runner = test.runner().clone();
    let artifacts: Arc<dyn runtara_environment::artifacts::ArtifactStore> =
        test.artifacts().clone();
    Harness {
        upgrades: RunUpgrades::new(pool.clone(), runner.clone(), artifacts),
        runner,
        persistence,
        pool,
        tenant: format!("upgrade-e2e-{}", Uuid::new_v4().simple()),
        workflow: format!("order-{}", Uuid::new_v4().simple()),
        dir: tempfile::tempdir().expect("tempdir"),
        test,
    }
}

/// An image of one version: its artifact and its record of the module's
/// steps, read from the artifact as the server reads it.
struct Image {
    id: String,
    digest: Digest,
}

impl Harness {
    /// Compile `source` as version `version`, store it for the runner, and
    /// register its image.
    async fn image(&self, version: i32, source: &str) -> Image {
        let components = components_dir();
        let catalog = runtara_dsl::agent_meta::AgentCatalog::from_meta_dir(&components)
            .expect("the built agents' catalog");
        let built = compile_lisp_workflow_direct(
            LispCompilationInput {
                tenant_id: self.tenant.clone(),
                workflow_id: self.workflow.clone(),
                version: version as u32,
                lisp_source: source.to_owned(),
                child_workflows: Vec::new(),
                agent_catalog: Some(Arc::new(catalog)),
                agent_slug: None,
            },
            runtara_workflows::DirectWorkflowCompileOptions {
                output_dir: self.dir.path().join(format!("v{version}")),
                components_dir: components,
                extra_component_dirs: Vec::new(),
                source_checksum: None,
            },
        )
        .unwrap_or_else(|error| panic!("version {version} compiles: {error}"));
        let bytes = std::fs::read(&built.binary_path).expect("the composed workflow");
        let description = runtara_component_host::workflow_manifest::lisp_description(&bytes)
            .expect("the artifact describes its module");
        let steps: Vec<Value> =
            runtara_component_host::lisp_module::ModuleDescription::steps_of(&description)
                .expect("its steps")
                .into_iter()
                .map(|step| {
                    json!({
                        "stepId": step.step_id,
                        "kind": step.kind,
                        "effect": step.effect,
                        "resultUsed": step.result_used,
                    })
                })
                .collect();
        let digest = self.test.put(&bytes).await;
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO images (image_id, tenant_id, name, binary_digest, metadata) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(&id)
        .bind(&self.tenant)
        .bind(format!("{}:{version}", self.workflow))
        .bind(digest.as_str())
        .bind(json!({"workflow": {"lispModule": {"steps": steps}}}))
        .execute(&self.pool)
        .await
        .expect("register the image");
        Image { id, digest }
    }

    /// Launch `instance_id` on `digest`, and wait until it ends.
    async fn launch(&self, instance_id: &str, digest: &Digest, kind: LaunchKind) {
        let handle = self
            .runner
            .try_launch_detached(&LaunchOptions {
                launch_id: format!("launch-{}", Uuid::new_v4().simple()),
                instance_id: instance_id.to_owned(),
                tenant_id: self.tenant.clone(),
                workflow_digest: digest.clone(),
                preparation_attempt: None,
                preparation_deadline: None,
                input: Value::Null,
                timeout: Duration::from_secs(60),
                checkpoint_id: None,
                env: HashMap::new(),
                prepersisted_input: None,
                launch_kind: kind,
                start_gate: None,
                memory_limit_bytes: None,
            })
            .await
            .expect("launch");
        tokio::time::timeout(
            Duration::from_secs(90),
            self.runner
                .wait_for_exit(&handle, Duration::from_millis(20)),
        )
        .await
        .expect("the launch ends");
    }

    /// Start a run of `image` with `data`, and let it park.
    async fn start(&self, image: &Image, data: Value) -> String {
        let instance_id = format!("upgrade-e2e-{}", Uuid::new_v4());
        let input = serde_json::to_vec(&json!({"data": data, "variables": {}})).unwrap();
        assert!(
            self.persistence
                .try_register_instance(&instance_id, &self.tenant, Some(&input))
                .await
                .expect("register the run")
        );
        sqlx::query(
            "INSERT INTO instance_images (instance_id, image_id, tenant_id) VALUES ($1, $2, $3)",
        )
        .bind(&instance_id)
        .bind(&image.id)
        .bind(&self.tenant)
        .execute(&self.pool)
        .await
        .expect("bind the run to its image");
        self.launch(&instance_id, &image.digest, LaunchKind::Start)
            .await;
        instance_id
    }

    async fn status(&self, instance_id: &str) -> runtara_core::persistence::InstanceRecord {
        self.persistence
            .get_instance(instance_id)
            .await
            .unwrap()
            .expect("the run")
    }

    async fn records(&self, instance_id: &str) -> BTreeMap<String, Vec<u8>> {
        sqlx::query_as::<_, (String, Vec<u8>)>(
            "SELECT checkpoint_id, state FROM checkpoints \
             WHERE instance_id = $1 AND NOT is_retry_attempt",
        )
        .bind(instance_id)
        .fetch_all(&self.pool)
        .await
        .unwrap()
        .into_iter()
        .collect()
    }

    async fn check(
        &self,
        instance_id: &str,
        target: &Image,
        decisions: BTreeMap<String, UpgradeDecision>,
    ) -> UpgradeCheck {
        self.upgrades
            .check(CheckRequest {
                tenant_id: self.tenant.clone(),
                instance_id: instance_id.to_owned(),
                target_image_id: target.id.clone(),
                side_effects: side_effects(),
                decisions,
            })
            .await
            .expect("the check runs")
    }

    async fn bound(&self, instance_id: &str) -> String {
        sqlx::query_scalar("SELECT image_id FROM instance_images WHERE instance_id = $1")
            .bind(instance_id)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    /// Wait until the run's pause is over, then launch it again on
    /// `digest`, as the wake scheduler would.
    async fn wake(&self, instance_id: &str, digest: &Digest) {
        let due = self.status(instance_id).await.sleep_until;
        if let Some(due) = due {
            let left = (due - chrono::Utc::now()).num_milliseconds();
            if left > 0 {
                tokio::time::sleep(Duration::from_millis(left as u64 + 500)).await;
            }
        }
        self.launch(instance_id, digest, LaunchKind::Wake).await;
    }
}

/// What the check is told of side effects: the hash is pure, and the new
/// step's capability is taken to have them (as a call to another system
/// would), so that the check asks about it.
fn side_effects() -> BTreeMap<String, bool> {
    BTreeMap::from([
        ("crypto/hash".to_owned(), false),
        ("crypto/hmac".to_owned(), false),
        ("text/slugify".to_owned(), true),
    ])
}

fn sha256(text: &str) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The run parks on version 1; version 3 changes only what follows the
/// pause, version 4 calls another capability for a step the run finished,
/// version 2 adds a step with side effects. The run is moved onto version
/// 2, running the new step on wake, and finishes on it from its records.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parked_run_is_checked_moved_and_finishes_on_the_new_version() {
    let h = harness().await;
    let v1 = h.image(1, &version_one()).await;
    let v2 = h.image(2, &version_two()).await;
    let v3 = h.image(3, &version_three()).await;
    let v4 = h.image(4, &version_four()).await;

    let run = h.start(&v1, json!({"text": "abc"})).await;
    let parked = h.status(&run).await;
    assert_eq!(parked.status, InstanceStatus::Suspended, "{parked:?}");
    assert!(parked.sleep_until.is_some(), "{parked:?}");
    let records = h.records(&run).await;
    assert!(records.contains_key("digest"), "{records:?}");

    // Only what follows the pause changed: the run may move.
    let after_the_pause = h.check(&run, &v3, BTreeMap::new()).await;
    assert_eq!(
        after_the_pause.verdict,
        Verdict::Pass,
        "{after_the_pause:#?}"
    );
    assert_eq!(
        after_the_pause.baseline.as_ref().unwrap().wakes,
        after_the_pause.target.as_ref().unwrap().wakes
    );

    // The step the run finished calls another capability: refused.
    let another_call = h.check(&run, &v4, BTreeMap::new()).await;
    assert_eq!(another_call.verdict, Verdict::Fail, "{another_call:#?}");
    assert!(
        format!("{:?}", another_call.reasons).contains("RECORD_PROVENANCE_MISMATCH"),
        "{another_call:#?}"
    );

    // A new step with side effects before the pause needs a decision.
    let new_step = h.check(&run, &v2, BTreeMap::new()).await;
    assert_eq!(new_step.verdict, Verdict::Decision, "{new_step:#?}");
    let needed = &new_step.decisions[0];
    assert_eq!(needed.capability, "text/slugify", "{new_step:#?}");
    assert!(needed.choices.contains(&"run".to_owned()), "{needed:?}");
    // Its value is read: it may not be skipped.
    assert!(!needed.choices.contains(&"skip".to_owned()), "{needed:?}");

    // Nothing the checks did reached the run.
    assert_eq!(h.records(&run).await, records);
    assert_eq!(h.bound(&run).await, v1.id);

    // Run it on wake, and move the run.
    let run_it = BTreeMap::from([(needed.key.clone(), UpgradeDecision::Run)]);
    let decided = h.check(&run, &v2, run_it.clone()).await;
    assert!(decided.verdict.allows_move(), "{decided:#?}");
    let applied = h
        .upgrades
        .apply(ApplyRequest {
            tenant_id: h.tenant.clone(),
            instance_id: run.clone(),
            target_image_id: v2.id.clone(),
            fingerprint: decided.fingerprint.clone(),
            decisions: run_it,
            asked_by: Some("e2e".into()),
            wake_delay: Duration::ZERO,
        })
        .await
        .expect("the run moves");
    assert!(applied.woken);
    assert_eq!(h.bound(&run).await, v2.id);

    // Woken on version 2: the new step runs, the finished one is not run
    // again, and the run parks on its pause until it is due.
    h.launch(&run, &v2.digest, LaunchKind::Wake).await;
    let rewoken = h.status(&run).await;
    assert_eq!(rewoken.status, InstanceStatus::Suspended, "{rewoken:?}");
    let after = h.records(&run).await;
    assert_eq!(after.get("digest"), records.get("digest"));
    assert!(after.contains_key(&needed.key), "{after:?}");

    // At its due time it finishes on version 2.
    h.wake(&run, &v2.digest).await;
    let finished = h.status(&run).await;
    assert_eq!(finished.status, InstanceStatus::Completed, "{finished:?}");
    let output: Value = serde_json::from_slice(finished.output.as_deref().unwrap()).unwrap();
    assert_eq!(output["version"], 2, "{output}");
    assert_eq!(output["hash"], sha256("abc"), "{output}");
    assert_eq!(output["note"], "order-received", "{output}");
}

/// A run waiting for an answer, with a deadline: its wait is read as it
/// stands (open), and the clock is held before the deadline, so both
/// versions park on the same wait.
fn waiting(version: i32) -> String {
    format!(
        r#"(ns up.approval
  (:require [runtara.core :as wf]
            [crypto :as crypto]))

(defn run [data]
  (let [digest (crypto/hash {{:data (:text data) :algorithm "sha256"}})
        answer (wf/wait-for-signal {{:id "approve" :timeout-ms 600000
                                     :response-schema {{:ok {{:type :boolean :required true}}}}}})]
    {{:hash (:hash digest) :ok (:ok answer) :version {version}}}))"#
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_waiting_for_an_answer_parks_on_the_same_wait() {
    let h = harness().await;
    let v1 = h.image(1, &waiting(1)).await;
    let v2 = h.image(2, &waiting(2)).await;
    let run = h.start(&v1, json!({"text": "abc"})).await;
    let parked = h.status(&run).await;
    assert_eq!(parked.status, InstanceStatus::Suspended, "{parked:?}");

    let check = h.check(&run, &v2, BTreeMap::new()).await;
    assert_eq!(check.verdict, Verdict::Pass, "{check:#?}");
    let wakes = &check.baseline.as_ref().unwrap().wakes;
    assert!(
        wakes.iter().any(|wake| wake.starts_with("signal:")),
        "{check:#?}"
    );
    assert_eq!(wakes, &check.target.as_ref().unwrap().wakes);
    assert!(check.target.as_ref().unwrap().new_waits.is_empty());
}

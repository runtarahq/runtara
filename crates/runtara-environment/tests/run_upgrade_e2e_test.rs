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

mod common;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use runtara_artifact_store::Digest;
use runtara_core::domain::InstanceStatus;
use runtara_core::persistence::Persistence;
use runtara_environment::launch_queue::LaunchKind;
use runtara_environment::run_upgrade::{
    ApplyRequest, CheckRequest, DecisionChoice, ParkedOn, ReplayEnd, RunUpgrades, UpgradeCheck,
    UpgradeDecision, Verdict,
};
use runtara_environment::run_upgrade_jobs::UpgradeJobState;
use runtara_environment::runner::{HostServices, LaunchOptions, Runner};
use runtara_store_postgres::PostgresPersistence;
use runtara_test_runner::{Settings, TestRunner};
use runtara_workflows::compile_request::{LispCompilationInput, compile_lisp_workflow_direct};
use serde_json::{Value, json};
use uuid::Uuid;

/// Items as text, to compare against what a test expects.
fn texts<T: ToString>(items: &[T]) -> Vec<String> {
    items.iter().map(ToString::to_string).collect()
}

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
    /// Where workflows published as agents are staged, as a server stages
    /// them: a compile finds them beside the built agents.
    staged: tempfile::TempDir,
    runner: Arc<dyn Runner>,
    persistence: Arc<dyn Persistence>,
    pool: sqlx::PgPool,
    _db: runtara_store_postgres::test_db::TestDatabase,
    tenant: String,
    workflow: String,
    dir: tempfile::TempDir,
    upgrades: RunUpgrades,
    test: TestRunner,
}

async fn harness() -> Harness {
    harness_with(|_| HostServices::default()).await
}

/// A harness whose runs reach the services `services` makes over its
/// persistence.
async fn harness_with(services: impl FnOnce(Arc<PostgresPersistence>) -> HostServices) -> Harness {
    let db = common::isolated_env_db().await;
    let pool = db.pool.clone();
    let store = Arc::new(PostgresPersistence::new(pool.clone()));
    let persistence: Arc<dyn Persistence> = store.clone();
    let test = TestRunner::start_with(
        Settings::default(),
        services(store),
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
        _db: db,
        tenant: format!("upgrade-e2e-{}", Uuid::new_v4().simple()),
        workflow: format!("order-{}", Uuid::new_v4().simple()),
        dir: tempfile::tempdir().expect("tempdir"),
        staged: tempfile::tempdir().expect("tempdir"),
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
        let mut catalog = runtara_dsl::agent_meta::AgentCatalog::from_meta_dir(&components)
            .expect("the built agents' catalog");
        let staged = runtara_dsl::agent_meta::AgentCatalog::from_meta_dir(self.staged.path())
            .expect("the staged agents' catalog");
        catalog.merge(staged.agents().to_vec());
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
                extra_component_dirs: vec![self.staged.path().to_owned()],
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

    /// Publish `source` as the agent `slug`, which runs version 1 of the
    /// workflow `workflow_id` as a child run: compiled as a server compiles
    /// a workflow it publishes, and staged as a server stages it.
    fn publish(&self, slug: &str, workflow_id: &str, source: &str, inputs: Value) {
        use runtara_dsl::agent_meta::{WorkflowRunTarget, with_workflow_run, workflow_agent_info};
        let components = components_dir();
        let catalog = runtara_dsl::agent_meta::AgentCatalog::from_meta_dir(&components)
            .expect("the built agents' catalog");
        let published =
            runtara_workflows::compile_request::compile_lisp_published_agent_as_component(
                LispCompilationInput {
                    tenant_id: self.tenant.clone(),
                    workflow_id: workflow_id.to_owned(),
                    version: 1,
                    lisp_source: source.to_owned(),
                    child_workflows: Vec::new(),
                    agent_catalog: Some(Arc::new(catalog)),
                    agent_slug: Some(slug.to_owned()),
                },
                runtara_workflows::DirectWorkflowCompileOptions {
                    output_dir: self.dir.path().join(format!("published-{slug}")),
                    components_dir: components,
                    extra_component_dirs: Vec::new(),
                    source_checksum: None,
                },
            )
            .unwrap_or_else(|error| panic!("{slug} publishes: {error}"));
        let snake = slug.replace('-', "_");
        std::fs::copy(
            &published.wasm_path,
            self.staged
                .path()
                .join(format!("runtara_agent_{snake}.wasm")),
        )
        .expect("the published artifact is staged");
        let inputs = serde_json::from_value(inputs).expect("an input schema");
        let info = with_workflow_run(
            workflow_agent_info(slug, slug, "", &inputs, &Default::default()),
            WorkflowRunTarget {
                workflow_id: workflow_id.to_owned(),
                version: 1,
                parks: true,
            },
        );
        std::fs::write(
            self.staged
                .path()
                .join(format!("runtara_agent_{snake}.meta.json")),
            serde_json::to_vec(&info).expect("metadata"),
        )
        .expect("the metadata is staged");
    }

    /// Whether the run reported starting `step_id` (a step its records
    /// served is not reported).
    async fn started(&self, instance_id: &str, step_id: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM instance_events WHERE instance_id = $1 \
               AND subtype = 'step_debug_start' \
               AND convert_from(payload, 'UTF8')::jsonb ->> 'step_id' = $2",
        )
        .bind(instance_id)
        .bind(step_id)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// Move the run onto `target` as `check` allowed, with `decisions`.
    async fn apply(
        &self,
        instance_id: &str,
        target: &Image,
        check: &UpgradeCheck,
        decisions: BTreeMap<String, UpgradeDecision>,
    ) -> runtara_environment::run_upgrade::UpgradeApplied {
        self.upgrades
            .apply(ApplyRequest {
                tenant_id: self.tenant.clone(),
                instance_id: instance_id.to_owned(),
                target_image_id: target.id.clone(),
                fingerprint: check.fingerprint.clone(),
                decisions,
                asked_by: Some("e2e".into()),
                wake_delay: Duration::ZERO,
            })
            .await
            .expect("the run moves")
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
        // The compiler's upgrade cases call the test agent where its demo
        // host has mock agents with side effects.
        ("testkit/return-input".to_owned(), true),
        ("testkit/return-input-string".to_owned(), true),
        ("testkit/park".to_owned(), true),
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
        texts(&after_the_pause.baseline.as_ref().unwrap().wakes),
        texts(&after_the_pause.target.as_ref().unwrap().wakes)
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
    // Named as the run's step view names it: a step bound to a name has it
    // for its id.
    assert_eq!(needed.step_name.as_deref(), Some("note"), "{needed:?}");
    assert!(needed.choices.contains(&DecisionChoice::Run), "{needed:?}");
    // Its value is read: it may not be skipped.
    assert!(
        !needed.choices.contains(&DecisionChoice::Skip),
        "{needed:?}"
    );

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
    // The run list says the version the run is on now.
    let listed = runtara_environment::instance_repository::InstanceRepository::new(h.pool.clone())
        .list(
            &runtara_environment::instance_repository::ListInstancesOptions {
                tenant_id: Some(h.tenant.clone()),
                exact_instance_id: Some(run.clone()),
                limit: 10,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(listed.instances.len(), 1);
    assert_eq!(
        listed.instances[0].image_id.as_deref(),
        Some(v2.id.as_str())
    );
    assert!(
        listed.instances[0]
            .image_name
            .as_deref()
            .is_some_and(|name| runtara_environment::run_upgrade::image_version(name) == 2),
        "{:?}",
        listed.instances[0].image_name
    );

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
        wakes
            .iter()
            .any(|wake| matches!(wake, ParkedOn::Signal { .. })),
        "{check:#?}"
    );
    assert_eq!(wakes, &check.target.as_ref().unwrap().wakes);
    assert!(check.target.as_ref().unwrap().new_waits.is_empty());
}

/// A version with `steps` (a `let` body, each binding on its line) before
/// the pause, answering `output`.
fn with_steps(steps: &str, output: &str) -> String {
    format!(
        r#"(ns up.order
  (:require [runtara.core :as wf]
            [crypto :as crypto]
            [text :as text]))

(defn run [data]
  (let [digest (crypto/hash {{:data (:text data) :algorithm "sha256"}})
        {steps}
        _ (wf/delay {PAUSE_MS} {{:id "pause"}})]
    {output}))"#
    )
}

/// A new step whose value nothing reads is skipped: the run is moved
/// without running it, and finishes on the new version without it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_skipped_step_never_runs() {
    let h = harness().await;
    let v1 = h.image(1, &version_one()).await;
    let v2 = h
        .image(
            2,
            &with_steps(
                r#"note (text/slugify {:text "Order Received"})"#,
                r#"{:hash (:hash digest) :version 2}"#,
            ),
        )
        .await;
    let run = h.start(&v1, json!({"text": "abc"})).await;

    let check = h.check(&run, &v2, BTreeMap::new()).await;
    assert_eq!(check.verdict, Verdict::Decision, "{check:#?}");
    let needed = &check.decisions[0];
    assert!(needed.choices.contains(&DecisionChoice::Skip), "{needed:?}");
    let skip = BTreeMap::from([(needed.key.clone(), UpgradeDecision::Skip)]);
    let decided = h.check(&run, &v2, skip.clone()).await;
    assert_eq!(decided.verdict, Verdict::Pass, "{decided:#?}");
    let applied = h.apply(&run, &v2, &decided, skip).await;
    assert!(!applied.woken);

    h.wake(&run, &v2.digest).await;
    let finished = h.status(&run).await;
    assert_eq!(finished.status, InstanceStatus::Completed, "{finished:?}");
    let output: Value = serde_json::from_slice(finished.output.as_deref().unwrap()).unwrap();
    assert_eq!(output["version"], 2, "{output}");
    assert_eq!(output["hash"], sha256("abc"), "{output}");
    // The run reported its steps; the skipped one never started.
    assert!(h.started(&run, "digest").await > 0);
    assert_eq!(h.started(&run, &needed.step_id).await, 0);
}

/// A step renamed takes the record of its old name: what the run did under
/// the old name is not done again, and its value is the recorded one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_renamed_step_takes_its_record() {
    let h = harness().await;
    let v1 = h
        .image(
            1,
            &with_steps(
                r#"send-welcome (text/slugify {:text "Welcome Aboard"})"#,
                r#"{:hash (:hash digest) :welcome send-welcome}"#,
            ),
        )
        .await;
    let v2 = h
        .image(
            2,
            &with_steps(
                r#"welcome-email (text/slugify {:text "Welcome Aboard"})"#,
                r#"{:hash (:hash digest) :welcome welcome-email :version 2}"#,
            ),
        )
        .await;
    let run = h.start(&v1, json!({"text": "abc"})).await;
    let old = h.records(&run).await;
    assert!(old.contains_key("send-welcome"), "{old:?}");

    let check = h.check(&run, &v2, BTreeMap::new()).await;
    assert_eq!(check.verdict, Verdict::Decision, "{check:#?}");
    let needed = &check.decisions[0];
    assert_eq!(needed.key, "welcome-email", "{needed:?}");
    assert_eq!(
        needed
            .map_from
            .iter()
            .map(|record| record.key.as_str())
            .collect::<Vec<_>>(),
        ["send-welcome"],
        "{needed:?}"
    );
    let map = BTreeMap::from([(
        needed.key.clone(),
        UpgradeDecision::Map {
            from: "send-welcome".into(),
        },
    )]);
    let decided = h.check(&run, &v2, map.clone()).await;
    assert_eq!(decided.verdict, Verdict::Pass, "{decided:#?}");
    h.apply(&run, &v2, &decided, map).await;
    let moved = h.records(&run).await;
    assert_eq!(moved.get("welcome-email"), old.get("send-welcome"));
    assert!(!moved.contains_key("send-welcome"));

    h.wake(&run, &v2.digest).await;
    let finished = h.status(&run).await;
    assert_eq!(finished.status, InstanceStatus::Completed, "{finished:?}");
    let output: Value = serde_json::from_slice(finished.output.as_deref().unwrap()).unwrap();
    assert_eq!(output["version"], 2, "{output}");
    assert_eq!(output["welcome"], "welcome-aboard", "{output}");
    assert_eq!(h.started(&run, "welcome-email").await, 0);
}

/// A bulk upgrade moves every parked run of the workflow the target's
/// header decides for, and each finishes on the new version.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bulk_upgrade_moves_the_workflows_parked_runs() {
    use runtara_environment::run_upgrade_jobs::RunUpgradeJobs;
    let h = harness().await;
    let v1 = h.image(1, &version_one()).await;
    let v2 = h
        .image(
            2,
            &with_steps(
                r#"note (text/slugify {:text "Order Received"})"#,
                r#"{:hash (:hash digest) :version 2}"#,
            ),
        )
        .await;
    let runs = [
        h.start(&v1, json!({"text": "abc"})).await,
        h.start(&v1, json!({"text": "xyz"})).await,
    ];
    let jobs = RunUpgradeJobs::new(h.pool.clone(), h.upgrades.clone());
    let job = jobs
        .start(
            &h.tenant,
            &h.workflow,
            2,
            &v2.id,
            Some(runtara_dsl::OnUpgrade::Skip),
            Some("e2e".into()),
        )
        .await
        .expect("the job starts");
    assert!(
        jobs.work(&h.tenant, &side_effects())
            .await
            .expect("a batch")
    );
    let view = jobs
        .get(&h.tenant, job.id, &Default::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(view.job.state, UpgradeJobState::Done, "{view:#?}");
    assert_eq!((view.job.moved, view.job.stayed), (2, 0), "{view:#?}");

    for (run, text) in runs.iter().zip(["abc", "xyz"]) {
        assert_eq!(h.bound(run).await, v2.id);
        h.wake(run, &v2.digest).await;
        let finished = h.status(run).await;
        assert_eq!(finished.status, InstanceStatus::Completed, "{finished:?}");
        let output: Value = serde_json::from_slice(finished.output.as_deref().unwrap()).unwrap();
        assert_eq!(output, json!({"hash": sha256(text), "version": 2}));
    }
}

/// The child runs a published workflow starts: each is registered as a
/// running child of its caller, and runs until the test says otherwise.
struct Children {
    persistence: Arc<PostgresPersistence>,
    started: std::sync::Mutex<HashMap<String, String>>,
}

#[async_trait::async_trait]
impl runtara_component_host::control_host::ControlHost for Children {
    async fn start(
        &self,
        authority: &runtara_component_host::control_host::ControlAuthority,
        request: runtara_component_host::control_host::StartRequest,
    ) -> Result<
        runtara_component_host::control_host::StartResult,
        runtara_component_host::control_host::ControlError,
    > {
        let operation = authority.operation.clone().expect("a start names its call");
        let caller = authority.caller.clone().expect("a child has a parent");
        let known = self.started.lock().unwrap().get(&operation).cloned();
        let replayed = known.is_some();
        let id = match known {
            Some(id) => id,
            None => {
                let n = self.started.lock().unwrap().len() + 1;
                let id = format!("{caller}-child-{n}");
                let link = runtara_core::persistence::ParentLink {
                    parent_instance_id: caller.clone(),
                    parent_close_policy: "cancel".into(),
                    admitted_at: chrono::Utc::now(),
                };
                self.persistence
                    .try_register_child_instance(&id, &authority.tenant, None, None, &link)
                    .await
                    .expect("register the child");
                self.persistence
                    .update_instance_status(&id, InstanceStatus::Running, None)
                    .await
                    .expect("the child runs");
                self.started.lock().unwrap().insert(operation, id.clone());
                id
            }
        };
        Ok(runtara_component_host::control_host::StartResult {
            instance_id: id,
            workflow_id: request.workflow_id,
            version: request.version.unwrap_or(1),
            run_label: None,
            replayed,
        })
    }

    async fn get(
        &self,
        _: &runtara_component_host::control_host::ControlAuthority,
        instance_id: String,
    ) -> Result<
        runtara_component_host::control_host::InstanceDetail,
        runtara_component_host::control_host::ControlError,
    > {
        use runtara_component_host::control_host::{
            InstanceDetail, InstanceStatus as Status, InstanceSummary, TerminalResult,
        };
        let stored = self
            .persistence
            .get_instance(&instance_id)
            .await
            .expect("read the child")
            .expect("the child");
        let (status, output) = match stored.status {
            InstanceStatus::Completed => (Status::Completed, stored.output.clone()),
            _ => (Status::Running, None),
        };
        Ok(InstanceDetail {
            instance: InstanceSummary {
                instance_id,
                workflow_id: "nap".into(),
                version: Some(1),
                run_label: None,
                parent_instance_id: stored
                    .parent
                    .as_ref()
                    .map(|link| link.parent_instance_id.clone()),
                status,
                suspension_reason: None,
                termination_reason: None,
                created_at_ms: 0,
                started_at_ms: None,
                finished_at_ms: None,
            },
            terminal: TerminalResult {
                output_bytes: output.as_ref().map(|output| output.len() as u64),
                output,
                output_omitted: false,
                error: None,
                error_omitted: false,
            },
        })
    }
}

/// The store's waits for other runs, as the server keeps them.
struct StoreWaits {
    persistence: Arc<PostgresPersistence>,
}

fn poll_of(
    view: runtara_core::persistence::waits::WaitView,
) -> runtara_component_host::instance_wait_host::InstanceWaitPoll {
    use runtara_component_host::instance_wait_host::{
        InstanceWaitMode, InstanceWaitOutcome, InstanceWaitPoll, InstanceWaitResolution,
        InstanceWaitStatus,
    };
    use runtara_core::persistence::waits::{WaitMode, WaitResolution};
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
        finished: view
            .finished
            .iter()
            .map(|target| InstanceWaitOutcome {
                instance_id: target.instance_id.clone(),
                status: InstanceWaitStatus::Completed,
                finished_at_ms: None,
                output: None,
                output_bytes: None,
                output_omitted: false,
                error: None,
                error_omitted: false,
            })
            .collect(),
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
impl runtara_component_host::instance_wait_host::InstanceWaitHost for StoreWaits {
    async fn register(
        &self,
        authority: &runtara_component_host::instance_wait_host::InstanceWaitAuthority,
        wait_id: &str,
        request: runtara_component_host::instance_wait_host::InstanceWaitRequest,
    ) -> Result<
        runtara_component_host::instance_wait_host::InstanceWaitPoll,
        runtara_component_host::instance_wait_host::InstanceWaitError,
    > {
        use runtara_component_host::instance_wait_host::InstanceWaitMode;
        use runtara_core::persistence::waits::{WaitMode, WaitSpec};
        let mode = match request.mode {
            InstanceWaitMode::All => WaitMode::All,
            InstanceWaitMode::Any => WaitMode::Any,
        };
        let deadline = request
            .deadline_ms
            .and_then(|ms| chrono::DateTime::from_timestamp_millis(ms as i64));
        self.persistence
            .instance_waits()
            .unwrap()
            .register_or_evaluate(
                &authority.tenant,
                &authority.caller,
                wait_id,
                &WaitSpec::new(request.instance_ids, mode, deadline),
            )
            .await
            .map(poll_of)
            .map_err(|_| wait_error())
    }

    async fn poll(
        &self,
        authority: &runtara_component_host::instance_wait_host::InstanceWaitAuthority,
        wait_id: &str,
    ) -> Result<
        runtara_component_host::instance_wait_host::InstanceWaitPoll,
        runtara_component_host::instance_wait_host::InstanceWaitError,
    > {
        self.persistence
            .instance_waits()
            .unwrap()
            .poll_wait(&authority.tenant, &authority.caller, wait_id)
            .await
            .map(poll_of)
            .map_err(|_| wait_error())
    }
}

fn wait_error() -> runtara_component_host::instance_wait_host::InstanceWaitError {
    runtara_component_host::instance_wait_host::InstanceWaitError::new(
        runtara_component_host::instance_wait_host::InstanceWaitErrorCode::Unavailable,
        "wait store",
    )
}

/// A workflow to publish as an agent: it naps.
const NAP: &str = r#"(ns workflow.nap (:require [runtara.core :as wf]))
(def config {:name "nap" :inputs {:ms {:type :integer :required true}}})
(defn run [data]
  (do (wf/delay (:ms data) {:id "sleep"})
      {:slept (:ms data)}))"#;

/// A version that calls the published workflow (a child run) after the
/// hash, answering `output`.
fn calling_a_child(output: &str) -> String {
    format!(
        r#"(ns up.order
  (:require [runtara.core :as wf]
            [crypto :as crypto]
            [nap :as nap]))

(defn run [data]
  (let [digest (crypto/hash {{:data (:text data) :algorithm "sha256"}})
        rest (nap/run {{:ms 1000}} {{:id "rest" :max-retries 0}})]
    {output}))"#
    )
}

/// A run parked on its child run is checked where it is: both replays reach
/// the call it is making and stop there, so the target passes; the check
/// starts no child. Moved, it carries on with the same child: when the
/// child ends, the run takes its output on the new version.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_parked_on_its_child_run_is_moved_and_takes_the_childs_output() {
    let children: Arc<std::sync::Mutex<Option<Arc<Children>>>> = Arc::default();
    let made = children.clone();
    let h = harness_with(move |persistence| {
        let control = Arc::new(Children {
            persistence: persistence.clone(),
            started: Default::default(),
        });
        *made.lock().unwrap() = Some(control.clone());
        HostServices {
            control_host: Some(control),
            instance_waits: Some(Arc::new(StoreWaits { persistence })),
            ..Default::default()
        }
    })
    .await;
    let children = children.lock().unwrap().clone().unwrap();
    h.publish(
        "nap",
        "wf-nap",
        NAP,
        json!({"ms": {"type": "integer", "required": true}}),
    );
    let v1 = h
        .image(
            1,
            &calling_a_child("{:hash (:hash digest) :slept (:slept rest)}"),
        )
        .await;
    let v2 = h
        .image(
            2,
            &calling_a_child("{:hash (:hash digest) :slept (:slept rest) :version 2}"),
        )
        .await;
    let run = h.start(&v1, json!({"text": "abc"})).await;
    let parked = h.status(&run).await;
    assert_eq!(parked.status, InstanceStatus::Suspended, "{parked:?}");
    assert_eq!(
        parked.termination_reason.as_deref(),
        Some("waiting_instances"),
        "{parked:?}"
    );
    let child = format!("{run}-child-1");
    assert_eq!(children.started.lock().unwrap().len(), 1);

    let check = h.check(&run, &v2, BTreeMap::new()).await;
    assert_eq!(check.verdict, Verdict::Pass, "{check:#?}");
    // The replay is told the call is under way, and parks on it.
    assert_eq!(check.baseline.as_ref().unwrap().ended, ReplayEnd::Parked);
    assert_eq!(texts(&check.target.as_ref().unwrap().wakes), ["call:rest"]);
    // The check started no child.
    assert_eq!(children.started.lock().unwrap().len(), 1);
    h.apply(&run, &v2, &check, BTreeMap::new()).await;

    // The child ends; the run, woken, takes its output on version 2.
    h.persistence
        .complete_instance(
            runtara_core::persistence::CompleteInstanceParams::new(
                &child,
                InstanceStatus::Completed,
            )
            .with_output(br#"{"slept":1000}"#),
        )
        .await
        .expect("the child completes");
    h.launch(&run, &v2.digest, LaunchKind::Wake).await;
    let finished = h.status(&run).await;
    assert_eq!(finished.status, InstanceStatus::Completed, "{finished:?}");
    let output: Value = serde_json::from_slice(finished.output.as_deref().unwrap()).unwrap();
    assert_eq!(
        output,
        json!({"hash": sha256("abc"), "slept": 1000, "version": 2})
    );
    assert_eq!(children.started.lock().unwrap().len(), 1, "one child, ever");
}

/// A version that writes state before the pause when `writes` is set.
fn stating(version: i32, writes: bool) -> String {
    let write = if writes {
        r#"noted (wf/set-state {:stage "noted"})"#
    } else {
        ""
    };
    format!(
        r#"(ns up.order
  (:require [runtara.core :as wf]
            [crypto :as crypto]))

(def config {{:name "order" :state {{:stage {{:type :string}}}}}})

(defn run [data]
  (let [digest (crypto/hash {{:data (:text data) :algorithm "sha256"}})
        {write}
        _ (wf/delay {PAUSE_MS} {{:id "pause"}})]
    {{:hash (:hash digest) :version {version}}}))"#
    )
}

/// A new write of state before the pause needs a decision: the run's state
/// is what its key and later steps read. Run on wake, it writes the state
/// on the new version.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_state_write_needs_a_decision() {
    let h = harness().await;
    let v1 = h.image(1, &stating(1, false)).await;
    let v2 = h.image(2, &stating(2, true)).await;
    let run = h.start(&v1, json!({"text": "abc"})).await;

    let check = h.check(&run, &v2, BTreeMap::new()).await;
    assert_eq!(check.verdict, Verdict::Decision, "{check:#?}");
    let needed = &check.decisions[0];
    assert_eq!(needed.capability, "runtara.core/set-state", "{needed:?}");
    assert_eq!(needed.key, "noted", "{needed:?}");
    assert_eq!(needed.input, json!({"stage": "noted"}), "{needed:?}");
    assert!(
        !needed.choices.contains(&DecisionChoice::Skip),
        "{needed:?}"
    );

    let run_it = BTreeMap::from([(needed.key.clone(), UpgradeDecision::Run)]);
    let decided = h.check(&run, &v2, run_it.clone()).await;
    assert_eq!(decided.verdict, Verdict::Warn, "{decided:#?}");
    assert!(h.apply(&run, &v2, &decided, run_it).await.woken);

    h.launch(&run, &v2.digest, LaunchKind::Wake).await;
    let state: Option<String> =
        sqlx::query_scalar("SELECT state ->> 'stage' FROM instance_state WHERE instance_id = $1")
            .bind(&run)
            .fetch_optional(&h.pool)
            .await
            .unwrap()
            .flatten();
    assert_eq!(state.as_deref(), Some("noted"));
    h.wake(&run, &v2.digest).await;
    let finished = h.status(&run).await;
    assert_eq!(finished.status, InstanceStatus::Completed, "{finished:?}");
}

/// A version that calls the published workflow twice, in parallel bodies.
fn calling_two_children(version: i32) -> String {
    format!(
        r#"(ns up.order
  (:require [runtara.core :as wf]
            [crypto :as crypto]
            [nap :as nap]))

(defn run [data]
  (let [digest (crypto/hash {{:data (:text data) :algorithm "sha256"}})
        a (future (nap/run {{:ms 1000}} {{:id "rest-a" :max-retries 0}}))
        b (future (nap/run {{:ms 2000}} {{:id "rest-b" :max-retries 0}}))]
    {{:hash (:hash digest) :a (:slept @a) :b (:slept @b) :version {version}}}))"#
    )
}

/// A run parked on two child runs of parallel bodies: both replays reach
/// both calls under way (none is cut short by the other), and the target
/// passes. Moved, it takes both children's outputs on the new version.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_parked_on_parallel_child_runs_is_compared_at_each() {
    let children: Arc<std::sync::Mutex<Option<Arc<Children>>>> = Arc::default();
    let made = children.clone();
    let h = harness_with(move |persistence| {
        let control = Arc::new(Children {
            persistence: persistence.clone(),
            started: Default::default(),
        });
        *made.lock().unwrap() = Some(control.clone());
        HostServices {
            control_host: Some(control),
            instance_waits: Some(Arc::new(StoreWaits { persistence })),
            ..Default::default()
        }
    })
    .await;
    let children = children.lock().unwrap().clone().unwrap();
    h.publish(
        "nap",
        "wf-nap",
        NAP,
        json!({"ms": {"type": "integer", "required": true}}),
    );
    let v1 = h.image(1, &calling_two_children(1)).await;
    let v2 = h.image(2, &calling_two_children(2)).await;
    let run = h.start(&v1, json!({"text": "abc"})).await;
    let parked = h.status(&run).await;
    assert_eq!(parked.status, InstanceStatus::Suspended, "{parked:?}");
    assert_eq!(children.started.lock().unwrap().len(), 2);

    let check = h.check(&run, &v2, BTreeMap::new()).await;
    assert_eq!(check.verdict, Verdict::Pass, "{check:#?}");
    let calls: Vec<String> = texts(&check.baseline.as_ref().unwrap().wakes)
        .into_iter()
        .filter(|wake| wake.starts_with("call:"))
        .collect();
    assert_eq!(calls, ["call:rest-a", "call:rest-b"], "{check:#?}");
    assert_eq!(
        children.started.lock().unwrap().len(),
        2,
        "the check starts none"
    );
    h.apply(&run, &v2, &check, BTreeMap::new()).await;

    let started: Vec<String> = children.started.lock().unwrap().values().cloned().collect();
    for (child, slept) in started.iter().zip([1000, 2000]) {
        let output = serde_json::to_vec(&json!({"slept": slept})).unwrap();
        h.persistence
            .complete_instance(
                runtara_core::persistence::CompleteInstanceParams::new(
                    child,
                    InstanceStatus::Completed,
                )
                .with_output(&output),
            )
            .await
            .expect("the child completes");
    }
    h.launch(&run, &v2.digest, LaunchKind::Wake).await;
    let finished = h.status(&run).await;
    assert_eq!(finished.status, InstanceStatus::Completed, "{finished:?}");
    let output: Value = serde_json::from_slice(finished.output.as_deref().unwrap()).unwrap();
    assert_eq!(output["version"], 2, "{output}");
    let mut slept = [output["a"].as_i64().unwrap(), output["b"].as_i64().unwrap()];
    slept.sort();
    assert_eq!(slept, [1000, 2000], "{output}");
    assert_eq!(
        children.started.lock().unwrap().len(),
        2,
        "two children, ever"
    );
}

// ---------------------------------------------------------------------------
// The Runtara Lisp compiler's upgrade cases (`examples/upgrade-scenarios`),
// run on Runtara: `tests/fixtures/upgrade_scenarios`.
// ---------------------------------------------------------------------------

/// How long each case's pause is.
const SCENARIO_PAUSE_MS: u64 = 30_000;

macro_rules! scenario {
    ($case:literal) => {
        (
            include_str!(concat!("fixtures/upgrade_scenarios/", $case, "/v1.rt"))
                .replace("PAUSE_MS", &SCENARIO_PAUSE_MS.to_string()),
            include_str!(concat!("fixtures/upgrade_scenarios/", $case, "/v2.rt"))
                .replace("PAUSE_MS", &SCENARIO_PAUSE_MS.to_string()),
        )
    };
}

/// A run of a case's v1 with `data`, parked, and the case's two images.
async fn scenario_run(
    h: &Harness,
    sources: (String, String),
    data: Value,
) -> (Image, Image, String) {
    let v1 = h.image(1, &sources.0).await;
    let v2 = h.image(2, &sources.1).await;
    let run = h.start(&v1, data).await;
    let parked = h.status(&run).await;
    assert_eq!(parked.status, InstanceStatus::Suspended, "{parked:?}");
    (v1, v2, run)
}

/// The run's output once it completed.
async fn completed_output(h: &Harness, run: &str) -> Value {
    let finished = h.status(run).await;
    assert_eq!(finished.status, InstanceStatus::Completed, "{finished:?}");
    serde_json::from_slice(finished.output.as_deref().unwrap()).unwrap()
}

/// 01: only what follows the wait changed. Pass; on wake v2's later steps run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scenario_01_post_wait_change() {
    let h = harness().await;
    let (_, v2, run) = scenario_run(
        &h,
        scenario!("01_post_wait_change"),
        json!({"id": "o-1", "total": 150}),
    )
    .await;
    let check = h.check(&run, &v2, BTreeMap::new()).await;
    assert_eq!(check.verdict, Verdict::Pass, "{check:#?}");
    h.apply(&run, &v2, &check, BTreeMap::new()).await;
    h.wake(&run, &v2.digest).await;
    let output = completed_output(&h, &run).await;
    assert_eq!(
        output,
        json!({
            "version": 2,
            "welcome": "msg:Welcome",
            "reminder": "msg:Reminder v2 (improved)",
            "crm": "crm:msg:Reminder v2 (improved)",
        })
    );
    assert_eq!(h.started(&run, "send-welcome").await, 1, "not sent again");
}

/// 02: a finished step's inputs changed and new pure steps before the wait.
/// Pass; the finished step's record is served as it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scenario_02_finished_step_inputs_and_pure_edit() {
    let h = harness().await;
    let (_, v2, run) = scenario_run(
        &h,
        scenario!("02_finished_step_inputs_and_pure_edit"),
        json!({"id": "o-2", "total": 150}),
    )
    .await;
    let check = h.check(&run, &v2, BTreeMap::new()).await;
    assert_eq!(check.verdict, Verdict::Pass, "{check:#?}");
    h.apply(&run, &v2, &check, BTreeMap::new()).await;
    h.wake(&run, &v2.digest).await;
    let output = completed_output(&h, &run).await;
    assert_eq!(
        output,
        json!({"welcome": "msg:Welcome v1", "tier": "gold", "payable": 135})
    );
    assert_eq!(h.started(&run, "send-welcome").await, 1, "not sent again");
}

/// 03: parallel bodies reordered inside a loop. Pass: their keys are their
/// step ids, not their places.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scenario_03_parallel_reordered_in_loop() {
    let h = harness().await;
    let (_, v2, run) = scenario_run(
        &h,
        scenario!("03_parallel_reordered_in_loop"),
        json!({"ids": [1, 2]}),
    )
    .await;
    let check = h.check(&run, &v2, BTreeMap::new()).await;
    assert_eq!(check.verdict, Verdict::Pass, "{check:#?}");
    h.apply(&run, &v2, &check, BTreeMap::new()).await;
    h.wake(&run, &v2.digest).await;
    let output = completed_output(&h, &run).await;
    assert_eq!(output["version"], 2, "{output}");
    assert_eq!(output["count"], 2, "{output}");
    assert_eq!(
        output["rows"],
        json!([
            {"order": 1, "msg": "msg:Order 1"},
            {"order": 2, "msg": "msg:Order 2"},
        ])
    );
}

/// 04a: a new pure branch before the wait whose taken arm is v1's step.
/// Pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scenario_04a_new_pure_branch_matching_arm() {
    let h = harness().await;
    let (_, v2, run) = scenario_run(
        &h,
        scenario!("04a_new_pure_branch_matching_arm"),
        json!({"amount": 50}),
    )
    .await;
    let check = h.check(&run, &v2, BTreeMap::new()).await;
    assert_eq!(check.verdict, Verdict::Pass, "{check:#?}");
    h.apply(&run, &v2, &check, BTreeMap::new()).await;
    h.wake(&run, &v2.digest).await;
    let output = completed_output(&h, &run).await;
    assert_eq!(
        output,
        json!({"fraud": false, "charge": "ch-50", "shipment": "trk-ch-50"})
    );
    assert_eq!(h.started(&run, "flag-fraud").await, 0);
}

/// 04b: a pure change flips a branch, leaving a step v1 ran behind. Warn,
/// naming the record left behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scenario_04b_pure_branch_flipped_orphaned_effect() {
    let h = harness().await;
    let (_, v2, run) = scenario_run(
        &h,
        scenario!("04b_pure_branch_flipped_orphaned_effect"),
        json!({"total": 150, "customer": "c-1"}),
    )
    .await;
    let check = h.check(&run, &v2, BTreeMap::new()).await;
    assert_eq!(check.verdict, Verdict::Warn, "{check:#?}");
    let vip = check
        .orphaned
        .iter()
        .find(|record| record.key == "add-vip-tag")
        .unwrap_or_else(|| panic!("{check:#?}"));
    // Named by the step of the version the run is on, which made it.
    assert_eq!(vip.step_id.as_deref(), Some("add-vip-tag"), "{vip:?}");
    assert_eq!(vip.step_name.as_deref(), Some("add-vip-tag"), "{vip:?}");
    assert_eq!(vip.version, 1, "{vip:?}");
    let applied = h.apply(&run, &v2, &check, BTreeMap::new()).await;
    assert!(!applied.woken, "it parks where it parked");
    h.wake(&run, &v2.digest).await;
    let output = completed_output(&h, &run).await;
    assert_eq!(output, json!({"vip": false, "shipment": "trk-c-1"}));
}

/// 05: a new step with side effects whose value nothing reads. Decision:
/// run or skip; skipped, it never runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scenario_05_new_side_effect_unused_result() {
    let h = harness().await;
    let (_, v2, run) = scenario_run(
        &h,
        scenario!("05_new_side_effect_unused_result"),
        json!({"id": "o-5", "amount": 70}),
    )
    .await;
    let check = h.check(&run, &v2, BTreeMap::new()).await;
    assert_eq!(check.verdict, Verdict::Decision, "{check:#?}");
    let needed = &check.decisions[0];
    assert_eq!(needed.key, "notify-sales", "{needed:?}");
    assert!(needed.choices.contains(&DecisionChoice::Run), "{needed:?}");
    assert!(needed.choices.contains(&DecisionChoice::Skip), "{needed:?}");
    let skip = BTreeMap::from([("notify-sales".to_owned(), UpgradeDecision::Skip)]);
    let decided = h.check(&run, &v2, skip.clone()).await;
    assert_eq!(decided.verdict, Verdict::Pass, "{decided:#?}");
    h.apply(&run, &v2, &decided, skip).await;
    h.wake(&run, &v2.digest).await;
    let output = completed_output(&h, &run).await;
    assert_eq!(output, json!({"charge": "ch-70", "shipment": "trk-ch-70"}));
    assert_eq!(h.started(&run, "notify-sales").await, 0, "never run");
}

/// 06: a new step with side effects whose value is read after the wait.
/// Decision without skip; run on wake, its value reaches the later steps.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scenario_06_new_side_effect_used_result() {
    let h = harness().await;
    let (_, v2, run) = scenario_run(
        &h,
        scenario!("06_new_side_effect_used_result"),
        json!({"id": "o-6", "amount": 80, "email": "buyer@example.test"}),
    )
    .await;
    let check = h.check(&run, &v2, BTreeMap::new()).await;
    assert_eq!(check.verdict, Verdict::Decision, "{check:#?}");
    let needed = &check.decisions[0];
    assert_eq!(needed.key, "create-ticket", "{needed:?}");
    assert!(
        !needed.choices.contains(&DecisionChoice::Skip),
        "{needed:?}"
    );
    let run_it = BTreeMap::from([("create-ticket".to_owned(), UpgradeDecision::Run)]);
    let decided = h.check(&run, &v2, run_it.clone()).await;
    assert_eq!(decided.verdict, Verdict::Warn, "{decided:#?}");
    assert!(h.apply(&run, &v2, &decided, run_it).await.woken);
    h.launch(&run, &v2.digest, LaunchKind::Wake).await;
    assert_eq!(h.status(&run).await.status, InstanceStatus::Suspended);
    h.wake(&run, &v2.digest).await;
    let output = completed_output(&h, &run).await;
    assert_eq!(
        output,
        json!({
            "charge": "ch-80",
            "ticket": "tkt-ch-80",
            "reminder": "msg:Ticket tkt-ch-80 for ch-80",
        })
    );
}

/// 07: a step renamed. Decision; mapped, it takes its old record and is not
/// sent again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scenario_07_step_renamed_map_record() {
    let h = harness().await;
    let (_, v2, run) = scenario_run(
        &h,
        scenario!("07_step_renamed_map_record"),
        json!({"email": "buyer@example.test"}),
    )
    .await;
    let check = h.check(&run, &v2, BTreeMap::new()).await;
    assert_eq!(check.verdict, Verdict::Decision, "{check:#?}");
    let needed = &check.decisions[0];
    assert_eq!(needed.key, "welcome-email", "{needed:?}");
    assert_eq!(
        needed
            .map_from
            .iter()
            .map(|record| record.key.as_str())
            .collect::<Vec<_>>(),
        ["send-welcome"],
        "{needed:?}"
    );
    let map = BTreeMap::from([(
        "welcome-email".to_owned(),
        UpgradeDecision::Map {
            from: "send-welcome".into(),
        },
    )]);
    let decided = h.check(&run, &v2, map.clone()).await;
    assert_eq!(decided.verdict, Verdict::Pass, "{decided:#?}");
    h.apply(&run, &v2, &decided, map).await;
    h.wake(&run, &v2.digest).await;
    let output = completed_output(&h, &run).await;
    assert_eq!(
        output,
        json!({"welcome": "msg:Welcome", "followup": "msg:Re: msg:Welcome"})
    );
    assert_eq!(h.started(&run, "welcome-email").await, 0, "not sent again");
}

/// 08: the same step id calls another capability, inside a try. Refused:
/// the record is of another call, which no try catches.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scenario_08_capability_changed_same_id() {
    let h = harness().await;
    let (v1, v2, run) = scenario_run(
        &h,
        scenario!("08_capability_changed_same_id"),
        json!({"amount": 90}),
    )
    .await;
    let check = h.check(&run, &v2, BTreeMap::new()).await;
    assert_eq!(check.verdict, Verdict::Fail, "{check:#?}");
    assert!(
        format!("{:?}", check.reasons).contains("RECORD_PROVENANCE_MISMATCH"),
        "{check:#?}"
    );
    assert_eq!(h.bound(&run).await, v1.id);
}

/// 09: a record in a legacy or corrupt format, read inside a try. Refused:
/// it is not read as absent, nor caught.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scenario_09_legacy_or_corrupt_record() {
    let h = harness().await;
    let (v1, v2, run) = scenario_run(
        &h,
        scenario!("09_legacy_or_corrupt_record"),
        json!({"amount": 95}),
    )
    .await;
    // The record of `charge-deposit` as a store before versioned records
    // kept it: the bare value.
    let rewritten = sqlx::query(
        "UPDATE checkpoints SET state = $3 WHERE instance_id = $1 AND checkpoint_id = $2",
    )
    .bind(&run)
    .bind("charge-deposit")
    .bind(br#"{"chargeId":"ch-legacy"}"#.to_vec())
    .execute(&h.pool)
    .await
    .unwrap()
    .rows_affected();
    assert_eq!(rewritten, 1);
    let check = h.check(&run, &v2, BTreeMap::new()).await;
    assert_eq!(check.verdict, Verdict::Fail, "{check:#?}");
    assert!(
        format!("{:?}", check.reasons).contains("RECORD_FORMAT_INCOMPATIBLE"),
        "{check:#?}"
    );
    assert_eq!(h.bound(&run).await, v1.id);
}

/// 10: a new wait for a signal before the original pause. Warn: it parks on
/// another wake; moved, it is woken at once and waits for the signal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scenario_10_different_wake_point() {
    let h = harness().await;
    let (_, v2, run) = scenario_run(
        &h,
        scenario!("10_different_wake_point"),
        json!({"amount": 99}),
    )
    .await;
    let check = h.check(&run, &v2, BTreeMap::new()).await;
    assert_eq!(check.verdict, Verdict::Warn, "{check:#?}");
    let target = check.target.as_ref().unwrap();
    assert!(
        target
            .wakes
            .iter()
            .any(|wake| matches!(wake, ParkedOn::Signal { .. })),
        "{check:#?}"
    );
    assert_ne!(target.wakes, check.baseline.as_ref().unwrap().wakes);
    assert!(h.apply(&run, &v2, &check, BTreeMap::new()).await.woken);
    h.launch(&run, &v2.digest, LaunchKind::Wake).await;
    let parked = h.status(&run).await;
    assert_eq!(parked.status, InstanceStatus::Suspended, "{parked:?}");
    assert_eq!(
        parked.termination_reason.as_deref(),
        Some("waiting_signal"),
        "{parked:?}"
    );
}

/// 11: a step under way when the run parks (a call of an agent that
/// suspends), with a new effect in an untaken branch before it. Pass; the
/// step carries on and finishes under v2.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scenario_11_in_progress_step() {
    let h = harness().await;
    let wake = chrono::Utc::now().timestamp_millis() + SCENARIO_PAUSE_MS as i64;
    let (_, v2, run) = scenario_run(
        &h,
        scenario!("11_in_progress_step_and_required_input"),
        json!({"total": 21, "wake": wake}),
    )
    .await;
    let check = h.check(&run, &v2, BTreeMap::new()).await;
    assert_eq!(check.verdict, Verdict::Pass, "{check:#?}");
    assert!(
        check
            .baseline
            .as_ref()
            .unwrap()
            .wakes
            .contains(&ParkedOn::Call {
                key: "order".into()
            }),
        "{check:#?}"
    );
    h.apply(&run, &v2, &check, BTreeMap::new()).await;
    h.wake(&run, &v2.digest).await;
    let output = completed_output(&h, &run).await;
    assert_eq!(output, json!({"version": 2, "total": 42}));
    assert_eq!(h.started(&run, "audit-mail").await, 0);
}

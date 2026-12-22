// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Moving a parked run onto another version of its workflow (an upgrade).
//!
//! A run that sleeps for long (a delay, a wait for a signal or for other
//! runs) can be moved from the image it started on to an image of another
//! version of its workflow. The move is checked first, and refused where it
//! is not safe; it does not depend on the workflow being written for it.
//!
//! # The check
//!
//! [`RunUpgrades::check`] reads the run as it stands ([`RunSnapshot`]) and
//! replays it twice, each time once, against a copy of its records, with the
//! clock pinned before its next wake
//! ([`runtara_component_host::upgrade_check`]):
//!
//! 1. its own image: where it parks (its waits, or the call it was making)
//!    is the baseline, and the calls it was making are its calls under way;
//! 2. the target image, with any decisions given: what it was already done
//!    with is served from its records, so it is not done again.
//!
//! The target replay parks where the baseline does (`pass`), somewhere else
//! (`warn`), at a step with side effects that has no record (`decision`:
//! run it on wake, skip it, map a record to it, or stay), or fails, completes
//! or reads a record of another call (`fail`). Nothing of the run changes.
//!
//! # The move
//!
//! [`RunUpgrades::apply`] moves it, in one transaction under the run's lock,
//! only where the run is as the check found it (its fingerprint), parked
//! with no launch under way, and the target is an image of the same
//! workflow of the same tenant: it writes the decided records, moves the
//! image binding (which moves the run's key, `run_keys_on_rebind`), records
//! the move in `instance_rebinds` and an `instance_rebound` event, and wakes
//! the run now where a step is to run on wake.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use runtara_artifact_store::{ArtifactStore, Digest};
use runtara_component_host::instance_wait_host::InstanceWaitMode;
use runtara_component_host::runtime_host::InputActor;
use runtara_component_host::upgrade_check::{
    ExpectedWait, SeededInput, ShadowReport, ShadowSetup, ShadowStop, StepPlan,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};
use sqlx::{PgPool, Postgres, Row, Transaction};

use crate::error::{Error, Result};
use crate::runner::{Runner, ShadowEnd, ShadowHost, ShadowRun};

/// How long a replay of a check may take.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
/// The memory a replay of a check is given.
pub const CHECK_MEMORY_BYTES: u64 = 128 * 1024 * 1024;
/// How many records a replay of a check may read.
pub const CHECK_MAX_READS: u64 = 100_000;
/// How many replays run at once across the process, so checks never take the
/// room of runs.
pub const CHECK_CONCURRENCY: usize = 4;
/// Most concurrent replays a single tenant may hold at once, so one tenant
/// cannot starve every other tenant's upgrade checks and bulk jobs.
pub const CHECK_PER_TENANT_CONCURRENCY: usize = 2;
/// How long a check waits for a replay permit before returning `Busy`.
pub const CHECK_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a verified check approval stays valid for `apply`.
pub const CHECK_APPROVAL_TTL_SECS: i64 = 1_800;
/// How long before its next wake a run may still be checked: the pinned
/// clock stays this far before it, and a run due sooner is about to run.
pub const WAKE_MARGIN_MS: i64 = 2_000;

/// What to do with a step the check named.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", tag = "action")]
pub enum UpgradeDecision {
    /// Run it when the run wakes, which it does at once.
    Run,
    /// Record it as skipped: it is never run, and is `nil`. Only for a
    /// step whose value nothing reads, and that writes no state.
    Skip,
    /// Take the record kept under `from` (a step the target no longer has,
    /// most often the same step renamed) as this step's.
    Map {
        /// The key of the record moved.
        from: String,
    },
}

/// The verdict of a check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum Verdict {
    /// The target parks where the run is: it can be moved.
    Pass,
    /// It can be moved, and something differs: see the reasons.
    Warn,
    /// A step needs a decision before it can be moved.
    Decision,
    /// It cannot be moved onto the target.
    Fail,
    /// It cannot be checked as it is (running, about to wake, on no image of
    /// this lowering).
    Refused,
}

impl Verdict {
    /// Whether a run checked so may be moved.
    pub fn allows_move(self) -> bool {
        matches!(self, Self::Pass | Self::Warn)
    }
}

/// How one replay ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum ReplayEnd {
    /// It parked: on what, its `wakes` say.
    Parked,
    /// It is waiting on calls under way (its `wakes` name them), and its
    /// version's runtime replays no further.
    InFlight,
    /// It stopped at a step that needs a decision, or at a step that runs
    /// on wake.
    Stopped,
    /// It completed instead of parking.
    Completed,
    /// It failed: its `error` says why.
    #[default]
    Failed,
}

impl ReplayEnd {
    /// Whether the replay ended where a parked run is.
    pub fn parks(self) -> bool {
        matches!(self, Self::Parked | Self::InFlight)
    }
}

impl std::fmt::Display for ReplayEnd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Parked => "parked",
            Self::InFlight => "inFlight",
            Self::Stopped => "stopped",
            Self::Completed => "completed",
            Self::Failed => "failed",
        })
    }
}

/// What would wake a replay that parked.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum ParkedOn {
    /// A time.
    At {
        /// When.
        at: DateTime<Utc>,
    },
    /// A signal of the run.
    #[serde(rename_all = "camelCase")]
    Signal {
        /// The wait's id.
        signal_id: String,
    },
    /// Another run (a child run's call waits on one).
    #[serde(rename_all = "camelCase")]
    Instances {
        /// The run waited on.
        instance_id: String,
    },
    /// A resume of the paused run.
    Resume,
    /// A call under way.
    Call {
        /// The record key the call's outcome is kept under.
        key: String,
    },
}

impl std::fmt::Display for ParkedOn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::At { at } => write!(f, "at:{}", at.timestamp_millis()),
            Self::Signal { signal_id } => write!(f, "signal:{signal_id}"),
            Self::Instances { instance_id } => write!(f, "instances:{instance_id}"),
            Self::Resume => f.write_str("resume"),
            Self::Call { key } => write!(f, "call:{key}"),
        }
    }
}

/// Where one replay ended.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Position {
    /// How it ended.
    pub ended: ReplayEnd,
    /// What would wake it, in a stable order.
    pub wakes: Vec<ParkedOn>,
    /// The error it failed with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
    /// The waits for signals it made that the run had not.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub new_waits: Vec<String>,
    /// The steps it started.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub steps: Vec<String>,
}

/// What may be decided for a step that needs a decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum DecisionChoice {
    /// Run it when the run is moved, which wakes the run at once.
    Run,
    /// Record it as skipped.
    Skip,
    /// Take a record the target no longer reads (`mapFrom`).
    Map,
    /// Leave the run on its version.
    Stay,
}

impl std::fmt::Display for DecisionChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Run => "run",
            Self::Skip => "skip",
            Self::Map => "map",
            Self::Stay => "stay",
        })
    }
}

/// A step the target reaches that needs a decision.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct NeededDecision {
    /// Its record key: what a decision names it by.
    pub key: String,
    /// The id of the step.
    pub step_id: String,
    /// The step's name in the target version, as the run's step view shows
    /// it: its id where the compiler gives it no other.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub step_name: Option<String>,
    /// The capability it calls (`agent/capability`).
    pub capability: String,
    /// What it would be given.
    pub input: Value,
    /// What may be decided.
    pub choices: Vec<DecisionChoice>,
    /// Records of the run the target no longer reads that this step could
    /// take (the same effect): most often the same step renamed. A `map`
    /// decision names one by its `key`.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub map_from: Vec<OrphanedRecord>,
}

/// A record of the run the target did not read where the run's own version
/// did: what it recorded is left behind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OrphanedRecord {
    /// Its key: opaque, an identifier only.
    pub key: String,
    /// The effect the record says it is of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effect: Option<String>,
    /// The id of the step that made it, in the version the run is on.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub step_id: Option<String>,
    /// That step's name, as the run's step view shows it: its id where the
    /// compiler gives it no other.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub step_name: Option<String>,
    /// The version the run is on, whose step made it.
    pub version: i32,
}

/// What a check found.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct UpgradeCheck {
    /// The run.
    pub instance_id: String,
    /// What the check found.
    pub verdict: Verdict,
    /// The image the run is on.
    pub from_image_id: String,
    /// Its name (`<workflow>:<version>…`).
    pub from_image_name: String,
    /// The image the run would move onto.
    pub to_image_id: String,
    /// Its name.
    pub to_image_name: String,
    /// The run as the check saw it: a move is made only while it is still so.
    pub fingerprint: String,
    /// Why the verdict is what it is, in order.
    pub reasons: Vec<String>,
    /// The steps that need a decision (the first only: a check stops there;
    /// check again with a decision to find the next).
    pub decisions: Vec<NeededDecision>,
    /// Records the target leaves behind.
    pub orphaned: Vec<OrphanedRecord>,
    /// Where the run's own version parks on replay.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline: Option<Position>,
    /// Where the target parks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<Position>,
    /// Whether the run is explicitly paused: a move keeps it paused, and no
    /// step may run on wake.
    pub paused: bool,
}

/// What a move did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct UpgradeApplied {
    /// The run.
    pub instance_id: String,
    /// The image it was on.
    pub from_image_id: String,
    /// The image it is on now.
    pub to_image_id: String,
    /// The row of `instance_rebinds` it wrote.
    pub rebind_id: i64,
    /// Whether the run was woken to run a step now.
    pub woken: bool,
}

/// A parked run of a workflow that is not on a given image: one an upgrade
/// may move. Listed without being checked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct UpgradableRun {
    /// The run.
    pub instance_id: String,
    /// The image it is on.
    pub image_id: String,
    /// Its name (`<workflow>:<version>…`).
    pub image_name: String,
    /// The version it is on, read from the image's name; 0 if it says none.
    pub version: i32,
    /// Its label.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_label: Option<String>,
    /// What it is parked on, as stored (`sleeping`, `waiting_signal`,
    /// `waiting_instances`, …); none for a paused run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub termination_reason: Option<String>,
    /// Whether it is explicitly paused.
    pub paused: bool,
    /// When it wakes by itself, if it does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sleep_until: Option<DateTime<Utc>>,
    /// When it started.
    pub created_at: DateTime<Utc>,
    /// Whether it is about to wake (its wake was claimed, or it is due
    /// within moments): a check of it now is refused. A run not so marked
    /// may still be refused, for an answer that arrived since.
    pub wakes_soon: bool,
}

/// A page of [`UpgradableRun`]s, in run id order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct UpgradableRuns {
    /// The runs.
    pub runs: Vec<UpgradableRun>,
    /// Pass as `after` for the next page; none on the last.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_after: Option<String>,
    /// How many such runs there are in all: on the first page only (asked
    /// without `after`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub total: Option<i64>,
}

/// Most runs one page of [`RunUpgrades::upgradable`] lists.
pub const MAX_UPGRADABLE_PAGE: i64 = 500;

/// The version an image's name says (`<workflow>:<version>[@…]`), or 0.
pub fn image_version(name: &str) -> i32 {
    name.rsplit_once(':')
        .and_then(|(_, version)| version.split('@').next())
        .and_then(|version| version.parse().ok())
        .unwrap_or(0)
}

/// One move of a run onto another version, as `instance_rebinds` keeps it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RunUpgradeRecord {
    /// The image it left (`<workflow>:<version>…`).
    pub from_image_name: String,
    /// The image it moved onto.
    pub to_image_name: String,
    /// Who asked for it: the user id of the caller (the same kind of id as
    /// a run's `startedByUser`, which a console resolves to a name); none
    /// where nobody asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asked_by: Option<String>,
    /// What was decided for each step, by record key.
    pub decisions: BTreeMap<String, UpgradeDecision>,
    /// When it moved.
    pub at: DateTime<Utc>,
}

/// One step of an image's module, as its record keeps it
/// (`workflow.lispModule.steps`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModuleStep {
    step_id: String,
    kind: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    effect: Option<String>,
    #[serde(default = "yes")]
    result_used: bool,
}

fn yes() -> bool {
    true
}

/// An image, as a check reads it.
#[derive(Clone, Debug)]
struct CheckedImage {
    image_id: String,
    tenant_id: String,
    name: String,
    digest: Option<String>,
    metadata: Option<Value>,
}

impl CheckedImage {
    /// The workflow it is a version of.
    fn workflow(&self) -> &str {
        self.name.split(':').next().unwrap_or_default()
    }

    /// Its module's steps, where its record says them.
    fn steps(&self) -> Option<Vec<ModuleStep>> {
        let steps = self
            .metadata
            .as_ref()?
            .pointer("/workflow/lispModule/steps")?;
        serde_json::from_value(steps.clone()).ok()
    }
}

/// A wait for a signal of the run, as it stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct InputRow {
    request_id: String,
    signal_id: String,
    state: String,
    on_timeout: String,
    #[serde(skip)]
    payload: Option<Vec<u8>>,
    note: Option<String>,
    answered_by: Option<String>,
    accepted_at: Option<DateTime<Utc>>,
    #[serde(skip)]
    acceptance_context: Option<Vec<u8>>,
    closure_reason: Option<String>,
    deadline: Option<DateTime<Utc>>,
    wake_pending: bool,
}

fn extract_input_actor(
    answered_by: Option<&str>,
    acceptance_context: Option<&[u8]>,
) -> Option<InputActor> {
    if let Some(bytes) = acceptance_context
        && let Ok(parsed) = serde_json::from_slice::<Value>(bytes)
        && parsed.get("source").and_then(Value::as_str) == Some("user")
    {
        let scope = parsed.get("scope");
        let id = scope
            .and_then(|s| s.get("userId"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| answered_by.filter(|s| !s.is_empty()).map(str::to_owned));
        if let Some(id) = id {
            let name = scope
                .and_then(|s| s.get("name"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let email = scope
                .and_then(|s| s.get("email"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            return Some(InputActor { id, name, email });
        }
    }
    answered_by.filter(|s| !s.is_empty()).map(|id| InputActor {
        id: id.to_owned(),
        name: None,
        email: None,
    })
}

/// A wait for other runs of the run, as it stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct WaitRow {
    wait_id: String,
    mode: String,
    targets: Vec<String>,
    state: String,
    resolution: Option<String>,
    deadline: Option<DateTime<Utc>>,
}

/// A parked run, as a check and a move read it: everything a replay is
/// given, and everything whose change makes a check stale.
#[derive(Clone, Debug)]
pub struct RunSnapshot {
    tenant_id: String,
    instance_id: String,
    status: String,
    termination_reason: Option<String>,
    wake_reason: Option<String>,
    sleep_until: Option<DateTime<Utc>>,
    /// Until when the wake scheduler's claim of the run's wake holds: the
    /// run is about to be launched until then.
    wake_claimed_until: Option<DateTime<Utc>>,
    input: Vec<u8>,
    image: CheckedImage,
    checkpoints: BTreeMap<String, Vec<u8>>,
    state: Map<String, Value>,
    inputs: Vec<InputRow>,
    waits: Vec<WaitRow>,
    custom_signals: Vec<String>,
    lifecycle_signals: i64,
    active_launches: i64,
    /// Operations of the run under way that keep a continuation (a call
    /// of an agent that suspends, a control call).
    continuations: i64,
    input_wake_scheduled: bool,
    wait_target_wake_pending: bool,
}

impl RunSnapshot {
    /// Whether the run is explicitly paused.
    fn paused(&self) -> bool {
        self.status == "suspended"
            && self.termination_reason.is_none()
            && self.wake_reason.is_none()
    }

    /// A digest of everything a move must find unchanged.
    pub fn fingerprint(&self) -> String {
        let mut hash = Sha256::new();
        let mut put = |part: &[u8]| {
            hash.update((part.len() as u64).to_le_bytes());
            hash.update(part);
        };
        put(self.instance_id.as_bytes());
        put(self.image.image_id.as_bytes());
        put(self.status.as_bytes());
        put(self.termination_reason.as_deref().unwrap_or("").as_bytes());
        put(self.wake_reason.as_deref().unwrap_or("").as_bytes());
        put(self
            .sleep_until
            .map(|at| at.timestamp_millis().to_string())
            .unwrap_or_default()
            .as_bytes());
        put(self
            .wake_claimed_until
            .map(|at| at.timestamp_millis().to_string())
            .unwrap_or_default()
            .as_bytes());
        put(&(self.checkpoints.len() as u64).to_le_bytes());
        for (key, state) in &self.checkpoints {
            put(key.as_bytes());
            put(&Sha256::digest(state));
        }
        put(Value::Object(self.state.clone()).to_string().as_bytes());
        put(&(self.inputs.len() as u64).to_le_bytes());
        for input in &self.inputs {
            put(serde_json::to_string(input).unwrap_or_default().as_bytes());
        }
        put(&(self.waits.len() as u64).to_le_bytes());
        for wait in &self.waits {
            put(serde_json::to_string(wait).unwrap_or_default().as_bytes());
        }
        put(&(self.custom_signals.len() as u64).to_le_bytes());
        for signal in &self.custom_signals {
            put(signal.as_bytes());
        }
        put(&self.lifecycle_signals.to_le_bytes());
        put(&self.active_launches.to_le_bytes());
        put(&self.continuations.to_le_bytes());
        put(&[u8::from(self.input_wake_scheduled)]);
        put(&[u8::from(self.wait_target_wake_pending)]);
        hash.finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// How many calls the run has under way that it waits on: its pending
    /// waits for other runs (a child run's call waits on one) and its
    /// operations that keep a continuation.
    fn calls_under_way(&self) -> i64 {
        self.waits
            .iter()
            .filter(|wait| wait.state == "pending")
            .count() as i64
            + self.continuations
    }

    /// Why the run cannot be checked or moved as it is, if it cannot.
    fn refusal(&self, now: DateTime<Utc>) -> Option<String> {
        if self.status != "suspended" {
            return Some(format!(
                "the run is {}: only a parked run is moved",
                self.status
            ));
        }
        if self.active_launches > 0 {
            return Some("the run has a launch under way".into());
        }
        if self.lifecycle_signals > 0 {
            return Some("the run has a pause, resume or cancel waiting for it".into());
        }
        if self.input_wake_scheduled
            || self.wait_target_wake_pending
            || !self.custom_signals.is_empty()
            || self.inputs.iter().any(|input| input.wake_pending)
        {
            return Some("an answer is waiting for the run, which is about to wake".into());
        }
        if self.waits.iter().any(|wait| wait.state == "resolved") {
            return Some("a wait of the run has ended, and it is about to wake".into());
        }
        // A timer's wake the scheduler claimed and has not launched yet: the
        // claim moved `sleep_until` to its lease, so it reads as parked.
        if self.wake_claimed_until.is_some_and(|until| until > now) {
            return Some("the run's wake was claimed: it is about to wake".into());
        }
        if let Some(due) = self.earliest_due()
            && due.timestamp_millis() - now.timestamp_millis() < WAKE_MARGIN_MS
        {
            return Some("the run is about to wake".into());
        }
        None
    }

    /// The soonest the run wakes by itself.
    fn earliest_due(&self) -> Option<DateTime<Utc>> {
        let inputs = self
            .inputs
            .iter()
            .filter(|input| input.state == "open" && input.on_timeout != "remind")
            .filter_map(|input| input.deadline);
        let waits = self
            .waits
            .iter()
            .filter(|wait| wait.state == "pending")
            .filter_map(|wait| wait.deadline);
        self.sleep_until
            .into_iter()
            .chain(inputs)
            .chain(waits)
            .min()
    }

    /// The run's pending waits for other runs, for replay target/mode checking.
    fn pending_waits(&self) -> BTreeMap<String, ExpectedWait> {
        self.waits
            .iter()
            .filter(|wait| wait.state == "pending")
            .map(|wait| {
                let mode = if wait.mode == "any" {
                    InstanceWaitMode::Any
                } else {
                    InstanceWaitMode::All
                };
                (
                    wait.wait_id.clone(),
                    ExpectedWait {
                        mode,
                        instance_ids: wait.targets.clone(),
                    },
                )
            })
            .collect()
    }

    /// The run's waits for other runs that are already closed.
    fn closed_waits(&self) -> BTreeSet<String> {
        self.waits
            .iter()
            .filter(|wait| wait.state == "closed")
            .map(|wait| wait.wait_id.clone())
            .collect()
    }

    /// The pinned clock of a replay: now, kept before the run's next wake.
    fn pinned_clock(&self, now: DateTime<Utc>) -> u64 {
        let now = now.timestamp_millis();
        let pinned = match self.earliest_due() {
            Some(due) => now.min(due.timestamp_millis() - WAKE_MARGIN_MS),
            None => now,
        };
        u64::try_from(pinned).unwrap_or_default()
    }

    /// The run's waits for signals, as a replay is given them.
    fn seeded_inputs(&self) -> BTreeMap<String, SeededInput> {
        self.inputs
            .iter()
            .map(|input| {
                let seeded = match input.state.as_str() {
                    "accepted" => SeededInput::Accepted {
                        payload: input.payload.clone().unwrap_or_default(),
                        note: input.note.clone(),
                        answered_by: extract_input_actor(
                            input.answered_by.as_deref(),
                            input.acceptance_context.as_deref(),
                        ),
                        accepted_at: input.accepted_at.map(|ts| ts.to_rfc3339()),
                    },
                    "closed" => SeededInput::Closed {
                        reason: input
                            .closure_reason
                            .clone()
                            .unwrap_or_else(|| "closed".into()),
                    },
                    _ => SeededInput::Open,
                };
                (input.signal_id.clone(), seeded)
            })
            .collect()
    }
}

/// How a run's records change under decisions: records added, and records
/// moved away from their key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Decided {
    added: BTreeMap<String, Vec<u8>>,
    moved: BTreeMap<String, String>,
    plans: BTreeMap<String, StepPlan>,
}

/// The decision a step allows, by its kind, whether its value is read, and
/// whether the run is paused.
fn choices_for(step: Option<&ModuleStep>, paused: bool) -> Vec<DecisionChoice> {
    let mut choices = Vec::new();
    if !paused {
        choices.push(DecisionChoice::Run);
    }
    if step.is_some_and(skippable) {
        choices.push(DecisionChoice::Skip);
    }
    choices.push(DecisionChoice::Map);
    choices.push(DecisionChoice::Stay);
    choices
}

/// Canonical digest of a decisions map so a verified check binds the exact
/// decisions `apply` receives.
pub(crate) fn decisions_hash(decisions: &BTreeMap<String, UpgradeDecision>) -> String {
    let bytes = serde_json::to_vec(decisions).unwrap_or_default();
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Whether a step may be recorded as skipped: nothing reads its value, and
/// it writes no state another step or the run's key reads.
fn skippable(step: &ModuleStep) -> bool {
    !step.result_used && step.kind != "SetState"
}

/// The step id a group record key names, if the key is one.
fn group_step(key: &str) -> Option<String> {
    let parsed = runtara_durable_keys::parse(key).ok()?;
    if parsed.record().is_some() {
        return None;
    }
    parsed
        .frames()
        .last()
        .map(|frame| frame.step_id().to_owned())
}

/// A step's name as a view of the run shows it: its name, or its id where
/// it has none (a step named by its binding has its name for an id).
fn shown_name(step: Option<&ModuleStep>, step_id: &str) -> String {
    step.and_then(|step| step.name.clone())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| step_id.to_owned())
}

/// The step id the innermost frame of any record key names.
fn step_of_key(key: &str) -> Option<String> {
    let parsed = runtara_durable_keys::parse(key).ok()?;
    parsed
        .frames()
        .last()
        .map(|frame| frame.step_id().to_owned())
}

/// Turns `decisions` into the records they add and move, checked against the
/// target's steps and the run's records.
fn decide(
    decisions: &BTreeMap<String, UpgradeDecision>,
    steps: &[ModuleStep],
    records: &BTreeMap<String, Vec<u8>>,
    paused: bool,
) -> std::result::Result<Decided, String> {
    let mut decided = Decided::default();
    for (key, decision) in decisions {
        let step_id =
            group_step(key).ok_or_else(|| format!("`{key}` is not the record key of a step"))?;
        let step = steps
            .iter()
            .find(|step| step.step_id == step_id)
            .ok_or_else(|| format!("the target has no step `{step_id}` (`{key}`)"))?;
        if records.contains_key(key) {
            return Err(format!("`{key}` has a record already: it is done"));
        }
        let meta = runtara_plug_durable::group_meta(&step.kind, step.effect.as_deref());
        match decision {
            UpgradeDecision::Run => {
                if paused {
                    return Err(format!(
                        "the run is paused: `{key}` cannot run on wake; resume it first"
                    ));
                }
                decided.plans.insert(key.clone(), StepPlan::Run);
            }
            UpgradeDecision::Skip => {
                if !skippable(step) {
                    return Err(format!(
                        "`{key}` cannot be skipped: {}",
                        if step.kind == "SetState" {
                            "it writes state"
                        } else {
                            "its value is read"
                        }
                    ));
                }
                decided
                    .added
                    .insert(key.clone(), runtara_plug_durable::encode_skipped(&meta));
            }
            UpgradeDecision::Map { from } => {
                if group_step(from).is_none() {
                    return Err(format!("`{from}` is not the record of a finished step"));
                }
                let bytes = records
                    .get(from)
                    .ok_or_else(|| format!("the run has no record `{from}`"))?;
                let record = runtara_plug_durable::decode_record(bytes)
                    .map_err(|error| format!("the record `{from}`: {error}"))?;
                if record.kind != runtara_plug_durable::RecordKind::Value {
                    return Err(format!("`{from}` recorded no value (an error, or skipped)"));
                }
                if record.meta != meta {
                    return Err(format!(
                        "`{from}` is a record of `{}`, and `{key}` is `{meta}`",
                        record.meta
                    ));
                }
                if decided.moved.values().any(|moved| moved == from) {
                    return Err(format!("`{from}` is mapped twice"));
                }
                decided.added.insert(key.clone(), bytes.clone());
                decided.moved.insert(key.clone(), from.clone());
            }
        }
    }
    Ok(decided)
}

/// A wake as a check compares it.
fn parked_on(wake: &runtara_workflow_api::Wake) -> ParkedOn {
    match wake {
        runtara_workflow_api::Wake::At(at) => ParkedOn::At {
            at: DateTime::<Utc>::from_timestamp_millis(*at as i64).unwrap_or_default(),
        },
        runtara_workflow_api::Wake::OnSignal(wait) => ParkedOn::Signal {
            signal_id: wait.checkpoint_id.clone(),
        },
        runtara_workflow_api::Wake::OnResume => ParkedOn::Resume,
        runtara_workflow_api::Wake::Instances(id) => ParkedOn::Instances {
            instance_id: id.clone(),
        },
    }
}

/// Wakes as a reason shows them.
fn wakes_text(wakes: &[ParkedOn]) -> String {
    let names: Vec<String> = wakes.iter().map(ToString::to_string).collect();
    format!("[{}]", names.join(", "))
}

/// Where a replay ended, from how it ended and what its host saw.
fn position(end: &ShadowEnd, report: &ShadowReport) -> Position {
    let mut position = Position {
        new_waits: report.new_inputs.clone(),
        steps: report.steps.clone(),
        ..Position::default()
    };
    // The calls under way the replay suspended on, each a wake of its own:
    // the run is woken when one ends.
    let calls_under_way = || {
        report
            .in_flight
            .keys()
            .map(|key| ParkedOn::Call { key: key.clone() })
            .collect::<Vec<_>>()
    };
    match (&report.stop, end) {
        (Some(ShadowStop::NewStep { .. } | ShadowStop::RunOnWake { .. }), _) => {
            position.ended = ReplayEnd::Stopped;
        }
        (Some(ShadowStop::InFlightMismatch { key, was, now }), _) => {
            position.ended = ReplayEnd::Failed;
            position.error = Some(json!({
                "code": "UPGRADE_CHECK_IN_FLIGHT_MISMATCH",
                "message": format!("in-flight step `{key}` changed capability from `{was}` to `{now}`"),
            }));
        }
        (Some(ShadowStop::TooManyReads { reads }), _) => {
            position.ended = ReplayEnd::Failed;
            position.error = Some(json!({
                "code": "UPGRADE_CHECK_TOO_MANY_READS",
                "message": format!("the replay read {reads} records"),
            }));
        }
        (Some(ShadowStop::MemoryLimit { bytes }), _) => {
            position.ended = ReplayEnd::Failed;
            position.error = Some(json!({
                "code": "UPGRADE_CHECK_MEMORY_LIMIT",
                "message": format!("the replay wrote {bytes} ephemeral bytes"),
            }));
        }
        (None, ShadowEnd::Parked(wakes)) => {
            position.ended = ReplayEnd::Parked;
            let under_way = calls_under_way();
            // A call answered as under way suspends on a resume, which only
            // stands for it.
            let mut names: Vec<ParkedOn> = wakes
                .iter()
                .map(parked_on)
                .filter(|wake| report.in_flight.is_empty() || *wake != ParkedOn::Resume)
                .chain(under_way)
                .collect();
            names.sort();
            names.dedup();
            position.wakes = names;
        }
        // An artifact whose runtime does not know a call under way ends at
        // the first one it is told of: it is where the run is.
        (None, ShadowEnd::Failed { .. }) if !report.in_flight.is_empty() => {
            position.ended = ReplayEnd::InFlight;
            position.wakes = calls_under_way();
        }
        (None, ShadowEnd::Completed(_)) => position.ended = ReplayEnd::Completed,
        (None, ShadowEnd::Failed { code, message }) => {
            position.ended = ReplayEnd::Failed;
            position.error = Some(json!({"code": code, "message": message}));
        }
    }
    position
}

/// Why the run's own replay did not reach every call the run is making,
/// if it did not: its version's runtime predates the answer that a call is
/// under way, so the replay ended at the first such call, and the run has
/// more than one under way (parallel bodies). The rest are not compared.
fn partly_replayed(
    end: &ShadowEnd,
    report: &ShadowReport,
    snapshot: &RunSnapshot,
) -> Option<String> {
    let ended_at_a_call = matches!(end, ShadowEnd::Failed { .. }) && !report.in_flight.is_empty();
    let under_way = snapshot.calls_under_way();
    (ended_at_a_call && under_way > report.in_flight.len() as i64).then(|| {
        format!(
            "the run is making {under_way} calls, and its version's runtime replays only \
             the first it reaches: compiled before a call under way could be replayed, it \
             cannot be checked"
        )
    })
}

/// The verdict of a check from its two replays. `orphaned` are the run's
/// records the baseline read and the target did not. Returns `(verdict,
/// reasons, decisions, wakes_changed)`.
fn judge(
    baseline: (&ShadowEnd, &ShadowReport),
    target: (&ShadowEnd, &ShadowReport),
    target_steps: &[ModuleStep],
    orphaned: &[OrphanedRecord],
    paused: bool,
) -> (Verdict, Vec<String>, Vec<NeededDecision>, bool) {
    let mut reasons = Vec::new();
    let base = position(baseline.0, baseline.1);
    if !baseline.1.violations.is_empty() || !target.1.violations.is_empty() {
        let violations: Vec<&String> = baseline
            .1
            .violations
            .iter()
            .chain(&target.1.violations)
            .collect();
        reasons.push(format!(
            "a replay called what a check does not allow: {violations:?}"
        ));
        return (Verdict::Fail, reasons, Vec::new(), false);
    }
    if !base.ended.parks() {
        reasons.push(format!(
            "the run's own version does not park where the run is when it is replayed \
             ({}{}): it cannot be checked",
            base.ended,
            base.error
                .as_ref()
                .map(|error| format!(": {error}"))
                .unwrap_or_default()
        ));
        return (Verdict::Fail, reasons, Vec::new(), false);
    }
    let moved = position(target.0, target.1);
    match &target.1.stop {
        Some(ShadowStop::InFlightMismatch { key, was, now }) => {
            reasons.push(format!(
                "in-flight step `{key}` changed capability from `{was}` to `{now}`: \
                 the run cannot move onto this version while that call is under way"
            ));
            return (Verdict::Fail, reasons, Vec::new(), false);
        }
        Some(ShadowStop::NewStep {
            key,
            step_id,
            capability,
            input,
        }) => {
            let step = target_steps.iter().find(|step| &step.step_id == step_id);
            let target_ids: BTreeSet<&str> = target_steps
                .iter()
                .map(|step| step.step_id.as_str())
                .collect();
            let map_from = orphaned
                .iter()
                .filter(|record| {
                    // Do not suggest mapping from a downstream step that still
                    // exists in the target workflow and was only unreached
                    // because replay stopped early at this new step.
                    if group_step(&record.key)
                        .as_deref()
                        .is_some_and(|id| target_ids.contains(id))
                    {
                        return false;
                    }
                    let meta = step.map(|step| {
                        runtara_plug_durable::group_meta(&step.kind, step.effect.as_deref())
                    });
                    record.effect.is_some() && record.effect == meta
                })
                .cloned()
                .collect();
            reasons.push(format!(
                "`{key}` ({capability}) has side effects and no record: the run never \
                 made it (a new step, or one renamed). Decide whether it runs on wake, \
                 is skipped, takes a record, or the run stays."
            ));
            return (
                Verdict::Decision,
                reasons,
                vec![NeededDecision {
                    key: key.clone(),
                    step_id: step_id.clone(),
                    step_name: Some(shown_name(step, step_id)),
                    capability: capability.clone(),
                    input: input.clone(),
                    choices: choices_for(step, paused),
                    map_from,
                }],
                false,
            );
        }
        Some(ShadowStop::RunOnWake { key, .. }) => {
            reasons.push(format!(
                "`{key}` runs when the run wakes, which it does at once; what follows it \
                 is not checked"
            ));
            return (Verdict::Warn, reasons, Vec::new(), false);
        }
        _ => {}
    }
    match moved.ended {
        ReplayEnd::Parked | ReplayEnd::InFlight => {}
        ReplayEnd::Completed => {
            reasons.push("the target completes on replay instead of parking".into());
            return (Verdict::Fail, reasons, Vec::new(), false);
        }
        _ => {
            reasons.push(format!(
                "the target fails on replay{}",
                moved
                    .error
                    .as_ref()
                    .map(|error| format!(": {error}"))
                    .unwrap_or_default()
            ));
            return (Verdict::Fail, reasons, Vec::new(), false);
        }
    }
    let mut verdict = Verdict::Pass;
    let wakes_changed = moved.wakes != base.wakes;
    if wakes_changed {
        if paused {
            reasons.push(format!(
                "the run is paused and the target parks elsewhere (on {}, where the run \
                 parks on {}): resume it before moving so it can re-park on the new waits",
                wakes_text(&moved.wakes),
                wakes_text(&base.wakes)
            ));
            return (Verdict::Fail, reasons, Vec::new(), true);
        }
        verdict = Verdict::Warn;
        reasons.push(format!(
            "the target parks elsewhere: on {}, where the run parks on {}; moving \
             will wake the run so it re-parks on the target's waits",
            wakes_text(&moved.wakes),
            wakes_text(&base.wakes)
        ));
    }
    if !orphaned.is_empty() {
        verdict = Verdict::Warn;
        reasons.push(format!(
            "the target does not read {} record(s) of the run: what they did is not \
             done again, and nothing after reads it",
            orphaned.len()
        ));
    }
    (verdict, reasons, Vec::new(), wakes_changed)
}

/// The run's records the baseline read and the target did not, with the
/// effect each says it is of. When the target stopped early (e.g. at a
/// `NewStep` or `RunOnWake`), downstream records whose step id still exists in
/// `target_steps` are excluded because the target simply did not reach them
/// yet.
fn orphaned_records(
    baseline: &ShadowReport,
    target: &ShadowReport,
    target_steps: &[ModuleStep],
    records: &BTreeMap<String, Vec<u8>>,
    moved: &BTreeMap<String, String>,
    run_steps: &[ModuleStep],
    run_version: i32,
) -> Vec<OrphanedRecord> {
    let moved: BTreeSet<&String> = moved.values().collect();
    let stopped_early = matches!(
        target.stop,
        Some(ShadowStop::NewStep { .. } | ShadowStop::RunOnWake { .. })
    );
    let target_ids: BTreeSet<&str> = if stopped_early {
        target_steps
            .iter()
            .map(|step| step.step_id.as_str())
            .collect()
    } else {
        BTreeSet::new()
    };
    baseline
        .read
        .iter()
        .filter(|key| {
            !runtara_core::persistence::checkpoint_scope::is_capture_checkpoint(key)
                && !target.read.contains(*key)
                && !moved.contains(key)
        })
        .filter(|key| {
            !stopped_early
                || !group_step(key)
                    .as_deref()
                    .is_some_and(|id| target_ids.contains(id))
        })
        .map(|key| {
            let step_id = step_of_key(key);
            let step_name = step_id
                .as_deref()
                .map(|id| shown_name(run_steps.iter().find(|step| step.step_id == id), id));
            OrphanedRecord {
                key: key.clone(),
                effect: records
                    .get(key)
                    .and_then(|bytes| runtara_plug_durable::decode_record(bytes).ok())
                    .map(|record| record.meta.to_owned()),
                step_id,
                step_name,
                version: run_version,
            }
        })
        .collect()
}

/// Checks and moves of parked runs onto other versions of their workflows.
#[derive(Clone)]
pub struct RunUpgrades {
    pool: PgPool,
    runner: Arc<dyn Runner>,
    artifacts: Arc<dyn ArtifactStore>,
}

fn replays() -> &'static tokio::sync::Semaphore {
    static REPLAYS: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    REPLAYS.get_or_init(|| tokio::sync::Semaphore::new(CHECK_CONCURRENCY))
}

fn tenant_replays(tenant_id: &str) -> Arc<tokio::sync::Semaphore> {
    static TENANTS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, Arc<tokio::sync::Semaphore>>>,
    > = std::sync::OnceLock::new();
    let map = TENANTS.get_or_init(Default::default);
    let mut guard = map
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(
        guard
            .entry(tenant_id.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(CHECK_PER_TENANT_CONCURRENCY))),
    )
}

/// What a check is asked.
#[derive(Clone, Debug, Default)]
pub struct CheckRequest {
    /// Whose run it is.
    pub tenant_id: String,
    /// The run.
    pub instance_id: String,
    /// The image to move the run onto.
    pub target_image_id: String,
    /// Whether each capability (`agent/capability`) has side effects.
    pub side_effects: BTreeMap<String, bool>,
    /// Decisions for steps an earlier check named.
    pub decisions: BTreeMap<String, UpgradeDecision>,
}

/// What a move is asked.
#[derive(Clone, Debug, Default)]
pub struct ApplyRequest {
    /// Whose run it is.
    pub tenant_id: String,
    /// The run.
    pub instance_id: String,
    /// The image to move it onto.
    pub target_image_id: String,
    /// The fingerprint of the check that allowed it.
    pub fingerprint: String,
    /// The decisions the check was given.
    pub decisions: BTreeMap<String, UpgradeDecision>,
    /// Who asked for it.
    pub asked_by: Option<String>,
    /// How long after the move a run woken to run a step wakes: a bulk
    /// upgrade spreads the wakes of the runs it moves.
    pub wake_delay: Duration,
}

impl RunUpgrades {
    /// Checks and moves over the runtime database, the runner checks are
    /// replayed on and the artifact store.
    pub fn new(pool: PgPool, runner: Arc<dyn Runner>, artifacts: Arc<dyn ArtifactStore>) -> Self {
        Self {
            pool,
            runner,
            artifacts,
        }
    }

    async fn image(
        tx: &mut Transaction<'_, Postgres>,
        image_id: &str,
    ) -> Result<Option<CheckedImage>> {
        let row = sqlx::query(
            "SELECT image_id, tenant_id, name, binary_digest, metadata::text AS metadata \
             FROM images WHERE image_id = $1",
        )
        .bind(image_id)
        .fetch_optional(&mut **tx)
        .await?;
        Ok(row.map(|row| CheckedImage {
            image_id: row.get("image_id"),
            tenant_id: row.get("tenant_id"),
            name: row.get("name"),
            digest: row.get("binary_digest"),
            metadata: row
                .get::<Option<String>, _>("metadata")
                .and_then(|text| serde_json::from_str(&text).ok()),
        }))
    }

    /// The run as it stands, read in `tx`; `lock` takes the run's row lock
    /// first (a move's).
    async fn snapshot_in(
        tx: &mut Transaction<'_, Postgres>,
        tenant_id: &str,
        instance_id: &str,
        lock: bool,
    ) -> Result<RunSnapshot> {
        let sql = format!(
            "SELECT i.tenant_id, i.status::text AS status, \
                    i.termination_reason::text AS termination_reason, i.wake_reason, \
                    i.sleep_until, i.wake_claimed_until, i.input, ii.image_id \
             FROM instances i JOIN instance_images ii ON ii.instance_id = i.instance_id \
             WHERE i.instance_id = $1 AND i.tenant_id = $2{}",
            if lock { " FOR UPDATE OF i, ii" } else { "" }
        );
        let row = sqlx::query(&sql)
            .bind(instance_id)
            .bind(tenant_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(|| Error::InstanceNotFound(instance_id.to_owned()))?;
        let image_id: String = row.get("image_id");
        let image = Self::image(tx, &image_id)
            .await?
            .ok_or_else(|| Error::ImageNotFound(image_id.clone()))?;
        let checkpoints = sqlx::query(
            "SELECT checkpoint_id, state FROM checkpoints \
             WHERE instance_id = $1 AND NOT is_retry_attempt ORDER BY checkpoint_id",
        )
        .bind(instance_id)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(|row| (row.get::<String, _>(0), row.get::<Vec<u8>, _>(1)))
        .collect();
        let state = sqlx::query_scalar::<_, String>(
            "SELECT state::text FROM instance_state WHERE instance_id = $1",
        )
        .bind(instance_id)
        .fetch_optional(&mut **tx)
        .await?
        .and_then(|text| serde_json::from_str::<Map<String, Value>>(&text).ok())
        .unwrap_or_default();
        let inputs = sqlx::query(
            "SELECT request_id, signal_id, state, on_timeout, accepted_payload, \
                    note, answered_by, accepted_at, acceptance_context, \
                    closure_reason, deadline, wake_pending \
             FROM instance_input_requests WHERE instance_id = $1 \
             ORDER BY signal_id, created_at, request_id",
        )
        .bind(instance_id)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(|row| InputRow {
            request_id: row.get("request_id"),
            signal_id: row.get("signal_id"),
            state: row.get("state"),
            on_timeout: row.get("on_timeout"),
            payload: row.get("accepted_payload"),
            note: row.get("note"),
            answered_by: row.get("answered_by"),
            accepted_at: row.get("accepted_at"),
            acceptance_context: row.get("acceptance_context"),
            closure_reason: row.get("closure_reason"),
            deadline: row.get("deadline"),
            wake_pending: row.get("wake_pending"),
        })
        .collect();
        let waits = sqlx::query(
            "SELECT wait_id, mode, targets, state, resolution, deadline FROM instance_waits \
             WHERE waiter_instance_id = $1 ORDER BY wait_id",
        )
        .bind(instance_id)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(|row| WaitRow {
            wait_id: row.get("wait_id"),
            mode: row.get("mode"),
            targets: row.get("targets"),
            state: row.get("state"),
            resolution: row.get("resolution"),
            deadline: row.get("deadline"),
        })
        .collect();
        let custom_signals = sqlx::query_scalar(
            "SELECT checkpoint_id FROM pending_checkpoint_signals \
             WHERE instance_id = $1 ORDER BY checkpoint_id",
        )
        .bind(instance_id)
        .fetch_all(&mut **tx)
        .await?;
        let lifecycle_signals: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pending_signals \
             WHERE instance_id = $1 AND acknowledged_at IS NULL",
        )
        .bind(instance_id)
        .fetch_one(&mut **tx)
        .await?;
        let input_wake_scheduled: bool = sqlx::query_scalar(
            "SELECT COALESCE(bool_or(wake_scheduled), FALSE) \
             FROM instance_input_parks WHERE instance_id = $1",
        )
        .bind(instance_id)
        .fetch_one(&mut **tx)
        .await?;
        let wait_target_wake_pending: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM instance_wait_targets \
             WHERE waiter_instance_id = $1 AND wake_pending)",
        )
        .bind(instance_id)
        .fetch_one(&mut **tx)
        .await?;
        let active: Vec<&str> = crate::launch_queue::LaunchState::OWNED
            .iter()
            .map(|state| state.as_str())
            .collect();
        let active_launches: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM instance_launches \
             WHERE instance_id = $1 AND state = ANY($2)",
        )
        .bind(instance_id)
        .bind(&active)
        .fetch_one(&mut **tx)
        .await?;
        let continuations: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM instance_agent_continuations WHERE instance_id = $1",
        )
        .bind(instance_id)
        .fetch_one(&mut **tx)
        .await?;
        Ok(RunSnapshot {
            tenant_id: row.get("tenant_id"),
            instance_id: instance_id.to_owned(),
            status: row.get("status"),
            termination_reason: row.get("termination_reason"),
            wake_reason: row.get("wake_reason"),
            sleep_until: row.get("sleep_until"),
            wake_claimed_until: row.get("wake_claimed_until"),
            input: row.get::<Option<Vec<u8>>, _>("input").unwrap_or_default(),
            image,
            checkpoints,
            state,
            inputs,
            waits,
            custom_signals,
            lifecycle_signals,
            active_launches,
            continuations,
            input_wake_scheduled,
            wait_target_wake_pending,
        })
    }

    /// The image `instance_id` of `tenant_id` is bound to: its id and name.
    pub async fn bound_image(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<Option<(String, String)>> {
        Ok(sqlx::query_as(
            "SELECT im.image_id, im.name FROM instances i \
             JOIN instance_images ii ON ii.instance_id = i.instance_id \
             JOIN images im ON im.image_id = ii.image_id \
             WHERE i.instance_id = $1 AND i.tenant_id = $2",
        )
        .bind(instance_id)
        .bind(tenant_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// `workflow_id`'s parked runs that are not on `to_image_id`, in run id
    /// order after `after`, at most `limit` (capped at
    /// [`MAX_UPGRADABLE_PAGE`]). Nothing is checked: a run listed may still be
    /// refused or need a decision.
    pub async fn upgradable(
        &self,
        tenant_id: &str,
        workflow_id: &str,
        to_image_id: &str,
        after: Option<&str>,
        limit: i64,
    ) -> Result<UpgradableRuns> {
        let limit = limit.clamp(1, MAX_UPGRADABLE_PAGE);
        const PARKED_NOT_ON: &str = "FROM instances i \
             JOIN instance_images ii ON ii.instance_id = i.instance_id \
             JOIN images im ON im.image_id = ii.image_id \
             WHERE i.tenant_id = $1 AND split_part(im.name, ':', 1) = $2 \
               AND ii.image_id <> $3 AND i.status = 'suspended'";
        let rows = sqlx::query(&format!(
            "SELECT i.instance_id, ii.image_id, im.name, i.run_label, \
                    i.termination_reason::text AS termination_reason, i.wake_reason, \
                    i.sleep_until, i.created_at, \
                    (i.wake_claimed_until > clock_timestamp() \
                     OR i.sleep_until < clock_timestamp() \
                        + make_interval(secs => $6::double precision)) IS TRUE AS wakes_soon \
             {PARKED_NOT_ON} \
               AND i.instance_id COLLATE \"C\" > $4 \
             ORDER BY i.instance_id COLLATE \"C\" LIMIT $5"
        ))
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(to_image_id)
        .bind(after.unwrap_or(""))
        .bind(limit + 1)
        .bind(WAKE_MARGIN_MS as f64 / 1000.0)
        .fetch_all(&self.pool)
        .await?;
        let total = match after {
            Some(_) => None,
            None => Some(
                sqlx::query_scalar::<_, i64>(&format!("SELECT count(*) {PARKED_NOT_ON}"))
                    .bind(tenant_id)
                    .bind(workflow_id)
                    .bind(to_image_id)
                    .fetch_one(&self.pool)
                    .await?,
            ),
        };
        let more = rows.len() as i64 > limit;
        let runs: Vec<UpgradableRun> = rows
            .into_iter()
            .take(limit as usize)
            .map(|row| {
                let name: String = row.get("name");
                let termination_reason: Option<String> = row.get("termination_reason");
                let wake_reason: Option<String> = row.get("wake_reason");
                UpgradableRun {
                    instance_id: row.get("instance_id"),
                    image_id: row.get("image_id"),
                    version: image_version(&name),
                    image_name: name,
                    run_label: row.get("run_label"),
                    paused: termination_reason.is_none() && wake_reason.is_none(),
                    termination_reason,
                    sleep_until: row.get("sleep_until"),
                    created_at: row.get("created_at"),
                    wakes_soon: row.get("wakes_soon"),
                }
            })
            .collect();
        Ok(UpgradableRuns {
            next_after: more
                .then(|| runs.last().map(|run| run.instance_id.clone()))
                .flatten(),
            runs,
            total,
        })
    }

    /// Every move of `instance_id` onto another version, oldest first.
    pub async fn history(
        &self,
        tenant_id: &str,
        instance_id: &str,
    ) -> Result<Vec<RunUpgradeRecord>> {
        Ok(sqlx::query(
            "SELECT from_image_name, to_image_name, asked_by, decisions::text AS decisions, \
                    created_at \
             FROM instance_rebinds WHERE instance_id = $1 AND tenant_id = $2 ORDER BY id",
        )
        .bind(instance_id)
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(|row| RunUpgradeRecord {
            from_image_name: row.get("from_image_name"),
            to_image_name: row.get("to_image_name"),
            asked_by: row.get("asked_by"),
            decisions: serde_json::from_str(&row.get::<String, _>("decisions")).unwrap_or_default(),
            at: row.get("created_at"),
        })
        .collect())
    }

    /// The run as it stands now.
    pub async fn snapshot(&self, tenant_id: &str, instance_id: &str) -> Result<RunSnapshot> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await?;
        let snapshot = Self::snapshot_in(&mut tx, tenant_id, instance_id, false).await?;
        tx.commit().await?;
        Ok(snapshot)
    }

    /// The target image, if a run of `snapshot` may move onto it.
    async fn target(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        snapshot: &RunSnapshot,
        target_image_id: &str,
    ) -> Result<std::result::Result<CheckedImage, String>> {
        let Some(target) = Self::image(tx, target_image_id).await? else {
            return Ok(Err(format!("no image `{target_image_id}`")));
        };
        Ok(if target.tenant_id != snapshot.tenant_id {
            Err(format!("no image `{target_image_id}`"))
        } else if target.workflow() != snapshot.image.workflow() {
            Err("the target is an image of another workflow".into())
        } else if target.image_id == snapshot.image.image_id {
            Err("the run is on that image already".into())
        } else if target.digest.is_none() || snapshot.image.digest.is_none() {
            Err("an image has no artifact in the store".into())
        } else if target.steps().is_none() || snapshot.image.steps().is_none() {
            Err("an image records no module steps: it was compiled another way".into())
        } else {
            Ok(target)
        })
    }

    async fn replay(
        &self,
        tenant_id: &str,
        digest: &str,
        input: Vec<u8>,
        setup: ShadowSetup,
    ) -> Result<(ShadowEnd, ShadowReport)> {
        let artifact = Digest::parse(digest).map_err(|error| Error::Other(error.to_string()))?;
        let host = Arc::new(ShadowHost::new(setup));
        let tenant_sem = tenant_replays(tenant_id);
        let _tenant_permit =
            tokio::time::timeout(CHECK_ACQUIRE_TIMEOUT, tenant_sem.acquire_owned())
                .await
                .map_err(|_| Error::Busy("too many upgrade checks running for this tenant".into()))?
                .map_err(|_| Error::Busy("the upgrade checks are shutting down".into()))?;
        let _permit = tokio::time::timeout(CHECK_ACQUIRE_TIMEOUT, replays().acquire())
            .await
            .map_err(|_| Error::Busy("upgrade check capacity is busy; try again shortly".into()))?
            .map_err(|_| Error::Busy("the upgrade checks are shutting down".into()))?;
        let end = self
            .runner
            .shadow_elsewhere(ShadowRun {
                tenant_id: tenant_id.to_owned(),
                artifact,
                input,
                memory_bytes: CHECK_MEMORY_BYTES,
                timeout: CHECK_TIMEOUT,
                host: Arc::clone(&host),
            })
            .await
            .ok_or_else(|| Error::Other("the runner does not run upgrade checks".into()))?
            .map_err(Error::Other)?;
        Ok((end, host.report()))
    }

    /// Check whether the run may be moved onto the target. See the module
    /// docs.
    pub async fn check(&self, request: CheckRequest) -> Result<UpgradeCheck> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await?;
        let snapshot =
            Self::snapshot_in(&mut tx, &request.tenant_id, &request.instance_id, false).await?;
        let target = self
            .target(&mut tx, &snapshot, &request.target_image_id)
            .await?;
        tx.commit().await?;
        let now = Utc::now();
        let paused = snapshot.paused();
        let mut check = UpgradeCheck {
            instance_id: request.instance_id.clone(),
            verdict: Verdict::Refused,
            from_image_id: snapshot.image.image_id.clone(),
            from_image_name: snapshot.image.name.clone(),
            to_image_id: request.target_image_id.clone(),
            to_image_name: String::new(),
            fingerprint: snapshot.fingerprint(),
            reasons: Vec::new(),
            decisions: Vec::new(),
            orphaned: Vec::new(),
            baseline: None,
            target: None,
            paused,
        };
        let target = match target {
            Ok(target) => target,
            Err(reason) => {
                check.reasons.push(reason);
                return Ok(check);
            }
        };
        check.to_image_name = target.name.clone();
        if let Some(reason) = snapshot.refusal(now) {
            check.reasons.push(reason);
            return Ok(check);
        }
        let target_steps = target.steps().unwrap_or_default();
        let decided = match decide(
            &request.decisions,
            &target_steps,
            &snapshot.checkpoints,
            paused,
        ) {
            Ok(decided) => decided,
            Err(reason) => {
                check.reasons.push(reason);
                return Ok(check);
            }
        };
        let clock_ms = snapshot.pinned_clock(now);
        // Strip mutable `Kind::Capture` branch pairs so both baseline and target
        // replay from `pc = 0` over the real durable records.
        let durable_checkpoints: BTreeMap<String, Vec<u8>> = snapshot
            .checkpoints
            .iter()
            .filter(|(key, _)| {
                !runtara_core::persistence::checkpoint_scope::is_capture_checkpoint(key)
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let base_setup = ShadowSetup {
            instance_id: snapshot.instance_id.clone(),
            clock_ms,
            checkpoints: durable_checkpoints.clone(),
            hidden: BTreeSet::new(),
            state: snapshot.state.clone(),
            inputs: snapshot.seeded_inputs(),
            settled_waits: BTreeMap::new(),
            pending_waits: snapshot.pending_waits(),
            closed_waits: snapshot.closed_waits(),
            side_effects: request.side_effects.clone(),
            in_flight: None,
            plans: BTreeMap::new(),
            max_reads: CHECK_MAX_READS,
        };
        let baseline = self
            .replay(
                &snapshot.tenant_id,
                snapshot.image.digest.as_deref().unwrap_or_default(),
                snapshot.input.clone(),
                base_setup.clone(),
            )
            .await?;
        // Every call the run was making when it parked, those of parallel
        // bodies too: the target makes each under the same key and
        // capability.
        let in_flight = baseline.1.in_flight.clone();
        let mut checkpoints = durable_checkpoints;
        checkpoints.extend(decided.added.clone());
        let target_setup = ShadowSetup {
            checkpoints,
            hidden: decided.moved.values().cloned().collect(),
            in_flight: Some(in_flight),
            plans: decided.plans.clone(),
            ..base_setup
        };
        let moved = self
            .replay(
                &snapshot.tenant_id,
                target.digest.as_deref().unwrap_or_default(),
                snapshot.input.clone(),
                target_setup,
            )
            .await?;
        let orphaned = orphaned_records(
            &baseline.1,
            &moved.1,
            &target_steps,
            &snapshot.checkpoints,
            &decided.moved,
            &snapshot.image.steps().unwrap_or_default(),
            image_version(&snapshot.image.name),
        );
        let (mut verdict, mut reasons, mut decisions, wakes_changed) = judge(
            (&baseline.0, &baseline.1),
            (&moved.0, &moved.1),
            &target_steps,
            &orphaned,
            paused,
        );
        if let Some(reason) = partly_replayed(&baseline.0, &baseline.1, &snapshot) {
            verdict = Verdict::Fail;
            reasons.insert(0, reason);
            decisions.clear();
        }
        if verdict.allows_move() {
            let verdict_str = match verdict {
                Verdict::Pass => "pass",
                Verdict::Warn => "warn",
                _ => unreachable!(),
            };
            let d_hash = decisions_hash(&request.decisions);
            sqlx::query(
                "INSERT INTO instance_upgrade_checks \
                     (tenant_id, instance_id, target_image_id, fingerprint, decisions_hash, \
                      verdict, wakes_changed, created_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, clock_timestamp()) \
                 ON CONFLICT (instance_id, target_image_id, fingerprint, decisions_hash) \
                 DO UPDATE SET verdict = EXCLUDED.verdict, \
                               wakes_changed = EXCLUDED.wakes_changed, \
                               created_at = clock_timestamp()",
            )
            .bind(&snapshot.tenant_id)
            .bind(&snapshot.instance_id)
            .bind(&target.image_id)
            .bind(&check.fingerprint)
            .bind(&d_hash)
            .bind(verdict_str)
            .bind(wakes_changed)
            .execute(&self.pool)
            .await?;
        }
        check.verdict = verdict;
        check.reasons = reasons;
        check.decisions = decisions;
        check.orphaned = orphaned;
        check.baseline = Some(position(&baseline.0, &baseline.1));
        check.target = Some(position(&moved.0, &moved.1));
        Ok(check)
    }

    /// Move the run onto the target, as a check allowed. See the module docs.
    pub async fn apply(&self, request: ApplyRequest) -> Result<UpgradeApplied> {
        // The target's shared child steps are read from its artifact, before
        // the run is locked. Where they cannot be read, the run keeps every
        // child checkpoint namespace, as a start does.
        let target_image = crate::image_registry::ImageRegistry::new(self.pool.clone())
            .get(&request.target_image_id)
            .await?
            .filter(|image| image.tenant_id == request.tenant_id)
            .ok_or_else(|| Error::ImageNotFound(request.target_image_id.clone()))?;
        let shared = match crate::image_registry::inspect_current_workflow_image(
            &target_image,
            self.artifacts.as_ref(),
        )
        .await
        {
            Ok(shared) => shared,
            Err(error) => {
                tracing::warn!(
                    image_id = %request.target_image_id,
                    %error,
                    "Could not read the workflow manifests of an upgrade's target; the run keeps every child checkpoint namespace"
                );
                runtara_core::persistence::checkpoint_scope::SharedChildSteps::unknown()
            }
        };

        let mut tx = self.pool.begin().await?;
        let snapshot =
            Self::snapshot_in(&mut tx, &request.tenant_id, &request.instance_id, true).await?;
        if snapshot.fingerprint() != request.fingerprint {
            return Err(Error::Conflict(
                "the run changed since it was checked: check it again".into(),
            ));
        }
        if let Some(reason) = snapshot.refusal(Utc::now()) {
            return Err(Error::InvalidRequest(reason));
        }
        let target = self
            .target(&mut tx, &snapshot, &request.target_image_id)
            .await?
            .map_err(Error::InvalidRequest)?;
        // Require a recent passing check for this exact run state, target
        // image, and decisions. This prevents applying after a Fail/Decision
        // check, applying to a different version, or modifying decisions
        // without re-checking.
        let d_hash = decisions_hash(&request.decisions);
        let wakes_changed: bool = sqlx::query_scalar(
            "SELECT wakes_changed FROM instance_upgrade_checks \
             WHERE tenant_id = $1 AND instance_id = $2 AND target_image_id = $3 \
               AND fingerprint = $4 AND decisions_hash = $5 \
               AND created_at >= clock_timestamp() - make_interval(secs => $6::double precision)",
        )
        .bind(&request.tenant_id)
        .bind(&request.instance_id)
        .bind(&target.image_id)
        .bind(&request.fingerprint)
        .bind(&d_hash)
        .bind(CHECK_APPROVAL_TTL_SECS as f64)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| {
            Error::InvalidRequest(
                "no passing upgrade check matches this run, target version, and decisions: \
                 run a check first"
                    .into(),
            )
        })?;
        if wakes_changed && snapshot.paused() {
            return Err(Error::InvalidRequest(
                "the run is paused and the target parks elsewhere: resume it before moving".into(),
            ));
        }
        let decided = decide(
            &request.decisions,
            &target.steps().unwrap_or_default(),
            &snapshot.checkpoints,
            snapshot.paused(),
        )
        .map_err(Error::InvalidRequest)?;
        for (key, record) in &decided.added {
            let inserted = sqlx::query(
                "INSERT INTO checkpoints (instance_id, checkpoint_id, state, scope, created_at) \
                 VALUES ($1, $2, $3, $4, NOW()) ON CONFLICT (instance_id, checkpoint_id) DO NOTHING",
            )
            .bind(&request.instance_id)
            .bind(key)
            .bind(record)
            .bind(runtara_core::persistence::checkpoint_scope::scope(key))
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if inserted != 1 {
                return Err(Error::Conflict(format!("`{key}` has a record already")));
            }
        }
        for from in decided.moved.values() {
            sqlx::query("DELETE FROM checkpoints WHERE instance_id = $1 AND checkpoint_id = $2")
                .bind(&request.instance_id)
                .bind(from)
                .execute(&mut *tx)
                .await?;
        }
        // Clear any `Kind::Capture` branch pairs (`_c`, `x_c`, `each~i_c`) so the
        // upgraded run (and any future rollback after decisions edited/skipped/mapped
        // records) cannot restore a stale capture blob and storage stays clean.
        sqlx::query(
            "DELETE FROM checkpoints \
             WHERE instance_id = $1 \
               AND checkpoint_id LIKE '%!_c' ESCAPE '!'",
        )
        .bind(&request.instance_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE instances SET shared_child_steps = $2 WHERE instance_id = $1")
            .bind(&request.instance_id)
            .bind(
                shared
                    .steps()
                    .map(|steps| steps.iter().cloned().collect::<Vec<_>>()),
            )
            .execute(&mut *tx)
            .await?;
        let rebound = sqlx::query(
            "UPDATE instance_images SET image_id = $2 WHERE instance_id = $1 AND image_id = $3",
        )
        .bind(&request.instance_id)
        .bind(&target.image_id)
        .bind(&snapshot.image.image_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if rebound != 1 {
            return Err(Error::Conflict("the run's image changed".into()));
        }
        let decisions = serde_json::to_value(&request.decisions)?;
        let moved = serde_json::to_value(&decided.moved)?;
        let rebind_id: i64 = sqlx::query_scalar(
            "INSERT INTO instance_rebinds (tenant_id, instance_id, from_image_id, \
                 from_image_name, to_image_id, to_image_name, asked_by, decisions, \
                 moved_records, fingerprint) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8::text::jsonb, $9::text::jsonb, $10) \
             RETURNING id",
        )
        .bind(&snapshot.tenant_id)
        .bind(&request.instance_id)
        .bind(&snapshot.image.image_id)
        .bind(&snapshot.image.name)
        .bind(&target.image_id)
        .bind(&target.name)
        .bind(&request.asked_by)
        .bind(decisions.to_string())
        .bind(moved.to_string())
        .bind(&request.fingerprint)
        .fetch_one(&mut *tx)
        .await?;
        let event = json!({
            "fromImageId": snapshot.image.image_id,
            "fromImageName": snapshot.image.name,
            "toImageId": target.image_id,
            "toImageName": target.name,
            "decisions": decisions,
            "rebindId": rebind_id,
        });
        sqlx::query(
            "INSERT INTO instance_events (instance_id, event_type, subtype, payload, created_at) \
             VALUES ($1, 'custom', 'instance_rebound', $2, NOW())",
        )
        .bind(&request.instance_id)
        .bind(event.to_string().into_bytes())
        .execute(&mut *tx)
        .await?;
        // Consume verified check approvals for this run now that its state
        // and image binding have moved.
        sqlx::query("DELETE FROM instance_upgrade_checks WHERE instance_id = $1")
            .bind(&request.instance_id)
            .execute(&mut *tx)
            .await?;
        let woken = !decided.plans.is_empty() || wakes_changed;
        if woken {
            sqlx::query(
                "UPDATE instances SET \
                     sleep_until = NOW() + make_interval(secs => $2::double precision / 1000), \
                     wake_reason = COALESCE(wake_reason, 'timer') \
                 WHERE instance_id = $1",
            )
            .bind(&request.instance_id)
            .bind(request.wake_delay.as_millis() as f64)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(UpgradeApplied {
            instance_id: request.instance_id,
            from_image_id: snapshot.image.image_id,
            to_image_id: target.image_id,
            rebind_id,
            woken,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(id: &str, kind: &str, effect: Option<&str>, used: bool) -> ModuleStep {
        ModuleStep {
            step_id: id.into(),
            kind: kind.into(),
            name: None,
            effect: effect.map(str::to_owned),
            result_used: used,
        }
    }

    fn texts<T: ToString>(items: &[T]) -> Vec<String> {
        items.iter().map(ToString::to_string).collect()
    }

    fn orphan(key: &str, effect: &str) -> OrphanedRecord {
        OrphanedRecord {
            key: key.into(),
            effect: Some(effect.into()),
            step_id: Some(key.into()),
            step_name: None,
            version: 1,
        }
    }

    #[test]
    fn a_skip_is_only_for_a_step_whose_value_nothing_reads() {
        let steps = [
            step("notify", "Agent", Some("mail/send"), false),
            step("ticket", "Agent", Some("desk/create"), true),
            step("note", "SetState", None, false),
        ];
        let records = BTreeMap::new();
        let skip = |key: &str| {
            decide(
                &BTreeMap::from([(key.to_owned(), UpgradeDecision::Skip)]),
                &steps,
                &records,
                false,
            )
        };
        let decided = skip("notify").unwrap();
        let record = runtara_plug_durable::decode_record(&decided.added["notify"]).unwrap();
        assert_eq!(record.kind, runtara_plug_durable::RecordKind::Skipped);
        assert_eq!(record.meta, "Agent:mail/send");
        assert!(skip("ticket").unwrap_err().contains("value is read"));
        assert!(skip("note").unwrap_err().contains("writes state"));
        assert!(skip("ghost").unwrap_err().contains("no step"));
        assert!(
            skip("notify_e0")
                .unwrap_err()
                .contains("not the record key")
        );
    }

    #[test]
    fn a_map_takes_a_finished_record_of_the_same_effect() {
        let steps = [
            step("welcome-email", "Agent", Some("mail/send"), true),
            step("charge", "Agent", Some("pay/charge"), true),
        ];
        let sent = runtara_plug_durable::encode_value("Agent:mail/send", br#"{"~m":[["id",1]]}"#);
        let failed = runtara_plug_durable::encode_error("Agent:mail/send", br#"{"~m":[]}"#);
        let records = BTreeMap::from([
            ("send-welcome".to_owned(), sent.clone()),
            ("bounced".to_owned(), failed),
        ]);
        let map = |key: &str, from: &str| {
            decide(
                &BTreeMap::from([(key.to_owned(), UpgradeDecision::Map { from: from.into() })]),
                &steps,
                &records,
                false,
            )
        };
        let decided = map("welcome-email", "send-welcome").unwrap();
        assert_eq!(decided.added["welcome-email"], sent);
        assert_eq!(decided.moved["welcome-email"], "send-welcome");
        assert!(
            map("charge", "send-welcome")
                .unwrap_err()
                .contains("is a record of")
        );
        assert!(
            map("welcome-email", "bounced")
                .unwrap_err()
                .contains("no value")
        );
        assert!(
            map("welcome-email", "missing")
                .unwrap_err()
                .contains("no record")
        );
    }

    #[test]
    fn a_paused_run_runs_nothing_on_wake() {
        let steps = [step("notify", "Agent", Some("mail/send"), true)];
        let run = BTreeMap::from([("notify".to_owned(), UpgradeDecision::Run)]);
        assert!(decide(&run, &steps, &BTreeMap::new(), true).is_err());
        assert_eq!(
            decide(&run, &steps, &BTreeMap::new(), false).unwrap().plans["notify"],
            StepPlan::Run
        );
    }

    fn parked(wakes: &[runtara_workflow_api::Wake]) -> ShadowEnd {
        ShadowEnd::Parked(wakes.to_vec())
    }

    #[test]
    fn the_target_passes_where_it_parks_as_the_run_does() {
        use runtara_workflow_api::Wake;
        let report = ShadowReport::default();
        let at = parked(&[Wake::At(9_000)]);
        let (verdict, reasons, _, wakes_changed) =
            judge((&at, &report), (&at, &report), &[], &[], false);
        assert_eq!(verdict, Verdict::Pass, "{reasons:?}");
        assert!(!wakes_changed);
        let elsewhere = parked(&[Wake::At(8_000)]);
        let (verdict, _, _, wakes_changed) =
            judge((&at, &report), (&elsewhere, &report), &[], &[], false);
        assert_eq!(verdict, Verdict::Warn);
        assert!(wakes_changed);
        // A paused run cannot wake to re-park on a different wake.
        let (verdict, _, _, wakes_changed) =
            judge((&at, &report), (&elsewhere, &report), &[], &[], true);
        assert_eq!(verdict, Verdict::Fail);
        assert!(wakes_changed);
        let done = ShadowEnd::Completed(b"{}".to_vec());
        assert_eq!(
            judge((&at, &report), (&done, &report), &[], &[], false).0,
            Verdict::Fail
        );
        let mismatch = ShadowEnd::Failed {
            code: "RECORD_PROVENANCE_MISMATCH".into(),
            message: "found another".into(),
        };
        assert_eq!(
            judge((&at, &report), (&mismatch, &report), &[], &[], false).0,
            Verdict::Fail
        );
    }

    #[test]
    fn a_new_side_effect_asks_for_a_decision_and_suggests_a_record() {
        use runtara_workflow_api::Wake;
        let at = parked(&[Wake::At(9_000)]);
        let base = ShadowReport::default();
        let stopped = ShadowEnd::Failed {
            code: "TRAPPED".into(),
            message: "refused".into(),
        };
        let target = ShadowReport {
            stop: Some(ShadowStop::NewStep {
                key: "welcome-email".into(),
                step_id: "welcome-email".into(),
                capability: "mail/send".into(),
                input: json!({"to": "a"}),
            }),
            ..ShadowReport::default()
        };
        let steps = [
            step("welcome-email", "Agent", Some("mail/send"), false),
            step("still-present", "Agent", Some("mail/send"), false),
        ];
        let orphaned = [
            orphan("send-welcome", "Agent:mail/send"),
            orphan("still-present", "Agent:mail/send"),
        ];
        let (verdict, _, decisions, _) =
            judge((&at, &base), (&stopped, &target), &steps, &orphaned, false);
        assert_eq!(verdict, Verdict::Decision);
        use DecisionChoice::{Map, Run, Skip, Stay};
        assert_eq!(decisions[0].choices, [Run, Skip, Map, Stay]);
        // Downstream step still present in target is NOT suggested as a map source.
        assert_eq!(
            decisions[0].map_from,
            [orphan("send-welcome", "Agent:mail/send")]
        );
        // Paused run omits `"run"` from choices.
        let (verdict, _, decisions, _) =
            judge((&at, &base), (&stopped, &target), &steps, &orphaned, true);
        assert_eq!(verdict, Verdict::Decision);
        assert_eq!(decisions[0].choices, [Skip, Map, Stay]);
    }

    #[test]
    fn every_call_under_way_is_compared() {
        use runtara_workflow_api::Wake;
        let both = ShadowReport {
            in_flight: BTreeMap::from([
                ("rest".to_owned(), "nap/run".to_owned()),
                ("notify".to_owned(), "mail/send".to_owned()),
            ]),
            ..ShadowReport::default()
        };
        // Parallel bodies: two calls under way and a delay.
        let parked = ShadowEnd::Parked(vec![Wake::OnResume, Wake::At(9_000)]);
        let position_of = position(&parked, &both);
        assert_eq!(position_of.ended, ReplayEnd::Parked);
        assert_eq!(
            texts(&position_of.wakes),
            ["at:9000", "call:notify", "call:rest"]
        );
        let (verdict, reasons, _, _) = judge((&parked, &both), (&parked, &both), &[], &[], false);
        assert_eq!(verdict, Verdict::Pass, "{reasons:?}");
        // The target is under way at one of them only: it parks elsewhere.
        let one = ShadowReport {
            in_flight: BTreeMap::from([("rest".to_owned(), "nap/run".to_owned())]),
            ..ShadowReport::default()
        };
        let (verdict, _, _, wakes_changed) =
            judge((&parked, &both), (&parked, &one), &[], &[], false);
        assert_eq!(verdict, Verdict::Warn);
        assert!(wakes_changed);
    }

    #[test]
    fn in_flight_capability_mismatch_fails_the_check() {
        let base_report = ShadowReport {
            in_flight: BTreeMap::from([("rest".to_owned(), "nap/run".to_owned())]),
            ..ShadowReport::default()
        };
        let target_report = ShadowReport {
            stop: Some(ShadowStop::InFlightMismatch {
                key: "rest".into(),
                was: "nap/run".into(),
                now: "pay/charge".into(),
            }),
            ..ShadowReport::default()
        };
        let trapped = ShadowEnd::Failed {
            code: "TRAPPED".into(),
            message: "stopped".into(),
        };
        let (verdict, reasons, _, _) = judge(
            (&trapped, &base_report),
            (&trapped, &target_report),
            &[],
            &[],
            false,
        );
        assert_eq!(verdict, Verdict::Fail);
        assert!(reasons[0].contains("changed capability"));
    }

    #[test]
    fn early_stop_does_not_mark_existing_downstream_steps_orphaned() {
        let base = ShadowReport {
            read: BTreeSet::from(["old-step".into(), "step3".into()]),
            ..ShadowReport::default()
        };
        let target = ShadowReport {
            stop: Some(ShadowStop::NewStep {
                key: "step2".into(),
                step_id: "step2".into(),
                capability: "mail/send".into(),
                input: json!({}),
            }),
            ..ShadowReport::default()
        };
        let steps = [
            step("step2", "Agent", Some("mail/send"), false),
            step("step3", "Agent", Some("mail/send"), false),
        ];
        let sent = runtara_plug_durable::encode_value("Agent:mail/send", br#"{"~m":[]}"#);
        let records = BTreeMap::from([("old-step".into(), sent.clone()), ("step3".into(), sent)]);
        let orphaned = orphaned_records(
            &base,
            &target,
            &steps,
            &records,
            &BTreeMap::new(),
            &steps,
            3,
        );
        assert_eq!(orphaned.len(), 1);
        assert_eq!(orphaned[0].key, "old-step");
    }

    #[test]
    fn an_orphaned_record_is_named_by_the_step_of_the_version_the_run_is_on() {
        let base = ShadowReport {
            read: BTreeSet::from(["send-welcome".into()]),
            ..ShadowReport::default()
        };
        let mut run_step = step("send-welcome", "Agent", Some("mail/send"), false);
        run_step.name = Some("Send the welcome email".into());
        let sent = runtara_plug_durable::encode_value("Agent:mail/send", br#"{"~m":[]}"#);
        let records = BTreeMap::from([("send-welcome".into(), sent)]);
        let orphaned = orphaned_records(
            &base,
            &ShadowReport::default(),
            &[],
            &records,
            &BTreeMap::new(),
            &[run_step],
            4,
        );
        assert_eq!(
            orphaned,
            [OrphanedRecord {
                key: "send-welcome".into(),
                effect: Some("Agent:mail/send".into()),
                step_id: Some("send-welcome".into()),
                step_name: Some("Send the welcome email".into()),
                version: 4,
            }]
        );
    }

    #[test]
    fn a_check_says_its_fields_as_the_console_reads_them() {
        let position = Position {
            ended: ReplayEnd::InFlight,
            wakes: vec![
                ParkedOn::At {
                    at: DateTime::<Utc>::from_timestamp_millis(9_000).unwrap(),
                },
                ParkedOn::Signal {
                    signal_id: "approve_w".into(),
                },
                ParkedOn::Instances {
                    instance_id: "child".into(),
                },
                ParkedOn::Resume,
                ParkedOn::Call { key: "rest".into() },
            ],
            ..Position::default()
        };
        assert_eq!(
            serde_json::to_value(&position).unwrap(),
            json!({
                "ended": "inFlight",
                "wakes": [
                    {"kind": "at", "at": "1970-01-01T00:00:09Z"},
                    {"kind": "signal", "signalId": "approve_w"},
                    {"kind": "instances", "instanceId": "child"},
                    {"kind": "resume"},
                    {"kind": "call", "key": "rest"},
                ],
            })
        );
        assert_eq!(
            texts(&position.wakes),
            [
                "at:9000",
                "signal:approve_w",
                "instances:child",
                "resume",
                "call:rest"
            ]
        );
        assert_eq!(
            serde_json::to_value([
                DecisionChoice::Run,
                DecisionChoice::Skip,
                DecisionChoice::Map,
                DecisionChoice::Stay
            ])
            .unwrap(),
            json!(["run", "skip", "map", "stay"])
        );
        for end in [
            ReplayEnd::Parked,
            ReplayEnd::InFlight,
            ReplayEnd::Stopped,
            ReplayEnd::Completed,
            ReplayEnd::Failed,
        ] {
            assert_eq!(serde_json::to_value(end).unwrap(), json!(end.to_string()));
        }
    }

    #[test]
    fn remind_timeout_does_not_block_upgrades_past_deadline() {
        let now = Utc::now();
        let past = now - chrono::Duration::minutes(10);
        let snapshot = RunSnapshot {
            tenant_id: "t".into(),
            instance_id: "r".into(),
            status: "suspended".into(),
            termination_reason: Some("waiting_signal".into()),
            wake_reason: None,
            sleep_until: None,
            wake_claimed_until: None,
            input: Vec::new(),
            image: CheckedImage {
                image_id: "im".into(),
                tenant_id: "t".into(),
                name: "wf:1".into(),
                digest: None,
                metadata: None,
            },
            checkpoints: BTreeMap::new(),
            state: Map::new(),
            inputs: vec![InputRow {
                request_id: "req-1".into(),
                signal_id: "approve_w".into(),
                state: "open".into(),
                on_timeout: "remind".into(),
                payload: None,
                note: None,
                answered_by: None,
                accepted_at: None,
                acceptance_context: None,
                closure_reason: None,
                deadline: Some(past),
                wake_pending: false,
            }],
            waits: Vec::new(),
            custom_signals: Vec::new(),
            lifecycle_signals: 0,
            active_launches: 0,
            continuations: 0,
            input_wake_scheduled: false,
            wait_target_wake_pending: false,
        };
        assert_eq!(snapshot.earliest_due(), None);
        assert_eq!(snapshot.refusal(now), None);

        // A wake the scheduler claimed and has not launched refuses a move
        // while its claim holds, and not after.
        let claimed = RunSnapshot {
            wake_claimed_until: Some(now + chrono::Duration::seconds(30)),
            ..snapshot.clone()
        };
        assert!(claimed.refusal(now).unwrap().contains("claimed"));
        assert_ne!(claimed.fingerprint(), snapshot.fingerprint());
        let lapsed = RunSnapshot {
            wake_claimed_until: Some(now - chrono::Duration::seconds(1)),
            ..snapshot.clone()
        };
        assert_eq!(lapsed.refusal(now), None);

        // A replay that ended at the first of two calls under way (a
        // runtime that predates the answer) cannot be checked; at the only
        // one, it can; and one that parked reached every call.
        let one_call = BTreeMap::from([("rest-a".to_owned(), "nap/run".to_owned())]);
        let report = ShadowReport {
            in_flight: one_call,
            ..ShadowReport::default()
        };
        let trapped = ShadowEnd::Failed {
            code: "TRAPPED".into(),
            message: "unknown answer".into(),
        };
        let two = RunSnapshot {
            continuations: 2,
            ..snapshot.clone()
        };
        assert!(
            partly_replayed(&trapped, &report, &two)
                .unwrap()
                .contains("2 calls")
        );
        let one = RunSnapshot {
            continuations: 1,
            ..snapshot
        };
        assert_eq!(partly_replayed(&trapped, &report, &one), None);
        let parked = ShadowEnd::Parked(vec![runtara_workflow_api::Wake::OnResume]);
        assert_eq!(partly_replayed(&parked, &report, &two), None);
    }

    #[test]
    fn a_run_whose_own_version_does_not_park_cannot_be_checked() {
        let failed = ShadowEnd::Failed {
            code: "X".into(),
            message: "y".into(),
        };
        let report = ShadowReport::default();
        assert_eq!(
            judge((&failed, &report), (&failed, &report), &[], &[], false).0,
            Verdict::Fail
        );
    }

    #[test]
    fn a_launch_that_reached_outside_fails_the_check() {
        use runtara_workflow_api::Wake;
        let at = parked(&[Wake::At(1)]);
        let report = ShadowReport {
            violations: vec!["POST /v1/http".into()],
            ..ShadowReport::default()
        };
        assert_eq!(
            judge(
                (&at, &ShadowReport::default()),
                (&at, &report),
                &[],
                &[],
                false
            )
            .0,
            Verdict::Fail
        );
    }

    #[test]
    fn seeded_inputs_expose_note_safe_actor_and_accepted_at_only() {
        let now = DateTime::parse_from_rfc3339("2026-12-14T13:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let user_ctx = serde_json::to_vec(&json!({
            "source": "user",
            "principal": "user-1",
            "scope": {
                "tenantId": "tenant-secret",
                "userId": "user-1",
                "name": "Alice",
                "email": "alice@example.com"
            },
            "caller_payload": {"secret": true}
        }))
        .unwrap();
        let non_user_ctx = serde_json::to_vec(&json!({
            "source": "control",
            "principal": "svc-1",
            "scope": {
                "tenantId": "tenant-secret",
                "userId": "user-1",
                "name": "Hidden",
                "email": "hidden@example.com"
            }
        }))
        .unwrap();
        let snapshot = RunSnapshot {
            tenant_id: "t".into(),
            instance_id: "r".into(),
            status: "suspended".into(),
            termination_reason: Some("waiting_signal".into()),
            wake_reason: None,
            sleep_until: None,
            wake_claimed_until: None,
            input: Vec::new(),
            image: CheckedImage {
                image_id: "im".into(),
                tenant_id: "t".into(),
                name: "wf:1".into(),
                digest: None,
                metadata: None,
            },
            checkpoints: BTreeMap::new(),
            state: Map::new(),
            inputs: vec![
                InputRow {
                    request_id: "req-1".into(),
                    signal_id: "approve_w".into(),
                    state: "accepted".into(),
                    on_timeout: "fail".into(),
                    payload: Some(br#"{"decision":"approve"}"#.to_vec()),
                    note: Some("approved by lead".into()),
                    answered_by: Some("user-1".into()),
                    accepted_at: Some(now),
                    acceptance_context: Some(user_ctx),
                    closure_reason: None,
                    deadline: None,
                    wake_pending: false,
                },
                InputRow {
                    request_id: "req-2".into(),
                    signal_id: "svc_w".into(),
                    state: "accepted".into(),
                    on_timeout: "fail".into(),
                    payload: Some(b"{}".to_vec()),
                    note: None,
                    answered_by: Some("svc-1".into()),
                    accepted_at: Some(now),
                    acceptance_context: Some(non_user_ctx),
                    closure_reason: None,
                    deadline: None,
                    wake_pending: false,
                },
            ],
            waits: Vec::new(),
            custom_signals: Vec::new(),
            lifecycle_signals: 0,
            active_launches: 0,
            continuations: 0,
            input_wake_scheduled: false,
            wait_target_wake_pending: false,
        };
        let seeded = snapshot.seeded_inputs();
        assert_eq!(
            seeded.get("approve_w"),
            Some(&SeededInput::Accepted {
                payload: br#"{"decision":"approve"}"#.to_vec(),
                note: Some("approved by lead".into()),
                answered_by: Some(InputActor {
                    id: "user-1".into(),
                    name: Some("Alice".into()),
                    email: Some("alice@example.com".into()),
                }),
                accepted_at: Some(now.to_rfc3339()),
            })
        );
        assert_eq!(
            seeded.get("svc_w"),
            Some(&SeededInput::Accepted {
                payload: b"{}".to_vec(),
                note: None,
                answered_by: Some(InputActor {
                    id: "svc-1".into(),
                    name: None,
                    email: None,
                }),
                accepted_at: Some(now.to_rfc3339()),
            })
        );
    }
}

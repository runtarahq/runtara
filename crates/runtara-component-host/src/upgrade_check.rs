// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The host of an upgrade check: a shadow replay of a parked run.
//!
//! An upgrade check asks whether a run parked on one version of its
//! workflow can carry on under another. It runs an artifact (the run's own
//! image's, or the target version's) against a copy of the run's records,
//! with [`ShadowHost`] as its runtime, and watches where it parks:
//!
//! - every record the run kept is served from the copy, so a step the run
//!   finished is not called again, as on a real wake;
//! - what the replay writes goes to a layer of its own, thrown away with the
//!   host: nothing of the run changes;
//! - the clock is pinned before the run's next wake, so a delay or a wait
//!   that keeps its record parks where it parked;
//! - the run's waits are answered from what they were when the check began
//!   (a wait for a signal still open is open), and a wait the replay makes
//!   that the run never made is open too;
//! - every agent call with no record reaches the dry-run interception
//!   (`POST /v1/dry-run/answer`). A call of an agent without side effects is
//!   made for real; any other is the end of the replay: the call the run was
//!   making when it parked (one under way, a child run), a step the target
//!   version adds (a decision for whoever upgrades), or a step a decision
//!   says to run on wake. The host refuses it, which faults the run in a way
//!   no `try` in the workflow catches, and records why ([`ShadowStop`]).
//!
//! Its launch is locked down besides ([`RuntimeHost::is_shadow`]): it is
//! served the run's own calls and nothing that reaches outside (HTTP, SQL,
//! connections, trusted calls, other runs, child runs); an attempt is
//! recorded as a violation and refused.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use runtara_workflow_api::dry_run::{Answer, AnswerRequest};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::instance_wait_host::{InstanceWaitError, InstanceWaitPoll, InstanceWaitRequest};
use crate::run_state_host::EphemeralRunStateHost;
use crate::runtime_host::{
    AcceptedInput, InputActor, RuntimeCheckpointResult, RuntimeHost, RuntimeInputState,
    RuntimeSignalInfo,
};

/// The capability a write of state is named by in a check's decisions.
pub const STATE_WRITE: &str = "runtara.core/set-state";

/// How a wait for a signal of the run stood when the check began.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "state")]
pub enum SeededInput {
    /// No answer yet.
    Open,
    /// Answered with these bytes; the run takes them when it wakes.
    Accepted {
        payload: Vec<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answered_by: Option<InputActor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        accepted_at: Option<String>,
    },
    /// Closed without an answer.
    Closed { reason: String },
}

/// A pending wait for other runs, as it stood when the check began.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpectedWait {
    pub mode: crate::instance_wait_host::InstanceWaitMode,
    pub instance_ids: Vec<String>,
}

/// What a check does with a step that has no record and is not the call the
/// run was making when it parked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StepPlan {
    /// Run it when the run wakes: the replay stops there, as nothing after
    /// it can be known before it runs.
    Run,
}

/// What the check host is given: the run's records as they stand, and what
/// to do at a call with no record.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShadowSetup {
    /// The run's id, as its waits name it.
    pub instance_id: String,
    /// The pinned clock: what `wf/now` answers, kept before the run's next
    /// wake so that its delays and waits stay parked.
    pub clock_ms: u64,
    /// The run's records, by key, as its checkpoints hold them, with any a
    /// decision adds (a skipped record, a record mapped to a new key).
    pub checkpoints: BTreeMap<String, Vec<u8>>,
    /// Keys of the run's records a decision moved elsewhere: not served.
    #[serde(default)]
    pub hidden: BTreeSet<String>,
    /// The run's published state.
    #[serde(default)]
    pub state: Map<String, Value>,
    /// The run's waits for signals, by signal id.
    #[serde(default)]
    pub inputs: BTreeMap<String, SeededInput>,
    /// The run's waits for other runs that have settled (or closed), by wait
    /// id.
    #[serde(default)]
    pub settled_waits: BTreeMap<String, InstanceWaitPoll>,
    /// The run's pending waits for other runs, by wait id: targets and mode
    /// must match on replay just as the live wait host enforces.
    #[serde(default)]
    pub pending_waits: BTreeMap<String, ExpectedWait>,
    /// The run's waits for other runs that have already been closed/released.
    #[serde(default)]
    pub closed_waits: BTreeSet<String>,
    /// Whether each capability (`agent/capability`) has side effects or
    /// reaches outside the replay. One missing is taken to do so.
    #[serde(default)]
    pub side_effects: BTreeMap<String, bool>,
    /// The record keys of the calls the run was making when it parked, mapped
    /// to their canonical capability (`agent/capability`), as the replay of
    /// its own version found them. `None` for that replay: every call it
    /// reaches with no record is one.
    #[serde(default)]
    pub in_flight: Option<BTreeMap<String, String>>,
    /// Steps a decision says to run on wake, by record key.
    #[serde(default)]
    pub plans: BTreeMap<String, StepPlan>,
    /// How many checkpoint reads the replay may make.
    pub max_reads: u64,
}

/// Why the replay ended at a call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum ShadowStop {
    /// The target reached the same key as an in-flight call, but with a
    /// different capability.
    InFlightMismatch {
        key: String,
        was: String,
        now: String,
    },
    /// A step with side effects that has no record and that the run was not
    /// making: one the target version adds, or one renamed.
    NewStep {
        key: String,
        step_id: String,
        capability: String,
        input: Value,
    },
    /// A step a decision says to run on wake.
    RunOnWake { key: String, capability: String },
    /// The replay read more records than it may.
    TooManyReads { reads: u64 },
    /// The replay wrote more ephemeral checkpoint bytes than a check allows.
    MemoryLimit { bytes: usize },
}

/// One agent call the replay reached with no record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShadowCall {
    pub key: String,
    pub step_id: String,
    pub capability: String,
    /// `real` (made, it has no side effects) or `stopped`.
    pub answered: String,
}

/// What a replay did, read from its host when it ended.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShadowReport {
    /// The run's records the replay read.
    pub read: BTreeSet<String>,
    /// The records the replay wrote, by key (thrown away).
    pub written: BTreeSet<String>,
    /// The waits for signals it registered that the run had not.
    pub new_inputs: Vec<String>,
    /// The signal ids of every wait for a signal it reached.
    pub inputs: BTreeSet<String>,
    /// The keys of every wait for other runs it reached.
    pub waits: BTreeSet<String>,
    /// The agent calls with no record it reached, in order.
    pub calls: Vec<ShadowCall>,
    /// The calls the run was making when it parked that the replay reached
    /// (a call under way, a child run), by record key, with the capability
    /// each calls: each was answered as under way, and the replay suspended
    /// on it. Every one is found, those of parallel bodies too.
    pub in_flight: BTreeMap<String, String>,
    /// Why it ended at a call, if it did.
    pub stop: Option<ShadowStop>,
    /// What its launch tried that a check does not allow.
    pub violations: Vec<String>,
    /// The steps it started, in order (`step_id` with its scope).
    pub steps: Vec<String>,
}

/// Maximum total bytes a shadow replay may write to its ephemeral checkpoint
/// layer before the check stops it.
pub const MAX_WRITTEN_BYTES: usize = 32 * 1024 * 1024;
/// Maximum violations kept in a [`ShadowReport`].
const MAX_VIOLATIONS: usize = 64;
/// Maximum byte length of a single recorded violation string.
const MAX_VIOLATION_BYTES: usize = 256;
/// Maximum entries kept in unbounded shadow tracking maps/sets/logs.
const MAX_TRACKED_ENTRIES: usize = 10_000;

#[derive(Default)]
struct Shadow {
    clock_ms: u64,
    reads: u64,
    written_bytes: usize,
    /// The group record key last looked up and missed, by step id.
    missed: BTreeMap<String, String>,
    written: BTreeMap<String, Vec<u8>>,
    registered: BTreeMap<String, SeededInput>,
    report: ShadowReport,
}

/// The runtime of an upgrade check's replay. See the module docs.
pub struct ShadowHost {
    setup: ShadowSetup,
    run_state: Arc<EphemeralRunStateHost>,
    shadow: Mutex<Shadow>,
}

/// Whether `key` is a mutable branch capture pair (`_c`, `x_c`, `each~i_c`).
fn is_capture_checkpoint(key: &str) -> bool {
    runtara_durable_keys::parse(key)
        .ok()
        .and_then(|parsed| parsed.record())
        .is_some_and(|record| record.kind() == runtara_durable_keys::Kind::Capture)
}

/// The group record key a lookup of `key` would be, with the id of its
/// step: a key of frames only, its last frame the step's.
fn group_record(key: &str) -> Option<String> {
    let parsed = runtara_durable_keys::parse(key).ok()?;
    if parsed.record().is_some() {
        return None;
    }
    parsed
        .frames()
        .last()
        .map(|frame| frame.step_id().to_owned())
}

impl ShadowHost {
    /// The runtime of one replay over `setup`.
    pub fn new(setup: ShadowSetup) -> Self {
        let clock_ms = setup.clock_ms;
        Self {
            run_state: Arc::new(EphemeralRunStateHost::new(setup.state.clone())),
            setup,
            shadow: Mutex::new(Shadow {
                clock_ms,
                ..Shadow::default()
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Shadow> {
        self.shadow
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// What the replay did so far.
    pub fn report(&self) -> ShadowReport {
        let shadow = self.lock();
        let mut report = shadow.report.clone();
        report.written = shadow.written.keys().cloned().collect();
        report
    }

    /// Record what the launch tried that a check does not allow.
    pub fn violation(&self, mut what: String) {
        let mut shadow = self.lock();
        if shadow.report.violations.len() >= MAX_VIOLATIONS {
            return;
        }
        if what.len() > MAX_VIOLATION_BYTES {
            let mut end = MAX_VIOLATION_BYTES;
            while !what.is_char_boundary(end) {
                end -= 1;
            }
            what.truncate(end);
        }
        shadow.report.violations.push(what);
    }

    fn write_ephemeral(shadow: &mut Shadow, key: String, state: Vec<u8>) -> Result<(), String> {
        let prev = shadow.written.get(&key).map_or(0, Vec::len);
        let next_bytes = shadow
            .written_bytes
            .saturating_sub(prev)
            .saturating_add(state.len());
        if next_bytes > MAX_WRITTEN_BYTES {
            return Err(Self::stop(
                shadow,
                ShadowStop::MemoryLimit { bytes: next_bytes },
            ));
        }
        if let Some(step_id) = group_record(&key) {
            shadow.missed.remove(&step_id);
        }
        shadow.written_bytes = next_bytes;
        shadow.written.insert(key, state);
        Ok(())
    }

    /// The stop a record written as `key` makes when it is a write of state
    /// (`<frames>_s`) in the target's replay: a step that writes state with
    /// no record of the run's, named by its step's key. The run's own
    /// version writes none: every write it made is recorded.
    fn new_state_write(&self, key: &str, patch: &[u8]) -> Option<ShadowStop> {
        self.setup.in_flight.as_ref()?;
        let parsed = runtara_durable_keys::parse(key).ok()?;
        if parsed.record()?.kind() != runtara_durable_keys::Kind::State {
            return None;
        }
        let frames = parsed.frames().to_vec();
        let step_id = frames.last()?.step_id().to_owned();
        let group = runtara_durable_keys::Key::new(frames, None)
            .ok()?
            .to_string();
        let capability = STATE_WRITE.to_owned();
        Some(if self.setup.plans.contains_key(&group) {
            ShadowStop::RunOnWake {
                key: group,
                capability,
            }
        } else {
            ShadowStop::NewStep {
                key: group,
                step_id,
                capability,
                input: serde_json::from_slice(patch).unwrap_or(Value::Null),
            }
        })
    }

    fn stop(shadow: &mut Shadow, stop: ShadowStop) -> String {
        let message = format!("the upgrade check stops here: {stop:?}");
        if shadow.report.stop.is_none() {
            shadow.report.stop = Some(stop);
        }
        message
    }

    /// The record a lookup of `key` finds: the replay's own, then the run's
    /// (unless a decision moved it).
    fn find(&self, shadow: &mut Shadow, key: &str) -> Result<Option<Vec<u8>>, String> {
        shadow.reads += 1;
        if shadow.reads > self.setup.max_reads {
            let reads = shadow.reads;
            return Err(Self::stop(shadow, ShadowStop::TooManyReads { reads }));
        }
        if let Some(found) = shadow.written.get(key) {
            return Ok(Some(found.clone()));
        }
        // Shadow replay ignores stored `Kind::Capture` pairs so both baseline
        // and target replay from `pc = 0` over the real step/effect records
        // (preserving full `read` sets, `missed` group keys, and orphaned-record
        // detection).
        if !is_capture_checkpoint(key)
            && !self.setup.hidden.contains(key)
            && let Some(found) = self.setup.checkpoints.get(key)
        {
            shadow.report.read.insert(key.to_owned());
            return Ok(Some(found.clone()));
        }
        if let Some(step_id) = group_record(key)
            && shadow.missed.len() < MAX_TRACKED_ENTRIES
        {
            shadow.missed.insert(step_id, key.to_owned());
        }
        Ok(None)
    }

    /// The record key of the step a call names: the group key its lookup
    /// missed, or one made from its scope.
    fn key_of(shadow: &Shadow, request: &AnswerRequest) -> Option<(String, String)> {
        let step = request.step.as_ref()?;
        let key = shadow
            .missed
            .get(&step.step_id)
            .cloned()
            .unwrap_or_else(|| match step.scope_id.as_deref() {
                Some(scope) if !scope.is_empty() => format!("{scope}.{}", step.step_id),
                _ => step.step_id.clone(),
            });
        Some((key, step.step_id.clone()))
    }

    fn answer(&self, request: AnswerRequest) -> Result<Answer, String> {
        let mut shadow = self.lock();
        let capability = format!("{}/{}", request.agent_id, request.capability_id);
        // The catalog names an agent by its canonical id; a call may spell it
        // otherwise (case, `_` for `-`).
        let known = format!(
            "{}/{}",
            runtara_dsl::agent_meta::canonical_agent_id(&request.agent_id),
            request.capability_id
        );
        let Some((key, step_id)) = Self::key_of(&shadow, &request) else {
            if shadow.report.violations.len() < MAX_VIOLATIONS {
                shadow
                    .report
                    .violations
                    .push(format!("call without step metadata: {known}"));
            }
            return Err(format!("call without step metadata: {known}"));
        };
        let side_effects = self
            .setup
            .side_effects
            .get(&capability)
            .or_else(|| self.setup.side_effects.get(&known))
            .copied()
            .unwrap_or(true);
        let mut call = ShadowCall {
            key: key.clone(),
            step_id: step_id.clone(),
            capability: capability.clone(),
            answered: "real".into(),
        };
        if !side_effects {
            if shadow.report.calls.len() < MAX_TRACKED_ENTRIES {
                shadow.report.calls.push(call);
            }
            return Ok(Answer::Real(true));
        }
        // The call the run was making when it parked: under way. The run's
        // own version makes no call it has no record of but those; the
        // target makes them under the same key and capability.
        let under_way = !self.setup.plans.contains_key(&key)
            && match &self.setup.in_flight {
                None => true,
                Some(in_flight) => in_flight.get(&key) == Some(&known),
            };
        if under_way {
            call.answered = "underWay".into();
            if shadow.report.calls.len() < MAX_TRACKED_ENTRIES {
                shadow.report.calls.push(call);
            }
            if shadow.report.in_flight.len() < MAX_TRACKED_ENTRIES {
                shadow.report.in_flight.insert(key, known);
            }
            return Ok(Answer::UnderWay(true));
        }
        call.answered = "stopped".into();
        if shadow.report.calls.len() < MAX_TRACKED_ENTRIES {
            shadow.report.calls.push(call);
        }
        let stop = if self.setup.plans.contains_key(&key) {
            ShadowStop::RunOnWake { key, capability }
        } else {
            match self
                .setup
                .in_flight
                .as_ref()
                .and_then(|in_flight| in_flight.get(&key))
            {
                Some(was) => ShadowStop::InFlightMismatch {
                    key,
                    was: was.clone(),
                    now: known,
                },
                None => ShadowStop::NewStep {
                    key,
                    step_id,
                    capability,
                    input: strip_platform_fields(request.input),
                },
            }
        };
        Err(Self::stop(&mut shadow, stop))
    }

    fn observe(&self, kind: &str, payload: &[u8]) {
        if kind != "step_debug_start" {
            return;
        }
        let Ok(payload) = serde_json::from_slice::<Value>(payload) else {
            return;
        };
        let Some(step_id) = payload.get("step_id").and_then(Value::as_str) else {
            return;
        };
        let step = match payload.get("scope_id").and_then(Value::as_str) {
            Some(scope) if !scope.is_empty() => format!("{scope}.{step_id}"),
            _ => step_id.to_owned(),
        };
        let mut shadow = self.lock();
        if shadow.report.steps.len() < MAX_TRACKED_ENTRIES {
            shadow.report.steps.push(step);
        }
    }
}

/// The fields of an agent's input that are the platform's.
fn strip_platform_fields(mut input: Value) -> Value {
    if let Value::Object(object) = &mut input {
        object.remove("_connection");
        object.remove("_operation");
    }
    input
}

#[async_trait::async_trait]
impl RuntimeHost for ShadowHost {
    fn instance_id(&self) -> Result<String, String> {
        Ok(self.setup.instance_id.clone())
    }
    fn run_state_override(&self) -> Option<Arc<dyn crate::run_state_host::RunStateHost>> {
        Some(Arc::clone(&self.run_state) as Arc<dyn crate::run_state_host::RunStateHost>)
    }
    fn standalone_control(&self) -> Option<crate::api_launches::StandaloneControl> {
        Some(crate::api_launches::StandaloneControl::Denied)
    }
    fn is_shadow(&self) -> bool {
        true
    }
    fn shadow_violation(&self, what: String) {
        self.violation(what);
    }
    async fn custom_event(&self, kind: String, payload: Vec<u8>) -> Result<(), String> {
        self.observe(&kind, &payload);
        Ok(())
    }
    fn debug_mode_enabled(&self) -> Result<bool, String> {
        Ok(false)
    }
    async fn breakpoint_pause(&self) -> Result<(), String> {
        Ok(())
    }
    async fn heartbeat(&self) -> Result<(), String> {
        Ok(())
    }
    async fn poll_signal(&self) -> Result<Option<RuntimeSignalInfo>, String> {
        Ok(None)
    }
    async fn is_cancelled(&self) -> Result<bool, String> {
        Ok(false)
    }
    async fn check_signals(&self) -> Result<bool, String> {
        Ok(false)
    }
    async fn register_input(
        &self,
        descriptor: Vec<u8>,
        _deadline_ms: Option<u64>,
    ) -> Result<(), String> {
        let descriptor: Value = serde_json::from_slice(&descriptor)
            .map_err(|error| format!("managed input descriptor: {error}"))?;
        let signal_id = descriptor
            .get("signal_id")
            .and_then(Value::as_str)
            .ok_or("managed input descriptor names no signal_id")?
            .to_owned();
        let mut shadow = self.lock();
        if shadow.report.inputs.len() < MAX_TRACKED_ENTRIES {
            shadow.report.inputs.insert(signal_id.clone());
        }
        if !self.setup.inputs.contains_key(&signal_id)
            && !shadow.registered.contains_key(&signal_id)
            && shadow.registered.len() < MAX_TRACKED_ENTRIES
        {
            shadow.report.new_inputs.push(signal_id.clone());
            shadow.registered.insert(signal_id, SeededInput::Open);
        }
        Ok(())
    }
    async fn poll_input(&self, signal_id: String) -> Result<RuntimeInputState, String> {
        let mut shadow = self.lock();
        if shadow.report.inputs.len() < MAX_TRACKED_ENTRIES {
            shadow.report.inputs.insert(signal_id.clone());
        }
        let seeded = self
            .setup
            .inputs
            .get(&signal_id)
            .or_else(|| shadow.registered.get(&signal_id))
            .cloned();
        Ok(match seeded {
            Some(SeededInput::Accepted {
                payload,
                note,
                answered_by,
                accepted_at,
            }) => RuntimeInputState::Accepted(AcceptedInput {
                payload,
                note,
                answered_by,
                accepted_at,
            }),
            Some(SeededInput::Closed { reason }) => RuntimeInputState::Closed(reason),
            Some(SeededInput::Open) | None => RuntimeInputState::Open,
        })
    }
    /// A check closes nothing: a wait the replay finds overdue (which the
    /// pinned clock keeps from happening) reads as it stands.
    async fn close_input(&self, signal_id: String) -> Result<RuntimeInputState, String> {
        self.poll_input(signal_id).await
    }
    async fn get_checkpoint(&self, checkpoint_id: String) -> Result<Option<Vec<u8>>, String> {
        let mut shadow = self.lock();
        self.find(&mut shadow, &checkpoint_id)
    }
    /// Always `Some(true)` so the guest SDK never skips `get_checkpoint`
    /// lookups (which track missed group keys and enforce `max_reads`).
    async fn has_checkpoints(&self) -> Result<Option<bool>, String> {
        Ok(Some(true))
    }
    async fn checkpoint(
        &self,
        checkpoint_id: String,
        state: Vec<u8>,
    ) -> Result<RuntimeCheckpointResult, String> {
        let mut shadow = self.lock();
        if is_capture_checkpoint(&checkpoint_id) {
            Self::write_ephemeral(&mut shadow, checkpoint_id, state)?;
            return Ok(RuntimeCheckpointResult {
                found: false,
                state: Vec::new(),
                pending_signal: None,
                custom_signal: None,
            });
        }
        let found = self.find(&mut shadow, &checkpoint_id)?;
        if found.is_none() {
            // A state write the run never made: the target writes state the
            // run's key and its later steps read, which is not done on
            // replay without a decision.
            if let Some(stop) = self.new_state_write(&checkpoint_id, &state) {
                return Err(Self::stop(&mut shadow, stop));
            }
            Self::write_ephemeral(&mut shadow, checkpoint_id, state)?;
        }
        Ok(RuntimeCheckpointResult {
            found: found.is_some(),
            state: found.unwrap_or_default(),
            pending_signal: None,
            custom_signal: None,
        })
    }
    async fn handle_checkpoint_signal(
        &self,
        _signal_type: String,
        _command_id: String,
    ) -> Result<bool, String> {
        Ok(false)
    }
    async fn record_retry_attempt(
        &self,
        _checkpoint_id: String,
        _attempt_number: u32,
        _error_message: Option<String>,
    ) -> Result<(), String> {
        Ok(())
    }
    async fn durable_sleep_checkpoint(
        &self,
        checkpoint_id: String,
        state: Vec<u8>,
        _ms: u64,
    ) -> Result<(), String> {
        let mut shadow = self.lock();
        Self::write_ephemeral(&mut shadow, checkpoint_id, state)
    }
    /// A call under way when the run parked keeps its continuation with the
    /// run: the replay stops at such a call before it gets here.
    async fn operation_continuation_load(
        &self,
        _op_hash: String,
        _attempt: u32,
    ) -> Result<Option<Vec<u8>>, String> {
        Err("an upgrade check does not enter operations".into())
    }
    async fn operation_continuation_store(
        &self,
        _op_hash: String,
        _attempt: u32,
        _state: Vec<u8>,
    ) -> Result<(), String> {
        Err("an upgrade check does not enter operations".into())
    }
    async fn operation_wait_close(&self, _op_hash: String) -> Result<(), String> {
        Ok(())
    }
    async fn operation_release(&self, _op_hash: String) -> Result<(), String> {
        Ok(())
    }
    fn now_ms(&self) -> Result<u64, String> {
        Ok(self.lock().clock_ms)
    }
    fn is_dry_run(&self) -> bool {
        true
    }
    async fn dry_run_answer(&self, request: AnswerRequest) -> Result<Answer, String> {
        self.answer(request)
    }
    /// A wait for other runs reads as it stood: settled if it had, validated
    /// against its recorded mode/targets if already pending, else pending so
    /// the replay parks on it.
    fn dry_run_instance_wait(
        &self,
        wait_id: &str,
        request: Option<&InstanceWaitRequest>,
    ) -> Option<Result<InstanceWaitPoll, InstanceWaitError>> {
        {
            let mut shadow = self.lock();
            if shadow.report.waits.len() < MAX_TRACKED_ENTRIES {
                shadow.report.waits.insert(wait_id.to_owned());
            }
        }
        if let Some(settled) = self.setup.settled_waits.get(wait_id) {
            return Some(Ok(settled.clone()));
        }
        if self.setup.closed_waits.contains(wait_id) {
            return Some(Err(InstanceWaitError::new(
                crate::instance_wait_host::InstanceWaitErrorCode::Closed,
                "the wait was closed",
            )));
        }
        let Some(request) = request else {
            return Some(Err(InstanceWaitError::new(
                crate::instance_wait_host::InstanceWaitErrorCode::NotFound,
                "the check registered no such wait",
            )));
        };
        if let Some(expected) = self.setup.pending_waits.get(wait_id) {
            let mut requested_ids = request.instance_ids.clone();
            requested_ids.sort();
            requested_ids.dedup();
            let mut expected_ids = expected.instance_ids.clone();
            expected_ids.sort();
            expected_ids.dedup();
            if request.mode != expected.mode || requested_ids != expected_ids {
                return Some(Err(InstanceWaitError::new(
                    crate::instance_wait_host::InstanceWaitErrorCode::ReplayConflict,
                    format!(
                        "wait `{wait_id}` targets or mode changed since the run parked \
                         (was {:?} {:?}, target asks {:?} {:?})",
                        expected.mode, expected_ids, request.mode, requested_ids
                    ),
                )));
            }
        }
        Some(Ok(InstanceWaitPoll {
            mode: request.mode,
            resolution: None,
            finished: Vec::new(),
            remaining: request.instance_ids.clone(),
            deadline_ms: request.deadline_ms,
        }))
    }
}

/// The paths of the workflow API a check's launch is served: the run's own
/// calls (its run, input and outcome, checkpoints, clock, events, waits,
/// state) and the dry-run interception. Nothing that reaches outside the
/// replay: no HTTP, SQL or connection, no trusted call, no other run, no
/// child run, no operation, no artifacts.
pub fn served_to_a_check(_method: &http::Method, path: &str) -> bool {
    matches!(
        path,
        "/v1/run" | "/v1/run/input" | "/v1/run/outcome" | "/v1/run/deadline"
    ) || path == "/v1/time"
        || path == "/v1/time/sleep"
        || path == "/v1/heartbeat"
        || path == "/v1/events"
        || path == runtara_workflow_api::dry_run::ANSWER_PATH
        || path.starts_with("/v1/checkpoints/")
        || path.starts_with("/v1/signals/lifecycle")
        || path.starts_with("/v1/inputs/")
        || path.starts_with("/v1/waits/")
        || path.starts_with("/v1/state/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_workflow_api::dry_run::AnswerStep;
    use serde_json::json;

    fn setup(in_flight: Option<&[(&str, &str)]>) -> ShadowSetup {
        ShadowSetup {
            instance_id: "run-1".into(),
            clock_ms: 1_000,
            checkpoints: BTreeMap::from([("fetch".into(), b"done".to_vec())]),
            side_effects: BTreeMap::from([
                ("text/upper".into(), false),
                ("mail/send".into(), true),
            ]),
            in_flight: in_flight.map(|entries| {
                entries
                    .iter()
                    .map(|(k, cap)| ((*k).to_owned(), (*cap).to_owned()))
                    .collect()
            }),
            max_reads: 100,
            ..ShadowSetup::default()
        }
    }

    fn call(step: &str, agent: &str, capability: &str) -> AnswerRequest {
        AnswerRequest {
            agent_id: agent.into(),
            capability_id: capability.into(),
            input: json!({"to": "a", "_connection": {"id": "c"}}),
            step: Some(AnswerStep {
                step_id: step.into(),
                step_type: "Agent".into(),
                scope_id: None,
                loop_indices: vec![],
            }),
        }
    }

    #[tokio::test]
    async fn records_are_served_and_writes_stay_in_the_check() {
        let host = ShadowHost::new(setup(Some(&[])));
        assert_eq!(
            host.get_checkpoint("fetch".into()).await.unwrap(),
            Some(b"done".to_vec())
        );
        let written = host
            .checkpoint("next_l".into(), b"5".to_vec())
            .await
            .unwrap();
        assert!(!written.found);
        assert!(
            host.checkpoint("next_l".into(), b"6".to_vec())
                .await
                .unwrap()
                .found
        );
        let report = host.report();
        assert!(report.read.contains("fetch"));
        assert!(report.written.contains("next_l"));
    }

    #[tokio::test]
    async fn a_pure_call_runs_and_a_new_side_effect_stops_the_check() {
        let host = ShadowHost::new(setup(Some(&[])));
        assert_eq!(
            host.dry_run_answer(call("shout", "text", "upper"))
                .await
                .unwrap(),
            Answer::Real(true)
        );
        // The plug looked the step up first, and missed.
        assert_eq!(
            host.get_checkpoint("each~2.notify".into()).await.unwrap(),
            None
        );
        assert!(
            host.dry_run_answer(call("notify", "mail", "send"))
                .await
                .is_err()
        );
        match host.report().stop {
            Some(ShadowStop::NewStep {
                key,
                capability,
                input,
                ..
            }) => {
                assert_eq!(key, "each~2.notify");
                assert_eq!(capability, "mail/send");
                assert_eq!(input, json!({"to": "a"}));
            }
            other => panic!("a new step, not {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_agent_is_known_by_its_canonical_id() {
        let host = ShadowHost::new(setup(Some(&[])));
        assert_eq!(
            host.dry_run_answer(call("shout", "Text", "upper"))
                .await
                .unwrap(),
            Answer::Real(true)
        );
    }

    #[tokio::test]
    async fn a_state_write_the_run_never_made_needs_a_decision() {
        // The run's own version writes no state it has no record of.
        let baseline = ShadowHost::new(setup(None));
        assert!(
            baseline
                .checkpoint("note_s".into(), br#"{"stage":"new"}"#.to_vec())
                .await
                .is_ok()
        );
        assert!(baseline.report().stop.is_none());
        // The target does: a decision, named by the step.
        let target = ShadowHost::new(setup(Some(&[])));
        assert!(
            target
                .checkpoint("each~2.note_s".into(), br#"{"stage":"new"}"#.to_vec())
                .await
                .is_err()
        );
        match target.report().stop {
            Some(ShadowStop::NewStep {
                key,
                step_id,
                capability,
                input,
            }) => {
                assert_eq!(key, "each~2.note");
                assert_eq!(step_id, "note");
                assert_eq!(capability, STATE_WRITE);
                assert_eq!(input, json!({"stage": "new"}));
            }
            other => panic!("a new step, not {other:?}"),
        }
        // A write the run made is served, and other records are written.
        let mut seeded = setup(Some(&[]));
        seeded.checkpoints.insert("note_s".into(), b"{}".to_vec());
        let served = ShadowHost::new(seeded);
        assert!(
            served
                .checkpoint("note_s".into(), b"{}".to_vec())
                .await
                .unwrap()
                .found
        );
        assert!(
            served
                .checkpoint("pause_l".into(), b"5".to_vec())
                .await
                .is_ok()
        );
        assert!(served.report().stop.is_none());
    }

    #[tokio::test]
    async fn the_call_the_run_was_making_is_in_flight() {
        // The run's own version: every call with no record is one under way,
        // and is answered so; the replay goes on to its other calls (those
        // of parallel bodies too) and stops at none.
        let baseline = ShadowHost::new(setup(None));
        for step in ["charge", "notify"] {
            assert_eq!(
                baseline
                    .dry_run_answer(call(step, "mail", "send"))
                    .await
                    .unwrap(),
                Answer::UnderWay(true)
            );
        }
        let report = baseline.report();
        assert!(report.stop.is_none());
        assert_eq!(
            report.in_flight,
            BTreeMap::from([
                ("charge".to_owned(), "mail/send".to_owned()),
                ("notify".to_owned(), "mail/send".to_owned()),
            ])
        );
        // The target version: the same call is the same one.
        let target = ShadowHost::new(setup(Some(&[("charge", "mail/send")])));
        assert_eq!(
            target
                .dry_run_answer(call("charge", "mail", "send"))
                .await
                .unwrap(),
            Answer::UnderWay(true)
        );
        assert!(target.report().stop.is_none());
        // The target version: a different capability at the same key is a mismatch.
        let changed = ShadowHost::new(setup(Some(&[("charge", "mail/send")])));
        assert!(
            changed
                .dry_run_answer(call("charge", "pay", "refund"))
                .await
                .is_err()
        );
        assert!(matches!(
            changed.report().stop,
            Some(ShadowStop::InFlightMismatch {
                ref key,
                ref was,
                ref now
            }) if key == "charge" && was == "mail/send" && now == "pay/refund"
        ));
    }

    #[tokio::test]
    async fn pending_wait_mode_or_target_change_is_a_replay_conflict() {
        use crate::instance_wait_host::{InstanceWaitErrorCode, InstanceWaitMode};
        let mut seeded = setup(Some(&[]));
        seeded.pending_waits.insert(
            "w1".into(),
            ExpectedWait {
                mode: InstanceWaitMode::All,
                instance_ids: vec!["child-a".into(), "child-b".into()],
            },
        );
        let host = ShadowHost::new(seeded);
        let same = InstanceWaitRequest {
            mode: InstanceWaitMode::All,
            instance_ids: vec!["child-b".into(), "child-a".into()],
            deadline_ms: None,
        };
        assert!(
            host.dry_run_instance_wait("w1", Some(&same))
                .unwrap()
                .is_ok()
        );
        let wrong_mode = InstanceWaitRequest {
            mode: InstanceWaitMode::Any,
            instance_ids: vec!["child-a".into(), "child-b".into()],
            deadline_ms: None,
        };
        let err = host
            .dry_run_instance_wait("w1", Some(&wrong_mode))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, InstanceWaitErrorCode::ReplayConflict);
        let wrong_targets = InstanceWaitRequest {
            mode: InstanceWaitMode::All,
            instance_ids: vec!["child-a".into()],
            deadline_ms: None,
        };
        let err = host
            .dry_run_instance_wait("w1", Some(&wrong_targets))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, InstanceWaitErrorCode::ReplayConflict);
    }

    #[tokio::test]
    async fn ephemeral_writes_and_violations_are_bounded() {
        let host = ShadowHost::new(setup(Some(&[])));
        let big = vec![0u8; MAX_WRITTEN_BYTES + 1];
        assert!(host.checkpoint("huge".into(), big).await.is_err());
        assert!(matches!(
            host.report().stop,
            Some(ShadowStop::MemoryLimit { .. })
        ));
        for i in 0..(MAX_VIOLATIONS + 10) {
            host.violation(format!("POST /v1/http/{i}"));
        }
        assert_eq!(host.report().violations.len(), MAX_VIOLATIONS);
        // Pinned clock does not virtual-advance on sleep.
        assert!(!host.virtual_sleep(5_000));
        assert_eq!(host.now_ms().unwrap(), 1_000);
    }

    #[tokio::test]
    async fn waits_read_as_they_stood() {
        let mut seeded = setup(Some(&[]));
        seeded.inputs.insert("approve_w".into(), SeededInput::Open);
        seeded.inputs.insert(
            "answered_w".into(),
            SeededInput::Accepted {
                payload: br#"{"decision":"approve"}"#.to_vec(),
                note: Some("looks good".into()),
                answered_by: Some(InputActor {
                    id: "user-1".into(),
                    name: Some("Alice".into()),
                    email: Some("alice@example.com".into()),
                }),
                accepted_at: Some("2026-12-14T13:00:00Z".into()),
            },
        );
        let host = ShadowHost::new(seeded);
        let descriptor = json!({"signal_id": "approve_w", "step_id": "approve"});
        host.register_input(serde_json::to_vec(&descriptor).unwrap(), None)
            .await
            .unwrap();
        assert_eq!(
            host.poll_input("approve_w".into()).await.unwrap(),
            RuntimeInputState::Open
        );
        assert_eq!(
            host.poll_input("answered_w".into()).await.unwrap(),
            RuntimeInputState::Accepted(AcceptedInput {
                payload: br#"{"decision":"approve"}"#.to_vec(),
                note: Some("looks good".into()),
                answered_by: Some(InputActor {
                    id: "user-1".into(),
                    name: Some("Alice".into()),
                    email: Some("alice@example.com".into()),
                }),
                accepted_at: Some("2026-12-14T13:00:00Z".into()),
            })
        );
        let legacy: SeededInput = serde_json::from_value(json!({
            "state": "accepted",
            "payload": [123, 125]
        }))
        .unwrap();
        assert_eq!(
            legacy,
            SeededInput::Accepted {
                payload: b"{}".to_vec(),
                note: None,
                answered_by: None,
                accepted_at: None,
            }
        );
        let other = json!({"signal_id": "review_w", "step_id": "review"});
        host.register_input(serde_json::to_vec(&other).unwrap(), None)
            .await
            .unwrap();
        let report = host.report();
        assert_eq!(report.new_inputs, ["review_w"]);
        assert_eq!(host.now_ms().unwrap(), 1_000);
    }

    #[tokio::test]
    async fn a_check_reads_no_more_than_it_may() {
        let mut seeded = setup(Some(&[]));
        seeded.max_reads = 1;
        let host = ShadowHost::new(seeded);
        host.get_checkpoint("fetch".into()).await.unwrap();
        assert!(host.get_checkpoint("fetch".into()).await.is_err());
        assert!(matches!(
            host.report().stop,
            Some(ShadowStop::TooManyReads { .. })
        ));
    }

    #[test]
    fn a_check_is_served_only_the_runs_own_calls() {
        let get = http::Method::GET;
        let post = http::Method::POST;
        assert!(served_to_a_check(&get, "/v1/checkpoints/a.b_l"));
        assert!(served_to_a_check(&post, "/v1/dry-run/answer"));
        assert!(served_to_a_check(&post, "/v1/run/outcome"));
        for (method, path) in [
            (&post, "/v1/http"),
            (&post, "/v1/connections/c1/sql/query"),
            (&get, "/v1/connections/c1"),
            (&post, "/v1/trusted/a/b"),
            (&post, "/v1/instances"),
            (&get, "/v1/instances/x"),
            (&post, "/v1/tasks"),
            (&get, "/v1/tasks/t/outcome"),
            (&post, "/v1/operations"),
            (&post, "/v1/runs/query"),
            (&get, "/v1/artifacts/abc"),
            (&http::Method::PUT, "/v1/artifacts/abc"),
            (&post, "/v1/run/alarm"),
        ] {
            assert!(!served_to_a_check(method, path), "{method} {path}");
        }
    }
}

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
    RuntimeCheckpointResult, RuntimeHost, RuntimeInputState, RuntimeSignalInfo,
};

/// How a wait for a signal of the run stood when the check began.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "state")]
pub enum SeededInput {
    /// No answer yet.
    Open,
    /// Answered with these bytes; the run takes them when it wakes.
    Accepted { payload: Vec<u8> },
    /// Closed without an answer.
    Closed { reason: String },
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
    /// The run's waits for other runs that have settled, by wait id. Any
    /// other is pending.
    #[serde(default)]
    pub settled_waits: BTreeMap<String, InstanceWaitPoll>,
    /// Whether each capability (`agent/capability`) has side effects. One
    /// missing is taken to have them.
    #[serde(default)]
    pub side_effects: BTreeMap<String, bool>,
    /// The record keys of the calls the run was making when it parked, as
    /// the replay of its own version found them. `None` for that replay:
    /// every call it reaches with no record is one.
    #[serde(default)]
    pub in_flight: Option<BTreeSet<String>>,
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
    /// The call the run was making when it parked: a call under way, a
    /// child run. The replay reached where the run is.
    InFlight { key: String, capability: String },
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
    /// Why it ended at a call, if it did.
    pub stop: Option<ShadowStop>,
    /// What its launch tried that a check does not allow.
    pub violations: Vec<String>,
    /// The steps it started, in order (`step_id` with its scope).
    pub steps: Vec<String>,
}

#[derive(Default)]
struct Shadow {
    clock_ms: u64,
    reads: u64,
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

/// The codes a check's replay ends with of itself.
pub mod codes {
    /// The replay reached a call it does not make (see [`super::ShadowStop`]).
    pub const STOPPED: &str = "UPGRADE_CHECK_STOPPED";
    /// The replay tried what a check does not allow.
    pub const DENIED: &str = "UPGRADE_CHECK_DENIED";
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
    pub fn violation(&self, what: String) {
        self.lock().report.violations.push(what);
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
        if !self.setup.hidden.contains(key)
            && let Some(found) = self.setup.checkpoints.get(key)
        {
            shadow.report.read.insert(key.to_owned());
            return Ok(Some(found.clone()));
        }
        if let Some(step_id) = group_record(key) {
            shadow.missed.insert(step_id, key.to_owned());
        }
        Ok(None)
    }

    /// The record key of the step a call names: the group key its lookup
    /// missed, or one made from its scope.
    fn key_of(shadow: &Shadow, request: &AnswerRequest) -> (String, String) {
        let Some(step) = &request.step else {
            return (String::new(), String::new());
        };
        let key = shadow
            .missed
            .get(&step.step_id)
            .cloned()
            .unwrap_or_else(|| match step.scope_id.as_deref() {
                Some(scope) if !scope.is_empty() => format!("{scope}.{}", step.step_id),
                _ => step.step_id.clone(),
            });
        (key, step.step_id.clone())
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
        let (key, step_id) = Self::key_of(&shadow, &request);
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
            shadow.report.calls.push(call);
            return Ok(Answer::Real(true));
        }
        call.answered = "stopped".into();
        shadow.report.calls.push(call);
        let stop = if self.setup.plans.contains_key(&key) {
            ShadowStop::RunOnWake { key, capability }
        } else {
            match &self.setup.in_flight {
                None => ShadowStop::InFlight { key, capability },
                Some(in_flight) if in_flight.contains(&key) => {
                    ShadowStop::InFlight { key, capability }
                }
                Some(_) => ShadowStop::NewStep {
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
            Some(scope) => format!("{scope}.{step_id}"),
            None => step_id.to_owned(),
        };
        self.lock().report.steps.push(step);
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
        shadow.report.inputs.insert(signal_id.clone());
        if !self.setup.inputs.contains_key(&signal_id)
            && !shadow.registered.contains_key(&signal_id)
        {
            shadow.report.new_inputs.push(signal_id.clone());
            shadow.registered.insert(signal_id, SeededInput::Open);
        }
        Ok(())
    }
    async fn poll_input(&self, signal_id: String) -> Result<RuntimeInputState, String> {
        let mut shadow = self.lock();
        shadow.report.inputs.insert(signal_id.clone());
        let seeded = self
            .setup
            .inputs
            .get(&signal_id)
            .or_else(|| shadow.registered.get(&signal_id))
            .cloned();
        Ok(match seeded {
            Some(SeededInput::Accepted { payload }) => RuntimeInputState::Accepted(payload),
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
    async fn has_checkpoints(&self) -> Result<Option<bool>, String> {
        Ok(Some(true))
    }
    async fn checkpoint(
        &self,
        checkpoint_id: String,
        state: Vec<u8>,
    ) -> Result<RuntimeCheckpointResult, String> {
        let mut shadow = self.lock();
        let found = self.find(&mut shadow, &checkpoint_id)?;
        if found.is_none() {
            shadow.written.insert(checkpoint_id, state);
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
        self.lock().written.insert(checkpoint_id, state);
        Ok(())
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
    /// What waits in the launch (less than the run parks for) ends at once,
    /// the pinned clock moved on by as much.
    fn virtual_sleep(&self, ms: u64) -> bool {
        let mut shadow = self.lock();
        shadow.clock_ms = shadow.clock_ms.saturating_add(ms);
        true
    }
    fn is_dry_run(&self) -> bool {
        true
    }
    async fn dry_run_answer(&self, request: AnswerRequest) -> Result<Answer, String> {
        self.answer(request)
    }
    /// A wait for other runs reads as it stood: settled if it had, else
    /// pending, which parks the replay on it.
    fn dry_run_instance_wait(
        &self,
        wait_id: &str,
        request: Option<&InstanceWaitRequest>,
    ) -> Option<Result<InstanceWaitPoll, InstanceWaitError>> {
        self.lock().report.waits.insert(wait_id.to_owned());
        if let Some(settled) = self.setup.settled_waits.get(wait_id) {
            return Some(Ok(settled.clone()));
        }
        let Some(request) = request else {
            return Some(Err(InstanceWaitError::new(
                crate::instance_wait_host::InstanceWaitErrorCode::NotFound,
                "the check registered no such wait",
            )));
        };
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
/// child run, no operation.
pub fn served_to_a_check(method: &http::Method, path: &str) -> bool {
    let read = method == http::Method::GET;
    matches!(
        path,
        "/v1/run" | "/v1/run/input" | "/v1/run/outcome" | "/v1/run/deadline" | "/v1/run/alarm"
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
        || (read && path.starts_with("/v1/artifacts/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_workflow_api::dry_run::AnswerStep;
    use serde_json::json;

    fn setup(in_flight: Option<&[&str]>) -> ShadowSetup {
        ShadowSetup {
            instance_id: "run-1".into(),
            clock_ms: 1_000,
            checkpoints: BTreeMap::from([("fetch".into(), b"done".to_vec())]),
            side_effects: BTreeMap::from([
                ("text/upper".into(), false),
                ("mail/send".into(), true),
            ]),
            in_flight: in_flight.map(|keys| keys.iter().map(|k| (*k).to_owned()).collect()),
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
    async fn the_call_the_run_was_making_is_in_flight() {
        // The run's own version: every call with no record is one under way.
        let baseline = ShadowHost::new(setup(None));
        assert!(
            baseline
                .dry_run_answer(call("charge", "mail", "send"))
                .await
                .is_err()
        );
        assert!(matches!(
            baseline.report().stop,
            Some(ShadowStop::InFlight { .. })
        ));
        // The target version: the same call is the same one.
        let target = ShadowHost::new(setup(Some(&["charge"])));
        assert!(
            target
                .dry_run_answer(call("charge", "mail", "send"))
                .await
                .is_err()
        );
        assert!(matches!(
            target.report().stop,
            Some(ShadowStop::InFlight { .. })
        ));
    }

    #[tokio::test]
    async fn waits_read_as_they_stood() {
        let mut seeded = setup(Some(&[]));
        seeded.inputs.insert("approve_w".into(), SeededInput::Open);
        let host = ShadowHost::new(seeded);
        let descriptor = json!({"signal_id": "approve_w", "step_id": "approve"});
        host.register_input(serde_json::to_vec(&descriptor).unwrap(), None)
            .await
            .unwrap();
        assert_eq!(
            host.poll_input("approve_w".into()).await.unwrap(),
            RuntimeInputState::Open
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
            (&http::Method::PUT, "/v1/artifacts/abc"),
        ] {
            assert!(!served_to_a_check(method, path), "{method} {path}");
        }
    }
}

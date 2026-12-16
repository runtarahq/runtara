// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The host of a dry run.
//!
//! A dry run runs the artifact a real run runs. Its host, [`DryRunHost`],
//! says it is a dry run (`GET /v1/run`), and the workflow's runtime then asks
//! it, before each agent call, for the call's answer (`POST
//! /v1/dry-run/answer`, naming the call's step): the mock's output, the
//! agent's error, or "call it for real". On an executor the run's process
//! relays the request as any workflow API call, so the mocks never leave
//! this process.
//!
//! [`DryRunHost`] is the run's runtime: it keeps nothing past the run (its
//! checkpoints and state are in memory), answers each agent call from the
//! mock table under the effect key of the step making it, answers signals
//! and actions from the same table, makes every wait end at once on a
//! virtual clock that starts at [`DryRunSetup::clock_ms`], and records what
//! happened in a trace.
//!
//! # Effect keys
//!
//! The key of an effect is the runtime step id the lowering gave the step
//! making it, as its step events carry it; inside an embedded child it is
//! `<child-workflow-id>/<step-id>` (nested children join theirs with `/`).
//! Each call names its step, so calls started together are answered each
//! under its own key.

pub mod schema;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use runtara_workflow_api::ErrorInfo;
use runtara_workflow_api::dry_run::{Answer, AnswerRequest};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::runtime_host::{
    AcceptedInput, CallWithNoRun, InputActor, RuntimeCheckpointResult, RuntimeHost,
    RuntimeInputState, RuntimeSignalInfo,
};

/// How a dry run answers an effect the mock table has no entry for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnmockedMode {
    /// Fail the run at that effect.
    #[default]
    Error,
    /// Answer with the capability's example output, or a value made from its
    /// output schema (a signal's from its response schema), and record it.
    Synthesize,
    /// Run the agent for real where it has no side effects; fail the run at
    /// any other.
    Real,
}

/// What a dry run knows of one capability (`"agent/capability"`), for the
/// checks and for [`UnmockedMode::Synthesize`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DryRunCapability {
    #[serde(default)]
    pub input_schema: Option<Value>,
    #[serde(default)]
    pub output_schema: Option<Value>,
    #[serde(default)]
    pub example_output: Option<Value>,
    #[serde(default)]
    pub has_side_effects: bool,
}

/// In-memory blob fixture supplied to a dry run (`DryRunSetup::blob_fixtures`).
///
/// Serves read-only metadata/text inside [`DryRunHost`] without ever writing to
/// production `run_blobs` or external object storage.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DryRunBlobFixture {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default = "default_fixture_content_type")]
    pub content_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_base64: Option<String>,
}

fn default_fixture_content_type() -> String {
    "application/octet-stream".into()
}

/// How to dry-run one workflow.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DryRunSetup {
    /// The mock of each effect, by effect key. A JSON value is the answer as
    /// it is. `{"error": {"code", "message", "retryable"?, "category"?,
    /// "severity"?, "attributes"?}}` is returned as the agent's error. A
    /// mock is a fixed value: `{"fn": …}` is refused ([`codes::BAD_MOCK`]).
    #[serde(default)]
    pub mocks: Map<String, Value>,
    /// Where the virtual clock starts: what `wf/now` answers before any wait.
    pub clock_ms: u64,
    #[serde(default)]
    pub unmocked: UnmockedMode,
    /// Schemas and side-effect flags by `"agent/capability"`.
    #[serde(default)]
    pub capabilities: BTreeMap<String, DryRunCapability>,
    /// The child workflow each embedding step embeds (embed step id to child
    /// workflow id), so effects inside a child are keyed
    /// `<child-workflow-id>/<step-id>`. A step missing here keys its child's
    /// effects by the embedding step's id instead.
    #[serde(default)]
    pub child_workflows: BTreeMap<String, String>,
    /// Optional read-only in-memory blob fixtures keyed by `blob_id` (e.g.
    /// `"blob_00000000000000000000000000000000"`). Never touches production `run_blobs`.
    #[serde(default)]
    pub blob_fixtures: BTreeMap<String, DryRunBlobFixture>,
}

/// One effect a dry run answered or passed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DryRunTraceEntry {
    /// The effect key.
    pub key: String,
    /// `agent`, `signal`, `action`, `delay` or `journal`.
    pub kind: String,
    /// The innermost loop index the effect ran at, inside a Split or While.
    pub iteration: Option<u64>,
    /// What the effect was given: an agent's input (without its
    /// `_connection`), a signal's request, a delay's duration.
    pub input: Value,
    /// Where `input` breaks the capability's input schema.
    pub input_check: Vec<String>,
    /// What it answered: the output, `{"error": …}` for an error mock, a
    /// signal's response, a journal value; none for a delay.
    pub output: Option<Value>,
    /// Where `output` breaks the capability's output schema.
    pub output_check: Vec<String>,
    /// How: `value`, `error`, `synthesized`, `real`, `timeout` (a wait
    /// mocked to time out); `skipped` for a delay, `journal` for a journal
    /// value.
    pub mocked: String,
}

/// Why a dry run failed of itself (rather than as its workflow failed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DryRunFailure {
    pub code: String,
    pub message: String,
}

/// The step that started last, which is the one making a call.
#[derive(Clone, Debug)]
struct Current {
    step_id: String,
    key: String,
    iteration: Option<u64>,
}

/// An embedded child the run is inside: its embedding step and the scope id
/// its steps' scopes start with.
#[derive(Clone, Debug)]
struct Embed {
    step_id: String,
    scope: String,
}

#[derive(Clone, Debug)]
struct Signal {
    key: String,
    iteration: Option<u64>,
    kind: &'static str,
    request: Value,
    response_schema: Option<Value>,
    /// How the wait ended: its mock's answer, or closed as expired by a timeout mock.
    answer: Option<RuntimeInputState>,
}

#[derive(Default)]
struct State {
    clock_ms: u64,
    round: u64,
    current: Option<Current>,
    embeds: Vec<Embed>,
    signals: HashMap<String, Signal>,
    /// WaitForInstances waits answered, by wait id.
    waits: HashMap<String, crate::instance_wait_host::InstanceWaitPoll>,
    trace: Vec<DryRunTraceEntry>,
    recorded: HashSet<(String, Option<u64>, &'static str)>,
    failure: Option<DryRunFailure>,
}

/// Read-only in-memory [`crate::blob_host::BlobHost`] backing a dry run.
///
/// Serves fixture metadata and text from [`DryRunSetup::blob_fixtures`] without
/// touching production `run_blobs` or external storage.
pub struct DryRunBlobHost {
    fixtures: BTreeMap<String, DryRunBlobFixture>,
}

impl DryRunBlobHost {
    pub fn new(fixtures: BTreeMap<String, DryRunBlobFixture>) -> Self {
        Self { fixtures }
    }

    fn fixture_meta(
        &self,
        blob_id: &str,
    ) -> Result<runtara_workflow_api::WireBlobRef, runtara_workflow_api::ApiError> {
        let fixture = self.fixtures.get(blob_id).ok_or_else(|| {
            runtara_workflow_api::ApiError::domain(
                "BLOB_NOT_FOUND",
                runtara_workflow_api::ErrorCode::NotFound,
                format!("dry-run blob fixture '{blob_id}' not found"),
            )
        })?;
        let computed_size = fixture.size_bytes.unwrap_or_else(|| {
            if let Some(text) = &fixture.content_text {
                text.len() as u64
            } else if let Some(b64) = &fixture.content_base64 {
                (b64.len() * 3 / 4) as u64
            } else {
                0
            }
        });
        Ok(runtara_workflow_api::WireBlobRef {
            blob_id: blob_id.to_owned(),
            filename: fixture.filename.clone(),
            content_type: fixture.content_type.clone(),
            size_bytes: computed_size,
            sha256: fixture.sha256.clone(),
        })
    }
}

#[async_trait::async_trait]
impl crate::blob_host::BlobHost for DryRunBlobHost {
    async fn meta(
        &self,
        _ctx: &crate::blob_host::BlobContext,
        blob_id: &str,
    ) -> Result<runtara_workflow_api::WireBlobRef, runtara_workflow_api::ApiError> {
        self.fixture_meta(blob_id)
    }

    async fn from_http(
        &self,
        _ctx: &crate::blob_host::BlobContext,
        _req: runtara_workflow_api::BlobFromHttpRequest,
    ) -> Result<runtara_workflow_api::BlobFromHttpResponse, runtara_workflow_api::ApiError> {
        Err(runtara_workflow_api::ApiError::domain(
            "DRY_RUN_BLOB_UNMOCKED",
            runtara_workflow_api::ErrorCode::Denied,
            "dry-run does not execute live HTTP blob downloads; provide a mock for this step",
        ))
    }

    async fn to_http(
        &self,
        _ctx: &crate::blob_host::BlobContext,
        _blob_id: &str,
        _req: runtara_workflow_api::BlobToHttpRequest,
    ) -> Result<runtara_workflow_api::BlobToHttpResponse, runtara_workflow_api::ApiError> {
        Err(runtara_workflow_api::ApiError::domain(
            "DRY_RUN_BLOB_UNMOCKED",
            runtara_workflow_api::ErrorCode::Denied,
            "dry-run does not execute live HTTP blob uploads; provide a mock for this step",
        ))
    }

    async fn from_s3(
        &self,
        _ctx: &crate::blob_host::BlobContext,
        _req: runtara_workflow_api::BlobFromS3Request,
    ) -> Result<runtara_workflow_api::WireBlobRef, runtara_workflow_api::ApiError> {
        Err(runtara_workflow_api::ApiError::domain(
            "DRY_RUN_BLOB_UNMOCKED",
            runtara_workflow_api::ErrorCode::Denied,
            "dry-run does not read live S3 blobs; provide a mock or blob_fixtures entry",
        ))
    }

    async fn to_s3(
        &self,
        _ctx: &crate::blob_host::BlobContext,
        _blob_id: &str,
        _req: runtara_workflow_api::BlobToS3Request,
    ) -> Result<runtara_workflow_api::BlobToS3Response, runtara_workflow_api::ApiError> {
        Err(runtara_workflow_api::ApiError::domain(
            "DRY_RUN_BLOB_UNMOCKED",
            runtara_workflow_api::ErrorCode::Denied,
            "dry-run does not write live S3 blobs; provide a mock for this step",
        ))
    }

    async fn ai_document(
        &self,
        _ctx: &crate::blob_host::BlobContext,
        _req: runtara_workflow_api::BlobAiDocumentRequest,
    ) -> Result<runtara_workflow_api::BlobAiDocumentResponse, runtara_workflow_api::ApiError> {
        Err(runtara_workflow_api::ApiError::domain(
            "DRY_RUN_BLOB_UNMOCKED",
            runtara_workflow_api::ErrorCode::Denied,
            "dry-run does not call live AI providers on blobs; provide a mock for this step",
        ))
    }

    async fn pdf(
        &self,
        _ctx: &crate::blob_host::BlobContext,
        req: runtara_workflow_api::BlobPdfRequest,
    ) -> Result<runtara_workflow_api::BlobPdfResponse, runtara_workflow_api::ApiError> {
        let meta = self.fixture_meta(&req.blob_id)?;
        let fixture = self.fixtures.get(&req.blob_id);
        match req.operation {
            runtara_workflow_api::BlobPdfOperation::Inspect => {
                Ok(runtara_workflow_api::BlobPdfResponse {
                    page_count: 1,
                    size_bytes: meta.size_bytes,
                    pdf_version: Some("1.7".into()),
                    encrypted: false,
                    text: None,
                    pages_text: Vec::new(),
                    chunks: Vec::new(),
                })
            }
            runtara_workflow_api::BlobPdfOperation::ExtractText { .. } => {
                let text = fixture
                    .and_then(|f| f.content_text.clone())
                    .unwrap_or_default();
                Ok(runtara_workflow_api::BlobPdfResponse {
                    page_count: 1,
                    size_bytes: meta.size_bytes,
                    pdf_version: Some("1.7".into()),
                    encrypted: false,
                    pages_text: vec![text.clone()],
                    text: Some(text),
                    chunks: Vec::new(),
                })
            }
            runtara_workflow_api::BlobPdfOperation::SplitPages { .. } => {
                Err(runtara_workflow_api::ApiError::domain(
                    "DRY_RUN_BLOB_UNMOCKED",
                    runtara_workflow_api::ErrorCode::Denied,
                    "dry-run does not mint new blobs via pdf/split-pages; provide a mock for this step",
                ))
            }
        }
    }
}

/// The runtime of one dry run. See the module docs.
pub struct DryRunHost {
    call: CallWithNoRun,
    setup: DryRunSetup,
    blobs: Arc<dyn crate::blob_host::BlobHost>,
    state: Mutex<State>,
}

/// The error codes a dry run fails with of itself.
pub mod codes {
    /// An effect had no mock and the unmocked mode is `error`.
    pub const UNMOCKED: &str = "DRY_RUN_UNMOCKED";
    /// A mock was malformed: a function mock (`{"fn": …}`), or an error
    /// mock where none fits.
    pub const BAD_MOCK: &str = "DRY_RUN_BAD_MOCK";
}

enum Mock<'a> {
    Value(&'a Value),
    /// `{"fn": "…"}`: refused. A mock is a fixed value; answers made from an
    /// effect's input come from a workflow that starts dry runs.
    Fn,
    Error(&'a Map<String, Value>),
}

/// Why a function mock is refused.
fn function_mock_refused(key: &str) -> String {
    format!(
        "the mock of `{key}` is a function; give the answer as a fixed value \
         (or {{\"error\": {{…}}}})"
    )
}

/// The code a wait fails with when no answer comes by its deadline.
const WAIT_TIMEOUT: &str = "WAIT_TIMEOUT";

fn classify(mock: &Value) -> Mock<'_> {
    if let Value::Object(object) = mock
        && object.len() == 1
    {
        if let Some(Value::String(_)) = object.get("fn") {
            return Mock::Fn;
        }
        if let Some(Value::Object(error)) = object.get("error") {
            return Mock::Error(error);
        }
    }
    Mock::Value(mock)
}

fn mock_error(error: &Map<String, Value>) -> ErrorInfo {
    let text = |name: &str| error.get(name).and_then(Value::as_str).map(str::to_owned);
    let category = text("category").unwrap_or_else(|| "permanent".into());
    ErrorInfo {
        code: text("code").unwrap_or_else(|| "MOCK_ERROR".into()),
        message: text("message").unwrap_or_default(),
        retryable: error
            .get("retryable")
            .and_then(Value::as_bool)
            .unwrap_or(category == "transient"),
        category,
        severity: text("severity").unwrap_or_else(|| "error".into()),
        retry_after_ms: error.get("retryAfterMs").and_then(Value::as_u64),
        attributes: error.get("attributes").cloned(),
        details: None,
    }
}

/// The fields of an agent's input that are the platform's, not the
/// capability's: left out of the checks, the trace and a function mock's
/// input.
const PLATFORM_INPUT_FIELDS: &[&str] = &["_connection", "_operation"];

fn capability_input(mut input: Value) -> Value {
    if let Value::Object(object) = &mut input {
        for field in PLATFORM_INPUT_FIELDS {
            object.remove(*field);
        }
    }
    input
}

/// A WaitForSignal response schema as the step declares it: a JSON Schema,
/// or the DSL's map of field schemas, which is read as an object's
/// properties.
fn epoch_ms_to_rfc3339(ms: u64) -> String {
    let total_secs = (ms / 1_000) as i64;
    let sub_ms = ms % 1_000;
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);

    if sub_ms == 0 {
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
    } else {
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{sub_ms:03}Z")
    }
}

fn unwrap_signal_mock(
    raw: Value,
    clock_ms: u64,
) -> (Value, Option<String>, Option<InputActor>, Option<String>) {
    let default_accepted_at = Some(epoch_ms_to_rfc3339(clock_ms));
    if let Value::Object(ref map) = raw
        && map.contains_key("__meta")
        && map.contains_key("value")
        && map.keys().all(|k| k == "__meta" || k == "value")
    {
        let value = map.get("value").cloned().unwrap_or(Value::Null);
        let meta = map.get("__meta").and_then(Value::as_object);
        let note = meta
            .and_then(|m| m.get("note"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let answered_by = meta
            .and_then(|m| m.get("answeredBy"))
            .and_then(|v| serde_json::from_value::<InputActor>(v.clone()).ok());
        let accepted_at = meta
            .and_then(|m| m.get("acceptedAt"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or(default_accepted_at);
        return (value, note, answered_by, accepted_at);
    }
    (raw, None, None, default_accepted_at)
}

fn response_json_schema(schema: &Value) -> Option<Value> {
    let object = schema.as_object()?;
    if object.is_empty() {
        return None;
    }
    if object.contains_key("type") || object.contains_key("properties") {
        return Some(schema.clone());
    }
    let required: Vec<Value> = object
        .iter()
        .filter(|(_, field)| field.get("required").and_then(Value::as_bool) == Some(true))
        .map(|(name, _)| Value::String(name.clone()))
        .collect();
    Some(json!({"type": "object", "properties": schema, "required": required}))
}

fn loop_iteration(payload: &Value) -> Option<u64> {
    payload
        .get("loop_indices")
        .and_then(Value::as_array)
        .and_then(|indices| indices.last())
        .and_then(Value::as_u64)
}

impl DryRunHost {
    /// The runtime of one dry run: `initial_state` is the run's published
    /// state, `control` is the control a test call is given. The events the
    /// run reports are kept for [`Self::take_events`].
    pub fn new(
        setup: DryRunSetup,
        initial_state: Option<Map<String, Value>>,
        control: crate::api_launches::StandaloneControl,
    ) -> Self {
        let clock_ms = setup.clock_ms;
        let blobs: Arc<dyn crate::blob_host::BlobHost> =
            Arc::new(DryRunBlobHost::new(setup.blob_fixtures.clone()));
        Self {
            call: CallWithNoRun::for_ephemeral(initial_state, control),
            setup,
            blobs,
            state: Mutex::new(State {
                clock_ms,
                ..State::default()
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The setup it runs.
    pub fn setup(&self) -> &DryRunSetup {
        &self.setup
    }

    /// What the run did, in order.
    pub fn trace(&self) -> Vec<DryRunTraceEntry> {
        self.lock().trace.clone()
    }

    /// Why the run failed of itself, if it did.
    pub fn failure(&self) -> Option<DryRunFailure> {
        self.lock().failure.clone()
    }

    /// The virtual clock.
    pub fn clock_ms(&self) -> u64 {
        self.lock().clock_ms
    }

    /// Move the virtual clock forward to `ms` (never back), as a wait that
    /// ended at once would have.
    pub fn advance_clock_to(&self, ms: u64) {
        let mut state = self.lock();
        state.clock_ms = state.clock_ms.max(ms);
    }

    /// Start the next invocation of the run, after it parked.
    pub fn next_round(&self) {
        self.lock().round += 1;
    }

    /// The events the run reported.
    pub fn take_events(&self) -> Vec<(String, Vec<u8>)> {
        self.call.take_events()
    }

    /// The run's published state after it ran.
    pub fn state_snapshot(&self) -> Option<Map<String, Value>> {
        self.call.state_snapshot()
    }

    fn fail(state: &mut State, code: &str, message: String) -> String {
        if state.failure.is_none() {
            state.failure = Some(DryRunFailure {
                code: code.to_owned(),
                message: message.clone(),
            });
        }
        message
    }

    fn key_of(&self, state: &State, step_id: &str) -> String {
        let mut key = String::new();
        for embed in &state.embeds {
            let child = self
                .setup
                .child_workflows
                .get(&embed.step_id)
                .unwrap_or(&embed.step_id);
            key.push_str(child);
            key.push('/');
        }
        key.push_str(step_id);
        key
    }

    fn record_once(state: &mut State, entry: DryRunTraceEntry, kind: &'static str) {
        if state
            .recorded
            .insert((entry.key.clone(), entry.iteration, kind))
        {
            state.trace.push(entry);
        }
    }

    /// Follow the run's steps from its step events.
    fn observe(&self, kind: &str, payload: &[u8]) {
        let start = match kind {
            "step_debug_start" => true,
            "step_debug_end" => false,
            _ => return,
        };
        let Ok(payload) = serde_json::from_slice::<Value>(payload) else {
            return;
        };
        let Some(step_id) = payload.get("step_id").and_then(Value::as_str) else {
            return;
        };
        let step_type = payload
            .get("step_type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let scope = payload.get("scope_id").and_then(Value::as_str);
        let mut state = self.lock();
        // Leave every embedded child this step is not inside: a child's
        // steps have scopes that are the child's frame path, or start with
        // it and a separator.
        while let Some(embed) = state.embeds.last() {
            let inside = scope.is_some_and(|scope| {
                scope == embed.scope
                    || runtara_durable_keys::inside(&embed.scope)
                        .iter()
                        .any(|range| range.contains(scope))
            });
            if inside {
                break;
            }
            state.embeds.pop();
        }
        let iteration = loop_iteration(&payload);
        let key = self.key_of(&state, step_id);
        if start {
            state.current = Some(Current {
                step_id: step_id.to_owned(),
                key: key.clone(),
                iteration,
            });
            match step_type.as_str() {
                "EmbedWorkflow" => {
                    let child_scope = scope
                        .map(|parent| format!("{parent}.{step_id}"))
                        .unwrap_or_else(|| step_id.to_owned());
                    state.embeds.push(Embed {
                        step_id: step_id.to_owned(),
                        scope: child_scope,
                    });
                }
                "Delay" => {
                    let entry = DryRunTraceEntry {
                        key,
                        kind: "delay".into(),
                        iteration,
                        input: payload.get("inputs").cloned().unwrap_or(Value::Null),
                        input_check: Vec::new(),
                        output: None,
                        output_check: Vec::new(),
                        mocked: "skipped".into(),
                    };
                    Self::record_once(&mut state, entry, "delay");
                }
                _ => {}
            }
        } else if step_type == "Journal" {
            let entry = DryRunTraceEntry {
                key,
                kind: "journal".into(),
                iteration,
                input: Value::Null,
                input_check: Vec::new(),
                output: payload.get("outputs").cloned(),
                output_check: Vec::new(),
                mocked: "journal".into(),
            };
            Self::record_once(&mut state, entry, "journal");
        }
    }

    /// The key of `step_id` on the pass `scope`: prefixed with every
    /// embedded child the pass is inside.
    fn key_in_scope(&self, state: &State, step_id: &str, scope: Option<&str>) -> String {
        let mut key = String::new();
        for embed in &state.embeds {
            let inside = scope.is_some_and(|scope| {
                scope == embed.scope
                    || runtara_durable_keys::inside(&embed.scope)
                        .iter()
                        .any(|range| range.contains(scope))
            });
            if !inside {
                break;
            }
            let child = self
                .setup
                .child_workflows
                .get(&embed.step_id)
                .unwrap_or(&embed.step_id);
            key.push_str(child);
            key.push('/');
        }
        key.push_str(step_id);
        key
    }

    /// Answer one agent call: under the step the call names, or, for a call
    /// that names none, the step that started last.
    fn answer(&self, request: AnswerRequest) -> Result<Answer, String> {
        let mut state = self.lock();
        let (key, iteration, kind) = match (&request.step, &state.current) {
            (Some(step), _) => (
                self.key_in_scope(&state, &step.step_id, step.scope_id.as_deref()),
                step.loop_indices.last().map(|index| u64::from(*index)),
                "agent",
            ),
            (None, Some(current)) => (current.key.clone(), current.iteration, "agent"),
            (None, None) => (String::new(), None, "agent"),
        };
        let capability_key = format!("{}/{}", request.agent_id, request.capability_id);
        let capability = self.setup.capabilities.get(&capability_key);
        let input = capability_input(request.input);
        let input_check = capability
            .and_then(|capability| capability.input_schema.as_ref())
            .map(|schema| schema::check(schema, &input))
            .unwrap_or_default();
        let (answer, mocked) = match self.setup.mocks.get(&key).map(classify) {
            Some(Mock::Value(value)) => (Answer::Output(value.clone()), "value"),
            Some(Mock::Fn) => {
                return Err(Self::fail(
                    &mut state,
                    codes::BAD_MOCK,
                    function_mock_refused(&key),
                ));
            }
            Some(Mock::Error(error)) => (Answer::Error(mock_error(error)), "error"),
            None => match self.setup.unmocked {
                UnmockedMode::Synthesize => {
                    let value = capability
                        .and_then(|capability| {
                            capability.example_output.clone().or_else(|| {
                                capability.output_schema.as_ref().map(schema::synthesize)
                            })
                        })
                        .unwrap_or(Value::Null);
                    (Answer::Output(value), "synthesized")
                }
                // An agent without side effects is called for real.
                UnmockedMode::Real
                    if capability.is_some_and(|capability| !capability.has_side_effects) =>
                {
                    state.trace.push(DryRunTraceEntry {
                        key,
                        kind: kind.into(),
                        iteration,
                        input,
                        input_check,
                        output: None,
                        output_check: Vec::new(),
                        mocked: "real".into(),
                    });
                    return Ok(Answer::Real(true));
                }
                UnmockedMode::Error | UnmockedMode::Real => {
                    return Err(Self::fail(
                        &mut state,
                        codes::UNMOCKED,
                        format!(
                            "effect `{key}` ({capability_key}) has no mock{}",
                            if self.setup.unmocked == UnmockedMode::Real {
                                ", and it may have side effects"
                            } else {
                                ""
                            }
                        ),
                    ));
                }
            },
        };
        let (output, output_check) = match &answer {
            Answer::Output(value) => (
                Some(value.clone()),
                capability
                    .and_then(|capability| capability.output_schema.as_ref())
                    .map(|schema| schema::check(schema, value))
                    .unwrap_or_default(),
            ),
            Answer::Error(error) => (
                Some(json!({ "error": serde_json::to_value(error).unwrap_or(Value::Null) })),
                Vec::new(),
            ),
            Answer::Real(_) | Answer::UnderWay(_) => (None, Vec::new()),
        };
        state.trace.push(DryRunTraceEntry {
            key,
            kind: kind.into(),
            iteration,
            input,
            input_check,
            output,
            output_check,
            mocked: mocked.into(),
        });
        Ok(answer)
    }

    fn signal_answer(&self, signal_id: &str) -> Result<Option<RuntimeInputState>, String> {
        let mut state = self.lock();
        let Some(signal) = state.signals.get(signal_id).cloned() else {
            return Ok(None);
        };
        if let Some(answer) = signal.answer {
            return Ok(Some(answer));
        }
        let (raw_value, mocked) = match self.setup.mocks.get(&signal.key).map(classify) {
            Some(Mock::Value(value)) => (value.clone(), "value"),
            Some(Mock::Fn) => {
                return Err(Self::fail(
                    &mut state,
                    codes::BAD_MOCK,
                    function_mock_refused(&signal.key),
                ));
            }
            // A wait fails one way only: no answer by its deadline. That mock closes it as
            // expired, as the deadline does, and the run sees `WAIT_TIMEOUT`.
            Some(Mock::Error(error))
                if error.get("code").and_then(Value::as_str) == Some(WAIT_TIMEOUT) =>
            {
                let expired = RuntimeInputState::Closed("expired".into());
                if let Some(stored) = state.signals.get_mut(signal_id) {
                    stored.answer = Some(expired.clone());
                }
                state.trace.push(DryRunTraceEntry {
                    key: signal.key,
                    kind: signal.kind.into(),
                    iteration: signal.iteration,
                    input: signal.request,
                    input_check: Vec::new(),
                    output: None,
                    output_check: Vec::new(),
                    mocked: "timeout".into(),
                });
                return Ok(Some(expired));
            }
            Some(Mock::Error(_)) => {
                return Err(Self::fail(
                    &mut state,
                    codes::BAD_MOCK,
                    format!(
                        "`{}` is a wait for an {}: its mock is the answer, or \
                         {{\"error\": {{\"code\": \"{WAIT_TIMEOUT}\"}}}} to time it out",
                        signal.key,
                        if signal.kind == "action" {
                            "action"
                        } else {
                            "answer"
                        }
                    ),
                ));
            }
            None if self.setup.unmocked == UnmockedMode::Synthesize => (
                signal
                    .response_schema
                    .as_ref()
                    .map(schema::synthesize)
                    .unwrap_or_else(|| json!({})),
                "synthesized",
            ),
            None => {
                return Err(Self::fail(
                    &mut state,
                    codes::UNMOCKED,
                    format!("{} `{}` has no mock", signal.kind, signal.key),
                ));
            }
        };
        let (value, note, answered_by, accepted_at) = unwrap_signal_mock(raw_value, state.clock_ms);
        let output_check = signal
            .response_schema
            .as_ref()
            .map(|schema| schema::check(schema, &value))
            .unwrap_or_default();
        let bytes = serde_json::to_vec(&value).map_err(|error| error.to_string())?;
        let accepted = AcceptedInput {
            payload: bytes,
            note,
            answered_by,
            accepted_at,
        };
        if let Some(stored) = state.signals.get_mut(signal_id) {
            stored.answer = Some(RuntimeInputState::Accepted(accepted.clone()));
        }
        state.trace.push(DryRunTraceEntry {
            key: signal.key,
            kind: signal.kind.into(),
            iteration: signal.iteration,
            input: signal.request,
            input_check: Vec::new(),
            output: Some(value),
            output_check,
            mocked: mocked.into(),
        });
        Ok(Some(RuntimeInputState::Accepted(accepted)))
    }
}

#[async_trait::async_trait]
impl RuntimeHost for DryRunHost {
    fn instance_id(&self) -> Result<String, String> {
        self.call.instance_id()
    }
    fn run_state_override(&self) -> Option<Arc<dyn crate::run_state_host::RunStateHost>> {
        self.call.run_state_override()
    }
    fn blob_host_override(&self) -> Option<Arc<dyn crate::blob_host::BlobHost>> {
        Some(Arc::clone(&self.blobs))
    }
    fn standalone_control(&self) -> Option<crate::api_launches::StandaloneControl> {
        self.call.standalone_control()
    }
    async fn custom_event(&self, kind: String, payload: Vec<u8>) -> Result<(), String> {
        self.observe(&kind, &payload);
        self.call.custom_event(kind, payload).await
    }
    /// No breakpoint stops a dry run.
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
        let step_id = descriptor
            .get("step_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let kind = if descriptor
            .get("action_key")
            .is_some_and(|key| !key.is_null())
        {
            "action"
        } else {
            "signal"
        };
        let response_schema = descriptor
            .get("response_schema")
            .and_then(response_json_schema);
        let mut state = self.lock();
        let key = self.key_of(&state, &step_id);
        let iteration = state
            .current
            .as_ref()
            .filter(|current| current.step_id == step_id)
            .and_then(|current| current.iteration);
        let mut request = descriptor;
        if let Value::Object(object) = &mut request {
            object.remove("signal_id");
            object.remove("type");
        }
        state.signals.entry(signal_id).or_insert(Signal {
            key,
            iteration,
            kind,
            request,
            response_schema,
            answer: None,
        });
        Ok(())
    }
    async fn poll_input(&self, signal_id: String) -> Result<RuntimeInputState, String> {
        match self.signal_answer(&signal_id)? {
            Some(state) => Ok(state),
            None => Err(format!("no managed input `{signal_id}` is registered")),
        }
    }
    async fn close_input(&self, signal_id: String) -> Result<RuntimeInputState, String> {
        let answered = self
            .lock()
            .signals
            .get(&signal_id)
            .and_then(|signal| signal.answer.clone());
        Ok(answered.unwrap_or_else(|| RuntimeInputState::Closed("closed".into())))
    }
    async fn get_checkpoint(&self, checkpoint_id: String) -> Result<Option<Vec<u8>>, String> {
        self.call.get_checkpoint(checkpoint_id).await
    }
    async fn has_checkpoints(&self) -> Result<Option<bool>, String> {
        self.call.has_checkpoints().await
    }
    async fn checkpoint(
        &self,
        checkpoint_id: String,
        state: Vec<u8>,
    ) -> Result<RuntimeCheckpointResult, String> {
        self.call.checkpoint(checkpoint_id, state).await
    }
    async fn handle_checkpoint_signal(
        &self,
        signal_type: String,
        command_id: String,
    ) -> Result<bool, String> {
        self.call
            .handle_checkpoint_signal(signal_type, command_id)
            .await
    }
    async fn record_retry_attempt(
        &self,
        checkpoint_id: String,
        attempt_number: u32,
        error_message: Option<String>,
    ) -> Result<(), String> {
        self.call
            .record_retry_attempt(checkpoint_id, attempt_number, error_message)
            .await
    }
    /// The wait ends at once: the checkpoint is kept and the clock moves on.
    async fn durable_sleep_checkpoint(
        &self,
        checkpoint_id: String,
        state: Vec<u8>,
        ms: u64,
    ) -> Result<(), String> {
        self.call.checkpoint(checkpoint_id, state).await?;
        let mut current = self.lock();
        current.clock_ms = current.clock_ms.saturating_add(ms);
        Ok(())
    }
    fn now_ms(&self) -> Result<u64, String> {
        Ok(self.lock().clock_ms)
    }
    fn virtual_sleep(&self, ms: u64) -> bool {
        let mut state = self.lock();
        state.clock_ms = state.clock_ms.saturating_add(ms);
        true
    }
    fn is_dry_run(&self) -> bool {
        true
    }
    async fn dry_run_answer(&self, request: AnswerRequest) -> Result<Answer, String> {
        self.answer(request)
    }

    fn dry_run_instance_wait(
        &self,
        wait_id: &str,
        request: Option<&crate::instance_wait_host::InstanceWaitRequest>,
    ) -> Option<
        Result<
            crate::instance_wait_host::InstanceWaitPoll,
            crate::instance_wait_host::InstanceWaitError,
        >,
    > {
        Some(self.instance_wait(wait_id, request))
    }
}

impl DryRunHost {
    /// Settle a WaitForInstances wait from the mock under the waiting step's
    /// key. The mock is what the wait observed:
    /// - `{"finished": [{instanceId?, status?, output?, error?}], "resolution"?, "remaining"?}`,
    ///   the step's own output shape (a missing `instanceId` is the request's
    ///   in order; `status` defaults to `completed`);
    /// - an array: one output per waited-on run, in the request's order;
    /// - any other value: every run completed with that output;
    /// - `{"error": {code, message}}`: the wait fails with that wait error.
    fn instance_wait(
        &self,
        wait_id: &str,
        request: Option<&crate::instance_wait_host::InstanceWaitRequest>,
    ) -> Result<
        crate::instance_wait_host::InstanceWaitPoll,
        crate::instance_wait_host::InstanceWaitError,
    > {
        use crate::instance_wait_host::{
            InstanceWaitError, InstanceWaitErrorCode, InstanceWaitOutcome, InstanceWaitPoll,
            InstanceWaitResolution, InstanceWaitStatus,
        };
        let mut state = self.lock();
        if let Some(poll) = state.waits.get(wait_id) {
            return Ok(poll.clone());
        }
        let Some(request) = request else {
            return Err(InstanceWaitError::new(
                InstanceWaitErrorCode::NotFound,
                "the dry run registered no such wait",
            ));
        };
        let (key, iteration) = match &state.current {
            Some(current) => (current.key.clone(), current.iteration),
            None => (String::new(), None),
        };
        let input = serde_json::to_value(request).unwrap_or(Value::Null);
        let bad = |state: &mut State, message: String| {
            InstanceWaitError::new(
                InstanceWaitErrorCode::Invalid,
                Self::fail(state, codes::BAD_MOCK, message),
            )
        };
        let (observed, mocked) = match self.setup.mocks.get(&key).map(classify) {
            Some(Mock::Value(value)) => (value.clone(), "value"),
            Some(Mock::Fn) => return Err(bad(&mut state, function_mock_refused(&key))),
            Some(Mock::Error(error)) => {
                let code = error
                    .get("code")
                    .cloned()
                    .and_then(|code| serde_json::from_value::<InstanceWaitErrorCode>(code).ok())
                    .unwrap_or(InstanceWaitErrorCode::Invalid);
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("mocked wait error")
                    .to_owned();
                state.trace.push(DryRunTraceEntry {
                    key,
                    kind: "wait-instances".into(),
                    iteration,
                    input,
                    input_check: Vec::new(),
                    output: Some(json!({ "error": Value::Object(error.clone()) })),
                    output_check: Vec::new(),
                    mocked: "error".into(),
                });
                return Err(InstanceWaitError::new(code, message));
            }
            None if self.setup.unmocked == UnmockedMode::Synthesize => (Value::Null, "synthesized"),
            None => {
                let message = Self::fail(
                    &mut state,
                    codes::UNMOCKED,
                    format!("wait-instances `{key}` has no mock"),
                );
                return Err(InstanceWaitError::new(
                    InstanceWaitErrorCode::Invalid,
                    message,
                ));
            }
        };

        let ids = &request.instance_ids;
        let clock = state.clock_ms;
        let outcome = |index: usize, entry: &Value| -> Result<InstanceWaitOutcome, String> {
            let object = entry.as_object();
            let field = |name: &str| object.and_then(|o| o.get(name));
            let explicit = object.is_some_and(|o| {
                o.contains_key("status") || o.contains_key("output") || o.contains_key("error")
            });
            let instance_id = field("instanceId")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| ids.get(index).cloned())
                .ok_or_else(|| format!("finished[{index}] names no instance"))?;
            let status = match field("status") {
                Some(status) => serde_json::from_value::<InstanceWaitStatus>(status.clone())
                    .map_err(|e| format!("finished[{index}].status: {e}"))?,
                None => InstanceWaitStatus::Completed,
            };
            let (output, error) = if explicit {
                (field("output").cloned(), field("error").cloned())
            } else {
                (Some(entry.clone()), None)
            };
            let bytes =
                |value: Option<Value>| value.map(|v| serde_json::to_vec(&v).unwrap_or_default());
            let output = bytes(output);
            Ok(InstanceWaitOutcome {
                instance_id,
                status,
                finished_at_ms: Some(clock),
                output_bytes: output.as_ref().map(|o| o.len() as u64),
                output,
                output_omitted: false,
                error: bytes(error),
                error_omitted: false,
            })
        };
        let built: Result<InstanceWaitPoll, String> = (|| {
            let finished_entries: Vec<Value> = match &observed {
                Value::Object(o) if o.contains_key("finished") => o
                    .get("finished")
                    .and_then(Value::as_array)
                    .cloned()
                    .ok_or("`finished` must be an array")?,
                Value::Array(items) => items.clone(),
                other => vec![other.clone(); ids.len()],
            };
            let mut finished = Vec::with_capacity(finished_entries.len());
            for (index, entry) in finished_entries.iter().enumerate() {
                finished.push(outcome(index, entry)?);
            }
            let object = observed.as_object();
            let remaining = match object.and_then(|o| o.get("remaining")) {
                Some(remaining) => serde_json::from_value(remaining.clone())
                    .map_err(|e| format!("remaining: {e}"))?,
                None => ids
                    .iter()
                    .filter(|id| !finished.iter().any(|f| &f.instance_id == *id))
                    .cloned()
                    .collect(),
            };
            let resolution = match object.and_then(|o| o.get("resolution")) {
                Some(resolution) => {
                    serde_json::from_value::<InstanceWaitResolution>(resolution.clone())
                        .map_err(|e| format!("resolution: {e}"))?
                }
                None => InstanceWaitResolution::Satisfied,
            };
            Ok(InstanceWaitPoll {
                mode: request.mode,
                resolution: Some(resolution),
                finished,
                remaining,
                deadline_ms: request.deadline_ms,
            })
        })();
        let poll = match built {
            Ok(poll) => poll,
            Err(error) => {
                return Err(bad(&mut state, format!("the mock of `{key}`: {error}")));
            }
        };
        state.trace.push(DryRunTraceEntry {
            key,
            kind: "wait-instances".into(),
            iteration,
            input,
            input_check: Vec::new(),
            output: serde_json::to_value(&poll).ok(),
            output_check: Vec::new(),
            mocked: mocked.into(),
        });
        state.waits.insert(wait_id.to_owned(), poll.clone());
        Ok(poll)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(mocks: Value, unmocked: UnmockedMode) -> DryRunHost {
        let mut capabilities = BTreeMap::new();
        capabilities.insert(
            "shop/get-order".to_owned(),
            DryRunCapability {
                input_schema: Some(json!({
                    "type": "object", "required": ["id"],
                    "properties": {"id": {"type": "string"}}
                })),
                output_schema: Some(json!({
                    "type": "object", "required": ["total"],
                    "properties": {"total": {"type": "number"}}
                })),
                example_output: None,
                has_side_effects: false,
            },
        );
        DryRunHost::new(
            DryRunSetup {
                mocks: mocks.as_object().cloned().unwrap_or_default(),
                clock_ms: 1_000,
                unmocked,
                capabilities,
                child_workflows: BTreeMap::from([("embed".into(), "child-wf".into())]),
                blob_fixtures: BTreeMap::new(),
            },
            None,
            crate::api_launches::StandaloneControl::Denied,
        )
    }

    async fn start(host: &DryRunHost, step: &str, ty: &str, scope: Value, indices: Value) {
        let payload = json!({"step_id": step, "step_type": ty, "scope_id": scope,
                             "loop_indices": indices});
        host.custom_event(
            "step_debug_start".into(),
            serde_json::to_vec(&payload).unwrap(),
        )
        .await
        .unwrap();
    }

    fn call(input: Value) -> AnswerRequest {
        AnswerRequest {
            agent_id: "shop".into(),
            capability_id: "get-order".into(),
            input,
            step: None,
        }
    }

    /// A call that names its step, as the runtime makes one.
    fn call_in(step: &str, scope: Option<&str>, indices: &[u32], input: Value) -> AnswerRequest {
        AnswerRequest {
            step: Some(runtara_workflow_api::dry_run::AnswerStep {
                step_id: step.into(),
                step_type: "Agent".into(),
                scope_id: scope.map(str::to_owned),
                loop_indices: indices.to_vec(),
            }),
            ..call(input)
        }
    }

    #[tokio::test]
    async fn a_call_is_keyed_by_the_step_it_names() {
        let host = host(
            json!({"a": {"total": 1}, "b": {"total": 2}, "child-wf/c": {"total": 3}}),
            UnmockedMode::Error,
        );
        // Started together: both steps have started before either call.
        start(&host, "a", "Agent", Value::Null, json!([])).await;
        start(&host, "b", "Agent", Value::Null, json!([])).await;
        let b = host.dry_run_answer(call_in("b", None, &[], json!({"id": "x"})));
        let a = host.dry_run_answer(call_in("a", None, &[], json!({"id": "x"})));
        assert_eq!(b.await.unwrap(), Answer::Output(json!({"total": 2})));
        assert_eq!(a.await.unwrap(), Answer::Output(json!({"total": 1})));
        // Inside an embedded child, by the call's pass.
        start(&host, "embed", "EmbedWorkflow", Value::Null, json!([])).await;
        start(&host, "c", "Agent", json!("embed~2"), json!([2])).await;
        let c = host
            .dry_run_answer(call_in("c", Some("embed~2"), &[2], json!({"id": "x"})))
            .await
            .unwrap();
        assert_eq!(c, Answer::Output(json!({"total": 3})));
        let trace = host.trace();
        assert_eq!(
            trace.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(),
            ["b", "a", "child-wf/c"]
        );
        assert_eq!(trace[2].iteration, Some(2));
    }

    #[tokio::test]
    async fn an_unmocked_call_without_side_effects_runs_for_real() {
        let host = host(json!({}), UnmockedMode::Real);
        start(&host, "fetch", "Agent", Value::Null, json!([])).await;
        let answer = host
            .dry_run_answer(call_in("fetch", None, &[], json!({"id": "x"})))
            .await
            .unwrap();
        assert_eq!(answer, Answer::Real(true));
        assert_eq!(host.trace()[0].mocked, "real");
        assert!(host.is_dry_run());
    }

    #[tokio::test]
    async fn a_value_mock_answers_under_the_calling_step() {
        let host = host(json!({"fetch": {"total": 3}}), UnmockedMode::Error);
        start(&host, "fetch", "Agent", Value::Null, json!([])).await;
        let answer = host
            .dry_run_answer(call(json!({"id": "o-1", "_connection": {"id": "c"}})))
            .await
            .unwrap();
        assert_eq!(answer, Answer::Output(json!({"total": 3})));
        let trace = host.trace();
        assert_eq!(trace.len(), 1);
        assert_eq!(trace[0].key, "fetch");
        assert_eq!(trace[0].input, json!({"id": "o-1"}));
        assert!(trace[0].input_check.is_empty() && trace[0].output_check.is_empty());
        assert_eq!(trace[0].mocked, "value");
    }

    #[tokio::test]
    async fn a_function_mock_is_refused() {
        let host = host(
            json!({"fetch": {"fn": "(fn [input] {:total (count (:id input))})"}}),
            UnmockedMode::Error,
        );
        start(&host, "fetch", "Agent", Value::Null, json!([])).await;
        let refused = host
            .dry_run_answer(call(json!({"id": "abc"})))
            .await
            .unwrap_err();
        assert!(refused.contains("fixed value"), "{refused}");
    }

    #[tokio::test]
    async fn effects_in_an_embedded_child_carry_its_id() {
        let host = host(json!({"child-wf/fetch": {"total": 1}}), UnmockedMode::Error);
        start(&host, "embed", "EmbedWorkflow", Value::Null, json!([])).await;
        start(&host, "fetch", "Agent", json!("embed"), json!([])).await;
        host.dry_run_answer(call(json!({"id": "x"}))).await.unwrap();
        assert_eq!(host.trace()[0].key, "child-wf/fetch");
        // Back in the root, the child is left.
        start(&host, "after", "Agent", Value::Null, json!([])).await;
        assert!(host.dry_run_answer(call(json!({"id": "x"}))).await.is_err());
        assert_eq!(host.failure().unwrap().code, codes::UNMOCKED);
    }

    #[tokio::test]
    async fn mismatches_are_reported_not_failed() {
        let host = host(json!({"fetch": {"total": "lots"}}), UnmockedMode::Error);
        start(&host, "fetch", "Agent", Value::Null, json!([])).await;
        host.dry_run_answer(call(json!({"id": 5}))).await.unwrap();
        let entry = &host.trace()[0];
        assert_eq!(entry.input_check, ["$.id: expected string, got integer"]);
        assert_eq!(entry.output_check, ["$.total: expected number, got string"]);
        assert!(host.failure().is_none());
    }

    #[tokio::test]
    async fn an_error_mock_is_the_agents_error() {
        let host = host(
            json!({"fetch": {"error": {"code": "NOT_FOUND", "message": "gone"}}}),
            UnmockedMode::Error,
        );
        start(&host, "fetch", "Agent", Value::Null, json!([])).await;
        let Answer::Error(error) = host.dry_run_answer(call(json!({"id": "x"}))).await.unwrap()
        else {
            panic!("an error");
        };
        assert_eq!((error.code.as_str(), error.retryable), ("NOT_FOUND", false));
    }

    #[tokio::test]
    async fn an_unmocked_call_is_synthesized_when_asked() {
        let host = host(json!({}), UnmockedMode::Synthesize);
        start(&host, "fetch", "Agent", Value::Null, json!([])).await;
        let answer = host.dry_run_answer(call(json!({"id": "x"}))).await.unwrap();
        assert_eq!(answer, Answer::Output(json!({"total": 0.0})));
        assert_eq!(host.trace()[0].mocked, "synthesized");
    }

    #[tokio::test]
    async fn a_signal_takes_its_mock_and_waits_end_at_once() {
        let host = host(json!({"approve": {"ok": true}}), UnmockedMode::Error);
        start(&host, "approve", "WaitForSignal", Value::Null, json!([])).await;
        let descriptor = json!({"type": "external_input_requested", "signal_id": "s-1",
                                "step_id": "approve", "action_key": null,
                                "response_schema": {"ok": {"type": "boolean", "required": true}}});
        host.register_input(serde_json::to_vec(&descriptor).unwrap(), Some(5))
            .await
            .unwrap();
        let read = host.poll_input("s-1".into()).await.unwrap();
        assert_eq!(
            read,
            RuntimeInputState::Accepted(AcceptedInput {
                payload: br#"{"ok":true}"#.to_vec(),
                note: None,
                answered_by: None,
                accepted_at: Some("1970-01-01T00:00:01Z".into()),
            })
        );
        let entry = &host.trace()[0];
        assert_eq!(
            (entry.key.as_str(), entry.kind.as_str()),
            ("approve", "signal")
        );
        assert!(entry.output_check.is_empty());

        assert_eq!(host.now_ms().unwrap(), 1_000);
        assert!(host.virtual_sleep(500));
        assert_eq!(host.now_ms().unwrap(), 1_500);
        host.advance_clock_to(1_200);
        assert_eq!(host.now_ms().unwrap(), 1_500);
    }

    #[tokio::test]
    async fn a_signal_meta_envelope_is_stripped_before_schema_check() {
        let meta_host = host(
            json!({
                "approve": {
                    "__meta": {
                        "note": "looks good",
                        "answeredBy": {"id": "user-1", "name": "Alice", "email": "alice@example.com"}
                    },
                    "value": {"ok": true}
                }
            }),
            UnmockedMode::Error,
        );
        start(
            &meta_host,
            "approve",
            "WaitForSignal",
            Value::Null,
            json!([]),
        )
        .await;
        let descriptor = json!({
            "type": "external_input_requested",
            "signal_id": "s-1",
            "step_id": "approve",
            "action_key": null,
            "response_schema": {"ok": {"type": "boolean", "required": true}}
        });
        meta_host
            .register_input(serde_json::to_vec(&descriptor).unwrap(), Some(5))
            .await
            .unwrap();
        let read = meta_host.poll_input("s-1".into()).await.unwrap();
        assert_eq!(
            read,
            RuntimeInputState::Accepted(AcceptedInput {
                payload: br#"{"ok":true}"#.to_vec(),
                note: Some("looks good".into()),
                answered_by: Some(InputActor {
                    id: "user-1".into(),
                    name: Some("Alice".into()),
                    email: Some("alice@example.com".into()),
                }),
                accepted_at: Some("1970-01-01T00:00:01Z".into()),
            })
        );
        let meta_entry = &meta_host.trace()[0];
        assert_eq!(meta_entry.output, Some(json!({"ok": true})));
        assert!(meta_entry.output_check.is_empty());
    }

    #[tokio::test]
    async fn dry_run_blob_host_serves_fixtures_and_denies_live_side_effects() {
        use crate::blob_host::BlobContext;
        use runtara_workflow_api::{BlobFromS3Request, BlobPdfOperation, BlobPdfRequest};

        let mut fixtures = BTreeMap::new();
        fixtures.insert(
            "blob_00000000000000000000000000000000".into(),
            DryRunBlobFixture {
                filename: Some("invoice.pdf".into()),
                content_type: "application/pdf".into(),
                size_bytes: Some(128),
                sha256: Some("a".repeat(64)),
                content_text: Some("Total: $42.00".into()),
                content_base64: None,
            },
        );
        let host = DryRunHost::new(
            DryRunSetup {
                blob_fixtures: fixtures,
                ..DryRunSetup::default()
            },
            None,
            crate::api_launches::StandaloneControl::Denied,
        );
        let blob_host = host
            .blob_host_override()
            .expect("dry-run provides blob override");
        let ctx = BlobContext {
            tenant_id: "tenant-a".into(),
            instance_id: Some("dry-1".into()),
        };

        let meta = blob_host
            .meta(&ctx, "blob_00000000000000000000000000000000")
            .await
            .unwrap();
        assert_eq!(meta.filename.as_deref(), Some("invoice.pdf"));
        assert_eq!(meta.size_bytes, 128);

        let extracted = blob_host
            .pdf(
                &ctx,
                BlobPdfRequest {
                    blob_id: "blob_00000000000000000000000000000000".into(),
                    operation: BlobPdfOperation::ExtractText {
                        start_page: None,
                        end_page: None,
                    },
                },
            )
            .await
            .unwrap();
        assert_eq!(extracted.text.as_deref(), Some("Total: $42.00"));

        // Live S3/HTTP/AI operations are refused cleanly without touching production.
        let err = blob_host
            .from_s3(
                &ctx,
                BlobFromS3Request {
                    connection_id: "conn-1".into(),
                    bucket: "b".into(),
                    key: "k".into(),
                    filename: None,
                    content_type: None,
                    max_bytes: None,
                    idempotency_key: None,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.code.http_status(), 403);
    }
}

//! Authoritative lifecycle for external inputs, independent of debug events.
//!
//! All mutations serialize with root lifecycle transitions, invocation fences,
//! and raw signal writes. Accepted bytes are retained until instance deletion.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::invocations::InvocationLease;

/// Host-derived authority; guest code never selects its tenant or fence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputAuthority {
    /// A root without an invocation lease. Invalid once a lease exists.
    Root {
        /// Trusted tenant identity.
        tenant_id: String,
        /// Trusted root instance identity.
        instance_id: String,
    },
    /// Root IO under an exact active execution lease.
    LeasedRoot(InvocationLease),
}

impl InputAuthority {
    /// Tenant owning this execution.
    pub fn tenant_id(&self) -> &str {
        match self {
            Self::Root { tenant_id, .. } => tenant_id,
            Self::LeasedRoot(lease) => &lease.tenant_id,
        }
    }

    /// Root instance owning this execution.
    pub fn instance_id(&self) -> &str {
        match self {
            Self::Root { instance_id, .. } => instance_id,
            Self::LeasedRoot(lease) => &lease.instance_id,
        }
    }
}

/// The name a wait step's metadata gives it, unless it is the placeholder a
/// step without a name carries (`Unnamed`).
pub fn named_step(metadata: &Value) -> Option<&str> {
    metadata
        .get("step_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty() && !name.eq_ignore_ascii_case("unnamed"))
}

/// An action key as a person reads it: `large_order_approval` is
/// "Large order approval".
pub fn humanize_action_key(key: &str) -> Option<String> {
    let words: Vec<&str> = key
        .split(|c: char| c == '_' || c == '-' || c == '.' || c == '/' || c.is_whitespace())
        .filter(|word| !word.is_empty())
        .collect();
    let mut title = words.join(" ").to_lowercase();
    let first = title.chars().next()?;
    title.replace_range(..first.len_utf8(), &first.to_uppercase().to_string());
    Some(title)
}

/// What an open request is titled by, from its metadata: its wait step's own
/// name, the tool it asks about, or its action key made readable. `None` when
/// none of them names it, for the caller to fall back to its workflow.
pub fn action_title(metadata: &Value) -> Option<String> {
    named_step(metadata)
        .map(str::to_owned)
        .or_else(|| {
            metadata
                .get("tool_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            metadata
                .get("action_key")
                .and_then(Value::as_str)
                .and_then(humanize_action_key)
        })
}

/// Maximum character length allowed on a human decision note.
pub const MAX_INPUT_NOTE_CHARS: usize = 2000;

/// Immutable facts supplied when a logical wait first becomes available.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InputRequestSpec {
    /// Full compiler-qualified deterministic wait identity, stable on replay.
    pub signal_id: String,
    /// The wait's response schema, not the workflow startup schema.
    pub response_schema: Option<Value>,
    /// Step/tool presentation, action key, correlation and context.
    pub metadata: Value,
    /// Original absolute deadline in persistence time; replay cannot move it.
    /// Hosts rebase guest deadlines with [`persistence_deadline_ms`] first.
    pub deadline: Option<DateTime<Utc>>,
    /// Behavior when `deadline` elapses without an answer (`fail` or `remind`).
    #[serde(default)]
    pub on_timeout: runtara_dsl::ActionTimeoutBehavior,
}

impl InputRequestSpec {
    /// Decode the compiler's existing wait descriptor at a trusted host boundary.
    /// Ownership is deliberately absent from this guest-provided structure.
    pub fn from_descriptor(descriptor: &[u8], deadline_ms: Option<u64>) -> InputResult<Self> {
        let metadata: Value =
            serde_json::from_slice(descriptor).map_err(|_| InputError::InvalidRequest)?;
        let signal_id = metadata
            .get("signal_id")
            .and_then(Value::as_str)
            .ok_or(InputError::InvalidRequest)?
            .to_owned();
        let deadline = deadline_ms
            .map(|ms| {
                i64::try_from(ms)
                    .ok()
                    .and_then(DateTime::from_timestamp_millis)
                    .ok_or(InputError::InvalidRequest)
            })
            .transpose()?;
        let on_timeout = match metadata.get("on_timeout").and_then(Value::as_str) {
            Some("remind") => runtara_dsl::ActionTimeoutBehavior::Remind,
            _ => runtara_dsl::ActionTimeoutBehavior::Fail,
        };
        let spec = Self {
            signal_id,
            response_schema: metadata
                .get("response_schema")
                .filter(|schema| !schema.is_null())
                .cloned(),
            metadata,
            deadline,
            on_timeout,
        };
        spec.validate()?;
        Ok(spec)
    }

    /// Validate identities before persisting a request.
    pub fn validate(&self) -> InputResult<()> {
        if self.signal_id.is_empty()
            || self.signal_id.len() > 65_536
            || self.signal_id.contains('\0')
            || !self.metadata.is_object()
        {
            return Err(InputError::InvalidRequest);
        }
        Ok(())
    }

    /// Bounded index key. Stores also compare the full signal to detect collision.
    pub fn request_id(&self, instance_id: &str) -> String {
        request_id(instance_id, &self.signal_id)
    }
}

/// Rebase a guest deadline minted from the host clock onto persistence time.
///
/// Expiry is decided by persistence, so the remaining budget measured on the
/// guest's own clock is re-anchored at persistence `now`. Skew between the host
/// and the database therefore cannot shorten, lengthen or pre-expire a wait.
/// Registration replay keeps the first stored deadline regardless.
pub async fn persistence_deadline_ms(
    inputs: &dyn InputRequests,
    deadline_ms: Option<u64>,
    host_now_ms: u64,
) -> InputResult<Option<u64>> {
    let Some(deadline_ms) = deadline_ms else {
        return Ok(None);
    };
    let now = u64::try_from(inputs.input_clock().await?.timestamp_millis())
        .map_err(|_| InputError::Storage("persistence clock before epoch".into()))?;
    Ok(Some(
        now.saturating_add(deadline_ms.saturating_sub(host_now_ms)),
    ))
}

/// Stable bounded key for a full wait identity, scoped to one instance.
pub fn request_id(instance_id: &str, signal_id: &str) -> String {
    runtara_dsl::decision_request_id(instance_id, signal_id)
}

/// Why an unanswered request can no longer accept input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputClosure {
    /// Its original deadline elapsed.
    Expired,
    /// Its owner left the wait without a response.
    Abandoned,
    /// Its root execution became terminal.
    InstanceTerminated,
}

impl InputClosure {
    /// Stable transport reason, independent of presentation/debug formatting.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Expired => "expired",
            Self::Abandoned => "abandoned",
            Self::InstanceTerminated => "instance_terminated",
        }
    }
}

/// Stable successful outcome, replayable after root termination.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputReceipt {
    /// Stable receipt identity allocated once by persistence.
    pub receipt_id: String,
    /// Caller operation identity, unique within the tenant-owned instance.
    pub operation_id: String,
    /// Bounded request identity.
    pub request_id: String,
    /// Persistence acceptance timestamp.
    pub accepted_at: DateTime<Utc>,
    /// Canonical immutable response bytes. Never log these bytes.
    pub payload: Vec<u8>,
    /// Canonical trusted submission context. Internal persistence data, never
    /// include this or the accepted payload in a public acknowledgement DTO.
    pub acceptance_context: Option<Vec<u8>>,
    /// Optional human note persisted with the decision answer (<= 2000 chars).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// User/actor identifier persisted with the decision answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_by: Option<String>,
}

/// Durable batch submission receipt for tenant-scoped `operationId` idempotency.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputBatchReceipt {
    /// Tenant owning this batch operation.
    pub tenant_id: String,
    /// Caller batch operation identity.
    pub operation_id: String,
    /// Canonical SHA-256 hex digest of the normalized batch request.
    pub request_hash: String,
    /// Serialized `AnswerManyResult` JSON returned to the caller.
    pub response_json: Value,
    /// Persistence creation timestamp.
    pub created_at: DateTime<Utc>,
}

/// Retry identity for a trusted adapter that enriches a caller's payload.
/// Its canonical bytes include the original caller payload, principal and
/// source scope; mutable enrichment is deliberately excluded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputAcceptanceContext(Vec<u8>);

impl InputAcceptanceContext {
    /// Build only after authorizing the current source scope and principal.
    /// Never populate these fields from an unverified guest identity.
    pub fn new(
        source: &str,
        principal: &str,
        scope: &Value,
        caller_payload: &Value,
    ) -> InputResult<Self> {
        validate_operation_id(source)?;
        if principal.is_empty()
            || principal.len() > 1024
            || principal.chars().any(char::is_control)
            || !scope.is_object()
        {
            return Err(InputError::InvalidRequest);
        }
        Ok(Self(canonical_payload(&serde_json::json!({
            "source": source, "principal": principal, "scope": scope, "caller_payload": caller_payload,
        }))))
    }

    /// Immutable canonical representation for atomic persistence.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// Content to compare on replay. Contextual retries compare the original caller
/// intent, not an effective payload recomputed from mutable defaults.
pub enum InputReplayIdentity<'a> {
    /// Ordinary direct response, with canonical effective payload bytes.
    Payload(&'a [u8]),
    /// Trusted adapter context, including canonical original caller payload.
    Context(&'a [u8]),
}

impl InputReplayIdentity<'_> {
    /// Enriching adapter transitions conflict: a direct response cannot replay
    /// control's context by guessing its effective payload. User attribution
    /// does not enrich a direct response, so its payload retry stays compatible.
    pub fn matches(&self, receipt: &InputReceipt) -> bool {
        match self {
            Self::Payload(payload) => {
                receipt.payload == *payload
                    && receipt
                        .acceptance_context
                        .as_deref()
                        .is_none_or(is_user_attribution)
            }
            Self::Context(context) => receipt.acceptance_context.as_deref() == Some(*context),
        }
    }
}

// User attribution records who first acted without changing the direct-response
// retry contract. Unlike control adapters, it never enriches the payload.
fn is_user_attribution(context: &[u8]) -> bool {
    serde_json::from_slice::<Value>(context)
        .ok()
        .is_some_and(|context| context["source"] == "user")
}

fn principal_of_user_attribution(context: &[u8]) -> Option<String> {
    let parsed: Value = serde_json::from_slice(context).ok()?;
    if parsed["source"] == "user" {
        parsed["principal"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    } else {
        None
    }
}

/// Durable request state. Accepted is final; consumption does not reopen it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum InputState {
    /// Awaiting input, subject to root/owner/deadline eligibility.
    Open,
    /// One response committed durably.
    Accepted {
        /// Original acceptance outcome.
        receipt: InputReceipt,
    },
    /// Resolved without a response.
    Closed {
        /// Reason acceptance is no longer possible.
        reason: InputClosure,
        /// Persistence closure timestamp.
        closed_at: DateTime<Utc>,
    },
}

/// Durable request plus immutable metadata and current lifecycle state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InputRequest {
    /// Tenant ownership, resolved by the host.
    pub tenant_id: String,
    /// Root instance identity.
    pub instance_id: String,
    /// Bounded index key for the full signal identity.
    pub request_id: String,
    /// Immutable registration facts.
    pub spec: InputRequestSpec,
    /// Persistence registration timestamp, retained on replay.
    pub created_at: DateTime<Utc>,
    /// Authoritative state.
    pub state: InputState,
    /// Retryable notification intent; never implies permission to resume a pause.
    pub wake_pending: bool,
    /// First persistence timestamp at which an overdue `on_timeout = "remind"` wait
    /// passed its deadline without closing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reminded_at: Option<DateTime<Utc>>,
}

impl InputRequest {
    /// Whether this record is open at a persistence timestamp. The caller must
    /// additionally check root and logical invocation eligibility atomically.
    pub fn open_at(&self, now: DateTime<Utc>) -> bool {
        self.state == InputState::Open
            && (self.spec.on_timeout == runtara_dsl::ActionTimeoutBehavior::Remind
                || self.spec.deadline.is_none_or(|at| at > now))
    }

    /// Close only unanswered requests, retaining successful receipts forever.
    pub fn close(&mut self, reason: InputClosure, now: DateTime<Utc>) {
        if self.state == InputState::Open {
            self.state = InputState::Closed {
                reason,
                closed_at: now,
            };
            self.wake_pending = false;
        }
    }
}

/// Normalize and validate an optional decision note (`<= 2000` characters).
pub fn normalize_input_note(note: Option<&str>) -> InputResult<Option<String>> {
    let Some(raw) = note else {
        return Ok(None);
    };
    if raw.chars().count() > MAX_INPUT_NOTE_CHARS {
        return Err(InputError::InvalidRequest);
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed.to_owned()))
    }
}

/// A new response validated against the exact immutable request specification.
/// Private fields prevent adapters from bypassing schema validation.
#[derive(Clone, Debug)]
pub struct ValidatedInputResponse {
    spec: InputRequestSpec,
    operation_id: String,
    payload: Vec<u8>,
    acceptance_context: Option<InputAcceptanceContext>,
    note: Option<String>,
    answered_by: Option<String>,
}

impl ValidatedInputResponse {
    /// Validate a new operation. Receipt replay must precede this operation.
    pub fn new(spec: &InputRequestSpec, operation_id: &str, payload: &Value) -> InputResult<Self> {
        validate_operation_id(operation_id)?;
        if let Some(schema) = &spec.response_schema
            && !runtara_dsl::input_validation::is_empty_schema(schema)
        {
            runtara_dsl::input_validation::validate_inputs(payload, schema)
                .map_err(InputError::InvalidPayload)?;
        }
        Ok(Self {
            spec: spec.clone(),
            operation_id: operation_id.into(),
            payload: canonical_payload(payload),
            acceptance_context: None,
            note: None,
            answered_by: None,
        })
    }

    /// Attach trusted context without weakening effective-payload validation.
    pub fn with_context(mut self, context: &InputAcceptanceContext) -> Self {
        if self.answered_by.is_none() {
            self.answered_by = principal_of_user_attribution(context.as_bytes());
        }
        self.acceptance_context = Some(context.clone());
        self
    }

    /// Attach an optional validated human note (`<= 2000` chars).
    pub fn with_note(mut self, note: Option<&str>) -> InputResult<Self> {
        self.note = normalize_input_note(note)?;
        Ok(self)
    }

    /// Attach an explicit actor identifier (`answered_by`).
    pub fn with_answered_by(mut self, answered_by: Option<String>) -> Self {
        self.answered_by = answered_by.filter(|s| !s.trim().is_empty());
        self
    }

    /// Canonical adapter context committed atomically with acceptance.
    pub fn acceptance_context(&self) -> Option<&[u8]> {
        self.acceptance_context
            .as_ref()
            .map(InputAcceptanceContext::as_bytes)
    }

    /// Validated normalized note persisted with the receipt.
    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    /// Validated actor attribution persisted with the receipt.
    pub fn answered_by(&self) -> Option<&str> {
        self.answered_by.as_deref()
    }

    /// Identity used for the receipt check under the acceptance lock.
    pub fn replay_identity(&self) -> InputReplayIdentity<'_> {
        match self.acceptance_context() {
            Some(context) if is_user_attribution(context) => {
                InputReplayIdentity::Payload(self.payload())
            }
            Some(context) => InputReplayIdentity::Context(context),
            None => InputReplayIdentity::Payload(self.payload()),
        }
    }

    /// Immutable request facts that must still match at acceptance.
    pub fn spec(&self) -> &InputRequestSpec {
        &self.spec
    }

    /// Stable caller identity for retries.
    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }

    /// Validated canonical bytes.
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }
}

/// Validate a bounded opaque caller operation identity.
pub fn validate_operation_id(id: &str) -> InputResult<()> {
    if id.is_empty() || id.len() > 128 || id.chars().any(char::is_control) {
        Err(InputError::InvalidRequest)
    } else {
        Ok(())
    }
}

/// Canonical JSON for idempotency. Sort even when serde's preserve_order feature
/// is enabled elsewhere in the workspace. Arrays and scalar types stay intact.
pub fn canonical_payload(payload: &Value) -> Vec<u8> {
    let mut value = payload.clone();
    value.sort_all_objects();
    serde_json::to_vec(&value).expect("JSON Value always serializes")
}

/// Request discovery page; count and records share the same store snapshot.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct InputRequestPage {
    /// Deterministically ordered actionable requests.
    pub requests: Vec<InputRequest>,
    /// Count before offset/limit over requests, not instances.
    pub total_count: u64,
}

/// Input failures are typed across persistence and transport adapters.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error, serde::Serialize, serde::Deserialize)]
pub enum InputError {
    /// Missing or foreign-owned root/request; deliberately indistinguishable.
    #[error("input request not found")]
    NotFound,
    /// Bad envelope/identity.
    #[error("invalid input request")]
    InvalidRequest,
    /// Invalid response against the registered schema.
    #[error("invalid input response: {0}")]
    InvalidPayload(String),
    /// Immutable metadata or full identity differs on registration.
    #[error("input request identity conflicts with its registration")]
    IdentityConflict,
    /// A request is closed, its deadline elapsed, or its root terminated.
    #[error("input request is no longer active")]
    Inactive,
    /// A different operation already answered this request.
    #[error("input request is already answered")]
    AlreadyAnswered,
    /// An operation identity was previously used for different content/target.
    #[error("input operation identity conflicts with its receipt")]
    OperationConflict,
    /// A guest or old execution does not own this request.
    #[error("input request execution fence rejected")]
    FenceRejected,
    /// A preexisting raw mailbox value conflicts with managed registration.
    #[error("input request address already has a raw signal")]
    RawSignalConflict,
    /// Backend failure, never interpreted as empty discovery or permission.
    #[error("input request storage failed: {0}")]
    Storage(String),
}

/// Result from authoritative input operations.
pub type InputResult<T> = Result<T, InputError>;

/// Atomic managed-input capability. All writers lock the root before requests.
#[async_trait]
pub trait InputRequests: Send + Sync {
    /// Recover at most `limit` parked roots with pending accepted responses.
    /// Uses the same root lock and eligibility check as acceptance/parking;
    /// never shortens a scheduler claim or wakes an explicit pause.
    async fn reconcile_input_wakes(&self, limit: u32) -> InputResult<u64>;

    /// The clock deadlines and expiry are evaluated against.
    async fn input_clock(&self) -> InputResult<DateTime<Utc>> {
        Ok(Utc::now())
    }

    /// Register/replay a logical wait under current execution authority.
    /// Identity is the full signal id plus logical owner; a replay keeps the
    /// first registration's metadata and deadline rather than comparing them.
    async fn register_input(
        &self,
        authority: &InputAuthority,
        spec: &InputRequestSpec,
    ) -> InputResult<InputRequest>;

    /// Authorized retained record lookup, including accepted/closed requests.
    async fn get_input(
        &self,
        tenant: &str,
        instance: &str,
        request: &str,
    ) -> InputResult<InputRequest>;

    /// Cross-instance tenant-scoped lookup by `request_id` (open, accepted, or closed).
    async fn get_input_by_request_id(
        &self,
        tenant: &str,
        request: &str,
    ) -> InputResult<InputRequest>;

    /// Look up a persisted batch idempotency receipt for `(tenant, operation_id)`.
    async fn get_input_batch_receipt(
        &self,
        tenant: &str,
        operation_id: &str,
    ) -> InputResult<Option<InputBatchReceipt>>;

    /// Atomically persist or verify a batch idempotency receipt. Returns `OperationConflict`
    /// if the same `operation_id` was previously recorded with a different `request_hash`.
    async fn save_input_batch_receipt(
        &self,
        receipt: &InputBatchReceipt,
    ) -> InputResult<InputBatchReceipt>;

    /// Fenced guest read. Expire an unanswered request using persistence time
    /// before returning its state; acceptance and this transition arbitrate
    /// under the same lock. Accepted bytes remain readable after the deadline.
    async fn poll_input(
        &self,
        authority: &InputAuthority,
        request: &str,
    ) -> InputResult<InputRequest>;

    /// Lookup and compare a retained receipt before any liveness/schema checks.
    async fn replay_input(
        &self,
        tenant: &str,
        instance: &str,
        request: &str,
        operation: &str,
        identity: InputReplayIdentity<'_>,
    ) -> InputResult<Option<InputReceipt>>;

    /// Accept atomically, rechecking the receipt, immutable spec and eligibility.
    async fn accept_input(
        &self,
        tenant: &str,
        instance: &str,
        response: &ValidatedInputResponse,
    ) -> InputResult<InputReceipt>;

    /// Close under host authority. If acceptance won, return its retained state.
    /// Expired closure only succeeds once persistence time reaches the deadline.
    async fn close_input(
        &self,
        authority: &InputAuthority,
        request: &str,
        reason: InputClosure,
    ) -> InputResult<InputRequest>;

    /// Page actionable requests for authorized roots in one tenant. Empty roots
    /// means an empty page, never an unfiltered tenant scan. Reject foreign or
    /// missing roots rather than treating them as empty.
    async fn list_inputs(
        &self,
        tenant: &str,
        instances: &[String],
        offset: u64,
        limit: u32,
    ) -> InputResult<InputRequestPage>;

    /// Return the subset of authorized roots with actionable requests in one
    /// snapshot, using the same eligibility rules as `list_inputs`. Missing or
    /// foreign roots fail the whole batch; empty input returns an empty set.
    async fn instances_with_open_inputs(
        &self,
        tenant: &str,
        instances: &[String],
    ) -> InputResult<std::collections::BTreeSet<String>>;
}

/// Shared validated submission used by every transport. Receipt replay precedes
/// current request/schema checks, and the store repeats it under the root lock.
pub async fn submit_input(
    inputs: &dyn InputRequests,
    tenant: &str,
    instance: &str,
    request: &str,
    operation: &str,
    payload: &Value,
) -> InputResult<InputReceipt> {
    submit_input_with_context(inputs, tenant, instance, request, operation, payload, None).await
}

/// Validated acceptance for trusted enriching adapters. Authorization must be
/// current before either contextual replay or a new acceptance is attempted.
#[allow(clippy::too_many_arguments)]
pub async fn submit_input_with_context(
    inputs: &dyn InputRequests,
    tenant: &str,
    instance: &str,
    request: &str,
    operation: &str,
    payload: &Value,
    context: Option<&InputAcceptanceContext>,
) -> InputResult<InputReceipt> {
    submit_input_with_context_and_note(
        inputs, tenant, instance, request, operation, payload, context, None, None,
    )
    .await
}

/// Validated acceptance with optional human note (`<= 2000` chars) and actor attribution.
#[allow(clippy::too_many_arguments)]
pub async fn submit_input_with_context_and_note(
    inputs: &dyn InputRequests,
    tenant: &str,
    instance: &str,
    request: &str,
    operation: &str,
    payload: &Value,
    context: Option<&InputAcceptanceContext>,
    note: Option<&str>,
    answered_by: Option<String>,
) -> InputResult<InputReceipt> {
    let normalized_note = normalize_input_note(note)?;
    let canonical = canonical_payload(payload);
    let identity = || match context {
        Some(context) if is_user_attribution(context.as_bytes()) => {
            InputReplayIdentity::Payload(&canonical)
        }
        Some(context) => InputReplayIdentity::Context(context.as_bytes()),
        None => InputReplayIdentity::Payload(&canonical),
    };
    if let Some(receipt) = inputs
        .replay_input(tenant, instance, request, operation, identity())
        .await?
    {
        if receipt.note.as_deref() != normalized_note.as_deref() {
            return Err(InputError::OperationConflict);
        }
        return Ok(receipt);
    }
    let registered = inputs.get_input(tenant, instance, request).await?;
    let validated = ValidatedInputResponse::new(&registered.spec, operation, payload).and_then(
        |mut response| {
            if let Some(context) = context {
                response = response.with_context(context);
            }
            if let Some(actor) = answered_by.clone() {
                response = response.with_answered_by(Some(actor));
            }
            response.with_note(normalized_note.as_deref())
        },
    );
    match validated {
        Ok(response) => inputs.accept_input(tenant, instance, &response).await,
        Err(error) => {
            // An acknowledgement can have been lost while another submitter
            // commits. An existing operation always returns its durable result.
            match inputs
                .replay_input(tenant, instance, request, operation, identity())
                .await?
            {
                Some(receipt) => {
                    if receipt.note.as_deref() != normalized_note.as_deref() {
                        Err(InputError::OperationConflict)
                    } else {
                        Ok(receipt)
                    }
                }
                None => Err(error),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_action_is_titled_by_its_step_its_tool_or_its_key_never_unnamed() {
        assert_eq!(
            action_title(&json!({"step_name": "Approve refund", "action_key": "refund"}))
                .as_deref(),
            Some("Approve refund")
        );
        assert_eq!(
            action_title(&json!({"step_name": "Unnamed", "action_key": "large_order_approval"}))
                .as_deref(),
            Some("Large order approval")
        );
        assert_eq!(
            action_title(&json!({"step_name": "Unnamed", "tool_name": "slugify"})).as_deref(),
            Some("slugify")
        );
        assert_eq!(action_title(&json!({"step_name": "Unnamed"})), None);
        assert_eq!(humanize_action_key("__"), None);
        assert_eq!(
            humanize_action_key("orders/ship-now").as_deref(),
            Some("Orders ship now")
        );
    }

    #[test]
    fn user_attribution_preserves_payload_retries_without_weakening_control_identity() {
        let payload = json!({"decision":"approve"});
        let canonical = canonical_payload(&payload);
        let mut receipt = InputReceipt {
            receipt_id: "receipt".into(),
            operation_id: "operation".into(),
            request_id: "request".into(),
            accepted_at: Utc::now(),
            payload: canonical.clone(),
            acceptance_context: None,
            note: None,
            answered_by: None,
        };
        let direct = InputReplayIdentity::Payload(&canonical);
        assert!(direct.matches(&receipt));
        for (source, matches) in [("user", true), ("control", false)] {
            let context =
                InputAcceptanceContext::new(source, "actor", &json!({}), &payload).unwrap();
            receipt.acceptance_context = Some(context.as_bytes().to_vec());
            assert_eq!(direct.matches(&receipt), matches);
            assert!(InputReplayIdentity::Context(context.as_bytes()).matches(&receipt));
        }
        receipt.acceptance_context = Some(b"malformed".to_vec());
        assert!(!direct.matches(&receipt));
    }

    #[test]
    fn canonicalization_preserves_scalar_types_and_array_order() {
        let a: Value =
            serde_json::from_str(r#"{"b": [1, 2], "a": {"d": true, "c": null}}"#).unwrap();
        let b: Value =
            serde_json::from_str(r#"{ "a": { "c": null, "d": true }, "b": [1, 2] }"#).unwrap();
        assert_eq!(canonical_payload(&a), canonical_payload(&b));
        assert_ne!(
            canonical_payload(&json!([1, 2])),
            canonical_payload(&json!([2, 1]))
        );
        assert_ne!(canonical_payload(&json!(1)), canonical_payload(&json!("1")));
        assert_ne!(canonical_payload(&json!(1)), canonical_payload(&json!(1.0)));
    }

    #[test]
    fn response_validation_uses_both_registered_schema_formats() {
        for schema in [
            json!({"answer": {"type": "string", "required": true}}),
            json!({"type": "object", "properties": {"answer": {"type": "string"}}, "required": ["answer"]}),
        ] {
            let spec = InputRequestSpec {
                signal_id: "wait".into(),
                response_schema: Some(schema),
                metadata: json!({}),
                deadline: None,
                on_timeout: runtara_dsl::ActionTimeoutBehavior::Fail,
            };
            assert!(
                ValidatedInputResponse::new(&spec, "operation", &json!({"answer":"yes"})).is_ok()
            );
            assert!(matches!(
                ValidatedInputResponse::new(&spec, "operation", &json!({"answer":false})),
                Err(InputError::InvalidPayload(_))
            ));
            assert!(matches!(
                ValidatedInputResponse::new(&spec, "operation", &json!({})),
                Err(InputError::InvalidPayload(_))
            ));
        }
    }

    #[tokio::test]
    async fn remind_deadline_stays_open_stamps_reminded_at_and_persists_note_and_batch_receipt() {
        use crate::domain::InstanceStatus;
        use crate::persistence::{Persistence, memory::InMemoryPersistence};

        let store = InMemoryPersistence::new();
        let tenant = "t-m5";
        let instance = "inst-m5";
        store.register_instance(instance, tenant).await.unwrap();
        store
            .update_instance_status(instance, InstanceStatus::Running, None)
            .await
            .unwrap();

        let owner = InputAuthority::Root {
            tenant_id: tenant.to_owned(),
            instance_id: instance.to_owned(),
        };
        let past_deadline = Utc::now() - chrono::Duration::seconds(30);
        let spec = InputRequestSpec {
            signal_id: "inst-m5/root/wait".into(),
            response_schema: Some(json!({ "decision": { "type": "string", "required": true } })),
            metadata: json!({ "action_key": "review" }),
            deadline: Some(past_deadline),
            on_timeout: runtara_dsl::ActionTimeoutBehavior::Remind,
        };
        let registered = store.register_input(&owner, &spec).await.unwrap();
        assert_eq!(registered.state, InputState::Open);
        assert!(registered.reminded_at.is_none());

        // Polling past deadline stamps reminded_at and keeps the request open for Remind.
        let polled = store
            .poll_input(&owner, &registered.request_id)
            .await
            .unwrap();
        assert_eq!(polled.state, InputState::Open);
        assert!(polled.reminded_at.is_some());
        assert!(polled.open_at(Utc::now()));

        // Accepting persists note and answered_by and replays idempotently.
        let receipt = submit_input_with_context_and_note(
            &store,
            tenant,
            instance,
            &registered.request_id,
            "op-m5-1",
            &json!({ "decision": "approve" }),
            None,
            Some("  Checked invoice  "),
            Some("usr_alice".into()),
        )
        .await
        .unwrap();
        assert_eq!(receipt.note.as_deref(), Some("Checked invoice"));
        assert_eq!(receipt.answered_by.as_deref(), Some("usr_alice"));

        let by_id = store
            .get_input_by_request_id(tenant, &registered.request_id)
            .await
            .unwrap();
        assert!(matches!(by_id.state, InputState::Accepted { .. }));

        // Batch receipt enforces request_hash on conflict.
        let batch = InputBatchReceipt {
            tenant_id: tenant.to_owned(),
            operation_id: "batch-op-1".into(),
            request_hash: "hash-a".into(),
            response_json: json!({ "answered": [] }),
            created_at: Utc::now(),
        };
        store.save_input_batch_receipt(&batch).await.unwrap();
        let conflict = InputBatchReceipt {
            request_hash: "hash-b".into(),
            ..batch
        };
        assert!(matches!(
            store.save_input_batch_receipt(&conflict).await,
            Err(InputError::OperationConflict)
        ));
    }

    #[test]
    fn request_id_scopes_same_signal_distinctly_per_instance() {
        let spec = InputRequestSpec {
            signal_id: "accept-web-order_w".into(),
            response_schema: None,
            metadata: json!({}),
            deadline: None,
            on_timeout: Default::default(),
        };
        let a = spec.request_id("inst-a");
        let b = spec.request_id("inst-b");
        assert_eq!(a.len(), 64);
        assert_eq!(b.len(), 64);
        assert_ne!(a, b);
        assert_eq!(a, request_id("inst-a", "accept-web-order_w"));
        assert_eq!(
            a,
            runtara_dsl::decision_request_id("inst-a", "accept-web-order_w")
        );
    }
}

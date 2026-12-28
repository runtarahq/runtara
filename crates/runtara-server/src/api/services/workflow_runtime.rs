use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use utoipa::ToSchema;
use uuid::Uuid;

pub const MAX_DECISION_NOTE_CHARS: usize = 2000;

use crate::api::repositories::spaces::SpaceRepository;
use crate::api::services::pending_inputs::discover_inputs;
use crate::runtime_client::RuntimeClient;
use crate::workers::execution_engine::{ExecutionEngine, ExecutionError};
use runtara_core::persistence::inputs::{
    InputError, InputReceipt, InputRequest, InputRequestSpec, normalize_input_note,
};
use runtara_environment::operations::DecisionSourceRow;

#[derive(Debug, Error, serde::Serialize, serde::Deserialize)]
pub enum WorkflowRuntimeError {
    #[error(transparent)]
    Managed(#[from] InputError),
    #[error("{0}")]
    InvalidRequest(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("Runtime client not configured")]
    RuntimeUnavailable,
    #[error("{0}")]
    Runtime(String),
}

impl WorkflowRuntimeError {
    /// Stable external errors; never serialize storage details or execution fences.
    pub fn public_error(&self) -> (axum::http::StatusCode, InputSubmissionCode, String) {
        use axum::http::StatusCode;
        let (status, code, message) = match self {
            Self::Managed(InputError::NotFound) | Self::NotFound(_) => (
                StatusCode::NOT_FOUND,
                InputSubmissionCode::InputNotFound,
                "Input request not found".into(),
            ),
            Self::Managed(InputError::InvalidRequest) | Self::InvalidRequest(_) => (
                StatusCode::BAD_REQUEST,
                InputSubmissionCode::InputInvalidRequest,
                match self {
                    Self::InvalidRequest(message) if !message.trim().is_empty() => message.clone(),
                    _ => "Invalid input request".into(),
                },
            ),
            Self::Managed(InputError::InvalidPayload(message)) => (
                StatusCode::BAD_REQUEST,
                InputSubmissionCode::InputInvalidPayload,
                message.clone(),
            ),
            Self::Managed(InputError::Inactive) | Self::Conflict(_) => (
                StatusCode::CONFLICT,
                InputSubmissionCode::InputInactive,
                "Input request is no longer active".into(),
            ),
            Self::Managed(InputError::AlreadyAnswered) => (
                StatusCode::CONFLICT,
                InputSubmissionCode::InputAlreadyAnswered,
                "Input request is already answered".into(),
            ),
            Self::Managed(InputError::OperationConflict) => (
                StatusCode::CONFLICT,
                InputSubmissionCode::InputOperationConflict,
                "Operation ID was used for a different request or payload".into(),
            ),
            _ => (
                StatusCode::SERVICE_UNAVAILABLE,
                InputSubmissionCode::InputUnavailable,
                "Input service unavailable; retry with the same operation ID and payload".into(),
            ),
        };
        (status, code, message)
    }
}

/// Stable machine-readable reasons for managed submission failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum InputSubmissionCode {
    InputNotFound,
    InputInvalidRequest,
    InputInvalidPayload,
    InputInactive,
    InputAlreadyAnswered,
    InputOperationConflict,
    InputUnavailable,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct InputSubmissionErrorResponse {
    pub success: bool,
    pub error: InputSubmissionCode,
    pub code: InputSubmissionCode,
    pub message: String,
    pub data: Option<Value>,
}

#[derive(Debug, Clone, Serialize, ToSchema, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRuntimeAction {
    pub id: String,
    pub action_id: String,
    pub request_id: String,
    pub action_kind: String,
    pub target_kind: String,
    pub target_id: String,
    pub workflow_id: String,
    pub instance_id: String,
    pub signal_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_key: Option<String>,
    pub label: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    pub schema_format: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub correlation: Value,
    #[serde(default)]
    pub context: Value,
    pub runtime: Value,
}

#[derive(Debug, Serialize, ToSchema, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRuntimeActionPage {
    pub workflow_id: String,
    pub actions: Vec<WorkflowRuntimeAction>,
    pub page: WorkflowRuntimeActionPageInfo,
}

#[derive(Debug, Serialize, ToSchema, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRuntimeActionPageInfo {
    pub offset: i64,
    pub size: i64,
    pub total_count: i64,
    pub has_next_page: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubmitWorkflowActionRequest {
    pub request_id: String,
    pub operation_id: String,
    pub payload: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DecisionAnswerOptionDto {
    pub value: Value,
    pub label: String,
    pub effect: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum DecisionAnswerDto {
    Choice {
        field: String,
        options: Vec<DecisionAnswerOptionDto>,
        default: Value,
    },
    Form {
        schema: BTreeMap<String, Value>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DecisionFactDto {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum DecisionAssigneeDto {
    #[serde(rename_all = "camelCase")]
    Person { person_id: String, name: String },
    #[serde(rename_all = "camelCase")]
    Team { team_id: String, team_name: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DecisionDeadlineDto {
    pub at: DateTime<Utc>,
    /// What happens when the deadline passes without an answer: `"fail"`, `"remind"`, or `"fallback"`.
    pub on_timeout: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DecisionAnsweredDto {
    pub value: Value,
    pub label: String,
    pub note: Option<String>,
    pub by: String,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DecisionDto {
    pub id: String,
    pub request_id: String,
    pub run_id: String,
    pub workflow_id: String,
    pub workflow_name: String,
    pub space_id: String,
    pub space_path: String,
    pub question: String,
    pub why: Option<String>,
    pub facts: Vec<DecisionFactDto>,
    pub question_key: String,
    pub fact_values: BTreeMap<String, Value>,
    pub warning: Option<String>,
    pub answer: DecisionAnswerDto,
    pub bulk: bool,
    pub assignee: Option<DecisionAssigneeDto>,
    pub deadline: Option<DecisionDeadlineDto>,
    pub asked_at: DateTime<Utc>,
    pub status: String,
    pub answered: Option<DecisionAnsweredDto>,
    /// The run's label, which with the correlation facts says which record this is about.
    #[serde(default)]
    pub run_label: Option<String>,
    /// Why a `closed` decision can no longer be answered: `expired`,
    /// `abandoned` or `instance_terminated`. Absent unless closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closure_reason: Option<String>,
}

/// Public acknowledgement deliberately omits the top-level accepted response payload.
#[derive(Debug, Clone, Serialize, ToSchema, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowActionReceipt {
    pub receipt_id: String,
    pub request_id: String,
    pub accepted_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<DecisionDto>,
}

impl From<InputReceipt> for WorkflowActionReceipt {
    fn from(receipt: InputReceipt) -> Self {
        Self {
            receipt_id: receipt.receipt_id,
            request_id: receipt.request_id,
            accepted_at: receipt.accepted_at,
            decision: None,
        }
    }
}

pub async fn list_instance_actions(
    client: &RuntimeClient,
    tenant_id: &str,
    workflow_id: &str,
    instance_id: &str,
) -> Result<Vec<WorkflowRuntimeAction>, WorkflowRuntimeError> {
    validate_instance_id(instance_id)?;
    let page = discover_inputs(client, tenant_id, &[instance_id.to_owned()], 0, u32::MAX).await?;
    Ok(page
        .requests
        .iter()
        .map(|request| action_from_request(workflow_id, request))
        .collect())
}

/// Stable presentation from immutable registration metadata, also usable when
/// authorizing a retained receipt that is no longer in actionable discovery.
pub fn action_from_request(workflow_id: &str, request: &InputRequest) -> WorkflowRuntimeAction {
    let payload = &request.spec.metadata;
    let step_id = payload.get("step_id").and_then(Value::as_str);
    let step_name = runtara_core::persistence::inputs::named_step(payload);
    let tool_name = payload.get("tool_name").and_then(Value::as_str);
    let input_schema = request.spec.response_schema.clone();
    WorkflowRuntimeAction {
        id: request.request_id.clone(),
        action_id: request.request_id.clone(),
        request_id: request.request_id.clone(),
        action_kind: "workflow.signal_response".into(),
        target_kind: "workflow_instance".into(),
        target_id: request.instance_id.clone(),
        workflow_id: workflow_id.into(),
        instance_id: request.instance_id.clone(),
        signal_id: request.spec.signal_id.clone(),
        action_key: payload
            .get("action_key")
            .and_then(Value::as_str)
            .filter(|key| !key.trim().is_empty())
            .map(str::to_owned),
        label: tool_name
            .or(step_name)
            .map(str::to_owned)
            .or_else(|| runtara_core::persistence::inputs::action_title(payload))
            .or_else(|| {
                payload
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "Workflow action".to_owned()),
        message: payload
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| runtara_core::persistence::inputs::action_title(payload))
            .unwrap_or_else(|| "External input requested".to_owned()),
        schema_format: schema_format(input_schema.as_ref()).into(),
        input_schema,
        status: "open".into(),
        requested_at: Some(request.created_at),
        correlation: payload
            .get("correlation")
            .cloned()
            .unwrap_or_else(|| json!({})),
        context: payload.get("context").cloned().unwrap_or_else(|| json!({})),
        runtime: json!({
            "requestId": request.request_id, "signalId": request.spec.signal_id,
            "stepId": step_id, "stepName": step_name, "toolName": tool_name,
            "iteration": payload.get("iteration"), "callNumber": payload.get("call_number"),
        }),
    }
}

pub async fn list_workflow_actions(
    _engine: &ExecutionEngine,
    client: &RuntimeClient,
    tenant_id: &str,
    workflow_id: &str,
    page: Option<i32>,
    size: Option<i32>,
) -> Result<WorkflowRuntimeActionPage, WorkflowRuntimeError> {
    let page_number = crate::api::utils::pagination::normalize_page(page);
    let page_size = size.unwrap_or(25).clamp(1, 100);
    let offset = i64::from(page_number) * i64::from(page_size);
    let instances = client
        .workflow_input_instances(tenant_id, workflow_id)
        .await?;
    let found = discover_inputs(
        client,
        tenant_id,
        &instances,
        offset as u64,
        page_size as u32,
    )
    .await?;
    Ok(WorkflowRuntimeActionPage {
        workflow_id: workflow_id.into(),
        page: WorkflowRuntimeActionPageInfo {
            offset,
            size: i64::from(page_size),
            total_count: found.total_count as i64,
            has_next_page: (offset as u64).saturating_add(u64::from(page_size as u32))
                < found.total_count,
        },
        actions: found
            .requests
            .iter()
            .map(|request| action_from_request(workflow_id, request))
            .collect(),
    })
}

#[allow(clippy::too_many_arguments)]
pub async fn submit_workflow_action(
    engine: &ExecutionEngine,
    client: &RuntimeClient,
    pool: &sqlx::PgPool,
    auth: &crate::auth::AuthContext,
    workflow_id: &str,
    instance_id: &str,
    request_id: &str,
    operation_id: &str,
    payload: &Value,
    note: Option<&str>,
) -> Result<WorkflowActionReceipt, WorkflowRuntimeError> {
    validate_instance_id(instance_id)?;
    validate_note(note)?;
    engine
        .authorize_execution(workflow_id, instance_id, &auth.org_id)
        .await
        .map_err(map_execution_error)?;
    submit_authenticated_input_with_note(
        client,
        pool,
        auth,
        Some(workflow_id),
        instance_id,
        request_id,
        operation_id,
        payload,
        note,
    )
    .await
}

/// The HTTP and action endpoints share actor attribution and acceptance semantics.
pub async fn submit_authenticated_input(
    client: &RuntimeClient,
    pool: &sqlx::PgPool,
    auth: &crate::auth::AuthContext,
    instance_id: &str,
    request_id: &str,
    operation_id: &str,
    payload: &Value,
) -> Result<WorkflowActionReceipt, WorkflowRuntimeError> {
    submit_authenticated_input_with_note(
        client,
        pool,
        auth,
        None,
        instance_id,
        request_id,
        operation_id,
        payload,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn submit_authenticated_input_with_note(
    client: &RuntimeClient,
    pool: &sqlx::PgPool,
    auth: &crate::auth::AuthContext,
    workflow_id_hint: Option<&str>,
    instance_id: &str,
    request_id: &str,
    operation_id: &str,
    payload: &Value,
    note: Option<&str>,
) -> Result<WorkflowActionReceipt, WorkflowRuntimeError> {
    validate_note(note)?;
    let normalized_note = normalize_input_note(note)?;
    let receipt = client
        .submit_authenticated_input_response_with_note(
            auth,
            instance_id,
            request_id,
            operation_id,
            payload,
            normalized_note.as_deref(),
        )
        .await?;
    let attribution: Option<Value> = receipt
        .acceptance_context
        .as_deref()
        .and_then(|bytes| serde_json::from_slice(bytes).ok());
    let actor = receipt.answered_by.as_deref().or_else(|| {
        attribution.as_ref().and_then(|value| {
            value["userId"]
                .as_str()
                .or_else(|| value["principal"].as_str())
        })
    });
    crate::audit::emit(
        pool,
        &auth.org_id,
        actor,
        crate::audit::AuditEvent::new("input.answer")
            .resource("instance", instance_id)
            .payload(json!({"requestId":request_id,"receiptId":receipt.receipt_id})),
    )
    .await;
    let proj_ctx = DecisionProjectionContext::load(pool, &auth.org_id, &auth.user_id).await;
    let decision = match client
        .get_decision_source_for_instance(&auth.org_id, instance_id, request_id)
        .await
        .ok()
        .flatten()
    {
        Some(row) => build_decision_from_source(&proj_ctx, &row, workflow_id_hint),
        None => {
            build_answered_decision_fallback(
                client,
                &proj_ctx,
                auth,
                workflow_id_hint,
                instance_id,
                request_id,
                &receipt,
                actor,
                normalized_note.as_deref(),
            )
            .await
        }
    };
    Ok(WorkflowActionReceipt {
        receipt_id: receipt.receipt_id,
        request_id: receipt.request_id,
        accepted_at: receipt.accepted_at,
        decision: Some(decision),
    })
}

pub(crate) fn validate_note(note: Option<&str>) -> Result<(), WorkflowRuntimeError> {
    if let Some(note) = note
        && note.chars().count() > MAX_DECISION_NOTE_CHARS
    {
        return Err(WorkflowRuntimeError::InvalidRequest(format!(
            "Note must be at most {MAX_DECISION_NOTE_CHARS} characters"
        )));
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub(crate) struct WorkflowEnrichment {
    pub workflow_name: String,
    pub space_id: String,
    pub space_path: String,
    pub definition: Option<Value>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct DecisionProjectionContext {
    pub workflows: HashMap<String, WorkflowEnrichment>,
    pub members: HashMap<String, String>,
    pub spaces_by_id: HashMap<String, String>,
    pub caller_team_ids: HashSet<String>,
}

impl DecisionProjectionContext {
    pub(crate) async fn load(pool: &sqlx::PgPool, tenant_id: &str, caller_user_id: &str) -> Self {
        let space_repo = SpaceRepository::new(pool.clone());
        let top_space_id = sqlx::query_scalar::<_, String>(
            "SELECT top_space_id FROM workspaces WHERE org_id = $1 LIMIT 1",
        )
        .bind(tenant_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();

        let spaces = space_repo.list_spaces(tenant_id).await.unwrap_or_default();
        let spaces_by_id: HashMap<String, String> = spaces
            .iter()
            .map(|s| (s.id.clone(), s.name.clone()))
            .collect();
        let space_parents: HashMap<String, (String, Option<String>)> = spaces
            .iter()
            .map(|s| (s.id.clone(), (s.name.clone(), s.parent_id.clone())))
            .collect();

        let compute_space_path = |space_id: &str| -> String {
            if space_id.is_empty() || space_id == top_space_id {
                return String::new();
            }
            let mut chain: Vec<String> = Vec::new();
            let mut cur = space_id.to_owned();
            let mut seen = HashSet::new();
            while seen.insert(cur.clone()) && seen.len() <= 32 {
                if cur == top_space_id {
                    break;
                }
                let Some((name, parent_id)) = space_parents.get(&cur) else {
                    break;
                };
                if parent_id.is_none() {
                    // Top-most root space when `top_space_id` wasn't matched.
                    break;
                }
                chain.push(name.clone());
                let Some(next) = parent_id else {
                    break;
                };
                cur = next.clone();
            }
            chain.reverse();
            chain.join(" › ")
        };

        let raw_workflows = space_repo
            .list_workflow_records(tenant_id)
            .await
            .unwrap_or_default();
        let mut workflows = HashMap::new();
        for wf in raw_workflows {
            let eff_space_id = wf
                .space_id
                .filter(|sid| spaces_by_id.contains_key(sid))
                .unwrap_or_else(|| top_space_id.clone());
            let space_path = compute_space_path(&eff_space_id);
            workflows.insert(
                wf.workflow_id,
                WorkflowEnrichment {
                    workflow_name: wf.name,
                    space_id: eff_space_id,
                    space_path,
                    definition: wf.definition,
                },
            );
        }

        let raw_members = space_repo.list_members(tenant_id).await.unwrap_or_default();
        let mut members = HashMap::new();
        let mut works_in = HashSet::new();
        for member in raw_members {
            if member.user_id == caller_user_id {
                works_in.extend(member.space_ids.iter().cloned());
            }
            let display = member
                .name
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(member.email);
            members.insert(member.user_id, display);
        }

        let parents: HashMap<String, Option<String>> = space_parents
            .iter()
            .map(|(id, (_, parent))| (id.clone(), parent.clone()))
            .collect();
        let caller_team_ids = with_sub_spaces(&works_in, &parents);

        Self {
            workflows,
            members,
            spaces_by_id,
            caller_team_ids,
        }
    }
}

/// The spaces a member works in, and every space below them.
pub(crate) fn with_sub_spaces(
    works_in: &HashSet<String>,
    parents: &HashMap<String, Option<String>>,
) -> HashSet<String> {
    let mut out = works_in.clone();
    for id in parents.keys() {
        let mut cur = Some(id.clone());
        let mut seen = HashSet::new();
        while let Some(space) = cur {
            if !seen.insert(space.clone()) {
                break;
            }
            if works_in.contains(&space) {
                out.insert(id.clone());
                break;
            }
            cur = parents.get(&space).cloned().flatten();
        }
    }
    out
}

pub(crate) fn build_decision_from_source(
    ctx: &DecisionProjectionContext,
    row: &DecisionSourceRow,
    workflow_id_override: Option<&str>,
) -> DecisionDto {
    let spec: InputRequestSpec =
        serde_json::from_str(&row.spec).unwrap_or_else(|_| InputRequestSpec {
            signal_id: row.signal_id.clone(),
            response_schema: None,
            metadata: Value::Null,
            deadline: row.deadline,
            on_timeout: Default::default(),
        });
    let workflow_id = workflow_id_override
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| row.workflow_id())
        .to_owned();
    let payload_val = row
        .accepted_payload
        .as_deref()
        .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok());
    let attr_val = row
        .acceptance_context
        .as_deref()
        .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok());
    let answered_by = row.answered_by.clone().or_else(|| {
        attr_val.as_ref().and_then(|v| {
            v["userId"]
                .as_str()
                .or_else(|| v["principal"].as_str())
                .map(str::to_owned)
        })
    });
    let status = if row.state == "accepted" && row.accepted_at.is_some() {
        "answered"
    } else if row.state == "closed" || (row.state == "open" && !row.is_active_open(Utc::now())) {
        "closed"
    } else {
        "open"
    };
    let mut decision = project_decision_dto(
        ctx,
        &workflow_id,
        &row.instance_id,
        &row.request_id,
        row.action_key.as_deref(),
        &spec,
        row.created_at,
        row.deadline,
        &row.on_timeout,
        status,
        payload_val,
        row.note.clone(),
        answered_by,
        row.accepted_at,
    );
    decision.run_label = row.run_label.clone();
    if status == "closed" {
        decision.closure_reason = row.closure_reason.clone().or_else(|| {
            if matches!(
                row.instance_status.as_str(),
                "completed" | "failed" | "cancelled"
            ) {
                Some("instance_terminated".to_owned())
            } else {
                Some("expired".to_owned())
            }
        });
    }
    decision
}

#[allow(clippy::too_many_arguments)]
async fn build_answered_decision_fallback(
    client: &RuntimeClient,
    ctx: &DecisionProjectionContext,
    auth: &crate::auth::AuthContext,
    workflow_id_hint: Option<&str>,
    instance_id: &str,
    request_id: &str,
    receipt: &InputReceipt,
    actor: Option<&str>,
    note: Option<&str>,
) -> DecisionDto {
    let request = client
        .get_input_request(&auth.org_id, instance_id, request_id)
        .await
        .ok();
    let instance = client
        .control_instance(&auth.org_id, instance_id, 0, 0)
        .await
        .ok()
        .flatten();
    let run_label = instance.as_ref().and_then(|ci| ci.run_label.clone());
    let workflow_id = match workflow_id_hint {
        Some(id) if !id.is_empty() => id.to_owned(),
        _ => instance
            .as_ref()
            .and_then(|ci| {
                ci.image_name
                    .as_deref()
                    .and_then(|name| name.rsplit_once(':'))
                    .map(|(workflow, _)| workflow.to_owned())
            })
            .unwrap_or_default(),
    };
    let spec = request
        .as_ref()
        .map(|req| req.spec.clone())
        .unwrap_or_else(|| InputRequestSpec {
            signal_id: request_id.to_owned(),
            response_schema: None,
            metadata: Value::Null,
            deadline: None,
            on_timeout: Default::default(),
        });
    let asked_at = request
        .as_ref()
        .map(|req| req.created_at)
        .unwrap_or(receipt.accepted_at);
    let submitted_payload = serde_json::from_slice::<Value>(&receipt.payload).ok();
    let on_timeout = match spec.on_timeout {
        runtara_dsl::ActionTimeoutBehavior::Remind => "remind",
        runtara_dsl::ActionTimeoutBehavior::Fail => "fail",
    };
    let mut decision = project_decision_dto(
        ctx,
        &workflow_id,
        instance_id,
        request_id,
        spec.metadata.get("action_key").and_then(Value::as_str),
        &spec,
        asked_at,
        spec.deadline,
        on_timeout,
        "answered",
        submitted_payload,
        note.map(str::to_owned).or_else(|| receipt.note.clone()),
        actor
            .map(str::to_owned)
            .or_else(|| Some(auth.user_id.clone())),
        Some(receipt.accepted_at),
    );
    decision.run_label = run_label;
    decision
}

#[allow(clippy::too_many_arguments)]
fn project_decision_dto(
    ctx: &DecisionProjectionContext,
    workflow_id: &str,
    instance_id: &str,
    request_id: &str,
    action_key_override: Option<&str>,
    spec: &InputRequestSpec,
    asked_at: DateTime<Utc>,
    deadline_at: Option<DateTime<Utc>>,
    on_timeout_str: &str,
    status: &str,
    accepted_payload: Option<Value>,
    note: Option<String>,
    answered_by: Option<String>,
    accepted_at: Option<DateTime<Utc>>,
) -> DecisionDto {
    let wf = ctx.workflows.get(workflow_id);
    let workflow_name = wf
        .map(|w| w.workflow_name.clone())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| workflow_id.to_owned());
    let space_id = wf.map(|w| w.space_id.clone()).unwrap_or_default();
    let space_path = wf.map(|w| w.space_path.clone()).unwrap_or_default();

    let metadata = spec.metadata.as_object();
    // Titled by its step, tool or action key, then its message, then its
    // workflow: never by the placeholder an unnamed step carries.
    let question = runtara_core::persistence::inputs::action_title(&spec.metadata)
        .or_else(|| {
            metadata
                .and_then(|m| m.get("message").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| workflow_name.clone());
    let why = metadata
        .and_then(|m| m.get("message").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut facts = Vec::new();
    let mut fact_values = BTreeMap::new();
    // The correlation says which record a decision is about: its values come first, unless
    // the context has a fact of the same key.
    let context_keys = metadata
        .and_then(|m| m.get("context").and_then(Value::as_object))
        .map(|c| c.keys().cloned().collect::<HashSet<_>>())
        .unwrap_or_default();
    if let Some(correlation) =
        metadata.and_then(|m| m.get("correlation").and_then(Value::as_object))
    {
        for (key, val) in correlation {
            if context_keys.contains(key) || val.is_null() {
                continue;
            }
            facts.push(DecisionFactDto {
                label: fact_label_for_key(key),
                value: format_fact_value(val),
            });
            fact_values.insert(key.clone(), infer_fact_value(val));
        }
    }
    if let Some(context_obj) = metadata.and_then(|m| m.get("context").and_then(Value::as_object)) {
        let mut ordered_keys: Vec<String> = Vec::new();
        let mut seen_keys = HashSet::new();
        if let Some(order) = metadata.and_then(|m| m.get("context_order").and_then(Value::as_array))
        {
            for item in order {
                if let Some(key) = item.as_str()
                    && context_obj.contains_key(key)
                    && seen_keys.insert(key.to_owned())
                {
                    ordered_keys.push(key.to_owned());
                }
            }
        }
        let mut remaining: Vec<String> = context_obj
            .keys()
            .filter(|k| !seen_keys.contains(*k))
            .cloned()
            .collect();
        remaining.sort();
        ordered_keys.extend(remaining);

        for key in ordered_keys {
            let val = &context_obj[&key];
            facts.push(DecisionFactDto {
                label: fact_label_for_key(&key),
                value: format_fact_value(val),
            });
            fact_values.insert(key, infer_fact_value(val));
        }
    }

    let action_key = action_key_override
        .or_else(|| metadata.and_then(|m| m.get("action_key").and_then(Value::as_str)))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(spec.signal_id.as_str());
    let question_key = if workflow_id.is_empty() {
        action_key.to_owned()
    } else {
        format!("{workflow_id}/{action_key}")
    };

    let live_step = wf
        .and_then(|w| w.definition.as_ref())
        .and_then(|def| find_wait_step_for_action(def, action_key));

    let warning = if metadata.is_some_and(|m| m.contains_key("warning")) {
        metadata
            .and_then(|m| m.get("warning").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    } else {
        live_step
            .and_then(|step| step.pointer("/action/warning"))
            .and_then(|rule| eval_fallback_warning_rule(rule, &fact_values))
    };

    let assignee = metadata
        .and_then(|m| m.get("assignee"))
        .and_then(Value::as_object)
        .and_then(|raw| resolve_assignee(ctx, raw));

    let answer = answer_from_schema(spec.response_schema.as_ref());
    let bulk = matches!(answer, DecisionAnswerDto::Choice { .. });

    let meta_on_timeout = metadata.and_then(|m| m.get("on_timeout").and_then(Value::as_str));
    let on_timeout = if on_timeout_str == "remind" || meta_on_timeout == Some("remind") {
        "remind".to_owned()
    } else if meta_on_timeout == Some("fallback") {
        "fallback".to_owned()
    } else {
        "fail".to_owned()
    };
    let deadline = deadline_at.map(|at| DecisionDeadlineDto { at, on_timeout });

    let answered = if status == "answered"
        && let Some(at) = accepted_at
    {
        let submitted_payload = accepted_payload.unwrap_or(Value::Null);
        let answered_value = match &answer {
            DecisionAnswerDto::Choice { field, .. } => submitted_payload
                .get(field)
                .cloned()
                .unwrap_or(submitted_payload),
            DecisionAnswerDto::Form { .. } => submitted_payload,
        };
        let answered_label = answer_label(&answer, &answered_value);
        let note = note
            .filter(|note| !note.trim().is_empty())
            .or_else(|| answer_reason(&answered_value));
        Some(DecisionAnsweredDto {
            value: answered_value,
            label: answered_label,
            note,
            by: answered_by.unwrap_or_default(),
            at,
        })
    } else {
        None
    };

    DecisionDto {
        id: request_id.to_owned(),
        request_id: request_id.to_owned(),
        run_id: instance_id.to_owned(),
        workflow_id: workflow_id.to_owned(),
        workflow_name,
        space_id,
        space_path,
        question,
        why,
        facts,
        question_key,
        fact_values,
        warning,
        answer,
        bulk,
        assignee,
        deadline,
        asked_at,
        status: status.to_owned(),
        answered,
        run_label: None,
        closure_reason: None,
    }
}

fn resolve_assignee(
    ctx: &DecisionProjectionContext,
    raw: &serde_json::Map<String, Value>,
) -> Option<DecisionAssigneeDto> {
    let kind = raw.get("kind").and_then(Value::as_str)?;
    match kind {
        "person" => {
            let person_id = raw
                .get("personId")
                .or_else(|| raw.get("person_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?;
            let explicit_name = raw
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let name = ctx
                .members
                .get(person_id)
                .cloned()
                .or_else(|| explicit_name.map(str::to_owned))
                .unwrap_or_else(|| person_id.to_owned());
            Some(DecisionAssigneeDto::Person {
                person_id: person_id.to_owned(),
                name,
            })
        }
        "team" => {
            let team_id = raw
                .get("teamId")
                .or_else(|| raw.get("team_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?;
            let explicit_name = raw
                .get("teamName")
                .or_else(|| raw.get("team_name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let team_name = ctx
                .spaces_by_id
                .get(team_id)
                .cloned()
                .or_else(|| explicit_name.map(str::to_owned))
                .unwrap_or_else(|| team_id.to_owned());
            Some(DecisionAssigneeDto::Team {
                team_id: team_id.to_owned(),
                team_name,
            })
        }
        _ => None,
    }
}

pub(crate) fn find_wait_step_for_action<'a>(
    graph: &'a Value,
    action_key: &str,
) -> Option<&'a Value> {
    let steps = graph.get("steps").and_then(Value::as_object)?;
    for step in steps.values() {
        if step.get("stepType").and_then(Value::as_str) == Some("WaitForSignal")
            && step.pointer("/action/key").and_then(Value::as_str) == Some(action_key)
        {
            return Some(step);
        }
        if let Some(found) = find_wait_step_for_action(step, action_key) {
            return Some(found);
        }
        if let Some(nested) = step.get("subgraph")
            && let Some(found) = find_wait_step_for_action(nested, action_key)
        {
            return Some(found);
        }
    }
    None
}

fn eval_fallback_warning_rule(
    rule: &Value,
    fact_values: &BTreeMap<String, Value>,
) -> Option<String> {
    let obj = rule.as_object()?;
    let fact = obj.get("fact").and_then(Value::as_str)?;
    let op = obj.get("op").and_then(Value::as_str)?;
    let text = obj
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let val = fact_values.get(fact);
    let target = obj.get("value");
    let matched = match op.to_ascii_lowercase().as_str() {
        "exists" => {
            val.is_some_and(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.trim().is_empty()))
        }
        "gt" | "gte" | "lt" | "lte" => {
            let left = val.and_then(value_as_number)?;
            let right = target.and_then(value_as_number)?;
            match op.to_ascii_lowercase().as_str() {
                "gt" => left > right,
                "gte" => left >= right,
                "lt" => left < right,
                "lte" => left <= right,
                _ => false,
            }
        }
        "eq" | "neq" | "ne" => {
            let right = target?;
            let is_eq = match (val.and_then(value_as_number), value_as_number(right)) {
                (Some(l), Some(r)) => (l - r).abs() < f64::EPSILON,
                _ => val
                    .map(format_fact_value)
                    .unwrap_or_default()
                    .trim()
                    .eq_ignore_ascii_case(format_fact_value(right).trim()),
            };
            if op.eq_ignore_ascii_case("eq") {
                is_eq
            } else {
                !is_eq
            }
        }
        "contains" => {
            let left = format_fact_value(val?);
            let right = format_fact_value(target?);
            !right.is_empty() && left.to_lowercase().contains(&right.to_lowercase())
        }
        _ => false,
    };
    matched.then(|| text.to_owned())
}

fn value_as_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            let cleaned: String = s
                .trim()
                .chars()
                .filter(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
                .collect();
            if cleaned.is_empty() {
                None
            } else {
                cleaned.parse::<f64>().ok()
            }
        }
        _ => None,
    }
}

pub(crate) fn fact_label_for_key(raw: &str) -> String {
    if raw
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        humanise_identifier(raw)
    } else {
        raw.to_owned()
    }
}

pub(crate) fn infer_fact_type(value: &Value) -> &'static str {
    match value {
        Value::Number(_) => "number",
        Value::String(s) => {
            let trimmed = s.trim();
            if (trimmed.starts_with('$') || trimmed.starts_with('€') || trimmed.starts_with('£'))
                && trimmed.chars().skip(1).any(|c| c.is_ascii_digit())
            {
                "money"
            } else if trimmed.parse::<f64>().is_ok() {
                "number"
            } else if chrono::DateTime::parse_from_rfc3339(trimmed).is_ok()
                || chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").is_ok()
            {
                "date"
            } else {
                "text"
            }
        }
        _ => "text",
    }
}

pub(crate) fn infer_fact_value(value: &Value) -> Value {
    match value {
        Value::Number(_) | Value::Null => value.clone(),
        Value::Bool(b) => Value::String(if *b { "Yes" } else { "No" }.to_owned()),
        Value::String(s) => {
            let trimmed = s.trim();
            if (trimmed.starts_with('$') || trimmed.starts_with('€') || trimmed.starts_with('£'))
                && trimmed.chars().skip(1).any(|c| c.is_ascii_digit())
            {
                let cleaned: String = trimmed
                    .chars()
                    .filter(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
                    .collect();
                if let Ok(num) = cleaned.parse::<f64>()
                    && let Some(json_num) = serde_json::Number::from_f64(num)
                {
                    return Value::Number(json_num);
                }
            }
            if let Ok(i) = trimmed.parse::<i64>() {
                return Value::Number(i.into());
            }
            if let Ok(f) = trimmed.parse::<f64>()
                && let Some(json_num) = serde_json::Number::from_f64(f)
            {
                return Value::Number(json_num);
            }
            Value::String(s.clone())
        }
        other => Value::String(other.to_string()),
    }
}

pub(crate) fn mask_question_template(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '[' {
            let mut closed = false;
            let snapshot = chars.clone();
            for (inner_len, c) in snapshot.enumerate() {
                if c == ']' {
                    closed = inner_len > 0;
                    break;
                }
            }
            if closed {
                for c in chars.by_ref() {
                    if c == ']' {
                        break;
                    }
                }
                out.push('…');
                continue;
            }
        }
        out.push(ch);
    }
    out
}

/// Whether a decision is in the caller's queue: `me`, assigned to them;
/// `team`, assigned to one of their teams, or to no one in a workflow of a
/// space they work in (or one below it); `all`, every decision.
pub(crate) fn waits_on(
    assignee: Option<&DecisionAssigneeDto>,
    workflow_space_id: &str,
    caller_user_id: &str,
    caller_team_ids: &HashSet<String>,
    for_whom: &str,
) -> bool {
    match for_whom {
        "me" => matches!(
            assignee,
            Some(DecisionAssigneeDto::Person { person_id, .. }) if person_id == caller_user_id
        ),
        "all" => true,
        _ => match assignee {
            None => caller_team_ids.contains(workflow_space_id),
            Some(DecisionAssigneeDto::Team { team_id, .. }) => caller_team_ids.contains(team_id),
            Some(DecisionAssigneeDto::Person { .. }) => false,
        },
    }
}

/// The queues a caller may ask for.
pub(crate) const QUEUES: [&str; 3] = ["me", "team", "all"];

pub(crate) fn humanise_identifier(raw: &str) -> String {
    let replaced = raw.replace(['_', '-'], " ");
    let mut spaced = String::with_capacity(replaced.len());
    let mut prev_lower = false;
    for ch in replaced.chars() {
        if prev_lower && ch.is_ascii_uppercase() {
            spaced.push(' ');
        }
        prev_lower = ch.is_ascii_lowercase();
        spaced.push(ch);
    }
    let trimmed = spaced.trim().to_ascii_lowercase();
    let mut chars = trimmed.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn humanise_value(value: &Value) -> String {
    match value {
        Value::Bool(b) => if *b { "Yes" } else { "No" }.to_owned(),
        Value::String(s) => humanise_identifier(s),
        Value::Number(n) => n.to_string(),
        Value::Null => "None".to_owned(),
        other => other.to_string(),
    }
}

pub(crate) fn format_fact_value(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => if *b { "Yes" } else { "No" }.to_owned(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

pub(crate) fn answer_from_schema(schema: Option<&Value>) -> DecisionAnswerDto {
    let Some(obj) = schema.and_then(Value::as_object) else {
        return DecisionAnswerDto::Form {
            schema: BTreeMap::new(),
        };
    };
    if obj.len() == 1
        && let Some((field, field_val)) = obj.iter().next()
        && let Some(field_obj) = field_val.as_object()
    {
        let enum_options = field_obj.get("enumOptions").and_then(Value::as_array);
        let default = field_obj.get("default").cloned().unwrap_or(Value::Null);
        let find_option = |val: &Value| {
            let named = enum_options.and_then(|opts| {
                opts.iter()
                    .find(|opt| opt.get("value").is_some_and(|v| v == val))
            });
            let label = named
                .and_then(|opt| opt.get("label").and_then(Value::as_str))
                .map(str::to_owned)
                .unwrap_or_else(|| humanise_value(val));
            let effect = named
                .and_then(|opt| opt.get("description").and_then(Value::as_str))
                .map(str::to_owned);
            DecisionAnswerOptionDto {
                value: val.clone(),
                label,
                effect,
            }
        };

        if let Some(enum_vals) = field_obj.get("enum").and_then(Value::as_array)
            && !enum_vals.is_empty()
        {
            return DecisionAnswerDto::Choice {
                field: field.clone(),
                options: enum_vals.iter().map(find_option).collect(),
                default,
            };
        }
        if field_obj.get("type").and_then(Value::as_str) == Some("boolean") {
            return DecisionAnswerDto::Choice {
                field: field.clone(),
                options: [Value::Bool(true), Value::Bool(false)]
                    .iter()
                    .map(find_option)
                    .collect(),
                default,
            };
        }
    }

    let schema_map: BTreeMap<String, Value> =
        obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    DecisionAnswerDto::Form { schema: schema_map }
}

pub(crate) fn answer_label(answer: &DecisionAnswerDto, value: &Value) -> String {
    match answer {
        DecisionAnswerDto::Choice { options, .. } => options
            .iter()
            .find(|opt| &opt.value == value)
            .map(|opt| opt.label.clone())
            .unwrap_or_else(|| humanise_value(value)),
        DecisionAnswerDto::Form { schema } => {
            form_answer_label(schema, value).unwrap_or_else(|| "Answered".to_owned())
        }
    }
}

/// What a form's answer chose, by its choice field: `decision` first, then any
/// field with a set of values or a yes/no, read as its option's label.
fn form_answer_label(schema: &BTreeMap<String, Value>, value: &Value) -> Option<String> {
    let fields = match schema.get("properties").and_then(Value::as_object) {
        Some(properties) => properties
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        None => schema.clone(),
    };
    let is_choice = |field: &Value| {
        field.get("enum").and_then(Value::as_array).is_some()
            || field.get("type").and_then(Value::as_str) == Some("boolean")
    };
    let chosen = fields
        .get("decision")
        .map(|field| ("decision", field))
        .into_iter()
        .chain(
            fields
                .iter()
                .filter(|(_, field)| is_choice(field))
                .map(|(name, field)| (name.as_str(), field)),
        )
        .find_map(|(name, field)| {
            let answered = value.get(name).filter(|v| !v.is_null())?;
            Some((field, answered))
        })?;
    let (field, answered) = chosen;
    let named = field
        .get("enumOptions")
        .and_then(Value::as_array)
        .and_then(|options| {
            options
                .iter()
                .find(|option| option.get("value") == Some(answered))
        })
        .and_then(|option| option.get("label").and_then(Value::as_str))
        .map(str::to_owned);
    Some(named.unwrap_or_else(|| humanise_value(answered)))
}

/// The reason given with a form's answer, where it has a field for one.
fn answer_reason(value: &Value) -> Option<String> {
    ["reason", "note", "comment", "comments"]
        .iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .map(str::to_owned)
}

fn validate_instance_id(instance_id: &str) -> Result<(), WorkflowRuntimeError> {
    Uuid::parse_str(instance_id).map_err(|_| {
        WorkflowRuntimeError::InvalidRequest(
            "Invalid instance ID format. Instance ID must be a valid UUID".to_string(),
        )
    })?;
    Ok(())
}

fn schema_format(schema: Option<&Value>) -> &'static str {
    if schema
        .and_then(Value::as_object)
        .is_some_and(|object| object.contains_key("properties"))
    {
        "json_schema"
    } else {
        "runtara_schema_field_map"
    }
}

pub(crate) fn map_execution_error(error: ExecutionError) -> WorkflowRuntimeError {
    match error {
        ExecutionError::ValidationError(message) => WorkflowRuntimeError::InvalidRequest(message),
        ExecutionError::NotFound(message) | ExecutionError::WorkflowNotFound(message) => {
            WorkflowRuntimeError::NotFound(message)
        }
        ExecutionError::NotConnected(_) => WorkflowRuntimeError::RuntimeUnavailable,
        _ => WorkflowRuntimeError::Runtime(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_validation_enforces_2000_char_limit_and_surfaces_message() {
        assert!(validate_note(None).is_ok());
        assert!(validate_note(Some(&"a".repeat(2000))).is_ok());
        let err = validate_note(Some(&"a".repeat(2001))).unwrap_err();
        let (status, code, message) = err.public_error();
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(code, InputSubmissionCode::InputInvalidRequest);
        assert!(message.contains("2000"), "unexpected message: {message}");
    }

    #[test]
    fn answer_from_schema_handles_enum_options_boolean_and_form() {
        let enum_schema = json!({
            "decision": {
                "type": "string",
                "enum": ["approve", "send_replacement"],
                "enumOptions": [
                    { "value": "approve", "label": "Approve refund", "description": "Refunds customer" },
                    { "value": "send_replacement", "label": "Ship replacement" }
                ],
                "default": "approve"
            }
        });
        let choice = answer_from_schema(Some(&enum_schema));
        assert_eq!(
            choice,
            DecisionAnswerDto::Choice {
                field: "decision".into(),
                options: vec![
                    DecisionAnswerOptionDto {
                        value: json!("approve"),
                        label: "Approve refund".into(),
                        effect: Some("Refunds customer".into()),
                    },
                    DecisionAnswerOptionDto {
                        value: json!("send_replacement"),
                        label: "Ship replacement".into(),
                        effect: None,
                    },
                ],
                default: json!("approve"),
            }
        );
        assert_eq!(answer_label(&choice, &json!("approve")), "Approve refund");

        let bool_schema = json!({
            "approved": { "type": "boolean" }
        });
        let bool_choice = answer_from_schema(Some(&bool_schema));
        assert_eq!(answer_label(&bool_choice, &json!(true)), "Yes");
        assert_eq!(answer_label(&bool_choice, &json!(false)), "No");

        // A form is labelled by what its choice field chose, not "Answered".
        let form = answer_from_schema(Some(&json!({
            "decision": { "type": "string", "enum": ["approved", "rejected"] },
            "reason": { "type": "string" }
        })));
        let answer = json!({ "decision": "rejected", "reason": "Over budget" });
        assert_eq!(answer_label(&form, &answer), "Rejected");
        assert_eq!(answer_reason(&answer).as_deref(), Some("Over budget"));
        let json_schema_form = answer_from_schema(Some(&json!({
            "type": "object",
            "properties": {
                "approved": { "type": "boolean" },
                "comment": { "type": "string" }
            }
        })));
        assert_eq!(
            answer_label(&json_schema_form, &json!({ "approved": true })),
            "Yes"
        );
        let free_text = answer_from_schema(Some(&json!({
            "summary": { "type": "string" },
            "reason": { "type": "string" }
        })));
        assert_eq!(
            answer_label(&free_text, &json!({ "summary": "ok" })),
            "Answered"
        );

        let form_schema = json!({
            "a": { "type": "string" },
            "b": { "type": "number" }
        });
        assert!(matches!(
            answer_from_schema(Some(&form_schema)),
            DecisionAnswerDto::Form { .. }
        ));
    }

    #[test]
    fn receipt_serializes_decision_without_top_level_payload() {
        let now = Utc::now();
        let receipt = WorkflowActionReceipt {
            receipt_id: "rcp_1".into(),
            request_id: "req_1".into(),
            accepted_at: now,
            decision: Some(DecisionDto {
                id: "req_1".into(),
                request_id: "req_1".into(),
                run_id: "run_1".into(),
                workflow_id: "wf_1".into(),
                workflow_name: "Order Review".into(),
                space_id: String::new(),
                space_path: String::new(),
                question: "Approve?".into(),
                why: None,
                facts: vec![],
                question_key: "wf_1/approve".into(),
                fact_values: BTreeMap::new(),
                warning: None,
                answer: DecisionAnswerDto::Choice {
                    field: "approved".into(),
                    options: vec![],
                    default: Value::Null,
                },
                bulk: true,
                assignee: None,
                deadline: None,
                asked_at: now,
                status: "answered".into(),
                answered: Some(DecisionAnsweredDto {
                    value: json!(true),
                    label: "Yes".into(),
                    note: Some("Looks good".into()),
                    by: "user_1".into(),
                    at: now,
                }),
                run_label: None,
                closure_reason: None,
            }),
        };
        let value = serde_json::to_value(&receipt).unwrap();
        assert!(value.get("payload").is_none());
        assert_eq!(value["receiptId"], "rcp_1");
        assert_eq!(value["decision"]["status"], "answered");
        assert_eq!(value["decision"]["answered"]["note"], "Looks good");
        assert_eq!(value["decision"]["answer"]["kind"], "choice");
    }

    #[test]
    fn build_decision_from_source_projects_m5_fields_and_fallback_warning() {
        let now = Utc::now();
        let spec = InputRequestSpec {
            signal_id: "inst-1/root/wait".into(),
            response_schema: Some(json!({
                "decision": {
                    "type": "string",
                    "enum": ["approve", "reject"],
                    "enumOptions": [
                        { "value": "approve", "label": "Approve order", "description": "Continues fulfillment" },
                        { "value": "reject", "label": "Cancel order" }
                    ],
                    "default": "approve"
                }
            })),
            metadata: json!({
                "step_name": "Approve purchase",
                "message": "Budget exceeded",
                "action_key": "purchase_approval",
                "context_order": ["amount", "vendor_name"],
                "context": {
                    "vendor_name": "Acme",
                    "amount": "$7,500"
                },
                "assignee": { "kind": "person", "personId": "usr_alice" },
                "on_timeout": "remind"
            }),
            deadline: Some(now),
            on_timeout: runtara_dsl::ActionTimeoutBehavior::Remind,
        };
        let mut workflows = HashMap::new();
        workflows.insert(
            "wf_procure".to_owned(),
            WorkflowEnrichment {
                workflow_name: "Procurement".into(),
                space_id: "sp_fin".into(),
                space_path: "Finance › Purchasing".into(),
                definition: Some(json!({
                    "steps": {
                        "wait": {
                            "stepType": "WaitForSignal",
                            "name": "Approve purchase for [vendor]",
                            "action": {
                                "key": "purchase_approval",
                                "warning": {
                                    "fact": "amount",
                                    "op": "gt",
                                    "value": 5000,
                                    "text": "High amount requires CFO sign-off"
                                }
                            }
                        }
                    }
                })),
            },
        );
        let mut members = HashMap::new();
        members.insert("usr_alice".to_owned(), "Alice Smith".to_owned());
        let ctx = DecisionProjectionContext {
            workflows,
            members,
            spaces_by_id: HashMap::new(),
            caller_team_ids: HashSet::new(),
        };

        let row = DecisionSourceRow {
            tenant_id: "t1".into(),
            instance_id: "inst-1".into(),
            instance_status: "suspended".into(),
            image_name: "wf_procure:3".into(),
            request_id: "req_1".into(),
            signal_id: "inst-1/root/wait".into(),
            action_key: Some("purchase_approval".into()),
            spec: serde_json::to_string(&spec).unwrap(),
            created_at: now,
            deadline: Some(now),
            on_timeout: "remind".into(),
            reminded_at: Some(now),
            state: "accepted".into(),
            receipt_id: Some(Uuid::new_v4()),
            operation_id: Some("op-1".into()),
            accepted_payload: Some(serde_json::to_vec(&json!({"decision":"approve"})).unwrap()),
            acceptance_context: None,
            accepted_at: Some(now),
            note: Some("Verified with VP".into()),
            answered_by: Some("usr_alice".into()),
            closure_reason: None,
            closed_at: None,
            run_label: Some("Order 1042".into()),
        };

        let d = build_decision_from_source(&ctx, &row, None);
        assert_eq!(d.workflow_id, "wf_procure");
        assert_eq!(d.workflow_name, "Procurement");
        assert_eq!(d.space_id, "sp_fin");
        assert_eq!(d.space_path, "Finance › Purchasing");
        assert_eq!(d.question, "Approve purchase");
        assert_eq!(d.why.as_deref(), Some("Budget exceeded"));
        assert_eq!(d.question_key, "wf_procure/purchase_approval");
        assert_eq!(
            d.facts.iter().map(|f| f.label.as_str()).collect::<Vec<_>>(),
            vec!["Amount", "Vendor name"]
        );
        assert_eq!(d.fact_values["amount"], json!(7500.0));
        assert_eq!(
            d.warning.as_deref(),
            Some("High amount requires CFO sign-off")
        );
        assert_eq!(
            d.assignee,
            Some(DecisionAssigneeDto::Person {
                person_id: "usr_alice".into(),
                name: "Alice Smith".into(),
            })
        );
        assert_eq!(
            d.deadline,
            Some(DecisionDeadlineDto {
                at: now,
                on_timeout: "remind".into(),
            })
        );
        assert_eq!(d.status, "answered");
        let answered = d.answered.clone().unwrap();
        assert_eq!(answered.value, json!("approve"));
        assert_eq!(answered.label, "Approve order");
        assert_eq!(answered.note.as_deref(), Some("Verified with VP"));
        assert_eq!(answered.by, "usr_alice");
        assert_eq!(d.run_label.as_deref(), Some("Order 1042"));
        assert_eq!(
            serde_json::to_value(&d).unwrap()["runLabel"],
            json!("Order 1042")
        );
    }

    #[test]
    fn a_closed_decision_says_it_is_closed_and_why() {
        let now = Utc::now();
        let spec = InputRequestSpec {
            signal_id: "inst-1/root/wait".into(),
            response_schema: None,
            metadata: json!({ "message": "Approve?" }),
            deadline: Some(now),
            on_timeout: Default::default(),
        };
        let mut row = DecisionSourceRow {
            tenant_id: "t1".into(),
            instance_id: "inst-1".into(),
            instance_status: "running".into(),
            image_name: "wf_procure:3".into(),
            request_id: "req_1".into(),
            signal_id: "inst-1/root/wait".into(),
            action_key: None,
            spec: serde_json::to_string(&spec).unwrap(),
            created_at: now,
            deadline: Some(now),
            on_timeout: "fail".into(),
            reminded_at: None,
            state: "closed".into(),
            receipt_id: None,
            operation_id: None,
            accepted_payload: None,
            acceptance_context: None,
            accepted_at: None,
            note: None,
            answered_by: None,
            closure_reason: Some("expired".into()),
            closed_at: Some(now),
            run_label: None,
        };
        let ctx = DecisionProjectionContext {
            workflows: HashMap::new(),
            members: HashMap::new(),
            spaces_by_id: HashMap::new(),
            caller_team_ids: HashSet::new(),
        };

        let closed = build_decision_from_source(&ctx, &row, None);
        assert_eq!(closed.status, "closed");
        assert_eq!(closed.closure_reason.as_deref(), Some("expired"));
        assert_eq!(
            serde_json::to_value(&closed).unwrap()["closureReason"],
            json!("expired")
        );

        row.state = "open".into();
        row.deadline = Some(now + chrono::Duration::minutes(5));
        row.closure_reason = None;
        row.closed_at = None;
        let open = build_decision_from_source(&ctx, &row, None);
        assert_eq!(open.status, "open");
        assert!(
            serde_json::to_value(&open)
                .unwrap()
                .get("closureReason")
                .is_none()
        );

        // Open row past its non-remind deadline normalizes to closed / expired.
        row.deadline = Some(now - chrono::Duration::minutes(5));
        let expired_open = build_decision_from_source(&ctx, &row, None);
        assert_eq!(expired_open.status, "closed");
        assert_eq!(expired_open.closure_reason.as_deref(), Some("expired"));

        // Open row with remind timeout stays open past its deadline.
        row.on_timeout = "remind".into();
        let remind_open = build_decision_from_source(&ctx, &row, None);
        assert_eq!(remind_open.status, "open");
        assert!(remind_open.closure_reason.is_none());

        // Open row whose instance terminated normalizes to closed / instance_terminated.
        row.instance_status = "completed".into();
        let terminated_open = build_decision_from_source(&ctx, &row, None);
        assert_eq!(terminated_open.status, "closed");
        assert_eq!(
            terminated_open.closure_reason.as_deref(),
            Some("instance_terminated")
        );
    }

    #[test]
    fn a_decision_says_which_record_it_is_about() {
        let spec = InputRequestSpec {
            signal_id: "inst-1/root/wait".into(),
            response_schema: None,
            metadata: json!({
                "action_key": "credit_limit",
                "correlation": {"customer": "Kestrel Electrical", "requestedLimit": 1},
                "context": {"currentLimit": 5000, "requestedLimit": 9000},
            }),
            deadline: None,
            on_timeout: Default::default(),
        };
        let d = project_decision_dto(
            &DecisionProjectionContext::default(),
            "wf",
            "inst-1",
            "req_1",
            None,
            &spec,
            Utc::now(),
            None,
            "fail",
            "open",
            None,
            None,
            None,
            None,
        );
        assert_eq!(
            d.facts
                .iter()
                .map(|f| (f.label.as_str(), f.value.as_str()))
                .collect::<Vec<_>>(),
            [
                ("Customer", "Kestrel Electrical"),
                ("currentLimit", "5000"),
                ("requestedLimit", "9000"),
            ]
        );
        assert_eq!(d.fact_values["customer"], json!("Kestrel Electrical"));
        assert_eq!(d.fact_values["requestedLimit"], json!(9000));
    }

    #[test]
    fn an_unnamed_wait_is_titled_by_its_action_key_or_its_workflow() {
        let now = Utc::now();
        let mut workflows = HashMap::new();
        workflows.insert(
            "wf_orders".to_owned(),
            WorkflowEnrichment {
                workflow_name: "Order intake".into(),
                space_id: String::new(),
                space_path: String::new(),
                definition: None,
            },
        );
        let ctx = DecisionProjectionContext {
            workflows,
            members: HashMap::new(),
            spaces_by_id: HashMap::new(),
            caller_team_ids: HashSet::new(),
        };
        let question = |metadata: Value| {
            let spec = InputRequestSpec {
                signal_id: "inst-1/root/wait".into(),
                response_schema: None,
                metadata,
                deadline: None,
                on_timeout: Default::default(),
            };
            project_decision_dto(
                &ctx,
                "wf_orders",
                "inst-1",
                "req_1",
                None,
                &spec,
                now,
                None,
                "fail",
                "open",
                None,
                None,
                None,
                None,
            )
            .question
        };
        assert_eq!(
            question(json!({"step_name": "Unnamed", "action_key": "large_order_approval"})),
            "Large order approval"
        );
        assert_eq!(question(json!({"step_name": "Unnamed"})), "Order intake");
    }

    #[test]
    fn waits_on_and_question_template_masking_follow_m5_rules() {
        let mut my_teams = HashSet::new();
        my_teams.insert("team_fin".to_owned());

        let mine = DecisionAssigneeDto::Person {
            person_id: "u1".into(),
            name: "Me".into(),
        };
        let other_person = DecisionAssigneeDto::Person {
            person_id: "u2".into(),
            name: "Other".into(),
        };
        let my_team = DecisionAssigneeDto::Team {
            team_id: "team_fin".into(),
            team_name: "Finance".into(),
        };
        let other_team = DecisionAssigneeDto::Team {
            team_id: "team_ops".into(),
            team_name: "Ops".into(),
        };

        let w = |assignee: Option<&DecisionAssigneeDto>, space: &str, queue: &str| {
            waits_on(assignee, space, "u1", &my_teams, queue)
        };
        assert!(w(Some(&mine), "sp_x", "me"));
        assert!(!w(Some(&other_person), "sp_x", "me"));
        assert!(!w(None, "sp_x", "me"));
        assert!(!w(Some(&my_team), "sp_x", "me"));

        // `team`: unassigned decisions only of the spaces the caller works in.
        assert!(w(None, "team_fin", "team"));
        assert!(!w(None, "team_ops", "team"));
        assert!(w(Some(&my_team), "team_ops", "team"));
        assert!(!w(Some(&other_team), "team_fin", "team"));
        assert!(!w(Some(&mine), "team_fin", "team"));
        assert!(!waits_on(None, "team_fin", "u1", &HashSet::new(), "team"));

        // `all`: everyone's.
        assert!(w(Some(&other_person), "team_ops", "all"));
        assert!(w(None, "team_ops", "all"));

        let parents: HashMap<String, Option<String>> = [
            ("top", None),
            ("team_fin", Some("top")),
            ("fin_ap", Some("team_fin")),
            ("fin_ap_eu", Some("fin_ap")),
            ("team_ops", Some("top")),
        ]
        .into_iter()
        .map(|(id, parent)| (id.to_owned(), parent.map(str::to_owned)))
        .collect();
        let mut expanded: Vec<_> = with_sub_spaces(&my_teams, &parents).into_iter().collect();
        expanded.sort();
        assert_eq!(expanded, ["fin_ap", "fin_ap_eu", "team_fin"]);

        assert_eq!(
            mask_question_template("Approve [amount] for [vendor name]"),
            "Approve … for …"
        );
    }

    #[test]
    fn decision_deadline_projects_fallback_remind_and_fail_and_preserves_context_order() {
        let now = Utc::now();
        let project = |metadata: Value, on_timeout_col: &str| {
            let spec = InputRequestSpec {
                signal_id: "inst-1/root/wait".into(),
                response_schema: None,
                metadata,
                deadline: Some(now),
                on_timeout: Default::default(),
            };
            project_decision_dto(
                &DecisionProjectionContext::default(),
                "wf",
                "inst-1",
                "req_1",
                None,
                &spec,
                now,
                Some(now),
                on_timeout_col,
                "open",
                None,
                None,
                None,
                None,
            )
        };

        let fallback = project(
            json!({
                "on_timeout": "fallback",
                "context": {"z": 1, "a": 2, "m": 3},
                "context_order": ["z", "a", "m"]
            }),
            "fail",
        );
        assert_eq!(
            fallback.deadline.as_ref().map(|d| d.on_timeout.as_str()),
            Some("fallback")
        );
        assert_eq!(
            fallback
                .facts
                .iter()
                .map(|f| f.label.as_str())
                .collect::<Vec<_>>(),
            ["Z", "A", "M"]
        );

        let remind = project(json!({"on_timeout": "fallback"}), "remind");
        assert_eq!(
            remind.deadline.as_ref().map(|d| d.on_timeout.as_str()),
            Some("remind")
        );

        let remind_from_meta = project(json!({"on_timeout": "remind"}), "fail");
        assert_eq!(
            remind_from_meta
                .deadline
                .as_ref()
                .map(|d| d.on_timeout.as_str()),
            Some("remind")
        );

        let fail = project(json!({}), "fail");
        assert_eq!(
            fail.deadline.as_ref().map(|d| d.on_timeout.as_str()),
            Some("fail")
        );
    }
}

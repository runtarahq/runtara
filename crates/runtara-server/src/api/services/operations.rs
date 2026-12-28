use super::workflow_runtime::{
    DecisionAnswerDto, DecisionAssigneeDto, DecisionDto, DecisionProjectionContext, QUEUES,
    WorkflowRuntimeError, answer_from_schema, build_decision_from_source, fact_label_for_key,
    find_wait_step_for_action, infer_fact_type, mask_question_template, validate_note, waits_on,
};
use crate::{
    api::{
        dto::operations::{
            AnswerManyResultDto, BatchInvalidItemDto, DecisionFactSchemaDto, DecisionQuestionDto,
            DecisionQuestionsResponseDto, DecisionsResponseDto, InboxCountsDto, OperationQueue,
            QueryOperationRequests, SubmitBatchRequestDto,
        },
        repositories::operations::OperationsRepository,
    },
    auth::AuthContext,
    authz::Permission,
    runtime_client::RuntimeClient,
};
use chrono::Utc;
use runtara_core::persistence::inputs::{
    InputBatchReceipt, InputError, InputRequestSpec, normalize_input_note,
};
use runtara_environment::operations::DecisionSourceRow;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

pub const MAX_BATCH_DECISIONS: usize = 200;

/// Discover decision queues for the `for=me|team|all` inbox (`GET /api/runtime/operations/queues?for=...`).
pub async fn discover_decision_questions(
    pool: &sqlx::PgPool,
    client: &RuntimeClient,
    auth: &AuthContext,
    for_whom: &str,
) -> Result<DecisionQuestionsResponseDto, WorkflowRuntimeError> {
    if !QUEUES.contains(&for_whom) {
        return Err(WorkflowRuntimeError::InvalidRequest(
            "Query parameter 'for' must be 'me', 'team' or 'all'".to_string(),
        ));
    }
    let rows = client
        .list_decision_sources(&auth.org_id, false)
        .await
        .map_err(|e| WorkflowRuntimeError::Runtime(e.to_string()))?;
    let proj_ctx = DecisionProjectionContext::load(pool, &auth.org_id, &auth.user_id).await;
    let can_edit = auth
        .api_key_scope
        .permits(Some(Permission::WorkflowUpdate), &axum::http::Method::PUT)
        && auth.role.is_none_or(|role| {
            crate::authz::access_for(role, Permission::WorkflowUpdate) != crate::authz::Access::Deny
        });

    let mut grouped: BTreeMap<String, Vec<(&DecisionSourceRow, DecisionDto)>> = BTreeMap::new();
    for row in &rows {
        let decision = build_decision_from_source(&proj_ctx, row, None);
        if waits_on(
            decision.assignee.as_ref(),
            &decision.space_id,
            &auth.user_id,
            &proj_ctx.caller_team_ids,
            for_whom,
        ) {
            grouped
                .entry(decision.question_key.clone())
                .or_default()
                .push((row, decision));
        }
    }

    let mut items = Vec::with_capacity(grouped.len());
    for (key, group) in grouped {
        let open = group.len() as i64;
        let oldest_at = group.iter().map(|(_, d)| d.asked_at).min().unwrap();
        let (newest_row, newest) = group
            .iter()
            .max_by_key(|(_, d)| d.asked_at)
            .expect("non-empty group");

        let spec: Option<InputRequestSpec> = serde_json::from_str(&newest_row.spec).ok();
        let metadata = spec.as_ref().and_then(|s| s.metadata.as_object());
        let action_key = key
            .split_once('/')
            .map(|(_, ak)| ak)
            .unwrap_or(key.as_str());
        let wf_enrichment = proj_ctx.workflows.get(&newest.workflow_id);
        let live_step = wf_enrichment
            .and_then(|w| w.definition.as_ref())
            .and_then(|def| find_wait_step_for_action(def, action_key));

        let raw_question = live_step
            .and_then(|step| step.get("name").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(newest.question.as_str());
        let question = mask_question_template(raw_question);

        let answers = match live_step
            .and_then(|step| step.get("responseSchema"))
            .map(|rs| answer_from_schema(Some(rs)))
        {
            Some(DecisionAnswerDto::Choice { options, .. }) if !options.is_empty() => options,
            _ => match &newest.answer {
                DecisionAnswerDto::Choice { options, .. } => options.clone(),
                DecisionAnswerDto::Form { .. } => Vec::new(),
            },
        };

        let facts = question_facts(metadata, live_step);

        items.push(DecisionQuestionDto {
            key,
            question,
            workflow_id: newest.workflow_id.clone(),
            workflow_name: newest.workflow_name.clone(),
            space_path: newest.space_path.clone(),
            open,
            oldest_at,
            facts,
            answers,
            can_edit,
        });
    }

    items.sort_by(|a, b| {
        b.open
            .cmp(&a.open)
            .then_with(|| a.oldest_at.cmp(&b.oldest_at))
            .then_with(|| a.key.cmp(&b.key))
    });

    Ok(DecisionQuestionsResponseDto { items })
}

/// The fact columns of a question: its correlation's keys first (they say which record each
/// decision is about), then its context's, in the order the wait step gives them. A key the
/// context also has stays where the context puts it.
fn question_facts(
    metadata: Option<&serde_json::Map<String, Value>>,
    live_step: Option<&Value>,
) -> Vec<DecisionFactSchemaDto> {
    let ctx_obj = metadata.and_then(|m| m.get("context").and_then(Value::as_object));
    let corr_obj = metadata.and_then(|m| m.get("correlation").and_then(Value::as_object));
    let live_ctx_obj =
        live_step.and_then(|s| s.pointer("/action/context").and_then(Value::as_object));
    let in_context = |k: &str| {
        ctx_obj.is_some_and(|o| o.contains_key(k))
            || live_ctx_obj.is_some_and(|o| o.contains_key(k))
    };
    let mut fact_keys: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for corr in [
        live_step.and_then(|s| s.pointer("/action/correlation").and_then(Value::as_object)),
        corr_obj,
    ]
    .into_iter()
    .flatten()
    {
        for k in corr.keys() {
            if !in_context(k) && seen.insert(k.clone()) {
                fact_keys.push(k.clone());
            }
        }
    }
    if let Some(order) = metadata.and_then(|m| m.get("context_order").and_then(Value::as_array)) {
        for k in order.iter().filter_map(Value::as_str) {
            if seen.insert(k.to_owned()) {
                fact_keys.push(k.to_owned());
            }
        }
    }
    for obj in [live_ctx_obj, ctx_obj].into_iter().flatten() {
        for k in obj.keys() {
            if seen.insert(k.clone()) {
                fact_keys.push(k.clone());
            }
        }
    }
    fact_keys
        .into_iter()
        .map(|k| {
            let raw_val = ctx_obj
                .and_then(|obj| obj.get(&k))
                .or_else(|| corr_obj.and_then(|obj| obj.get(&k)))
                .unwrap_or(&Value::Null);
            DecisionFactSchemaDto {
                label: fact_label_for_key(&k),
                fact_type: infer_fact_type(raw_val).to_owned(),
                key: k,
            }
        })
        .collect()
}

/// Query cross-workflow inbox decisions (`POST /api/runtime/operations/requests/query`).
pub async fn query_inbox_decisions(
    pool: &sqlx::PgPool,
    client: &RuntimeClient,
    auth: &AuthContext,
    body: &QueryOperationRequests,
) -> Result<DecisionsResponseDto, WorkflowRuntimeError> {
    let for_whom = body.for_whom.as_deref().unwrap_or("me");
    if !QUEUES.contains(&for_whom) {
        return Err(WorkflowRuntimeError::InvalidRequest(
            "Field 'for' must be 'me', 'team' or 'all'".to_string(),
        ));
    }
    let status = body.status.as_deref().unwrap_or("open");
    if status != "open" && status != "all" {
        return Err(WorkflowRuntimeError::InvalidRequest(
            "Field 'status' must be 'open' or 'all'".to_string(),
        ));
    }
    let sort = body.sort.as_deref().unwrap_or("asked");
    let valid_sort = sort == "asked"
        || sort == "-asked"
        || sort
            .strip_prefix("-f.")
            .or_else(|| sort.strip_prefix("f."))
            .is_some_and(is_valid_fact_key);
    if !valid_sort {
        return Err(WorkflowRuntimeError::InvalidRequest(format!(
            "Unsupported sort '{sort}'"
        )));
    }
    for raw_key in body.filters.keys() {
        let Some(rest) = raw_key.strip_prefix("f.") else {
            return Err(WorkflowRuntimeError::InvalidRequest(format!(
                "Unsupported filter key '{raw_key}'"
            )));
        };
        let fk = rest
            .strip_suffix(".min")
            .or_else(|| rest.strip_suffix(".max"))
            .unwrap_or(rest);
        if !is_valid_fact_key(fk) {
            return Err(WorkflowRuntimeError::InvalidRequest(format!(
                "Unsupported filter key '{raw_key}'"
            )));
        }
    }

    let rows = client
        .list_decision_sources(&auth.org_id, status == "all")
        .await
        .map_err(|e| WorkflowRuntimeError::Runtime(e.to_string()))?;
    let proj_ctx = DecisionProjectionContext::load(pool, &auth.org_id, &auth.user_id).await;

    let mut me_count = 0i64;
    let mut team_count = 0i64;
    let mut all_count = 0i64;
    let mut items = Vec::new();

    for row in &rows {
        let decision = build_decision_from_source(&proj_ctx, row, None);
        let in_queue = |queue: &str| {
            waits_on(
                decision.assignee.as_ref(),
                &decision.space_id,
                &auth.user_id,
                &proj_ctx.caller_team_ids,
                queue,
            )
        };
        if decision.status == "open" {
            all_count += 1;
            if in_queue("me") {
                me_count += 1;
            }
            if in_queue("team") {
                team_count += 1;
            }
        }
        if status == "open" && decision.status != "open" {
            continue;
        }
        if !in_queue(for_whom) {
            continue;
        }
        if let Some(q) = body.question.as_deref().filter(|s| !s.is_empty())
            && decision.question_key != q
        {
            continue;
        }
        if !matches_fact_filters(&decision, &body.filters) {
            continue;
        }
        items.push(decision);
    }

    items.sort_by(|a, b| {
        if sort == "-asked" {
            return b.asked_at.cmp(&a.asked_at).then_with(|| a.id.cmp(&b.id));
        }
        if let Some(fk) = sort.strip_prefix("-f.").or_else(|| sort.strip_prefix("f.")) {
            let desc = sort.starts_with('-');
            let cmp = compare_optional_fact_values(a.fact_values.get(fk), b.fact_values.get(fk));
            if cmp != Ordering::Equal {
                return if desc { cmp.reverse() } else { cmp };
            }
        }
        a.asked_at.cmp(&b.asked_at).then_with(|| a.id.cmp(&b.id))
    });

    Ok(DecisionsResponseDto {
        items,
        counts: InboxCountsDto {
            me: me_count,
            team: team_count,
            all: all_count,
        },
    })
}

fn is_valid_fact_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 256 && !key.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn matches_fact_filters(decision: &DecisionDto, filters: &BTreeMap<String, Value>) -> bool {
    for (raw_key, raw_val) in filters {
        let Some(rest) = raw_key.strip_prefix("f.") else {
            continue;
        };
        if raw_val.is_null() {
            continue;
        }
        if let Some(s) = raw_val.as_str()
            && s.trim().is_empty()
        {
            continue;
        }

        if let Some(fk) = rest.strip_suffix(".min") {
            let Some(val) = decision.fact_values.get(fk).filter(|v| !v.is_null()) else {
                return false;
            };
            if !matches!(
                compare_fact_with_bound(val, raw_val),
                Some(Ordering::Equal | Ordering::Greater)
            ) {
                return false;
            }
        } else if let Some(fk) = rest.strip_suffix(".max") {
            let Some(val) = decision.fact_values.get(fk).filter(|v| !v.is_null()) else {
                return false;
            };
            if !matches!(
                compare_fact_with_bound(val, raw_val),
                Some(Ordering::Equal | Ordering::Less)
            ) {
                return false;
            }
        } else {
            let Some(val) = decision.fact_values.get(rest).filter(|v| !v.is_null()) else {
                return false;
            };
            let bound_num = value_as_f64(raw_val);
            if let (Some(left_num), Some(right_num)) = (val.as_f64(), bound_num) {
                if (left_num - right_num).abs() > f64::EPSILON {
                    return false;
                }
            } else {
                let needle = value_to_filter_string(raw_val).to_lowercase();
                let hay = value_to_filter_string(val).to_lowercase();
                if !hay.contains(&needle) {
                    return false;
                }
            }
        }
    }
    true
}

fn value_as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|n| n.is_finite()),
        _ => None,
    }
}

fn value_to_filter_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => if *b { "Yes" } else { "No" }.to_owned(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn compare_fact_with_bound(val: &Value, bound: &Value) -> Option<Ordering> {
    match (value_as_f64(val), value_as_f64(bound)) {
        (Some(l), Some(r)) => l.partial_cmp(&r),
        (Some(_), None) | (None, Some(_)) => None,
        (None, None) => {
            let ls = value_to_filter_string(val);
            let rs = value_to_filter_string(bound);
            Some(ls.cmp(&rs))
        }
    }
}

fn compare_optional_fact_values(a: Option<&Value>, b: Option<&Value>) -> Ordering {
    let a_present = a.filter(|v| !v.is_null());
    let b_present = b.filter(|v| !v.is_null());
    match (a_present, b_present) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(lv), Some(rv)) => {
            if let (Some(ln), Some(rn)) = (value_as_f64(lv), value_as_f64(rv)) {
                ln.partial_cmp(&rn).unwrap_or(Ordering::Equal)
            } else {
                value_to_filter_string(lv).cmp(&value_to_filter_string(rv))
            }
        }
    }
}

/// Look up a single decision (`GET /api/runtime/operations/requests/{requestId}`).
pub async fn get_single_decision(
    pool: &sqlx::PgPool,
    client: &RuntimeClient,
    auth: &AuthContext,
    request_id: &str,
) -> Result<DecisionDto, WorkflowRuntimeError> {
    let row = client
        .get_decision_source(&auth.org_id, request_id)
        .await
        .map_err(|e| WorkflowRuntimeError::Runtime(e.to_string()))?
        .ok_or_else(|| WorkflowRuntimeError::NotFound("Decision request not found".into()))?;

    let proj_ctx = DecisionProjectionContext::load(pool, &auth.org_id, &auth.user_id).await;
    Ok(project_single_decision(&proj_ctx, &row))
}

/// Project a single fetched decision source row, including closed and inactive-open rows.
fn project_single_decision(
    proj_ctx: &DecisionProjectionContext,
    row: &runtara_environment::operations::DecisionSourceRow,
) -> DecisionDto {
    build_decision_from_source(proj_ctx, row, None)
}

/// Answer up to 200 choice decisions independently (`POST /api/runtime/operations/requests/submit-batch`).
pub async fn submit_decisions_batch(
    pool: &sqlx::PgPool,
    client: &RuntimeClient,
    auth: &AuthContext,
    body: &SubmitBatchRequestDto,
) -> Result<AnswerManyResultDto, WorkflowRuntimeError> {
    if body.answers.len() > MAX_BATCH_DECISIONS {
        return Err(WorkflowRuntimeError::InvalidRequest(format!(
            "Too many answers at once (maximum {MAX_BATCH_DECISIONS})"
        )));
    }
    validate_note(body.note.as_deref())?;
    let normalized_note = normalize_input_note(body.note.as_deref())?;

    let explicit_op_id = match body.operation_id.as_deref() {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.len() > 128
                || trimmed.chars().any(char::is_control)
                || trimmed.starts_with("control:")
            {
                return Err(WorkflowRuntimeError::InvalidRequest(
                    "Invalid operationId".to_string(),
                ));
            }
            Some(trimmed.to_owned())
        }
        None => None,
    };

    let canonical_req = json!({
        "answers": body.answers.iter().map(|a| json!({
            "decisionId": a.decision_id,
            "value": a.value,
        })).collect::<Vec<_>>(),
        "note": normalized_note,
    });
    let request_hash = sha256_hex(&canonical_req);

    if let Some(ref op_id) = explicit_op_id
        && let Some(existing) = client
            .get_input_batch_receipt(&auth.org_id, op_id)
            .await
            .map_err(|e| WorkflowRuntimeError::Runtime(e.to_string()))?
    {
        if existing.request_hash != request_hash {
            return Err(WorkflowRuntimeError::Managed(InputError::OperationConflict));
        }
        let cached: AnswerManyResultDto = serde_json::from_value(existing.response_json)
            .map_err(|e| WorkflowRuntimeError::Runtime(e.to_string()))?;
        return Ok(cached);
    }

    let batch_op_id = explicit_op_id
        .clone()
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let proj_ctx = DecisionProjectionContext::load(pool, &auth.org_id, &auth.user_id).await;
    let now = Utc::now();

    let mut seen_ids = HashSet::with_capacity(body.answers.len());
    let mut answered = Vec::new();
    let mut already_answered = Vec::new();
    let mut invalid = Vec::new();

    for (idx, item) in body.answers.iter().enumerate() {
        if !seen_ids.insert(item.decision_id.clone()) {
            invalid.push(BatchInvalidItemDto {
                decision_id: item.decision_id.clone(),
                code: "duplicate_decision_id".to_owned(),
                reason: Some("Duplicate decisionId in batch".to_owned()),
            });
            continue;
        }
        let row = match client
            .get_decision_source(&auth.org_id, &item.decision_id)
            .await
        {
            Ok(Some(row)) => row,
            Ok(None) => {
                invalid.push(BatchInvalidItemDto {
                    decision_id: item.decision_id.clone(),
                    code: "INPUT_INVALID_PAYLOAD".to_owned(),
                    reason: Some("Decision request not found".to_owned()),
                });
                continue;
            }
            Err(e) => {
                invalid.push(BatchInvalidItemDto {
                    decision_id: item.decision_id.clone(),
                    code: "INPUT_INVALID_PAYLOAD".to_owned(),
                    reason: Some(e.to_string()),
                });
                continue;
            }
        };

        if row.state == "accepted" {
            already_answered.push(build_decision_from_source(&proj_ctx, &row, None));
            continue;
        }
        if !row.is_active_open(now) {
            invalid.push(BatchInvalidItemDto {
                decision_id: item.decision_id.clone(),
                code: "INPUT_INVALID_PAYLOAD".to_owned(),
                reason: Some("Decision request is no longer open".to_owned()),
            });
            continue;
        }

        let projected = build_decision_from_source(&proj_ctx, &row, None);
        let field = match &projected.answer {
            DecisionAnswerDto::Choice { field, .. } => field.clone(),
            DecisionAnswerDto::Form { .. } => {
                invalid.push(BatchInvalidItemDto {
                    decision_id: item.decision_id.clone(),
                    code: "INPUT_INVALID_PAYLOAD".to_owned(),
                    reason: Some("Only choice decisions can be submitted in batch".to_owned()),
                });
                continue;
            }
        };

        let allowed = match projected.assignee.as_ref() {
            None => true,
            Some(DecisionAssigneeDto::Person { person_id, .. }) => person_id == &auth.user_id,
            Some(DecisionAssigneeDto::Team { team_id, .. }) => {
                proj_ctx.caller_team_ids.contains(team_id)
            }
        };
        if !allowed {
            invalid.push(BatchInvalidItemDto {
                decision_id: item.decision_id.clone(),
                code: "NOT_ALLOWED".to_owned(),
                reason: Some("Decision is assigned to another person or team".to_owned()),
            });
            continue;
        }

        let payload = json!({ field: item.value });
        let item_op_id = {
            let candidate = format!("{batch_op_id}:{idx}");
            if candidate.len() <= 128 {
                candidate
            } else {
                sha256_hex(&json!({ "op": batch_op_id, "idx": idx }))
            }
        };

        match client
            .submit_authenticated_input_response_with_note(
                auth,
                &row.instance_id,
                &item.decision_id,
                &item_op_id,
                &payload,
                normalized_note.as_deref(),
            )
            .await
        {
            Ok(receipt) => {
                crate::audit::emit(
                    pool,
                    &auth.org_id,
                    receipt.answered_by.as_deref(),
                    crate::audit::AuditEvent::new("input.answer")
                        .resource("instance", &row.instance_id)
                        .payload(json!({
                            "requestId": item.decision_id,
                            "receiptId": receipt.receipt_id,
                            "batchOperationId": batch_op_id,
                        })),
                )
                .await;
                let updated = client
                    .get_decision_source(&auth.org_id, &item.decision_id)
                    .await
                    .ok()
                    .flatten()
                    .map(|r| build_decision_from_source(&proj_ctx, &r, None))
                    .unwrap_or_else(|| build_decision_from_source(&proj_ctx, &row, None));
                answered.push(updated);
            }
            Err(InputError::AlreadyAnswered) => {
                let updated = client
                    .get_decision_source(&auth.org_id, &item.decision_id)
                    .await
                    .ok()
                    .flatten()
                    .map(|r| build_decision_from_source(&proj_ctx, &r, None))
                    .unwrap_or(projected);
                already_answered.push(updated);
            }
            Err(InputError::InvalidPayload(msg)) => {
                invalid.push(BatchInvalidItemDto {
                    decision_id: item.decision_id.clone(),
                    code: "INPUT_INVALID_PAYLOAD".to_owned(),
                    reason: Some(msg),
                });
            }
            Err(InputError::Inactive | InputError::NotFound) => {
                invalid.push(BatchInvalidItemDto {
                    decision_id: item.decision_id.clone(),
                    code: "INPUT_INVALID_PAYLOAD".to_owned(),
                    reason: Some("Decision request is no longer open".to_owned()),
                });
            }
            Err(err) => {
                invalid.push(BatchInvalidItemDto {
                    decision_id: item.decision_id.clone(),
                    code: "INPUT_INVALID_PAYLOAD".to_owned(),
                    reason: Some(err.to_string()),
                });
            }
        }
    }

    let result = AnswerManyResultDto {
        answered,
        already_answered,
        invalid,
    };

    if let Some(op_id) = explicit_op_id {
        let receipt = InputBatchReceipt {
            tenant_id: auth.org_id.clone(),
            operation_id: op_id,
            request_hash,
            response_json: serde_json::to_value(&result)
                .map_err(|e| WorkflowRuntimeError::Runtime(e.to_string()))?,
            created_at: Utc::now(),
        };
        match client.save_input_batch_receipt(&receipt).await {
            Ok(saved) => {
                if let Ok(canonical) =
                    serde_json::from_value::<AnswerManyResultDto>(saved.response_json)
                {
                    return Ok(canonical);
                }
            }
            Err(e @ InputError::OperationConflict) => {
                return Err(WorkflowRuntimeError::Managed(e));
            }
            Err(e) => {
                return Err(WorkflowRuntimeError::Managed(e));
            }
        }
    }

    Ok(result)
}

fn sha256_hex(value: &Value) -> String {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    hex::encode(digest)
}

/// Default queues come from current steps plus outstanding older requests.
pub async fn discover_queues(
    repository: &OperationsRepository,
    client: &RuntimeClient,
    tenant: &str,
) -> Result<Vec<OperationQueue>, WorkflowRuntimeError> {
    let graphs = repository
        .current_graphs(tenant)
        .await
        .map_err(|e| WorkflowRuntimeError::Runtime(e.to_string()))?;
    let mut queues = BTreeMap::new();
    let mut metadata = BTreeMap::new();
    for (id, graph) in graphs {
        let name = graph
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(&id)
            .to_owned();
        let schema = graph
            .get("stateSchema")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let mut keys = BTreeMap::new();
        collect_action_keys(&graph, &mut keys);
        for (key, label) in keys {
            queues.insert(
                (id.clone(), key.clone()),
                OperationQueue {
                    workflow_id: id.clone(),
                    workflow_name: name.clone(),
                    action_key: key,
                    name: label,
                    count: 0,
                    state_schema: schema.clone(),
                },
            );
        }
        metadata.insert(id, (name, schema));
    }
    for active in client
        .active_operation_queues(tenant)
        .await
        .map_err(|e| WorkflowRuntimeError::Runtime(e.to_string()))?
    {
        let (name, schema) = metadata
            .get(&active.workflow_id)
            .cloned()
            .unwrap_or_else(|| (active.workflow_id.clone(), json!({})));
        queues
            .entry((active.workflow_id.clone(), active.action_key.clone()))
            .or_insert_with(|| OperationQueue {
                workflow_id: active.workflow_id,
                workflow_name: name,
                name: active.action_key.replace('_', " "),
                action_key: active.action_key,
                count: 0,
                state_schema: schema,
            })
            .count = active.count;
    }
    Ok(queues.into_values().collect())
}

fn collect_action_keys(graph: &Value, keys: &mut BTreeMap<String, String>) {
    // Descend only through graph structure, not arbitrary input/context data.
    if let Some(steps) = graph.get("steps").and_then(Value::as_object) {
        for (id, step) in steps {
            if step.get("stepType").and_then(Value::as_str) == Some("WaitForSignal")
                && let Some(key) = step
                    .pointer("/action/key")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                keys.entry(key.into()).or_insert_with(|| {
                    step.get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(id)
                        .into()
                });
            }
            collect_action_keys(step, keys);
            if let Some(nested) = step.get("subgraph") {
                collect_action_keys(nested, keys);
            }
        }
    }
}

pub fn validate_view(
    view: &crate::api::dto::operations::OperationViewConfig,
) -> Result<(), String> {
    use crate::api::{dto::executions::QueryExecutionsRequest, handlers::executions::parse_query};
    if view.name.trim().is_empty() || view.name.len() > 160 {
        return Err("View name must contain 1–160 bytes".into());
    }
    if view.workflow.is_empty()
        || view.workflow.len() > 256
        || view.workflow.contains(':')
        || view.workflow.chars().any(char::is_control)
    {
        return Err("A view requires one workflow".into());
    }
    if view
        .filter
        .open_request
        .as_ref()
        .is_some_and(|s| s.is_empty() || s.len() > 256 || s.chars().any(char::is_control))
    {
        return Err("Invalid request key".into());
    }
    let mut fields = view.columns.clone();
    fields.extend(
        [&view.roles.key, &view.roles.stage, &view.roles.due]
            .into_iter()
            .flatten()
            .cloned(),
    );
    fields.sort();
    fields.dedup();
    runtara_environment::operations::validate_fields(
        &fields,
        view.sort.as_ref().map(Into::into).as_ref(),
    )?;
    if view.formats.len() > 32 || view.labels.len() > 32 {
        return Err("Configure at most 32 column formats and labels".into());
    }
    for format in view.formats.values() {
        if format.decimals.is_some_and(|n| n > 20)
            || [&format.prefix, &format.suffix]
                .into_iter()
                .flatten()
                .any(|s| s.len() > 64)
        {
            return Err("Use 0–20 decimal places and prefixes/suffixes up to 64 bytes".into());
        }
    }
    if view.labels.values().any(|s| s.len() > 160) {
        return Err("Column labels must be at most 160 bytes".into());
    }
    let mut state = view.filter.state.clone();
    for filter in &mut state {
        if filter.value.is_object() {
            if filter.value.get("relative").and_then(Value::as_str) != Some("now")
                || filter
                    .value
                    .as_object()
                    .unwrap()
                    .keys()
                    .any(|k| k != "relative" && k != "offsetSeconds")
            {
                return Err("Relative dates require {relative: now, offsetSeconds: number}".into());
            }
            let offset = filter
                .value
                .get("offsetSeconds")
                .map(|v| v.as_i64().ok_or("Invalid relative offset"))
                .transpose()?
                .unwrap_or(0);
            if offset.unsigned_abs() > 315_360_000 {
                return Err("Relative time offset is out of range".into());
            }
            filter.value = Value::String(
                (chrono::Utc::now() + chrono::Duration::seconds(offset)).to_rfc3339(),
            );
        }
    }
    parse_query(&QueryExecutionsRequest {
        state,
        status: view.filter.status.clone(),
        ..Default::default()
    })?;
    if serde_json::to_vec(view).map_err(|e| e.to_string())?.len() > 32 * 1024 {
        return Err("View configuration is too large".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_questions_correlation_keys_come_first_unless_the_context_has_them() {
        let metadata = serde_json::json!({
            "correlation": {"customer": "Kestrel Electrical", "currentLimit": 1},
            "context": {"currentLimit": 5000, "requestedLimit": 9000},
        });
        let keys: Vec<String> = question_facts(metadata.as_object(), None)
            .into_iter()
            .map(|f| f.key)
            .collect();
        assert_eq!(keys, ["customer", "currentLimit", "requestedLimit"]);
    }
    #[test]
    fn discovers_nested_graph_actions_without_reading_domain_data() {
        let graph = serde_json::json!({"steps": {
            "split": {"stepType": "Split", "subgraph": {"steps": {
                "wait": {"stepType": "WaitForSignal", "name": "Review", "action": {"key": "review"}}
            }}},
            "input": {"stepType": "Agent", "inputMapping": {"steps": {
                "fake": {"stepType": "WaitForSignal", "action": {"key": "fake"}}
            }}}
        }});
        let mut keys = BTreeMap::new();
        collect_action_keys(&graph, &mut keys);
        assert_eq!(keys, BTreeMap::from([("review".into(), "Review".into())]));
    }

    #[test]
    fn query_operation_requests_distinguishes_legacy_and_m5_shapes() {
        let m5_default: QueryOperationRequests = serde_json::from_value(json!({})).unwrap();
        assert!(!m5_default.is_legacy_query());

        let m5_explicit: QueryOperationRequests =
            serde_json::from_value(json!({ "for": "team", "status": "all", "sort": "-f.amount" }))
                .unwrap();
        assert!(!m5_explicit.is_legacy_query());

        let legacy: QueryOperationRequests = serde_json::from_value(json!({
            "workflowId": "wf_1",
            "actionKey": "act_1",
            "query": {}
        }))
        .unwrap();
        assert!(legacy.is_legacy_query());
    }

    #[test]
    fn fact_filters_and_sorting_handle_numeric_bounds_and_substrings() {
        let now = Utc::now();
        let make_decision = |amount: f64, vendor: &str| DecisionDto {
            id: format!("req_{vendor}"),
            request_id: format!("req_{vendor}"),
            run_id: "run_1".into(),
            workflow_id: "wf_1".into(),
            workflow_name: "Procure".into(),
            space_id: String::new(),
            space_path: String::new(),
            question: "Approve".into(),
            why: None,
            facts: vec![],
            question_key: "wf_1/approve".into(),
            fact_values: BTreeMap::from([
                ("amount".into(), json!(amount)),
                ("vendor".into(), json!(vendor)),
            ]),
            warning: None,
            answer: crate::api::services::workflow_runtime::DecisionAnswerDto::Choice {
                field: "approved".into(),
                options: vec![],
                default: Value::Null,
            },
            bulk: true,
            assignee: None,
            deadline: None,
            asked_at: now,
            status: "open".into(),
            answered: None,
            run_label: None,
            closure_reason: None,
        };

        let small = make_decision(150.0, "Alpha Supplies");
        let large = make_decision(7500.0, "Beta Freight");

        let min_filter = BTreeMap::from([("f.amount.min".into(), json!(1000))]);
        assert!(!matches_fact_filters(&small, &min_filter));
        assert!(matches_fact_filters(&large, &min_filter));

        let max_filter = BTreeMap::from([("f.amount.max".into(), json!(500))]);
        assert!(matches_fact_filters(&small, &max_filter));
        assert!(!matches_fact_filters(&large, &max_filter));

        let text_filter = BTreeMap::from([
            ("f.vendor".into(), json!("alpha")),
            ("f.ignored".into(), json!("")),
        ]);
        assert!(matches_fact_filters(&small, &text_filter));
        assert!(!matches_fact_filters(&large, &text_filter));
    }

    #[test]
    fn batch_result_serializes_already_answered_decisions_and_invalid_codes() {
        let req: SubmitBatchRequestDto = serde_json::from_value(json!({
            "operationId": "op-batch-1",
            "note": "Approved in batch",
            "answers": [
                { "decisionId": "req-1", "value": "approve" },
                { "requestId": "req-2", "value": "reject" }
            ]
        }))
        .unwrap();
        assert_eq!(req.answers.len(), 2);
        assert_eq!(req.answers[0].decision_id, "req-1");
        assert_eq!(req.answers[1].decision_id, "req-2");

        let res = AnswerManyResultDto {
            answered: vec![],
            already_answered: vec![],
            invalid: vec![BatchInvalidItemDto {
                decision_id: "req-3".into(),
                code: "NOT_ALLOWED".into(),
                reason: Some("Assigned elsewhere".into()),
            }],
        };
        let v = serde_json::to_value(&res).unwrap();
        assert_eq!(v["answered"], json!([]));
        assert_eq!(v["alreadyAnswered"], json!([]));
        assert_eq!(v["invalid"][0]["decisionId"], "req-3");
        assert_eq!(v["invalid"][0]["code"], "NOT_ALLOWED");
    }

    #[tokio::test]
    async fn query_inbox_decisions_rejects_invalid_sort_and_filter_keys() {
        use crate::auth::{AuthContext, AuthMethod};
        use crate::authz::ApiKeyScope;
        use crate::runtime_client::RuntimeClientConfig;
        use runtara_core::persistence::{Persistence, memory::InMemoryPersistence};
        use runtara_environment::execution_timeout::ExecutionTimeoutPolicy;
        use runtara_environment::handlers::EnvironmentHandlerState;
        use runtara_environment::runner::MockRunner;
        use std::sync::Arc;

        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(50))
            .connect_lazy("postgresql://localhost:1/unused")
            .unwrap();
        let persistence = Arc::new(InMemoryPersistence::new());
        let client = RuntimeClient::new(
            Arc::new(EnvironmentHandlerState::new(
                pool.clone(),
                persistence as Arc<dyn Persistence>,
                Arc::new(MockRunner::new()),
                std::env::temp_dir(),
            )),
            RuntimeClientConfig::new(ExecutionTimeoutPolicy::default()),
        );
        let auth = AuthContext {
            org_id: "org_1".into(),
            user_id: "usr_1".into(),
            auth_method: AuthMethod::Unauthenticated,
            role: None,
            api_key_scope: ApiKeyScope::Full,
            jti: None,
            email: None,
            email_verified: None,
            name: None,
            issuer: None,
        };

        for bad_sort in [
            "f.bad\nkey",
            "-f.bad\rkey",
            "f. ",
            "f.",
            "-f.",
            "unknown_sort",
        ] {
            let body: QueryOperationRequests =
                serde_json::from_value(json!({ "for": "me", "sort": bad_sort })).unwrap();
            let err = query_inbox_decisions(&pool, &client, &auth, &body)
                .await
                .unwrap_err();
            assert!(
                matches!(err, WorkflowRuntimeError::InvalidRequest(_)),
                "expected InvalidRequest for sort {bad_sort:?}, got {err:?}"
            );
        }

        for bad_filter_key in [
            "bad_prefix",
            "f.",
            "f..min",
            "f..max",
            "f.bad\nkey",
            "f.bad key",
        ] {
            let body: QueryOperationRequests = serde_json::from_value(json!({
                "for": "me",
                "filters": { bad_filter_key: "1" }
            }))
            .unwrap();
            let err = query_inbox_decisions(&pool, &client, &auth, &body)
                .await
                .unwrap_err();
            assert!(
                matches!(err, WorkflowRuntimeError::InvalidRequest(_)),
                "expected InvalidRequest for filter key {bad_filter_key:?}, got {err:?}"
            );
        }
    }

    #[test]
    fn non_numeric_min_max_bounds_do_not_match_numeric_fact_values() {
        let now = Utc::now();
        let numeric_decision = DecisionDto {
            id: "req_100".into(),
            request_id: "req_100".into(),
            run_id: "run_1".into(),
            workflow_id: "wf_1".into(),
            workflow_name: "Procure".into(),
            space_id: String::new(),
            space_path: String::new(),
            question: "Approve".into(),
            why: None,
            facts: vec![],
            question_key: "wf_1/approve".into(),
            fact_values: BTreeMap::from([("amount".into(), json!(100))]),
            warning: None,
            answer: crate::api::services::workflow_runtime::DecisionAnswerDto::Choice {
                field: "approved".into(),
                options: vec![],
                default: Value::Null,
            },
            bulk: true,
            assignee: None,
            deadline: None,
            asked_at: now,
            status: "open".into(),
            answered: None,
            run_label: None,
            closure_reason: None,
        };

        let bad_max = BTreeMap::from([("f.amount.max".into(), json!("not_a_number"))]);
        assert!(!matches_fact_filters(&numeric_decision, &bad_max));

        let bad_min = BTreeMap::from([("f.amount.min".into(), json!("!bad"))]);
        assert!(!matches_fact_filters(&numeric_decision, &bad_min));
    }

    #[tokio::test]
    async fn submit_decisions_batch_rejects_duplicate_decision_id_in_same_request() {
        use crate::auth::{AuthContext, AuthMethod};
        use crate::authz::ApiKeyScope;
        use crate::runtime_client::RuntimeClientConfig;
        use runtara_core::domain::InstanceStatus;
        use runtara_core::persistence::inputs::{InputAuthority, InputRequestSpec};
        use runtara_core::persistence::{Persistence, memory::InMemoryPersistence};
        use runtara_environment::execution_timeout::ExecutionTimeoutPolicy;
        use runtara_environment::handlers::EnvironmentHandlerState;
        use runtara_environment::runner::MockRunner;
        use std::sync::Arc;

        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(50))
            .connect_lazy("postgresql://localhost:1/unused")
            .unwrap();
        let persistence = Arc::new(InMemoryPersistence::new());
        let tenant = "org_1";
        let instance = "00000000-0000-0000-0000-000000009001";
        persistence
            .register_instance(instance, tenant)
            .await
            .unwrap();
        persistence
            .update_instance_status(instance, InstanceStatus::Running, None)
            .await
            .unwrap();

        let owner = InputAuthority::Root {
            tenant_id: tenant.to_owned(),
            instance_id: instance.to_owned(),
        };
        let spec = InputRequestSpec {
            signal_id: format!("{instance}/root/approve"),
            response_schema: Some(json!({
                "decision": {
                    "type": "string",
                    "enum": ["approve", "reject"]
                }
            })),
            metadata: json!({
                "question": "Approve order?",
                "action_key": "wf_1/approve"
            }),
            deadline: None,
            on_timeout: runtara_dsl::ActionTimeoutBehavior::Fail,
        };
        let registered = persistence
            .input_requests()
            .unwrap()
            .register_input(&owner, &spec)
            .await
            .unwrap();

        let client = RuntimeClient::new(
            Arc::new(EnvironmentHandlerState::new(
                pool.clone(),
                persistence as Arc<dyn Persistence>,
                Arc::new(MockRunner::new()),
                std::env::temp_dir(),
            )),
            RuntimeClientConfig::new(ExecutionTimeoutPolicy::default()),
        );
        let auth = AuthContext {
            org_id: tenant.into(),
            user_id: "usr_1".into(),
            auth_method: AuthMethod::Unauthenticated,
            role: None,
            api_key_scope: ApiKeyScope::Full,
            jti: None,
            email: None,
            email_verified: None,
            name: None,
            issuer: None,
        };

        let body: SubmitBatchRequestDto = serde_json::from_value(json!({
            "answers": [
                { "decisionId": registered.request_id, "value": "approve" },
                { "decisionId": registered.request_id, "value": "reject" }
            ]
        }))
        .unwrap();

        let res = submit_decisions_batch(&pool, &client, &auth, &body)
            .await
            .expect("batch request should succeed cleanly");

        assert!(
            res.already_answered.is_empty(),
            "duplicate decisionId in same request must not leak into alreadyAnswered"
        );
        let dup_entries: Vec<_> = res
            .invalid
            .iter()
            .filter(|item| item.code == "duplicate_decision_id")
            .collect();
        assert_eq!(
            dup_entries.len(),
            1,
            "second identical decisionId in same batch must short-circuit as duplicate_decision_id, got: {res:?}"
        );
        assert_eq!(dup_entries[0].decision_id, registered.request_id);
        assert_eq!(
            dup_entries[0].reason.as_deref(),
            Some("Duplicate decisionId in batch")
        );
        // First item was attempted independently of the duplicate short-circuit.
        assert_eq!(res.answered.len() + res.invalid.len(), 2);
    }

    #[test]
    fn project_single_decision_preserves_closed_and_normalizes_inactive_open_rows() {
        use chrono::Duration;
        use runtara_core::persistence::inputs::InputRequestSpec;
        use runtara_environment::operations::DecisionSourceRow;

        let now = Utc::now();
        let spec = InputRequestSpec {
            signal_id: "inst-1/root/wait".into(),
            response_schema: Some(json!({
                "decision": { "type": "string", "enum": ["approve", "reject"] }
            })),
            metadata: json!({ "question": "Approve?" }),
            deadline: None,
            on_timeout: Default::default(),
        };
        let base_row = DecisionSourceRow {
            tenant_id: "t1".into(),
            instance_id: "inst-1".into(),
            instance_status: "running".into(),
            image_name: "wf_procure:1".into(),
            request_id: "req_1".into(),
            signal_id: "inst-1/root/wait".into(),
            action_key: None,
            spec: serde_json::to_string(&spec).unwrap(),
            created_at: now,
            deadline: None,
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
            closure_reason: Some("abandoned".into()),
            closed_at: Some(now),
            run_label: None,
        };
        let ctx = DecisionProjectionContext::default();

        let closed = project_single_decision(&ctx, &base_row);
        assert_eq!(closed.status, "closed");
        assert_eq!(closed.closure_reason.as_deref(), Some("abandoned"));

        let mut expired_row = base_row.clone();
        expired_row.state = "open".into();
        expired_row.closure_reason = None;
        expired_row.closed_at = None;
        expired_row.deadline = Some(now - Duration::minutes(5));
        let expired = project_single_decision(&ctx, &expired_row);
        assert_eq!(expired.status, "closed");
        assert_eq!(expired.closure_reason.as_deref(), Some("expired"));

        let mut ended_row = base_row;
        ended_row.state = "open".into();
        ended_row.closure_reason = None;
        ended_row.closed_at = None;
        ended_row.instance_status = "failed".into();
        let ended = project_single_decision(&ctx, &ended_row);
        assert_eq!(ended.status, "closed");
        assert_eq!(ended.closure_reason.as_deref(), Some("instance_terminated"));
    }
}

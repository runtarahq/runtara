//! Atomic managed waits. Every writer locks the tenant-owned root first.
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use runtara_core::persistence::inputs::*;
use serde_json::Value;
use sqlx::{PgConnection, Postgres, Transaction};

use crate::PostgresPersistence;

// Shared by paged discovery and batched flags.
const ACTIONABLE_FILTER: &str = "r.tenant_id=$1 AND r.instance_id=ANY($2) AND r.state='open' AND (r.deadline IS NULL OR r.deadline>$3 OR r.on_timeout='remind') AND i.status NOT IN ('completed','failed','cancelled')";

fn storage(error: impl std::fmt::Display) -> InputError {
    InputError::Storage(error.to_string())
}

#[derive(sqlx::FromRow)]
struct RequestRow {
    tenant_id: String,
    instance_id: String,
    request_id: String,
    // Exact serialized text: JSONB would renumber floats and reject NUL escapes.
    spec: String,
    created_at: DateTime<Utc>,
    state: String,
    receipt_id: Option<uuid::Uuid>,
    operation_id: Option<String>,
    accepted_payload: Option<Vec<u8>>,
    acceptance_context: Option<Vec<u8>>,
    accepted_at: Option<DateTime<Utc>>,
    note: Option<String>,
    answered_by: Option<String>,
    #[allow(dead_code)]
    on_timeout: String,
    reminded_at: Option<DateTime<Utc>>,
    closure_reason: Option<String>,
    closed_at: Option<DateTime<Utc>>,
    wake_pending: bool,
}

#[derive(sqlx::FromRow)]
struct BatchReceiptRow {
    tenant_id: String,
    operation_id: String,
    request_hash: String,
    response_json: Value,
    created_at: DateTime<Utc>,
}

fn required<T>(value: Option<T>) -> InputResult<T> {
    value.ok_or_else(|| storage("incomplete input request record"))
}

impl RequestRow {
    fn record(self) -> InputResult<InputRequest> {
        let state = match self.state.as_str() {
            "open" => InputState::Open,
            "accepted" => InputState::Accepted {
                receipt: InputReceipt {
                    receipt_id: required(self.receipt_id)?.to_string(),
                    operation_id: required(self.operation_id)?,
                    request_id: self.request_id.clone(),
                    accepted_at: required(self.accepted_at)?,
                    payload: required(self.accepted_payload)?,
                    acceptance_context: self.acceptance_context,
                    note: self.note,
                    answered_by: self.answered_by,
                },
            },
            "closed" => InputState::Closed {
                reason: serde_json::from_value(Value::String(required(self.closure_reason)?))
                    .map_err(storage)?,
                closed_at: required(self.closed_at)?,
            },
            _ => return Err(storage("invalid input request state")),
        };
        Ok(InputRequest {
            tenant_id: self.tenant_id,
            instance_id: self.instance_id,
            request_id: self.request_id,
            spec: serde_json::from_str(&self.spec).map_err(storage)?,
            created_at: self.created_at,
            state,
            wake_pending: self.wake_pending,
            reminded_at: self.reminded_at,
        })
    }
}

async fn root(db: &mut PgConnection, tenant: &str, instance: &str) -> InputResult<String> {
    sqlx::query_scalar(
        "SELECT status::text FROM instances WHERE instance_id=$1 AND tenant_id=$2 FOR UPDATE",
    )
    .bind(instance)
    .bind(tenant)
    .fetch_optional(db)
    .await
    .map_err(storage)?
    .ok_or(InputError::NotFound)
}

/// Unlocked read of a root's status inside a read-only snapshot. Writers keep
/// taking the root lock; readers never block lifecycle or checkpoint writes.
async fn root_snapshot(db: &mut PgConnection, tenant: &str, instance: &str) -> InputResult<()> {
    let found: Option<String> = sqlx::query_scalar(
        "SELECT instance_id FROM instances WHERE instance_id=$1 AND tenant_id=$2",
    )
    .bind(instance)
    .bind(tenant)
    .fetch_optional(db)
    .await
    .map_err(storage)?;
    found.map(|_| ()).ok_or(InputError::NotFound)
}

/// Authorize every root inside the caller's read-only snapshot, in one round
/// trip and without row locks. Authorization failure never becomes a
/// partial/empty result.
async fn discovery_roots(
    db: &mut PgConnection,
    tenant: &str,
    instances: &[String],
) -> InputResult<Vec<String>> {
    let expected: std::collections::BTreeSet<_> = instances.iter().collect();
    let ids: Vec<String> = sqlx::query_scalar("SELECT instance_id FROM instances WHERE tenant_id=$1 AND instance_id=ANY($2) ORDER BY instance_id COLLATE \"C\"")
        .bind(tenant).bind(instances).fetch_all(db).await.map_err(storage)?;
    if ids.len() != expected.len() {
        return Err(InputError::NotFound);
    }
    Ok(ids)
}

async fn authority(db: &mut PgConnection, owner: &InputAuthority) -> InputResult<()> {
    if root(db, owner.tenant_id(), owner.instance_id()).await? != "running" {
        return Err(InputError::Inactive);
    }
    match owner {
        InputAuthority::Root { instance_id, .. } => {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM invocation_root_leases WHERE instance_id=$1)",
            )
            .bind(instance_id)
            .fetch_one(db)
            .await
            .map_err(storage)?;
            if exists {
                Err(InputError::FenceRejected)
            } else {
                Ok(())
            }
        }
        InputAuthority::LeasedRoot(lease) => crate::invocations::check_lease(db, lease, true)
            .await
            .map_err(fence_error),
    }
}

fn fence_error(error: runtara_core::persistence::invocations::InvocationFenceError) -> InputError {
    match error {
        runtara_core::persistence::invocations::InvocationFenceError::Storage(message) => {
            InputError::Storage(message)
        }
        _ => InputError::FenceRejected,
    }
}

async fn load(
    db: &mut PgConnection,
    instance: &str,
    request: &str,
) -> InputResult<Option<InputRequest>> {
    sqlx::query_as::<_, RequestRow>(
        "SELECT * FROM instance_input_requests WHERE instance_id=$1 AND request_id=$2",
    )
    .bind(instance)
    .bind(request)
    .fetch_optional(db)
    .await
    .map_err(storage)?
    .map(RequestRow::record)
    .transpose()
}

async fn now(db: &mut PgConnection) -> InputResult<DateTime<Utc>> {
    sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(db)
        .await
        .map_err(storage)
}

async fn replay(
    db: &mut PgConnection,
    tenant: &str,
    instance: &str,
    request: &str,
    operation: &str,
    identity: InputReplayIdentity<'_>,
) -> InputResult<Option<InputReceipt>> {
    let found = sqlx::query_as::<_, RequestRow>("SELECT * FROM instance_input_requests WHERE tenant_id=$1 AND instance_id=$2 AND operation_id=$3")
        .bind(tenant).bind(instance).bind(operation).fetch_optional(db).await.map_err(storage)?;
    if let Some(row) = found {
        if let InputState::Accepted { receipt } = row.record()?.state {
            if receipt.request_id != request || !identity.matches(&receipt) {
                return Err(InputError::OperationConflict);
            }
            return Ok(Some(receipt));
        }
        return Err(storage("operation points at an unanswered input"));
    }
    Ok(None)
}

// Used by both recovery candidate selection and the locked scheduling helper.
// All writers of the instance, ownership, park and request hold the root lock.
const WAKE_ELIGIBLE: &str = "i.status='suspended' AND i.termination_reason='waiting_signal' AND r.state='accepted' AND r.signal_id=ANY(p.signal_ids)";

/// Schedule once per park, under the caller's root lock. Fresh parks inspect all
/// retained accepted responses, including ones whose earlier wake was handled.
pub(crate) async fn schedule_accepted(
    db: &mut PgConnection,
    instance: &str,
    all_accepted: bool,
) -> Result<bool, sqlx::Error> {
    let candidates: Vec<(String, bool)> = sqlx::query_as(&format!(
        "SELECT r.request_id, p.wake_scheduled FROM instances i
         JOIN instance_input_parks p USING(instance_id)
         JOIN instance_input_requests r USING(instance_id)
         WHERE i.instance_id=$1 AND ($2 OR r.wake_pending) AND {WAKE_ELIGIBLE}"
    ))
    .bind(instance)
    .bind(all_accepted)
    .fetch_all(&mut *db)
    .await?;
    let Some((_, scheduled)) = candidates.first() else {
        return Ok(false);
    };
    if !scheduled {
        sqlx::query("UPDATE instances SET sleep_until=LEAST(sleep_until, clock_timestamp()), wake_reason='custom_signal' WHERE instance_id=$1")
            .bind(instance).execute(&mut *db).await?;
        sqlx::query("UPDATE instance_input_parks SET wake_scheduled=true WHERE instance_id=$1")
            .bind(instance)
            .execute(&mut *db)
            .await?;
    }
    let ids: Vec<_> = candidates.into_iter().map(|(id, _)| id).collect();
    sqlx::query("UPDATE instance_input_requests SET wake_pending=false WHERE instance_id=$1 AND request_id=ANY($2)")
        .bind(instance).bind(&ids).execute(db).await?;
    Ok(true)
}

/// Called under the root lock by every terminal transition.
pub(crate) async fn close_roots(
    db: &mut PgConnection,
    instances: &[String],
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE instances SET sleep_until=NULL, wake_reason=NULL WHERE instance_id=ANY($1)",
    )
    .bind(instances)
    .execute(&mut *db)
    .await?;
    sqlx::query("DELETE FROM instance_input_parks WHERE instance_id=ANY($1)")
        .bind(instances)
        .execute(&mut *db)
        .await?;
    sqlx::query("UPDATE instance_input_requests SET state=CASE WHEN state='open' THEN 'closed' ELSE state END, closure_reason=CASE WHEN state='open' THEN 'instance_terminated' ELSE closure_reason END, closed_at=CASE WHEN state='open' THEN clock_timestamp() ELSE closed_at END, wake_pending=false WHERE instance_id=ANY($1) AND (state='open' OR wake_pending)")
        .bind(instances).execute(db).await?;
    Ok(())
}

impl PostgresPersistence {
    async fn input_transaction(&self) -> InputResult<Transaction<'static, Postgres>> {
        self.pool.begin().await.map_err(storage)
    }

    /// One consistent snapshot for count, page and eligibility, without locks.
    async fn read_transaction(&self) -> InputResult<Transaction<'static, Postgres>> {
        let mut tx = self.pool.begin().await.map_err(storage)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        Ok(tx)
    }
}

#[async_trait]
impl InputRequests for PostgresPersistence {
    async fn input_clock(&self) -> InputResult<DateTime<Utc>> {
        let mut db = self.pool.acquire().await.map_err(storage)?;
        now(&mut db).await
    }

    async fn reconcile_input_wakes(&self, limit: u32) -> InputResult<u64> {
        let mut tx = self.input_transaction().await?;
        // Lock roots first. Skip unrelated running/paused intents so they cannot
        // starve eligible recovery work at the front of a bounded batch.
        let roots: Vec<String> = sqlx::query_scalar(&format!(
            "SELECT i.instance_id FROM instances i WHERE EXISTS (
                SELECT 1 FROM instance_input_parks p
                JOIN instance_input_requests r USING(instance_id)
                WHERE p.instance_id=i.instance_id AND r.wake_pending AND {WAKE_ELIGIBLE}
             ) ORDER BY i.instance_id LIMIT $1 FOR UPDATE OF i SKIP LOCKED"
        ))
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await
        .map_err(storage)?;
        let mut count = 0;
        for id in roots {
            count += u64::from(
                schedule_accepted(&mut tx, &id, false)
                    .await
                    .map_err(storage)?,
            );
        }
        tx.commit().await.map_err(storage)?;
        Ok(count)
    }

    async fn register_input(
        &self,
        owner: &InputAuthority,
        spec: &InputRequestSpec,
    ) -> InputResult<InputRequest> {
        spec.validate()?;
        let mut tx = self.input_transaction().await?;
        authority(&mut tx, owner).await?;
        let id = spec.request_id(owner.instance_id());
        if let Some(existing) = load(&mut tx, owner.instance_id(), &id).await? {
            // Identity only: the first registration's metadata and deadline win.
            if existing.spec.signal_id != spec.signal_id {
                return Err(InputError::IdentityConflict);
            }
        } else {
            let raw: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pending_checkpoint_signals WHERE instance_id=$1 AND checkpoint_id=$2)")
                .bind(owner.instance_id()).bind(&spec.signal_id).fetch_one(&mut *tx).await.map_err(storage)?;
            if raw {
                return Err(InputError::RawSignalConflict);
            }
            let at = now(&mut tx).await?;
            let expired = spec.on_timeout != runtara_dsl::ActionTimeoutBehavior::Remind
                && spec.deadline.is_some_and(|deadline| deadline <= at);
            let on_timeout = match spec.on_timeout {
                runtara_dsl::ActionTimeoutBehavior::Remind => "remind",
                runtara_dsl::ActionTimeoutBehavior::Fail => "fail",
            };
            sqlx::query("INSERT INTO instance_input_requests (instance_id,tenant_id,request_id,signal_id,spec,created_at,deadline,state,closure_reason,closed_at,action_key,on_timeout) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)")
                .bind(owner.instance_id()).bind(owner.tenant_id()).bind(&id).bind(&spec.signal_id)
                .bind(serde_json::to_string(spec).map_err(storage)?).bind(at).bind(spec.deadline)
                .bind(if expired { "closed" } else { "open" }).bind(expired.then_some("expired")).bind(expired.then_some(at))
                .bind(spec.metadata.get("action_key").and_then(serde_json::Value::as_str).filter(|key| !key.contains('\0')))
                .bind(on_timeout)
                .execute(&mut *tx).await.map_err(storage)?;
        }
        let record = load(&mut tx, owner.instance_id(), &id)
            .await?
            .ok_or(InputError::NotFound)?;
        tx.commit().await.map_err(storage)?;
        Ok(record)
    }

    async fn get_input(
        &self,
        tenant: &str,
        instance: &str,
        request: &str,
    ) -> InputResult<InputRequest> {
        let mut tx = self.read_transaction().await?;
        root_snapshot(&mut tx, tenant, instance).await?;
        let record = load(&mut tx, instance, request)
            .await?
            .ok_or(InputError::NotFound)?;
        tx.commit().await.map_err(storage)?;
        Ok(record)
    }

    async fn get_input_by_request_id(
        &self,
        tenant: &str,
        request: &str,
    ) -> InputResult<InputRequest> {
        let mut tx = self.read_transaction().await?;
        let record = sqlx::query_as::<_, RequestRow>(
            "SELECT r.* FROM instance_input_requests r \
             JOIN instances i ON i.instance_id = r.instance_id \
             WHERE r.tenant_id = $1 AND i.tenant_id = $1 AND r.request_id = $2 \
             ORDER BY r.created_at DESC LIMIT 1",
        )
        .bind(tenant)
        .bind(request)
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?
        .map(RequestRow::record)
        .transpose()?
        .ok_or(InputError::NotFound)?;
        tx.commit().await.map_err(storage)?;
        Ok(record)
    }

    async fn get_input_batch_receipt(
        &self,
        tenant: &str,
        operation_id: &str,
    ) -> InputResult<Option<InputBatchReceipt>> {
        validate_operation_id(operation_id)?;
        let mut tx = self.read_transaction().await?;
        let row = sqlx::query_as::<_, BatchReceiptRow>(
            "SELECT tenant_id, operation_id, request_hash, response_json, created_at \
             FROM input_batch_receipts WHERE tenant_id=$1 AND operation_id=$2",
        )
        .bind(tenant)
        .bind(operation_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
        tx.commit().await.map_err(storage)?;
        Ok(row.map(|r| InputBatchReceipt {
            tenant_id: r.tenant_id,
            operation_id: r.operation_id,
            request_hash: r.request_hash,
            response_json: r.response_json,
            created_at: r.created_at,
        }))
    }

    async fn save_input_batch_receipt(
        &self,
        receipt: &InputBatchReceipt,
    ) -> InputResult<InputBatchReceipt> {
        validate_operation_id(&receipt.operation_id)?;
        let mut tx = self.input_transaction().await?;
        sqlx::query(
            "INSERT INTO input_batch_receipts (tenant_id, operation_id, request_hash, response_json, created_at) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (tenant_id, operation_id) DO NOTHING",
        )
        .bind(&receipt.tenant_id)
        .bind(&receipt.operation_id)
        .bind(&receipt.request_hash)
        .bind(&receipt.response_json)
        .bind(receipt.created_at)
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
        let stored = sqlx::query_as::<_, BatchReceiptRow>(
            "SELECT tenant_id, operation_id, request_hash, response_json, created_at \
             FROM input_batch_receipts WHERE tenant_id=$1 AND operation_id=$2",
        )
        .bind(&receipt.tenant_id)
        .bind(&receipt.operation_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(storage)?;
        tx.commit().await.map_err(storage)?;
        if stored.request_hash != receipt.request_hash {
            return Err(InputError::OperationConflict);
        }
        Ok(InputBatchReceipt {
            tenant_id: stored.tenant_id,
            operation_id: stored.operation_id,
            request_hash: stored.request_hash,
            response_json: stored.response_json,
            created_at: stored.created_at,
        })
    }

    async fn replay_input(
        &self,
        tenant: &str,
        instance: &str,
        request: &str,
        operation: &str,
        identity: InputReplayIdentity<'_>,
    ) -> InputResult<Option<InputReceipt>> {
        validate_operation_id(operation)?;
        // Pre-check only: accept_input repeats replay under the root lock.
        let mut tx = self.read_transaction().await?;
        root_snapshot(&mut tx, tenant, instance).await?;
        let receipt = replay(&mut tx, tenant, instance, request, operation, identity).await?;
        tx.commit().await.map_err(storage)?;
        Ok(receipt)
    }

    async fn poll_input(&self, owner: &InputAuthority, request: &str) -> InputResult<InputRequest> {
        // Conditional expiry is also the guest's authoritative read. It returns
        // open before the deadline, stamps `reminded_at` for `on_timeout=remind`
        // past deadline without closing, and retains a response that won acceptance.
        let mut tx = self.input_transaction().await?;
        authority(&mut tx, owner).await?;
        let mut record = load(&mut tx, owner.instance_id(), request)
            .await?
            .ok_or(InputError::NotFound)?;
        let at = now(&mut tx).await?;
        if record.state == InputState::Open && record.spec.deadline.is_some_and(|d| d <= at) {
            if record.spec.on_timeout == runtara_dsl::ActionTimeoutBehavior::Remind {
                if record.reminded_at.is_none() {
                    sqlx::query(
                        "UPDATE instance_input_requests \
                         SET reminded_at = COALESCE(reminded_at, $3) \
                         WHERE instance_id=$1 AND request_id=$2 AND state='open'",
                    )
                    .bind(owner.instance_id())
                    .bind(request)
                    .bind(at)
                    .execute(&mut *tx)
                    .await
                    .map_err(storage)?;
                    record = load(&mut tx, owner.instance_id(), request)
                        .await?
                        .ok_or(InputError::NotFound)?;
                }
            } else {
                sqlx::query("UPDATE instance_input_requests SET state=CASE WHEN state='open' THEN 'closed' ELSE state END, closure_reason=CASE WHEN state='open' THEN 'expired' ELSE closure_reason END, closed_at=CASE WHEN state='open' THEN $3 ELSE closed_at END, wake_pending=CASE WHEN state='open' THEN false ELSE wake_pending END WHERE instance_id=$1 AND request_id=$2")
                    .bind(owner.instance_id()).bind(request).bind(at).execute(&mut *tx).await.map_err(storage)?;
                record = load(&mut tx, owner.instance_id(), request)
                    .await?
                    .ok_or(InputError::NotFound)?;
            }
        }
        tx.commit().await.map_err(storage)?;
        Ok(record)
    }

    async fn accept_input(
        &self,
        tenant: &str,
        instance: &str,
        response: &ValidatedInputResponse,
    ) -> InputResult<InputReceipt> {
        let mut tx = self.input_transaction().await?;
        let status = root(&mut tx, tenant, instance).await?;
        let id = response.spec().request_id(instance);
        if let Some(receipt) = replay(
            &mut tx,
            tenant,
            instance,
            &id,
            response.operation_id(),
            response.replay_identity(),
        )
        .await?
        {
            if receipt.note.as_deref() != response.note() {
                return Err(InputError::OperationConflict);
            }
            tx.commit().await.map_err(storage)?;
            return Ok(receipt);
        }
        if matches!(status.as_str(), "completed" | "failed" | "cancelled") {
            return Err(InputError::Inactive);
        }
        let request = load(&mut tx, instance, &id)
            .await?
            .ok_or(InputError::NotFound)?;
        if request.spec != *response.spec() {
            return Err(InputError::IdentityConflict);
        }
        if matches!(request.state, InputState::Accepted { .. }) {
            return Err(InputError::AlreadyAnswered);
        }
        let at = now(&mut tx).await?;
        if !request.open_at(at) {
            return Err(InputError::Inactive);
        }
        let receipt = InputReceipt {
            receipt_id: uuid::Uuid::new_v4().to_string(),
            operation_id: response.operation_id().into(),
            request_id: id.clone(),
            accepted_at: at,
            payload: response.payload().to_vec(),
            acceptance_context: response.acceptance_context().map(<[u8]>::to_vec),
            note: response.note().map(str::to_owned),
            answered_by: response.answered_by().map(str::to_owned),
        };
        // The root lock already serializes writers; the state guard keeps a
        // future lock-free writer from turning closed into accepted.
        let updated = sqlx::query("UPDATE instance_input_requests SET state='accepted', receipt_id=$3::uuid, operation_id=$4, accepted_payload=$5, accepted_at=$6, acceptance_context=$7, note=$8, answered_by=$9, wake_pending=true WHERE instance_id=$1 AND request_id=$2 AND state='open'")
            .bind(instance).bind(&id).bind(&receipt.receipt_id).bind(&receipt.operation_id).bind(&receipt.payload).bind(at).bind(&receipt.acceptance_context).bind(&receipt.note).bind(&receipt.answered_by)
            .execute(&mut *tx).await.map_err(storage)?;
        if updated.rows_affected() != 1 {
            return Err(InputError::Inactive);
        }
        schedule_accepted(&mut tx, instance, false)
            .await
            .map_err(storage)?;
        tx.commit().await.map_err(storage)?;
        Ok(receipt)
    }

    async fn close_input(
        &self,
        owner: &InputAuthority,
        request: &str,
        reason: InputClosure,
    ) -> InputResult<InputRequest> {
        let mut tx = self.input_transaction().await?;
        authority(&mut tx, owner).await?;
        let mut record = load(&mut tx, owner.instance_id(), request)
            .await?
            .ok_or(InputError::NotFound)?;
        let at = now(&mut tx).await?;
        if reason != InputClosure::Expired
            || (record.spec.on_timeout != runtara_dsl::ActionTimeoutBehavior::Remind
                && record.spec.deadline.is_some_and(|deadline| deadline <= at))
        {
            let reason = serde_json::to_value(reason).map_err(storage)?;
            sqlx::query("UPDATE instance_input_requests SET state=CASE WHEN state='open' THEN 'closed' ELSE state END, closure_reason=CASE WHEN state='open' THEN $3 ELSE closure_reason END, closed_at=CASE WHEN state='open' THEN $4 ELSE closed_at END, wake_pending=CASE WHEN state='open' THEN false ELSE wake_pending END WHERE instance_id=$1 AND request_id=$2")
                .bind(owner.instance_id()).bind(request).bind(reason.as_str().unwrap()).bind(at).execute(&mut *tx).await.map_err(storage)?;
            record = load(&mut tx, owner.instance_id(), request)
                .await?
                .ok_or(InputError::NotFound)?;
        }
        tx.commit().await.map_err(storage)?;
        Ok(record)
    }

    async fn list_inputs(
        &self,
        tenant: &str,
        instances: &[String],
        offset: u64,
        limit: u32,
    ) -> InputResult<InputRequestPage> {
        // A repeatable-read snapshot makes authorization, count, page and
        // invocation state consistent without blocking any writer.
        let mut tx = self.read_transaction().await?;
        let ids = discovery_roots(&mut tx, tenant, instances).await?;
        let at = now(&mut tx).await?;
        let total: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM instance_input_requests r JOIN instances i USING(instance_id) WHERE {ACTIONABLE_FILTER}"))
            .bind(tenant).bind(&ids).bind(at).fetch_one(&mut *tx).await.map_err(storage)?;
        let rows = sqlx::query_as::<_, RequestRow>(&format!("SELECT r.* FROM instance_input_requests r JOIN instances i USING(instance_id) WHERE {ACTIONABLE_FILTER} ORDER BY r.created_at, r.request_id COLLATE \"C\", r.instance_id COLLATE \"C\" LIMIT $4 OFFSET $5"))
            .bind(tenant).bind(&ids).bind(at).bind(i64::from(limit)).bind(i64::try_from(offset).unwrap_or(i64::MAX))
            .fetch_all(&mut *tx).await.map_err(storage)?;
        let requests = rows
            .into_iter()
            .map(RequestRow::record)
            .collect::<InputResult<Vec<_>>>()?;
        tx.commit().await.map_err(storage)?;
        Ok(InputRequestPage {
            requests,
            total_count: total as u64,
        })
    }

    async fn instances_with_open_inputs(
        &self,
        tenant: &str,
        instances: &[String],
    ) -> InputResult<std::collections::BTreeSet<String>> {
        let mut tx = self.read_transaction().await?;
        let ids = discovery_roots(&mut tx, tenant, instances).await?;
        let at = now(&mut tx).await?;
        let found: Vec<String> = sqlx::query_scalar(&format!("SELECT DISTINCT r.instance_id FROM instance_input_requests r JOIN instances i USING(instance_id) WHERE {ACTIONABLE_FILTER}"))
            .bind(tenant).bind(&ids).bind(at).fetch_all(&mut *tx).await.map_err(storage)?;
        tx.commit().await.map_err(storage)?;
        Ok(found.into_iter().collect())
    }
}

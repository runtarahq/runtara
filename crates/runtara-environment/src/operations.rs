//! Tenant-scoped Operations reads. Queue cardinality is requests, never runs.
use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Postgres, QueryBuilder};

use crate::instance_repository::{InstanceRepository, ListInstancesOptions};

/// A typed JSON value sort; missing/null values always come last.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StateSort {
    /// One top-level field.
    pub field: String,
    /// Descending instead of ascending order.
    pub descending: bool,
}

/// Validate projection and sort fields before binding them into queries.
pub fn validate_fields(fields: &[String], sort: Option<&StateSort>) -> Result<(), String> {
    if fields.len() > 32 {
        return Err("Select at most 32 state fields".into());
    }
    for field in fields.iter().chain(sort.map(|s| &s.field)) {
        if field.is_empty() || field.len() > 256 || field.chars().any(char::is_control) {
            return Err("State fields must contain 1–256 bytes and no control characters".into());
        }
    }
    Ok(())
}

pub(crate) fn push_state_order(query: &mut QueryBuilder<'_, Postgres>, sort: &StateSort) {
    // JSONB compares numbers numerically (not as text), preserves scalar types,
    // and stores date-times in UTC. Field names are always bound parameters.
    query
        .push(" ORDER BY (SELECT NULLIF(s.state -> ")
        .push_bind(sort.field.clone())
        .push(", 'null'::jsonb) FROM instance_state s WHERE s.instance_id=i.instance_id) ")
        .push(if sort.descending { "DESC" } else { "ASC" })
        .push(" NULLS LAST, i.instance_id COLLATE \"C\" ASC");
}

/// A queue row, including only the explicitly selected state fields.
#[derive(Debug, sqlx::FromRow, serde::Serialize, serde::Deserialize)]
pub struct RequestRow {
    /// Owning run.
    pub instance_id: String,
    /// Immutable business label.
    pub run_label: Option<String>,
    /// Versioned workflow image name.
    pub image_name: String,
    /// Immutable registered request identity.
    pub request_id: String,
    /// Queue key.
    pub action_key: String,
    /// First registration time.
    pub requested_at: DateTime<Utc>,
    /// Request deadline.
    pub deadline: Option<DateTime<Utc>>,
    /// Original request spec, kept as text to preserve its JSON representation.
    pub spec: String,
    /// Projected state, absent unless fields were requested.
    pub state: Option<Value>,
}

/// Request page and its matching total from the same snapshot.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct RequestPage {
    /// Requested page.
    pub rows: Vec<RequestRow>,
    /// Number of matching actionable requests.
    pub total: i64,
}

/// Discovered queue with outstanding requests, including removed action keys.
#[derive(Debug, sqlx::FromRow)]
pub struct ActiveQueue {
    /// Workflow owning the requests.
    pub workflow_id: String,
    /// Registered action key.
    pub action_key: String,
    /// Actionable request count.
    pub count: i64,
}

const REQUEST_FROM: &str = " FROM instance_input_requests r JOIN instances i ON i.instance_id=r.instance_id JOIN instance_images ii ON ii.instance_id=i.instance_id JOIN images img ON img.image_id=ii.image_id";

fn push_actionable(query: &mut QueryBuilder<'_, Postgres>, at: DateTime<Utc>) {
    // Match managed-input discovery (including remind-mode waits past deadline).
    query.push(" AND r.tenant_id=i.tenant_id AND r.state='open' AND (r.deadline IS NULL OR r.deadline>")
        .push_bind(at)
        .push(" OR r.on_timeout='remind') AND i.status NOT IN ('completed','failed','cancelled')");
}

fn push_projection(query: &mut QueryBuilder<'_, Postgres>, fields: &[String]) {
    if fields.is_empty() {
        query.push("NULL::jsonb AS state");
    } else {
        query.push("COALESCE((SELECT jsonb_object_agg(v.key,v.value) FROM instance_state s CROSS JOIN LATERAL jsonb_each(s.state) v WHERE s.instance_id=i.instance_id AND v.key=ANY(")
            .push_bind(fields.to_vec()).push(")), '{}'::jsonb) AS state");
    }
}

impl InstanceRepository {
    /// Aggregate the same tenant-scoped predicates as listing, without row enrichment.
    pub async fn execution_counts(
        &self,
        options: &ListInstancesOptions,
    ) -> crate::error::Result<Vec<(runtara_core::domain::InstanceStatus, i64)>> {
        let mut query = QueryBuilder::new(
            "SELECT i.status::text, COUNT(*) FROM instances i LEFT JOIN instance_images ii ON i.instance_id=ii.instance_id LEFT JOIN images img ON ii.image_id=img.image_id",
        );
        crate::db::push_instance_filters(&mut query, options);
        query.push(" GROUP BY i.status");
        let rows: Vec<(String, i64)> = query.build_query_as().fetch_all(self.pool()).await?;
        rows.into_iter()
            .map(|(status, count)| {
                Ok((
                    runtara_store_postgres::encoding::status_from_str(&status)?,
                    count,
                ))
            })
            .collect()
    }

    /// Aggregate runtime display statuses (`running`, `paused`, `suspended`,
    /// `failed`, `completed`, `cancelled`, `retrying`) over the same predicates
    /// as `list`.
    pub async fn execution_display_counts(
        &self,
        options: &ListInstancesOptions,
    ) -> crate::error::Result<Vec<(String, i64)>> {
        let mut query = QueryBuilder::new("SELECT ");
        query.push(crate::db::INSTANCE_DISPLAY_STATUS_SQL).push(
            ", COUNT(*) FROM instances i \
                 LEFT JOIN instance_images ii ON i.instance_id=ii.instance_id \
                 LEFT JOIN images img ON ii.image_id=img.image_id",
        );
        crate::db::push_instance_filters(&mut query, options);
        query
            .push(" GROUP BY ")
            .push(crate::db::INSTANCE_DISPLAY_STATUS_SQL);
        let rows: Vec<(String, i64)> = query.build_query_as().fetch_all(self.pool()).await?;
        Ok(rows)
    }

    /// Query one workflow and action key, applying filters before pagination.
    pub async fn operation_requests(
        &self,
        tenant: &str,
        workflow: &str,
        action_key: &str,
        listing: &ListInstancesOptions,
        fields: &[String],
    ) -> crate::error::Result<RequestPage> {
        let mut options = listing.clone();
        options.tenant_id = Some(tenant.into());
        options.image_name_prefix = Some(format!("{workflow}:"));
        let mut tx = self.pool().begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await?;
        let at: DateTime<Utc> = sqlx::query_scalar("SELECT transaction_timestamp()")
            .fetch_one(&mut *tx)
            .await?;
        let filters = |q: &mut QueryBuilder<'_, Postgres>| {
            crate::db::push_instance_filters(q, &options);
            q.push(" AND r.action_key=")
                .push_bind(action_key.to_owned());
            push_actionable(q, at);
        };
        let mut count = QueryBuilder::new("SELECT COUNT(*)");
        count.push(REQUEST_FROM);
        filters(&mut count);
        let total = count.build_query_scalar().fetch_one(&mut *tx).await?;
        let mut page = QueryBuilder::new(
            "SELECT i.instance_id, i.run_label, img.name AS image_name, r.request_id, r.action_key, r.created_at AS requested_at, r.deadline, r.spec, ",
        );
        push_projection(&mut page, fields);
        page.push(REQUEST_FROM);
        filters(&mut page);
        if let Some(sort) = &options.state_sort {
            push_state_order(&mut page, sort);
            page.push(", r.request_id COLLATE \"C\" ASC");
        } else {
            page.push(" ORDER BY r.created_at ASC, r.instance_id COLLATE \"C\" ASC, r.request_id COLLATE \"C\" ASC");
        }
        page.push(" LIMIT ")
            .push_bind(options.limit.clamp(1, 100))
            .push(" OFFSET ")
            .push_bind(options.offset.max(0));
        let rows = page.build_query_as().fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(RequestPage { rows, total })
    }

    /// Tenant-wide discovery includes action keys removed from the current graph.
    pub async fn active_operation_queues(
        &self,
        tenant: &str,
    ) -> crate::error::Result<Vec<ActiveQueue>> {
        let mut query = QueryBuilder::new(
            "SELECT split_part(img.name,':',1) AS workflow_id, r.action_key, count(*) AS count",
        );
        query
            .push(REQUEST_FROM)
            .push(" WHERE i.tenant_id=")
            .push_bind(tenant.to_owned())
            .push(" AND r.action_key IS NOT NULL");
        push_actionable(&mut query, Utc::now());
        query.push(
            " GROUP BY split_part(img.name,':',1), r.action_key ORDER BY workflow_id, r.action_key",
        );
        Ok(query.build_query_as().fetch_all(self.pool()).await?)
    }
}

/// Cross-workflow decision source row joining `instance_input_requests`, `instances`, and `images`.
#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize)]
pub struct DecisionSourceRow {
    /// Owning tenant.
    pub tenant_id: String,
    /// Owning run instance ID.
    pub instance_id: String,
    /// Owning instance status (`pending`, `running`, `suspended`, `completed`, `failed`, `cancelled`).
    pub instance_status: String,
    /// Versioned workflow image name (`<workflow_id>:<version>`), empty if absent.
    pub image_name: String,
    /// Bounded decision request ID.
    pub request_id: String,
    /// Full wait signal ID.
    pub signal_id: String,
    /// Optional queue/action key.
    pub action_key: Option<String>,
    /// Serialized `InputRequestSpec` JSON text.
    pub spec: String,
    /// Timestamp when the decision was requested.
    pub created_at: DateTime<Utc>,
    /// Optional response deadline.
    pub deadline: Option<DateTime<Utc>>,
    /// Timeout behavior (`fail` or `remind`).
    pub on_timeout: String,
    /// First persistence timestamp when a `remind` decision passed its deadline.
    pub reminded_at: Option<DateTime<Utc>>,
    /// Input request state (`open`, `accepted`, `closed`).
    pub state: String,
    /// Receipt UUID if accepted.
    pub receipt_id: Option<uuid::Uuid>,
    /// Operation ID if accepted.
    pub operation_id: Option<String>,
    /// Canonical accepted payload bytes if accepted.
    pub accepted_payload: Option<Vec<u8>>,
    /// Canonical trusted acceptance context bytes if accepted.
    pub acceptance_context: Option<Vec<u8>>,
    /// Persistence acceptance timestamp if accepted.
    pub accepted_at: Option<DateTime<Utc>>,
    /// Optional decision note persisted on acceptance.
    pub note: Option<String>,
    /// Persisted actor ID who answered the decision.
    pub answered_by: Option<String>,
    /// Closure reason if closed.
    pub closure_reason: Option<String>,
    /// Persistence closure timestamp if closed.
    pub closed_at: Option<DateTime<Utc>>,
    /// The owning run's label, where it has one.
    #[sqlx(default)]
    #[serde(default)]
    pub run_label: Option<String>,
}

impl DecisionSourceRow {
    /// Extract the workflow ID from `image_name` (`<workflow_id>:<version>`).
    pub fn workflow_id(&self) -> &str {
        self.image_name
            .rsplit_once(':')
            .map(|(wf, _)| wf)
            .unwrap_or(&self.image_name)
    }

    /// Whether an unanswered row is still actively open at `now`.
    pub fn is_active_open(&self, now: DateTime<Utc>) -> bool {
        self.state == "open"
            && !matches!(
                self.instance_status.as_str(),
                "completed" | "failed" | "cancelled"
            )
            && (self.on_timeout == "remind" || self.deadline.is_none_or(|d| d > now))
    }
}

impl InstanceRepository {
    /// Look up a single decision across all workflows in `tenant` by `request_id`.
    pub async fn get_decision_source(
        &self,
        tenant: &str,
        request_id: &str,
    ) -> crate::error::Result<Option<DecisionSourceRow>> {
        let row = sqlx::query_as::<_, DecisionSourceRow>(
            "SELECT r.tenant_id, r.instance_id, i.status::text AS instance_status, \
                    COALESCE(img.name, '') AS image_name, \
                    r.request_id, r.signal_id, r.action_key, r.spec, r.created_at, \
                    r.deadline, r.on_timeout, r.reminded_at, r.state, \
                    r.receipt_id, r.operation_id, r.accepted_payload, r.acceptance_context, \
                    r.accepted_at, r.note, r.answered_by, r.closure_reason, r.closed_at, i.run_label \
             FROM instance_input_requests r \
             JOIN instances i ON i.instance_id = r.instance_id \
             LEFT JOIN instance_images ii ON ii.instance_id = i.instance_id \
             LEFT JOIN images img ON img.image_id = ii.image_id \
             WHERE r.tenant_id = $1 AND i.tenant_id = $1 AND r.request_id = $2 \
             ORDER BY r.created_at DESC \
             LIMIT 1",
        )
        .bind(tenant)
        .bind(request_id)
        .fetch_optional(self.pool())
        .await?;
        Ok(row)
    }

    /// Look up a single decision in `tenant` scoped to `(instance_id, request_id)`.
    pub async fn get_decision_source_for_instance(
        &self,
        tenant: &str,
        instance_id: &str,
        request_id: &str,
    ) -> crate::error::Result<Option<DecisionSourceRow>> {
        let row = sqlx::query_as::<_, DecisionSourceRow>(
            "SELECT r.tenant_id, r.instance_id, i.status::text AS instance_status, \
                    COALESCE(img.name, '') AS image_name, \
                    r.request_id, r.signal_id, r.action_key, r.spec, r.created_at, \
                    r.deadline, r.on_timeout, r.reminded_at, r.state, \
                    r.receipt_id, r.operation_id, r.accepted_payload, r.acceptance_context, \
                    r.accepted_at, r.note, r.answered_by, r.closure_reason, r.closed_at, i.run_label \
             FROM instance_input_requests r \
             JOIN instances i ON i.instance_id = r.instance_id \
             LEFT JOIN instance_images ii ON ii.instance_id = i.instance_id \
             LEFT JOIN images img ON img.image_id = ii.image_id \
             WHERE r.tenant_id = $1 AND i.tenant_id = $1 AND r.instance_id = $2 AND r.request_id = $3 \
             LIMIT 1",
        )
        .bind(tenant)
        .bind(instance_id)
        .bind(request_id)
        .fetch_optional(self.pool())
        .await?;
        Ok(row)
    }

    /// List open (or open + answered) decisions across all workflows in `tenant`.
    pub async fn list_decision_sources(
        &self,
        tenant: &str,
        include_answered: bool,
    ) -> crate::error::Result<Vec<DecisionSourceRow>> {
        let mut tx = self.pool().begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await?;
        let at: DateTime<Utc> = sqlx::query_scalar("SELECT transaction_timestamp()")
            .fetch_one(&mut *tx)
            .await?;

        let mut query = QueryBuilder::new(
            "SELECT r.tenant_id, r.instance_id, i.status::text AS instance_status, \
                    COALESCE(img.name, '') AS image_name, \
                    r.request_id, r.signal_id, r.action_key, r.spec, r.created_at, \
                    r.deadline, r.on_timeout, r.reminded_at, r.state, \
                    r.receipt_id, r.operation_id, r.accepted_payload, r.acceptance_context, \
                    r.accepted_at, r.note, r.answered_by, r.closure_reason, r.closed_at, i.run_label \
             FROM instance_input_requests r \
             JOIN instances i ON i.instance_id = r.instance_id \
             LEFT JOIN instance_images ii ON ii.instance_id = i.instance_id \
             LEFT JOIN images img ON img.image_id = ii.image_id \
             WHERE r.tenant_id = ",
        );
        query
            .push_bind(tenant.to_owned())
            .push(" AND i.tenant_id = ")
            .push_bind(tenant.to_owned());
        if include_answered {
            query
                .push(" AND (r.state = 'accepted' OR (r.state = 'open' AND (r.deadline IS NULL OR r.deadline > ")
                .push_bind(at)
                .push(" OR r.on_timeout = 'remind') AND i.status::text NOT IN ('completed', 'failed', 'cancelled')))");
        } else {
            query
                .push(" AND r.state = 'open' AND (r.deadline IS NULL OR r.deadline > ")
                .push_bind(at)
                .push(" OR r.on_timeout = 'remind') AND i.status::text NOT IN ('completed', 'failed', 'cancelled')");
        }
        query.push(" ORDER BY r.created_at ASC, r.request_id COLLATE \"C\" ASC");
        let rows = query.build_query_as().fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// The decisions of one run in `tenant` that closed because the run
    /// ended, oldest first.
    pub async fn list_terminated_decision_sources(
        &self,
        tenant: &str,
        instance_id: &str,
    ) -> crate::error::Result<Vec<DecisionSourceRow>> {
        let rows = sqlx::query_as::<_, DecisionSourceRow>(
            "SELECT r.tenant_id, r.instance_id, i.status::text AS instance_status, \
                    COALESCE(img.name, '') AS image_name, \
                    r.request_id, r.signal_id, r.action_key, r.spec, r.created_at, \
                    r.deadline, r.on_timeout, r.reminded_at, r.state, \
                    r.receipt_id, r.operation_id, r.accepted_payload, r.acceptance_context, \
                    r.accepted_at, r.note, r.answered_by, r.closure_reason, r.closed_at, i.run_label \
             FROM instance_input_requests r \
             JOIN instances i ON i.instance_id = r.instance_id \
             LEFT JOIN instance_images ii ON ii.instance_id = i.instance_id \
             LEFT JOIN images img ON img.image_id = ii.image_id \
             WHERE r.instance_id = $2 AND r.tenant_id = $1 AND i.tenant_id = $1 \
               AND r.state = 'closed' AND r.closure_reason = 'instance_terminated' \
             ORDER BY r.created_at ASC, r.request_id COLLATE \"C\" ASC",
        )
        .bind(tenant)
        .bind(instance_id)
        .fetch_all(self.pool())
        .await?;
        Ok(rows)
    }

    /// One batched projection for a page; no per-run fetches or full-state transport.
    pub async fn operation_state_projection(
        &self,
        tenant: &str,
        ids: &[String],
        fields: &[String],
    ) -> crate::error::Result<Vec<(String, Option<Value>)>> {
        let mut query = QueryBuilder::new("SELECT i.instance_id, ");
        push_projection(&mut query, fields);
        query
            .push(" FROM instances i WHERE i.tenant_id=")
            .push_bind(tenant.to_owned())
            .push(" AND i.instance_id=ANY(")
            .push_bind(ids.to_vec())
            .push(")");
        Ok(query.build_query_as().fetch_all(self.pool()).await?)
    }
}

/// Latest failed step and host failure reason for a page of terminal runs.
#[derive(Debug, sqlx::FromRow)]
pub struct RunFailure {
    /// Owning run.
    pub instance_id: String,
    /// Host-level reason, including failures with no step event.
    pub error: Option<String>,
    /// JSON error from the latest failed step, returned as text losslessly.
    pub detail: Option<String>,
}
impl InstanceRepository {
    /// A single tenant-scoped query enriches all failed rows in a page.
    pub async fn operation_failures(
        &self,
        tenant: &str,
        ids: &[String],
    ) -> crate::error::Result<Vec<RunFailure>> {
        let vocabulary = crate::step_vocabulary::workflow_steps();
        Ok(sqlx::query_as("SELECT i.instance_id,i.error,e.detail FROM instances i LEFT JOIN LATERAL (SELECT (convert_from(payload,'UTF8')::json -> $3)::text AS detail FROM instance_events WHERE instance_id=i.instance_id AND subtype=$4 AND (convert_from(payload,'UTF8')::json -> $3)::text IS NOT NULL AND (convert_from(payload,'UTF8')::json -> $3)::text <> 'null' ORDER BY id DESC LIMIT 1) e ON TRUE WHERE i.tenant_id=$1 AND i.instance_id=ANY($2) AND i.status='failed'")
            .bind(tenant).bind(ids).bind(vocabulary.error_key()).bind(vocabulary.end_subtype()).fetch_all(self.pool()).await?)
    }

    /// Compact per-workflow runtime telemetry for SpaceOverview, Rollup, Groups, and GettingStarted.
    pub async fn space_runtime_telemetry(
        &self,
        tenant: &str,
        window_start_utc: DateTime<Utc>,
        hour_buckets_utc: &[DateTime<Utc>],
    ) -> crate::error::Result<SpaceRuntimeTelemetry> {
        let mut tx = self.pool().begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await?;

        let runs_today_rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT split_part(img.name, ':', 1) AS workflow_id, COUNT(*) \
             FROM instances i \
             JOIN instance_images ii ON ii.instance_id = i.instance_id \
             JOIN images img ON img.image_id = ii.image_id \
             WHERE i.tenant_id = $1 AND i.created_at >= $2 \
             GROUP BY 1",
        )
        .bind(tenant)
        .bind(window_start_utc)
        .fetch_all(&mut *tx)
        .await?;

        let running_rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT split_part(img.name, ':', 1) AS workflow_id, COUNT(*) \
             FROM instances i \
             JOIN instance_images ii ON ii.instance_id = i.instance_id \
             JOIN images img ON img.image_id = ii.image_id \
             WHERE i.tenant_id = $1 AND i.status::text IN ('running', 'pending') \
             GROUP BY 1",
        )
        .bind(tenant)
        .fetch_all(&mut *tx)
        .await?;

        let total_rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT split_part(img.name, ':', 1) AS workflow_id, COUNT(*) \
             FROM instances i \
             JOIN instance_images ii ON ii.instance_id = i.instance_id \
             JOIN images img ON img.image_id = ii.image_id \
             WHERE i.tenant_id = $1 \
             GROUP BY 1",
        )
        .bind(tenant)
        .fetch_all(&mut *tx)
        .await?;

        type LatestRunRow = (String, String, DateTime<Utc>, String, Option<String>);
        type OpenDecisionRow = (
            String,
            String,
            String,
            String,
            DateTime<Utc>,
            Option<String>,
        );

        let latest_rows: Vec<LatestRunRow> = sqlx::query_as(&format!(
            "SELECT DISTINCT ON (split_part(img.name, ':', 1)) \
                    split_part(img.name, ':', 1) AS workflow_id, \
                    i.instance_id, i.created_at, {} AS status, i.error \
             FROM instances i \
             JOIN instance_images ii ON ii.instance_id = i.instance_id \
             JOIN images img ON img.image_id = ii.image_id \
             WHERE i.tenant_id = $1 \
             ORDER BY 1, i.created_at DESC, i.instance_id DESC",
            crate::db::INSTANCE_DISPLAY_STATUS_SQL,
        ))
        .bind(tenant)
        .fetch_all(&mut *tx)
        .await?;

        let decision_rows: Vec<OpenDecisionRow> = sqlx::query_as(
            "SELECT r.request_id, split_part(img.name, ':', 1) AS workflow_id, \
                    i.instance_id, r.spec, r.created_at, i.run_label \
             FROM instance_input_requests r \
             JOIN instances i ON i.instance_id = r.instance_id \
             JOIN instance_images ii ON ii.instance_id = i.instance_id \
             JOIN images img ON img.image_id = ii.image_id \
             WHERE r.tenant_id = $1 AND i.tenant_id = $1 \
               AND r.state = 'open' \
               AND (r.deadline IS NULL OR r.deadline > NOW() OR r.on_timeout = 'remind') \
               AND i.status::text NOT IN ('completed', 'failed', 'cancelled') \
             ORDER BY r.created_at DESC",
        )
        .bind(tenant)
        .fetch_all(&mut *tx)
        .await?;

        let handoff_rows: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT split_part(pimg.name, ':', 1) AS parent_workflow_id, \
                    split_part(cimg.name, ':', 1) AS child_workflow_id, \
                    COUNT(*) \
             FROM instances ci \
             JOIN instances pi ON pi.instance_id = ci.parent_instance_id \
             JOIN instance_images cii ON cii.instance_id = ci.instance_id \
             JOIN images cimg ON cimg.image_id = cii.image_id \
             JOIN instance_images pii ON pii.instance_id = pi.instance_id \
             JOIN images pimg ON pimg.image_id = pii.image_id \
             WHERE ci.tenant_id = $1 AND pi.tenant_id = $1 \
               AND ci.parent_instance_id IS NOT NULL \
               AND ci.created_at >= $2 \
             GROUP BY 1, 2",
        )
        .bind(tenant)
        .bind(window_start_utc)
        .fetch_all(&mut *tx)
        .await?;

        let vocabulary = crate::step_vocabulary::workflow_steps();
        let embed_step_rows: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT split_part(img.name, ':', 1) AS workflow_id, \
                    (CASE WHEN ie.subtype = $2 THEN convert_from(ie.payload, 'UTF8')::json ->> $3 END) AS step_id, \
                    COUNT(DISTINCT ie.instance_id) \
             FROM instance_events ie \
             JOIN instances i ON i.instance_id = ie.instance_id \
             JOIN instance_images ii ON ii.instance_id = i.instance_id \
             JOIN images img ON img.image_id = ii.image_id \
             WHERE i.tenant_id = $1 \
               AND ie.subtype = $2 \
               AND starts_with((CASE WHEN ie.subtype = $2 THEN convert_from(ie.payload, 'UTF8')::json ->> $4 END), $6) \
               AND (CASE WHEN ie.subtype = $2 THEN convert_from(ie.payload, 'UTF8')::json ->> $3 END) IS NOT NULL \
               AND i.created_at >= $5 \
             GROUP BY 1, 2",
        )
        .bind(tenant)
        .bind(vocabulary.start_subtype())
        .bind(vocabulary.correlation_key())
        .bind(vocabulary.kind_key())
        .bind(window_start_utc)
        // A call of another workflow's `run` is its step's kind
        // (`workflow.<id>/run`).
        .bind(runtara_dsl::lisp_steps::WORKFLOW_NAMESPACE_PREFIX)
        .fetch_all(&mut *tx)
        .await?;

        let hourly_counts = if let (Some(&earliest_bucket), Some(&latest_bucket)) =
            (hour_buckets_utc.first(), hour_buckets_utc.last())
        {
            let window_end = latest_bucket + Duration::hours(1);
            let rows: Vec<(String, i64, i64)> = sqlx::query_as(
                "SELECT split_part(img.name, ':', 1) AS workflow_id, \
                        FLOOR(EXTRACT(EPOCH FROM (i.created_at - $2)) / 3600)::bigint AS bucket_idx, \
                        COUNT(*) \
                 FROM instances i \
                 JOIN instance_images ii ON ii.instance_id = i.instance_id \
                 JOIN images img ON img.image_id = ii.image_id \
                 WHERE i.tenant_id = $1 AND i.created_at >= $2 AND i.created_at < $3 \
                 GROUP BY 1, 2",
            )
            .bind(tenant)
            .bind(earliest_bucket)
            .bind(window_end)
            .fetch_all(&mut *tx)
            .await?;

            rows.into_iter()
                .filter_map(|(workflow_id, bucket_idx, count)| {
                    let idx = usize::try_from(bucket_idx).ok()?;
                    if idx < hour_buckets_utc.len() {
                        Some(WorkflowHourBucket {
                            workflow_id,
                            bucket_idx: idx,
                            count,
                        })
                    } else {
                        None
                    }
                })
                .collect()
        } else {
            Vec::new()
        };

        let has_any_run: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM instances WHERE tenant_id = $1)")
                .bind(tenant)
                .fetch_one(&mut *tx)
                .await?;

        let has_any_decision: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM instance_input_requests WHERE tenant_id = $1)",
        )
        .bind(tenant)
        .fetch_one(&mut *tx)
        .await?;

        tx.commit().await?;

        let workflow_runs_today: HashMap<String, i64> = runs_today_rows.into_iter().collect();
        let workflow_running: HashMap<String, i64> = running_rows.into_iter().collect();
        let workflow_total_runs: HashMap<String, i64> = total_rows.into_iter().collect();

        let mut workflow_last_run = HashMap::new();
        let mut latest_failed_workflows = HashSet::new();
        let mut recent_failures = Vec::new();

        for (workflow_id, run_id, at, display_status, error) in latest_rows {
            let is_failed = display_status == "failed";
            workflow_last_run.insert(
                workflow_id.clone(),
                RuntimeLastRun {
                    run_id: run_id.clone(),
                    at,
                    status: display_status,
                },
            );
            if is_failed {
                latest_failed_workflows.insert(workflow_id.clone());
                recent_failures.push(RuntimeFailureItem {
                    run_id,
                    workflow_id,
                    error: error.unwrap_or_else(|| "Failed".to_string()),
                    at,
                });
            }
        }
        recent_failures.sort_by_key(|a| std::cmp::Reverse(a.at));
        recent_failures.truncate(50);

        let open_decisions = decision_rows
            .into_iter()
            .map(
                |(decision_id, workflow_id, instance_id, spec_raw, asked_at, run_label)| {
                    // Titled as the decisions queue titles it; where nothing
                    // names it, the caller names it by its workflow.
                    let question = serde_json::from_str::<Value>(&spec_raw)
                        .ok()
                        .and_then(|v| {
                            let metadata = v.get("metadata")?;
                            runtara_core::persistence::inputs::action_title(metadata).or_else(
                                || {
                                    metadata
                                        .get("message")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_owned)
                                },
                            )
                        })
                        .unwrap_or_default();
                    RuntimeOpenDecision {
                        decision_id,
                        workflow_id,
                        instance_id,
                        question,
                        asked_at,
                        run_label,
                    }
                },
            )
            .collect();

        let handoffs_today = handoff_rows
            .into_iter()
            .map(
                |(parent_workflow_id, child_workflow_id, count_today)| RuntimeHandoffCount {
                    parent_workflow_id,
                    child_workflow_id,
                    count_today,
                },
            )
            .collect();

        let embed_step_runs_today = embed_step_rows
            .into_iter()
            .map(
                |(workflow_id, step_id, count_today)| RuntimeEmbedStepCount {
                    workflow_id,
                    step_id,
                    count_today,
                },
            )
            .collect();

        Ok(SpaceRuntimeTelemetry {
            workflow_runs_today,
            workflow_running,
            workflow_total_runs,
            workflow_last_run,
            latest_failed_workflows,
            recent_failures,
            open_decisions,
            handoffs_today,
            embed_step_runs_today,
            hourly_counts,
            has_any_run,
            has_any_decision,
        })
    }
}

/// Compact per-workflow runtime telemetry returned by [`InstanceRepository::space_runtime_telemetry`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SpaceRuntimeTelemetry {
    /// Count of runs started today per workflow ID.
    pub workflow_runs_today: HashMap<String, i64>,
    /// Count of active (`running` or `pending`) runs per workflow ID.
    pub workflow_running: HashMap<String, i64>,
    /// Total run count per workflow ID.
    pub workflow_total_runs: HashMap<String, i64>,
    /// Latest run summary per workflow ID.
    pub workflow_last_run: HashMap<String, RuntimeLastRun>,
    /// Workflow IDs whose latest run has status `failed`.
    pub latest_failed_workflows: HashSet<String>,
    /// Recent failure items for failing workflows, newest first.
    pub recent_failures: Vec<RuntimeFailureItem>,
    /// Currently open actionable decisions across live instances.
    pub open_decisions: Vec<RuntimeOpenDecision>,
    /// Cross-workflow handoffs recorded today.
    pub handoffs_today: Vec<RuntimeHandoffCount>,
    /// Executed calls of another workflow recorded today per `(workflow_id, step_id)`.
    #[serde(default)]
    pub embed_step_runs_today: Vec<RuntimeEmbedStepCount>,
    /// Hourly run counts mapped into caller-provided UTC bucket indices.
    pub hourly_counts: Vec<WorkflowHourBucket>,
    /// Whether the tenant has any recorded run.
    pub has_any_run: bool,
    /// Whether the tenant has any recorded decision request.
    pub has_any_decision: bool,
}

/// Summary of the most recent run for a workflow.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeLastRun {
    /// Instance ID of the run.
    pub run_id: String,
    /// Creation timestamp of the run.
    pub at: DateTime<Utc>,
    /// Normalized UI display status (`running`, `suspended`, `completed`, `failed`, `cancelled`).
    pub status: String,
}

/// Recent failed run entry for SpaceOverview attention items.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeFailureItem {
    /// Instance ID of the failed run.
    pub run_id: String,
    /// Workflow ID.
    pub workflow_id: String,
    /// Failure summary text.
    pub error: String,
    /// Failure timestamp.
    pub at: DateTime<Utc>,
}

/// Open decision entry for SpaceOverview attention items and Rollup waiting counts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeOpenDecision {
    /// Input request ID.
    pub decision_id: String,
    /// Workflow ID.
    pub workflow_id: String,
    /// Owning instance ID.
    pub instance_id: String,
    /// Human-readable question prompt; empty when nothing in the request
    /// names it.
    pub question: String,
    /// Timestamp when the decision was requested.
    pub asked_at: DateTime<Utc>,
    /// The run's label, where it has one.
    #[serde(default)]
    pub run_label: Option<String>,
}

/// Count of child-workflow handoffs recorded today for a parent/child pair.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeHandoffCount {
    /// Parent workflow ID.
    pub parent_workflow_id: String,
    /// Child workflow ID.
    pub child_workflow_id: String,
    /// Number of handoffs today.
    pub count_today: i64,
}

/// Count of executed calls of another workflow recorded today for `(workflow_id, step_id)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeEmbedStepCount {
    /// Parent workflow ID.
    pub workflow_id: String,
    /// Step ID of the call.
    pub step_id: String,
    /// Number of runs today that executed that step.
    pub count_today: i64,
}

/// Run count for one workflow in one hourly bucket.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowHourBucket {
    /// Workflow ID.
    pub workflow_id: String,
    /// 0-based index into the requested 24-hour bucket array.
    pub bucket_idx: usize,
    /// Number of runs started in that bucket.
    pub count: i64,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn projections_bound_cost_and_treat_field_names_as_data() {
        assert!(validate_fields(&vec!["amount".into(); 33], None).is_err());
        assert!(validate_fields(&["bad\0field".into()], None).is_err());
        let sort = StateSort {
            field: "amount'); SELECT 1; --".into(),
            descending: false,
        };
        assert!(validate_fields(&[], Some(&sort)).is_ok());
        let mut query = QueryBuilder::new("SELECT i.instance_id FROM instances i");
        push_state_order(&mut query, &sort);
        assert!(query.sql().contains("s.state -> $1"));
        assert!(!query.sql().contains(&sort.field));
        assert!(query.sql().contains("NULLS LAST"));
    }
}

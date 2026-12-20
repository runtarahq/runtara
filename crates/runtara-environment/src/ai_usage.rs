// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Materialized per-instance, per-model AI token usage ledger and rollup queries.
//!
//! AI capabilities emit token usage in `step_debug_end` events in two shapes:
//! - `snake_case` (`prompt_tokens`, `completion_tokens`, `cache_read_tokens`,
//!   `cache_write_tokens`) from `chat-turn`, `chat-completion`, and `analyze-document`
//! - `camelCase` (`promptTokens`, `completionTokens`) from `text-completion`,
//!   `vision-to-text`, and `embed-text`
//!
//! Because `db_cleanup_worker` sweeps `step_debug_end` events after
//! `RUNTARA_EVENT_DEBUG_RETENTION_HOURS` (default 24h) and deletes terminal
//! instances after `RUNTARA_DB_CLEANUP_MAX_AGE_DAYS`, token counts are
//! materialized idempotently into `instance_ai_usage` on terminal transitions
//! and via a pre-sweep backstop before `step_debug_end` events are deleted.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use runtara_store_postgres::tenant_scope::scoped;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::PgPool;

use crate::error::Result;
use crate::step_vocabulary;

/// Token and call counts extracted for a single model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedModelUsage {
    /// Number of completed AI step calls for this model.
    pub calls: u64,
    /// Total input/prompt tokens across calls.
    pub prompt_tokens: u64,
    /// Total output/completion tokens across calls.
    pub completion_tokens: u64,
    /// Prompt tokens read from provider cache.
    pub cache_read_tokens: u64,
    /// Prompt tokens written to provider cache.
    pub cache_write_tokens: u64,
}

impl ExtractedModelUsage {
    fn add(&mut self, other: &Self) {
        self.calls = self.calls.saturating_add(other.calls);
        self.prompt_tokens = self.prompt_tokens.saturating_add(other.prompt_tokens);
        self.completion_tokens = self
            .completion_tokens
            .saturating_add(other.completion_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(other.cache_read_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(other.cache_write_tokens);
    }
}

/// Aggregated AI token usage for one `(workflow_id, model)` pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowModelUsage {
    /// Workflow identifier.
    pub workflow_id: String,
    /// Model identifier.
    pub model: String,
    /// Distinct runs (`instance_id`) that called this model in this workflow.
    pub runs_count: u64,
    /// Number of AI step calls.
    pub calls: u64,
    /// Total prompt/input tokens.
    pub prompt_tokens: u64,
    /// Total completion/output tokens.
    pub completion_tokens: u64,
    /// Prompt tokens read from provider cache.
    pub cache_read_tokens: u64,
    /// Prompt tokens written to provider cache.
    pub cache_write_tokens: u64,
}

/// Workspace/space AI usage rollup returned by [`query_ai_usage_rollup`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiUsageRollup {
    /// Distinct runs (`COUNT(DISTINCT instance_id)`) across the queried rows.
    pub total_runs: u64,
    /// Distinct runs per workflow (`workflow_id -> COUNT(DISTINCT instance_id)`).
    pub workflow_runs: BTreeMap<String, u64>,
    /// Aggregated counts grouped by `(workflow_id, model)`.
    pub rows: Vec<WorkflowModelUsage>,
}

fn read_u64_field(map: &Map<String, Value>, snake: &str, camel: &str) -> Option<u64> {
    map.get(snake).or_else(|| map.get(camel)).and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_i64().filter(|&n| n >= 0).map(|n| n as u64))
    })
}

/// Extract `(model, usage)` from a single `step_debug_end` JSON payload.
///
/// Returns `None` for failed steps (`payload.error` non-null or
/// `outputs._error == true`) or non-AI steps without token usage.
pub fn extract_step_usage(payload: &Value) -> Option<(String, ExtractedModelUsage)> {
    if let Some(err) = payload.get("error")
        && !err.is_null()
    {
        return None;
    }

    let outputs = payload.get("outputs")?.as_object()?;
    if outputs.get("_error").and_then(Value::as_bool) == Some(true) {
        return None;
    }

    let usage = outputs.get("usage")?.as_object()?;

    let prompt_tokens = read_u64_field(usage, "prompt_tokens", "promptTokens");
    let completion_tokens = read_u64_field(usage, "completion_tokens", "completionTokens");
    let cache_read_tokens = read_u64_field(usage, "cache_read_tokens", "cacheReadTokens");
    let cache_write_tokens = read_u64_field(usage, "cache_write_tokens", "cacheWriteTokens");
    let total_tokens = read_u64_field(usage, "total_tokens", "totalTokens");

    if prompt_tokens.is_none()
        && completion_tokens.is_none()
        && cache_read_tokens.is_none()
        && cache_write_tokens.is_none()
        && total_tokens.is_none()
    {
        return None;
    }

    let model = outputs
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            usage
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("unknown")
        .to_string();

    Some((
        model,
        ExtractedModelUsage {
            calls: 1,
            prompt_tokens: prompt_tokens.unwrap_or(0),
            completion_tokens: completion_tokens.unwrap_or(0),
            cache_read_tokens: cache_read_tokens.unwrap_or(0),
            cache_write_tokens: cache_write_tokens.unwrap_or(0),
        },
    ))
}

/// Aggregate raw `step_debug_end` JSON payloads into per-model usage totals.
pub fn aggregate_step_events<'a>(
    payloads: impl IntoIterator<Item = &'a [u8]>,
) -> BTreeMap<String, ExtractedModelUsage> {
    let mut by_model: BTreeMap<String, ExtractedModelUsage> = BTreeMap::new();
    for raw in payloads {
        let Ok(value) = serde_json::from_slice::<Value>(raw) else {
            continue;
        };
        if let Some((model, usage)) = extract_step_usage(&value) {
            by_model.entry(model).or_default().add(&usage);
        }
    }
    by_model
}

const BACKFILL_BATCH_LIMIT: i64 = 200;

/// Idempotently materialize AI token usage for `instance_id` into
/// `instance_ai_usage` inside `tenant_id`'s RLS scope.
///
/// Returns the number of model rows upserted.
pub async fn materialize_instance_ai_usage(
    pool: &PgPool,
    tenant_id: &str,
    instance_id: &str,
) -> Result<usize> {
    let tenant = tenant_id.to_owned();
    let instance = instance_id.to_owned();
    scoped(tenant.clone(), async move {
        materialize_instance_ai_usage_inner(pool, &tenant, &instance).await
    })
    .await
}

async fn materialize_instance_ai_usage_inner(
    pool: &PgPool,
    tenant_id: &str,
    instance_id: &str,
) -> Result<usize> {
    let end_subtype = step_vocabulary::workflow_steps().end_subtype();

    let meta: Option<(String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT split_part(img.name, ':', 1) AS workflow_id, \
                COALESCE(i.finished_at, i.created_at, NOW()) AS recorded_at \
         FROM instances i \
         JOIN instance_images ii ON ii.instance_id = i.instance_id \
         JOIN images img ON img.image_id = ii.image_id \
         WHERE i.tenant_id = $1 AND i.instance_id = $2 \
         LIMIT 1",
    )
    .bind(tenant_id)
    .bind(instance_id)
    .fetch_optional(pool)
    .await?;

    let Some((workflow_id, recorded_at)) = meta else {
        return Ok(0);
    };
    if workflow_id.is_empty() {
        return Ok(0);
    }

    let payloads: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT payload \
         FROM instance_events \
         WHERE instance_id = $1 \
           AND subtype = $2 \
           AND payload IS NOT NULL \
         ORDER BY id ASC",
    )
    .bind(instance_id)
    .bind(end_subtype)
    .fetch_all(pool)
    .await?;

    if payloads.is_empty() {
        return Ok(0);
    }

    let by_model = aggregate_step_events(payloads.iter().map(Vec::as_slice));
    if by_model.is_empty() {
        return Ok(0);
    }

    let mut tx = pool.begin().await?;
    let mut upserted = 0usize;
    for (model, usage) in by_model {
        sqlx::query(
            "INSERT INTO instance_ai_usage ( \
                 tenant_id, instance_id, workflow_id, model, \
                 calls, prompt_tokens, completion_tokens, \
                 cache_read_tokens, cache_write_tokens, recorded_at \
             ) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
             ON CONFLICT (instance_id, model) DO UPDATE SET \
                 tenant_id = EXCLUDED.tenant_id, \
                 workflow_id = EXCLUDED.workflow_id, \
                 calls = EXCLUDED.calls, \
                 prompt_tokens = EXCLUDED.prompt_tokens, \
                 completion_tokens = EXCLUDED.completion_tokens, \
                 cache_read_tokens = EXCLUDED.cache_read_tokens, \
                 cache_write_tokens = EXCLUDED.cache_write_tokens, \
                 recorded_at = EXCLUDED.recorded_at",
        )
        .bind(tenant_id)
        .bind(instance_id)
        .bind(&workflow_id)
        .bind(&model)
        .bind(i64::try_from(usage.calls).unwrap_or(i64::MAX))
        .bind(i64::try_from(usage.prompt_tokens).unwrap_or(i64::MAX))
        .bind(i64::try_from(usage.completion_tokens).unwrap_or(i64::MAX))
        .bind(i64::try_from(usage.cache_read_tokens).unwrap_or(i64::MAX))
        .bind(i64::try_from(usage.cache_write_tokens).unwrap_or(i64::MAX))
        .bind(recorded_at)
        .execute(&mut *tx)
        .await?;
        upserted += 1;
    }
    tx.commit().await?;
    Ok(upserted)
}

/// Bounded pre-migration backfill: materialize up to [`BACKFILL_BATCH_LIMIT`]
/// terminal runs in `[since_utc, until_utc]` that have `step_debug_end` usage
/// payloads but no rows in `instance_ai_usage` yet. Must run inside `scoped`.
async fn backfill_missing_ai_usage(
    pool: &PgPool,
    tenant_id: &str,
    workflow_ids: Option<&[String]>,
    since_utc: DateTime<Utc>,
    until_utc: DateTime<Utc>,
) {
    let end_subtype = step_vocabulary::workflow_steps().end_subtype();
    let candidates: std::result::Result<Vec<String>, sqlx::Error> = match workflow_ids {
        Some(ids) => {
            sqlx::query_scalar(
                "SELECT i.instance_id \
                 FROM instances i \
                 JOIN instance_images ii ON ii.instance_id = i.instance_id \
                 JOIN images img ON img.image_id = ii.image_id \
                 WHERE i.tenant_id = $1 \
                   AND i.status IN ('completed', 'failed', 'cancelled') \
                   AND COALESCE(i.finished_at, i.created_at) >= $2 \
                   AND COALESCE(i.finished_at, i.created_at) <= $3 \
                   AND split_part(img.name, ':', 1) = ANY($4) \
                   AND NOT EXISTS ( \
                       SELECT 1 FROM instance_ai_usage u \
                       WHERE u.tenant_id = i.tenant_id AND u.instance_id = i.instance_id \
                   ) \
                   AND EXISTS ( \
                       SELECT 1 FROM instance_events e \
                       WHERE e.instance_id = i.instance_id \
                         AND e.subtype = $5 \
                         AND e.payload IS NOT NULL \
                         AND position('usage'::bytea IN e.payload) > 0 \
                   ) \
                 ORDER BY COALESCE(i.finished_at, i.created_at) DESC \
                 LIMIT $6",
            )
            .bind(tenant_id)
            .bind(since_utc)
            .bind(until_utc)
            .bind(ids)
            .bind(end_subtype)
            .bind(BACKFILL_BATCH_LIMIT)
            .fetch_all(pool)
            .await
        }
        None => {
            sqlx::query_scalar(
                "SELECT i.instance_id \
                 FROM instances i \
                 WHERE i.tenant_id = $1 \
                   AND i.status IN ('completed', 'failed', 'cancelled') \
                   AND COALESCE(i.finished_at, i.created_at) >= $2 \
                   AND COALESCE(i.finished_at, i.created_at) <= $3 \
                   AND NOT EXISTS ( \
                       SELECT 1 FROM instance_ai_usage u \
                       WHERE u.tenant_id = i.tenant_id AND u.instance_id = i.instance_id \
                   ) \
                   AND EXISTS ( \
                       SELECT 1 FROM instance_events e \
                       WHERE e.instance_id = i.instance_id \
                         AND e.subtype = $4 \
                         AND e.payload IS NOT NULL \
                         AND position('usage'::bytea IN e.payload) > 0 \
                   ) \
                 ORDER BY COALESCE(i.finished_at, i.created_at) DESC \
                 LIMIT $5",
            )
            .bind(tenant_id)
            .bind(since_utc)
            .bind(until_utc)
            .bind(end_subtype)
            .bind(BACKFILL_BATCH_LIMIT)
            .fetch_all(pool)
            .await
        }
    };

    match candidates {
        Ok(instance_ids) => {
            for instance_id in instance_ids {
                if let Err(err) =
                    materialize_instance_ai_usage_inner(pool, tenant_id, &instance_id).await
                {
                    tracing::warn!(
                        tenant_id = %tenant_id,
                        instance_id = %instance_id,
                        error = %err,
                        "Failed to backfill AI usage for terminal instance"
                    );
                }
            }
        }
        Err(err) => {
            tracing::warn!(
                tenant_id = %tenant_id,
                error = %err,
                "Failed to scan unmaterialized historical AI usage candidates"
            );
        }
    }
}

/// Query aggregated AI usage for `tenant_id` across `workflow_ids` (or all
/// tenant workflows when `None`) in `[since_utc, until_utc]`.
pub async fn query_ai_usage_rollup(
    pool: &PgPool,
    tenant_id: &str,
    workflow_ids: Option<&[String]>,
    since_utc: DateTime<Utc>,
    until_utc: DateTime<Utc>,
) -> Result<AiUsageRollup> {
    if let Some(ids) = workflow_ids
        && ids.is_empty()
    {
        return Ok(AiUsageRollup::default());
    }

    let tenant = tenant_id.to_owned();
    let wf_filter = workflow_ids.map(|ids| ids.to_vec());

    scoped(tenant.clone(), async move {
        backfill_missing_ai_usage(pool, &tenant, wf_filter.as_deref(), since_utc, until_utc).await;

        type ModelRow = (String, String, i64, i64, i64, i64, i64, i64);

        let model_rows: Vec<ModelRow> = match &wf_filter {
            Some(ids) => {
                sqlx::query_as(
                    "SELECT workflow_id, model, \
                            COUNT(DISTINCT instance_id)::bigint AS runs_count, \
                            COALESCE(SUM(calls), 0)::bigint AS calls, \
                            COALESCE(SUM(prompt_tokens), 0)::bigint AS prompt_tokens, \
                            COALESCE(SUM(completion_tokens), 0)::bigint AS completion_tokens, \
                            COALESCE(SUM(cache_read_tokens), 0)::bigint AS cache_read_tokens, \
                            COALESCE(SUM(cache_write_tokens), 0)::bigint AS cache_write_tokens \
                     FROM instance_ai_usage \
                     WHERE tenant_id = $1 \
                       AND workflow_id = ANY($2) \
                       AND recorded_at >= $3 \
                       AND recorded_at <= $4 \
                     GROUP BY workflow_id, model \
                     ORDER BY workflow_id ASC, model ASC",
                )
                .bind(&tenant)
                .bind(ids)
                .bind(since_utc)
                .bind(until_utc)
                .fetch_all(pool)
                .await?
            }
            None => {
                sqlx::query_as(
                    "SELECT workflow_id, model, \
                            COUNT(DISTINCT instance_id)::bigint AS runs_count, \
                            COALESCE(SUM(calls), 0)::bigint AS calls, \
                            COALESCE(SUM(prompt_tokens), 0)::bigint AS prompt_tokens, \
                            COALESCE(SUM(completion_tokens), 0)::bigint AS completion_tokens, \
                            COALESCE(SUM(cache_read_tokens), 0)::bigint AS cache_read_tokens, \
                            COALESCE(SUM(cache_write_tokens), 0)::bigint AS cache_write_tokens \
                     FROM instance_ai_usage \
                     WHERE tenant_id = $1 \
                       AND recorded_at >= $2 \
                       AND recorded_at <= $3 \
                     GROUP BY workflow_id, model \
                     ORDER BY workflow_id ASC, model ASC",
                )
                .bind(&tenant)
                .bind(since_utc)
                .bind(until_utc)
                .fetch_all(pool)
                .await?
            }
        };

        if model_rows.is_empty() {
            return Ok(AiUsageRollup::default());
        }

        let wf_runs_rows: Vec<(String, i64)> = match &wf_filter {
            Some(ids) => {
                sqlx::query_as(
                    "SELECT workflow_id, COUNT(DISTINCT instance_id)::bigint AS runs_count \
                     FROM instance_ai_usage \
                     WHERE tenant_id = $1 \
                       AND workflow_id = ANY($2) \
                       AND recorded_at >= $3 \
                       AND recorded_at <= $4 \
                     GROUP BY workflow_id",
                )
                .bind(&tenant)
                .bind(ids)
                .bind(since_utc)
                .bind(until_utc)
                .fetch_all(pool)
                .await?
            }
            None => {
                sqlx::query_as(
                    "SELECT workflow_id, COUNT(DISTINCT instance_id)::bigint AS runs_count \
                     FROM instance_ai_usage \
                     WHERE tenant_id = $1 \
                       AND recorded_at >= $2 \
                       AND recorded_at <= $3 \
                     GROUP BY workflow_id",
                )
                .bind(&tenant)
                .bind(since_utc)
                .bind(until_utc)
                .fetch_all(pool)
                .await?
            }
        };

        let to_u64 = |v: i64| u64::try_from(v.max(0)).unwrap_or(0);
        let workflow_runs: BTreeMap<String, u64> = wf_runs_rows
            .into_iter()
            .map(|(wf, cnt)| (wf, to_u64(cnt)))
            .collect();
        // Each instance belongs to a single workflow, so summing per-workflow
        // distinct instance counts gives the exact workspace/space total.
        let total_runs = workflow_runs
            .values()
            .copied()
            .fold(0u64, u64::saturating_add);

        let rows = model_rows
            .into_iter()
            .map(
                |(
                    workflow_id,
                    model,
                    runs_count,
                    calls,
                    prompt_tokens,
                    completion_tokens,
                    cache_read_tokens,
                    cache_write_tokens,
                )| WorkflowModelUsage {
                    workflow_id,
                    model,
                    runs_count: to_u64(runs_count),
                    calls: to_u64(calls),
                    prompt_tokens: to_u64(prompt_tokens),
                    completion_tokens: to_u64(completion_tokens),
                    cache_read_tokens: to_u64(cache_read_tokens),
                    cache_write_tokens: to_u64(cache_write_tokens),
                },
            )
            .collect();

        Ok(AiUsageRollup {
            total_runs,
            workflow_runs,
            rows,
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extracts_snake_case_chat_turn_usage_with_cache() {
        let payload = json!({
            "step_id": "turn",
            "step_type": "Agent",
            "scope_id": "turns~0",
            "outputs": {
                "action": "tools",
                "model": "claude-sonnet-5-5",
                "usage": {
                    "prompt_tokens": 1200,
                    "completion_tokens": 85,
                    "total_tokens": 1285,
                    "cache_read_tokens": 900,
                    "cache_write_tokens": 200
                }
            }
        });

        let (model, usage) = extract_step_usage(&payload).expect("snake_case usage extracted");
        assert_eq!(model, "claude-sonnet-5-5");
        assert_eq!(
            usage,
            ExtractedModelUsage {
                calls: 1,
                prompt_tokens: 1200,
                completion_tokens: 85,
                cache_read_tokens: 900,
                cache_write_tokens: 200,
            }
        );
    }

    #[test]
    fn extracts_camel_case_text_completion_usage() {
        let payload = json!({
            "step_id": "summarize",
            "outputs": {
                "text": "Summary...",
                "model": "gpt-5.4",
                "usage": {
                    "promptTokens": 450,
                    "completionTokens": 120,
                    "totalTokens": 570
                }
            }
        });

        let (model, usage) = extract_step_usage(&payload).expect("camelCase usage extracted");
        assert_eq!(model, "gpt-5.4");
        assert_eq!(
            usage,
            ExtractedModelUsage {
                calls: 1,
                prompt_tokens: 450,
                completion_tokens: 120,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            }
        );
    }

    #[test]
    fn ignores_failed_and_non_ai_steps_and_aggregates_by_model() {
        let events = [
            serde_json::to_vec(&json!({
                "step_id": "fetch",
                "outputs": { "status": 200, "body": "ok" }
            }))
            .unwrap(),
            serde_json::to_vec(&json!({
                "step_id": "turn",
                "error": "rate limited",
                "outputs": {
                    "_error": true,
                    "model": "claude-sonnet-5-5",
                    "usage": { "prompt_tokens": 999, "completion_tokens": 1 }
                }
            }))
            .unwrap(),
            serde_json::to_vec(&json!({
                "step_id": "turn",
                "outputs": {
                    "_error": true,
                    "model": "gpt-5.4",
                    "usage": { "promptTokens": 888, "completionTokens": 2 }
                }
            }))
            .unwrap(),
            serde_json::to_vec(&json!({
                "step_id": "turn",
                "scope_id": "turns~0",
                "outputs": {
                    "model": "claude-sonnet-5-5",
                    "usage": {
                        "prompt_tokens": 1000,
                        "completion_tokens": 50,
                        "cache_read_tokens": 400
                    }
                }
            }))
            .unwrap(),
            serde_json::to_vec(&json!({
                "step_id": "turn",
                "scope_id": "turns~1",
                "outputs": {
                    "model": "claude-sonnet-5-5",
                    "usage": {
                        "prompt_tokens": 1500,
                        "completion_tokens": 100,
                        "cache_read_tokens": 1000,
                        "cache_write_tokens": 150
                    }
                }
            }))
            .unwrap(),
            serde_json::to_vec(&json!({
                "step_id": "embed",
                "outputs": {
                    "model": "text-embedding-3-small",
                    "usage": {
                        "promptTokens": 300,
                        "completionTokens": 0,
                        "totalTokens": 300
                    }
                }
            }))
            .unwrap(),
            b"not-valid-json".to_vec(),
        ];

        let agg = aggregate_step_events(events.iter().map(Vec::as_slice));
        assert_eq!(agg.len(), 2);
        assert_eq!(
            agg["claude-sonnet-5-5"],
            ExtractedModelUsage {
                calls: 2,
                prompt_tokens: 2500,
                completion_tokens: 150,
                cache_read_tokens: 1400,
                cache_write_tokens: 150,
            }
        );
        assert_eq!(
            agg["text-embedding-3-small"],
            ExtractedModelUsage {
                calls: 1,
                prompt_tokens: 300,
                completion_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            }
        );
    }
}

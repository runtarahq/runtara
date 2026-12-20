//! Space-scoped AI token & estimated cost rollup DTOs.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

/// Query parameters for `GET /api/runtime/spaces/{spaceId}/ai-usage`.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub struct AiUsageQuery {
    /// Optional cut space ID (secondary dimension filter).
    pub cut: Option<String>,
    /// Inclusive window start timestamp (RFC 3339; defaults to 7 days before `until`).
    #[param(value_type = Option<String>)]
    pub since: Option<DateTime<Utc>>,
    /// Inclusive window end timestamp (RFC 3339; defaults to now).
    #[param(value_type = Option<String>)]
    pub until: Option<DateTime<Utc>>,
    /// Optional single workflow ID filter within the space.
    pub workflow_id: Option<String>,
}

/// Aggregated AI token and cost totals.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsageTotalsDto {
    /// Distinct runs (`instance_id`) that made at least one AI call in the rollup.
    pub runs_count: u64,
    /// Total completed AI step calls.
    pub calls: u64,
    /// Total input/prompt tokens (including cached tokens).
    pub prompt_tokens: u64,
    /// Total output/completion tokens.
    pub completion_tokens: u64,
    /// Sum of `prompt_tokens + completion_tokens`.
    pub total_tokens: u64,
    /// Input tokens served from provider prompt cache.
    pub cache_read_tokens: u64,
    /// Input tokens written to provider prompt cache.
    pub cache_write_tokens: u64,
    /// Estimated USD cost computed at read time (`None` when unpriced / custom model).
    pub estimated_cost_usd: Option<f64>,
}

/// Per-model token and cost breakdown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModelUsageBreakdownDto {
    pub model: String,
    #[serde(flatten)]
    pub totals: TokenUsageTotalsDto,
}

/// Per-workflow token, cost, and model breakdown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowUsageBreakdownDto {
    pub workflow_id: String,
    pub workflow_name: String,
    #[serde(flatten)]
    pub totals: TokenUsageTotalsDto,
    pub by_model: Vec<ModelUsageBreakdownDto>,
}

/// Response for `GET /api/runtime/spaces/{spaceId}/ai-usage`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AiUsageRollupResponse {
    pub space_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cut: Option<String>,
    #[schema(value_type = String)]
    pub since: DateTime<Utc>,
    #[schema(value_type = String)]
    pub until: DateTime<Utc>,
    pub totals: TokenUsageTotalsDto,
    pub by_model: Vec<ModelUsageBreakdownDto>,
    pub by_workflow: Vec<WorkflowUsageBreakdownDto>,
}

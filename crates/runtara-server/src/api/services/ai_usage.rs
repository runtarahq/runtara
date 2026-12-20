//! Space-scoped AI token & cost rollup service and static model pricing table.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Duration, Utc};
use runtara_environment::ai_usage::{AiUsageRollup, WorkflowModelUsage};
use sqlx::PgPool;

use crate::api::dto::ai_usage::{
    AiUsageQuery, AiUsageRollupResponse, ModelUsageBreakdownDto, TokenUsageTotalsDto,
    WorkflowUsageBreakdownDto,
};
use crate::api::dto::spaces::Scope;
use crate::api::repositories::spaces::SpaceRepository;
use crate::api::services::spaces::{RunScopeData, SpaceError, SpaceService};
use crate::engine::Engine;

/// Per-million-token USD pricing for a model family.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelPricing {
    /// Standard (uncached) input price in USD per 1M tokens.
    pub input_per_1m_usd: f64,
    /// Output price in USD per 1M tokens.
    pub output_per_1m_usd: f64,
    /// Prompt cache read price in USD per 1M tokens.
    pub cache_read_per_1m_usd: f64,
    /// Prompt cache write price in USD per 1M tokens.
    pub cache_write_per_1m_usd: f64,
}

impl ModelPricing {
    const fn standard(input: f64, output: f64) -> Self {
        Self {
            input_per_1m_usd: input,
            output_per_1m_usd: output,
            cache_read_per_1m_usd: input * 0.1,
            cache_write_per_1m_usd: input * 1.25,
        }
    }

    const fn with_cache(input: f64, output: f64, cache_read: f64, cache_write: f64) -> Self {
        Self {
            input_per_1m_usd: input,
            output_per_1m_usd: output,
            cache_read_per_1m_usd: cache_read,
            cache_write_per_1m_usd: cache_write,
        }
    }
}

/// Normalize provider/region prefixes (e.g. `global.anthropic.claude-sonnet-4-6-v1:0`)
/// into a canonical model identifier for static pricing lookup.
fn normalize_model_id(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    for prefix in ["global.", "us.", "eu.", "apac."] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_string();
            break;
        }
    }
    for prefix in ["anthropic.", "amazon.", "openai.", "google.", "mistral."] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_string();
            break;
        }
    }
    if let Some((base, _)) = s.split_once(':') {
        s = base.to_string();
    }
    for suffix in ["-v1", "-v2", "-v3", "-latest"] {
        if let Some(base) = s.strip_suffix(suffix) {
            s = base.to_string();
            break;
        }
    }
    s
}

/// Static pricing table (`model_id_prefix -> ModelPricing`).
///
/// Ordered from most-specific prefix to least-specific prefix inside each family.
/// Returns `None` for unpriced or custom (`openai_compatible`) models.
pub fn lookup_model_pricing(model: &str) -> Option<ModelPricing> {
    let norm = normalize_model_id(model);
    if norm.is_empty() || norm == "unknown" {
        return None;
    }

    const TABLE: &[(&str, ModelPricing)] = &[
        // Anthropic Claude
        (
            "claude-opus-5",
            ModelPricing::with_cache(15.0, 75.0, 1.5, 18.75),
        ),
        (
            "claude-opus-4",
            ModelPricing::with_cache(15.0, 75.0, 1.5, 18.75),
        ),
        (
            "claude-sonnet-5",
            ModelPricing::with_cache(3.0, 15.0, 0.30, 3.75),
        ),
        (
            "claude-sonnet-4",
            ModelPricing::with_cache(3.0, 15.0, 0.30, 3.75),
        ),
        (
            "claude-3-7-sonnet",
            ModelPricing::with_cache(3.0, 15.0, 0.30, 3.75),
        ),
        (
            "claude-3-5-sonnet",
            ModelPricing::with_cache(3.0, 15.0, 0.30, 3.75),
        ),
        (
            "claude-haiku-5",
            ModelPricing::with_cache(0.80, 4.0, 0.08, 1.0),
        ),
        (
            "claude-haiku-4",
            ModelPricing::with_cache(0.80, 4.0, 0.08, 1.0),
        ),
        (
            "claude-3-5-haiku",
            ModelPricing::with_cache(0.80, 4.0, 0.08, 1.0),
        ),
        (
            "claude-fable-5",
            ModelPricing::with_cache(3.0, 15.0, 0.30, 3.75),
        ),
        // OpenAI
        ("gpt-6", ModelPricing::with_cache(2.50, 10.0, 0.25, 2.50)),
        ("gpt-5.5", ModelPricing::with_cache(2.50, 10.0, 0.25, 2.50)),
        (
            "gpt-5.4-nano",
            ModelPricing::with_cache(0.10, 0.40, 0.01, 0.10),
        ),
        (
            "gpt-5.4-mini",
            ModelPricing::with_cache(0.40, 1.60, 0.04, 0.40),
        ),
        ("gpt-5.4", ModelPricing::with_cache(2.50, 10.0, 0.25, 2.50)),
        ("gpt-5", ModelPricing::with_cache(2.00, 8.00, 0.20, 2.00)),
        (
            "gpt-4.1-nano",
            ModelPricing::with_cache(0.10, 0.40, 0.025, 0.10),
        ),
        (
            "gpt-4.1-mini",
            ModelPricing::with_cache(0.40, 1.60, 0.10, 0.40),
        ),
        ("gpt-4.1", ModelPricing::with_cache(2.00, 8.00, 0.50, 2.00)),
        (
            "gpt-4o-mini",
            ModelPricing::with_cache(0.15, 0.60, 0.075, 0.15),
        ),
        ("gpt-4o", ModelPricing::with_cache(2.50, 10.0, 1.25, 2.50)),
        ("o4-mini", ModelPricing::with_cache(1.10, 4.40, 0.275, 1.10)),
        ("o3", ModelPricing::with_cache(2.00, 8.00, 0.50, 2.00)),
        ("text-embedding-3-large", ModelPricing::standard(0.13, 0.0)),
        ("text-embedding-3-small", ModelPricing::standard(0.02, 0.0)),
        // Google Gemini
        (
            "gemini-4",
            ModelPricing::with_cache(0.30, 2.50, 0.075, 0.30),
        ),
        (
            "gemini-3.5-flash-lite",
            ModelPricing::with_cache(0.075, 0.30, 0.01875, 0.075),
        ),
        (
            "gemini-3.1-flash-lite",
            ModelPricing::with_cache(0.075, 0.30, 0.01875, 0.075),
        ),
        (
            "gemini-3.5-flash",
            ModelPricing::with_cache(0.15, 0.60, 0.0375, 0.15),
        ),
        (
            "gemini-3.6-flash",
            ModelPricing::with_cache(0.15, 0.60, 0.0375, 0.15),
        ),
        (
            "gemini-3.7-flash",
            ModelPricing::with_cache(0.15, 0.60, 0.0375, 0.15),
        ),
        (
            "gemini-3.8-flash",
            ModelPricing::with_cache(0.15, 0.60, 0.0375, 0.15),
        ),
        (
            "gemini-2.5-pro",
            ModelPricing::with_cache(1.25, 10.0, 0.3125, 1.25),
        ),
        (
            "gemini-2.5-flash",
            ModelPricing::with_cache(0.15, 0.60, 0.0375, 0.15),
        ),
        (
            "gemini-2.0-flash",
            ModelPricing::with_cache(0.10, 0.40, 0.025, 0.10),
        ),
        (
            "gemini-flash-lite",
            ModelPricing::with_cache(0.075, 0.30, 0.01875, 0.075),
        ),
        (
            "gemini-flash",
            ModelPricing::with_cache(0.15, 0.60, 0.0375, 0.15),
        ),
        ("gemini-embedding", ModelPricing::standard(0.02, 0.0)),
        // Amazon Nova & Titan
        ("nova-2-lite", ModelPricing::standard(0.06, 0.24)),
        ("nova-lite", ModelPricing::standard(0.06, 0.24)),
        ("nova-micro", ModelPricing::standard(0.035, 0.14)),
        ("nova-pro", ModelPricing::standard(0.80, 3.20)),
        ("nova-premier", ModelPricing::standard(2.50, 12.50)),
        ("titan-embed", ModelPricing::standard(0.02, 0.0)),
        // Mistral
        ("mistral-large", ModelPricing::standard(2.0, 6.0)),
        ("mistral-medium", ModelPricing::standard(0.40, 2.0)),
        ("mistral-small", ModelPricing::standard(0.10, 0.30)),
        ("codestral", ModelPricing::standard(0.30, 0.90)),
        ("ministral-3b", ModelPricing::standard(0.04, 0.04)),
        ("ministral-8b", ModelPricing::standard(0.10, 0.10)),
        ("ministral-14b", ModelPricing::standard(0.15, 0.15)),
    ];

    TABLE
        .iter()
        .find(|(prefix, _)| norm.starts_with(prefix))
        .map(|(_, pricing)| *pricing)
}

fn round_usd(usd: f64) -> f64 {
    (usd * 1_000_000.0).round() / 1_000_000.0
}

/// Compute estimated cost in USD for a model's token counts.
///
/// `prompt_tokens` includes cached tokens (`cache_read_tokens` and
/// `cache_write_tokens`), so standard input cost applies to the uncached
/// remainder `prompt_tokens - cache_read_tokens - cache_write_tokens`.
pub fn estimate_model_cost_usd(
    model: &str,
    prompt_tokens: u64,
    completion_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
) -> Option<f64> {
    let pricing = lookup_model_pricing(model)?;
    let cached_total = cache_read_tokens.saturating_add(cache_write_tokens);
    let uncached_prompt = prompt_tokens.saturating_sub(cached_total);
    let cost = ((uncached_prompt as f64) * pricing.input_per_1m_usd
        + (cache_read_tokens as f64) * pricing.cache_read_per_1m_usd
        + (cache_write_tokens as f64) * pricing.cache_write_per_1m_usd
        + (completion_tokens as f64) * pricing.output_per_1m_usd)
        / 1_000_000.0;
    Some(round_usd(cost))
}

/// Filter workflows from [`RunScopeData`] belonging to `space_id` (and optional `cut`
/// / `workflow_id` filter) using `SpaceTree::in_scope`.
pub fn filter_workflow_ids_for_scope(
    scope_data: &RunScopeData,
    space_id: &str,
    cut: Option<&str>,
    workflow_id_filter: Option<&str>,
) -> Vec<String> {
    let scope = Scope {
        space_id: space_id.to_string(),
        cut: cut.map(str::to_owned),
    };
    let mut ids: Vec<String> = scope_data
        .workflows
        .values()
        .filter(|wf| {
            scope_data
                .tree
                .in_scope(&wf.effective_space_id, &wf.tags, &scope)
        })
        .filter(|wf| workflow_id_filter.is_none_or(|target| wf.workflow_id == target))
        .map(|wf| wf.workflow_id.clone())
        .collect();
    ids.sort();
    ids
}

#[derive(Default)]
struct Accum {
    runs_count: u64,
    calls: u64,
    prompt_tokens: u64,
    completion_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
}

impl Accum {
    fn add_row(&mut self, row: &WorkflowModelUsage) {
        self.runs_count = self.runs_count.saturating_add(row.runs_count);
        self.calls = self.calls.saturating_add(row.calls);
        self.prompt_tokens = self.prompt_tokens.saturating_add(row.prompt_tokens);
        self.completion_tokens = self.completion_tokens.saturating_add(row.completion_tokens);
        self.cache_read_tokens = self.cache_read_tokens.saturating_add(row.cache_read_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(row.cache_write_tokens);
    }

    fn into_totals(self, runs_override: Option<u64>, cost: Option<f64>) -> TokenUsageTotalsDto {
        TokenUsageTotalsDto {
            runs_count: runs_override.unwrap_or(self.runs_count),
            calls: self.calls,
            prompt_tokens: self.prompt_tokens,
            completion_tokens: self.completion_tokens,
            total_tokens: self.prompt_tokens.saturating_add(self.completion_tokens),
            cache_read_tokens: self.cache_read_tokens,
            cache_write_tokens: self.cache_write_tokens,
            estimated_cost_usd: cost,
        }
    }
}

fn sum_optional_costs(costs: impl IntoIterator<Item = Option<f64>>) -> Option<f64> {
    let mut any = false;
    let mut total = 0.0;
    for cost in costs {
        any = true;
        total += cost?;
    }
    any.then(|| round_usd(total))
}

/// Pure projection from raw [`AiUsageRollup`] + [`RunScopeData`] into [`AiUsageRollupResponse`].
pub fn build_ai_usage_response(
    scope_data: &RunScopeData,
    space_id: &str,
    cut: Option<String>,
    since: DateTime<Utc>,
    until: DateTime<Utc>,
    rollup: AiUsageRollup,
) -> AiUsageRollupResponse {
    let mut by_model_acc: BTreeMap<String, Accum> = BTreeMap::new();
    let mut by_wf_rows: HashMap<String, Vec<&WorkflowModelUsage>> = HashMap::new();

    for row in &rollup.rows {
        by_model_acc
            .entry(row.model.clone())
            .or_default()
            .add_row(row);
        by_wf_rows
            .entry(row.workflow_id.clone())
            .or_default()
            .push(row);
    }

    let mut by_model: Vec<ModelUsageBreakdownDto> = by_model_acc
        .into_iter()
        .map(|(model, acc)| {
            let cost = estimate_model_cost_usd(
                &model,
                acc.prompt_tokens,
                acc.completion_tokens,
                acc.cache_read_tokens,
                acc.cache_write_tokens,
            );
            ModelUsageBreakdownDto {
                model,
                totals: acc.into_totals(None, cost),
            }
        })
        .collect();
    by_model.sort_by(|a, b| {
        b.totals
            .total_tokens
            .cmp(&a.totals.total_tokens)
            .then_with(|| a.model.cmp(&b.model))
    });

    let mut by_workflow: Vec<WorkflowUsageBreakdownDto> = by_wf_rows
        .into_iter()
        .map(|(workflow_id, rows)| {
            let workflow_name = scope_data
                .workflows
                .get(&workflow_id)
                .map(|wf| wf.name.clone())
                .unwrap_or_else(|| workflow_id.clone());

            let mut wf_acc = Accum::default();
            let mut wf_models = Vec::with_capacity(rows.len());
            for row in rows {
                wf_acc.add_row(row);
                let cost = estimate_model_cost_usd(
                    &row.model,
                    row.prompt_tokens,
                    row.completion_tokens,
                    row.cache_read_tokens,
                    row.cache_write_tokens,
                );
                wf_models.push(ModelUsageBreakdownDto {
                    model: row.model.clone(),
                    totals: TokenUsageTotalsDto {
                        runs_count: row.runs_count,
                        calls: row.calls,
                        prompt_tokens: row.prompt_tokens,
                        completion_tokens: row.completion_tokens,
                        total_tokens: row.prompt_tokens.saturating_add(row.completion_tokens),
                        cache_read_tokens: row.cache_read_tokens,
                        cache_write_tokens: row.cache_write_tokens,
                        estimated_cost_usd: cost,
                    },
                });
            }
            wf_models.sort_by(|a, b| {
                b.totals
                    .total_tokens
                    .cmp(&a.totals.total_tokens)
                    .then_with(|| a.model.cmp(&b.model))
            });

            let wf_cost = sum_optional_costs(wf_models.iter().map(|m| m.totals.estimated_cost_usd));
            let wf_runs = rollup.workflow_runs.get(&workflow_id).copied();

            WorkflowUsageBreakdownDto {
                workflow_id,
                workflow_name,
                totals: wf_acc.into_totals(wf_runs, wf_cost),
                by_model: wf_models,
            }
        })
        .collect();
    by_workflow.sort_by(|a, b| {
        b.totals
            .total_tokens
            .cmp(&a.totals.total_tokens)
            .then_with(|| a.workflow_name.cmp(&b.workflow_name))
    });

    let mut total_acc = Accum::default();
    for row in &rollup.rows {
        total_acc.add_row(row);
    }
    let total_cost = sum_optional_costs(by_model.iter().map(|m| m.totals.estimated_cost_usd));

    AiUsageRollupResponse {
        space_id: space_id.to_string(),
        cut,
        since,
        until,
        totals: total_acc.into_totals(Some(rollup.total_runs), total_cost),
        by_model,
        by_workflow,
    }
}

/// Service orchestrating space scope resolution and engine rollup queries.
#[derive(Clone)]
pub struct AiUsageService {
    pool: PgPool,
}

impl AiUsageService {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn get_space_ai_usage(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        space_id: &str,
        query: AiUsageQuery,
    ) -> Result<AiUsageRollupResponse, SpaceError> {
        let until = query.until.unwrap_or_else(Utc::now);
        let since = query.since.unwrap_or_else(|| until - Duration::days(7));
        if since > until {
            return Err(SpaceError::InvalidRequest(
                "`since` must not be after `until`.".to_string(),
            ));
        }

        let clean_cut = query
            .cut
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let clean_wf = query
            .workflow_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let scope_data = SpaceService::new(SpaceRepository::new(self.pool.clone()))
            .load_run_scope_data(tenant_id)
            .await?;

        if scope_data.tree.get(space_id).is_none() {
            return Err(SpaceError::NotFound("No such space.".to_string()));
        }
        if let Some(cut_id) = clean_cut.as_deref()
            && scope_data.tree.get(cut_id).is_none()
        {
            return Err(SpaceError::NotFound("No such space.".to_string()));
        }

        let workflow_ids = filter_workflow_ids_for_scope(
            &scope_data,
            space_id,
            clean_cut.as_deref(),
            clean_wf.as_deref(),
        );

        let rollup = if workflow_ids.is_empty() {
            AiUsageRollup::default()
        } else {
            engine
                .ai_usage_rollup(tenant_id, Some(workflow_ids), since, until)
                .await
                .map_err(SpaceError::Internal)?
        };

        Ok(build_ai_usage_response(
            &scope_data,
            space_id,
            clean_cut,
            since,
            until,
            rollup,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::repositories::spaces::{DimensionRow, SpaceRowRecord};
    use crate::api::services::spaces::{RunScopeWorkflow, SpaceTree};

    fn make_tree_and_scope_data() -> RunScopeData {
        let now = Utc::now();
        let spaces = vec![
            SpaceRowRecord {
                id: "sp_top".into(),
                org_id: "t1".into(),
                name: "Workspace".into(),
                slug: "workspace".into(),
                parent_id: None,
                dimension_id: None,
                icon: None,
                created_at: now,
            },
            SpaceRowRecord {
                id: "sp_ops".into(),
                org_id: "t1".into(),
                name: "Ops".into(),
                slug: "ops".into(),
                parent_id: Some("sp_top".into()),
                dimension_id: Some("dim_fn".into()),
                icon: None,
                created_at: now,
            },
            SpaceRowRecord {
                id: "sp_sales".into(),
                org_id: "t1".into(),
                name: "Sales".into(),
                slug: "sales".into(),
                parent_id: Some("sp_top".into()),
                dimension_id: Some("dim_fn".into()),
                icon: None,
                created_at: now,
            },
            SpaceRowRecord {
                id: "sp_eu".into(),
                org_id: "t1".into(),
                name: "EU".into(),
                slug: "eu".into(),
                parent_id: Some("sp_top".into()),
                dimension_id: Some("dim_region".into()),
                icon: None,
                created_at: now,
            },
        ];
        let dims = vec![
            DimensionRow {
                id: "dim_fn".into(),
                org_id: "t1".into(),
                key: "function".into(),
                name: "Function".into(),
                noun: "team".into(),
                none_label: "All".into(),
                position: 0,
                created_at: now,
            },
            DimensionRow {
                id: "dim_region".into(),
                org_id: "t1".into(),
                key: "region".into(),
                name: "Region".into(),
                noun: "region".into(),
                none_label: "All".into(),
                position: 1,
                created_at: now,
            },
        ];
        let tree = SpaceTree::from_records(&spaces, &dims).unwrap();
        let mut workflows = HashMap::new();
        workflows.insert(
            "wf_ops_eu".into(),
            RunScopeWorkflow {
                workflow_id: "wf_ops_eu".into(),
                name: "Ops EU Agent".into(),
                space_id: Some("sp_ops".into()),
                effective_space_id: "sp_ops".into(),
                tags: vec!["sp_eu".into()],
            },
        );
        workflows.insert(
            "wf_ops_us".into(),
            RunScopeWorkflow {
                workflow_id: "wf_ops_us".into(),
                name: "Ops US Agent".into(),
                space_id: Some("sp_ops".into()),
                effective_space_id: "sp_ops".into(),
                tags: vec![],
            },
        );
        workflows.insert(
            "wf_sales_eu".into(),
            RunScopeWorkflow {
                workflow_id: "wf_sales_eu".into(),
                name: "Sales EU Agent".into(),
                space_id: Some("sp_sales".into()),
                effective_space_id: "sp_sales".into(),
                tags: vec!["sp_eu".into()],
            },
        );
        RunScopeData {
            time_zone: "UTC".into(),
            tree,
            workflows,
        }
    }

    #[test]
    fn pricing_calculator_computes_known_models_and_returns_none_for_unpriced() {
        // claude-sonnet-5-5: $3/1M input, $15/1M output, $0.30/1M cache read, $3.75/1M cache write
        let cost = estimate_model_cost_usd("claude-sonnet-5-5", 1000, 200, 800, 100)
            .expect("priced model");
        // uncached = 1000 - 900 = 100 -> 0.0003
        // cache_read = 800 -> 0.00024
        // cache_write = 100 -> 0.000375
        // output = 200 -> 0.003
        // total = 0.003915
        assert!((cost - 0.003915).abs() < 1e-9, "got {cost}");

        // Bedrock regional/provider prefix normalizes to the same family
        let bedrock = estimate_model_cost_usd(
            "global.anthropic.claude-sonnet-4-6-v1:0",
            1_000_000,
            0,
            0,
            0,
        )
        .expect("bedrock anthropic priced");
        assert!((bedrock - 3.0).abs() < 1e-6);

        // Unpriced / custom openai_compatible models yield None
        assert_eq!(
            estimate_model_cost_usd("my-local-qwen-72b", 10_000, 500, 0, 0),
            None
        );
        assert_eq!(estimate_model_cost_usd("unknown", 100, 50, 0, 0), None);
    }

    #[test]
    fn space_tree_filtering_scopes_by_space_cut_and_workflow() {
        let data = make_tree_and_scope_data();

        assert_eq!(
            filter_workflow_ids_for_scope(&data, "sp_top", None, None),
            vec!["wf_ops_eu", "wf_ops_us", "wf_sales_eu"]
        );
        assert_eq!(
            filter_workflow_ids_for_scope(&data, "sp_ops", None, None),
            vec!["wf_ops_eu", "wf_ops_us"]
        );
        assert_eq!(
            filter_workflow_ids_for_scope(&data, "sp_ops", Some("sp_eu"), None),
            vec!["wf_ops_eu"]
        );
        assert_eq!(
            filter_workflow_ids_for_scope(&data, "sp_sales", Some("sp_eu"), Some("wf_ops_eu")),
            Vec::<String>::new()
        );
    }

    #[test]
    fn build_ai_usage_response_preserves_distinct_runs_and_null_cost_for_unpriced_mix() {
        let data = make_tree_and_scope_data();
        let until = Utc::now();
        let since = until - Duration::days(7);

        let mut workflow_runs = BTreeMap::new();
        workflow_runs.insert("wf_ops_eu".into(), 3);
        workflow_runs.insert("wf_sales_eu".into(), 2);

        let rollup = AiUsageRollup {
            total_runs: 5,
            workflow_runs,
            rows: vec![
                WorkflowModelUsage {
                    workflow_id: "wf_ops_eu".into(),
                    model: "gpt-5.4".into(),
                    runs_count: 3,
                    calls: 6,
                    prompt_tokens: 1000,
                    completion_tokens: 200,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                },
                WorkflowModelUsage {
                    workflow_id: "wf_ops_eu".into(),
                    model: "text-embedding-3-small".into(),
                    runs_count: 2, // same runs used embedding too
                    calls: 2,
                    prompt_tokens: 500,
                    completion_tokens: 0,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                },
                WorkflowModelUsage {
                    workflow_id: "wf_sales_eu".into(),
                    model: "custom-local-llm".into(),
                    runs_count: 2,
                    calls: 4,
                    prompt_tokens: 2000,
                    completion_tokens: 300,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                },
            ],
        };

        let resp = build_ai_usage_response(&data, "sp_top", None, since, until, rollup);
        // Distinct runs is 5, NOT 3+2+2=7
        assert_eq!(resp.totals.runs_count, 5);
        assert_eq!(resp.totals.calls, 12);
        assert_eq!(resp.totals.total_tokens, 4000);
        // Overall cost is None because custom-local-llm is unpriced
        assert_eq!(resp.totals.estimated_cost_usd, None);

        // wf_ops_eu only used priced models -> has Some(cost) and runs_count=3
        let ops = resp
            .by_workflow
            .iter()
            .find(|w| w.workflow_id == "wf_ops_eu")
            .unwrap();
        assert_eq!(ops.workflow_name, "Ops EU Agent");
        assert_eq!(ops.totals.runs_count, 3);
        assert!(ops.totals.estimated_cost_usd.is_some());

        // Wire JSON flattens totals into byModel / byWorkflow entries
        let json = serde_json::to_value(&resp).unwrap();
        assert_eq!(json["totals"]["runsCount"], 5);
        assert_eq!(json["byWorkflow"][0]["workflowName"], "Sales EU Agent");
        assert_eq!(json["byWorkflow"][0]["runsCount"], 2);
    }
}

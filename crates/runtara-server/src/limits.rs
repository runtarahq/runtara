// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Each tenant's operational limits, from its row in `tenants`
//! (`runtara-server tenants set`).
//!
//! A limit the row leaves NULL is the server's default,
//! `RUNTARA_DEFAULT_<LIMIT>` (for example `RUNTARA_DEFAULT_MAX_WORKFLOWS`),
//! read at boot; without one the tenant has no such limit. `oauth_apps` names
//! the platform OAuth apps the tenant's connections may use, NULL for every
//! one.
//!
//! Lookups ([`for_tenant`]) answer from memory: the tenants' rows are read at
//! boot ([`install`]), and again as they change, as the table announces each
//! change on [`CHANNEL`], with every row read again each [`RELOADED_EVERY`]
//! in case a notice was missed ([`crate::tenants::LiveTenants::follow`], which
//! keeps the served tenants from the same reading).

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

use sqlx::PgPool;

pub use runtara_admin::limits::{
    CHANNEL, Limit, RELOADED_EVERY, TenantLimits, defaults_from, defaults_from_env,
};

/// Tenants' limits, held in memory.
#[derive(Default)]
pub struct LimitsCache {
    defaults: RwLock<Arc<TenantLimits>>,
    /// Each tenant's row as last read, and what it resolves to.
    tenants: RwLock<HashMap<String, (TenantLimits, Arc<TenantLimits>)>>,
}

impl LimitsCache {
    /// Empty, with `defaults` for every tenant.
    pub fn new(defaults: TenantLimits) -> Self {
        Self {
            defaults: RwLock::new(Arc::new(defaults)),
            tenants: RwLock::default(),
        }
    }

    /// What applies to `tenant`: its row's, or the defaults when it has none.
    pub fn get(&self, tenant: &str) -> Arc<TenantLimits> {
        if let Some((_, resolved)) = self
            .tenants
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(tenant)
        {
            return resolved.clone();
        }
        self.defaults
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Replaces the defaults, resolving every tenant's row again.
    pub fn set_defaults(&self, defaults: TenantLimits) {
        let defaults = Arc::new(defaults);
        let mut tenants = self.tenants.write().unwrap_or_else(|e| e.into_inner());
        for (row, resolved) in tenants.values_mut() {
            *resolved = Arc::new(row.resolved(&defaults));
        }
        *self.defaults.write().unwrap_or_else(|e| e.into_inner()) = defaults;
    }

    /// Takes `row` as `tenant`'s; `None` when it has none.
    pub fn put(&self, tenant: &str, row: Option<TenantLimits>) {
        let mut tenants = self.tenants.write().unwrap_or_else(|e| e.into_inner());
        match row {
            Some(row) => {
                let defaults = self
                    .defaults
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let resolved = Arc::new(row.resolved(&defaults));
                tenants.insert(tenant.to_owned(), (row, resolved));
            }
            None => {
                tenants.remove(tenant);
            }
        }
    }

    /// Reads `tenants`' rows now.
    pub async fn load(&self, pool: &PgPool, tenants: &[String]) -> Result<(), String> {
        let rows = crate::tenants::rows(pool, tenants).await?;
        for tenant in tenants {
            self.put(tenant, rows.get(tenant).cloned());
        }
        Ok(())
    }

    /// Takes `rows` as every tenant's: a tenant without one has the
    /// defaults.
    pub fn replace(&self, rows: Vec<(String, TenantLimits)>) {
        let defaults = self
            .defaults
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let tenants = rows
            .into_iter()
            .map(|(tenant, row)| {
                let resolved = Arc::new(row.resolved(&defaults));
                (tenant, (row, resolved))
            })
            .collect();
        *self.tenants.write().unwrap_or_else(|e| e.into_inner()) = tenants;
    }
}

static CACHE: OnceLock<Arc<LimitsCache>> = OnceLock::new();

/// The process's cache, empty with no defaults until [`install`]ed.
pub fn cache() -> &'static Arc<LimitsCache> {
    CACHE.get_or_init(|| Arc::new(LimitsCache::default()))
}

/// What applies to `tenant` now. Never reads the database.
pub fn for_tenant(tenant: &str) -> Arc<TenantLimits> {
    cache().get(tenant)
}

/// Reads the server's defaults and every tenant's row. At boot; the rows
/// are then kept as they change by the one listener on the table
/// ([`crate::tenants::follow`]).
pub async fn install(pool: &PgPool) -> Result<(), String> {
    let cache = cache();
    cache.set_defaults(defaults_from_env()?);
    cache.replace(crate::tenants::list_with_limits(pool).await?);
    Ok(())
}

/// The stricter of an infrastructure cap and a tenant's limit.
pub fn effective_limit(infra: usize, limit: Option<u32>) -> usize {
    match limit {
        Some(limit) => infra.min(limit as usize),
        None => infra,
    }
}

/// A count limit before a create: the tenant already holds `current` of the
/// kind `limit` caps, so one more is refused once `current` reaches it.
pub fn count_decision(
    limits: &TenantLimits,
    limit: Limit,
    current: u64,
) -> Result<(), crate::limit_error::Refusal> {
    match limits.get(limit) {
        Some(maximum) if current >= u64::from(maximum) => Err(
            crate::limit_error::Refusal::limit_exceeded(limit, u64::from(maximum)),
        ),
        _ => Ok(()),
    }
}

/// The runs-in-flight limit: `in_flight` runs already, against the stricter
/// of `infra_cap` (`MAX_CONCURRENT_EXECUTIONS`) and the tenant's limit.
pub fn concurrent_executions_decision(
    limits: &TenantLimits,
    in_flight: u64,
    infra_cap: usize,
) -> Result<(), crate::limit_error::Refusal> {
    let cap = effective_limit(infra_cap, limits.max_concurrent_executions);
    if in_flight >= cap as u64 {
        return Err(crate::limit_error::Refusal::limit_exceeded(
            Limit::MaxConcurrentExecutions,
            cap as u64,
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| pairs.get(name).cloned()
    }

    #[test]
    fn each_limit_has_its_column_option_name_and_default_setting() {
        assert_eq!(Limit::MaxWorkflows.column(), "max_workflows");
        assert_eq!(Limit::MaxWorkflows.option(), "max-workflows");
        assert_eq!(Limit::MaxWorkflows.name(), "maxWorkflows");
        assert_eq!(
            Limit::ApiRequestsPerMinute.default_env(),
            "RUNTARA_DEFAULT_API_REQUESTS_PER_MINUTE"
        );
        for limit in Limit::ALL {
            assert_eq!(Limit::from_option(&limit.option()), Some(limit));
            assert_eq!(
                serde_json::to_value(limit).unwrap(),
                serde_json::json!(limit.name())
            );
        }
        assert_eq!(Limit::from_option("max-tiers"), None);
    }

    #[test]
    fn a_rate_or_size_is_at_least_one_and_a_count_at_least_zero() {
        assert_eq!(Limit::MaxApiKeys.parse("0"), Ok(0));
        assert!(Limit::ApiRequestsPerMinute.parse("0").is_err());
        assert_eq!(Limit::CompilationsPerHour.parse(" 12 "), Ok(12));
        for bad in ["-1", "many", "", "1.5", "99999999999"] {
            assert!(Limit::MaxWorkflows.parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn defaults_come_from_the_environment_and_a_bad_one_stops_the_start() {
        let defaults = defaults_from(env(&[
            ("RUNTARA_DEFAULT_MAX_WORKFLOWS", "10"),
            ("RUNTARA_DEFAULT_WORKFLOW_CALLS_PER_MINUTE", "600"),
            ("RUNTARA_DEFAULT_MAX_API_KEYS", ""),
        ]))
        .unwrap();
        assert_eq!(defaults.max_workflows, Some(10));
        assert_eq!(defaults.workflow_calls_per_minute, Some(600));
        assert_eq!(defaults.max_api_keys, None);
        assert_eq!(defaults.oauth_apps, None);
        let error =
            defaults_from(env(&[("RUNTARA_DEFAULT_COMPILATIONS_PER_HOUR", "0")])).unwrap_err();
        assert!(
            error.contains("RUNTARA_DEFAULT_COMPILATIONS_PER_HOUR"),
            "{error}"
        );
    }

    #[test]
    fn a_rows_value_wins_a_null_is_the_default_and_no_default_is_no_limit() {
        let defaults = TenantLimits {
            max_workflows: Some(10),
            max_api_keys: Some(3),
            ..Default::default()
        };
        let cache = LimitsCache::new(defaults.clone());
        cache.put(
            "acme",
            Some(TenantLimits {
                max_workflows: Some(1),
                ..Default::default()
            }),
        );
        let acme = cache.get("acme");
        assert_eq!(acme.max_workflows, Some(1), "the row's value");
        assert_eq!(acme.max_api_keys, Some(3), "NULL: the default");
        // A tenant without a row has the defaults.
        assert_eq!(*cache.get("other"), defaults);
        // Its row gone, so is its own value.
        cache.put("acme", None);
        assert_eq!(cache.get("acme").max_workflows, Some(10));
    }

    #[test]
    fn new_defaults_apply_to_rows_already_read() {
        let cache = LimitsCache::new(TenantLimits::default());
        cache.put("acme", Some(TenantLimits::default()));
        assert_eq!(cache.get("acme").max_api_keys, None);
        cache.set_defaults(TenantLimits {
            max_api_keys: Some(2),
            ..Default::default()
        });
        assert_eq!(cache.get("acme").max_api_keys, Some(2));
    }

    #[test]
    fn oauth_apps_are_every_one_when_null_and_only_those_listed_otherwise() {
        let every = TenantLimits::default();
        assert!(every.allows_oauth_app("hubspot"));
        let some = TenantLimits {
            oauth_apps: Some(vec!["hubspot".into()]),
            ..Default::default()
        };
        assert!(some.allows_oauth_app("hubspot"));
        assert!(!some.allows_oauth_app("slack"));
        let none = TenantLimits {
            oauth_apps: Some(Vec::new()),
            ..Default::default()
        };
        assert!(!none.allows_oauth_app("hubspot"));
    }

    #[test]
    fn settings_name_what_a_row_sets() {
        let row = TenantLimits {
            max_workflows: Some(5),
            api_requests_per_minute: Some(100),
            oauth_apps: Some(vec!["a".into(), "b".into()]),
            ..Default::default()
        };
        assert_eq!(
            row.settings(),
            [
                ("api-requests-per-minute".to_owned(), "100".to_owned()),
                ("max-workflows".to_owned(), "5".to_owned()),
                ("oauth-apps".to_owned(), "a,b".to_owned()),
            ]
        );
        assert!(TenantLimits::default().settings().is_empty());
    }

    #[test]
    fn count_limits_refuse_at_the_maximum_and_sizes_over_it() {
        let limits = TenantLimits {
            max_api_keys: Some(2),
            ..Default::default()
        };
        assert!(count_decision(&limits, Limit::MaxApiKeys, 1).is_ok());
        let refused = count_decision(&limits, Limit::MaxApiKeys, 2).unwrap_err();
        assert_eq!(refused.json_body()["limit"], "maxApiKeys");
        assert_eq!(refused.json_body()["maximum"], 2);
        assert!(count_decision(&limits, Limit::MaxWorkflows, 1_000).is_ok());
    }

    #[test]
    fn the_concurrency_cap_is_the_stricter_of_infrastructure_and_tenant() {
        assert_eq!(effective_limit(16, None), 16);
        assert_eq!(effective_limit(16, Some(4)), 4);
        assert_eq!(effective_limit(4, Some(16)), 4);
        let limits = TenantLimits {
            max_concurrent_executions: Some(2),
            ..Default::default()
        };
        assert!(concurrent_executions_decision(&limits, 1, 16).is_ok());
        let refused = concurrent_executions_decision(&limits, 2, 16).unwrap_err();
        assert_eq!(refused.json_body()["maximum"], 2);
        assert!(concurrent_executions_decision(&TenantLimits::default(), 15, 16).is_ok());
        assert!(concurrent_executions_decision(&TenantLimits::default(), 16, 16).is_err());
    }
}

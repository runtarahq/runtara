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
//! Lookups ([`for_tenant`]) answer from memory: the served tenants' rows are
//! read at boot ([`install`]), and again as they change, as the table
//! announces each change on [`CHANNEL`], with every row read again each
//! [`RELOADED_EVERY`] in case a notice was missed.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sqlx::PgPool;

/// The channel `tenants` announces a changed row on, with the tenant's id.
pub const CHANNEL: &str = "runtara_tenants";

/// How often every served tenant's row is read again, whatever was heard.
pub const RELOADED_EVERY: Duration = Duration::from_secs(60);

/// One of a tenant's limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Limit {
    /// Runs in flight at once.
    MaxConcurrentExecutions,
    /// Authenticated API requests per minute.
    ApiRequestsPerMinute,
    /// Requested compilations per hour.
    CompilationsPerHour,
    /// Calls runs make per minute that start external work; a run over it
    /// waits rather than fails.
    WorkflowCallsPerMinute,
    /// Items one object-model bulk request may carry.
    ObjectModelBulkRequestLimit,
    /// Workflows the tenant may hold.
    MaxWorkflows,
    /// Object schemas the tenant may hold.
    MaxObjectSchemas,
    /// API keys the tenant may hold.
    MaxApiKeys,
}

impl Limit {
    pub const ALL: [Limit; 8] = [
        Limit::MaxConcurrentExecutions,
        Limit::ApiRequestsPerMinute,
        Limit::CompilationsPerHour,
        Limit::WorkflowCallsPerMinute,
        Limit::ObjectModelBulkRequestLimit,
        Limit::MaxWorkflows,
        Limit::MaxObjectSchemas,
        Limit::MaxApiKeys,
    ];

    /// Its column in `tenants`.
    pub const fn column(self) -> &'static str {
        match self {
            Limit::MaxConcurrentExecutions => "max_concurrent_executions",
            Limit::ApiRequestsPerMinute => "api_requests_per_minute",
            Limit::CompilationsPerHour => "compilations_per_hour",
            Limit::WorkflowCallsPerMinute => "workflow_calls_per_minute",
            Limit::ObjectModelBulkRequestLimit => "object_model_bulk_request_limit",
            Limit::MaxWorkflows => "max_workflows",
            Limit::MaxObjectSchemas => "max_object_schemas",
            Limit::MaxApiKeys => "max_api_keys",
        }
    }

    /// Its name in a refusal's body: camelCase.
    pub const fn name(self) -> &'static str {
        match self {
            Limit::MaxConcurrentExecutions => "maxConcurrentExecutions",
            Limit::ApiRequestsPerMinute => "apiRequestsPerMinute",
            Limit::CompilationsPerHour => "compilationsPerHour",
            Limit::WorkflowCallsPerMinute => "workflowCallsPerMinute",
            Limit::ObjectModelBulkRequestLimit => "objectModelBulkRequestLimit",
            Limit::MaxWorkflows => "maxWorkflows",
            Limit::MaxObjectSchemas => "maxObjectSchemas",
            Limit::MaxApiKeys => "maxApiKeys",
        }
    }

    /// Its option on the command line: `--max-workflows`, without the dashes.
    pub fn option(self) -> String {
        self.column().replace('_', "-")
    }

    /// The setting naming the server's default: `RUNTARA_DEFAULT_MAX_WORKFLOWS`.
    pub fn default_env(self) -> String {
        format!("RUNTARA_DEFAULT_{}", self.column().to_ascii_uppercase())
    }

    /// The least value it may take: a rate, a concurrency or a request size
    /// of 0 would refuse everything, while holding 0 of a thing is a limit.
    pub const fn minimum(self) -> u32 {
        match self {
            Limit::MaxWorkflows | Limit::MaxObjectSchemas | Limit::MaxApiKeys => 0,
            _ => 1,
        }
    }

    /// Whether a request over it may succeed later as it is (a rate or the
    /// runs in flight), so it is refused with 429 rather than 403.
    pub const fn is_transient(self) -> bool {
        matches!(
            self,
            Limit::MaxConcurrentExecutions
                | Limit::ApiRequestsPerMinute
                | Limit::CompilationsPerHour
                | Limit::WorkflowCallsPerMinute
        )
    }

    /// The limit whose option is `name`.
    pub fn from_option(name: &str) -> Option<Limit> {
        Limit::ALL.into_iter().find(|limit| limit.option() == name)
    }

    /// Reads a value for it, refusing one under its minimum.
    pub fn parse(self, raw: &str) -> Result<u32, String> {
        let value: u32 = raw.trim().parse().map_err(|_| {
            format!(
                "{} must be a whole number of at least {}, not '{raw}'",
                self.option(),
                self.minimum()
            )
        })?;
        if value < self.minimum() {
            return Err(format!(
                "{} must be at least {}, not {value}",
                self.option(),
                self.minimum()
            ));
        }
        Ok(value)
    }
}

/// A tenant's limits: its row's values, or, resolved, what applies to it.
/// `None` is no limit (in a row: the server's default).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TenantLimits {
    pub max_concurrent_executions: Option<u32>,
    pub api_requests_per_minute: Option<u32>,
    pub compilations_per_hour: Option<u32>,
    pub workflow_calls_per_minute: Option<u32>,
    pub object_model_bulk_request_limit: Option<u32>,
    pub max_workflows: Option<u32>,
    pub max_object_schemas: Option<u32>,
    pub max_api_keys: Option<u32>,
    /// The platform OAuth apps the tenant may use: `None` for every one.
    pub oauth_apps: Option<Vec<String>>,
}

impl TenantLimits {
    pub fn get(&self, limit: Limit) -> Option<u32> {
        *self.slot(limit)
    }

    pub fn set(&mut self, limit: Limit, value: Option<u32>) {
        *self.slot_mut(limit) = value;
    }

    fn slot(&self, limit: Limit) -> &Option<u32> {
        match limit {
            Limit::MaxConcurrentExecutions => &self.max_concurrent_executions,
            Limit::ApiRequestsPerMinute => &self.api_requests_per_minute,
            Limit::CompilationsPerHour => &self.compilations_per_hour,
            Limit::WorkflowCallsPerMinute => &self.workflow_calls_per_minute,
            Limit::ObjectModelBulkRequestLimit => &self.object_model_bulk_request_limit,
            Limit::MaxWorkflows => &self.max_workflows,
            Limit::MaxObjectSchemas => &self.max_object_schemas,
            Limit::MaxApiKeys => &self.max_api_keys,
        }
    }

    fn slot_mut(&mut self, limit: Limit) -> &mut Option<u32> {
        match limit {
            Limit::MaxConcurrentExecutions => &mut self.max_concurrent_executions,
            Limit::ApiRequestsPerMinute => &mut self.api_requests_per_minute,
            Limit::CompilationsPerHour => &mut self.compilations_per_hour,
            Limit::WorkflowCallsPerMinute => &mut self.workflow_calls_per_minute,
            Limit::ObjectModelBulkRequestLimit => &mut self.object_model_bulk_request_limit,
            Limit::MaxWorkflows => &mut self.max_workflows,
            Limit::MaxObjectSchemas => &mut self.max_object_schemas,
            Limit::MaxApiKeys => &mut self.max_api_keys,
        }
    }

    /// What applies to a tenant with this row: each value it sets, else the
    /// default's.
    pub fn resolved(&self, defaults: &TenantLimits) -> TenantLimits {
        let mut resolved = TenantLimits {
            oauth_apps: self
                .oauth_apps
                .clone()
                .or_else(|| defaults.oauth_apps.clone()),
            ..TenantLimits::default()
        };
        for limit in Limit::ALL {
            resolved.set(limit, self.get(limit).or(defaults.get(limit)));
        }
        resolved
    }

    /// Whether the tenant may use the platform OAuth app `app_id`.
    pub fn allows_oauth_app(&self, app_id: &str) -> bool {
        self.oauth_apps
            .as_ref()
            .is_none_or(|apps| apps.iter().any(|app| app == app_id))
    }

    /// The limits this sets, as `key=value` (the command line's spelling), in
    /// [`Limit::ALL`]'s order, then `oauth-apps=a,b`.
    pub fn settings(&self) -> Vec<(String, String)> {
        let mut settings: Vec<(String, String)> = Limit::ALL
            .into_iter()
            .filter_map(|limit| Some((limit.option(), self.get(limit)?.to_string())))
            .collect();
        if let Some(apps) = &self.oauth_apps {
            settings.push(("oauth-apps".to_owned(), apps.join(",")));
        }
        settings
    }
}

/// The server's defaults, from `RUNTARA_DEFAULT_<LIMIT>` as `var` gives them.
pub fn defaults_from(var: impl Fn(&str) -> Option<String>) -> Result<TenantLimits, String> {
    let mut defaults = TenantLimits::default();
    for limit in Limit::ALL {
        let name = limit.default_env();
        let Some(raw) = var(&name).filter(|raw| !raw.trim().is_empty()) else {
            continue;
        };
        let value = limit
            .parse(&raw)
            .map_err(|error| format!("{name}: {error}"))?;
        defaults.set(limit, Some(value));
    }
    Ok(defaults)
}

/// The server's defaults, from its environment.
pub fn defaults_from_env() -> Result<TenantLimits, String> {
    defaults_from(|name| std::env::var(name).ok())
}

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

    /// Keeps `tenants`' rows as they change, until the runtime stops:
    /// each announced change is read as it is heard, and every row again each
    /// [`RELOADED_EVERY`], and whenever listening starts over.
    pub fn follow(
        self: &Arc<Self>,
        pool: PgPool,
        tenants: Vec<String>,
    ) -> tokio::task::JoinHandle<()> {
        let cache = self.clone();
        tokio::spawn(async move {
            loop {
                if let Err(error) = cache.listen(&pool, &tenants).await {
                    tracing::warn!(%error, "tenants' limits changes are not heard; listening again");
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        })
    }

    async fn listen(&self, pool: &PgPool, tenants: &[String]) -> Result<(), sqlx::Error> {
        let mut listener = sqlx::postgres::PgListener::connect_with(pool).await?;
        listener.listen(CHANNEL).await?;
        self.reload(pool, tenants).await;
        let mut every = tokio::time::interval(RELOADED_EVERY);
        every.tick().await;
        loop {
            tokio::select! {
                notice = listener.try_recv() => match notice? {
                    Some(notice) => {
                        let tenant = notice.payload();
                        if tenants.iter().any(|served| served == tenant) {
                            self.reload(pool, std::slice::from_ref(&tenant.to_owned())).await;
                        }
                    }
                    // The connection was lost and is made again on the next
                    // call: what changed meanwhile was not heard.
                    None => self.reload(pool, tenants).await,
                },
                _ = every.tick() => self.reload(pool, tenants).await,
            }
        }
    }

    async fn reload(&self, pool: &PgPool, tenants: &[String]) {
        if let Err(error) = self.load(pool, tenants).await {
            tracing::warn!(%error, "tenants' limits were not read again; they keep the last read");
        }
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

/// Reads the server's defaults and `tenants`' rows, then keeps the rows as
/// they change. At boot, once the served tenants are known.
pub async fn install(pool: &PgPool, tenants: &[String]) -> Result<(), String> {
    let cache = cache();
    cache.set_defaults(defaults_from_env()?);
    cache.load(pool, tenants).await?;
    cache.follow(pool.clone(), tenants.to_vec());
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

/// The bulk-request size limit: `requested` items in one request, refused
/// when over it.
pub fn bulk_size_decision(
    limits: &TenantLimits,
    requested: usize,
) -> Result<(), crate::limit_error::Refusal> {
    match limits.object_model_bulk_request_limit {
        Some(maximum) if requested > maximum as usize => {
            Err(crate::limit_error::Refusal::limit_exceeded(
                Limit::ObjectModelBulkRequestLimit,
                u64::from(maximum),
            ))
        }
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
        assert!(Limit::ObjectModelBulkRequestLimit.parse("0").is_err());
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
        assert_eq!(acme.max_object_schemas, None, "no default: unlimited");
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
            object_model_bulk_request_limit: Some(100),
            ..Default::default()
        };
        assert!(count_decision(&limits, Limit::MaxApiKeys, 1).is_ok());
        let refused = count_decision(&limits, Limit::MaxApiKeys, 2).unwrap_err();
        assert_eq!(refused.json_body()["limit"], "maxApiKeys");
        assert_eq!(refused.json_body()["maximum"], 2);
        assert!(count_decision(&limits, Limit::MaxWorkflows, 1_000).is_ok());
        assert!(bulk_size_decision(&limits, 100).is_ok());
        assert!(bulk_size_decision(&limits, 101).is_err());
        assert!(bulk_size_decision(&TenantLimits::default(), 1_000_000).is_ok());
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

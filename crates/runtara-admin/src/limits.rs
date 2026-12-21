// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Each tenant's operational limits, stored in its row of `tenants`.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The channel `tenants` announces a changed row on, with the tenant's id.
pub const CHANNEL: &str = "runtara_tenants";

/// How often every tenant's row is read again, whatever was heard.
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
    /// Workflows the tenant may hold.
    MaxWorkflows,
    /// API keys the tenant may hold.
    MaxApiKeys,
}

impl Limit {
    pub const ALL: [Limit; 6] = [
        Limit::MaxConcurrentExecutions,
        Limit::ApiRequestsPerMinute,
        Limit::CompilationsPerHour,
        Limit::WorkflowCallsPerMinute,
        Limit::MaxWorkflows,
        Limit::MaxApiKeys,
    ];

    /// Its column in `tenants`.
    pub const fn column(self) -> &'static str {
        match self {
            Limit::MaxConcurrentExecutions => "max_concurrent_executions",
            Limit::ApiRequestsPerMinute => "api_requests_per_minute",
            Limit::CompilationsPerHour => "compilations_per_hour",
            Limit::WorkflowCallsPerMinute => "workflow_calls_per_minute",
            Limit::MaxWorkflows => "max_workflows",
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
            Limit::MaxWorkflows => "maxWorkflows",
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
            Limit::MaxWorkflows | Limit::MaxApiKeys => 0,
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

    /// The limit whose camelCase wire name is `name`.
    pub fn from_name(name: &str) -> Option<Limit> {
        Limit::ALL.into_iter().find(|limit| limit.name() == name)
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
    pub max_workflows: Option<u32>,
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
            Limit::MaxWorkflows => &self.max_workflows,
            Limit::MaxApiKeys => &self.max_api_keys,
        }
    }

    fn slot_mut(&mut self, limit: Limit) -> &mut Option<u32> {
        match limit {
            Limit::MaxConcurrentExecutions => &mut self.max_concurrent_executions,
            Limit::ApiRequestsPerMinute => &mut self.api_requests_per_minute,
            Limit::CompilationsPerHour => &mut self.compilations_per_hour,
            Limit::WorkflowCallsPerMinute => &mut self.workflow_calls_per_minute,
            Limit::MaxWorkflows => &mut self.max_workflows,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_lookup_and_parsing() {
        for limit in Limit::ALL {
            assert_eq!(Limit::from_option(&limit.option()), Some(limit));
            assert_eq!(Limit::from_name(limit.name()), Some(limit));
        }
        assert_eq!(Limit::MaxWorkflows.parse("0"), Ok(0));
        assert!(Limit::MaxConcurrentExecutions.parse("0").is_err());
        assert_eq!(Limit::ApiRequestsPerMinute.parse(" 120 "), Ok(120));
    }

    #[test]
    fn resolved_falls_back_to_defaults_and_oauth_apps() {
        let mut defaults = TenantLimits::default();
        defaults.set(Limit::MaxWorkflows, Some(10));
        defaults.set(Limit::MaxApiKeys, Some(5));
        defaults.oauth_apps = Some(vec!["hubspot".to_owned()]);

        let mut row = TenantLimits::default();
        row.set(Limit::MaxWorkflows, Some(50));

        let resolved = row.resolved(&defaults);
        assert_eq!(resolved.get(Limit::MaxWorkflows), Some(50));
        assert_eq!(resolved.get(Limit::MaxApiKeys), Some(5));
        assert!(resolved.allows_oauth_app("hubspot"));
        assert!(!resolved.allows_oauth_app("slack"));
        assert_eq!(
            resolved.settings(),
            vec![
                ("max-workflows".to_owned(), "50".to_owned()),
                ("max-api-keys".to_owned(), "5".to_owned()),
                ("oauth-apps".to_owned(), "hubspot".to_owned()),
            ]
        );
    }

    #[test]
    fn defaults_from_reads_env_and_rejects_invalid() {
        let defaults = defaults_from(|name| match name {
            "RUNTARA_DEFAULT_MAX_WORKFLOWS" => Some("25".to_owned()),
            "RUNTARA_DEFAULT_MAX_API_KEYS" => Some("  ".to_owned()),
            _ => None,
        })
        .unwrap();
        assert_eq!(defaults.get(Limit::MaxWorkflows), Some(25));
        assert_eq!(defaults.get(Limit::MaxApiKeys), None);

        let err = defaults_from(|name| {
            (name == "RUNTARA_DEFAULT_API_REQUESTS_PER_MINUTE").then(|| "0".to_owned())
        })
        .unwrap_err();
        assert!(err.contains("RUNTARA_DEFAULT_API_REQUESTS_PER_MINUTE"));
    }
}

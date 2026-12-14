// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Compatibility lookup for `(integration_id, default_for)` pairs.
//!
//! Connection records store `default_for` as a list of agent ids (`slack`,
//! `postgres`): the agents a connection is the tenant's default for. The
//! connection service needs to validate that the `integration_id` of a
//! connection is one the agent it is claimed as default for serves.
//!
//! The agent set is loaded once at server boot into an `AgentCatalog`;
//! this module captures the catalog's `agent id → integration_ids` view
//! into a small value type, and the connection service consumes only that.

use std::collections::HashMap;

/// Maps each agent id to the integration ids it serves. Constructed once at
/// server boot from the runtime [`AgentCatalog`], then passed by `Arc` to
/// every `ConnectionService`.
///
/// [`AgentCatalog`]: runtara_dsl::agent_meta::AgentCatalog
#[derive(Debug, Clone, Default)]
pub struct IntegrationCompatibility {
    by_default_for: HashMap<String, Vec<String>>,
}

impl IntegrationCompatibility {
    /// Build from a raw map. Useful in tests where the caller wants to
    /// inline a fixture without going through `AgentCatalog`.
    pub fn new(by_default_for: HashMap<String, Vec<String>>) -> Self {
        Self { by_default_for }
    }

    /// Build from a runtime [`AgentCatalog`]: one entry per agent, keyed by
    /// its id.
    ///
    /// [`AgentCatalog`]: runtara_dsl::agent_meta::AgentCatalog
    pub fn from_catalog(catalog: &runtara_dsl::agent_meta::AgentCatalog) -> Self {
        Self {
            by_default_for: catalog
                .agents()
                .iter()
                .map(|a| (a.id.clone(), a.integration_ids.clone()))
                .collect(),
        }
    }

    /// True if `integration_id` is one of the ids the agent `default_for`
    /// serves.
    pub fn is_compatible(&self, integration_id: &str, default_for: &str) -> bool {
        self.by_default_for
            .get(default_for)
            .map(|ids| ids.iter().any(|id| id == integration_id))
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_dsl::agent_meta::{AgentCatalog, AgentInfo};

    #[test]
    fn from_catalog_maps_each_agent_id_to_its_integrations() {
        let slack = AgentInfo {
            id: "slack".into(),
            name: "Slack".into(),
            description: "".into(),
            has_side_effects: true,
            supports_connections: true,
            integration_ids: vec!["slack_oauth".into()],
            capabilities: vec![],
        };
        let compat =
            IntegrationCompatibility::from_catalog(&AgentCatalog::from_agents(vec![slack]));

        assert!(compat.is_compatible("slack_oauth", "slack"));
        assert!(!compat.is_compatible("slack_oauth", "mailgun"));
    }
}

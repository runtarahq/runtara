// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Compatibility lookup for `(integration_id, default_for)` pairs.
//!
//! Connection records store `default_for` as a list of strings — usually
//! an agent id like `slack`, sometimes a virtual platform bucket like
//! `object_storage`. The connection service needs to validate that the
//! `integration_id` of a connection actually belongs to the bucket the
//! caller is claiming it as default for.
//!
//! Resolving the answer requires knowing which `integration_ids` each
//! "bucket" supports — which used to come from `crate::registry`
//! at validation time. That coupled the connection service to the agent
//! crate. After the runtime-discovery migration, the agent set is loaded
//! once at server boot into an `AgentCatalog`; this module captures the
//! catalog's `default_for → integration_ids` view into a small value
//! type, and the connection service consumes only that.

use std::collections::{BTreeSet, HashMap};

/// Platform-level virtual default-for bucket: the connection types the
/// file-storage UI / API treats as interchangeable. Not an agent — kept
/// here so it doesn't leak into service code that's otherwise
/// agent-agnostic.
pub const OBJECT_STORAGE_DEFAULT_FOR: &str = "object_storage";

/// What makes an agent an object store: these capabilities, which the
/// file-storage UI calls on any of them alike. The `object_storage` bucket
/// is the connection types of every agent that has them all.
pub const OBJECT_STORAGE_CAPABILITIES: &[&str] = &[
    "storage-copy-file",
    "storage-create-bucket",
    "storage-delete-bucket",
    "storage-delete-file",
    "storage-download-file",
    "storage-generate-presigned-url",
    "storage-get-file-info",
    "storage-list-buckets",
    "storage-list-files",
    "storage-upload-file",
];

/// Maps each `default_for` bucket (an agent id, or a virtual bucket like
/// `object_storage`) to the integration ids that satisfy it. Constructed
/// once at server boot from the runtime [`AgentCatalog`], then passed by
/// `Arc` to every `ConnectionService`.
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

    /// Build from a runtime [`AgentCatalog`]. Each agent contributes one
    /// entry keyed by its id; `object_storage` holds the connection types
    /// of every agent that is an object store
    /// ([`OBJECT_STORAGE_CAPABILITIES`]).
    ///
    /// [`AgentCatalog`]: runtara_dsl::agent_meta::AgentCatalog
    pub fn from_catalog(catalog: &runtara_dsl::agent_meta::AgentCatalog) -> Self {
        let mut by_default_for: HashMap<String, Vec<String>> = catalog
            .agents()
            .iter()
            .map(|a| (a.id.clone(), a.integration_ids.clone()))
            .collect();
        let object_storage: BTreeSet<String> = catalog
            .agents()
            .iter()
            .filter(|agent| {
                OBJECT_STORAGE_CAPABILITIES.iter().all(|wanted| {
                    agent
                        .capabilities
                        .iter()
                        .any(|capability| capability.id == *wanted)
                })
            })
            .flat_map(|agent| agent.integration_ids.iter().cloned())
            .collect();
        // Inserted last, so it wins over an agent that happens to share the
        // id (none does).
        by_default_for.insert(
            OBJECT_STORAGE_DEFAULT_FOR.to_string(),
            object_storage.into_iter().collect(),
        );
        Self { by_default_for }
    }

    /// True if `integration_id` is one of the ids declared for the
    /// `default_for` bucket.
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
    use runtara_dsl::agent_meta::{AgentCatalog, AgentInfo, CapabilityInfo, FieldTypeInfo};

    fn agent(id: &str, integration_id: &str, capabilities: &[&str]) -> AgentInfo {
        AgentInfo {
            id: id.into(),
            name: id.into(),
            description: "".into(),
            has_side_effects: true,
            supports_connections: true,
            integration_ids: vec![integration_id.into()],
            capabilities: capabilities
                .iter()
                .map(|capability| CapabilityInfo {
                    id: (*capability).into(),
                    name: (*capability).into(),
                    display_name: None,
                    description: None,
                    input_type: "Input".into(),
                    inputs: vec![],
                    output: FieldTypeInfo {
                        type_name: "Output".into(),
                        format: None,
                        display_name: None,
                        description: None,
                        items: None,
                        fields: None,
                        nullable: false,
                        type_ref: None,
                        definitions: None,
                    },
                    has_side_effects: true,
                    is_idempotent: false,
                    rate_limited: true,
                    suspends: false,
                    known_errors: vec![],
                    tags: vec![],
                    workflow_run: None,
                })
                .collect(),
        }
    }

    #[test]
    fn from_catalog_maps_each_agent_id_to_its_integrations() {
        let catalog = AgentCatalog::from_agents(vec![agent("slack", "slack_oauth", &["send"])]);
        let compat = IntegrationCompatibility::from_catalog(&catalog);

        assert!(compat.is_compatible("slack_oauth", "slack"));
        assert!(!compat.is_compatible("slack_oauth", "mailgun"));
        assert!(!compat.is_compatible("slack_oauth", OBJECT_STORAGE_DEFAULT_FOR));
    }

    #[test]
    fn object_storage_is_every_agent_with_the_storage_capabilities() {
        let partial = &OBJECT_STORAGE_CAPABILITIES[1..];
        let catalog = AgentCatalog::from_agents(vec![
            agent("s3-storage", "s3_compatible", OBJECT_STORAGE_CAPABILITIES),
            agent("blob-storage", "example_blobs", OBJECT_STORAGE_CAPABILITIES),
            agent("files", "example_files", partial),
        ]);
        let compat = IntegrationCompatibility::from_catalog(&catalog);

        assert!(compat.is_compatible("s3_compatible", OBJECT_STORAGE_DEFAULT_FOR));
        assert!(compat.is_compatible("example_blobs", OBJECT_STORAGE_DEFAULT_FOR));
        assert!(!compat.is_compatible("example_files", OBJECT_STORAGE_DEFAULT_FOR));
        assert!(compat.is_compatible("example_blobs", "blob-storage"));
    }
}

//! Connection validation for workflow steps.
//!
//! Validates that connection_id references in Agent steps point to
//! existing connections in the database.

use std::collections::HashSet;

use runtara_dsl::agent_meta::AgentCatalog;

use super::reference_validation::{IssueCategory, ValidationIssue};

/// Lightweight view of a tenant connection used by the validator to suggest
/// candidates when a referenced connection is missing. Decoupled from
/// `ConnectionDto` so this module doesn't pull in runtara-connections.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ConnectionRef {
    pub id: String,
    pub integration_id: Option<String>,
    pub title: String,
}

/// Extract all statically bound connection IDs referenced in a Lisp DSL 4.0 workflow.
pub fn extract_lisp_connection_ids(workflow: &runtara_lisp::ast::LispWorkflow) -> HashSet<String> {
    runtara_dsl::lisp_steps::summary::collect_static_connections(workflow)
        .into_iter()
        .filter_map(|u| u.connection_id)
        .collect()
}

/// Validate statically bound connection IDs in a Lisp DSL 4.0 workflow against
/// the tenant's existing connections, appending candidate suggestions on mismatch.
pub fn validate_lisp_connections_with_candidates(
    workflow: &runtara_lisp::ast::LispWorkflow,
    tenant_connections: &[ConnectionRef],
    catalog: &AgentCatalog,
) -> Vec<ValidationIssue> {
    let existing: HashSet<&str> = tenant_connections.iter().map(|c| c.id.as_str()).collect();
    let mut issues = Vec::new();
    for u in runtara_dsl::lisp_steps::summary::collect_static_connections(workflow) {
        if let Some(conn_id) = u.connection_id.as_deref() {
            if !existing.contains(conn_id) {
                let integration_ids = catalog.integration_ids_for(&u.agent_id);
                let candidates: Vec<String> = tenant_connections
                    .iter()
                    .filter(|c| {
                        integration_ids.is_empty()
                            || c.integration_id.as_deref().is_some_and(|id| {
                                integration_ids.iter().any(|allowed| allowed == id)
                            })
                    })
                    .map(|c| format!("'{}' ({})", c.id, c.title))
                    .collect();
                let hint = if candidates.is_empty() {
                    String::new()
                } else {
                    format!(". Available connections: {}", candidates.join(", "))
                };
                issues.push(
                    ValidationIssue::error(
                        IssueCategory::MissingConnection,
                        &u.step_id,
                        format!(
                            "Connection '{}' not found for agent '{}'{}",
                            conn_id, u.agent_id, hint
                        ),
                    )
                    .with_field("connection_id"),
                );
            }
        } else if !u.has_dynamic_connection
            && !u.is_ai_agent
            && agent_requires_connection(catalog, &u.agent_id)
        {
            issues.push(
                ValidationIssue::error(
                    IssueCategory::MissingConnection,
                    &u.step_id,
                    format!("Agent '{}' requires a connection (:connection)", u.agent_id),
                )
                .with_field("connection_id"),
            );
        }
    }
    issues
}

/// Whether `agent_id` requires a connection, per the runtime agent catalog
/// (`ComponentDispatcherService::catalog()`) — the same source of truth the
/// dynamic workflow validator and `GET /api/runtime/agents` use.
///
/// This used to consult the former host capability registry, which only lists agents with
/// compiled-in capability registrations. Every integration that now runs as
/// a WASM component (shopify, hubspot, stripe, slack, …) was absent from
/// that list, so this check silently passed steps with no connection
/// configured at all instead of flagging them.
fn agent_requires_connection(catalog: &AgentCatalog, agent_id: &str) -> bool {
    if agent_id.eq_ignore_ascii_case("http") {
        return false;
    }

    catalog
        .agent(agent_id)
        .is_some_and(|agent| agent.supports_connections)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a single-agent catalog for tests that need the connection
    /// guard to recognize an agent the way the WASM component dispatcher
    /// would — this stands in for a `runtara_agent_<id>.meta.json` sidecar.
    #[test]
    fn lisp_connection_validation_checks_static_ids_and_allows_dynamic_refs() {
        let src = r#"(ns demo.conn-check
  (:require [runtara.core :as wf]
            [stripe :as stripe]))

(def config
  {:name "Conn Check"
   :inputs {:dynConn {:type :connection :integration "stripe"}}})

(defn run [data]
  (let [a (stripe/charge {:amount 10} {:id "static-bad" :connection "missing-conn"})
        b (stripe/charge {:amount 20} {:id "dynamic-ok" :connection (:dynConn data)})]
    {:a a :b b}))"#;

        let wf = runtara_dsl::lisp_steps::parse_workflow(src).unwrap();
        let tenant = vec![ConnectionRef {
            id: "conn-stripe-1".to_string(),
            integration_id: Some("stripe".to_string()),
            title: "Prod Stripe".to_string(),
        }];
        let issues = validate_lisp_connections_with_candidates(&wf, &tenant, &AgentCatalog::new());
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].step_id, "static-bad");
        assert!(issues[0].message.contains("missing-conn"));
        assert!(issues[0].message.contains("conn-stripe-1"));

        // Verify workflow_source_checksum distinguishes Lisp source edits & JSON vs Lisp
        let meta = runtara_dsl::lisp_steps::summary::metadata_summary_json(&wf);
        let c_json = crate::api::repositories::workflows::workflow_source_checksum(&meta, None);
        let c_lisp1 =
            crate::api::repositories::workflows::workflow_source_checksum(&meta, Some(src));
        let c_lisp2 = crate::api::repositories::workflows::workflow_source_checksum(
            &meta,
            Some(&src.replace("10", "11")),
        );
        assert_ne!(c_json, c_lisp1);
        assert_ne!(c_lisp1, c_lisp2);
    }
}

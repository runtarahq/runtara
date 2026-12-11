//! The workflows a run may offer as tools: `control/list-workflows`.
//!
//! A run asks with a scope rule, written by its author:
//!
//! ```json
//! {"allow": {"spaces": ["<space id>"], "tags": ["<space id>"], "ids": ["<workflow id>"]},
//!  "deny":  {"spaces": [], "tags": [], "ids": []}}
//! ```
//!
//! A workflow is in scope when the allow part matches it and the deny part
//! does not: deny wins, and an empty allow matches nothing. `spaces` match a
//! workflow placed in the space or below it, or tagged with it or below it
//! (`SpaceTree::belongs`); `tags` match only a tag; `ids` match the
//! workflow's id. The answer is each workflow's name, description, current
//! version and schemas: what a model is offered a tool by.
//!
//! The rule is curation, not a boundary: a run holds its tenant's authority
//! (`docs/run-permissions.md`), and what it may start is not narrowed here.

use serde::Deserialize;
use serde_json::{Value, json};

use super::ExecutionEngine;
use crate::api::repositories::spaces::SpaceRepository;
use crate::api::services::spaces::{SpaceService, SpaceTree};

/// At most this many workflows are answered; the rest are counted.
pub(crate) const MAX_WORKFLOW_TOOLS: usize = 100;

/// One side of a scope rule.
#[derive(Debug, Default, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ScopePart {
    pub spaces: Vec<String>,
    pub tags: Vec<String>,
    pub ids: Vec<String>,
}

/// Which workflows a run may offer as tools.
#[derive(Debug, Default, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ToolScope {
    pub allow: ScopePart,
    pub deny: ScopePart,
}

impl ScopePart {
    fn matches(
        &self,
        tree: &SpaceTree,
        workflow_id: &str,
        space_id: &str,
        tags: &[String],
    ) -> bool {
        self.ids.iter().any(|id| id == workflow_id)
            || self
                .spaces
                .iter()
                .any(|space| tree.belongs(space_id, tags, space))
            || self
                .tags
                .iter()
                .any(|tag| tags.iter().any(|own| tree.within(own, tag)))
    }
}

impl ToolScope {
    pub(crate) fn admits(
        &self,
        tree: &SpaceTree,
        workflow_id: &str,
        space_id: &str,
        tags: &[String],
    ) -> bool {
        self.allow.matches(tree, workflow_id, space_id, tags)
            && !self.deny.matches(tree, workflow_id, space_id, tags)
    }
}

/// A list that could not be answered.
#[derive(Debug)]
pub(crate) enum WorkflowToolsError {
    /// The rule is not a scope rule.
    Invalid(String),
    /// The records could not be read.
    Unavailable(String),
}

impl ExecutionEngine {
    /// The tenant's workflows `scope` admits, with what a tool is offered by:
    /// `{workflows: [{workflowId, name, description, version, inputSchema,
    /// outputSchema}], total, truncated}`, by name.
    pub(crate) async fn workflow_tools(
        &self,
        tenant_id: &str,
        scope: Value,
    ) -> Result<Value, WorkflowToolsError> {
        let scope: ToolScope = serde_json::from_value(scope)
            .map_err(|error| WorkflowToolsError::Invalid(format!("not a scope rule: {error}")))?;
        let spaces = SpaceService::new(SpaceRepository::new(self.pool.clone()));
        let data = spaces
            .load_run_scope_data(tenant_id)
            .await
            .map_err(|error| WorkflowToolsError::Unavailable(format!("{error:?}")))?;

        let mut admitted: Vec<(&String, &String)> = data
            .workflows
            .values()
            .filter(|workflow| {
                scope.admits(
                    &data.tree,
                    &workflow.workflow_id,
                    &workflow.effective_space_id,
                    &workflow.tags,
                )
            })
            .map(|workflow| (&workflow.name, &workflow.workflow_id))
            .collect();
        admitted.sort();
        let total = admitted.len();

        let mut workflows = Vec::new();
        for (_, workflow_id) in admitted.into_iter().take(MAX_WORKFLOW_TOOLS) {
            let Some(workflow) = self
                .workflow_repo
                .get_by_id(tenant_id, workflow_id, None)
                .await
                .map_err(|error| WorkflowToolsError::Unavailable(error.to_string()))?
            else {
                continue;
            };
            workflows.push(json!({
                "workflowId": workflow.id,
                "name": workflow.name,
                "description": workflow.description,
                "version": workflow.current_version_number,
                "inputSchema": workflow.input_schema,
                "outputSchema": workflow.output_schema,
            }));
        }
        Ok(json!({
            "workflows": workflows,
            "total": total,
            "truncated": total > MAX_WORKFLOW_TOOLS,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_scope_rule_is_read_with_both_parts_optional_and_nothing_else() {
        let rule: ToolScope =
            serde_json::from_value(json!({"allow": {"tags": ["ai-tool"]}})).unwrap();
        assert_eq!(rule.allow.tags, ["ai-tool"]);
        assert_eq!(rule.deny, ScopePart::default());
        assert!(serde_json::from_value::<ToolScope>(json!({"allow": {"folders": ["x"]}})).is_err());
        assert!(serde_json::from_value::<ToolScope>(json!({"everything": true})).is_err());
    }

    use crate::api::repositories::spaces::{DimensionRow, SpaceRowRecord};

    fn space(id: &str, parent: Option<&str>, dimension: Option<&str>) -> SpaceRowRecord {
        SpaceRowRecord {
            id: id.into(),
            org_id: "acme".into(),
            name: id.into(),
            slug: if parent.is_none() {
                String::new()
            } else {
                id.into()
            },
            parent_id: parent.map(str::to_string),
            dimension_id: dimension.map(str::to_string),
            icon: None,
            created_at: chrono::Utc::now(),
        }
    }

    fn dimension(id: &str, position: i32) -> DimensionRow {
        DimensionRow {
            id: id.into(),
            org_id: "acme".into(),
            key: id.into(),
            name: id.into(),
            noun: id.into(),
            none_label: format!("No {id}"),
            position,
            created_at: chrono::Utc::now(),
        }
    }

    /// Teams `support` > `billing` and `ops` below `top`; a tag dimension
    /// `use` with `ai-tool` > `ai-read-only`.
    fn tree() -> SpaceTree {
        SpaceTree::from_records(
            &[
                space("top", None, None),
                space("support", Some("top"), Some("team")),
                space("billing", Some("support"), Some("team")),
                space("ops", Some("top"), Some("team")),
                space("ai-tool", Some("top"), Some("use")),
                space("ai-read-only", Some("ai-tool"), Some("use")),
            ],
            &[dimension("team", 0), dimension("use", 1)],
        )
        .unwrap()
    }

    fn rule(value: serde_json::Value) -> ToolScope {
        serde_json::from_value(value).unwrap()
    }

    fn tags(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    #[test]
    fn an_empty_rule_admits_nothing() {
        let tree = tree();
        assert!(!ToolScope::default().admits(&tree, "wf", "support", &tags(&["ai-tool"])));
    }

    #[test]
    fn a_space_admits_what_is_placed_or_tagged_in_it_or_below() {
        let tree = tree();
        let support = rule(json!({"allow": {"spaces": ["support"]}}));
        assert!(support.admits(&tree, "a", "support", &[]));
        assert!(support.admits(&tree, "b", "billing", &[]), "below it");
        assert!(!support.admits(&tree, "c", "ops", &[]));
        let tagged = rule(json!({"allow": {"spaces": ["ai-tool"]}}));
        assert!(tagged.admits(&tree, "d", "ops", &tags(&["ai-read-only"])));
    }

    #[test]
    fn a_tag_admits_only_what_is_tagged_with_it_or_below() {
        let tree = tree();
        let ai = rule(json!({"allow": {"tags": ["ai-tool"]}}));
        assert!(ai.admits(&tree, "a", "ops", &tags(&["ai-tool"])));
        assert!(ai.admits(&tree, "b", "support", &tags(&["ai-read-only"])));
        assert!(!ai.admits(&tree, "c", "support", &[]), "untagged");
    }

    #[test]
    fn deny_wins_over_allow() {
        let tree = tree();
        let scope = rule(json!({
            "allow": {"tags": ["ai-tool"]},
            "deny": {"ids": ["refund-over-limit"], "spaces": ["billing"]}
        }));
        assert!(scope.admits(&tree, "lookup", "support", &tags(&["ai-tool"])));
        assert!(!scope.admits(&tree, "refund-over-limit", "support", &tags(&["ai-tool"])));
        assert!(!scope.admits(&tree, "invoice", "billing", &tags(&["ai-tool"])));
    }

    #[test]
    fn ids_admit_exactly_those_workflows() {
        let tree = tree();
        let scope = rule(json!({"allow": {"ids": ["wf-1"]}}));
        assert!(scope.admits(&tree, "wf-1", "ops", &[]));
        assert!(!scope.admits(&tree, "wf-2", "ops", &[]));
    }
}

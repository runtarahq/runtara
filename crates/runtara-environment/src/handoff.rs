// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hand-offs: runs that a space's workflows started in another space.
//!
//! A run is a hand-off from a space when it has a parent run (`control:start`),
//! the parent's workflow is one of the space's, and the run's own workflow is
//! in a different space from its parent's. A run into a sub-space counts;
//! a run of a workflow in the parent's own space does not. Which workflows are
//! the space's, and which space each workflow is in, are the server's to say:
//! it passes them as a [`HandoffFilter`].
//!
//! The space rollup counts hand-offs and the run list lists them with this one
//! type: [`HandoffFilter::is_handoff`] decides each (parent workflow, child
//! workflow) pair the rollup counts, and [`HandoffFilter::push_sql`] is the
//! same test as SQL, for the list. The tests hold the two to one answer.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Which runs are hand-offs from one space.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoffFilter {
    /// The space's workflows: a hand-off's parent run is one of theirs.
    pub from_workflow_ids: Vec<String>,
    /// Every workflow's effective space, as `(workflow_id, space_id)`. A run
    /// whose workflow (or whose parent's) is not here is no hand-off: a
    /// workflow that no longer exists is in no space.
    pub workflow_spaces: Vec<(String, String)>,
}

impl HandoffFilter {
    /// Whether a run of `child_workflow_id` started by a run of
    /// `parent_workflow_id` is a hand-off.
    pub fn is_handoff(&self, parent_workflow_id: &str, child_workflow_id: &str) -> bool {
        self.matcher()
            .is_handoff(parent_workflow_id, child_workflow_id)
    }

    /// The test, prepared for many pairs.
    pub fn matcher(&self) -> HandoffMatcher<'_> {
        HandoffMatcher {
            from: self.from_workflow_ids.iter().map(String::as_str).collect(),
            space_of: self
                .workflow_spaces
                .iter()
                .map(|(workflow, space)| (workflow.as_str(), space.as_str()))
                .collect(),
        }
    }

    /// The same test over an instance list's row: `i` is the run, and
    /// `img` its image (whose name starts with `<workflow_id>:`).
    pub(crate) fn push_sql(&self, query: &mut sqlx::QueryBuilder<'_, sqlx::Postgres>) {
        let (workflows, spaces): (Vec<String>, Vec<String>) =
            self.workflow_spaces.iter().cloned().unzip();
        query
            .push(
                " AND i.parent_instance_id IS NOT NULL AND EXISTS (\
                 SELECT 1 FROM instances hp \
                 JOIN instance_images hpi ON hpi.instance_id = hp.instance_id \
                 JOIN images hpimg ON hpimg.image_id = hpi.image_id \
                 JOIN unnest(",
            )
            .push_bind(workflows.clone())
            .push("::text[], ")
            .push_bind(spaces.clone())
            .push(
                "::text[]) AS hps(workflow_id, space_id) \
                 ON hps.workflow_id = split_part(hpimg.name, ':', 1) \
                 JOIN unnest(",
            )
            .push_bind(workflows)
            .push("::text[], ")
            .push_bind(spaces)
            .push(
                "::text[]) AS hcs(workflow_id, space_id) \
                 ON hcs.workflow_id = split_part(img.name, ':', 1) \
                 WHERE hp.instance_id = i.parent_instance_id \
                 AND hp.tenant_id = i.tenant_id \
                 AND split_part(hpimg.name, ':', 1) = ANY(",
            )
            .push_bind(self.from_workflow_ids.clone())
            .push(") AND hps.space_id <> hcs.space_id)");
    }
}

/// [`HandoffFilter`]'s test with its sets built once.
pub struct HandoffMatcher<'a> {
    from: HashSet<&'a str>,
    space_of: HashMap<&'a str, &'a str>,
}

impl HandoffMatcher<'_> {
    /// Whether a run of `child_workflow_id` started by a run of
    /// `parent_workflow_id` is a hand-off.
    pub fn is_handoff(&self, parent_workflow_id: &str, child_workflow_id: &str) -> bool {
        if !self.from.contains(parent_workflow_id) {
            return false;
        }
        match (
            self.space_of.get(parent_workflow_id),
            self.space_of.get(child_workflow_id),
        ) {
            (Some(parent_space), Some(child_space)) => parent_space != child_space,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter() -> HandoffFilter {
        HandoffFilter {
            from_workflow_ids: vec!["sales_a".into(), "sales_b".into()],
            workflow_spaces: vec![
                ("sales_a".into(), "sales".into()),
                ("sales_b".into(), "sales".into()),
                ("sales_sub".into(), "sales/emea".into()),
                ("finance".into(), "finance".into()),
            ],
        }
    }

    #[test]
    fn a_run_in_another_space_is_a_handoff() {
        assert!(filter().is_handoff("sales_a", "finance"));
    }

    #[test]
    fn a_run_into_a_sub_space_is_a_handoff() {
        assert!(filter().is_handoff("sales_a", "sales_sub"));
    }

    #[test]
    fn a_run_in_the_parents_own_space_is_not() {
        assert!(!filter().is_handoff("sales_a", "sales_b"));
    }

    #[test]
    fn a_run_started_from_outside_the_space_is_not() {
        assert!(!filter().is_handoff("finance", "sales_a"));
    }

    #[test]
    fn a_run_of_a_workflow_in_no_space_is_not() {
        assert!(!filter().is_handoff("sales_a", "deleted"));
    }
}

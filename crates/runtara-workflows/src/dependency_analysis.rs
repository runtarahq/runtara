// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Dependency analysis utilities for workflow compilation.
//!
//! This module analyzes workflow definitions to determine what features,
//! operators, and code modules are required for compilation.

use std::collections::{HashMap, HashSet};

// ============================================================================
// EmbedWorkflow Dependency Analysis
// ============================================================================

/// Represents a workflow reference (ID + version).
///
/// Used for dependency tracking and circular dependency detection.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorkflowReference {
    /// The workflow's unique identifier.
    pub workflow_id: String,
    /// The workflow's version number.
    pub version: i32,
}

/// Resolves a version string ("latest", "current", or explicit number) to an
/// actual version number. The keywords are case-insensitive and surrounding
/// whitespace is ignored, as in `runtara_dsl::ChildVersion`.
pub fn resolve_version(
    version_str: &str,
    latest_version: i32,
    current_version: Option<i32>,
) -> Result<i32, String> {
    let trimmed = version_str.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "latest" => Ok(latest_version),
        "current" => current_version.ok_or_else(|| {
            "Cannot resolve 'current' version: workflow has no current_version set".to_string()
        }),
        _ => trimmed.parse::<i32>().map_err(|_| {
            format!(
                "Invalid version string '{}': must be 'latest', 'current', or a number",
                version_str
            )
        }),
    }
}

/// Represents the dependency graph for circular dependency detection
pub struct DependencyGraph {
    /// Map of (workflow_id, version) -> list of child (workflow_id, version) tuples
    edges: HashMap<WorkflowReference, Vec<WorkflowReference>>,
}

impl DependencyGraph {
    /// Create a new empty dependency graph.
    pub fn new() -> Self {
        Self {
            edges: HashMap::new(),
        }
    }

    /// Add a dependency edge from parent to child
    pub fn add_edge(&mut self, parent: WorkflowReference, child: WorkflowReference) {
        self.edges.entry(parent).or_default().push(child);
    }

    /// Detect circular dependencies using depth-first search
    /// Returns Ok(()) if no cycles, or Err with the cycle path if a cycle is detected
    pub fn detect_cycles(&self, start: &WorkflowReference) -> Result<(), Vec<WorkflowReference>> {
        let mut visited = HashSet::new();
        let mut path = Vec::new();

        self.dfs(start, &mut visited, &mut path)
    }

    /// Depth-first search helper for cycle detection
    fn dfs(
        &self,
        node: &WorkflowReference,
        visited: &mut HashSet<WorkflowReference>,
        path: &mut Vec<WorkflowReference>,
    ) -> Result<(), Vec<WorkflowReference>> {
        // Check if this node is already in the current path (cycle detected)
        if path.contains(node) {
            // Build the cycle path from where it starts repeating
            let mut cycle = Vec::new();
            let mut found_start = false;
            for n in path.iter() {
                if n == node {
                    found_start = true;
                }
                if found_start {
                    cycle.push(n.clone());
                }
            }
            cycle.push(node.clone()); // Add the node again to show the cycle
            return Err(cycle);
        }

        // If we've already fully explored this node, skip it
        if visited.contains(node) {
            return Ok(());
        }

        // Add to current path
        path.push(node.clone());

        // Visit all children
        if let Some(children) = self.edges.get(node) {
            for child in children {
                self.dfs(child, visited, path)?;
            }
        }

        // Remove from current path and mark as fully explored
        path.pop();
        visited.insert(node.clone());

        Ok(())
    }

    /// Format a cycle path as a human-readable error message
    pub fn format_cycle_error(cycle: &[WorkflowReference]) -> String {
        let mut msg = String::from("Circular dependency detected:\n\nCycle path:\n");
        for (i, node) in cycle.iter().enumerate() {
            if i > 0 {
                msg.push_str("  → ");
            } else {
                msg.push_str("  ");
            }
            msg.push_str(&format!("{} (v{})", node.workflow_id, node.version));
            if i == cycle.len() - 1 {
                msg.push_str("  ← Cycle!");
            }
            msg.push('\n');
        }
        msg.push_str("\nTo fix: Remove the EmbedWorkflow step that creates this cycle.\n");
        msg
    }
}

impl Default for DependencyGraph {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_version_ignores_keyword_case_and_whitespace() {
        assert_eq!(resolve_version("LATEST", 5, Some(3)).unwrap(), 5);
        assert_eq!(resolve_version(" Current ", 5, Some(3)).unwrap(), 3);
        assert_eq!(resolve_version(" 4 ", 5, Some(3)).unwrap(), 4);
    }

    #[test]
    fn test_resolve_version_latest() {
        assert_eq!(resolve_version("latest", 5, Some(3)).unwrap(), 5);
    }

    #[test]
    fn test_resolve_version_current() {
        assert_eq!(resolve_version("current", 5, Some(3)).unwrap(), 3);
    }

    #[test]
    fn test_resolve_version_current_missing() {
        let result = resolve_version("current", 5, None);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .contains("workflow has no current_version set")
        );
    }

    #[test]
    fn test_resolve_version_explicit() {
        assert_eq!(resolve_version("42", 5, Some(3)).unwrap(), 42);
    }

    #[test]
    fn test_resolve_version_invalid() {
        let result = resolve_version("invalid", 5, Some(3));
        assert!(result.is_err());
    }

    #[test]
    fn test_no_cycles() {
        // A → B → C (linear, no cycle)
        let mut graph = DependencyGraph::new();
        let a = WorkflowReference {
            workflow_id: "a".to_string(),
            version: 1,
        };
        let b = WorkflowReference {
            workflow_id: "b".to_string(),
            version: 1,
        };
        let c = WorkflowReference {
            workflow_id: "c".to_string(),
            version: 1,
        };

        graph.add_edge(a.clone(), b.clone());
        graph.add_edge(b.clone(), c.clone());

        assert!(graph.detect_cycles(&a).is_ok());
    }

    #[test]
    fn test_simple_cycle() {
        // A → B → A (cycle)
        let mut graph = DependencyGraph::new();
        let a = WorkflowReference {
            workflow_id: "a".to_string(),
            version: 1,
        };
        let b = WorkflowReference {
            workflow_id: "b".to_string(),
            version: 1,
        };

        graph.add_edge(a.clone(), b.clone());
        graph.add_edge(b.clone(), a.clone());

        let result = graph.detect_cycles(&a);
        assert!(result.is_err());
        let cycle = result.unwrap_err();
        assert_eq!(cycle.len(), 3); // A → B → A
    }

    #[test]
    fn test_self_reference() {
        // A → A (self-reference)
        let mut graph = DependencyGraph::new();
        let a = WorkflowReference {
            workflow_id: "a".to_string(),
            version: 1,
        };

        graph.add_edge(a.clone(), a.clone());

        let result = graph.detect_cycles(&a);
        assert!(result.is_err());
    }

    #[test]
    fn test_diamond_no_cycle() {
        //     A
        //    / \
        //   B   C
        //    \ /
        //     D
        let mut graph = DependencyGraph::new();
        let a = WorkflowReference {
            workflow_id: "a".to_string(),
            version: 1,
        };
        let b = WorkflowReference {
            workflow_id: "b".to_string(),
            version: 1,
        };
        let c = WorkflowReference {
            workflow_id: "c".to_string(),
            version: 1,
        };
        let d = WorkflowReference {
            workflow_id: "d".to_string(),
            version: 1,
        };

        graph.add_edge(a.clone(), b.clone());
        graph.add_edge(a.clone(), c.clone());
        graph.add_edge(b.clone(), d.clone());
        graph.add_edge(c.clone(), d.clone());

        assert!(graph.detect_cycles(&a).is_ok());
    }

    #[test]
    fn test_different_versions_no_cycle() {
        // A(v1) → B(v2), B(v3) → A(v1) is NOT a cycle (different versions)
        let mut graph = DependencyGraph::new();
        let a_v1 = WorkflowReference {
            workflow_id: "a".to_string(),
            version: 1,
        };
        let b_v2 = WorkflowReference {
            workflow_id: "b".to_string(),
            version: 2,
        };
        let b_v3 = WorkflowReference {
            workflow_id: "b".to_string(),
            version: 3,
        };

        graph.add_edge(a_v1.clone(), b_v2.clone());
        graph.add_edge(b_v3.clone(), a_v1.clone());

        // Starting from a_v1 should not find a cycle (b_v3 is not in the graph)
        assert!(graph.detect_cycles(&a_v1).is_ok());
    }

    #[test]
    fn test_resolve_version_latest_zero() {
        assert_eq!(resolve_version("latest", 0, Some(3)).unwrap(), 0);
    }

    #[test]
    fn test_resolve_version_numeric_zero() {
        assert_eq!(resolve_version("0", 5, Some(3)).unwrap(), 0);
    }
}

// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Static child-workflow metadata for direct workflow artifacts.
//!
//! `EmbedWorkflow` steps inline a child graph *into* the parent component rather
//! than linking it at runtime, so the set of preloaded children must match what
//! the graph references at compile time. This cross-checks that closure — every
//! embedded step has a child whose id/version agree, no duplicates — and rebuilds
//! each child's manifest to record its checksum and feature summary into the
//! artifact sidecar (provenance + cache invalidation). A mismatch fails fast here
//! instead of surfacing later as an obscure `wac compose` error.

use crate::workflow_features::WorkflowFeatureSummary;

/// One preloaded child workflow captured in direct artifact metadata.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DirectChildWorkflowDependencyMetadata {
    /// `EmbedWorkflow` step id that references this child.
    pub step_id: String,
    /// Referenced child workflow id.
    pub workflow_id: String,
    /// Version requested by the parent DSL, such as `latest` or `2`.
    pub version_requested: String,
    /// Version resolved by the caller before compilation.
    pub version_resolved: i32,
    /// SHA-256 checksum of the child's direct manifest.
    pub manifest_checksum: String,
    /// Direct-emitter feature summary for the child graph.
    pub feature_summary: WorkflowFeatureSummary,
}

#[cfg(test)]
mod tests {}

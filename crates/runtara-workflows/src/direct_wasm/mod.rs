// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The artifact of a compiled workflow.
//!
//! The Runtara Lisp compiler makes a workflow's core module
//! ([`crate::lisp_component`]). `compile` encodes it as the workflow's logic
//! component, composes it (via `wac`) with the prebuilt shared and per-agent
//! components into the final `workflow.wasm`, and writes the artifact's
//! metadata. `component` supplies the composition document and the names of
//! the components; `child_workflows` and `error` are supporting concerns.

mod child_workflows;
pub mod compile;
pub mod component;
mod error;

pub use child_workflows::{
    DirectLispChildWorkflowInput, default_lisp_variables, resolve_lisp_child_workflows,
};
pub use compile::{
    AGENT_IMPORT_ALLOWLIST, AgentImportKind, DIRECT_WORKFLOW_ARTIFACT_METADATA_FILENAME,
    DIRECT_WORKFLOW_ARTIFACT_METADATA_VERSION, DRY_RUN_MOCK_WASM, DirectArtifactFileMetadata,
    DirectArtifactMetadata, DirectChildWorkflowDependencyMetadata,
    DirectComponentDependencyMetadata, DirectComponentSidecarMetadata, DryRunCompile,
    WorkflowAgentSafetyReport, WorkflowAgentSafetyViolation, bundled_trusted_pin,
    check_agent_component_imports, set_composition_validated, staged_dependency_is_stale,
    trusted_artifact_pins,
};
pub use compile::{
    ComposedLispComponent, LISP_DESCRIPTION_SECTION, LispComponentInput, compose_lisp_component,
    encode_lisp_logic,
};
pub use component::{
    DIRECT_SHARED_COMPONENT_REQUIREMENTS, DirectAgentComponentRequirement,
    DirectSharedComponentRequirement, RUNTARA_API_COMPONENT_REQUIREMENT,
    WORKFLOW_API_ADAPTER_REQUIREMENTS,
};
pub use error::DirectCompileError;

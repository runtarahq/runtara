// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Workflow compilation entry point.
//!
//! Every workflow is compiled by the direct WebAssembly emitter: it byte-emits
//! a workflow-logic core module, lifts it into a Component, and composes it
//! in-process with the prebuilt shared + per-agent components into a single
//! self-contained `workflow.wasm`. The emitter lives in
//! [`direct_wasm`](crate::direct_wasm); this module owns the public compilation
//! types and the [`compile_workflow_direct`] entry point.
//!
//! Cache invalidation: image metadata stores the **major** version of this
//! crate ([`TEMPLATE_MAJOR_VERSION`]). The server-side cache check requires
//! both `sourceChecksum` and `templateMajor` to match before reusing an
//! existing image. Bumping the major version (e.g. 5 → 6) invalidates every
//! workflow on its next deploy; minor / patch bumps don't recompile.

use std::io;
use std::path::PathBuf;

use runtara_dsl::ExecutionGraph;
use serde_json::Value;

use crate::direct_wasm::DirectCompileError;

pub use crate::direct_wasm::compile::direct_lowering_tag;

/// Major version of the workflow compiler. Stored in image metadata as
/// `templateMajor` so the cache miss-fires when the major bumps. Patch and
/// minor versions don't invalidate — they're assumed source-compatible.
pub const TEMPLATE_MAJOR_VERSION: &str = env!("CARGO_PKG_VERSION_MAJOR");

// ============================================================================
// Compilation input/output types
// ============================================================================

/// Dependency information for a child workflow.
///
/// When a workflow contains `EmbedWorkflow` steps, each one creates a
/// dependency on a child workflow.
#[derive(Debug, Clone)]
pub struct ChildDependency {
    /// The step ID in the parent workflow that starts this child.
    pub step_id: String,
    /// The workflow ID of the child workflow.
    pub child_workflow_id: String,
    /// The version requested (e.g., "latest", "current", or explicit number).
    pub child_version_requested: String,
    /// The resolved version number that will actually be used.
    pub child_version_resolved: i32,
}

/// Input for a child workflow (pre-loaded by caller).
///
/// This crate has no database dependencies, so child workflows must be loaded
/// by the caller and passed to compilation functions.
#[derive(Debug, Clone)]
pub struct ChildWorkflowInput {
    /// The step ID in the parent workflow that references this child.
    pub step_id: String,
    /// The workflow ID of the child workflow.
    pub workflow_id: String,
    /// The version requested (e.g., "latest", "current", or explicit number).
    pub version_requested: String,
    /// The resolved version number.
    pub version_resolved: i32,
    /// The child's execution graph.
    pub execution_graph: ExecutionGraph,
}

/// Sync progress callback invoked from inside `compile_workflow_direct`
/// at coarse stage boundaries ("emitting", "composing") as the direct
/// emitter byte-emits the workflow-logic component and composes the final
/// `workflow.wasm`. Called on the blocking thread that runs the build, so
/// implementations should be cheap (a channel send is ideal — drain it on
/// the async side).
///
/// Wrapped in `Option` so callers that don't care about progress can leave
/// it `None` with no overhead.
pub type ProgressCallback = std::sync::Arc<dyn Fn(&str, &str) + Send + Sync>;

/// Explicit options for compiling through the direct WebAssembly emitter.
#[derive(Debug, Clone)]
pub struct DirectWorkflowCompileOptions {
    /// Directory where the direct build directory should be created.
    pub output_dir: PathBuf,
    /// Directory containing prebuilt workflow stdlib/runtime and agent
    /// components used for static composition.
    pub components_dir: PathBuf,
    /// Additional agent-component search dirs (after `components_dir`) — the
    /// server passes the tenant's workflow-agent staging dir here so parents
    /// can compose published workflow-agents.
    pub extra_component_dirs: Vec<PathBuf>,
    /// Optional checksum of the original workflow DSL source.
    pub source_checksum: Option<String>,
    /// How the workflow reaches the stdlib: the mode its runner runs
    /// artifacts in. `None` compiles in the process's
    /// ([`crate::direct_wasm::DirectStdlibMode::current`]).
    pub stdlib: Option<crate::direct_wasm::DirectStdlibMode>,
}

/// Compiler path used to produce a workflow artifact.
///
/// Only the direct WebAssembly emitter remains; the variant is retained so the
/// stored `compilerMode` metadata and cache-keying stay explicit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowCompilerMode {
    /// Direct WebAssembly emitter plus static WAC composition.
    DirectWasm,
}

impl WorkflowCompilerMode {
    /// Stable metadata value for registration and diagnostics.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DirectWasm => "direct-wasm",
        }
    }
}

/// Result of workflow artifact compilation.
#[derive(Debug)]
pub struct NativeCompilationResult {
    /// Path to the compiled binary (`workflow.wasm`).
    pub binary_path: std::path::PathBuf,
    /// Size of the binary in bytes.
    pub binary_size: usize,
    /// SHA-256 checksum of the binary.
    pub binary_checksum: String,
    /// Path to the per-workflow build directory.
    pub build_dir: std::path::PathBuf,
    /// Size of the emitted artifact files in bytes — sums
    /// `workflow-logic.wasm`, `manifest.json`, `support-report.json`, the
    /// artifact metadata file, `wit/world.wit`, and `workflow.wac`. Excludes
    /// the staged WIT deps and shared agent components (shared across
    /// workflows). Lets the frontend show how large the emitted output is
    /// for a given workflow.
    pub package_size: usize,
    /// Child workflow dependencies.
    pub child_dependencies: Vec<ChildDependency>,
    /// Default variable values from the workflow definition.
    /// Callers should include these in image metadata so the environment
    /// can enrich stored input with defaults at instance start time.
    pub default_variables: Value,
    /// Compiler path that produced the artifact.
    pub compiler_mode: WorkflowCompilerMode,
    /// Approved trusted built-in versions the artifact pins (its top-level
    /// `runtara:trusted-artifacts/*` imports), sorted. Readiness requires every
    /// one to be installed, so a trusted-agent upgrade recompiles the workflow.
    pub trusted_pins: Vec<String>,
}

pub(crate) fn direct_compile_error_to_io(err: DirectCompileError) -> io::Error {
    match err {
        DirectCompileError::Manifest(err) => io::Error::new(io::ErrorKind::InvalidData, err),
        DirectCompileError::Serialize(err) => io::Error::new(io::ErrorKind::InvalidData, err),
        DirectCompileError::Unsupported { report } => io::Error::new(
            io::ErrorKind::Unsupported,
            DirectCompileError::Unsupported { report }.to_string(),
        ),
        err @ DirectCompileError::InvalidRetryBudget { .. } => {
            io::Error::new(io::ErrorKind::InvalidInput, err)
        }
        DirectCompileError::Io(err) => err,
        DirectCompileError::Component(err) => io::Error::other(err),
        // Kept typed: the server downcasts it to record the stale pins.
        err @ DirectCompileError::StaleTrustedDependency { .. } => io::Error::other(err),
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_major_version_matches_cargo() {
        // sanity: should be a single decimal number, no dots
        assert!(
            TEMPLATE_MAJOR_VERSION.chars().all(|c| c.is_ascii_digit()),
            "TEMPLATE_MAJOR_VERSION should be just digits, got `{TEMPLATE_MAJOR_VERSION}`"
        );
    }

    #[test]
    fn workflow_compiler_mode_metadata_values_are_stable() {
        assert_eq!(WorkflowCompilerMode::DirectWasm.as_str(), "direct-wasm");
    }
}

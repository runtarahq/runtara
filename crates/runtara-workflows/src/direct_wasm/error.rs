// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared error type for direct workflow compilation.
//!
//! One `DirectCompileError` enum threaded through every stage, with `From` impls
//! so the multi-stage flow can use `?` freely. `Component(String)` is
//! intentionally loose because the wrapped `wit-component`/`wac` errors share no
//! common Rust type to preserve.

use std::fmt;

/// Errors returned when a workflow's artifact is made.
#[derive(Debug)]
pub enum DirectCompileError {
    /// Artifact metadata serialization failed.
    Serialize(serde_json::Error),
    /// Filesystem write or metadata read failed.
    Io(std::io::Error),
    /// Component-model artifact emission failed.
    Component(String),
    /// A published workflow-agent was composed against a trusted built-in
    /// version that is not in the installed bundle, so a parent composed from
    /// it would pin a version no host runs. Typed so the server can record
    /// `pins` with the failure and retry it once the workflow-agent is
    /// republished.
    StaleTrustedDependency {
        /// The workflow-agent to republish.
        dependency: String,
        /// Canonical id of the trusted or control built-in it pins.
        agent: String,
        /// The stale `runtara:trusted-artifacts/*` or
        /// `runtara:builtin-artifacts/*` pins it carries.
        pins: Vec<String>,
        /// The staged artifact the parent was composed from. The server
        /// re-reads it before recording the failure, so a republish during
        /// the compile is retried rather than recorded.
        wasm_path: std::path::PathBuf,
    },
}

impl fmt::Display for DirectCompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DirectCompileError::Serialize(err) => {
                write!(
                    f,
                    "failed to serialize direct workflow artifact metadata: {err}"
                )
            }
            DirectCompileError::Io(err) => {
                write!(f, "direct workflow artifact write failed: {err}")
            }
            DirectCompileError::Component(err) => {
                write!(f, "direct workflow component emission failed: {err}")
            }
            DirectCompileError::StaleTrustedDependency {
                dependency, agent, ..
            } => write!(
                f,
                "published workflow-agent `{dependency}` was built against a version of \
                 built-in `{agent}` that is not in the installed component bundle; republish it \
                 (POST /workflows/<id>/publish-agent), after which workflows that use it \
                 recompile on their next launch"
            ),
        }
    }
}

impl std::error::Error for DirectCompileError {}

impl From<serde_json::Error> for DirectCompileError {
    fn from(value: serde_json::Error) -> Self {
        Self::Serialize(value)
    }
}

impl From<std::io::Error> for DirectCompileError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

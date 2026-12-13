// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared runtime, error, concurrency, and canvas primitives used across
//! Runtara workflows (DSL 4.0 Lisp and legacy DSL 3.9).

use serde::{Deserialize, Serialize};

/// What a start does when its run label is held by another run of the same
/// workflow, which it is from that run's start until it ends.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum LabelConcurrency {
    /// Start regardless: runs with the same label may overlap.
    #[default]
    Allow,
    /// Wait, in the order started, until no earlier run holds the label.
    Queue,
    /// Refuse the start while another run holds the label. Of several
    /// starts at the same moment, one wins: the first to reach the engine,
    /// not necessarily the first sent. Use [`Self::Queue`] when order matters.
    Refuse,
    /// Refuse it too once a run with the label has completed: each label
    /// completes once. A failed or cancelled run does not use it up.
    Once,
}

impl LabelConcurrency {
    /// The setting's spelling, as the definition writes it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Queue => "queue",
            Self::Refuse => "refuse",
            Self::Once => "once",
        }
    }

    /// The setting spelled `text`, if it is one.
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "allow" => Self::Allow,
            "queue" => Self::Queue,
            "refuse" => Self::Refuse,
            "once" => Self::Once,
            _ => return None,
        })
    }
}

/// What a run of an older version does when the workflow's runs are moved
/// onto a newer one and a step the newer version adds needs a decision
/// (`:on-upgrade`): a step with side effects the run never made.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum OnUpgrade {
    /// Record the step as skipped where nothing reads its value and it
    /// writes no state; any other run stays on its version.
    Skip,
    /// Run the step when the run is moved, which wakes it at once.
    Run,
    /// The workflow's runs are not moved: each stays on its version.
    Pin,
}

impl OnUpgrade {
    /// The setting's spelling, as the definition writes it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Skip => "skip",
            Self::Run => "run",
            Self::Pin => "pin",
        }
    }

    /// The setting spelled `text`, if it is one.
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "skip" => Self::Skip,
            "run" => Self::Run,
            "pin" => Self::Pin,
            _ => return None,
        })
    }
}

/// Error category for retry behavior.
///
/// Orthogonal to `ErrorSeverity`:
/// - `category`: `transient` (retryable) vs `permanent` (don't retry)
/// - `severity`: `error` for technical, `warning` for expected business outcomes
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum ErrorCategory {
    /// Transient error - retry is likely to succeed (network, timeout, rate limit)
    Transient,
    /// Permanent error - don't retry (validation, not found, authorization, business rules)
    #[default]
    Permanent,
}

/// Error severity for logging and alerting.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum ErrorSeverity {
    /// Informational - expected errors
    Info,
    /// Warning - degraded but functional
    Warning,
    /// Error - operation failed (default)
    #[default]
    Error,
    /// Critical - system-level failure
    Critical,
}

/// When a WaitForInstances step settles.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum WaitForInstancesMode {
    /// Every run has finished.
    #[default]
    All,
    /// The first run has finished.
    Any,
}

impl WaitForInstancesMode {
    /// The mode's spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Any => "any",
        }
    }
}

/// Information about a terminal error that a workflow can emit.
/// Terminal errors terminate the workflow and bubble up to the parent.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TerminalErrorInfo {
    /// The step ID where this error is emitted.
    pub step_id: String,
    /// Human-readable step name (if provided).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_name: Option<String>,
    /// Machine-readable error code (e.g., "CREDIT_LIMIT_EXCEEDED").
    pub code: String,
    /// Human-readable error message template.
    pub message: String,
    /// Error category: "transient" or "permanent".
    pub category: String,
    /// Error severity: "info", "warning", "error", "critical".
    pub severity: String,
    /// Whether this error comes from a nested subgraph (Split, While).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub from_subgraph: bool,
}

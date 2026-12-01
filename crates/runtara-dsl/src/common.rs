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

/// Visual annotation for workflow editor UI.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct Note {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<Position>,

    /// Sizing metadata (width/height) written by the workflow editor UI.
    /// Not used in compilation or execution.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<NoteMetadata>,
}

/// Sizing and placement metadata for a note, managed by the workflow editor UI.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct NoteMetadata {
    /// Note width in pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,

    /// Note height in pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<f64>,

    /// Step the note is attached to. When set, the note's `position` is an
    /// offset from that step's laid-out position, so the note follows the step
    /// as the editor re-lays out the graph. Unset means `position` is absolute.
    #[serde(
        rename = "anchorStepId",
        alias = "anchor_step_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub anchor_step_id: Option<String>,
}

/// Position coordinates for UI elements.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct Position {
    pub x: f64,
    pub y: f64,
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

// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Source spans and structured diagnostics for the Lisp-subset DSL PoC.

use std::sync::atomic::{AtomicU32, Ordering};

use serde::{Deserialize, Serialize};

static NEXT_NODE_ID: AtomicU32 = AtomicU32::new(1);

/// The identity of an AST node within one process: drawn from a process-wide counter when the
/// node is made, so it is neither derived from the node's structure nor the same from one run
/// to the next. Nothing persists it, and no durability key is made from it (step IDs come from
/// names and source spans).
///
/// A clone keeps it, so a map keyed by it ([`crate::node_ids::NodeIdMap`]) stays valid across
/// clones of a workflow. A construct the parser writes into the tree more than once (the
/// function of `merge-with`, one copy per map) keeps one identity in each copy, as it keeps
/// one source span: its copies are one construct.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct NodeId(pub u32);

impl NodeId {
    pub fn fresh() -> Self {
        Self(NEXT_NODE_ID.fetch_add(1, Ordering::Relaxed))
    }
}

/// Byte-offset and 1-based line/column span in a Lisp source string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub col: usize,
}

impl Span {
    pub const fn new(start: usize, end: usize, line: usize, col: usize) -> Self {
        Self {
            start,
            end,
            line,
            col,
        }
    }

    /// Merge two spans from `self.start` to `other.end`.
    pub const fn merge(self, other: Span) -> Self {
        Self {
            start: self.start,
            end: other.end,
            line: self.line,
            col: self.col,
        }
    }
}

/// An AST or syntax node paired with its source span and its [`NodeId`].
#[derive(Debug, Clone)]
pub struct Spanned<T> {
    pub node: T,
    pub span: Span,
    pub id: NodeId,
}

impl<T: PartialEq> PartialEq for Spanned<T> {
    fn eq(&self, other: &Self) -> bool {
        self.node == other.node && self.span == other.span
    }
}

impl<T: Eq> Eq for Spanned<T> {}

impl<T> Spanned<T> {
    pub fn new(node: T, span: Span) -> Self {
        Self {
            node,
            span,
            id: NodeId::fresh(),
        }
    }

    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Spanned<U> {
        Spanned {
            node: f(self.node),
            span: self.span,
            id: self.id,
        }
    }
}

/// Full byte-offset and 1-based start/end line/column span for UI & editor projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SourceSpanView {
    pub start: usize,
    pub end: usize,
    pub start_line: usize,
    pub start_col: usize,
    pub end_line: usize,
    pub end_col: usize,
}

impl SourceSpanView {
    /// Fallback conversion when source text is unavailable (sets end line/col equal to start).
    pub const fn from_span_fallback(span: Span) -> Self {
        Self {
            start: span.start,
            end: span.end,
            start_line: span.line,
            start_col: span.col,
            end_line: span.line,
            end_col: span.col,
        }
    }
}

/// Precomputed byte-offset -> 1-based `(line, col)` index matching the Lisp lexer's UTF-8 char column rules.
pub struct LineIndex<'a> {
    src: &'a str,
    line_starts: Vec<usize>,
}

impl<'a> LineIndex<'a> {
    pub fn new(src: &'a str) -> Self {
        let mut line_starts = vec![0];
        for (idx, b) in src.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(idx + 1);
            }
        }
        Self { src, line_starts }
    }

    pub fn line_col(&self, byte_offset: usize) -> (usize, usize) {
        let mut off = byte_offset.min(self.src.len());
        while off > 0 && !self.src.is_char_boundary(off) {
            off -= 1;
        }
        let line_idx = self
            .line_starts
            .partition_point(|&s| s <= off)
            .saturating_sub(1);
        let line_start = self.line_starts[line_idx];
        let col = self.src[line_start..off].chars().count() + 1;
        (line_idx + 1, col)
    }

    pub fn span_view(&self, span: Span) -> SourceSpanView {
        if span.start == 0 && span.end == 0 && span.line == 0 && span.col == 0 {
            return SourceSpanView::default();
        }
        let (start_line, start_col) = if span.line > 0 && span.col > 0 {
            (span.line, span.col)
        } else {
            self.line_col(span.start)
        };
        let (end_line, end_col) = self.line_col(span.end);
        SourceSpanView {
            start: span.start,
            end: span.end,
            start_line,
            start_col,
            end_line,
            end_col,
        }
    }
}

/// Severity of a parse or validation diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum DiagnosticSeverity {
    Error,
    Warning,
}

/// Another place a diagnostic is about, beside its own span: the first of two steps with one
/// id, say.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Related {
    pub span: Span,
    /// The id of the construct there, as a canvas has it, where it is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    /// What the place is to the diagnostic, such as `first-definition`.
    pub role: String,
}

/// The kind of edit that would mend what a diagnostic reports. It names the edit and no
/// more: what to put where is the diagnostic's `params` and spans.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum FixKind {
    /// Give the step another id: a name of its own, or an `:id`.
    RenameStep,
    /// Declare the variable in the workflow's `:variables`.
    DeclareVariable,
    /// Give the call the input it requires.
    AddInput,
    /// Close the form left open, with the delimiter in `params.close`.
    CloseForm,
    /// Remove the delimiter that closes nothing.
    RemoveDelimiter,
    /// Give the map's last key a value, or remove the key.
    CompleteMap,
    /// Move a misplaced step option key from an effect's input map into `^{...}` metadata.
    MoveToMetadata,
    /// Replace a misspelled name or key with `params.didYouMean[0]`.
    RenameReference,
}

/// A span-annotated error or warning emitted by the lexer, parser, or validator.
///
/// `message` is a sentence for a reader. What a program needs to say it its own way is
/// beside it: the stable `code`, the values the message names (`params`), the other places
/// it is about (`related`), and the kind of edit that would mend it (`fix`). Each of the
/// three is left out of the JSON when it is empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Diagnostic {
    pub code: String,
    pub severity: DiagnosticSeverity,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    pub span: Span,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<Related>,
    /// The values the message names, by name: what [`DIAGNOSTIC_PARAMS`] lists for the code.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    #[cfg_attr(feature = "utoipa", schema(value_type = Object))]
    pub params: serde_json::Map<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<FixKind>,
}

/// The params each code's diagnostics carry, by code. A code not listed carries none.
pub const DIAGNOSTIC_PARAMS: &[(&str, &[&str])] = &[
    // The reader: a form left open, a delimiter that closes nothing, a map with no value for
    // its last key.
    ("L005", &["open", "close", "found"]),
    ("L006", &["key"]),
    // Validation.
    ("E020", &["namespace", "didYouMean"]),
    ("E021", &["namespace", "member", "didYouMean"]),
    ("E022", &["effect", "input"]),
    ("E023", &["effect", "takes", "given"]),
    ("E024", &["effect"]),
    ("E025", &["effect", "input"]),
    ("E026", &["effect", "input", "didYouMean"]),
    ("E027", &["effect", "option"]),
    (
        "E028",
        &["effect", "input", "expected", "found", "didYouMean"],
    ),
    ("E029", &["field", "path", "didYouMean"]),
    ("E030", &["field", "reason", "expected", "found"]),
    ("E031", &["field", "targetType", "didYouMean"]),
    ("E032", &["effect", "input", "binding"]),
    ("E033", &["value", "allowed", "didYouMean"]),
    ("E034", &["op", "expected", "found"]),
    (
        "E035",
        &["op", "left", "right", "reason", "allowed", "didYouMean"],
    ),
    ("E137", &["variable"]),
    ("E147", &["what", "value"]),
    ("E150", &["variable", "type"]),
    ("E152", &["id"]),
    ("E153", &["id", "reason"]),
    ("L030", &["field", "what"]),
    ("L031", &["name", "field", "on", "didYouMean"]),
    ("L033", &["branch"]),
    ("L042", &["field", "what"]),
    ("L043", &["variable", "didYouMean"]),
    // Output & Event-Horizon / snapshot warnings.
    ("W083", &["field", "reason", "didYouMean"]),
    ("W084", &[]),
    ("W088", &["branch", "reason"]),
    // Event-Horizon & snapshot advisory lints.
    ("W099", &["future"]),
    ("W101", &["binding", "op"]),
    ("W102", &["stepId", "binding"]),
    ("W103", &["binding", "fields", "siteCount"]),
    ("W104", &["form", "effects"]),
    ("W105", &["branch", "reason"]),
    ("W106", &["limit", "maxWaveTickets"]),
    ("W107", &["binding"]),
    ("W108", &["stepId", "depth", "bufferCount"]),
    ("W109", &["pc", "liveSlots", "threshold"]),
];

impl Diagnostic {
    pub fn error(code: impl Into<String>, message: impl Into<String>, span: Span) -> Self {
        Self {
            code: code.into(),
            severity: DiagnosticSeverity::Error,
            message: message.into(),
            hint: None,
            span,
            node_id: None,
            related: Vec::new(),
            params: serde_json::Map::new(),
            fix: None,
        }
    }

    pub fn warning(code: impl Into<String>, message: impl Into<String>, span: Span) -> Self {
        Self {
            code: code.into(),
            severity: DiagnosticSeverity::Warning,
            message: message.into(),
            hint: None,
            span,
            node_id: None,
            related: Vec::new(),
            params: serde_json::Map::new(),
            fix: None,
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn with_node_id(mut self, node_id: impl Into<String>) -> Self {
        self.node_id = Some(node_id.into());
        self
    }

    /// Another place the diagnostic is about, with what it is to it.
    pub fn with_related(
        mut self,
        span: Span,
        node_id: Option<String>,
        role: impl Into<String>,
    ) -> Self {
        self.related.push(Related {
            span,
            node_id,
            role: role.into(),
        });
        self
    }

    /// A value the message names.
    pub fn with_param(mut self, name: &str, value: impl Into<serde_json::Value>) -> Self {
        self.params.insert(name.to_string(), value.into());
        self
    }

    pub fn with_fix(mut self, fix: FixKind) -> Self {
        self.fix = Some(fix);
        self
    }
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "[{}] {}:{}: {}",
            self.code, self.span.line, self.span.col, self.message
        )?;
        if let Some(hint) = &self.hint {
            write!(f, " (hint: {hint})")?;
        }
        Ok(())
    }
}

impl std::error::Error for Diagnostic {}

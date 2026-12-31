// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runtara Lisp analysis: the formatter, comments as notes, and the minimal
//! rewrite of a source after an edit.
//!
//! [`parse_workflow`] here is the parse an editor wants: it attaches the
//! source's comments to the tree as notes, which needs the formatter.
//! `runtara_lisp::parse_workflow` leaves them out.

#![allow(clippy::result_large_err)]

pub mod boundary_lints;
pub mod dataflow;
pub mod format;
pub mod horizon_lints;
pub mod notes;
pub mod reference;
pub mod splice;
pub(crate) mod suggest;
pub(crate) mod types;
pub mod validate;

#[cfg(test)]
mod corpus;
#[cfg(test)]
mod notes_tests;
#[cfg(test)]
mod tests;

use runtara_lisp::ast::LispWorkflow;
use runtara_lisp::span::Diagnostic;

pub use format::{
    format_expr, format_expr_in_workflow, format_spanned_expr_in_workflow, format_workflow,
    format_workflow_helper,
};
pub use horizon_lints::horizon_lints;
pub use notes::ResolvedRun;
pub use reference::language_reference;
pub use runtara_lisp::{FormKind, ParseRecovery};
pub use types::{BindingOrigin, HelperSummary, ScopeBinding, ScopeInfo, scope_at};
pub use validate::{
    ValidationOptions, fold_constant, validate_expr, validate_workflow, validate_workflow_with,
};

/// Parse a complete workflow file, with its comments attached as notes.
pub fn parse_workflow(src: &str) -> Result<LispWorkflow, Diagnostic> {
    parse_workflow_with_notes(src).map(|(wf, _)| wf)
}

/// Multi-error recovery parse: returns `workflow: Some(wf)` (with comments attached as notes)
/// when parsing succeeds cleanly, or `workflow: None` with all recovered syntax and lowering
/// diagnostics collected in one pass.
pub fn parse_workflow_recover(src: &str) -> ParseRecovery {
    let mut recovered = runtara_lisp::parse::parse_workflow_recover(src);
    if let Some(wf) = &mut recovered.workflow {
        let _ = notes::attach(wf, &recovered.forms, &recovered.comments);
    }
    recovered
}

/// [`parse_workflow`], also returning where each note's comments are in `src` and what they
/// were attached to (for edits that splice text).
pub fn parse_workflow_with_notes(
    src: &str,
) -> Result<(LispWorkflow, Vec<ResolvedRun>), Diagnostic> {
    let mut parsed = runtara_lisp::parse::parse_workflow_with_comments(src)?;
    let runs = notes::attach(&mut parsed.workflow, &parsed.forms, &parsed.comments);
    Ok((parsed.workflow, runs))
}

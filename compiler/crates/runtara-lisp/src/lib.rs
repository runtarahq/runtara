// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runtara Lisp: the lexer, the parser, the surface tree, the kernel and the
//! pure IR. Nothing here evaluates: a compiled module does.

#![allow(clippy::result_large_err)]

pub mod ast;
pub mod common;
pub mod effect;
pub mod eval;
pub mod kernel;
pub mod lexer;
pub mod node_ids;
pub mod parse;
pub mod pure_expr;
pub mod pure_ir;
/// The language's values, which live in the runtime crate.
pub mod pure_value {
    pub use runtara_lisp_rt::value::*;
}
pub mod sexpr;
pub mod span;

#[cfg(test)]
mod tests;

pub use common::Position;
pub use effect::{
    CoreType, DeclarationError, EffectDeclaration, EffectDeclarations, EffectImports, EffectInput,
    EffectName, EffectSignature, EffectType, EffectTypeKind, FormKind, HandedImport, ImportName,
    StartsRun,
};
pub use eval::{EvalContext, EvalError, lower_pure_expr};
pub use parse::{
    ParseRecovery, ParsedSource, parse_expr, parse_expr_with_requires, parse_require_specs,
    parse_workflow, parse_workflow_recover,
};
pub use span::{
    DIAGNOSTIC_PARAMS, Diagnostic, DiagnosticSeverity, FixKind, LineIndex, Related, SourceSpanView,
    Span, Spanned,
};

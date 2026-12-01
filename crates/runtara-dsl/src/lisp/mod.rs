// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runtara DSL 4.0 Lisp workflow DSL.
//!
//! First-class, unconditionally compiled Lisp parser, validator, formatter,
//! pure expression evaluator, REPL workflow wrapper, and visual flow
//! projector with zero dependency on legacy DSL 3.9 `ExecutionGraph`.

#![allow(clippy::result_large_err)]

pub mod ast;
pub mod boundary_lints;
pub mod dataflow;
pub mod dry_run;
pub mod eval;
pub mod flow_projection;
pub mod format;
pub mod kernel;
pub mod lexer;
pub(crate) mod notes;
pub mod parse;
pub mod pure_ir;
pub mod reference;
pub mod repl_wrap;
pub mod sexpr;
pub mod source_map;
pub mod span;
pub(crate) mod splice;
pub mod ui_edits;
pub mod validate;

#[cfg(test)]
mod notes_tests;
#[cfg(test)]
mod tests;

pub use ast::{
    CtxParam, DataParam, DataType, Expr, JournalExpr, JournalKind, LAYOUT_SIDECAR_VERSION,
    LayoutSidecar, LetPattern, LispChildVersion, LispConnectionUse, LispEmbedRef, LispHelper,
    LispLogLevel, LispSchemaField, LispVariable, LispWorkflow, NodeLayout, Parallelism, PathExpr,
    PureOp, RequireKind, RequireSpec, RunParams, SchemaCondition, SplitSyntax, Viewport,
    WorkflowDocument, builtin_namespace_doc,
};
pub use dataflow::{
    DataFlowAnalysis, DataFlowEdge, DataFlowKind, DataFlowRead, analyze_dataflow,
    project_dataflow_edges,
};
pub use dry_run::{DryRunPlan, Effect, dry_run_prepare};
pub use eval::{EvalContext, EvalError, eval_condition, eval_pure_expr, eval_schema_condition};
pub use flow_projection::{
    AiMcpSummary, AiMemorySummary, AiToolSummary, CaseArmSummary, CollapsedBindingSummary,
    CondArmSummary, FlowEdge, FlowEdgeKind, FlowGraphView, FlowNode, FlowNodeDetail, FlowNodeKind,
    FlowProjectionOptions, HelperSummary, InsertAnchor, LoopBindingSummary, ParallelBranchSummary,
    RequireSummary, TryCatchArmSummary, VariableSummary, WorkflowConfigSummary,
    attach_diagnostic_node_ids, find_node_at_offset, find_node_at_span, project_flow_graph,
    project_flow_graph_with_options, prune_sidecar,
};
pub use format::{format_expr, format_expr_in_workflow, format_workflow, format_workflow_helper};
pub use parse::{parse_expr, parse_expr_with_requires, parse_require_specs, parse_workflow};
pub use reference::language_reference;
pub use repl_wrap::{
    ReplEvalOutcome, ReplInputKind, ReplRequire, ReplScopeBinding, ReplSessionContext,
    ReplStepContext, WrappedReplWorkflow, build_repl_step_context, encode_initial_state,
    find_ephemeral_disallowed_primitive, helper_name_of, repl_requires_to_specs,
    unwrap_repl_output, wrap_repl_input,
};
pub use source_map::{step_notes, step_source_map};
pub use span::{Diagnostic, DiagnosticSeverity, LineIndex, SourceSpanView, Span, Spanned};
pub use ui_edits::{
    AiMcpInput, AiMemoryInput, AiToolInput, MoveDirection, RequireSpecInput, SchemaFieldInput,
    SchemaTarget, UiEdit, VariableInput, apply_ui_edit,
};
pub use validate::{get_terminal_errors, validate_workflow};

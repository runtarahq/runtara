// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Enriched visual canvas projection (`FlowGraphView` + `LayoutSidecar`),
//! `runtime_step_id` parity with `direct_wasm/lisp_lower.rs`, span-to-node lookup,
//! and typed UI edits that round-trip cleanly back to canonical Runtara Lisp source.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{ErrorCategory, ErrorSeverity, LabelConcurrency};

use runtara_lisp::ast::*;

use super::kernel::{Await, Control, Effect, KExpr, expand};
use super::model::*;
use super::read::{on_wait_of, step_of_expr};
use super::settings::read_settings;
use super::{CORE_NAMESPACE, StepKind, WORKFLOW_NAMESPACE_PREFIX, step_of};
use runtara_lisp::node_ids::NodeIdMap;
use runtara_lisp::span::{Diagnostic, LineIndex, SourceSpanView, Span, Spanned};
use runtara_lisp_analysis::dataflow::{
    DataFlowAnalysis, DataFlowEdge, DataFlowRead, analyze_dataflow_with_ids,
    collect_helper_calls_in_expr, project_dataflow_edges,
};
use runtara_lisp_analysis::format::format_expr_in_workflow;

fn default_true() -> bool {
    true
}

/// Which ids a run reports its steps under: those of the lowering that
/// compiled it (`docs/lisp-module.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum StepNaming {
    /// The way in use: the ids of the manifest lowering (`log_3`, `cond_2`).
    #[default]
    Manifest,
    /// Compiled to a module: the Runtara Lisp compiler's ids
    /// (`runtara_lisp::node_ids`), which are the nodes' own. A conditional,
    /// a `try`, a `fail` and the output are no steps there.
    Module,
}

/// Options controlling enriched `FlowGraphView` projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct FlowProjectionOptions {
    /// Emit compact `Binding` chip nodes for pure `let` bindings (default: true).
    /// When false, collapse into edge `collapsedBindings` summaries and bridge data-flow edges.
    #[serde(default = "default_true")]
    pub include_pure_bindings: bool,
    /// Project top-level `defn-` helpers metadata (default: true).
    #[serde(default = "default_true")]
    pub include_helpers: bool,
    /// How `runtimeStepId` names the step a run reports for a node (default:
    /// as the way in use names it).
    #[serde(default)]
    pub step_naming: StepNaming,
}

impl Default for FlowProjectionOptions {
    fn default() -> Self {
        Self {
            include_pure_bindings: true,
            include_helpers: true,
            step_naming: StepNaming::default(),
        }
    }
}

/// All 21 node kinds projected onto the structured DSL 4.0 Studio canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "PascalCase")]
pub enum FlowNodeKind {
    Start,
    Finish,
    Binding,
    Agent,
    AiAgent,
    EmbedWorkflow,
    Delay,
    WaitForSignal,
    WaitForInstances,
    SetState,
    GetState,
    Log,
    Error,
    If,
    Cond,
    Case,
    Parallel,
    Split,
    /// `(loop [...] ...)`: a durable loop whose `recur` starts the next iteration.
    Loop,
    Try,
    Merge,
}

/// Edge category on the structured control-flow canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum FlowEdgeKind {
    Next,
    Branch,
    OnError,
    Join,
    OnWait,
}

/// Summary of a pure `let` binding collapsed onto an edge when `includePureBindings == false`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CollapsedBindingSummary {
    pub node_id: String,
    pub binding_name: String,
    pub expr_preview: String,
    pub span: SourceSpanView,
}

/// AST insertion anchor attached to control edges and container slots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum InsertAnchor {
    WorkflowStart,
    #[serde(rename_all = "camelCase")]
    AfterNode {
        after_node_id: String,
    },
    #[serde(rename_all = "camelCase")]
    IntoSlot {
        container_node_id: String,
        slot: String,
    },
}

/// Summary of a tool declared on an `AiAgent` node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AiToolSummary {
    pub name: String,
    pub tool_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub target: String,
}

/// Summary of memory configuration on an `AiAgent` node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AiMemorySummary {
    pub agent_id: String,
    pub conversation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_messages: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
}

/// Summary of an MCP server binding on an `AiAgent` node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AiMcpSummary {
    pub name: String,
    pub connection: String,
}

/// Summary of one `cond` arm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CondArmSummary {
    pub test_expr: String,
}

/// Summary of one `case` arm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CaseArmSummary {
    pub match_value: Value,
}

/// Summary of one branch (future) of a parallel block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ParallelBranchSummary {
    pub name: String,
    pub is_pure: bool,
}

/// One binding of a `loop`: its pattern and initial value, as written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LoopBindingSummary {
    pub pattern: String,
    pub init_expr: String,
}

/// Summary of one `try` catch arm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TryCatchArmSummary {
    pub cond_expr: String,
}

/// Typed per-kind node payload used by the Studio Inspector without parsing Lisp.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum FlowNodeDetail {
    #[serde(rename_all = "camelCase")]
    Start {
        data_param: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        input_keys: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ctx_param: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Finish { return_expr: String },
    #[serde(rename_all = "camelCase")]
    Binding {
        pattern: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        bound_names: Vec<String>,
        expr_source: String,
        is_pure: bool,
    },
    #[serde(rename_all = "camelCase")]
    Agent {
        agent_id: String,
        capability_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        invoke_alias: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connection: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        inputs: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_retries: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_delay_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        durable: Option<bool>,
        breakpoint: bool,
    },
    #[serde(rename_all = "camelCase")]
    AiAgent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connection: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        temperature: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_tokens: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_iterations: Option<u32>,
        system: String,
        user: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_timeout_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_retries: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_delay_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        output_schema: BTreeMap<String, Value>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tools: Vec<AiToolSummary>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        memory: Option<AiMemorySummary>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        mcp: Vec<AiMcpSummary>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        durable: Option<bool>,
        breakpoint: bool,
    },
    #[serde(rename_all = "camelCase")]
    EmbedWorkflow {
        child_workflow_id: String,
        child_version: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        invoke_alias: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        inputs: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_retries: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_delay_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        durable: Option<bool>,
        breakpoint: bool,
    },
    #[serde(rename_all = "camelCase")]
    Delay {
        duration_ms: String,
        breakpoint: bool,
    },
    #[serde(rename_all = "camelCase")]
    WaitForSignal {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        response_schema: BTreeMap<String, Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action_key: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        action_correlation: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        action_context: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_wait_signal_var: Option<String>,
        breakpoint: bool,
    },
    #[serde(rename_all = "camelCase")]
    WaitForInstances {
        instance_ids: String,
        mode: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deadline_ms: Option<String>,
        breakpoint: bool,
    },
    #[serde(rename_all = "camelCase")]
    SetState {
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        values: BTreeMap<String, String>,
        breakpoint: bool,
    },
    #[serde(rename_all = "camelCase")]
    GetState { breakpoint: bool },
    #[serde(rename_all = "camelCase")]
    Log {
        level: LispLogLevel,
        message: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        context: BTreeMap<String, String>,
        breakpoint: bool,
    },
    #[serde(rename_all = "camelCase")]
    Error {
        category: ErrorCategory,
        code: String,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        severity: Option<ErrorSeverity>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        context: BTreeMap<String, String>,
        breakpoint: bool,
    },
    #[serde(rename_all = "camelCase")]
    If { cond_expr: String, has_else: bool },
    #[serde(rename_all = "camelCase")]
    Cond {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        arms: Vec<CondArmSummary>,
        has_else: bool,
    },
    #[serde(rename_all = "camelCase")]
    Case {
        scrutinee_expr: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        arms: Vec<CaseArmSummary>,
        has_else: bool,
    },
    #[serde(rename_all = "camelCase")]
    Parallel {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        branches: Vec<ParallelBranchSummary>,
    },
    #[serde(rename_all = "camelCase")]
    Split {
        syntax: String,
        item_var: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index_var: Option<String>,
        collection_expr: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parallelism: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        batch_size: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_retries: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_delay_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        durable: Option<bool>,
        breakpoint: bool,
    },
    #[serde(rename_all = "camelCase")]
    Loop {
        bindings: Vec<LoopBindingSummary>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        durable: Option<bool>,
        breakpoint: bool,
    },
    #[serde(rename_all = "camelCase")]
    Try {
        error_var: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        catch_arms: Vec<TryCatchArmSummary>,
        has_else: bool,
    },
    #[serde(rename_all = "camelCase")]
    Merge { branch_owner_id: String },
}

/// A renderable node in the UI structured-flow canvas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct FlowNode {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_step_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alt_runtime_step_ids: Vec<String>,
    pub kind: FlowNodeKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    pub span: SourceSpanView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_container: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub collapsed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub writes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<DataFlowRead>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls_helpers: Vec<String>,
    pub detail: FlowNodeDetail,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_snippet: Option<String>,
    /// The note of the node's construct: the comment above it in the source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A directed visual edge between two `FlowNode`s.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct FlowEdge {
    pub id: String,
    pub from: String,
    pub to: String,
    pub kind: FlowEdgeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub collapsed_bindings: Vec<CollapsedBindingSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub insert_anchor: Option<InsertAnchor>,
}

/// Summary of a top-level `(defn- ...)` pure helper function.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct HelperSummary {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<String>,
    pub span: SourceSpanView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_snippet: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub called_by: Vec<String>,
    /// The comment above the helper's `(defn- …)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Summary of an `(ns ... (:require ...))` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RequireSummary {
    pub namespace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    pub kind: String,
}

/// Summary of a workflow variable from `(def config {:variables ...})`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct VariableSummary {
    #[serde(rename = "type")]
    pub var_type: DataType,
    pub value: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Summary of workflow-level configuration from `(ns ...)` and `(def config ...)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WorkflowConfigSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carry_state_forward: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_latest_per_label: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_concurrency: Option<LabelConcurrency>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_required: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_timeout_ms: Option<u64>,
    /// `:max-lifetime`, as written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lifetime: Option<String>,
    pub rate_limit_budget_ms: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub outputs: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub state: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub variables: BTreeMap<String, VariableSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<RequireSummary>,
}

/// Projected visual canvas graph produced from `(LispWorkflow, Option<&str>, Option<&LayoutSidecar>, &FlowProjectionOptions)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct FlowGraphView {
    pub workflow_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub config: WorkflowConfigSummary,
    pub nodes: Vec<FlowNode>,
    pub edges: Vec<FlowEdge>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub data_flow_edges: Vec<DataFlowEdge>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub helpers: Vec<HelperSummary>,
    /// The workflow's own note: the comment above `(ns …)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport: Option<Viewport>,
    /// Keys found in `sidecar.nodes` that no longer correspond to any node in the AST.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub orphaned_layout_keys: Vec<String>,
}

/// Project a `LispWorkflow` and optional `LayoutSidecar` into a renderable `FlowGraphView` using default options.
pub fn project_flow_graph(wf: &LispWorkflow, sidecar: Option<&LayoutSidecar>) -> FlowGraphView {
    project_flow_graph_with_options(wf, None, sidecar, &FlowProjectionOptions::default())
}

/// Project a `LispWorkflow` with optional raw source text, `LayoutSidecar`, and [`FlowProjectionOptions`].
pub fn project_flow_graph_with_options(
    wf: &LispWorkflow,
    source: Option<&str>,
    sidecar: Option<&LayoutSidecar>,
    options: &FlowProjectionOptions,
) -> FlowGraphView {
    project(wf, source, sidecar, options).0
}

/// The key each node's note is stored under in [`LispWorkflow::notes`], by node id.
pub(crate) fn node_note_keys(wf: &LispWorkflow) -> HashMap<String, usize> {
    project(wf, None, None, &FlowProjectionOptions::default()).1
}

fn project(
    wf: &LispWorkflow,
    source: Option<&str>,
    sidecar: Option<&LayoutSidecar>,
    options: &FlowProjectionOptions,
) -> (FlowGraphView, HashMap<String, usize>) {
    let id_map = NodeIdMap::build(wf);
    let df = analyze_dataflow_with_ids(wf, &id_map);
    let runtime_ids = match options.step_naming {
        StepNaming::Manifest => assign_runtime_step_ids(wf),
        // The compiler names a step as the canvas names its node, so there is
        // nothing to mirror: see `RuntimeStepIds::of_step`.
        StepNaming::Module => RuntimeStepIds {
            by_node: true,
            span_step_ids: HashMap::new(),
            span_alt_step_ids: HashMap::new(),
            finish_step_id: None,
            finish_alt_step_ids: Vec::new(),
        },
    };
    let line_index = source.map(LineIndex::new);

    let mut builder = FlowBuilder {
        wf,
        source,
        line_index: line_index.as_ref(),
        sidecar,
        options,
        id_map: &id_map,
        df: &df,
        runtime_ids: &runtime_ids,
        nodes: Vec::new(),
        edges: Vec::new(),
        known_ids: BTreeSet::new(),
        merge_counter: 0,
        edge_counter: 0,
        binding_note_keys: HashMap::new(),
        note_keys: HashMap::new(),
    };

    let start_id = "start".to_string();
    let start_detail = build_start_detail(&wf.run_params);
    builder.add_node(
        start_id.clone(),
        None,
        Vec::new(),
        FlowNodeKind::Start,
        &wf.name,
        wf.namespace.clone(),
        wf.run_params.span,
        None,
        None,
        false,
        Vec::new(),
        start_detail,
    );

    let initial_pred = IncomingEdge {
        from: start_id,
        kind: FlowEdgeKind::Next,
        label: None,
        insert_anchor: Some(InsertAnchor::WorkflowStart),
        collapsed_bindings: Vec::new(),
    };
    let exits = builder.visit(&wf.body, None, &[initial_pred], None, None);

    let finish_id = "finish".to_string();
    let finish_span = tail_pure_span(&wf.body).unwrap_or_default();
    let return_expr = tail_pure_expr(&wf.body.node)
        .map(|e| format_expr_in_workflow(wf, e))
        .unwrap_or_else(|| "nil".to_string());
    builder.add_node(
        finish_id.clone(),
        runtime_ids.finish_step_id.clone(),
        runtime_ids.finish_alt_step_ids.clone(),
        FlowNodeKind::Finish,
        "Output",
        None,
        finish_span,
        None,
        None,
        false,
        Vec::new(),
        FlowNodeDetail::Finish { return_expr },
    );

    for exit in exits {
        builder.push_edge(
            exit.from,
            finish_id.clone(),
            exit.kind,
            exit.label,
            exit.collapsed_bindings,
            exit.insert_anchor,
        );
    }

    let orphaned_layout_keys = sidecar
        .map(|s| {
            s.nodes
                .keys()
                .filter(|k| !builder.known_ids.contains(*k))
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    let data_flow_edges = project_dataflow_edges(&df, options.include_pure_bindings);

    let helpers = if options.include_helpers {
        build_helper_summaries(wf, source, line_index.as_ref(), &builder.nodes)
    } else {
        Vec::new()
    };

    let view = FlowGraphView {
        workflow_name: wf.name.clone(),
        namespace: wf.namespace.clone(),
        description: wf.description.clone(),
        config: build_workflow_config_summary(wf),
        nodes: builder.nodes,
        edges: builder.edges,
        data_flow_edges,
        helpers,
        note: wf.note.clone(),
        viewport: sidecar.and_then(|s| s.viewport.clone()),
        orphaned_layout_keys,
    };
    (view, builder.note_keys)
}

/// Remove orphaned node entries from a `LayoutSidecar` whose step IDs no longer exist in `wf`.
pub fn prune_sidecar(wf: &LispWorkflow, sidecar: &LayoutSidecar) -> LayoutSidecar {
    let view = project_flow_graph(wf, Some(sidecar));
    let valid: BTreeSet<&str> = view.nodes.iter().map(|n| n.id.as_str()).collect();
    LayoutSidecar {
        schema_version: sidecar.schema_version,
        viewport: sidecar.viewport.clone(),
        nodes: sidecar
            .nodes
            .iter()
            .filter(|(k, _)| valid.contains(k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    }
}

/// Find the deepest (smallest span) `FlowNode` enclosing `[start..end]`.
/// Returns `None` for empty default spans (`0..0`) or when no node encloses the range.
pub fn find_node_at_span(nodes: &[FlowNode], start: usize, end: usize) -> Option<&FlowNode> {
    if start == 0 && end == 0 {
        return None;
    }
    let mut best: Option<(usize, bool, usize, &FlowNode)> = None;
    for (idx, n) in nodes.iter().enumerate() {
        if n.span.start < n.span.end && n.span.start <= start && end <= n.span.end {
            let len = n.span.end - n.span.start;
            let replace = match best {
                None => true,
                Some((best_len, best_is_container, best_idx, _)) => {
                    len < best_len
                        || (len == best_len && !n.is_container && best_is_container)
                        || (len == best_len
                            && n.is_container == best_is_container
                            && idx > best_idx)
                }
            };
            if replace {
                best = Some((len, n.is_container, idx, n));
            }
        }
    }
    best.map(|(_, _, _, n)| n)
}

/// Find the deepest `FlowNode` enclosing `byte_offset`.
pub fn find_node_at_offset(nodes: &[FlowNode], byte_offset: usize) -> Option<&FlowNode> {
    find_node_at_span(nodes, byte_offset, byte_offset)
}

/// Attach `Diagnostic.node_id` using deepest enclosing span matching against `nodes`.
pub fn attach_diagnostic_node_ids(diagnostics: &mut [Diagnostic], nodes: &[FlowNode]) {
    for d in diagnostics {
        d.node_id = find_node_at_span(nodes, d.span.start, d.span.end).map(|n| n.id.clone());
    }
}

#[derive(Debug, Clone)]
struct IncomingEdge {
    from: String,
    kind: FlowEdgeKind,
    label: Option<String>,
    insert_anchor: Option<InsertAnchor>,
    collapsed_bindings: Vec<CollapsedBindingSummary>,
}

struct FlowBuilder<'a> {
    wf: &'a LispWorkflow,
    source: Option<&'a str>,
    line_index: Option<&'a LineIndex<'a>>,
    sidecar: Option<&'a LayoutSidecar>,
    options: &'a FlowProjectionOptions,
    id_map: &'a NodeIdMap,
    df: &'a DataFlowAnalysis,
    runtime_ids: &'a RuntimeStepIds,
    nodes: Vec<FlowNode>,
    edges: Vec<FlowEdge>,
    known_ids: BTreeSet<String>,
    merge_counter: usize,
    edge_counter: usize,
    /// A `let` binding's value span start -> the key of the binding's note, so a step bound by
    /// `let` shows the comment written above its binding.
    binding_note_keys: HashMap<usize, usize>,
    note_keys: HashMap<String, usize>,
}

impl<'a> FlowBuilder<'a> {
    fn next_merge_id(&mut self) -> String {
        loop {
            self.merge_counter += 1;
            let cand = format!("merge:{}", self.merge_counter);
            if !self.known_ids.contains(&cand) {
                return cand;
            }
        }
    }

    fn span_view(&self, span: Span) -> SourceSpanView {
        match self.line_index {
            Some(li) => li.span_view(span),
            None => SourceSpanView::from_span_fallback(span),
        }
    }

    fn snippet(&self, span: Span) -> Option<String> {
        let src = self.source?;
        if span.start >= span.end || span.end > src.len() {
            return None;
        }
        src.get(span.start..span.end).map(str::to_string)
    }

    #[allow(clippy::too_many_arguments)]
    fn add_node(
        &mut self,
        id: String,
        runtime_step_id: Option<String>,
        alt_runtime_step_ids: Vec<String>,
        kind: FlowNodeKind,
        label: &str,
        subtitle: Option<String>,
        span: Span,
        parent_id: Option<String>,
        slot: Option<String>,
        is_container: bool,
        children: Vec<String>,
        detail: FlowNodeDetail,
    ) {
        let collapsed = self
            .sidecar
            .and_then(|s| s.nodes.get(&id))
            .and_then(|nl| nl.collapsed)
            .unwrap_or(false);
        let span_view = self.span_view(span);
        let source_snippet = self.snippet(span);
        let writes = self.df.writes_by_node.get(&id).cloned().unwrap_or_default();
        let reads = self.df.reads_by_node.get(&id).cloned().unwrap_or_default();
        let calls_helpers = self
            .df
            .calls_helpers_by_node
            .get(&id)
            .cloned()
            .unwrap_or_default();

        let note_key = self
            .binding_note_keys
            .get(&span.start)
            .copied()
            .unwrap_or(span.start);
        // The output node stands for the tail value, which may be a node of its own already: the
        // note shows once, on the construct.
        let shared = matches!(kind, FlowNodeKind::Finish | FlowNodeKind::Merge)
            && self.note_keys.values().any(|k| *k == note_key);
        let note = if shared {
            None
        } else {
            self.wf.note_at(note_key).map(str::to_string)
        };
        self.note_keys.insert(id.clone(), note_key);
        self.known_ids.insert(id.clone());
        self.nodes.push(FlowNode {
            id,
            runtime_step_id,
            alt_runtime_step_ids,
            kind,
            label: label.to_string(),
            subtitle,
            span: span_view,
            parent_id,
            slot,
            is_container,
            collapsed,
            children,
            writes,
            reads,
            calls_helpers,
            detail,
            source_snippet,
            note,
        });
    }

    fn push_edge(
        &mut self,
        from: String,
        to: String,
        kind: FlowEdgeKind,
        label: Option<String>,
        collapsed_bindings: Vec<CollapsedBindingSummary>,
        insert_anchor: Option<InsertAnchor>,
    ) {
        self.edge_counter += 1;
        let id = format!("edge:{}:{from}->{to}", self.edge_counter);
        self.edges.push(FlowEdge {
            id,
            from,
            to,
            kind,
            label,
            collapsed_bindings,
            insert_anchor,
        });
    }

    fn connect(&mut self, preds: &[IncomingEdge], to: &str) {
        for p in preds {
            self.push_edge(
                p.from.clone(),
                to.to_string(),
                p.kind,
                p.label.clone(),
                p.collapsed_bindings.clone(),
                p.insert_anchor.clone(),
            );
        }
    }

    /// Visit an expression and return outgoing `IncomingEdge`s (carrying per-edge `collapsed_bindings`).
    fn visit(
        &mut self,
        spanned: &Spanned<Expr>,
        binding_name: Option<&str>,
        preds: &[IncomingEdge],
        parent_id: Option<&str>,
        slot: Option<&str>,
    ) -> Vec<IncomingEdge> {
        let expr = &spanned.node;
        match expr {
            Expr::Let { bindings, body } => {
                let mut cur_preds = preds.to_vec();

                for b in bindings {
                    let b_name = b.pattern.step_name();
                    self.binding_note_keys
                        .insert(b.value.span.start, b.note_key());
                    if b.value.node.is_effectful() {
                        cur_preds = self.visit(&b.value, b_name, &cur_preds, parent_id, slot);
                    } else {
                        let node_id = self
                            .id_map
                            .let_binding_ids
                            .get(&(b as *const LetBinding))
                            .cloned()
                            .unwrap_or_else(|| "bind".to_string());
                        let binding_span = let_binding_span(b);
                        let expr_preview = format_expr_in_workflow(self.wf, &b.value.node);
                        if self.options.include_pure_bindings {
                            let label = format_let_pattern_str(&b.pattern);
                            let bound_names = b
                                .pattern
                                .bound_names()
                                .into_iter()
                                .map(str::to_string)
                                .collect();
                            let detail = FlowNodeDetail::Binding {
                                pattern: label.clone(),
                                bound_names,
                                expr_source: expr_preview.clone(),
                                is_pure: true,
                            };
                            self.add_node(
                                node_id.clone(),
                                None,
                                Vec::new(),
                                FlowNodeKind::Binding,
                                &label,
                                Some(truncate_preview(&expr_preview, 48)),
                                binding_span,
                                parent_id.map(str::to_string),
                                slot.map(str::to_string),
                                false,
                                Vec::new(),
                                detail,
                            );
                            self.connect(&cur_preds, &node_id);
                            cur_preds = vec![IncomingEdge {
                                from: node_id.clone(),
                                kind: FlowEdgeKind::Next,
                                label: None,
                                insert_anchor: Some(InsertAnchor::AfterNode {
                                    after_node_id: node_id,
                                }),
                                collapsed_bindings: Vec::new(),
                            }];
                        } else {
                            let display_name = b
                                .pattern
                                .single_name()
                                .map(str::to_string)
                                .unwrap_or_else(|| format_let_pattern_str(&b.pattern));
                            let summary = CollapsedBindingSummary {
                                node_id,
                                binding_name: display_name,
                                expr_preview: truncate_preview(&expr_preview, 64),
                                span: self.span_view(binding_span),
                            };
                            if let Some(first_pred) = cur_preds.first_mut() {
                                first_pred.collapsed_bindings.push(summary);
                            }
                        }
                    }
                }

                self.visit(body, binding_name, &cur_preds, parent_id, slot)
            }
            // A `recur`'s arguments run in order (a step among them is a node), then the next
            // iteration of the enclosing loop starts.
            Expr::Recur(args) => {
                let mut cur_preds = preds.to_vec();
                for a in args {
                    cur_preds = self.visit(a, None, &cur_preds, parent_id, slot);
                }
                cur_preds
            }
            Expr::Do(exprs) => {
                let mut cur_preds = preds.to_vec();
                for (i, e) in exprs.iter().enumerate() {
                    let is_last = i + 1 == exprs.len();
                    cur_preds = self.visit(
                        e,
                        if is_last { binding_name } else { None },
                        &cur_preds,
                        parent_id,
                        slot,
                    );
                }
                cur_preds
            }
            Expr::Parallel { branches } => {
                let par_id = self
                    .id_map
                    .expr_node_ids
                    .get(&(expr as *const Expr))
                    .cloned()
                    .unwrap_or_else(|| "parallel".to_string());
                let before_idx = self.nodes.len();
                let mut branch_summaries = Vec::with_capacity(branches.len());

                for br in branches {
                    branch_summaries.push(ParallelBranchSummary {
                        name: br.name.node.clone(),
                        is_pure: !br.value.node.is_effectful(),
                    });
                    let br_slot = format!("branch:{}", br.name.node);
                    let br_pred = IncomingEdge {
                        from: par_id.clone(),
                        kind: FlowEdgeKind::Branch,
                        label: Some(br.name.node.clone()),
                        insert_anchor: Some(InsertAnchor::IntoSlot {
                            container_node_id: par_id.clone(),
                            slot: br_slot.clone(),
                        }),
                        collapsed_bindings: Vec::new(),
                    };
                    let br_exits = self.visit(
                        &br.value,
                        Some(&br.name.node),
                        &[br_pred],
                        Some(&par_id),
                        Some(&br_slot),
                    );
                    for exit in br_exits {
                        if exit.from != par_id || !exit.collapsed_bindings.is_empty() {
                            let edge_kind = if exit.from == par_id {
                                FlowEdgeKind::Branch
                            } else {
                                FlowEdgeKind::Join
                            };
                            self.push_edge(
                                exit.from,
                                par_id.clone(),
                                edge_kind,
                                exit.label,
                                exit.collapsed_bindings,
                                exit.insert_anchor,
                            );
                        }
                    }
                }

                let children: Vec<String> = self.nodes[before_idx..]
                    .iter()
                    .filter(|n| n.parent_id.as_deref() == Some(par_id.as_str()))
                    .map(|n| n.id.clone())
                    .collect();
                let label = binding_name
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("Parallel ({})", branches.len()));
                let detail = FlowNodeDetail::Parallel {
                    branches: branch_summaries,
                };
                self.add_node_at(
                    before_idx,
                    par_id.clone(),
                    None,
                    Vec::new(),
                    FlowNodeKind::Parallel,
                    &label,
                    Some(format!("{} branches", branches.len())),
                    spanned.span,
                    parent_id.map(str::to_string),
                    slot.map(str::to_string),
                    true,
                    children,
                    detail,
                );
                self.connect(preds, &par_id);
                vec![IncomingEdge {
                    from: par_id.clone(),
                    kind: FlowEdgeKind::Next,
                    label: None,
                    insert_anchor: Some(InsertAnchor::AfterNode {
                        after_node_id: par_id,
                    }),
                    collapsed_bindings: Vec::new(),
                }]
            }
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let if_id = self
                    .id_map
                    .expr_node_ids
                    .get(&(expr as *const Expr))
                    .cloned()
                    .unwrap_or_else(|| "if".to_string());
                let (rt_id, alt_rt_ids) = self.runtime_ids.get(spanned.span);
                let cond_str = format_expr_in_workflow(self.wf, &cond.node);
                let label = binding_name
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("If {}", truncate_preview(&cond_str, 32)));
                let node_idx = self.nodes.len();
                self.add_node(
                    if_id.clone(),
                    rt_id,
                    alt_rt_ids,
                    FlowNodeKind::If,
                    &label,
                    Some(truncate_preview(&cond_str, 48)),
                    spanned.span,
                    parent_id.map(str::to_string),
                    slot.map(str::to_string),
                    false,
                    Vec::new(),
                    FlowNodeDetail::If {
                        cond_expr: cond_str,
                        has_else: else_branch.is_some(),
                    },
                );
                self.connect(preds, &if_id);

                let then_pred = IncomingEdge {
                    from: if_id.clone(),
                    kind: FlowEdgeKind::Branch,
                    label: Some("true".to_string()),
                    insert_anchor: Some(InsertAnchor::IntoSlot {
                        container_node_id: if_id.clone(),
                        slot: "then".to_string(),
                    }),
                    collapsed_bindings: Vec::new(),
                };
                let mut exits =
                    self.visit(then_branch, None, &[then_pred], Some(&if_id), Some("then"));

                let else_pred = IncomingEdge {
                    from: if_id.clone(),
                    kind: FlowEdgeKind::Branch,
                    label: Some("false".to_string()),
                    insert_anchor: Some(InsertAnchor::IntoSlot {
                        container_node_id: if_id.clone(),
                        slot: "else".to_string(),
                    }),
                    collapsed_bindings: Vec::new(),
                };
                if let Some(el) = else_branch {
                    exits.extend(self.visit(el, None, &[else_pred], Some(&if_id), Some("else")));
                } else {
                    exits.push(else_pred);
                }

                let children: Vec<String> = self.nodes[node_idx + 1..]
                    .iter()
                    .filter(|n| n.parent_id.as_deref() == Some(if_id.as_str()))
                    .map(|n| n.id.clone())
                    .collect();
                self.nodes[node_idx].children = children;

                self.finish_branch_merge(if_id, parent_id, slot, exits)
            }
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                let case_id = self
                    .id_map
                    .expr_node_ids
                    .get(&(expr as *const Expr))
                    .cloned()
                    .unwrap_or_else(|| "case".to_string());
                let (rt_id, alt_rt_ids) = self.runtime_ids.get(spanned.span);
                let scrut_str = format_expr_in_workflow(self.wf, &scrutinee.node);
                let label = binding_name
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("Case {}", truncate_preview(&scrut_str, 32)));
                let arm_summaries = arms
                    .iter()
                    .map(|(lit, _)| CaseArmSummary {
                        match_value: lit.node.to_json(),
                    })
                    .collect();
                let node_idx = self.nodes.len();
                self.add_node(
                    case_id.clone(),
                    rt_id,
                    alt_rt_ids,
                    FlowNodeKind::Case,
                    &label,
                    Some(truncate_preview(&scrut_str, 48)),
                    spanned.span,
                    parent_id.map(str::to_string),
                    slot.map(str::to_string),
                    false,
                    Vec::new(),
                    FlowNodeDetail::Case {
                        scrutinee_expr: scrut_str,
                        arms: arm_summaries,
                        has_else: else_branch.is_some(),
                    },
                );
                self.connect(preds, &case_id);

                let mut exits = Vec::new();
                for (idx, (lit, arm)) in arms.iter().enumerate() {
                    let lbl = lit.node.to_json().to_string();
                    let arm_slot = format!("arm:{idx}");
                    let arm_pred = IncomingEdge {
                        from: case_id.clone(),
                        kind: FlowEdgeKind::Branch,
                        label: Some(lbl),
                        insert_anchor: Some(InsertAnchor::IntoSlot {
                            container_node_id: case_id.clone(),
                            slot: arm_slot.clone(),
                        }),
                        collapsed_bindings: Vec::new(),
                    };
                    exits.extend(self.visit(
                        arm,
                        None,
                        &[arm_pred],
                        Some(&case_id),
                        Some(&arm_slot),
                    ));
                }
                if let Some(el) = else_branch {
                    let else_pred = IncomingEdge {
                        from: case_id.clone(),
                        kind: FlowEdgeKind::Branch,
                        label: Some("else".to_string()),
                        insert_anchor: Some(InsertAnchor::IntoSlot {
                            container_node_id: case_id.clone(),
                            slot: "else".to_string(),
                        }),
                        collapsed_bindings: Vec::new(),
                    };
                    exits.extend(self.visit(el, None, &[else_pred], Some(&case_id), Some("else")));
                }

                let children: Vec<String> = self.nodes[node_idx + 1..]
                    .iter()
                    .filter(|n| n.parent_id.as_deref() == Some(case_id.as_str()))
                    .map(|n| n.id.clone())
                    .collect();
                self.nodes[node_idx].children = children;

                self.finish_branch_merge(case_id, parent_id, slot, exits)
            }
            Expr::Cond { arms, else_branch } => {
                let cond_id = self
                    .id_map
                    .expr_node_ids
                    .get(&(expr as *const Expr))
                    .cloned()
                    .unwrap_or_else(|| "cond".to_string());
                let (rt_id, alt_rt_ids) = self.runtime_ids.get(spanned.span);
                let label = binding_name
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("Cond ({} arms)", arms.len()));
                let arm_summaries = arms
                    .iter()
                    .map(|(t, _)| CondArmSummary {
                        test_expr: format_expr_in_workflow(self.wf, &t.node),
                    })
                    .collect();
                let node_idx = self.nodes.len();
                self.add_node(
                    cond_id.clone(),
                    rt_id,
                    alt_rt_ids,
                    FlowNodeKind::Cond,
                    &label,
                    None,
                    spanned.span,
                    parent_id.map(str::to_string),
                    slot.map(str::to_string),
                    false,
                    Vec::new(),
                    FlowNodeDetail::Cond {
                        arms: arm_summaries,
                        has_else: else_branch.is_some(),
                    },
                );
                self.connect(preds, &cond_id);

                let mut exits = Vec::new();
                for (idx, (test_expr, arm)) in arms.iter().enumerate() {
                    let arm_slot = format!("arm:{idx}");
                    let arm_pred = IncomingEdge {
                        from: cond_id.clone(),
                        kind: FlowEdgeKind::Branch,
                        label: Some(truncate_preview(
                            &format_expr_in_workflow(self.wf, &test_expr.node),
                            36,
                        )),
                        insert_anchor: Some(InsertAnchor::IntoSlot {
                            container_node_id: cond_id.clone(),
                            slot: arm_slot.clone(),
                        }),
                        collapsed_bindings: Vec::new(),
                    };
                    exits.extend(self.visit(
                        arm,
                        None,
                        &[arm_pred],
                        Some(&cond_id),
                        Some(&arm_slot),
                    ));
                }
                if let Some(el) = else_branch {
                    let else_pred = IncomingEdge {
                        from: cond_id.clone(),
                        kind: FlowEdgeKind::Branch,
                        label: Some("else".to_string()),
                        insert_anchor: Some(InsertAnchor::IntoSlot {
                            container_node_id: cond_id.clone(),
                            slot: "else".to_string(),
                        }),
                        collapsed_bindings: Vec::new(),
                    };
                    exits.extend(self.visit(el, None, &[else_pred], Some(&cond_id), Some("else")));
                }

                let children: Vec<String> = self.nodes[node_idx + 1..]
                    .iter()
                    .filter(|n| n.parent_id.as_deref() == Some(cond_id.as_str()))
                    .map(|n| n.id.clone())
                    .collect();
                self.nodes[node_idx].children = children;

                self.finish_branch_merge(cond_id, parent_id, slot, exits)
            }
            Expr::Try {
                body,
                error_var,
                catch_arms,
                else_branch,
            } => {
                let try_id = self
                    .id_map
                    .expr_node_ids
                    .get(&(expr as *const Expr))
                    .cloned()
                    .unwrap_or_else(|| "try".to_string());
                let before_idx = self.nodes.len();

                let body_pred = IncomingEdge {
                    from: try_id.clone(),
                    kind: FlowEdgeKind::Next,
                    label: None,
                    insert_anchor: Some(InsertAnchor::IntoSlot {
                        container_node_id: try_id.clone(),
                        slot: "body".to_string(),
                    }),
                    collapsed_bindings: Vec::new(),
                };
                let body_exits = self.visit(body, None, &[body_pred], Some(&try_id), Some("body"));
                let body_survives = !body_exits.is_empty();
                for exit in body_exits {
                    if exit.from != try_id || !exit.collapsed_bindings.is_empty() {
                        let edge_kind = if exit.from == try_id {
                            exit.kind
                        } else {
                            FlowEdgeKind::Join
                        };
                        self.push_edge(
                            exit.from,
                            try_id.clone(),
                            edge_kind,
                            exit.label,
                            exit.collapsed_bindings,
                            exit.insert_anchor,
                        );
                    }
                }

                let mut catch_survives = false;
                for (idx, (cond_expr, handler)) in catch_arms.iter().enumerate() {
                    let c_slot = format!("catch:{idx}");
                    let cond_str = format_expr_in_workflow(self.wf, &cond_expr.node);
                    let c_pred = IncomingEdge {
                        from: try_id.clone(),
                        kind: FlowEdgeKind::OnError,
                        label: Some(truncate_preview(&cond_str, 36)),
                        insert_anchor: Some(InsertAnchor::IntoSlot {
                            container_node_id: try_id.clone(),
                            slot: c_slot.clone(),
                        }),
                        collapsed_bindings: Vec::new(),
                    };
                    let h_exits =
                        self.visit(handler, None, &[c_pred], Some(&try_id), Some(&c_slot));
                    if !h_exits.is_empty() {
                        catch_survives = true;
                    }
                    for exit in h_exits {
                        if exit.from != try_id || !exit.collapsed_bindings.is_empty() {
                            let edge_kind = if exit.from == try_id {
                                exit.kind
                            } else {
                                FlowEdgeKind::Join
                            };
                            self.push_edge(
                                exit.from,
                                try_id.clone(),
                                edge_kind,
                                exit.label,
                                exit.collapsed_bindings,
                                exit.insert_anchor,
                            );
                        }
                    }
                }
                if let Some(el) = else_branch {
                    let el_pred = IncomingEdge {
                        from: try_id.clone(),
                        kind: FlowEdgeKind::OnError,
                        label: Some("else".to_string()),
                        insert_anchor: Some(InsertAnchor::IntoSlot {
                            container_node_id: try_id.clone(),
                            slot: "catch:else".to_string(),
                        }),
                        collapsed_bindings: Vec::new(),
                    };
                    let el_exits =
                        self.visit(el, None, &[el_pred], Some(&try_id), Some("catch:else"));
                    if !el_exits.is_empty() {
                        catch_survives = true;
                    }
                    for exit in el_exits {
                        if exit.from != try_id || !exit.collapsed_bindings.is_empty() {
                            let edge_kind = if exit.from == try_id {
                                exit.kind
                            } else {
                                FlowEdgeKind::Join
                            };
                            self.push_edge(
                                exit.from,
                                try_id.clone(),
                                edge_kind,
                                exit.label,
                                exit.collapsed_bindings,
                                exit.insert_anchor,
                            );
                        }
                    }
                }

                let children: Vec<String> = self.nodes[before_idx..]
                    .iter()
                    .filter(|n| n.parent_id.as_deref() == Some(try_id.as_str()))
                    .map(|n| n.id.clone())
                    .collect();
                let catch_summaries = catch_arms
                    .iter()
                    .map(|(c, _)| TryCatchArmSummary {
                        cond_expr: format_expr_in_workflow(self.wf, &c.node),
                    })
                    .collect();
                let label = binding_name
                    .map(str::to_string)
                    .unwrap_or_else(|| "Try / Catch".to_string());
                self.add_node_at(
                    before_idx,
                    try_id.clone(),
                    None,
                    Vec::new(),
                    FlowNodeKind::Try,
                    &label,
                    Some(format!("err: {}", error_var.node)),
                    spanned.span,
                    parent_id.map(str::to_string),
                    slot.map(str::to_string),
                    true,
                    children,
                    FlowNodeDetail::Try {
                        error_var: error_var.node.clone(),
                        catch_arms: catch_summaries,
                        has_else: else_branch.is_some(),
                    },
                );
                self.connect(preds, &try_id);

                if !body_survives && !catch_survives {
                    Vec::new()
                } else {
                    vec![IncomingEdge {
                        from: try_id.clone(),
                        kind: FlowEdgeKind::Next,
                        label: None,
                        insert_anchor: Some(InsertAnchor::AfterNode {
                            after_node_id: try_id,
                        }),
                        collapsed_bindings: Vec::new(),
                    }]
                }
            }
            // A call is a step, and so is `fail`: the language has it as a
            // function, and Runtara draws the error step it lowers to.
            step if step.is_effect_step()
                || matches!(
                    step,
                    Expr::PureCall {
                        op: PureOp::Fail,
                        ..
                    }
                ) =>
            {
                let node_id = self.id_map.expr_node_ids.get(&(expr as *const Expr));
                // A `fail` is drawn as a step, and is a function: nothing reports it.
                let (rt_id, alt_rt_ids) = self
                    .runtime_ids
                    .of_step(spanned.span, node_id.filter(|_| step.is_effect_step()));
                let id = node_id.cloned().unwrap_or_else(|| "step".to_string());
                let label = step.step_name().unwrap_or(&id).to_string();
                let (kind, subtitle, is_container, detail) =
                    build_effect_step_meta(self.wf, spanned, &id);
                let before_idx = self.nodes.len();

                match step {
                    Expr::Split(s) => {
                        let sub_pred = IncomingEdge {
                            from: id.clone(),
                            kind: FlowEdgeKind::Next,
                            label: None,
                            insert_anchor: Some(InsertAnchor::IntoSlot {
                                container_node_id: id.clone(),
                                slot: "body".to_string(),
                            }),
                            collapsed_bindings: Vec::new(),
                        };
                        let sub_exits =
                            self.visit(&s.body, None, &[sub_pred], Some(&id), Some("body"));
                        for exit in sub_exits {
                            if !exit.collapsed_bindings.is_empty() {
                                let edge_kind = if exit.from == id {
                                    exit.kind
                                } else {
                                    FlowEdgeKind::Join
                                };
                                self.push_edge(
                                    exit.from,
                                    id.clone(),
                                    edge_kind,
                                    exit.label,
                                    exit.collapsed_bindings,
                                    exit.insert_anchor,
                                );
                            }
                        }
                    }
                    Expr::Loop(w) => {
                        let sub_pred = IncomingEdge {
                            from: id.clone(),
                            kind: FlowEdgeKind::Next,
                            label: None,
                            insert_anchor: Some(InsertAnchor::IntoSlot {
                                container_node_id: id.clone(),
                                slot: "body".to_string(),
                            }),
                            collapsed_bindings: Vec::new(),
                        };
                        let sub_exits =
                            self.visit(&w.body, None, &[sub_pred], Some(&id), Some("body"));
                        for exit in sub_exits {
                            if !exit.collapsed_bindings.is_empty() {
                                let edge_kind = if exit.from == id {
                                    exit.kind
                                } else {
                                    FlowEdgeKind::Join
                                };
                                self.push_edge(
                                    exit.from,
                                    id.clone(),
                                    edge_kind,
                                    exit.label,
                                    exit.collapsed_bindings,
                                    exit.insert_anchor,
                                );
                            }
                        }
                    }
                    Expr::Call(call) if matches!(step_of(call).kind, StepKind::WaitForSignal) => {
                        if let Some((signal_var, on_wait_body)) = on_wait_of(call) {
                            let ow_pred = IncomingEdge {
                                from: id.clone(),
                                kind: FlowEdgeKind::OnWait,
                                label: Some(signal_var.node.clone()),
                                insert_anchor: Some(InsertAnchor::IntoSlot {
                                    container_node_id: id.clone(),
                                    slot: "on-wait".to_string(),
                                }),
                                collapsed_bindings: Vec::new(),
                            };
                            let ow_exits = self.visit(
                                on_wait_body,
                                None,
                                &[ow_pred],
                                Some(&id),
                                Some("on-wait"),
                            );
                            for exit in ow_exits {
                                if !exit.collapsed_bindings.is_empty() {
                                    let edge_kind = if exit.from == id {
                                        exit.kind
                                    } else {
                                        FlowEdgeKind::Join
                                    };
                                    self.push_edge(
                                        exit.from,
                                        id.clone(),
                                        edge_kind,
                                        exit.label,
                                        exit.collapsed_bindings,
                                        exit.insert_anchor,
                                    );
                                }
                            }
                        }
                    }
                    _ => {}
                }

                let children: Vec<String> = self.nodes[before_idx..]
                    .iter()
                    .filter(|n| n.parent_id.as_deref() == Some(id.as_str()))
                    .map(|n| n.id.clone())
                    .collect();

                self.add_node_at(
                    before_idx,
                    id.clone(),
                    rt_id,
                    alt_rt_ids,
                    kind,
                    &label,
                    subtitle,
                    spanned.span,
                    parent_id.map(str::to_string),
                    slot.map(str::to_string),
                    is_container,
                    children,
                    detail,
                );
                self.connect(preds, &id);

                if matches!(
                    step,
                    Expr::PureCall {
                        op: PureOp::Fail,
                        ..
                    }
                ) {
                    Vec::new()
                } else {
                    vec![IncomingEdge {
                        from: id.clone(),
                        kind: FlowEdgeKind::Next,
                        label: None,
                        insert_anchor: Some(InsertAnchor::AfterNode { after_node_id: id }),
                        collapsed_bindings: Vec::new(),
                    }]
                }
            }
            _ => preds.to_vec(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn add_node_at(
        &mut self,
        insert_idx: usize,
        id: String,
        runtime_step_id: Option<String>,
        alt_runtime_step_ids: Vec<String>,
        kind: FlowNodeKind,
        label: &str,
        subtitle: Option<String>,
        span: Span,
        parent_id: Option<String>,
        slot: Option<String>,
        is_container: bool,
        children: Vec<String>,
        detail: FlowNodeDetail,
    ) {
        self.add_node(
            id,
            runtime_step_id,
            alt_runtime_step_ids,
            kind,
            label,
            subtitle,
            span,
            parent_id,
            slot,
            is_container,
            children,
            detail,
        );
        let node = self.nodes.pop().unwrap();
        self.nodes.insert(insert_idx, node);
    }

    fn finish_branch_merge(
        &mut self,
        owner_id: String,
        parent_id: Option<&str>,
        slot: Option<&str>,
        exits: Vec<IncomingEdge>,
    ) -> Vec<IncomingEdge> {
        if exits.len() >= 2 {
            let merge_id = self.next_merge_id();
            self.add_node(
                merge_id.clone(),
                None,
                Vec::new(),
                FlowNodeKind::Merge,
                "Merge",
                None,
                Span::default(),
                parent_id.map(str::to_string),
                slot.map(str::to_string),
                false,
                Vec::new(),
                FlowNodeDetail::Merge {
                    branch_owner_id: owner_id,
                },
            );
            for exit in exits {
                let kind = if exit.label.is_some() {
                    FlowEdgeKind::Branch
                } else {
                    FlowEdgeKind::Join
                };
                self.push_edge(
                    exit.from,
                    merge_id.clone(),
                    kind,
                    exit.label,
                    exit.collapsed_bindings,
                    exit.insert_anchor,
                );
            }
            vec![IncomingEdge {
                from: merge_id.clone(),
                kind: FlowEdgeKind::Next,
                label: None,
                insert_anchor: Some(InsertAnchor::AfterNode {
                    after_node_id: merge_id,
                }),
                collapsed_bindings: Vec::new(),
            }]
        } else {
            exits
        }
    }
}

// ============================================================================
// runtime_step_id Parity Pre-Pass (mirrors direct_wasm/lisp_lower.rs 1:1)
// ============================================================================

struct RuntimeStepIds {
    /// A step is named as its node is: the module lowering's naming.
    by_node: bool,
    span_step_ids: HashMap<(usize, usize), String>,
    span_alt_step_ids: HashMap<(usize, usize), Vec<String>>,
    finish_step_id: Option<String>,
    finish_alt_step_ids: Vec<String>,
}

impl RuntimeStepIds {
    /// The runtime step ids of the surface form at `span`: the kernel nodes it expanded to
    /// carry its span (a `cond` is several `if`s; the first is the entry).
    fn get(&self, span: Span) -> (Option<String>, Vec<String>) {
        let key = (span.start, span.end);
        (
            self.span_step_ids.get(&key).cloned(),
            self.span_alt_step_ids
                .get(&key)
                .cloned()
                .unwrap_or_default(),
        )
    }

    /// The runtime step ids of a call, a mapping form or a loop at `span`,
    /// whose node the construct ids named `node_id`. Compiled to a module it
    /// is that id (`runtara_lisp_forms::lower` takes a step's id from the
    /// same `runtara_lisp::node_ids`), and the step runs under no other.
    fn of_step(&self, span: Span, node_id: Option<&String>) -> (Option<String>, Vec<String>) {
        if self.by_node {
            (node_id.cloned(), Vec::new())
        } else {
            self.get(span)
        }
    }
}

struct RtIdMap<'a> {
    primary: &'a mut HashMap<(usize, usize), String>,
    alt: &'a mut HashMap<(usize, usize), Vec<String>>,
}

impl RtIdMap<'_> {
    fn record(&mut self, expr: &Spanned<KExpr>, step_id: String) {
        let key = (expr.span.start, expr.span.end);
        if let Some(existing) = self.primary.get(&key) {
            if existing != &step_id {
                let alts = self.alt.entry(key).or_default();
                if !alts.contains(&step_id) {
                    alts.push(step_id);
                }
            }
        } else {
            self.primary.insert(key, step_id);
        }
    }
}

struct StepIdAlloc {
    counter: usize,
    steps: HashSet<String>,
    root_finishes: Vec<String>,
    normal_finishes: Vec<String>,
    error_path_depth: usize,
}

impl StepIdAlloc {
    fn new() -> Self {
        Self {
            counter: 0,
            steps: HashSet::new(),
            root_finishes: Vec::new(),
            normal_finishes: Vec::new(),
            error_path_depth: 0,
        }
    }

    fn fresh_id(&mut self, prefix: &str) -> String {
        loop {
            self.counter += 1;
            let candidate = format!("{prefix}_{}", self.counter);
            if !self.steps.contains(&candidate) {
                return candidate;
            }
        }
    }

    fn unique_step_id(&mut self, preferred: Option<&str>, fallback_prefix: &str) -> String {
        if let Some(name) = preferred {
            if !self.steps.contains(name) {
                return name.to_string();
            }
            let mut n = 2usize;
            loop {
                let candidate = format!("{name}__{n}");
                if !self.steps.contains(&candidate) {
                    return candidate;
                }
                n += 1;
            }
        }
        self.fresh_id(fallback_prefix)
    }

    fn emit_finish(&mut self) {
        let id = self.fresh_id("finish");
        self.steps.insert(id.clone());
        if self.error_path_depth == 0 {
            self.normal_finishes.push(id.clone());
        }
        self.root_finishes.push(id);
    }

    fn reserve_bind_step(&mut self, bind_step_id: &str) {
        self.steps.insert(bind_step_id.to_string());
    }
}

#[derive(Clone, Copy)]
enum TargetKind {
    Finish,
    BindAndJoin,
    Join,
}

#[derive(Clone, Copy)]
struct BindingRef<'a> {
    pattern: &'a LetPattern<KExpr>,
    value: &'a Spanned<KExpr>,
}

fn assign_runtime_step_ids(wf: &LispWorkflow) -> RuntimeStepIds {
    let mut alloc = StepIdAlloc::new();
    let mut span_step_ids = HashMap::new();
    let mut span_alt_step_ids = HashMap::new();
    let body = expand(&wf.body);
    {
        let mut out = RtIdMap {
            primary: &mut span_step_ids,
            alt: &mut span_alt_step_ids,
        };
        lower_rt_expr(&mut alloc, &body, None, TargetKind::Finish, &mut out);
    }
    let finish_step_id = alloc
        .normal_finishes
        .last()
        .cloned()
        .or_else(|| alloc.root_finishes.last().cloned());
    let mut finish_alt_step_ids = Vec::new();
    for id in alloc.root_finishes {
        if finish_step_id.as_deref() != Some(id.as_str()) && !finish_alt_step_ids.contains(&id) {
            finish_alt_step_ids.push(id);
        }
    }
    RuntimeStepIds {
        by_node: false,
        span_step_ids,
        span_alt_step_ids,
        finish_step_id,
        finish_alt_step_ids,
    }
}

fn lower_rt_expr(
    alloc: &mut StepIdAlloc,
    expr: &Spanned<KExpr>,
    binding_name: Option<&str>,
    target: TargetKind,
    out: &mut RtIdMap<'_>,
) {
    if !expr.node.is_effectful() {
        if matches!(target, TargetKind::Finish) {
            alloc.emit_finish();
        }
        return;
    }

    match &expr.node {
        KExpr::Let { bindings, body } => {
            let refs: Vec<BindingRef<'_>> = bindings
                .iter()
                .map(|b| BindingRef {
                    pattern: &b.pattern,
                    value: &b.value,
                })
                .collect();
            lower_rt_let_chain(alloc, &refs, body, target, out);
        }
        KExpr::If {
            then_branch,
            else_branch,
            ..
        } => {
            let cond_id = alloc.unique_step_id(binding_name, "cond");
            alloc.steps.insert(cond_id.clone());
            out.record(expr, cond_id);
            lower_rt_expr(alloc, then_branch, None, target, out);
            match else_branch {
                Some(el) => lower_rt_expr(alloc, el, None, target, out),
                None => {
                    if matches!(target, TargetKind::Finish) {
                        alloc.emit_finish();
                    }
                }
            }
        }
        KExpr::Control(Control::Parallel(branches)) => {
            lower_rt_parallel_block(alloc, branches, out);
            if matches!(target, TargetKind::Finish) {
                alloc.emit_finish();
            }
        }
        KExpr::Control(Control::Try { body, handler, .. }) => {
            lower_rt_catch_route(alloc, handler, target, out);
            lower_rt_expr(alloc, body, binding_name, target, out);
        }
        KExpr::Effect(Effect::Fail(e)) => {
            lower_rt_error_step(alloc, expr, e, binding_name, out);
        }
        step if step.is_effect_step() => {
            lower_rt_direct_step(alloc, expr, binding_name, out);
            if matches!(target, TargetKind::Finish) {
                alloc.emit_finish();
            }
        }
        _ => {}
    }
}

fn lower_rt_let_chain(
    alloc: &mut StepIdAlloc,
    bindings: &[BindingRef<'_>],
    body: &Spanned<KExpr>,
    target: TargetKind,
    out: &mut RtIdMap<'_>,
) {
    let Some((first, rest)) = bindings.split_first() else {
        lower_rt_expr(alloc, body, None, target, out);
        return;
    };
    let rhs = first.value;

    if !rhs.node.is_effectful() {
        lower_rt_let_chain(alloc, rest, body, target, out);
        return;
    }

    if let KExpr::Control(Control::Parallel(branches)) = &rhs.node {
        lower_rt_parallel_block(alloc, branches, out);
        lower_rt_let_chain(alloc, rest, body, target, out);
        return;
    }

    if rhs.node.is_effect_step() {
        if matches!(rhs.node, KExpr::Effect(Effect::Fail(_))) {
            lower_rt_expr(alloc, rhs, first.pattern.step_name(), target, out);
            return;
        }
        lower_rt_direct_step(alloc, rhs, first.pattern.step_name(), out);
        lower_rt_let_chain(alloc, rest, body, target, out);
        return;
    }

    if let KExpr::Control(Control::Try {
        body: try_body,
        handler,
        error_var,
    }) = &rhs.node
    {
        let bind_step_id = alloc.unique_step_id(
            super::kernel::try_value_name(first.pattern, &error_var.node),
            "try_val",
        );
        alloc.reserve_bind_step(&bind_step_id);
        lower_rt_let_chain(alloc, rest, body, target, out);
        lower_rt_catch_route_with_cont(alloc, handler, first.pattern, rest, body, target, out);
        lower_rt_expr(alloc, try_body, None, TargetKind::BindAndJoin, out);
        return;
    }

    let bind_step_id = alloc.unique_step_id(first.pattern.step_name(), "bind");
    let arm_target = if matches!(first.pattern, LetPattern::Wildcard) {
        TargetKind::Join
    } else {
        alloc.reserve_bind_step(&bind_step_id);
        TargetKind::BindAndJoin
    };
    lower_rt_expr(alloc, rhs, None, arm_target, out);
    lower_rt_let_chain(alloc, rest, body, target, out);
}

fn lower_rt_parallel_block(
    alloc: &mut StepIdAlloc,
    branches: &[ParallelBinding<KExpr>],
    out: &mut RtIdMap<'_>,
) {
    for br in branches {
        let name = br.name.node.as_str();
        if !br.value.node.is_effectful() {
            continue;
        } else if let Some(step) = super::kernel::single_step_future(br) {
            let failed = alloc.unique_step_id(None, "future_error");
            alloc.reserve_bind_step(&failed);
            lower_rt_direct_step(alloc, step, Some(name), out);
        } else if br.value.node.is_effect_step()
            && !matches!(br.value.node, KExpr::Effect(Effect::Fail(_)))
        {
            lower_rt_direct_step(alloc, &br.value, Some(name), out);
        } else {
            let bind_id = alloc.unique_step_id(super::kernel::branch_value_name(br), "par");
            alloc.reserve_bind_step(&bind_id);
            lower_rt_expr(alloc, &br.value, None, TargetKind::BindAndJoin, out);
        }
    }
}

fn lower_rt_catch_route(
    alloc: &mut StepIdAlloc,
    handler: &Spanned<KExpr>,
    target: TargetKind,
    out: &mut RtIdMap<'_>,
) {
    alloc.error_path_depth += 1;
    caught_error_snapshot(alloc);
    lower_rt_expr(alloc, handler, None, target, out);
    alloc.error_path_depth -= 1;
}

/// The step a catch handler keeps the error it caught in (`lower_handler` in the compiler).
fn caught_error_snapshot(alloc: &mut StepIdAlloc) {
    let id = alloc.unique_step_id(None, "caught_error");
    alloc.reserve_bind_step(&id);
}

#[allow(clippy::too_many_arguments)]
fn lower_rt_catch_route_with_cont(
    alloc: &mut StepIdAlloc,
    handler: &Spanned<KExpr>,
    pattern: &LetPattern<KExpr>,
    rest_bindings: &[BindingRef<'_>],
    body: &Spanned<KExpr>,
    target: TargetKind,
    out: &mut RtIdMap<'_>,
) {
    alloc.error_path_depth += 1;
    caught_error_snapshot(alloc);
    let mut all = Vec::with_capacity(1 + rest_bindings.len());
    all.push(BindingRef {
        pattern,
        value: handler,
    });
    all.extend(rest_bindings.iter().copied());
    lower_rt_let_chain(alloc, &all, body, target, out);
    alloc.error_path_depth -= 1;
}

fn lower_rt_error_step(
    alloc: &mut StepIdAlloc,
    expr: &Spanned<KExpr>,
    e: &ErrorExpr<KExpr>,
    binding_name: Option<&str>,
    out: &mut RtIdMap<'_>,
) {
    let step_id = alloc.unique_step_id(e.id.as_deref().or(binding_name), "error");
    alloc.steps.insert(step_id.clone());
    out.record(expr, step_id);
}

fn lower_rt_direct_step(
    alloc: &mut StepIdAlloc,
    expr: &Spanned<KExpr>,
    binding_name: Option<&str>,
    out: &mut RtIdMap<'_>,
) {
    let step_id = match &expr.node {
        KExpr::Effect(Effect::Agent(a)) => {
            alloc.unique_step_id(a.id.as_deref().or(binding_name), "agent")
        }
        KExpr::Effect(Effect::AiAgent(a)) => {
            let sid = alloc.unique_step_id(a.id.as_deref().or(binding_name), "ai_agent");
            alloc.steps.insert(sid.clone());
            let is_loop = !a.tools.is_empty() || a.memory.is_some() || !a.mcp.is_empty();
            if is_loop {
                for tool_name in a.tools.keys() {
                    let tid = alloc.fresh_id(&format!("{sid}_tool_{tool_name}"));
                    alloc.steps.insert(tid);
                }
            }
            out.record(expr, sid);
            return;
        }
        KExpr::Effect(Effect::EmbedWorkflow(e)) => {
            alloc.unique_step_id(e.id.as_deref().or(binding_name), "embed")
        }
        KExpr::Control(Control::Split(s)) => {
            let sid = alloc.unique_step_id(s.id.as_deref().or(binding_name), "split");
            alloc.steps.insert(sid.clone());
            let mut sub_alloc = StepIdAlloc::new();
            lower_rt_expr(&mut sub_alloc, &s.body, None, TargetKind::Finish, out);
            out.record(expr, sid);
            return;
        }
        KExpr::Control(Control::While(w)) => {
            let sid = alloc.unique_step_id(w.id.as_deref().or(binding_name), "while");
            alloc.steps.insert(sid.clone());
            let mut sub_alloc = StepIdAlloc::new();
            lower_rt_expr(&mut sub_alloc, &w.body, None, TargetKind::Finish, out);
            out.record(expr, sid);
            return;
        }
        KExpr::Await(Await::Delay(d)) => {
            alloc.unique_step_id(d.id.as_deref().or(binding_name), "delay")
        }
        KExpr::Effect(Effect::Journal(j)) => alloc.unique_step_id(
            j.id.as_deref().or(binding_name),
            match j.kind {
                JournalKind::Now => "now",
                _ => "rand",
            },
        ),
        KExpr::Await(Await::WaitForSignal(w)) => {
            let sid = alloc.unique_step_id(w.id.as_deref().or(binding_name), "wait_signal");
            alloc.steps.insert(sid.clone());
            if let Some(ow) = &w.on_wait {
                let mut sub_alloc = StepIdAlloc::new();
                lower_rt_expr(&mut sub_alloc, &ow.body, None, TargetKind::Finish, out);
            }
            out.record(expr, sid);
            return;
        }
        KExpr::Await(Await::WaitForInstances(w)) => {
            alloc.unique_step_id(w.id.as_deref().or(binding_name), "wait_instances")
        }
        KExpr::Effect(Effect::SetState(s)) => {
            alloc.unique_step_id(s.id.as_deref().or(binding_name), "set_state")
        }
        KExpr::Effect(Effect::GetState(g)) => {
            alloc.unique_step_id(g.id.as_deref().or(binding_name), "get_state")
        }
        KExpr::Effect(Effect::Log(l)) => {
            alloc.unique_step_id(l.id.as_deref().or(binding_name), "log")
        }
        KExpr::Effect(Effect::Fail(e)) => {
            lower_rt_error_step(alloc, expr, e, binding_name, out);
            return;
        }
        _ => return,
    };
    alloc.steps.insert(step_id.clone());
    out.record(expr, step_id);
}

// ============================================================================
// Metadata & Detail Builders
// ============================================================================

pub(crate) fn tail_pure_expr(expr: &Expr) -> Option<&Expr> {
    match expr {
        Expr::Let { body, .. } => tail_pure_expr(&body.node),
        Expr::Do(xs) => xs.last().and_then(|last| tail_pure_expr(&last.node)),
        other if !other.is_effectful() => Some(other),
        _ => None,
    }
}

fn tail_pure_span(expr: &Spanned<Expr>) -> Option<Span> {
    match &expr.node {
        Expr::Let { body, .. } => tail_pure_span(body),
        Expr::Do(xs) => xs.last().and_then(tail_pure_span),
        other if !other.is_effectful() => Some(expr.span),
        _ => None,
    }
}

fn let_binding_span(b: &LetBinding) -> Span {
    b.span()
}

fn format_let_pattern_str(pattern: &LetPattern) -> String {
    match pattern {
        LetPattern::Wildcard => "_".to_string(),
        LetPattern::Ident(s) => s.node.clone(),
        LetPattern::Keys { keys, .. } => {
            let ks: Vec<&str> = keys.iter().map(|k| k.node.as_str()).collect();
            format!("{{:keys [{}]}}", ks.join(" "))
        }
        LetPattern::Vector { items, rest } => {
            let mut parts: Vec<String> = items.iter().map(format_let_pattern_str).collect();
            if let Some(r) = rest {
                parts.push("&".to_string());
                parts.push(format_let_pattern_str(r));
            }
            format!("[{}]", parts.join(" "))
        }
    }
}

fn truncate_preview(s: &str, max_chars: usize) -> String {
    let one_line: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max_chars {
        one_line
    } else {
        let mut out: String = one_line.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn build_start_detail(rp: &RunParams) -> FlowNodeDetail {
    let (data_param, input_keys) = match &rp.data {
        DataParam::Wildcard => ("_".to_string(), Vec::new()),
        DataParam::Ident(name) => (name.clone(), vec![name.clone()]),
        DataParam::Destructured { keys, .. } => {
            (format!("{{:keys [{}]}}", keys.join(" ")), keys.clone())
        }
    };
    let ctx_param = rp.ctx.as_ref().map(|c| match c {
        CtxParam::Ident(n) => n.clone(),
        CtxParam::Destructured(keys) => format!("{{:keys [{}]}}", keys.join(" ")),
    });
    FlowNodeDetail::Start {
        data_param,
        input_keys,
        ctx_param,
    }
}

fn format_expr_map(
    wf: &LispWorkflow,
    m: &BTreeMap<String, Spanned<Expr>>,
) -> BTreeMap<String, String> {
    m.iter()
        .map(|(k, v)| (k.clone(), format_expr_in_workflow(wf, &v.node)))
        .collect()
}

fn format_schema_map_values(m: &BTreeMap<String, LispSchemaField>) -> BTreeMap<String, Value> {
    m.iter()
        .map(|(k, v)| (k.clone(), v.to_schema_json()))
        .collect()
}

fn build_workflow_config_summary(wf: &LispWorkflow) -> WorkflowConfigSummary {
    let variables = wf
        .variables
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                VariableSummary {
                    var_type: v.var_type,
                    value: v.value.clone(),
                    description: v.description.clone(),
                },
            )
        })
        .collect();
    let requires = wf
        .requires
        .iter()
        .map(|r| RequireSummary {
            namespace: r.namespace.clone(),
            alias: r.alias.clone(),
            kind: match r.kind {
                RequireKind::RuntaraString => "runtaraString".to_string(),
                RequireKind::RuntaraMath => "runtaraMath".to_string(),
                RequireKind::RuntaraTime => "runtaraTime".to_string(),
                // The language knows a namespace of effects; which of
                // Runtara's it is, its name says.
                RequireKind::Effects if r.namespace == CORE_NAMESPACE => "core".to_string(),
                RequireKind::Effects if r.namespace.starts_with(WORKFLOW_NAMESPACE_PREFIX) => {
                    "workflow".to_string()
                }
                RequireKind::Effects => "agent".to_string(),
            },
        })
        .collect();
    // A header whose settings cannot be read is drawn with none: the
    // workflow's check says what is wrong with it.
    let settings = read_settings(wf).unwrap_or_default();
    WorkflowConfigSummary {
        durable: settings.durable,
        carry_state_forward: settings.carry_state_forward,
        keep_latest_per_label: settings.keep_latest_per_label,
        label_concurrency: settings.label_concurrency,
        label_required: settings.label_required,
        execution_timeout_ms: settings.execution_timeout_ms,
        max_lifetime: settings.max_lifetime.clone(),
        rate_limit_budget_ms: settings.rate_limit_budget_ms,
        inputs: format_schema_map_values(&wf.inputs),
        outputs: format_schema_map_values(&wf.outputs),
        state: format_schema_map_values(&settings.state),
        variables,
        requires,
    }
}

fn build_helper_summaries(
    wf: &LispWorkflow,
    source: Option<&str>,
    line_index: Option<&LineIndex<'_>>,
    nodes: &[FlowNode],
) -> Vec<HelperSummary> {
    let mut called_by_map: HashMap<String, Vec<String>> = HashMap::new();
    for node in nodes {
        for h in &node.calls_helpers {
            let entry = called_by_map.entry(h.clone()).or_default();
            if !entry.contains(&node.id) {
                entry.push(node.id.clone());
            }
        }
    }
    for caller in &wf.helpers {
        let mut direct_callees = Vec::new();
        collect_helper_calls_in_expr(&caller.body.node, false, &mut direct_callees);
        let caller_tag = format!("helper:{}", caller.name.node);
        for callee in direct_callees {
            let entry = called_by_map.entry(callee).or_default();
            if !entry.contains(&caller_tag) {
                entry.push(caller_tag.clone());
            }
        }
    }
    wf.helpers
        .iter()
        .map(|h| {
            let span = match line_index {
                Some(li) => li.span_view(h.span),
                None => SourceSpanView::from_span_fallback(h.span),
            };
            let source_snippet = source.and_then(|src| {
                if h.span.start < h.span.end && h.span.end <= src.len() {
                    src.get(h.span.start..h.span.end).map(str::to_string)
                } else {
                    None
                }
            });
            HelperSummary {
                name: h.name.node.clone(),
                params: h.params.iter().map(|p| p.node.clone()).collect(),
                span,
                source_snippet,
                called_by: called_by_map
                    .remove(h.name.node.as_str())
                    .unwrap_or_default(),
                note: wf.note_at(h.span.start).map(str::to_string),
            }
        })
        .collect()
}

fn build_effect_step_meta(
    wf: &LispWorkflow,
    step: &Spanned<Expr>,
    _id: &str,
) -> (FlowNodeKind, Option<String>, bool, FlowNodeDetail) {
    // A call, or `fail`: the step Runtara makes of it.
    if let Some(node) = step_of_expr(step) {
        return step_meta(wf, &node);
    }
    match &step.node {
        Expr::Split(s) => {
            let syntax = match s.syntax {
                SplitSyntax::Mapv => "mapv",
                SplitSyntax::Pmap => "pmap",
                SplitSyntax::MapIndexed => "mapIndexed",
                SplitSyntax::VecMapIndexed => "vecMapIndexed",
            }
            .to_string();
            let coll = format_expr_in_workflow(wf, &s.collection.node);
            let parallelism = s.parallelism.map(|p| match p {
                Parallelism::Bounded(n) => n.get().to_string(),
                Parallelism::Unlimited => "unlimited".to_string(),
            });
            let sub = format!("for {} in {}", s.item_var.node, truncate_preview(&coll, 30));
            let detail = FlowNodeDetail::Split {
                syntax,
                item_var: s.item_var.node.clone(),
                index_var: s.index_var.as_ref().map(|i| i.node.clone()),
                collection_expr: coll,
                parallelism,
                // The language's mapping form has none of these.
                batch_size: None,
                max_retries: None,
                retry_delay_ms: None,
                timeout_ms: s
                    .timeout_ms
                    .as_deref()
                    .map(|t| format_expr_in_workflow(wf, &t.node)),
                durable: None,
                breakpoint: false,
            };
            (FlowNodeKind::Split, Some(sub), true, detail)
        }
        Expr::Loop(l) => {
            let bindings: Vec<LoopBindingSummary> = l
                .bindings
                .iter()
                .map(|b| LoopBindingSummary {
                    pattern: format_let_pattern_str(&b.pattern),
                    init_expr: format_expr_in_workflow(wf, &b.value.node),
                })
                .collect();
            let sub = format!(
                "loop [{}]",
                bindings
                    .iter()
                    .map(|b| b.pattern.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            let detail = FlowNodeDetail::Loop {
                bindings,
                timeout_ms: l
                    .timeout_ms
                    .as_deref()
                    .map(|t| format_expr_in_workflow(wf, &t.node)),
                durable: None,
                breakpoint: false,
            };
            (
                FlowNodeKind::Loop,
                Some(truncate_preview(&sub, 40)),
                true,
                detail,
            )
        }
        _ => (
            FlowNodeKind::Log,
            None,
            false,
            FlowNodeDetail::Log {
                level: LispLogLevel::Info,
                message: String::new(),
                context: BTreeMap::new(),
                breakpoint: false,
            },
        ),
    }
}

/// The node a step is drawn as.
fn step_meta(
    wf: &LispWorkflow,
    node: &StepNode<Expr>,
) -> (FlowNodeKind, Option<String>, bool, FlowNodeDetail) {
    use super::model::{Await, Effect};
    match node {
        // A recorded value has no node of its own kind: it is drawn as the
        // plain step every other is.
        StepNode::Effect(Effect::Journal(_)) => (
            FlowNodeKind::Log,
            None,
            false,
            FlowNodeDetail::Log {
                level: LispLogLevel::Info,
                message: String::new(),
                context: BTreeMap::new(),
                breakpoint: false,
            },
        ),
        StepNode::Effect(Effect::Agent(a)) => {
            let sub = format!("{}/{}", a.agent_id, a.capability_id);
            let detail = FlowNodeDetail::Agent {
                agent_id: a.agent_id.clone(),
                capability_id: a.capability_id.clone(),
                invoke_alias: a.invoke_alias.clone(),
                connection: a
                    .connection
                    .as_deref()
                    .map(|e| format_expr_in_workflow(wf, &e.node)),
                inputs: format_expr_map(wf, &a.input),
                max_retries: a.max_retries,
                retry_delay_ms: a.retry_delay_ms,
                timeout_ms: a
                    .timeout_ms
                    .as_deref()
                    .map(|e| format_expr_in_workflow(wf, &e.node)),
                durable: a.durable,
                breakpoint: a.breakpoint.unwrap_or(false),
            };
            (FlowNodeKind::Agent, Some(sub), false, detail)
        }
        StepNode::Effect(Effect::AiAgent(a)) => {
            let tools: Vec<AiToolSummary> = a
                .tools
                .iter()
                .map(|(name, t)| match t {
                    LispAiTool::Agent {
                        description,
                        agent_id,
                        capability_id,
                        ..
                    } => AiToolSummary {
                        name: name.clone(),
                        tool_type: "Agent".to_string(),
                        description: description.clone(),
                        target: format!("{agent_id}/{capability_id}"),
                    },
                    LispAiTool::EmbedWorkflow {
                        description,
                        child_workflow_id,
                        ..
                    } => AiToolSummary {
                        name: name.clone(),
                        tool_type: "EmbedWorkflow".to_string(),
                        description: description.clone(),
                        target: child_workflow_id.clone(),
                    },
                    LispAiTool::WaitForSignal { description, .. } => AiToolSummary {
                        name: name.clone(),
                        tool_type: "WaitForSignal".to_string(),
                        description: description.clone(),
                        target: "signal".to_string(),
                    },
                })
                .collect();
            let memory = a.memory.as_ref().map(|m| AiMemorySummary {
                agent_id: m.agent_id.clone(),
                conversation_id: format_expr_in_workflow(wf, &m.conversation_id.node),
                max_messages: m
                    .compaction
                    .as_ref()
                    .and_then(|c| c.max_messages.map(|n| n.get())),
                strategy: m
                    .compaction
                    .as_ref()
                    .and_then(|c| c.strategy.map(|s| s.as_keyword().to_string())),
            });
            let mcp = a
                .mcp
                .iter()
                .map(|(name, m)| AiMcpSummary {
                    name: name.clone(),
                    connection: format_expr_in_workflow(wf, &m.connection.node),
                })
                .collect();
            let model_str = a
                .model
                .as_deref()
                .map(|e| format_expr_in_workflow(wf, &e.node));
            let detail = FlowNodeDetail::AiAgent {
                connection: a
                    .connection
                    .as_deref()
                    .map(|e| format_expr_in_workflow(wf, &e.node)),
                model: model_str.clone(),
                temperature: a
                    .temperature
                    .as_deref()
                    .map(|e| format_expr_in_workflow(wf, &e.node)),
                max_tokens: a
                    .max_tokens
                    .as_deref()
                    .map(|e| format_expr_in_workflow(wf, &e.node)),
                max_iterations: a.max_iterations.map(|n| n.get()),
                system: format_expr_in_workflow(wf, &a.system.node),
                user: format_expr_in_workflow(wf, &a.user.node),
                turn_timeout_ms: a.turn_timeout_ms,
                timeout_ms: a
                    .timeout_ms
                    .as_deref()
                    .map(|e| format_expr_in_workflow(wf, &e.node)),
                max_retries: a.max_retries,
                retry_delay_ms: a.retry_delay_ms,
                output_schema: format_schema_map_values(&a.output_schema),
                tools,
                memory,
                mcp,
                durable: a.durable,
                breakpoint: a.breakpoint.unwrap_or(false),
            };
            (FlowNodeKind::AiAgent, model_str, false, detail)
        }
        StepNode::Effect(Effect::EmbedWorkflow(e)) => {
            let ver = match e.child_version {
                LispChildVersion::Latest => "latest".to_string(),
                LispChildVersion::Specific(v) => v.get().to_string(),
            };
            let sub = format!("{} ({ver})", e.child_workflow_id);
            let detail = FlowNodeDetail::EmbedWorkflow {
                child_workflow_id: e.child_workflow_id.clone(),
                child_version: ver,
                invoke_alias: e.invoke_alias.clone(),
                inputs: format_expr_map(wf, &e.input),
                max_retries: e.max_retries,
                retry_delay_ms: e.retry_delay_ms,
                timeout_ms: e
                    .timeout_ms
                    .as_deref()
                    .map(|t| format_expr_in_workflow(wf, &t.node)),
                durable: e.durable,
                breakpoint: e.breakpoint.unwrap_or(false),
            };
            (FlowNodeKind::EmbedWorkflow, Some(sub), false, detail)
        }
        StepNode::Await(Await::Delay(d)) => {
            let dur = format_expr_in_workflow(wf, &d.duration_ms.node);
            let sub = format!("{dur} ms");
            let detail = FlowNodeDetail::Delay {
                duration_ms: dur,
                breakpoint: d.breakpoint.unwrap_or(false),
            };
            (FlowNodeKind::Delay, Some(sub), false, detail)
        }
        StepNode::Await(Await::WaitForSignal(w)) => {
            let is_container = w.on_wait.is_some();
            let sub = w.action.as_ref().and_then(|a| a.key.clone()).or_else(|| {
                w.on_wait
                    .as_ref()
                    .map(|ow| format!("on-wait: {}", ow.signal_var.node))
            });
            let detail = FlowNodeDetail::WaitForSignal {
                timeout_ms: w
                    .timeout_ms
                    .as_deref()
                    .map(|t| format_expr_in_workflow(wf, &t.node)),
                response_schema: format_schema_map_values(&w.response_schema),
                action_key: w.action.as_ref().and_then(|a| a.key.clone()),
                action_correlation: w
                    .action
                    .as_ref()
                    .map(|a| format_expr_map(wf, &a.correlation))
                    .unwrap_or_default(),
                action_context: w
                    .action
                    .as_ref()
                    .map(|a| format_expr_map(wf, &a.context))
                    .unwrap_or_default(),
                on_wait_signal_var: w.on_wait.as_ref().map(|ow| ow.signal_var.node.clone()),
                breakpoint: w.breakpoint.unwrap_or(false),
            };
            (FlowNodeKind::WaitForSignal, sub, is_container, detail)
        }
        StepNode::Await(Await::WaitForInstances(w)) => {
            let mode = w.mode.as_str().to_string();
            let detail = FlowNodeDetail::WaitForInstances {
                instance_ids: format_expr_in_workflow(wf, &w.instance_ids.node),
                mode: mode.clone(),
                deadline_ms: w
                    .deadline_ms
                    .as_deref()
                    .map(|d| format_expr_in_workflow(wf, &d.node)),
                breakpoint: w.breakpoint.unwrap_or(false),
            };
            (FlowNodeKind::WaitForInstances, Some(mode), false, detail)
        }
        StepNode::Effect(Effect::SetState(s)) => {
            let keys: Vec<&str> = s.values.keys().map(String::as_str).collect();
            let sub = if keys.is_empty() {
                None
            } else {
                Some(keys.join(", "))
            };
            let detail = FlowNodeDetail::SetState {
                values: format_expr_map(wf, &s.values),
                breakpoint: s.breakpoint.unwrap_or(false),
            };
            (FlowNodeKind::SetState, sub, false, detail)
        }
        StepNode::Effect(Effect::GetState(g)) => (
            FlowNodeKind::GetState,
            None,
            false,
            FlowNodeDetail::GetState {
                breakpoint: g.breakpoint.unwrap_or(false),
            },
        ),
        StepNode::Effect(Effect::Log(l)) => {
            let msg = format_expr_in_workflow(wf, &l.message.node);
            let sub = Some(format!(
                "[{}] {}",
                l.level.as_str(),
                truncate_preview(&msg, 32)
            ));
            let detail = FlowNodeDetail::Log {
                level: l.level,
                message: msg,
                context: format_expr_map(wf, &l.context),
                breakpoint: l.breakpoint.unwrap_or(false),
            };
            (FlowNodeKind::Log, sub, false, detail)
        }
        StepNode::Effect(Effect::Fail(e)) => {
            let msg = format_expr_in_workflow(wf, &e.message.node);
            let detail = FlowNodeDetail::Error {
                category: e.category,
                code: e.code.clone(),
                message: msg,
                severity: e.severity,
                context: format_expr_map(wf, &e.context),
                breakpoint: e.breakpoint.unwrap_or(false),
            };
            (FlowNodeKind::Error, Some(e.code.clone()), false, detail)
        }
    }
}

/// Resolve a synthetic `merge:N` node ID to the `FlowNode.id` of its owning branch container (`If`/`Case`/`Cond`).
pub(crate) fn resolve_merge_owner(wf: &LispWorkflow, merge_id: &str) -> Option<String> {
    let view = project_flow_graph(wf, None);
    view.nodes.into_iter().find_map(|n| {
        if n.id == merge_id
            && let FlowNodeDetail::Merge { branch_owner_id } = n.detail
        {
            Some(branch_owner_id)
        } else {
            None
        }
    })
}

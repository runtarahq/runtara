// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Enriched visual canvas projection (`FlowGraphView` + `LayoutSidecar`),
//! `runtime_step_id` parity with `direct_wasm/lisp_lower.rs`, span-to-node lookup,
//! and typed UI edits that round-trip cleanly back to canonical Runtara Lisp source.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{ErrorCategory, ErrorSeverity, LabelConcurrency};

use runtara_lisp::ast::*;

use super::model::*;
use super::read::{on_wait_of, step_of_expr};
use super::settings::read_settings;
use super::visual_specs::{ConditionSpec, ReturnPayloadSpec};
use super::{CORE_NAMESPACE, StepKind, WORKFLOW_NAMESPACE_PREFIX, step_of};
use runtara_lisp::node_ids::{NodeIdMap, NodeIdOptions};
use runtara_lisp::span::{Diagnostic, LineIndex, SourceSpanView, Span, Spanned};
use runtara_lisp_analysis::dataflow::{
    DataFlowAnalysis, DataFlowEdge, DataFlowRead, StateAccess, StateEffects,
    analyze_dataflow_with_state, collect_helper_calls_in_expr, project_dataflow_edges,
};
use runtara_lisp_analysis::format::format_spanned_expr_in_workflow;

fn default_true() -> bool {
    true
}

/// The state a run keeps across its steps: `wf/set-state` writes the keys of the map it
/// is given, and `wf/get-state` reads it all.
struct RunState;

impl StateEffects for RunState {
    fn state_access(&self, call: &EffectCallExpr) -> Option<StateAccess> {
        if call.namespace != "runtara.core" {
            return None;
        }
        match call.member.as_str() {
            "set-state" => Some(StateAccess::Writes(
                match call.args.first().map(|a| &a.node) {
                    Some(Expr::Map(entries)) => entries
                        .iter()
                        .map(|(key, _)| key.node.as_str().to_string())
                        .collect(),
                    _ => Vec::new(),
                },
            )),
            "get-state" => Some(StateAccess::Reads),
            _ => None,
        }
    }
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
    /// Expand pure `(try ...)` and `(mapv ...)` / `(pmap ...)` / `(map-indexed ...)` forms
    /// whose bodies call a `defn-` helper that can `(fail ...)` (default: false).
    #[serde(default)]
    pub expand_pure_control_flow: bool,
}

impl Default for FlowProjectionOptions {
    fn default() -> Self {
        Self {
            include_pure_bindings: true,
            include_helpers: true,
            expand_pure_control_flow: false,
        }
    }
}

/// All 20 node kinds projected onto the structured DSL 4.0 Studio canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "PascalCase")]
pub enum FlowNodeKind {
    Start,
    Finish,
    Binding,
    Agent,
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

/// Summary of one `cond` arm.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CondArmSummary {
    pub test_expr: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition_spec: Option<ConditionSpec>,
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
    Finish {
        return_expr: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        return_spec: Option<ReturnPayloadSpec>,
    },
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assignee: Option<String>,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        include_meta: Option<bool>,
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
    If {
        cond_expr: String,
        has_else: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        condition_spec: Option<ConditionSpec>,
    },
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

/// Pure return expression of a container or branch slot (e.g. a `try` catch fallback map).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SlotReturnView {
    pub expr_source: String,
    pub span: SourceSpanView,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<DataFlowRead>,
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
    /// Whether the author named this construct (`:id`, `:name`, or `let` binding name).
    pub named: bool,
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
    /// Pure non-`nil` return expressions for slots of this container or branch node.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub slot_returns: BTreeMap<String, SlotReturnView>,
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
    /// True when calling this helper can raise an uncaught `(fail ...)` (directly or transitively).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_fail: bool,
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
    /// `:on-upgrade`: what a run does when it is moved onto a newer version
    /// and a step needs a decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_upgrade: Option<crate::OnUpgrade>,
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
    let id_map = NodeIdMap::build_with_options(
        wf,
        NodeIdOptions {
            expand_pure_control_flow: options.expand_pure_control_flow,
        },
    );
    let df = analyze_dataflow_with_state(wf, &id_map, &RunState);
    let line_index = source.map(LineIndex::new);

    let mut builder = FlowBuilder {
        wf,
        source,
        line_index: line_index.as_ref(),
        sidecar,
        options,
        id_map: &id_map,
        df: &df,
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
        true,
        FlowNodeKind::Start,
        &wf.name,
        wf.namespace.clone(),
        wf.run_params.span,
        None,
        None,
        false,
        Vec::new(),
        BTreeMap::new(),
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
    let tail_pure = tail_pure_spanned(&wf.body, |e| !builder.is_expanded(e));
    let finish_span = tail_pure.map(|s| s.span).unwrap_or_default();
    let return_expr = tail_pure
        .map(|e| format_spanned_expr_in_workflow(wf, e))
        .unwrap_or_else(|| "nil".to_string());
    let return_spec = tail_pure
        .map(|e| ReturnPayloadSpec::from_expr(wf, e))
        .or_else(|| {
            Some(ReturnPayloadSpec::Raw {
                expr: return_expr.clone(),
            })
        });
    builder.add_node(
        finish_id.clone(),
        None,
        Vec::new(),
        false,
        FlowNodeKind::Finish,
        "Output",
        None,
        finish_span,
        None,
        None,
        false,
        Vec::new(),
        BTreeMap::new(),
        FlowNodeDetail::Finish {
            return_expr,
            return_spec,
        },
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

/// Attach `Diagnostic.node_id` and `Diagnostic.related[i].node_id` using
/// deepest enclosing span matching against `nodes`.
pub fn attach_diagnostic_node_ids(diagnostics: &mut [Diagnostic], nodes: &[FlowNode]) {
    for d in diagnostics {
        d.node_id = find_node_at_span(nodes, d.span.start, d.span.end).map(|n| n.id.clone());
        for rel in &mut d.related {
            if rel.node_id.is_none() {
                rel.node_id =
                    find_node_at_span(nodes, rel.span.start, rel.span.end).map(|n| n.id.clone());
            }
        }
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
    fn is_expanded(&self, expr: &Expr) -> bool {
        if self.options.expand_pure_control_flow {
            expr.has_expandable_control_flow()
        } else {
            expr.has_flow_nodes()
        }
    }

    fn slot_return(
        &self,
        container_id: &str,
        slot: &str,
        expr: &Spanned<Expr>,
    ) -> Option<SlotReturnView> {
        let tail = tail_pure_spanned(expr, |e| !self.is_expanded(e))?;
        if matches!(tail.node, Expr::Nil) {
            return None;
        }
        let reads = self
            .df
            .slot_reads_by_node
            .get(container_id)
            .and_then(|m| m.get(slot))
            .cloned()
            .unwrap_or_default();
        Some(SlotReturnView {
            expr_source: format_spanned_expr_in_workflow(self.wf, tail),
            span: self.span_view(tail.span),
            reads,
        })
    }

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
        named: bool,
        kind: FlowNodeKind,
        label: &str,
        subtitle: Option<String>,
        span: Span,
        parent_id: Option<String>,
        slot: Option<String>,
        is_container: bool,
        children: Vec<String>,
        slot_returns: BTreeMap<String, SlotReturnView>,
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
            named,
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
            slot_returns,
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

    /// A conditional (`if` and the forms that mean one: `when`, `if-not`,
    /// `if-let` ...) as an `if` node, its branches in its two slots.
    #[allow(clippy::too_many_arguments)]
    fn visit_conditional(
        &mut self,
        spanned: &Spanned<Expr>,
        binding_name: Option<&str>,
        preds: &[IncomingEdge],
        parent_id: Option<&str>,
        slot: Option<&str>,
        cond_str: String,
        then_branch: &Spanned<Expr>,
        else_branch: Option<&Spanned<Expr>>,
    ) -> Vec<IncomingEdge> {
        let if_id = self
            .id_map
            .expr_node_ids
            .get(&spanned.id)
            .cloned()
            .unwrap_or_else(|| "if".to_string());
        // A conditional is no step of the run.
        let (rt_id, alt_rt_ids) = (None, Vec::new());
        let named = self.id_map.is_named(&if_id);
        let label = binding_name
            .map(str::to_string)
            .unwrap_or_else(|| if_id.clone());
        let mut slot_returns = BTreeMap::new();
        if let Some(ret) = self.slot_return(&if_id, "then", then_branch) {
            slot_returns.insert("then".to_string(), ret);
        }
        if let Some(el) = else_branch
            && let Some(ret) = self.slot_return(&if_id, "else", el)
        {
            slot_returns.insert("else".to_string(), ret);
        }
        let condition_spec = match &spanned.node {
            Expr::If { cond, .. } | Expr::When { cond, .. } => {
                Some(ConditionSpec::from_expr(self.wf, cond))
            }
            _ => Some(ConditionSpec::Raw {
                expr: cond_str.clone(),
            }),
        };
        let node_idx = self.nodes.len();
        self.add_node(
            if_id.clone(),
            rt_id,
            alt_rt_ids,
            named,
            FlowNodeKind::If,
            &label,
            Some(truncate_preview(&cond_str, 48)),
            spanned.span,
            parent_id.map(str::to_string),
            slot.map(str::to_string),
            false,
            Vec::new(),
            slot_returns,
            FlowNodeDetail::If {
                cond_expr: cond_str,
                has_else: else_branch.is_some(),
                condition_spec,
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
        let mut exits = self.visit(then_branch, None, &[then_pred], Some(&if_id), Some("then"));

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

    /// The value an `if-let` or `when-let` tests, visited where it holds a
    /// step: it runs before the test.
    fn visit_tested_binding(
        &mut self,
        binding: &LetBinding,
        preds: &[IncomingEdge],
        parent_id: Option<&str>,
        slot: Option<&str>,
    ) -> Vec<IncomingEdge> {
        if self.is_expanded(&binding.value.node) {
            self.visit(
                &binding.value,
                binding.pattern.step_name(),
                preds,
                parent_id,
                slot,
            )
        } else {
            preds.to_vec()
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
                    if let Some(node_id) = self.id_map.let_binding_ids.get(&b.value.id) {
                        let node_id = node_id.clone();
                        let named = self.id_map.is_named(&node_id);
                        let binding_span = let_binding_span(b);
                        let expr_preview = format_spanned_expr_in_workflow(self.wf, &b.value);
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
                                named,
                                FlowNodeKind::Binding,
                                &label,
                                Some(truncate_preview(&expr_preview, 48)),
                                binding_span,
                                parent_id.map(str::to_string),
                                slot.map(str::to_string),
                                false,
                                Vec::new(),
                                BTreeMap::new(),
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
                    } else {
                        cur_preds = self.visit(&b.value, b_name, &cur_preds, parent_id, slot);
                    }
                    for def in b.pattern.default_exprs() {
                        if def.node.is_effectful() {
                            cur_preds = self.visit(def, None, &cur_preds, parent_id, slot);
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
                    .get(&spanned.id)
                    .cloned()
                    .unwrap_or_else(|| "parallel".to_string());
                let before_idx = self.nodes.len();
                let mut branch_summaries = Vec::with_capacity(branches.len());
                let mut slot_returns = BTreeMap::new();

                for br in branches {
                    branch_summaries.push(ParallelBranchSummary {
                        name: br.name.node.clone(),
                        is_pure: !br.value.node.is_effectful(),
                    });
                    let br_slot = format!("branch:{}", br.name.node);
                    if let Some(ret) = self.slot_return(&par_id, &br_slot, &br.value) {
                        slot_returns.insert(br_slot.clone(), ret);
                    }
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
                let named = self.id_map.is_named(&par_id);
                let label = binding_name
                    .map(str::to_string)
                    .unwrap_or_else(|| par_id.clone());
                let detail = FlowNodeDetail::Parallel {
                    branches: branch_summaries,
                };
                self.add_node_at(
                    before_idx,
                    par_id.clone(),
                    None,
                    Vec::new(),
                    named,
                    FlowNodeKind::Parallel,
                    &label,
                    Some(format!("{} branches", branches.len())),
                    spanned.span,
                    parent_id.map(str::to_string),
                    slot.map(str::to_string),
                    true,
                    children,
                    slot_returns,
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
                let cond_str = format_spanned_expr_in_workflow(self.wf, cond);
                self.visit_conditional(
                    spanned,
                    binding_name,
                    preds,
                    parent_id,
                    slot,
                    cond_str,
                    then_branch,
                    else_branch.as_deref(),
                )
            }
            Expr::When { cond, body } => {
                let cond_str = format_spanned_expr_in_workflow(self.wf, cond);
                self.visit_conditional(
                    spanned,
                    binding_name,
                    preds,
                    parent_id,
                    slot,
                    cond_str,
                    body,
                    None,
                )
            }
            Expr::WhenNot { cond, body } => {
                let cond_str = format!("(not {})", format_spanned_expr_in_workflow(self.wf, cond));
                self.visit_conditional(
                    spanned,
                    binding_name,
                    preds,
                    parent_id,
                    slot,
                    cond_str,
                    body,
                    None,
                )
            }
            Expr::IfNot {
                cond,
                then_branch,
                else_branch,
            } => {
                let cond_str = format!("(not {})", format_spanned_expr_in_workflow(self.wf, cond));
                self.visit_conditional(
                    spanned,
                    binding_name,
                    preds,
                    parent_id,
                    slot,
                    cond_str,
                    then_branch,
                    else_branch.as_deref(),
                )
            }
            Expr::IfLet {
                binding,
                then_branch,
                else_branch,
            } => {
                let preds = self.visit_tested_binding(binding, preds, parent_id, slot);
                let cond_str = tested_binding_str(self.wf, binding);
                self.visit_conditional(
                    spanned,
                    binding_name,
                    &preds,
                    parent_id,
                    slot,
                    cond_str,
                    then_branch,
                    else_branch.as_deref(),
                )
            }
            Expr::WhenLet { binding, body } => {
                let preds = self.visit_tested_binding(binding, preds, parent_id, slot);
                let cond_str = tested_binding_str(self.wf, binding);
                self.visit_conditional(
                    spanned,
                    binding_name,
                    &preds,
                    parent_id,
                    slot,
                    cond_str,
                    body,
                    None,
                )
            }
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                let case_id = self
                    .id_map
                    .expr_node_ids
                    .get(&spanned.id)
                    .cloned()
                    .unwrap_or_else(|| "case".to_string());
                // A conditional is no step of the run.
                let (rt_id, alt_rt_ids) = (None, Vec::new());
                let named = self.id_map.is_named(&case_id);
                let scrut_str = format_spanned_expr_in_workflow(self.wf, scrutinee);
                let label = binding_name
                    .map(str::to_string)
                    .unwrap_or_else(|| case_id.clone());
                let arm_summaries = arms
                    .iter()
                    .map(|(lit, _)| CaseArmSummary {
                        match_value: lit.node.to_json(),
                    })
                    .collect();
                let mut slot_returns = BTreeMap::new();
                for (idx, (_, arm)) in arms.iter().enumerate() {
                    let arm_slot = format!("arm:{idx}");
                    if let Some(ret) = self.slot_return(&case_id, &arm_slot, arm) {
                        slot_returns.insert(arm_slot, ret);
                    }
                }
                if let Some(el) = else_branch
                    && let Some(ret) = self.slot_return(&case_id, "else", el)
                {
                    slot_returns.insert("else".to_string(), ret);
                }
                let node_idx = self.nodes.len();
                self.add_node(
                    case_id.clone(),
                    rt_id,
                    alt_rt_ids,
                    named,
                    FlowNodeKind::Case,
                    &label,
                    Some(truncate_preview(&scrut_str, 48)),
                    spanned.span,
                    parent_id.map(str::to_string),
                    slot.map(str::to_string),
                    false,
                    Vec::new(),
                    slot_returns,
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
                    .get(&spanned.id)
                    .cloned()
                    .unwrap_or_else(|| "cond".to_string());
                // A conditional is no step of the run.
                let (rt_id, alt_rt_ids) = (None, Vec::new());
                let named = self.id_map.is_named(&cond_id);
                let label = binding_name
                    .map(str::to_string)
                    .unwrap_or_else(|| cond_id.clone());
                let arm_summaries = arms
                    .iter()
                    .map(|(t, _)| CondArmSummary {
                        test_expr: format_spanned_expr_in_workflow(self.wf, t),
                        condition_spec: Some(ConditionSpec::from_expr(self.wf, t)),
                    })
                    .collect();
                let mut slot_returns = BTreeMap::new();
                for (idx, (_, arm)) in arms.iter().enumerate() {
                    let arm_slot = format!("arm:{idx}");
                    if let Some(ret) = self.slot_return(&cond_id, &arm_slot, arm) {
                        slot_returns.insert(arm_slot, ret);
                    }
                }
                if let Some(el) = else_branch
                    && let Some(ret) = self.slot_return(&cond_id, "else", el)
                {
                    slot_returns.insert("else".to_string(), ret);
                }
                let node_idx = self.nodes.len();
                self.add_node(
                    cond_id.clone(),
                    rt_id,
                    alt_rt_ids,
                    named,
                    FlowNodeKind::Cond,
                    &label,
                    None,
                    spanned.span,
                    parent_id.map(str::to_string),
                    slot.map(str::to_string),
                    false,
                    Vec::new(),
                    slot_returns,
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
                            &format_spanned_expr_in_workflow(self.wf, test_expr),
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
                error_pattern,
                catch_arms,
                else_branch,
            } => {
                let error_var = format_let_pattern_str(error_pattern);
                let try_id = self
                    .id_map
                    .expr_node_ids
                    .get(&spanned.id)
                    .cloned()
                    .unwrap_or_else(|| "try".to_string());
                let before_idx = self.nodes.len();
                let mut slot_returns = BTreeMap::new();
                if let Some(ret) = self.slot_return(&try_id, "body", body) {
                    slot_returns.insert("body".to_string(), ret);
                }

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
                    if let Some(ret) = self.slot_return(&try_id, &c_slot, handler) {
                        slot_returns.insert(c_slot.clone(), ret);
                    }
                    let cond_str = format_spanned_expr_in_workflow(self.wf, cond_expr);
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
                    if let Some(ret) = self.slot_return(&try_id, "catch:else", el) {
                        slot_returns.insert("catch:else".to_string(), ret);
                    }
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
                        cond_expr: format_spanned_expr_in_workflow(self.wf, c),
                    })
                    .collect();
                let named = self.id_map.is_named(&try_id);
                let label = binding_name
                    .map(str::to_string)
                    .unwrap_or_else(|| try_id.clone());
                self.add_node_at(
                    before_idx,
                    try_id.clone(),
                    None,
                    Vec::new(),
                    named,
                    FlowNodeKind::Try,
                    &label,
                    Some(format!("err: {error_var}")),
                    spanned.span,
                    parent_id.map(str::to_string),
                    slot.map(str::to_string),
                    true,
                    children,
                    slot_returns,
                    FlowNodeDetail::Try {
                        error_var,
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
                let node_id = self.id_map.expr_node_ids.get(&spanned.id);
                // The compiler names every step and every `fail` as the canvas
                // names its node (`runtara_lisp_forms::lower` takes both from
                // `runtara_lisp::node_ids`, and `Hook::fail` reports a reached
                // `fail` under that id).
                let rt_id = node_id.cloned();
                let alt_rt_ids = Vec::new();
                let id = node_id.cloned().unwrap_or_else(|| "step".to_string());
                let explicit_fail_label = fail_label(spanned);
                let named = self.id_map.is_named(&id)
                    || step.step_name().is_some()
                    || explicit_fail_label.is_some();
                let label = match step.step_name() {
                    Some(name) => name.to_string(),
                    None => explicit_fail_label.unwrap_or_else(|| id.clone()),
                };

                // Emit any nested effectful/flow arguments evaluated before this step runs.
                let mut step_preds = preds.to_vec();
                match step {
                    Expr::Split(s) => {
                        if self.is_expanded(&s.collection.node) {
                            step_preds =
                                self.visit(&s.collection, None, &step_preds, parent_id, slot);
                        }
                        if let Some(t) = &s.timeout_ms
                            && self.is_expanded(&t.node)
                        {
                            step_preds = self.visit(t, None, &step_preds, parent_id, slot);
                        }
                    }
                    Expr::Loop(w) => {
                        for b in &w.bindings {
                            if self.is_expanded(&b.value.node) {
                                step_preds =
                                    self.visit(&b.value, None, &step_preds, parent_id, slot);
                            }
                        }
                        if let Some(t) = &w.timeout_ms
                            && self.is_expanded(&t.node)
                        {
                            step_preds = self.visit(t, None, &step_preds, parent_id, slot);
                        }
                    }
                    Expr::Call(call) => {
                        for arg in &call.args {
                            if self.is_expanded(&arg.node) {
                                step_preds = self.visit(arg, None, &step_preds, parent_id, slot);
                            }
                        }
                        for (_, val) in &call.options {
                            if !matches!(val.node, Expr::Fn { .. }) && self.is_expanded(&val.node) {
                                step_preds = self.visit(val, None, &step_preds, parent_id, slot);
                            }
                        }
                    }
                    Expr::PureCall { args, .. } => {
                        for arg in args {
                            if self.is_expanded(&arg.node) {
                                step_preds = self.visit(arg, None, &step_preds, parent_id, slot);
                            }
                        }
                    }
                    _ => {}
                }

                let (kind, subtitle, is_container, detail) =
                    build_effect_step_meta(self.wf, spanned, &id);
                let before_idx = self.nodes.len();
                let mut slot_returns = BTreeMap::new();

                match step {
                    Expr::Split(s) => {
                        if let Some(ret) = self.slot_return(&id, "body", &s.body) {
                            slot_returns.insert("body".to_string(), ret);
                        }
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
                            if exit.from != id || !exit.collapsed_bindings.is_empty() {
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
                        if let Some(ret) = self.slot_return(&id, "body", &w.body) {
                            slot_returns.insert("body".to_string(), ret);
                        }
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
                            if exit.from != id || !exit.collapsed_bindings.is_empty() {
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
                            if let Some(ret) = self.slot_return(&id, "on-wait", on_wait_body) {
                                slot_returns.insert("on-wait".to_string(), ret);
                            }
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
                                if exit.from != id || !exit.collapsed_bindings.is_empty() {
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
                    named,
                    kind,
                    &label,
                    subtitle,
                    spanned.span,
                    parent_id.map(str::to_string),
                    slot.map(str::to_string),
                    is_container,
                    children,
                    slot_returns,
                    detail,
                );
                self.connect(&step_preds, &id);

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
            // Non-durable `mapv` / `pmap` / `map-indexed` expanded for `(fail ...)` or
            // `expand_pure_control_flow` (emitted as a visual `Split` with `runtime_step_id: None`).
            Expr::Coll {
                op,
                params,
                body,
                collection,
                init,
            } if self.id_map.expr_node_ids.contains_key(&spanned.id) => {
                let id = self.id_map.expr_node_ids[&spanned.id].clone();
                let named = self.id_map.is_named(&id);
                let label = binding_name
                    .map(str::to_string)
                    .unwrap_or_else(|| id.clone());
                let mut step_preds = preds.to_vec();
                if let Some(i) = init
                    && self.is_expanded(&i.node)
                {
                    step_preds = self.visit(i, None, &step_preds, parent_id, slot);
                }
                if self.is_expanded(&collection.node) {
                    step_preds = self.visit(collection, None, &step_preds, parent_id, slot);
                }

                let (syntax, item_var, index_var) = match op {
                    CollOp::MapIndexed { vector } => (
                        if *vector {
                            "vecMapIndexed"
                        } else {
                            "mapIndexed"
                        }
                        .to_string(),
                        params
                            .get(1)
                            .map(format_let_pattern_str)
                            .unwrap_or_else(|| "_".to_string()),
                        params.first().map(format_let_pattern_str),
                    ),
                    CollOp::Mapv { lazy } => (
                        if *lazy { "pmap" } else { "mapv" }.to_string(),
                        params
                            .first()
                            .map(format_let_pattern_str)
                            .unwrap_or_else(|| "_".to_string()),
                        None,
                    ),
                    _ => (
                        "mapv".to_string(),
                        params
                            .first()
                            .map(format_let_pattern_str)
                            .unwrap_or_else(|| "_".to_string()),
                        None,
                    ),
                };
                let coll_str = format_spanned_expr_in_workflow(self.wf, collection);
                let sub = format!("for {} in {}", item_var, truncate_preview(&coll_str, 30));
                let detail = FlowNodeDetail::Split {
                    syntax,
                    item_var,
                    index_var,
                    collection_expr: coll_str,
                    parallelism: None,
                    max_retries: None,
                    retry_delay_ms: None,
                    timeout_ms: None,
                    durable: None,
                    breakpoint: false,
                };

                let before_idx = self.nodes.len();
                let mut slot_returns = BTreeMap::new();
                if let Some(ret) = self.slot_return(&id, "body", body) {
                    slot_returns.insert("body".to_string(), ret);
                }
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
                let sub_exits = self.visit(body, None, &[sub_pred], Some(&id), Some("body"));
                for exit in sub_exits {
                    if exit.from != id || !exit.collapsed_bindings.is_empty() {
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

                let children: Vec<String> = self.nodes[before_idx..]
                    .iter()
                    .filter(|n| n.parent_id.as_deref() == Some(id.as_str()))
                    .map(|n| n.id.clone())
                    .collect();

                self.add_node_at(
                    before_idx,
                    id.clone(),
                    None,
                    Vec::new(),
                    named,
                    FlowNodeKind::Split,
                    &label,
                    Some(sub),
                    spanned.span,
                    parent_id.map(str::to_string),
                    slot.map(str::to_string),
                    true,
                    children,
                    slot_returns,
                    detail,
                );
                self.connect(&step_preds, &id);
                vec![IncomingEdge {
                    from: id.clone(),
                    kind: FlowEdgeKind::Next,
                    label: None,
                    insert_anchor: Some(InsertAnchor::AfterNode { after_node_id: id }),
                    collapsed_bindings: Vec::new(),
                }]
            }
            // Descend into pure wrapper expressions in evaluation order so contained effectful
            // calls / flow constructs are emitted in the enclosing container & slot.
            Expr::Vector(items) | Expr::Set(items) | Expr::And(items) | Expr::Or(items)
                if self.is_expanded(expr) =>
            {
                let mut cur_preds = preds.to_vec();
                for item in items {
                    if self.is_expanded(&item.node) {
                        cur_preds = self.visit(item, None, &cur_preds, parent_id, slot);
                    }
                }
                cur_preds
            }
            Expr::Map(entries) if self.is_expanded(expr) => {
                let mut cur_preds = preds.to_vec();
                for (_, val) in entries {
                    if self.is_expanded(&val.node) {
                        cur_preds = self.visit(val, None, &cur_preds, parent_id, slot);
                    }
                }
                cur_preds
            }
            Expr::PureCall { args, .. } | Expr::HelperCall { args, .. }
                if self.is_expanded(expr) =>
            {
                let mut cur_preds = preds.to_vec();
                for arg in args {
                    if self.is_expanded(&arg.node) {
                        cur_preds = self.visit(arg, None, &cur_preds, parent_id, slot);
                    }
                }
                cur_preds
            }
            Expr::KeywordLookup {
                target, default, ..
            } if self.is_expanded(expr) => {
                let mut cur_preds = preds.to_vec();
                if self.is_expanded(&target.node) {
                    cur_preds = self.visit(target, None, &cur_preds, parent_id, slot);
                }
                if let Some(def) = default
                    && self.is_expanded(&def.node)
                {
                    cur_preds = self.visit(def, None, &cur_preds, parent_id, slot);
                }
                cur_preds
            }
            Expr::Coll {
                init, collection, ..
            } if self.is_expanded(expr) => {
                let mut cur_preds = preds.to_vec();
                if let Some(i) = init
                    && self.is_expanded(&i.node)
                {
                    cur_preds = self.visit(i, None, &cur_preds, parent_id, slot);
                }
                if self.is_expanded(&collection.node) {
                    cur_preds = self.visit(collection, None, &cur_preds, parent_id, slot);
                }
                cur_preds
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
        named: bool,
        kind: FlowNodeKind,
        label: &str,
        subtitle: Option<String>,
        span: Span,
        parent_id: Option<String>,
        slot: Option<String>,
        is_container: bool,
        children: Vec<String>,
        slot_returns: BTreeMap<String, SlotReturnView>,
        detail: FlowNodeDetail,
    ) {
        self.add_node(
            id,
            runtime_step_id,
            alt_runtime_step_ids,
            named,
            kind,
            label,
            subtitle,
            span,
            parent_id,
            slot,
            is_container,
            children,
            slot_returns,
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
                false,
                FlowNodeKind::Merge,
                &merge_id,
                None,
                Span::default(),
                parent_id.map(str::to_string),
                slot.map(str::to_string),
                false,
                Vec::new(),
                BTreeMap::new(),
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

/// What a `fail`'s card is called: the `:name` of the error it raises. A
/// `fail` is no step of the run, so this names the card only; the run
/// reports the name in the error. Without one the card keeps its id, which
/// views word by the error's code.
fn fail_label(spanned: &Spanned<Expr>) -> Option<String> {
    let Some(StepNode::Effect(Effect::Fail(error))) = step_of_expr(spanned) else {
        return None;
    };
    error.name.filter(|name| !name.trim().is_empty())
}

pub(crate) fn tail_pure_spanned(
    expr: &Spanned<Expr>,
    is_pure: impl Fn(&Expr) -> bool + Copy,
) -> Option<&Spanned<Expr>> {
    match &expr.node {
        Expr::Let { body, .. } => tail_pure_spanned(body, is_pure),
        Expr::Do(xs) => xs.last().and_then(|last| tail_pure_spanned(last, is_pure)),
        other if is_pure(other) => Some(expr),
        _ => None,
    }
}

/// What an `if-let` or `when-let` tests, as its condition reads:
/// `pattern value`.
fn tested_binding_str(wf: &LispWorkflow, binding: &LetBinding) -> String {
    format!(
        "{} {}",
        format_let_pattern_str(&binding.pattern),
        format_spanned_expr_in_workflow(wf, &binding.value)
    )
}

fn let_binding_span(b: &LetBinding) -> Span {
    b.span()
}

fn format_let_pattern_str(pattern: &LetPattern) -> String {
    match pattern {
        LetPattern::Wildcard(_) => "_".to_string(),
        LetPattern::Ident(s) => s.node.clone(),
        LetPattern::Keys { keys, as_name, .. } => {
            let ks: Vec<&str> = keys.iter().map(|k| k.node.as_str()).collect();
            match as_name {
                Some(a) => format!("{{:keys [{}] :as {}}}", ks.join(" "), a.node),
                None => format!("{{:keys [{}]}}", ks.join(" ")),
            }
        }
        LetPattern::Vector {
            items,
            rest,
            as_name,
            ..
        } => {
            let mut parts: Vec<String> = items.iter().map(format_let_pattern_str).collect();
            if let Some(r) = rest {
                parts.push("&".to_string());
                parts.push(format_let_pattern_str(r));
            }
            if let Some(a) = as_name {
                parts.push(":as".to_string());
                parts.push(a.node.clone());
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
        .map(|(k, v)| (k.clone(), format_spanned_expr_in_workflow(wf, v)))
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
        on_upgrade: settings.on_upgrade,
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
        collect_helper_calls_in_expr(&caller.body.node, &mut direct_callees);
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
                params: h.params.iter().map(format_let_pattern_str).collect(),
                span,
                source_snippet,
                called_by: called_by_map
                    .remove(h.name.node.as_str())
                    .unwrap_or_default(),
                can_fail: h.can_fail_with(&wf.helpers),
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
            let coll = format_spanned_expr_in_workflow(wf, &s.collection);
            let parallelism = s.parallelism.map(|p| match p {
                Parallelism::Bounded(n) => n.get().to_string(),
                Parallelism::Unlimited => "unlimited".to_string(),
            });
            let item_var = format_let_pattern_str(&s.item_pattern);
            let sub = format!("for {} in {}", item_var, truncate_preview(&coll, 30));
            let detail = FlowNodeDetail::Split {
                syntax,
                item_var,
                index_var: s.index_pattern.as_ref().map(format_let_pattern_str),
                collection_expr: coll,
                parallelism,
                // The language's mapping form has none of these.
                max_retries: None,
                retry_delay_ms: None,
                timeout_ms: s
                    .timeout_ms
                    .as_deref()
                    .map(|t| format_spanned_expr_in_workflow(wf, t)),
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
                    init_expr: format_spanned_expr_in_workflow(wf, &b.value),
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
                    .map(|t| format_spanned_expr_in_workflow(wf, t)),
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
                    .map(|e| format_spanned_expr_in_workflow(wf, e)),
                inputs: format_expr_map(wf, &a.input),
                max_retries: a.max_retries,
                retry_delay_ms: a.retry_delay_ms,
                timeout_ms: a
                    .timeout_ms
                    .as_deref()
                    .map(|e| format_spanned_expr_in_workflow(wf, e)),
                durable: a.durable,
                breakpoint: a.breakpoint.unwrap_or(false),
            };
            (FlowNodeKind::Agent, Some(sub), false, detail)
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
                    .map(|t| format_spanned_expr_in_workflow(wf, t)),
                durable: e.durable,
                breakpoint: e.breakpoint.unwrap_or(false),
            };
            (FlowNodeKind::EmbedWorkflow, Some(sub), false, detail)
        }
        StepNode::Await(Await::Delay(d)) => {
            let dur = format_spanned_expr_in_workflow(wf, &d.duration_ms);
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
                    .map(|t| format_spanned_expr_in_workflow(wf, t)),
                message: w
                    .message
                    .as_deref()
                    .map(|m| format_spanned_expr_in_workflow(wf, m)),
                assignee: w
                    .assignee
                    .as_deref()
                    .map(|a| format_spanned_expr_in_workflow(wf, a)),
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
                include_meta: w.include_meta,
                breakpoint: w.breakpoint.unwrap_or(false),
            };
            (FlowNodeKind::WaitForSignal, sub, is_container, detail)
        }
        StepNode::Await(Await::WaitForInstances(w)) => {
            let mode = w.mode.as_str().to_string();
            let detail = FlowNodeDetail::WaitForInstances {
                instance_ids: format_spanned_expr_in_workflow(wf, &w.instance_ids),
                mode: mode.clone(),
                deadline_ms: w
                    .deadline_ms
                    .as_deref()
                    .map(|d| format_spanned_expr_in_workflow(wf, d)),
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
            let msg = format_spanned_expr_in_workflow(wf, &l.message);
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
            let msg = format_spanned_expr_in_workflow(wf, &e.message);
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

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_lisp_analysis::dataflow::DataFlowKind;
    use runtara_lisp_analysis::parse_workflow;

    fn project(src: &str) -> FlowGraphView {
        let wf = parse_workflow(src).expect("parses");
        project_flow_graph_with_options(&wf, Some(src), None, &FlowProjectionOptions::default())
    }

    /// A node's `runtimeStepId` is the compiler's id of its step, wherever the
    /// step stands: the whole of a handler too.
    #[test]
    fn a_node_s_runtime_step_id_is_the_compiler_s() {
        let view = project(
            "(ns demo.t\n  (:require [runtara.core :as wf]))\n\n(defn run [data]\n  (try\n    (fn [] (wf/delay 10))\n    (fn [e] ^{:id \"report\"} (wf/log :error \"failed\"))))\n",
        );
        let ids: Vec<(String, Option<String>)> = view
            .nodes
            .iter()
            .map(|n| (n.id.clone(), n.runtime_step_id.clone()))
            .collect();
        assert_eq!(
            ids,
            [
                ("start".to_string(), None),
                ("try-1".to_string(), None),
                ("delay".to_string(), Some("delay".to_string())),
                ("report".to_string(), Some("report".to_string())),
                ("finish".to_string(), None),
            ]
        );
        assert!(view.nodes.iter().all(|n| n.alt_runtime_step_ids.is_empty()));
        // A reached `fail` is reported by `Hook::fail` under its compiler node id.
        let view = project(
            "(ns demo.t\n  (:require [runtara.core :as wf]))\n\n(defn run [data]\n  (try\n    (fn [] (wf/delay 10))\n    (fn [e] (fail {:code \"X\" :message \"boom\"}))))\n",
        );
        let fail = view
            .nodes
            .iter()
            .find(|n| n.id.starts_with("fail-"))
            .unwrap();
        assert_eq!(fail.runtime_step_id.as_deref(), Some(fail.id.as_str()));
        // Without a `:name` the card keeps its id.
        assert_eq!(fail.label, fail.id);
    }

    /// A `fail`'s card is called by the `:name` of the error it raises, and
    /// carries the compiler's `fail` id as its `runtime_step_id`.
    #[test]
    fn a_fail_s_card_is_called_by_its_error_s_name() {
        let view = project(
            "(ns demo.t\n  (:require [runtara.core :as wf]))\n\n(defn run [data]\n  (if (:ok data)\n    {:ok true}\n    (fail {:id \"step_err_reject\" :name \"Reject unapproved bill\" :code \"REJECTED\" :message \"Not approved\"})))\n",
        );
        let fail = view
            .nodes
            .iter()
            .find(|n| n.id.starts_with("fail-"))
            .unwrap();
        assert_eq!(fail.label, "Reject unapproved bill");
        assert_eq!(fail.runtime_step_id.as_deref(), Some(fail.id.as_str()));
    }

    /// A read of the run's state is drawn from each write that may be the last
    /// before it.
    #[test]
    fn a_state_read_is_drawn_from_its_writes() {
        let view = project(
            r#"(ns demo.state
  (:require [runtara.core :as wf]))

(defn run [data]
  (do
    ^{:id "first"} (wf/set-state {:stage "a" :count 1})
    (if (:again data)
      ^{:id "again"} (wf/set-state {:stage "b"}))
    (let [s ^{:id "read"} (wf/get-state {})]
      s)))
"#,
        );
        let mut state: Vec<(&str, &str, &str)> = view
            .data_flow_edges
            .iter()
            .filter(|e| e.kind == DataFlowKind::State)
            .map(|e| {
                (
                    e.from_node_id.as_str(),
                    e.to_node_id.as_str(),
                    e.binding.as_str(),
                )
            })
            .collect();
        state.sort();
        assert_eq!(
            state,
            [
                ("again", "read", "stage"),
                ("first", "read", "count"),
                ("first", "read", "stage"),
            ]
        );
    }

    #[test]
    fn webshop_erp_sync_projects_all_improvements() {
        let src = r#"(ns workflow.webshop-erp-sync
  (:require [runtara.core :as wf]
            [conversation :as conv]))

(def config
  {:name "Webshop to ERP demo"
   :inputs {}
   :outputs {:processed {:type :integer}
             :synced {:type :integer}
             :failed {:type :integer}
             :priority {:type :integer}
             :totalValue {:type :number}
             :erpUpdates {:type :array}
             :failures {:type :array}}
   :state {:erp {:type :object}
           :failures {:type :object}}})

(defn- mock-webshop-orders []
  [{:orderId "WS-1001" :customer "ACME Corp"
    :items [{:sku "SKU-A" :qty 2 :price 25.5}]}])

(defn- order-total [order]
  (reduce + 0 (mapv (fn [it] (* (:qty it) (:price it))) (:items order))))

(defn- mock-erp-update [doc]
  (let [lines (:lines doc)]
    (when (empty? lines)
      (fail {:category :permanent :code "EMPTY_DOC" :message (str "Order " (:sourceId doc) " has no lines")}))
    {:erpId (str "ERP-" (:sourceId doc))
     :customer (:customer doc)
     :status "synced"
     :lines (count lines)
     :total (:total doc)}))

(defn- priority? [doc]
  (> (:total doc) 200))

(defn run [data]
  (let [fetch-log ^{:id "fetch-orders"} (wf/log :info "Fetching pending orders")
        orders (mock-webshop-orders)
        docs (mapv (fn [o]
                     {:sourceId (:orderId o)
                      :customer (:customer o)
                      :lines (:items o)
                      :total (order-total o)})
                   orders)
        priority-docs (filter priority? docs)
        standard-docs (remove priority? docs)
        priority-log ^{:id "branch"} (wf/log :info (str (count priority-docs) "/" (count standard-docs)))
        results (mapv (fn [doc]
                        (try
                          (fn [] (assoc (mock-erp-update doc)
                                        :orderId (:sourceId doc)
                                        :lane (if (priority? doc) "priority" "standard")
                                        :outcome "synced"))
                          (fn [err] {:orderId (:sourceId doc)
                                     :lane (if (priority? doc) "priority" "standard")
                                     :outcome "failed"
                                     :error (get err :message "unknown error")})))
                      docs)
        synced (filter (fn [r] (= (:outcome r) "synced")) results)
        failures (filter (fn [r] (= (:outcome r) "failed")) results)
        total-value (reduce + 0 (mapv :total docs))
        fail-notices (mapv (fn [f]
                            (try
                              (fn [] (assoc ^{:id "erp-alert"} (conv/reply {:text (str "ALERT: " (:orderId f))
                                                         :replyId (str "alert-" (:orderId f))})
                                    :notified true))
                              (fn [err] {:orderId (:orderId f) :notified false :reason (get err :code "no-conversation")})))
                          failures)
        summary (try
                  (fn [] (assoc ^{:id "summary"} (conv/reply {:text (str "Synced " (count synced))
                                             :replyId "sync-summary"})
                        :notified true))
                  (fn [err] {:notified false :reason (get err :code "no-conversation")}))
        _ ^{:id "notify-status"} (wf/log :info (str "Notified " (count fail-notices) " " (:notified summary)))
        erp-index (zipmap (mapv :erpId synced) synced)]
    ^{:id "save-erp"} (wf/set-state {:erp erp-index
                   :failures (zipmap (mapv :orderId failures) failures)})
    {:processed (count orders)
     :synced (count synced)
     :failed (count failures)
     :priority (count priority-docs)
     :totalValue total-value
     :erpUpdates synced
     :failures failures}))
"#;
        let wf = parse_workflow(src).unwrap();
        let view = project_flow_graph_with_options(
            &wf,
            None,
            None,
            &FlowProjectionOptions {
                include_pure_bindings: true,
                expand_pure_control_flow: false,
                ..FlowProjectionOptions::default()
            },
        );

        let by_id = |id: &str| {
            view.nodes
                .iter()
                .find(|n| n.id == id)
                .unwrap_or_else(|| panic!("missing node `{id}`"))
        };

        // Bug 1: steps nested inside (assoc (conv/reply ...) :notified true) are projected.
        let erp_alert = by_id("erp-alert");
        assert_eq!(erp_alert.kind, FlowNodeKind::Agent);
        assert_eq!(erp_alert.runtime_step_id.as_deref(), Some("erp-alert"));
        assert_eq!(erp_alert.parent_id.as_deref(), Some("try-1"));
        assert_eq!(erp_alert.slot.as_deref(), Some("body"));

        // Bug 2: explicit `:id "summary"` belongs to the conv/reply step, not the outer Try.
        let summary_step = by_id("summary");
        assert_eq!(summary_step.kind, FlowNodeKind::Agent);
        assert_eq!(summary_step.runtime_step_id.as_deref(), Some("summary"));
        let summary_try_id = summary_step.parent_id.as_deref().expect("summary parent");
        let summary_try = by_id(summary_try_id);
        assert_eq!(summary_try.kind, FlowNodeKind::Try);
        assert_eq!(summary_try.runtime_step_id, None);
        assert_ne!(summary_try.id, "summary");

        // Bug 3: Split `fail-notices` emits a closing Join edge from `try-1` back to `fail-notices`.
        assert!(
            view.edges.iter().any(|e| {
                e.from == "try-1" && e.to == "fail-notices" && e.kind == FlowEdgeKind::Join
            }),
            "missing closing join edge on fail-notices: {:?}",
            view.edges
        );

        // Bug 4 + dataflow integrity: no inverted `try-1 -> fail-notices` dataflow edge,
        // no leaked `err`/`f` reads on `fail-notices`, and every dataflow edge endpoint exists.
        let node_ids: std::collections::HashSet<&str> =
            view.nodes.iter().map(|n| n.id.as_str()).collect();
        for edge in &view.data_flow_edges {
            assert!(
                node_ids.contains(edge.from_node_id.as_str()),
                "dangling dataflow from `{}`",
                edge.from_node_id
            );
            assert!(
                node_ids.contains(edge.to_node_id.as_str()),
                "dangling dataflow to `{}`",
                edge.to_node_id
            );
            assert!(
                !(edge.from_node_id == "try-1" && edge.to_node_id == "fail-notices"),
                "unexpected inverted try-1 -> fail-notices dataflow edge: {edge:?}"
            );
        }
        let fail_notices = by_id("fail-notices");
        assert!(
            !fail_notices
                .reads
                .iter()
                .any(|r| r.binding == "err" || r.binding == "f"),
            "fail-notices leaked inner reads: {:?}",
            fail_notices.reads
        );

        // Bug 5: synthetic unnamed Try `try-1` has `named == false` and label == id.
        let try_1 = by_id("try-1");
        assert!(!try_1.named);
        assert_eq!(try_1.label, "try-1");

        // Feature 6: pure fallback maps are exposed in `slot_returns`.
        let try_1_else = try_1
            .slot_returns
            .get("catch:else")
            .expect("try-1 catch:else return");
        assert!(
            try_1_else.expr_source.contains(":notified false"),
            "{}",
            try_1_else.expr_source
        );
        assert!(
            try_1_else.reads.iter().any(|r| r.binding == "err"),
            "try-1 catch:else reads: {:?}",
            try_1_else.reads
        );
        let summary_else = summary_try
            .slot_returns
            .get("catch:else")
            .expect("summary try catch:else return");
        assert!(summary_else.expr_source.contains(":notified false"));

        // Feature 7a: `mock-erp-update` has `can_fail == true`, `priority?` has `can_fail == false`.
        let helper_can_fail = |name: &str| {
            view.helpers
                .iter()
                .find(|h| h.name == name)
                .unwrap_or_else(|| panic!("missing helper `{name}`"))
                .can_fail
        };
        assert!(helper_can_fail("mock-erp-update"));
        assert!(!helper_can_fail("priority?"));
        assert!(!helper_can_fail("order-total"));

        // With `expand_pure_control_flow: true`, `results` expands into a visual Split (no runtimeStepId)
        // containing a Try container.
        let expanded = project_flow_graph_with_options(
            &wf,
            None,
            None,
            &FlowProjectionOptions {
                include_pure_bindings: true,
                expand_pure_control_flow: true,
                ..FlowProjectionOptions::default()
            },
        );
        let results_split = expanded
            .nodes
            .iter()
            .find(|n| n.id == "results")
            .expect("expanded results node");
        assert_eq!(results_split.kind, FlowNodeKind::Split);
        assert_eq!(results_split.runtime_step_id, None);
        let inner_try = expanded
            .nodes
            .iter()
            .find(|n| n.parent_id.as_deref() == Some("results") && n.kind == FlowNodeKind::Try)
            .expect("try inside expanded results");
        assert!(inner_try.slot_returns.contains_key("body"));
        assert!(inner_try.slot_returns.contains_key("catch:else"));

        // Feature 7b: surface syntax preserved for `zipmap` and `remove`.
        let standard_docs = by_id("standard-docs");
        let FlowNodeDetail::Binding { expr_source, .. } = &standard_docs.detail else {
            panic!("expected binding for standard-docs");
        };
        assert!(
            expr_source.contains("(remove priority? docs)"),
            "{expr_source}"
        );

        let erp_index = by_id("erp-index");
        let FlowNodeDetail::Binding { expr_source, .. } = &erp_index.detail else {
            panic!("expected binding for erp-index");
        };
        assert!(
            expr_source.contains("(zipmap (mapv :erpId synced) synced)"),
            "{expr_source}"
        );
        assert!(!expr_source.contains("_s_zip_"), "{expr_source}");

        let save_erp = by_id("save-erp");
        let FlowNodeDetail::SetState { values, .. } = &save_erp.detail else {
            panic!("expected setState for save-erp");
        };
        let failures_val = values.get("failures").expect("failures state value");
        assert!(
            failures_val.contains("(zipmap (mapv :orderId failures) failures)"),
            "{failures_val}"
        );
        assert!(!failures_val.contains("_s_zip_"), "{failures_val}");
    }
}

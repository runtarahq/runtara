// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Typed `UiEdit` AST mutation engine for the DSL 4.0 Studio.
//!
//! Resolves target `node_id`s via [`NodeIdMap::build`] (and `merge:N` owner resolution)
//! before mutating [`LispWorkflow`], then serializes back to canonical source via
//! [`format_workflow`] so visual edits and code edits share one single source of truth.

use std::collections::{BTreeMap, HashSet};
use std::num::{NonZeroU32, NonZeroU64};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{ErrorCategory, ErrorSeverity, LabelConcurrency, WaitForInstancesMode};

use super::ast::*;
use super::dataflow::NodeIdMap;
use super::flow_projection::{InsertAnchor, resolve_merge_owner};
use super::format::format_workflow;
use super::notes::ResolvedRun;
use super::parse::parse_workflow_with_notes;
use super::parse::{
    parse_body_with_requires_and_helpers, parse_child_version_str,
    parse_expr_with_requires_and_helpers, parse_ident_str, parse_let_pattern_str,
    parse_namespace_str, parse_parallelism_str, parse_run_ctx_param_str, parse_run_data_param_str,
    parse_schema_condition_str, parse_workflow,
};
use super::span::{Diagnostic, Span, Spanned};
use super::splice::{SpliceOutcome, splice};

fn deserialize_patch<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RequireSpecInput {
    pub namespace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum MoveDirection {
    Up,
    Down,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum SchemaTarget {
    Inputs,
    Outputs,
    State,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SchemaFieldInput {
    #[serde(rename = "type")]
    pub field_type: DataType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nullable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub example: Option<Value>,
    #[cfg_attr(feature = "utoipa", schema(no_recursion))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Box<SchemaFieldInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "enum")]
    pub enum_values: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration: Option<String>,
    #[cfg_attr(feature = "utoipa", schema(no_recursion))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub properties: Option<BTreeMap<String, SchemaFieldInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible_when: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_when: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct VariableInput {
    #[serde(rename = "type")]
    pub var_type: DataType,
    pub value: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AiMemoryInput {
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
    pub conversation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_messages: Option<u32>,
    /// `"summarize"` | `"sliding-window"`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AiMcpInput {
    pub connection: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "toolType", rename_all = "camelCase")]
pub enum AiToolInput {
    #[serde(rename_all = "camelCase")]
    Agent {
        #[serde(default)]
        description: Option<String>,
        agent_id: String,
        capability_id: String,
        #[serde(default)]
        connection: Option<String>,
        #[serde(default)]
        fixed_inputs: BTreeMap<String, String>,
        #[serde(default)]
        max_retries: Option<u32>,
        #[serde(default)]
        retry_delay_ms: Option<u64>,
        #[serde(default)]
        timeout_ms: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    EmbedWorkflow {
        #[serde(default)]
        description: Option<String>,
        child_workflow_id: String,
        #[serde(default)]
        child_version: Option<String>,
        #[serde(default)]
        fixed_inputs: BTreeMap<String, String>,
        #[serde(default)]
        max_retries: Option<u32>,
        #[serde(default)]
        retry_delay_ms: Option<u64>,
        #[serde(default)]
        timeout_ms: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    WaitForSignal {
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        timeout_ms: Option<String>,
        #[serde(default)]
        response_schema: BTreeMap<String, SchemaFieldInput>,
        #[serde(default)]
        action_key: Option<String>,
        #[serde(default)]
        action_correlation: BTreeMap<String, String>,
        #[serde(default)]
        action_context: BTreeMap<String, String>,
    },
}

/// Structured UI edit operations applied against the Lisp AST without frontend string parsing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum UiEdit {
    // --- Insert / Delete / Reorder ---
    #[serde(rename_all = "camelCase")]
    InsertAt {
        anchor: InsertAnchor,
        #[serde(default)]
        binding_name: Option<String>,
        expr_source: String,
        #[serde(default)]
        ensure_requires: Vec<RequireSpecInput>,
    },
    #[serde(rename_all = "camelCase")]
    DeleteNode { node_id: String },
    #[serde(rename_all = "camelCase")]
    MoveBinding {
        node_id: String,
        direction: MoveDirection,
    },

    // --- Inspector Edits ---
    #[serde(rename_all = "camelCase")]
    UpdateStepConfig {
        node_id: String,
        #[serde(default, deserialize_with = "deserialize_patch")]
        id: Option<Option<String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        name: Option<Option<String>>,
        #[serde(default)]
        breakpoint: Option<bool>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        durable: Option<Option<bool>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        timeout_ms: Option<Option<String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        max_retries: Option<Option<u32>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        retry_delay_ms: Option<Option<u64>>,
        // Delay
        #[serde(default)]
        duration_ms: Option<String>,
        // Log / Error
        #[serde(default)]
        log_level: Option<LispLogLevel>,
        #[serde(default)]
        message: Option<String>,
        #[serde(default)]
        context: Option<BTreeMap<String, String>>,
        #[serde(default)]
        error_category: Option<ErrorCategory>,
        #[serde(default)]
        error_code: Option<String>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        error_severity: Option<Option<ErrorSeverity>>,
        // SetState
        #[serde(default)]
        state_values: Option<BTreeMap<String, String>>,
        // WaitForInstances
        #[serde(default)]
        instance_ids: Option<String>,
        #[serde(default)]
        wait_mode: Option<WaitForInstancesMode>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        deadline_ms: Option<Option<String>>,
        // WaitForSignal
        #[serde(default)]
        response_schema: Option<BTreeMap<String, SchemaFieldInput>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        action_key: Option<Option<String>>,
        #[serde(default)]
        action_correlation: Option<BTreeMap<String, String>>,
        #[serde(default)]
        action_context: Option<BTreeMap<String, String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        on_wait_signal_var: Option<Option<String>>,
        // Split / While convenience
        #[serde(default, deserialize_with = "deserialize_patch")]
        parallelism: Option<Option<String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        batch_size: Option<Option<u32>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        dont_stop_on_failed: Option<Option<bool>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        max_iterations: Option<Option<u32>>,
    },
    #[serde(rename_all = "camelCase")]
    UpdateAgentStep {
        node_id: String,
        #[serde(default, deserialize_with = "deserialize_patch")]
        id: Option<Option<String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        name: Option<Option<String>>,
        #[serde(default)]
        agent_id: Option<String>,
        #[serde(default)]
        capability_id: Option<String>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        connection: Option<Option<String>>,
        #[serde(default)]
        inputs: Option<BTreeMap<String, String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        max_retries: Option<Option<u32>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        retry_delay_ms: Option<Option<u64>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        timeout_ms: Option<Option<String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        durable: Option<Option<bool>>,
        #[serde(default)]
        breakpoint: Option<bool>,
    },
    #[serde(rename_all = "camelCase")]
    UpdateAiAgentStep {
        node_id: String,
        #[serde(default, deserialize_with = "deserialize_patch")]
        id: Option<Option<String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        name: Option<Option<String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        connection: Option<Option<String>>,
        #[serde(default)]
        system: Option<String>,
        #[serde(default)]
        user: Option<String>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        model: Option<Option<String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        temperature: Option<Option<String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        max_tokens: Option<Option<String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        max_iterations: Option<Option<u32>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        max_retries: Option<Option<u32>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        retry_delay_ms: Option<Option<u64>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        timeout_ms: Option<Option<String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        turn_timeout_ms: Option<Option<u64>>,
        #[serde(default)]
        output_schema: Option<BTreeMap<String, SchemaFieldInput>>,
        #[serde(default)]
        tools: Option<BTreeMap<String, AiToolInput>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        memory: Option<Option<AiMemoryInput>>,
        #[serde(default)]
        mcp: Option<BTreeMap<String, AiMcpInput>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        durable: Option<Option<bool>>,
        #[serde(default)]
        breakpoint: Option<bool>,
    },
    #[serde(rename_all = "camelCase")]
    UpdateEmbedStep {
        node_id: String,
        #[serde(default, deserialize_with = "deserialize_patch")]
        id: Option<Option<String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        name: Option<Option<String>>,
        #[serde(default)]
        child_workflow_id: Option<String>,
        #[serde(default)]
        child_version: Option<String>,
        #[serde(default)]
        inputs: Option<BTreeMap<String, String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        max_retries: Option<Option<u32>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        retry_delay_ms: Option<Option<u64>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        timeout_ms: Option<Option<String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        durable: Option<Option<bool>>,
        #[serde(default)]
        breakpoint: Option<bool>,
    },
    #[serde(rename_all = "camelCase")]
    UpdateControlExpr {
        node_id: String,
        // If
        #[serde(default)]
        cond_expr: Option<String>,
        // Case
        #[serde(default)]
        scrutinee_expr: Option<String>,
        #[serde(default)]
        case_match_values: Option<Vec<Value>>,
        // Cond
        #[serde(default)]
        arm_tests: Option<Vec<String>>,
        // Try
        #[serde(default)]
        error_var: Option<String>,
        #[serde(default)]
        catch_conds: Option<Vec<String>>,
        // Parallel
        #[serde(default)]
        branch_names: Option<Vec<String>>,
        // Split
        #[serde(default)]
        item_var: Option<String>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        index_var: Option<Option<String>>,
        #[serde(default)]
        collection_expr: Option<String>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        parallelism: Option<Option<String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        batch_size: Option<Option<u32>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        dont_stop_on_failed: Option<Option<bool>>,
        // While
        #[serde(default)]
        prev_var: Option<String>,
        #[serde(default)]
        condition_expr: Option<String>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        max_iterations: Option<Option<u32>>,
        // Shared Split/While options
        #[serde(default, deserialize_with = "deserialize_patch")]
        id: Option<Option<String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        name: Option<Option<String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        max_retries: Option<Option<u32>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        retry_delay_ms: Option<Option<u64>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        timeout_ms: Option<Option<String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        durable: Option<Option<bool>>,
        #[serde(default)]
        breakpoint: Option<bool>,
        // Arm removal for Cond/Case/Try/If
        #[serde(default)]
        remove_arm_index: Option<usize>,
        #[serde(default)]
        remove_else: Option<bool>,
    },
    #[serde(rename_all = "camelCase")]
    UpdateBindingExpr {
        node_id: String,
        #[serde(default)]
        pattern: Option<String>,
        #[serde(default)]
        expr_source: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    UpdateReturnExpr { expr_source: String },

    // --- Container Refactors ---
    #[serde(rename_all = "camelCase")]
    WrapInIf {
        #[serde(alias = "stepId")]
        node_id: String,
        cond_source: String,
        #[serde(default)]
        else_source: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    WrapInTry {
        node_id: String,
        #[serde(default)]
        error_var: Option<String>,
        #[serde(default)]
        catch_cond_source: Option<String>,
        #[serde(default)]
        catch_handler_source: Option<String>,
        #[serde(default)]
        else_source: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    WrapInSplit {
        node_id: String,
        collection_source: String,
        #[serde(default)]
        item_var: Option<String>,
        #[serde(default)]
        index_var: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    WrapInWhile {
        node_id: String,
        condition_source: String,
        #[serde(default)]
        prev_var: Option<String>,
        #[serde(default)]
        index_var: Option<String>,
        #[serde(default)]
        max_iterations: Option<u32>,
    },
    #[serde(rename_all = "camelCase")]
    WrapInParallel {
        node_id: String,
        #[serde(default)]
        branch_name: Option<String>,
        #[serde(default)]
        second_branch_name: Option<String>,
        #[serde(default)]
        second_branch_source: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    UnwrapContainer {
        node_id: String,
        #[serde(default)]
        keep_slot: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    AddParallelBranch {
        node_id: String,
        branch_name: String,
        #[serde(default)]
        expr_source: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    RemoveParallelBranch {
        node_id: String,
        branch_name: String,
    },
    #[serde(rename_all = "camelCase")]
    AddCondArm {
        node_id: String,
        #[serde(default)]
        test_source: Option<String>,
        #[serde(default)]
        body_source: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    AddCaseArm {
        node_id: String,
        #[serde(default)]
        match_value: Option<Value>,
        #[serde(default)]
        body_source: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    AddTryCatchArm {
        node_id: String,
        #[serde(default)]
        cond_source: Option<String>,
        #[serde(default)]
        handler_source: Option<String>,
    },

    // --- Workflow Config & Helpers ---
    #[serde(rename_all = "camelCase")]
    UpdateWorkflowConfig {
        #[serde(default)]
        namespace: Option<String>,
        #[serde(default)]
        name: Option<String>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        description: Option<Option<String>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        durable: Option<Option<bool>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        carry_state_forward: Option<Option<bool>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        keep_latest_per_label: Option<Option<bool>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        label_concurrency: Option<Option<LabelConcurrency>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        label_required: Option<Option<bool>>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        execution_timeout_ms: Option<Option<u64>>,
        #[serde(default)]
        rate_limit_budget_ms: Option<u64>,
        #[serde(default)]
        data_param: Option<String>,
        #[serde(default, deserialize_with = "deserialize_patch")]
        ctx_param: Option<Option<String>>,
    },
    #[serde(rename_all = "camelCase")]
    UpsertSchemaField {
        target: SchemaTarget,
        field_name: String,
        #[serde(default)]
        previous_name: Option<String>,
        field: SchemaFieldInput,
    },
    #[serde(rename_all = "camelCase")]
    DeleteSchemaField {
        target: SchemaTarget,
        field_name: String,
    },
    #[serde(rename_all = "camelCase")]
    UpsertVariable {
        name: String,
        #[serde(default)]
        previous_name: Option<String>,
        variable: VariableInput,
    },
    #[serde(rename_all = "camelCase")]
    DeleteVariable { name: String },
    #[serde(rename_all = "camelCase")]
    UpsertHelper {
        name: String,
        #[serde(default)]
        previous_name: Option<String>,
        params: Vec<String>,
        body_source: String,
    },
    #[serde(rename_all = "camelCase")]
    DeleteHelper { name: String },

    // --- Legacy Compatibility Variants (delegating to generalized handlers) ---
    #[serde(rename_all = "camelCase")]
    SetStepName {
        step_id: String,
        #[serde(default)]
        name: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    SetBreakpoint { step_id: String, breakpoint: bool },
    #[serde(rename_all = "camelCase")]
    SetTimeoutMs {
        step_id: String,
        #[serde(default)]
        timeout_ms: Option<u64>,
    },
    #[serde(rename_all = "camelCase")]
    InsertAfter {
        after_step_id: String,
        binding_name: String,
        expr_source: String,
    },
    #[serde(rename_all = "camelCase")]
    DeleteStep { step_id: String },

    // --- Notes ---
    /// Write, replace or (with `text: None` or empty) remove the note of a node: the comment
    /// above its construct. `node_id` is a flow node id, `"start"` for the workflow's own note,
    /// or `"helper:<name>"` for a helper.
    #[serde(rename_all = "camelCase")]
    SetNote {
        node_id: String,
        #[serde(default)]
        text: Option<String>,
    },
}

/// Parse `source`, apply a typed [`UiEdit`], and return the source with only the forms the edit
/// changed re-rendered and spliced in. Text outside them, comments included, stays as it was.
pub fn apply_ui_edit(source: &str, edit: UiEdit) -> Result<String, Diagnostic> {
    apply_ui_edit_with_outcome(source, edit).map(|(text, _)| text)
}

/// [`apply_ui_edit`], also saying whether the result was spliced or had to be fully formatted.
pub(crate) fn apply_ui_edit_with_outcome(
    source: &str,
    edit: UiEdit,
) -> Result<(String, SpliceOutcome), Diagnostic> {
    let set_note_edit = match &edit {
        UiEdit::SetNote { node_id, text } => Some((node_id.clone(), text.clone())),
        _ => None,
    };
    let EditedTree { old, runs, new } = edit_tree(source, edit)?;
    if let Some((node_id, text)) = set_note_edit {
        let target = note_target(&old, &node_id)?;
        let text = text.filter(|t| !t.trim().is_empty());
        if let Some(spliced) = splice_note(source, &runs, &old, &new, target, text.as_deref()) {
            return Ok((spliced, SpliceOutcome::Spliced));
        }
    }
    Ok(splice(source, &runs, &old, &new))
}

/// A source's tree before and after an edit, with where its notes' comments are.
pub(crate) struct EditedTree {
    pub old: LispWorkflow,
    pub runs: Vec<ResolvedRun>,
    pub new: LispWorkflow,
}

/// Apply `edit` to the tree of `source`, carrying notes: a note follows its construct, a
/// container's note moves onto the construct that takes its place, and a removed construct's
/// note goes with it.
pub(crate) fn edit_tree(source: &str, edit: UiEdit) -> Result<EditedTree, Diagnostic> {
    let (old, runs) = parse_workflow_with_notes(source)?;
    let mut wf = old.clone();

    // A container's note moves onto the construct that takes its place.
    let unwrapped = match &edit {
        UiEdit::UnwrapContainer { node_id, .. } => {
            resolve_target_path(&wf, node_id).ok().and_then(|path| {
                let key = expr_at_path_mut(&mut wf.body, &path)?.span.start;
                Some((path, key))
            })
        }
        _ => None,
    };

    let base = source.len() + 1;
    // Sugar written in the edit's fragments is recorded like the source's, so it prints as
    // written too; fragment spans start past the source, so they never meet an original key.
    let (applied, fragments) = super::parse::recording_surface(|| {
        super::lexer::with_span_base(base, || apply_edit_to_workflow(&mut wf, edit))
    });
    applied.map_err(|mut d| {
        if d.span.start >= base {
            d.span.start -= base;
            d.span.end = d.span.end.saturating_sub(base);
        }
        d
    })?;
    for (key, forms) in fragments.0 {
        wf.surface.0.entry(key).or_default().extend(forms);
    }

    let anchors = super::format::note_anchors(&wf);
    if let Some((path, container_key)) = unwrapped
        && !anchors.contains(&container_key)
        && let Some(note) = wf.notes.get(&container_key).cloned()
        && let Some(replacement) = expr_at_path_mut(&mut wf.body, &path).map(|s| s.span.start)
        && anchors.contains(&replacement)
    {
        let merged = match wf.notes.get(&replacement) {
            Some(existing) => format!("{note}\n\n{existing}"),
            None => note,
        };
        wf.notes.insert(replacement, merged);
    }
    // Notes of constructs the edit removed go with them.
    wf.notes.retain(|key, _| anchors.contains(key));

    Ok(EditedTree { old, runs, new: wf })
}

/// Which note a [`UiEdit::SetNote`] addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoteTarget {
    Workflow,
    Key(usize),
}

fn note_target(wf: &LispWorkflow, node_id: &str) -> Result<NoteTarget, Diagnostic> {
    if node_id == "start" {
        return Ok(NoteTarget::Workflow);
    }
    if let Some(name) = node_id.strip_prefix("helper:") {
        return wf
            .helpers
            .iter()
            .find(|h| h.name.node == name)
            .map(|h| NoteTarget::Key(h.span.start))
            .ok_or_else(|| {
                Diagnostic::error(
                    "L041",
                    format!("helper `{name}` not found"),
                    Span::default(),
                )
            });
    }
    let keys = super::flow_projection::node_note_keys(wf);
    match keys.get(node_id) {
        Some(&key) if key != 0 && super::format::note_anchors(wf).contains(&key) => {
            Ok(NoteTarget::Key(key))
        }
        Some(_) => Err(Diagnostic::error(
            "L041",
            format!("node `{node_id}` has no construct of its own to carry a note"),
            Span::default(),
        )),
        None => Err(Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )),
    }
}

fn set_note(wf: &mut LispWorkflow, target: NoteTarget, text: Option<String>) {
    match (target, text) {
        (NoteTarget::Workflow, text) => wf.note = text,
        (NoteTarget::Key(key), Some(text)) => {
            wf.notes.insert(key, text);
        }
        (NoteTarget::Key(key), None) => {
            wf.notes.remove(&key);
        }
    }
}

/// Set a note by rewriting comment lines only: remove the comments the note came from and write
/// the new ones above the construct. `None` when the result does not read back as intended.
fn splice_note(
    source: &str,
    runs: &[ResolvedRun],
    old: &LispWorkflow,
    new: &LispWorkflow,
    target: NoteTarget,
    text: Option<&str>,
) -> Option<String> {
    let key = match target {
        NoteTarget::Workflow => None,
        NoteTarget::Key(k) => Some(k),
    };
    let construct_start = match target {
        NoteTarget::Workflow => old.ns_span.start,
        NoteTarget::Key(k) => super::splice::construct_source_start(source, old, k)?,
    };
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for run in runs.iter().filter(|r| r.key == key) {
        for &(line, starts_line) in &run.lines {
            let (start, end) = if starts_line {
                let start = source[..line.start].rfind('\n').map(|i| i + 1).unwrap_or(0);
                let end = if source[line.end..].starts_with('\n') {
                    line.end + 1
                } else {
                    line.end
                };
                (start, end)
            } else {
                (source[..line.start].trim_end().len(), line.end)
            };
            edits.push((start, end, String::new()));
        }
    }
    if let Some(text) = text {
        let mut prefix = source[..construct_start].to_string();
        let outer = super::format::write_note_block(&mut prefix, text);
        edits.push((outer, construct_start, prefix[outer..].to_string()));
    }
    edits.sort_by_key(|e| (e.0, e.1));
    for pair in edits.windows(2) {
        if pair[1].0 < pair[0].1 {
            return None;
        }
    }
    let mut out = source.to_string();
    for (start, end, text) in edits.iter().rev() {
        out.replace_range(*start..*end, text);
    }
    let reparsed = parse_workflow(&out).ok()?;
    (format_workflow(&reparsed) == format_workflow(new)).then_some(out)
}

fn apply_edit_to_workflow(wf: &mut LispWorkflow, edit: UiEdit) -> Result<(), Diagnostic> {
    match edit {
        // --- Legacy Compatibility Delegations ---
        UiEdit::SetStepName { step_id, name } => apply_edit_to_workflow(
            wf,
            UiEdit::UpdateStepConfig {
                node_id: step_id,
                id: None,
                name: Some(name),
                breakpoint: None,
                durable: None,
                timeout_ms: None,
                max_retries: None,
                retry_delay_ms: None,
                duration_ms: None,
                log_level: None,
                message: None,
                context: None,
                error_category: None,
                error_code: None,
                error_severity: None,
                state_values: None,
                instance_ids: None,
                wait_mode: None,
                deadline_ms: None,
                response_schema: None,
                action_key: None,
                action_correlation: None,
                action_context: None,
                on_wait_signal_var: None,
                parallelism: None,
                batch_size: None,
                dont_stop_on_failed: None,
                max_iterations: None,
            },
        ),
        UiEdit::SetBreakpoint {
            step_id,
            breakpoint,
        } => apply_edit_to_workflow(
            wf,
            UiEdit::UpdateStepConfig {
                node_id: step_id,
                id: None,
                name: None,
                breakpoint: Some(breakpoint),
                durable: None,
                timeout_ms: None,
                max_retries: None,
                retry_delay_ms: None,
                duration_ms: None,
                log_level: None,
                message: None,
                context: None,
                error_category: None,
                error_code: None,
                error_severity: None,
                state_values: None,
                instance_ids: None,
                wait_mode: None,
                deadline_ms: None,
                response_schema: None,
                action_key: None,
                action_correlation: None,
                action_context: None,
                on_wait_signal_var: None,
                parallelism: None,
                batch_size: None,
                dont_stop_on_failed: None,
                max_iterations: None,
            },
        ),
        UiEdit::SetTimeoutMs {
            step_id,
            timeout_ms,
        } => apply_edit_to_workflow(
            wf,
            UiEdit::UpdateStepConfig {
                node_id: step_id,
                id: None,
                name: None,
                breakpoint: None,
                durable: None,
                timeout_ms: Some(timeout_ms.map(|ms| ms.to_string())),
                max_retries: None,
                retry_delay_ms: None,
                duration_ms: None,
                log_level: None,
                message: None,
                context: None,
                error_category: None,
                error_code: None,
                error_severity: None,
                state_values: None,
                instance_ids: None,
                wait_mode: None,
                deadline_ms: None,
                response_schema: None,
                action_key: None,
                action_correlation: None,
                action_context: None,
                on_wait_signal_var: None,
                parallelism: None,
                batch_size: None,
                dont_stop_on_failed: None,
                max_iterations: None,
            },
        ),
        UiEdit::InsertAfter {
            after_step_id,
            binding_name,
            expr_source,
        } => apply_edit_to_workflow(
            wf,
            UiEdit::InsertAt {
                anchor: InsertAnchor::AfterNode {
                    after_node_id: after_step_id,
                },
                binding_name: Some(binding_name),
                expr_source,
                ensure_requires: Vec::new(),
            },
        ),
        UiEdit::DeleteStep { step_id } => {
            apply_edit_to_workflow(wf, UiEdit::DeleteNode { node_id: step_id })
        }

        // --- Insert / Delete / Reorder ---
        UiEdit::InsertAt {
            anchor,
            binding_name,
            expr_source,
            ensure_requires,
        } => handle_insert_at(wf, anchor, binding_name, &expr_source, &ensure_requires),
        UiEdit::DeleteNode { node_id } => handle_delete_node(wf, &node_id),
        UiEdit::MoveBinding { node_id, direction } => handle_move_binding(wf, &node_id, direction),

        // --- Inspector Edits ---
        UiEdit::UpdateStepConfig {
            node_id,
            id,
            name,
            breakpoint,
            durable,
            timeout_ms,
            max_retries,
            retry_delay_ms,
            duration_ms,
            log_level,
            message,
            context,
            error_category,
            error_code,
            error_severity,
            state_values,
            instance_ids,
            wait_mode,
            deadline_ms,
            response_schema,
            action_key,
            action_correlation,
            action_context,
            on_wait_signal_var,
            parallelism,
            batch_size,
            dont_stop_on_failed,
            max_iterations,
        } => handle_update_step_config(
            wf,
            &node_id,
            StepConfigPatch {
                id,
                name,
                breakpoint,
                durable,
                timeout_ms,
                max_retries,
                retry_delay_ms,
                duration_ms,
                log_level,
                message,
                context,
                error_category,
                error_code,
                error_severity,
                state_values,
                instance_ids,
                wait_mode,
                deadline_ms,
                response_schema,
                action_key,
                action_correlation,
                action_context,
                on_wait_signal_var,
                parallelism,
                batch_size,
                dont_stop_on_failed,
                max_iterations,
            },
        ),
        UiEdit::UpdateAgentStep {
            node_id,
            id,
            name,
            agent_id,
            capability_id,
            connection,
            inputs,
            max_retries,
            retry_delay_ms,
            timeout_ms,
            durable,
            breakpoint,
        } => handle_update_agent_step(
            wf,
            &node_id,
            id,
            name,
            agent_id,
            capability_id,
            connection,
            inputs,
            max_retries,
            retry_delay_ms,
            timeout_ms,
            durable,
            breakpoint,
        ),
        UiEdit::UpdateAiAgentStep {
            node_id,
            id,
            name,
            connection,
            system,
            user,
            model,
            temperature,
            max_tokens,
            max_iterations,
            max_retries,
            retry_delay_ms,
            timeout_ms,
            turn_timeout_ms,
            output_schema,
            tools,
            memory,
            mcp,
            durable,
            breakpoint,
        } => handle_update_ai_agent_step(
            wf,
            &node_id,
            AiAgentPatch {
                id,
                name,
                connection,
                system,
                user,
                model,
                temperature,
                max_tokens,
                max_iterations,
                max_retries,
                retry_delay_ms,
                timeout_ms,
                turn_timeout_ms,
                output_schema,
                tools,
                memory,
                mcp,
                durable,
                breakpoint,
            },
        ),
        UiEdit::UpdateEmbedStep {
            node_id,
            id,
            name,
            child_workflow_id,
            child_version,
            inputs,
            max_retries,
            retry_delay_ms,
            timeout_ms,
            durable,
            breakpoint,
        } => handle_update_embed_step(
            wf,
            &node_id,
            id,
            name,
            child_workflow_id,
            child_version,
            inputs,
            max_retries,
            retry_delay_ms,
            timeout_ms,
            durable,
            breakpoint,
        ),
        UiEdit::UpdateControlExpr {
            node_id,
            cond_expr,
            scrutinee_expr,
            case_match_values,
            arm_tests,
            error_var,
            catch_conds,
            branch_names,
            item_var,
            index_var,
            collection_expr,
            parallelism,
            batch_size,
            dont_stop_on_failed,
            prev_var,
            condition_expr,
            max_iterations,
            id,
            name,
            max_retries,
            retry_delay_ms,
            timeout_ms,
            durable,
            breakpoint,
            remove_arm_index,
            remove_else,
        } => handle_update_control_expr(
            wf,
            &node_id,
            ControlExprPatch {
                cond_expr,
                scrutinee_expr,
                case_match_values,
                arm_tests,
                error_var,
                catch_conds,
                branch_names,
                item_var,
                index_var,
                collection_expr,
                parallelism,
                batch_size,
                dont_stop_on_failed,
                prev_var,
                condition_expr,
                max_iterations,
                id,
                name,
                max_retries,
                retry_delay_ms,
                timeout_ms,
                durable,
                breakpoint,
                remove_arm_index,
                remove_else,
            },
        ),
        UiEdit::UpdateBindingExpr {
            node_id,
            pattern,
            expr_source,
        } => handle_update_binding_expr(wf, &node_id, pattern.as_deref(), expr_source.as_deref()),
        UiEdit::UpdateReturnExpr { expr_source } => handle_update_return_expr(wf, &expr_source),

        // --- Container Refactors ---
        UiEdit::WrapInIf {
            node_id,
            cond_source,
            else_source,
        } => handle_wrap_in_if(wf, &node_id, &cond_source, else_source.as_deref()),
        UiEdit::WrapInTry {
            node_id,
            error_var,
            catch_cond_source,
            catch_handler_source,
            else_source,
        } => handle_wrap_in_try(
            wf,
            &node_id,
            error_var.as_deref(),
            catch_cond_source.as_deref(),
            catch_handler_source.as_deref(),
            else_source.as_deref(),
        ),
        UiEdit::WrapInSplit {
            node_id,
            collection_source,
            item_var,
            index_var,
        } => handle_wrap_in_split(
            wf,
            &node_id,
            &collection_source,
            item_var.as_deref(),
            index_var.as_deref(),
        ),
        UiEdit::WrapInWhile {
            node_id,
            condition_source,
            prev_var,
            index_var,
            max_iterations,
        } => handle_wrap_in_while(
            wf,
            &node_id,
            &condition_source,
            prev_var.as_deref(),
            index_var.as_deref(),
            max_iterations,
        ),
        UiEdit::WrapInParallel {
            node_id,
            branch_name,
            second_branch_name,
            second_branch_source,
        } => handle_wrap_in_parallel(
            wf,
            &node_id,
            branch_name.as_deref(),
            second_branch_name.as_deref(),
            second_branch_source.as_deref(),
        ),
        UiEdit::UnwrapContainer { node_id, keep_slot } => {
            handle_unwrap_container(wf, &node_id, keep_slot.as_deref())
        }
        UiEdit::AddParallelBranch {
            node_id,
            branch_name,
            expr_source,
        } => handle_add_parallel_branch(wf, &node_id, &branch_name, expr_source.as_deref()),
        UiEdit::RemoveParallelBranch {
            node_id,
            branch_name,
        } => handle_remove_parallel_branch(wf, &node_id, &branch_name),
        UiEdit::AddCondArm {
            node_id,
            test_source,
            body_source,
        } => handle_add_cond_arm(wf, &node_id, test_source.as_deref(), body_source.as_deref()),
        UiEdit::AddCaseArm {
            node_id,
            match_value,
            body_source,
        } => handle_add_case_arm(wf, &node_id, match_value, body_source.as_deref()),
        UiEdit::AddTryCatchArm {
            node_id,
            cond_source,
            handler_source,
        } => handle_add_try_catch_arm(
            wf,
            &node_id,
            cond_source.as_deref(),
            handler_source.as_deref(),
        ),

        // --- Workflow Config & Helpers ---
        UiEdit::UpdateWorkflowConfig {
            namespace,
            name,
            description,
            durable,
            carry_state_forward,
            keep_latest_per_label,
            label_concurrency,
            label_required,
            execution_timeout_ms,
            rate_limit_budget_ms,
            data_param,
            ctx_param,
        } => handle_update_workflow_config(
            wf,
            WorkflowConfigPatch {
                namespace,
                name,
                description,
                durable,
                carry_state_forward,
                keep_latest_per_label,
                label_concurrency,
                label_required,
                execution_timeout_ms,
                rate_limit_budget_ms,
                data_param,
                ctx_param,
            },
        ),
        UiEdit::UpsertSchemaField {
            target,
            field_name,
            previous_name,
            field,
        } => handle_upsert_schema_field(wf, target, &field_name, previous_name.as_deref(), field),
        UiEdit::DeleteSchemaField { target, field_name } => {
            handle_delete_schema_field(wf, target, &field_name)
        }
        UiEdit::UpsertVariable {
            name,
            previous_name,
            variable,
        } => handle_upsert_variable(wf, &name, previous_name.as_deref(), variable),
        UiEdit::DeleteVariable { name } => handle_delete_variable(wf, &name),
        UiEdit::UpsertHelper {
            name,
            previous_name,
            params,
            body_source,
        } => handle_upsert_helper(wf, &name, previous_name.as_deref(), &params, &body_source),
        UiEdit::DeleteHelper { name } => handle_delete_helper(wf, &name),
        UiEdit::SetNote { node_id, text } => {
            let target = note_target(wf, &node_id)?;
            set_note(wf, target, text.filter(|t| !t.trim().is_empty()));
            Ok(())
        }
    }
}

// ============================================================================
// AST Path Resolution (1:1 parity with NodeIdMap & Merge owners)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AstHop {
    LetBinding(usize),
    LetBody,
    DoItem(usize),
    ParallelBranch(usize),
    IfThen,
    IfElse,
    CaseArm(usize),
    CaseElse,
    CondArm(usize),
    CondElse,
    TryBody,
    TryCatch(usize),
    TryElse,
    SplitBody,
    WhileBody,
    WaitOnWait,
}

#[derive(Debug, Clone, Copy)]
enum TargetPtr {
    Binding(*const LetBinding),
    Expr(*const Expr),
}

fn resolve_target_path(wf: &LispWorkflow, target_id: &str) -> Result<Vec<AstHop>, Diagnostic> {
    if target_id.starts_with("merge:") {
        let owner_id = resolve_merge_owner(wf, target_id).ok_or_else(|| {
            Diagnostic::error(
                "L041",
                format!("merge node `{target_id}` not found in workflow AST"),
                Span::default(),
            )
        })?;
        return resolve_target_path(wf, &owner_id);
    }

    let id_map = NodeIdMap::build(wf);
    let target_ptr = if let Some((&ptr, _)) = id_map
        .let_binding_ids
        .iter()
        .find(|(_, id)| id.as_str() == target_id)
    {
        TargetPtr::Binding(ptr)
    } else if let Some((&ptr, _)) = id_map
        .expr_node_ids
        .iter()
        .find(|(_, id)| id.as_str() == target_id)
    {
        TargetPtr::Expr(ptr)
    } else {
        return Err(Diagnostic::error(
            "L041",
            format!("target node `{target_id}` not found in workflow AST"),
            Span::default(),
        ));
    };

    let mut path = Vec::new();
    if find_ptr_path(&wf.body.node, target_ptr, &mut path) {
        Ok(path)
    } else {
        Err(Diagnostic::error(
            "L041",
            format!("target node `{target_id}` could not be located in AST"),
            Span::default(),
        ))
    }
}

fn find_ptr_path(expr: &Expr, target: TargetPtr, path: &mut Vec<AstHop>) -> bool {
    if let TargetPtr::Expr(ptr) = target
        && std::ptr::eq(expr, ptr)
    {
        return true;
    }
    match expr {
        Expr::Let { bindings, body } => {
            for (i, b) in bindings.iter().enumerate() {
                path.push(AstHop::LetBinding(i));
                if let TargetPtr::Binding(ptr) = target
                    && std::ptr::eq(b, ptr)
                {
                    return true;
                }
                if find_ptr_path(&b.value.node, target, path) {
                    return true;
                }
                path.pop();
            }
            path.push(AstHop::LetBody);
            if find_ptr_path(&body.node, target, path) {
                return true;
            }
            path.pop();
            false
        }
        Expr::Do(exprs) => {
            for (i, e) in exprs.iter().enumerate() {
                path.push(AstHop::DoItem(i));
                if find_ptr_path(&e.node, target, path) {
                    return true;
                }
                path.pop();
            }
            false
        }
        Expr::Parallel { branches } => {
            for (i, br) in branches.iter().enumerate() {
                path.push(AstHop::ParallelBranch(i));
                if find_ptr_path(&br.value.node, target, path) {
                    return true;
                }
                path.pop();
            }
            false
        }
        Expr::If {
            then_branch,
            else_branch,
            ..
        } => {
            path.push(AstHop::IfThen);
            if find_ptr_path(&then_branch.node, target, path) {
                return true;
            }
            path.pop();
            if let Some(el) = else_branch {
                path.push(AstHop::IfElse);
                if find_ptr_path(&el.node, target, path) {
                    return true;
                }
                path.pop();
            }
            false
        }
        Expr::Case {
            arms, else_branch, ..
        } => {
            for (i, (_, arm)) in arms.iter().enumerate() {
                path.push(AstHop::CaseArm(i));
                if find_ptr_path(&arm.node, target, path) {
                    return true;
                }
                path.pop();
            }
            if let Some(el) = else_branch {
                path.push(AstHop::CaseElse);
                if find_ptr_path(&el.node, target, path) {
                    return true;
                }
                path.pop();
            }
            false
        }
        Expr::Cond { arms, else_branch } => {
            for (i, (_, arm)) in arms.iter().enumerate() {
                path.push(AstHop::CondArm(i));
                if find_ptr_path(&arm.node, target, path) {
                    return true;
                }
                path.pop();
            }
            if let Some(el) = else_branch {
                path.push(AstHop::CondElse);
                if find_ptr_path(&el.node, target, path) {
                    return true;
                }
                path.pop();
            }
            false
        }
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            path.push(AstHop::TryBody);
            if find_ptr_path(&body.node, target, path) {
                return true;
            }
            path.pop();
            for (i, (_, h)) in catch_arms.iter().enumerate() {
                path.push(AstHop::TryCatch(i));
                if find_ptr_path(&h.node, target, path) {
                    return true;
                }
                path.pop();
            }
            if let Some(el) = else_branch {
                path.push(AstHop::TryElse);
                if find_ptr_path(&el.node, target, path) {
                    return true;
                }
                path.pop();
            }
            false
        }
        Expr::Split(s) => {
            path.push(AstHop::SplitBody);
            if find_ptr_path(&s.body.node, target, path) {
                return true;
            }
            path.pop();
            false
        }
        Expr::Loop(w) => {
            path.push(AstHop::WhileBody);
            if find_ptr_path(&w.body.node, target, path) {
                return true;
            }
            path.pop();
            false
        }
        Expr::WaitForSignal(w) => {
            if let Some(ow) = &w.on_wait {
                path.push(AstHop::WaitOnWait);
                if find_ptr_path(&ow.body.node, target, path) {
                    return true;
                }
                path.pop();
            }
            false
        }
        _ => false,
    }
}

fn expr_at_path_mut<'a>(
    root: &'a mut Spanned<Expr>,
    path: &[AstHop],
) -> Option<&'a mut Spanned<Expr>> {
    let mut cur = root;
    for &hop in path {
        cur = match (&mut cur.node, hop) {
            (Expr::Let { bindings, .. }, AstHop::LetBinding(i)) => &mut bindings.get_mut(i)?.value,
            (Expr::Let { body, .. }, AstHop::LetBody) => body.as_mut(),
            (Expr::Do(exprs), AstHop::DoItem(i)) => exprs.get_mut(i)?,
            (Expr::Parallel { branches }, AstHop::ParallelBranch(i)) => {
                &mut branches.get_mut(i)?.value
            }
            (Expr::If { then_branch, .. }, AstHop::IfThen) => then_branch.as_mut(),
            (Expr::If { else_branch, .. }, AstHop::IfElse) => else_branch.as_deref_mut()?,
            (Expr::Case { arms, .. }, AstHop::CaseArm(i)) => &mut arms.get_mut(i)?.1,
            (Expr::Case { else_branch, .. }, AstHop::CaseElse) => else_branch.as_deref_mut()?,
            (Expr::Cond { arms, .. }, AstHop::CondArm(i)) => &mut arms.get_mut(i)?.1,
            (Expr::Cond { else_branch, .. }, AstHop::CondElse) => else_branch.as_deref_mut()?,
            (Expr::Try { body, .. }, AstHop::TryBody) => body.as_mut(),
            (Expr::Try { catch_arms, .. }, AstHop::TryCatch(i)) => &mut catch_arms.get_mut(i)?.1,
            (Expr::Try { else_branch, .. }, AstHop::TryElse) => else_branch.as_deref_mut()?,
            (Expr::Split(s), AstHop::SplitBody) => s.body.as_mut(),
            (Expr::Loop(w), AstHop::WhileBody) => w.body.as_mut(),
            (Expr::WaitForSignal(w), AstHop::WaitOnWait) => w.on_wait.as_mut()?.body.as_mut(),
            _ => return None,
        };
    }
    Some(cur)
}

fn direct_binding_name_at_path(root: &Expr, path: &[AstHop]) -> Option<String> {
    let (&last, parent_path) = path.split_last()?;
    let mut cur = root;
    for &hop in parent_path {
        cur = match (cur, hop) {
            (Expr::Let { bindings, .. }, AstHop::LetBinding(i)) => &bindings.get(i)?.value.node,
            (Expr::Let { body, .. }, AstHop::LetBody) => &body.node,
            (Expr::Do(exprs), AstHop::DoItem(i)) => &exprs.get(i)?.node,
            (Expr::Parallel { branches }, AstHop::ParallelBranch(i)) => {
                &branches.get(i)?.value.node
            }
            (Expr::If { then_branch, .. }, AstHop::IfThen) => &then_branch.node,
            (Expr::If { else_branch, .. }, AstHop::IfElse) => &else_branch.as_deref()?.node,
            (Expr::Case { arms, .. }, AstHop::CaseArm(i)) => &arms.get(i)?.1.node,
            (Expr::Case { else_branch, .. }, AstHop::CaseElse) => &else_branch.as_deref()?.node,
            (Expr::Cond { arms, .. }, AstHop::CondArm(i)) => &arms.get(i)?.1.node,
            (Expr::Cond { else_branch, .. }, AstHop::CondElse) => &else_branch.as_deref()?.node,
            (Expr::Try { body, .. }, AstHop::TryBody) => &body.node,
            (Expr::Try { catch_arms, .. }, AstHop::TryCatch(i)) => &catch_arms.get(i)?.1.node,
            (Expr::Try { else_branch, .. }, AstHop::TryElse) => &else_branch.as_deref()?.node,
            (Expr::Split(s), AstHop::SplitBody) => &s.body.node,
            (Expr::Loop(w), AstHop::WhileBody) => &w.body.node,
            (Expr::WaitForSignal(w), AstHop::WaitOnWait) => &w.on_wait.as_ref()?.body.node,
            _ => return None,
        };
    }
    match (cur, last) {
        (Expr::Let { bindings, .. }, AstHop::LetBinding(i)) => bindings
            .get(i)
            .and_then(|b| b.pattern.single_name())
            .map(str::to_string),
        (Expr::Parallel { branches }, AstHop::ParallelBranch(i)) => {
            branches.get(i).map(|b| b.name.node.clone())
        }
        _ => None,
    }
}

fn binding_name_at_path(root: &Expr, path: &[AstHop]) -> Option<String> {
    let mut cur = root;
    let mut bn: Option<String> = None;
    for &hop in path {
        match (cur, hop) {
            (Expr::Let { bindings, .. }, AstHop::LetBinding(i)) => {
                let b = bindings.get(i)?;
                bn = b.pattern.single_name().map(str::to_string);
                cur = &b.value.node;
            }
            (Expr::Let { body, .. }, AstHop::LetBody) => {
                cur = &body.node;
            }
            (Expr::Do(exprs), AstHop::DoItem(i)) => {
                if i + 1 != exprs.len() {
                    bn = None;
                }
                cur = &exprs.get(i)?.node;
            }
            (Expr::Parallel { branches }, AstHop::ParallelBranch(i)) => {
                let br = branches.get(i)?;
                bn = Some(br.name.node.clone());
                cur = &br.value.node;
            }
            (Expr::If { then_branch, .. }, AstHop::IfThen) => {
                cur = &then_branch.node;
            }
            (Expr::If { else_branch, .. }, AstHop::IfElse) => {
                cur = &else_branch.as_deref()?.node;
            }
            (Expr::Case { arms, .. }, AstHop::CaseArm(i)) => {
                cur = &arms.get(i)?.1.node;
            }
            (Expr::Case { else_branch, .. }, AstHop::CaseElse) => {
                cur = &else_branch.as_deref()?.node;
            }
            (Expr::Cond { arms, .. }, AstHop::CondArm(i)) => {
                cur = &arms.get(i)?.1.node;
            }
            (Expr::Cond { else_branch, .. }, AstHop::CondElse) => {
                cur = &else_branch.as_deref()?.node;
            }
            (Expr::Try { body, .. }, AstHop::TryBody) => {
                bn = None;
                cur = &body.node;
            }
            (Expr::Try { catch_arms, .. }, AstHop::TryCatch(i)) => {
                cur = &catch_arms.get(i)?.1.node;
            }
            (Expr::Try { else_branch, .. }, AstHop::TryElse) => {
                cur = &else_branch.as_deref()?.node;
            }
            (Expr::Split(s), AstHop::SplitBody) => {
                bn = None;
                cur = &s.body.node;
            }
            (Expr::Loop(w), AstHop::WhileBody) => {
                bn = None;
                cur = &w.body.node;
            }
            (Expr::WaitForSignal(w), AstHop::WaitOnWait) => {
                bn = None;
                cur = &w.on_wait.as_ref()?.body.node;
            }
            _ => return None,
        }
    }
    bn
}

fn collect_used_step_ids(expr: &Expr, binding_name: Option<&str>, out: &mut HashSet<String>) {
    if expr.is_effect_step()
        && expr.keeps_checkpoint()
        && let Some(id) = expr.explicit_id().or(binding_name)
    {
        out.insert(id.to_string());
    }
    match expr {
        Expr::Let { bindings, body } => {
            for b in bindings {
                let b_name = b.pattern.single_name();
                collect_used_step_ids(&b.value.node, b_name, out);
            }
            collect_used_step_ids(&body.node, binding_name, out);
        }
        Expr::Do(exprs) => {
            for (i, e) in exprs.iter().enumerate() {
                let bn = if i + 1 == exprs.len() {
                    binding_name
                } else {
                    None
                };
                collect_used_step_ids(&e.node, bn, out);
            }
        }
        Expr::Parallel { branches } => {
            for br in branches {
                collect_used_step_ids(&br.value.node, Some(&br.name.node), out);
            }
        }
        Expr::If {
            then_branch,
            else_branch,
            ..
        } => {
            collect_used_step_ids(&then_branch.node, binding_name, out);
            if let Some(el) = else_branch {
                collect_used_step_ids(&el.node, binding_name, out);
            }
        }
        Expr::Case {
            arms, else_branch, ..
        } => {
            for (_, a) in arms {
                collect_used_step_ids(&a.node, binding_name, out);
            }
            if let Some(el) = else_branch {
                collect_used_step_ids(&el.node, binding_name, out);
            }
        }
        Expr::Cond { arms, else_branch } => {
            for (_, a) in arms {
                collect_used_step_ids(&a.node, binding_name, out);
            }
            if let Some(el) = else_branch {
                collect_used_step_ids(&el.node, binding_name, out);
            }
        }
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            collect_used_step_ids(&body.node, None, out);
            for (_, h) in catch_arms {
                collect_used_step_ids(&h.node, binding_name, out);
            }
            if let Some(el) = else_branch {
                collect_used_step_ids(&el.node, binding_name, out);
            }
        }
        Expr::Split(s) => collect_used_step_ids(&s.body.node, None, out),
        Expr::Loop(w) => collect_used_step_ids(&w.body.node, None, out),
        Expr::WaitForSignal(w) => {
            if let Some(ow) = &w.on_wait {
                collect_used_step_ids(&ow.body.node, None, out);
            }
        }
        _ => {}
    }
}

fn default_step_id_prefix(expr: &Expr) -> &'static str {
    match expr {
        Expr::Agent(_) => "agent",
        Expr::AiAgent(_) => "ai-agent",
        Expr::EmbedWorkflow(_) => "embed",
        Expr::Split(_) => "split",
        Expr::Loop(_) => "while",
        Expr::Delay(_) => "delay",
        Expr::Journal(j) => match j.kind {
            JournalKind::Now => "now",
            _ => "rand",
        },
        Expr::WaitForSignal(_) => "wait-signal",
        Expr::WaitForInstances(_) => "wait-instances",
        Expr::SetState(_) => "set-state",
        Expr::GetState(_) => "get-state",
        Expr::Log(_) => "log",
        Expr::Error(_) => "error",
        _ => "step",
    }
}

fn set_step_id(expr: &mut Expr, id: Option<String>) {
    match expr {
        Expr::Agent(s) => s.id = id,
        Expr::AiAgent(s) => s.id = id,
        Expr::EmbedWorkflow(s) => s.id = id,
        Expr::Split(s) => s.id = id,
        Expr::Loop(s) => s.id = id,
        Expr::Delay(s) => s.id = id,
        Expr::Journal(s) => s.id = id,
        Expr::WaitForSignal(s) => s.id = id,
        Expr::WaitForInstances(s) => s.id = id,
        Expr::SetState(s) => s.id = id,
        Expr::GetState(s) => s.id = id,
        Expr::Log(s) => s.id = id,
        Expr::Error(s) => s.id = id,
        _ => {}
    }
}

fn set_step_name(expr: &mut Expr, name: Option<String>) {
    match expr {
        Expr::Agent(s) => s.name = name,
        Expr::AiAgent(s) => s.name = name,
        Expr::EmbedWorkflow(s) => s.name = name,
        Expr::Split(s) => s.name = name,
        Expr::Loop(s) => s.name = name,
        Expr::Delay(s) => s.name = name,
        Expr::Journal(s) => s.name = name,
        Expr::WaitForSignal(s) => s.name = name,
        Expr::WaitForInstances(s) => s.name = name,
        Expr::SetState(s) => s.name = name,
        Expr::GetState(s) => s.name = name,
        Expr::Log(s) => s.name = name,
        Expr::Error(s) => s.name = name,
        _ => {}
    }
}

fn set_step_breakpoint(expr: &mut Expr, bp: Option<bool>) {
    match expr {
        Expr::Agent(s) => s.breakpoint = bp,
        Expr::AiAgent(s) => s.breakpoint = bp,
        Expr::EmbedWorkflow(s) => s.breakpoint = bp,
        Expr::Split(s) => s.breakpoint = bp,
        Expr::Loop(s) => s.breakpoint = bp,
        Expr::Delay(s) => s.breakpoint = bp,
        Expr::Journal(s) => s.breakpoint = bp,
        Expr::WaitForSignal(s) => s.breakpoint = bp,
        Expr::WaitForInstances(s) => s.breakpoint = bp,
        Expr::SetState(s) => s.breakpoint = bp,
        Expr::GetState(s) => s.breakpoint = bp,
        Expr::Log(s) => s.breakpoint = bp,
        Expr::Error(s) => s.breakpoint = bp,
        _ => {}
    }
}

fn materialize_step_id(
    expr: &mut Expr,
    binding_name: Option<&str>,
    used_ids: &mut HashSet<String>,
) {
    if !expr.keeps_checkpoint() || expr.explicit_id().is_some() {
        return;
    }
    let candidate = if let Some(bn) = binding_name.filter(|s| !s.is_empty() && *s != "_") {
        if !used_ids.contains(bn) {
            bn.to_string()
        } else {
            let mut n = 2usize;
            loop {
                let c = format!("{bn}-{n}");
                if !used_ids.contains(&c) {
                    break c;
                }
                n += 1;
            }
        }
    } else {
        let prefix = default_step_id_prefix(expr);
        let mut n = 1usize;
        loop {
            let c = format!("{prefix}-{n}");
            if !used_ids.contains(&c) {
                break c;
            }
            n += 1;
        }
    };
    used_ids.insert(candidate.clone());
    set_step_id(expr, Some(candidate));
}

fn ensure_updated_step_checkpoint_id(wf: &mut LispWorkflow, path: &[AstHop]) {
    let binding_name = binding_name_at_path(&wf.body.node, path);
    let Some(target) = expr_at_path_mut(&mut wf.body, path) else {
        return;
    };
    if !target.node.keeps_checkpoint() || target.node.explicit_id().is_some() {
        return;
    }
    let mut target_node = std::mem::replace(&mut target.node, Expr::Nil);
    let mut used_ids = HashSet::new();
    collect_used_step_ids(&wf.body.node, None, &mut used_ids);
    match &target_node {
        Expr::Split(s) => collect_used_step_ids(&s.body.node, None, &mut used_ids),
        Expr::Loop(w) => collect_used_step_ids(&w.body.node, None, &mut used_ids),
        Expr::WaitForSignal(w) => {
            if let Some(ow) = &w.on_wait {
                collect_used_step_ids(&ow.body.node, None, &mut used_ids);
            }
        }
        _ => {}
    }
    if binding_name
        .as_deref()
        .filter(|s| !s.is_empty() && *s != "_")
        .is_none_or(|bn| used_ids.contains(bn))
    {
        materialize_step_id(&mut target_node, binding_name.as_deref(), &mut used_ids);
    }
    if let Some(target) = expr_at_path_mut(&mut wf.body, path) {
        target.node = target_node;
    }
}

fn materialize_inherited_step_ids(
    expr: &mut Expr,
    binding_name: Option<&str>,
    used_ids: &mut HashSet<String>,
) {
    if expr.is_effect_step() {
        materialize_step_id(expr, binding_name, used_ids);
        return;
    }
    match expr {
        Expr::Let { body, .. } => {
            materialize_inherited_step_ids(&mut body.node, binding_name, used_ids);
        }
        Expr::Do(exprs) => {
            if let Some(last) = exprs.last_mut() {
                materialize_inherited_step_ids(&mut last.node, binding_name, used_ids);
            }
        }
        Expr::If {
            then_branch,
            else_branch,
            ..
        } => {
            materialize_inherited_step_ids(&mut then_branch.node, binding_name, used_ids);
            if let Some(el) = else_branch {
                materialize_inherited_step_ids(&mut el.node, binding_name, used_ids);
            }
        }
        Expr::Case {
            arms, else_branch, ..
        } => {
            for (_, arm) in arms {
                materialize_inherited_step_ids(&mut arm.node, binding_name, used_ids);
            }
            if let Some(el) = else_branch {
                materialize_inherited_step_ids(&mut el.node, binding_name, used_ids);
            }
        }
        Expr::Cond { arms, else_branch } => {
            for (_, arm) in arms {
                materialize_inherited_step_ids(&mut arm.node, binding_name, used_ids);
            }
            if let Some(el) = else_branch {
                materialize_inherited_step_ids(&mut el.node, binding_name, used_ids);
            }
        }
        Expr::Try {
            catch_arms,
            else_branch,
            ..
        } => {
            for (_, handler) in catch_arms {
                materialize_inherited_step_ids(&mut handler.node, binding_name, used_ids);
            }
            if let Some(el) = else_branch {
                materialize_inherited_step_ids(&mut el.node, binding_name, used_ids);
            }
        }
        _ => {}
    }
}

fn collect_explicit_step_ids(expr: &Expr, out: &mut HashSet<String>) {
    if expr.is_effect_step()
        && expr.keeps_checkpoint()
        && let Some(id) = expr.explicit_id()
    {
        out.insert(id.to_string());
    }
    match expr {
        Expr::Let { bindings, body } => {
            for b in bindings {
                collect_explicit_step_ids(&b.value.node, out);
            }
            collect_explicit_step_ids(&body.node, out);
        }
        Expr::Do(exprs) => {
            for e in exprs {
                collect_explicit_step_ids(&e.node, out);
            }
        }
        Expr::Parallel { branches } => {
            for br in branches {
                collect_explicit_step_ids(&br.value.node, out);
            }
        }
        Expr::If {
            then_branch,
            else_branch,
            ..
        } => {
            collect_explicit_step_ids(&then_branch.node, out);
            if let Some(el) = else_branch {
                collect_explicit_step_ids(&el.node, out);
            }
        }
        Expr::Case {
            arms, else_branch, ..
        } => {
            for (_, a) in arms {
                collect_explicit_step_ids(&a.node, out);
            }
            if let Some(el) = else_branch {
                collect_explicit_step_ids(&el.node, out);
            }
        }
        Expr::Cond { arms, else_branch } => {
            for (_, a) in arms {
                collect_explicit_step_ids(&a.node, out);
            }
            if let Some(el) = else_branch {
                collect_explicit_step_ids(&el.node, out);
            }
        }
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            collect_explicit_step_ids(&body.node, out);
            for (_, h) in catch_arms {
                collect_explicit_step_ids(&h.node, out);
            }
            if let Some(el) = else_branch {
                collect_explicit_step_ids(&el.node, out);
            }
        }
        Expr::Split(s) => collect_explicit_step_ids(&s.body.node, out),
        Expr::Loop(w) => collect_explicit_step_ids(&w.body.node, out),
        Expr::WaitForSignal(w) => {
            if let Some(ow) = &w.on_wait {
                collect_explicit_step_ids(&ow.body.node, out);
            }
        }
        _ => {}
    }
}

fn ensure_valid_checkpoint_ids(
    expr: &mut Expr,
    binding_name: Option<&str>,
    used_ids: &mut HashSet<String>,
) {
    if expr.is_effect_step() {
        if expr.keeps_checkpoint() {
            if let Some(explicit) = expr.explicit_id() {
                used_ids.insert(explicit.to_string());
            } else {
                match binding_name.filter(|s| !s.is_empty() && *s != "_") {
                    None => materialize_step_id(expr, None, used_ids),
                    Some(bn) => {
                        if used_ids.contains(bn) {
                            materialize_step_id(expr, Some(bn), used_ids);
                        } else {
                            used_ids.insert(bn.to_string());
                        }
                    }
                }
            }
        }
        match expr {
            Expr::Split(s) => ensure_valid_checkpoint_ids(&mut s.body.node, None, used_ids),
            Expr::Loop(w) => ensure_valid_checkpoint_ids(&mut w.body.node, None, used_ids),
            Expr::WaitForSignal(w) => {
                if let Some(ow) = &mut w.on_wait {
                    ensure_valid_checkpoint_ids(&mut ow.body.node, None, used_ids);
                }
            }
            _ => {}
        }
        return;
    }
    match expr {
        Expr::Let { bindings, body } => {
            for b in bindings {
                let b_name = b.pattern.single_name().map(str::to_string);
                ensure_valid_checkpoint_ids(&mut b.value.node, b_name.as_deref(), used_ids);
            }
            ensure_valid_checkpoint_ids(&mut body.node, binding_name, used_ids);
        }
        Expr::Do(exprs) => {
            let len = exprs.len();
            for (i, e) in exprs.iter_mut().enumerate() {
                let bn = if i + 1 == len { binding_name } else { None };
                ensure_valid_checkpoint_ids(&mut e.node, bn, used_ids);
            }
        }
        Expr::Parallel { branches } => {
            for br in branches {
                ensure_valid_checkpoint_ids(&mut br.value.node, Some(&br.name.node), used_ids);
            }
        }
        Expr::If {
            then_branch,
            else_branch,
            ..
        } => {
            ensure_valid_checkpoint_ids(&mut then_branch.node, binding_name, used_ids);
            if let Some(el) = else_branch {
                ensure_valid_checkpoint_ids(&mut el.node, binding_name, used_ids);
            }
        }
        Expr::Case {
            arms, else_branch, ..
        } => {
            for (_, arm) in arms {
                ensure_valid_checkpoint_ids(&mut arm.node, binding_name, used_ids);
            }
            if let Some(el) = else_branch {
                ensure_valid_checkpoint_ids(&mut el.node, binding_name, used_ids);
            }
        }
        Expr::Cond { arms, else_branch } => {
            for (_, arm) in arms {
                ensure_valid_checkpoint_ids(&mut arm.node, binding_name, used_ids);
            }
            if let Some(el) = else_branch {
                ensure_valid_checkpoint_ids(&mut el.node, binding_name, used_ids);
            }
        }
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            ensure_valid_checkpoint_ids(&mut body.node, None, used_ids);
            for (_, handler) in catch_arms {
                ensure_valid_checkpoint_ids(&mut handler.node, binding_name, used_ids);
            }
            if let Some(el) = else_branch {
                ensure_valid_checkpoint_ids(&mut el.node, binding_name, used_ids);
            }
        }
        _ => {}
    }
}

fn ensure_valid_checkpoint_ids_for_new_subtree(
    expr: &mut Expr,
    binding_name: Option<&str>,
    used_ids: &mut HashSet<String>,
) {
    collect_explicit_step_ids(expr, used_ids);
    ensure_valid_checkpoint_ids(expr, binding_name, used_ids);
}

// ============================================================================
// Require Spec & Expression Parsing Helpers
// ============================================================================

fn parse_reqs_with_defaults(reqs: &[RequireSpec]) -> Vec<RequireSpec> {
    let mut out = reqs.to_vec();
    if !out.iter().any(|r| matches!(r.kind, RequireKind::Core)) {
        out.push(RequireSpec {
            namespace: "runtara.core".to_string(),
            alias: Some("wf".to_string()),
            kind: RequireKind::Core,
            span: Span::default(),
        });
    }
    if !out
        .iter()
        .any(|r| matches!(r.kind, RequireKind::RuntaraString))
    {
        out.push(RequireSpec {
            namespace: "runtara.string".to_string(),
            alias: Some("str".to_string()),
            kind: RequireKind::RuntaraString,
            span: Span::default(),
        });
    }
    out
}

fn parse_expr_in_wf(wf: &LispWorkflow, src: &str) -> Result<Spanned<Expr>, Diagnostic> {
    let reqs = parse_reqs_with_defaults(&wf.requires);
    parse_expr_with_requires_and_helpers(src, &reqs, &wf.helpers, None)
}

fn apply_explicit_requires(
    reqs: &mut Vec<RequireSpec>,
    inputs: &[RequireSpecInput],
) -> Result<(), Diagnostic> {
    for input in inputs {
        let ns = parse_namespace_str(&input.namespace)?;
        let alias = match &input.alias {
            Some(a) => Some(parse_ident_str(a, "require alias")?.node),
            None => None,
        };
        let call_name = alias.as_deref().unwrap_or(&ns);
        if let Some(existing) = reqs.iter().find(|r| r.namespace == ns) {
            if let Some(conflict) = reqs
                .iter()
                .find(|r| r.namespace != ns && r.call_name() == call_name)
            {
                return Err(Diagnostic::error(
                    "L012",
                    format!(
                        "require alias `{}` conflicts with existing require `{}`",
                        call_name, conflict.namespace
                    ),
                    Span::default(),
                ));
            }
            let _ = existing;
            continue;
        }
        if let Some(conflict) = reqs.iter().find(|r| r.call_name() == call_name) {
            return Err(Diagnostic::error(
                "L012",
                format!(
                    "duplicate `:require` alias or namespace `{}` (already bound to `{}`)",
                    call_name, conflict.namespace
                ),
                Span::default(),
            ));
        }
        let kind = if ns == "runtara.core" {
            RequireKind::Core
        } else if ns == "runtara.string" {
            RequireKind::RuntaraString
        } else if ns.starts_with("workflow.") {
            RequireKind::Workflow {
                version: LispChildVersion::Latest,
            }
        } else {
            RequireKind::Agent
        };
        reqs.push(RequireSpec {
            namespace: ns,
            alias,
            kind,
            span: Span::default(),
        });
    }
    Ok(())
}

fn ensure_core_require(reqs: &mut Vec<RequireSpec>) {
    if !reqs.iter().any(|r| matches!(r.kind, RequireKind::Core)) {
        reqs.push(RequireSpec {
            namespace: "runtara.core".to_string(),
            alias: Some("wf".to_string()),
            kind: RequireKind::Core,
            span: Span::default(),
        });
    }
}

fn ensure_string_require(reqs: &mut Vec<RequireSpec>) {
    if !reqs
        .iter()
        .any(|r| matches!(r.kind, RequireKind::RuntaraString))
    {
        reqs.push(RequireSpec {
            namespace: "runtara.string".to_string(),
            alias: Some("str".to_string()),
            kind: RequireKind::RuntaraString,
            span: Span::default(),
        });
    }
}

fn ensure_requires_for_expr(reqs: &mut Vec<RequireSpec>, expr: &Expr) {
    let mut needs_core = false;
    let mut needs_str = false;
    scan_expr_requires(expr, &mut needs_core, &mut needs_str);
    if needs_core {
        ensure_core_require(reqs);
    }
    if needs_str {
        ensure_string_require(reqs);
    }
}

fn scan_expr_requires(expr: &Expr, needs_core: &mut bool, needs_str: &mut bool) {
    match expr {
        Expr::PureCall { op, args } => {
            if matches!(
                op,
                PureOp::StartsWith
                    | PureOp::EndsWith
                    | PureOp::Includes
                    | PureOp::StrTrim
                    | PureOp::StrLowerCase
                    | PureOp::StrUpperCase
                    | PureOp::StrJoin
                    | PureOp::StrSplit
                    | PureOp::StrReplace
                    | PureOp::StrBlank
            ) {
                *needs_str = true;
            }
            for a in args {
                scan_expr_requires(&a.node, needs_core, needs_str);
            }
        }
        Expr::HelperCall { args, inlined, .. } => {
            for a in args {
                scan_expr_requires(&a.node, needs_core, needs_str);
            }
            scan_expr_requires(&inlined.node, needs_core, needs_str);
        }
        Expr::Vector(items) | Expr::Set(items) | Expr::Do(items) => {
            for i in items {
                scan_expr_requires(&i.node, needs_core, needs_str);
            }
        }
        Expr::Map(entries) => {
            for (_, v) in entries {
                scan_expr_requires(&v.node, needs_core, needs_str);
            }
        }
        Expr::KeywordLookup {
            target, default, ..
        } => {
            scan_expr_requires(&target.node, needs_core, needs_str);
            if let Some(d) = default {
                scan_expr_requires(&d.node, needs_core, needs_str);
            }
        }
        Expr::Coll {
            init,
            collection,
            body,
            ..
        } => {
            if let Some(i) = init {
                scan_expr_requires(&i.node, needs_core, needs_str);
            }
            scan_expr_requires(&collection.node, needs_core, needs_str);
            scan_expr_requires(&body.node, needs_core, needs_str);
        }
        Expr::Let { bindings, body } => {
            for b in bindings {
                scan_expr_requires(&b.value.node, needs_core, needs_str);
                for def in b.pattern.default_exprs() {
                    scan_expr_requires(&def.node, needs_core, needs_str);
                }
            }
            scan_expr_requires(&body.node, needs_core, needs_str);
        }
        Expr::Parallel { branches } => {
            *needs_core = true;
            for br in branches {
                scan_expr_requires(&br.value.node, needs_core, needs_str);
            }
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            scan_expr_requires(&cond.node, needs_core, needs_str);
            scan_expr_requires(&then_branch.node, needs_core, needs_str);
            if let Some(el) = else_branch {
                scan_expr_requires(&el.node, needs_core, needs_str);
            }
        }
        Expr::Case {
            scrutinee,
            arms,
            else_branch,
        } => {
            scan_expr_requires(&scrutinee.node, needs_core, needs_str);
            for (_, a) in arms {
                scan_expr_requires(&a.node, needs_core, needs_str);
            }
            if let Some(el) = else_branch {
                scan_expr_requires(&el.node, needs_core, needs_str);
            }
        }
        Expr::Cond { arms, else_branch } => {
            for (t, a) in arms {
                scan_expr_requires(&t.node, needs_core, needs_str);
                scan_expr_requires(&a.node, needs_core, needs_str);
            }
            if let Some(el) = else_branch {
                scan_expr_requires(&el.node, needs_core, needs_str);
            }
        }
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            *needs_core = true;
            scan_expr_requires(&body.node, needs_core, needs_str);
            for (c, h) in catch_arms {
                scan_expr_requires(&c.node, needs_core, needs_str);
                scan_expr_requires(&h.node, needs_core, needs_str);
            }
            if let Some(el) = else_branch {
                scan_expr_requires(&el.node, needs_core, needs_str);
            }
        }
        Expr::Split(s) => {
            scan_expr_requires(&s.collection.node, needs_core, needs_str);
            scan_expr_requires(&s.body.node, needs_core, needs_str);
        }
        Expr::Loop(l) => {
            if let Some(t) = &l.timeout_ms {
                scan_expr_requires(&t.node, needs_core, needs_str);
            }
            for b in &l.bindings {
                scan_expr_requires(&b.value.node, needs_core, needs_str);
            }
            scan_expr_requires(&l.body.node, needs_core, needs_str);
        }
        Expr::Recur(args) => {
            for a in args {
                scan_expr_requires(&a.node, needs_core, needs_str);
            }
        }
        Expr::WaitForSignal(w) => {
            *needs_core = true;
            if let Some(ow) = &w.on_wait {
                scan_expr_requires(&ow.body.node, needs_core, needs_str);
            }
        }
        Expr::AiAgent(_)
        | Expr::Delay(_)
        | Expr::Journal(_)
        | Expr::WaitForInstances(_)
        | Expr::SetState(_)
        | Expr::GetState(_)
        | Expr::Log(_)
        | Expr::Error(_) => {
            *needs_core = true;
        }
        Expr::Agent(a) => {
            for v in a.input.values() {
                scan_expr_requires(&v.node, needs_core, needs_str);
            }
            if let Some(c) = &a.connection {
                scan_expr_requires(&c.node, needs_core, needs_str);
            }
            if let Some(t) = &a.timeout_ms {
                scan_expr_requires(&t.node, needs_core, needs_str);
            }
        }
        Expr::EmbedWorkflow(e) => {
            for v in e.input.values() {
                scan_expr_requires(&v.node, needs_core, needs_str);
            }
            if let Some(t) = &e.timeout_ms {
                scan_expr_requires(&t.node, needs_core, needs_str);
            }
        }
        Expr::Nil
        | Expr::Bool(_)
        | Expr::Int(_)
        | Expr::BigInt(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Keyword(_)
        | Expr::Path(_) => {}
    }
}

fn ensure_agent_require_alias(reqs: &mut Vec<RequireSpec>, agent_id: &str) -> String {
    if let Some(existing) = reqs
        .iter()
        .find(|r| matches!(r.kind, RequireKind::Agent) && r.namespace == agent_id)
    {
        return existing.call_name().to_string();
    }
    let taken: HashSet<String> = reqs.iter().map(|r| r.call_name().to_string()).collect();
    let base = agent_id.rsplit('.').next().unwrap_or(agent_id);
    let alias = if !taken.contains(base) {
        base.to_string()
    } else if !taken.contains(agent_id) {
        agent_id.to_string()
    } else {
        let mut n = 2usize;
        loop {
            let cand = format!("{base}-{n}");
            if !taken.contains(&cand) {
                break cand;
            }
            n += 1;
        }
    };
    reqs.push(RequireSpec {
        namespace: agent_id.to_string(),
        alias: Some(alias.clone()),
        kind: RequireKind::Agent,
        span: Span::default(),
    });
    alias
}

fn ensure_workflow_require_alias(reqs: &mut Vec<RequireSpec>, child_workflow_id: &str) -> String {
    let ns = format!("workflow.{child_workflow_id}");
    if let Some(existing) = reqs
        .iter()
        .find(|r| matches!(r.kind, RequireKind::Workflow { .. }) && r.namespace == ns)
    {
        return existing.call_name().to_string();
    }
    let taken: HashSet<String> = reqs.iter().map(|r| r.call_name().to_string()).collect();
    let alias = if !taken.contains(child_workflow_id) {
        child_workflow_id.to_string()
    } else {
        let mut n = 2usize;
        loop {
            let cand = format!("{child_workflow_id}-{n}");
            if !taken.contains(&cand) {
                break cand;
            }
            n += 1;
        }
    };
    reqs.push(RequireSpec {
        namespace: ns,
        alias: Some(alias.clone()),
        kind: RequireKind::Workflow {
            version: LispChildVersion::Latest,
        },
        span: Span::default(),
    });
    alias
}

// ============================================================================
// Insert / Delete / Move Handlers
// ============================================================================

fn build_let_binding(
    wf: &LispWorkflow,
    binding_name: Option<String>,
    new_expr: Spanned<Expr>,
) -> Result<LetBinding, Diagnostic> {
    let reqs = parse_reqs_with_defaults(&wf.requires);
    let pattern = match binding_name.as_deref().map(str::trim) {
        None | Some("") | Some("_") => LetPattern::Wildcard,
        Some(pat_str) => parse_let_pattern_str(pat_str, &reqs, &wf.helpers)?,
    };
    Ok(LetBinding {
        pattern,
        value: new_expr,
    })
}

fn prepend_binding_to_expr(target: &mut Spanned<Expr>, binding: LetBinding) {
    match &mut target.node {
        Expr::Let { bindings, .. } => {
            bindings.insert(0, binding);
        }
        _ => {
            let old = std::mem::replace(&mut target.node, Expr::Nil);
            target.node = Expr::Let {
                bindings: vec![binding],
                body: Box::new(Spanned::new(old, target.span)),
            };
        }
    }
}

fn expr_from_binding(b: LetBinding) -> Spanned<Expr> {
    if matches!(b.pattern, LetPattern::Wildcard) {
        return b.value;
    }
    let tail = if let Some(name) = b.pattern.single_name() {
        Expr::Path(PathExpr {
            root: name.to_string(),
            segments: Vec::new(),
        })
    } else if let Some(first) = b.pattern.bound_names().first() {
        Expr::Path(PathExpr {
            root: (*first).to_string(),
            segments: Vec::new(),
        })
    } else {
        Expr::Nil
    };
    Spanned::new(
        Expr::Let {
            bindings: vec![b],
            body: Box::new(Spanned::new(tail, Span::default())),
        },
        Span::default(),
    )
}

fn wrap_tail_with_binding(
    target: &mut Spanned<Expr>,
    new_binding: LetBinding,
    used_ids: &mut HashSet<String>,
) {
    let mut old = std::mem::replace(&mut target.node, Expr::Nil);
    materialize_inherited_step_ids(&mut old, None, used_ids);
    let old_spanned = Spanned::new(old, target.span);
    if matches!(new_binding.pattern, LetPattern::Wildcard) && new_binding.value.node.is_effectful()
    {
        target.node = Expr::Let {
            bindings: vec![LetBinding {
                pattern: LetPattern::Wildcard,
                value: old_spanned,
            }],
            body: Box::new(new_binding.value),
        };
    } else {
        let tail = if let Some(name) = new_binding.pattern.single_name() {
            Expr::Path(PathExpr {
                root: name.to_string(),
                segments: Vec::new(),
            })
        } else if let Some(first) = new_binding.pattern.bound_names().first() {
            Expr::Path(PathExpr {
                root: (*first).to_string(),
                segments: Vec::new(),
            })
        } else {
            Expr::Nil
        };
        target.node = Expr::Let {
            bindings: vec![
                LetBinding {
                    pattern: LetPattern::Wildcard,
                    value: old_spanned,
                },
                new_binding,
            ],
            body: Box::new(Spanned::new(tail, Span::default())),
        };
    }
}

fn handle_insert_at(
    wf: &mut LispWorkflow,
    anchor: InsertAnchor,
    binding_name: Option<String>,
    expr_source: &str,
    ensure_requires: &[RequireSpecInput],
) -> Result<(), Diagnostic> {
    apply_explicit_requires(&mut wf.requires, ensure_requires)?;
    let new_expr = parse_expr_in_wf(wf, expr_source)?;
    ensure_requires_for_expr(&mut wf.requires, &new_expr.node);
    let mut new_binding = build_let_binding(wf, binding_name, new_expr)?;
    let mut used_ids = HashSet::new();
    collect_used_step_ids(&wf.body.node, None, &mut used_ids);
    let new_bn = new_binding.pattern.single_name().map(str::to_string);
    ensure_valid_checkpoint_ids_for_new_subtree(
        &mut new_binding.value.node,
        new_bn.as_deref(),
        &mut used_ids,
    );

    match anchor {
        InsertAnchor::WorkflowStart => {
            prepend_binding_to_expr(&mut wf.body, new_binding);
            Ok(())
        }
        InsertAnchor::AfterNode { after_node_id } if after_node_id == "start" => {
            prepend_binding_to_expr(&mut wf.body, new_binding);
            Ok(())
        }
        InsertAnchor::AfterNode { after_node_id } if after_node_id == "finish" => {
            Err(Diagnostic::error(
                "L040",
                "cannot insert a step after `finish`",
                Span::default(),
            ))
        }
        InsertAnchor::AfterNode { after_node_id } => {
            let path = resolve_target_path(wf, &after_node_id)?;

            if let Some((&last, parent_path)) = path.split_last() {
                match last {
                    AstHop::LetBinding(idx) => {
                        let parent =
                            expr_at_path_mut(&mut wf.body, parent_path).ok_or_else(|| {
                                Diagnostic::error("L041", "parent `let` not found", Span::default())
                            })?;
                        if let Expr::Let { bindings, .. } = &mut parent.node {
                            bindings.insert(idx + 1, new_binding);
                            return Ok(());
                        }
                    }
                    AstHop::DoItem(idx) => {
                        let parent =
                            expr_at_path_mut(&mut wf.body, parent_path).ok_or_else(|| {
                                Diagnostic::error("L041", "parent `do` not found", Span::default())
                            })?;
                        if let Expr::Do(exprs) = &mut parent.node {
                            if idx + 1 == exprs.len() {
                                wrap_tail_with_binding(&mut exprs[idx], new_binding, &mut used_ids);
                            } else {
                                let rest = exprs.split_off(idx + 1);
                                let rest_expr = if rest.len() == 1 {
                                    rest.into_iter().next().unwrap()
                                } else {
                                    Spanned::new(Expr::Do(rest), Span::default())
                                };
                                exprs.push(Spanned::new(
                                    Expr::Let {
                                        bindings: vec![new_binding],
                                        body: Box::new(rest_expr),
                                    },
                                    Span::default(),
                                ));
                            }
                            return Ok(());
                        }
                    }
                    AstHop::LetBody => {
                        let parent =
                            expr_at_path_mut(&mut wf.body, parent_path).ok_or_else(|| {
                                Diagnostic::error("L041", "parent `let` not found", Span::default())
                            })?;
                        if let Expr::Let { bindings, body } = &mut parent.node {
                            let mut old = std::mem::replace(&mut body.node, Expr::Nil);
                            materialize_inherited_step_ids(&mut old, None, &mut used_ids);
                            bindings.push(LetBinding {
                                pattern: LetPattern::Wildcard,
                                value: Spanned::new(old, body.span),
                            });
                            if matches!(new_binding.pattern, LetPattern::Wildcard)
                                && new_binding.value.node.is_effectful()
                            {
                                **body = new_binding.value;
                            } else {
                                let tail = if let Some(name) = new_binding.pattern.single_name() {
                                    Expr::Path(PathExpr {
                                        root: name.to_string(),
                                        segments: Vec::new(),
                                    })
                                } else if let Some(first) =
                                    new_binding.pattern.bound_names().first()
                                {
                                    Expr::Path(PathExpr {
                                        root: (*first).to_string(),
                                        segments: Vec::new(),
                                    })
                                } else {
                                    Expr::Nil
                                };
                                bindings.push(new_binding);
                                **body = Spanned::new(tail, Span::default());
                            }
                            return Ok(());
                        }
                    }
                    _ => {}
                }
            }

            let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
                Diagnostic::error(
                    "L041",
                    format!("target node `{after_node_id}` not found in AST"),
                    Span::default(),
                )
            })?;
            wrap_tail_with_binding(target, new_binding, &mut used_ids);
            Ok(())
        }
        InsertAnchor::IntoSlot {
            container_node_id,
            slot,
        } => {
            let path = resolve_target_path(wf, &container_node_id)?;
            let container = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
                Diagnostic::error(
                    "L041",
                    format!("container `{container_node_id}` not found in AST"),
                    Span::default(),
                )
            })?;
            insert_into_container_slot(&mut container.node, &container_node_id, &slot, new_binding)
        }
    }
}

fn insert_into_container_slot(
    container: &mut Expr,
    container_id: &str,
    slot: &str,
    new_binding: LetBinding,
) -> Result<(), Diagnostic> {
    match container {
        Expr::Parallel { branches } => {
            let Some(br_name) = slot.strip_prefix("branch:") else {
                return Err(Diagnostic::error(
                    "L040",
                    format!("invalid slot `{slot}` for parallel block `{container_id}`"),
                    Span::default(),
                ));
            };
            let br = branches
                .iter_mut()
                .find(|b| b.name.node == br_name)
                .ok_or_else(|| {
                    Diagnostic::error(
                        "L041",
                        format!("parallel branch `{br_name}` not found on `{container_id}`"),
                        Span::default(),
                    )
                })?;
            prepend_binding_to_expr(&mut br.value, new_binding);
            Ok(())
        }
        Expr::If {
            then_branch,
            else_branch,
            ..
        } => match slot {
            "then" => {
                prepend_binding_to_expr(then_branch, new_binding);
                Ok(())
            }
            "else" => {
                if let Some(el) = else_branch {
                    prepend_binding_to_expr(el, new_binding);
                } else {
                    *else_branch = Some(Box::new(expr_from_binding(new_binding)));
                }
                Ok(())
            }
            _ => Err(Diagnostic::error(
                "L040",
                format!("invalid slot `{slot}` for `if` `{container_id}`"),
                Span::default(),
            )),
        },
        Expr::Case {
            arms, else_branch, ..
        } => {
            if slot == "else" {
                if let Some(el) = else_branch {
                    prepend_binding_to_expr(el, new_binding);
                } else {
                    *else_branch = Some(Box::new(expr_from_binding(new_binding)));
                }
                return Ok(());
            }
            let idx = slot
                .strip_prefix("arm:")
                .and_then(|s| s.parse::<usize>().ok())
                .ok_or_else(|| {
                    Diagnostic::error(
                        "L040",
                        format!("invalid slot `{slot}` for `case` `{container_id}`"),
                        Span::default(),
                    )
                })?;
            let arm = arms.get_mut(idx).ok_or_else(|| {
                Diagnostic::error(
                    "L041",
                    format!("arm `{idx}` out of bounds on `case` `{container_id}`"),
                    Span::default(),
                )
            })?;
            prepend_binding_to_expr(&mut arm.1, new_binding);
            Ok(())
        }
        Expr::Cond { arms, else_branch } => {
            if slot == "else" {
                if let Some(el) = else_branch {
                    prepend_binding_to_expr(el, new_binding);
                } else {
                    *else_branch = Some(Box::new(expr_from_binding(new_binding)));
                }
                return Ok(());
            }
            let idx = slot
                .strip_prefix("arm:")
                .and_then(|s| s.parse::<usize>().ok())
                .ok_or_else(|| {
                    Diagnostic::error(
                        "L040",
                        format!("invalid slot `{slot}` for `cond` `{container_id}`"),
                        Span::default(),
                    )
                })?;
            let arm = arms.get_mut(idx).ok_or_else(|| {
                Diagnostic::error(
                    "L041",
                    format!("arm `{idx}` out of bounds on `cond` `{container_id}`"),
                    Span::default(),
                )
            })?;
            prepend_binding_to_expr(&mut arm.1, new_binding);
            Ok(())
        }
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            if slot == "body" {
                prepend_binding_to_expr(body, new_binding);
                return Ok(());
            }
            if slot == "catch:else" {
                if let Some(el) = else_branch {
                    prepend_binding_to_expr(el, new_binding);
                } else {
                    *else_branch = Some(Box::new(expr_from_binding(new_binding)));
                }
                return Ok(());
            }
            let idx = slot
                .strip_prefix("catch:")
                .and_then(|s| s.parse::<usize>().ok())
                .ok_or_else(|| {
                    Diagnostic::error(
                        "L040",
                        format!("invalid slot `{slot}` for `wf/try` `{container_id}`"),
                        Span::default(),
                    )
                })?;
            let arm = catch_arms.get_mut(idx).ok_or_else(|| {
                Diagnostic::error(
                    "L041",
                    format!("catch arm `{idx}` out of bounds on `wf/try` `{container_id}`"),
                    Span::default(),
                )
            })?;
            prepend_binding_to_expr(&mut arm.1, new_binding);
            Ok(())
        }
        Expr::Split(s) if slot == "body" => {
            prepend_binding_to_expr(&mut s.body, new_binding);
            Ok(())
        }
        Expr::Loop(w) if slot == "body" => {
            prepend_binding_to_expr(&mut w.body, new_binding);
            Ok(())
        }
        Expr::WaitForSignal(w) if slot == "on-wait" => {
            if let Some(ow) = &mut w.on_wait {
                prepend_binding_to_expr(&mut ow.body, new_binding);
            } else {
                w.on_wait = Some(OnWaitClause {
                    signal_var: Spanned::new("signal".to_string(), Span::default()),
                    body: Box::new(expr_from_binding(new_binding)),
                });
            }
            Ok(())
        }
        _ => Err(Diagnostic::error(
            "L040",
            format!("node `{container_id}` does not support slot `{slot}`"),
            Span::default(),
        )),
    }
}

fn handle_delete_node(wf: &mut LispWorkflow, node_id: &str) -> Result<(), Diagnostic> {
    if node_id == "start" || node_id == "finish" || node_id.starts_with("merge:") {
        return Err(Diagnostic::error(
            "L040",
            format!("cannot delete structural node `{node_id}`"),
            Span::default(),
        ));
    }
    let path = resolve_target_path(wf, node_id)?;
    if let Some((&last, parent_path)) = path.split_last() {
        match last {
            AstHop::LetBinding(idx) => {
                let parent = expr_at_path_mut(&mut wf.body, parent_path).ok_or_else(|| {
                    Diagnostic::error("L041", "parent `let` not found", Span::default())
                })?;
                if let Expr::Let { bindings, body } = &mut parent.node {
                    bindings.remove(idx);
                    if bindings.is_empty() {
                        let unwrapped = std::mem::replace(&mut body.node, Expr::Nil);
                        parent.node = unwrapped;
                    }
                    return Ok(());
                }
            }
            AstHop::DoItem(idx) => {
                let parent = expr_at_path_mut(&mut wf.body, parent_path).ok_or_else(|| {
                    Diagnostic::error("L041", "parent `do` not found", Span::default())
                })?;
                if let Expr::Do(exprs) = &mut parent.node {
                    exprs.remove(idx);
                    if exprs.is_empty() {
                        parent.node = Expr::Nil;
                    } else if exprs.len() == 1 {
                        parent.node = exprs.pop().unwrap().node;
                    }
                    return Ok(());
                }
            }
            AstHop::IfElse => {
                let parent = expr_at_path_mut(&mut wf.body, parent_path).unwrap();
                if let Expr::If { else_branch, .. } = &mut parent.node {
                    *else_branch = None;
                    return Ok(());
                }
            }
            AstHop::CaseElse => {
                let parent = expr_at_path_mut(&mut wf.body, parent_path).unwrap();
                if let Expr::Case { else_branch, .. } = &mut parent.node {
                    *else_branch = None;
                    return Ok(());
                }
            }
            AstHop::CondElse => {
                let parent = expr_at_path_mut(&mut wf.body, parent_path).unwrap();
                if let Expr::Cond { else_branch, .. } = &mut parent.node {
                    *else_branch = None;
                    return Ok(());
                }
            }
            AstHop::TryElse => {
                let parent = expr_at_path_mut(&mut wf.body, parent_path).unwrap();
                if let Expr::Try {
                    catch_arms,
                    else_branch,
                    ..
                } = &mut parent.node
                {
                    if catch_arms.is_empty() {
                        *else_branch = Some(Box::new(Spanned::new(Expr::Nil, Span::default())));
                    } else {
                        *else_branch = None;
                    }
                    return Ok(());
                }
            }
            _ => {}
        }
    }

    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
        Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )
    })?;
    target.node = Expr::Nil;
    Ok(())
}

fn handle_move_binding(
    wf: &mut LispWorkflow,
    node_id: &str,
    direction: MoveDirection,
) -> Result<(), Diagnostic> {
    if node_id == "start" || node_id == "finish" || node_id.starts_with("merge:") {
        return Err(Diagnostic::error(
            "L040",
            format!("cannot move structural node `{node_id}`"),
            Span::default(),
        ));
    }
    let path = resolve_target_path(wf, node_id)?;
    let Some((&last, parent_path)) = path.split_last() else {
        return Err(Diagnostic::error(
            "L040",
            format!("node `{node_id}` is not inside a `let` or `do` block"),
            Span::default(),
        ));
    };
    match last {
        AstHop::LetBinding(idx) => {
            let parent = expr_at_path_mut(&mut wf.body, parent_path).ok_or_else(|| {
                Diagnostic::error("L041", "parent `let` not found", Span::default())
            })?;
            let Expr::Let { bindings, .. } = &mut parent.node else {
                return Err(Diagnostic::error("L041", "expected `let`", Span::default()));
            };
            match direction {
                MoveDirection::Up if idx > 0 => bindings.swap(idx, idx - 1),
                MoveDirection::Down if idx + 1 < bindings.len() => bindings.swap(idx, idx + 1),
                _ => {}
            }
            Ok(())
        }
        AstHop::DoItem(idx) => {
            let parent = expr_at_path_mut(&mut wf.body, parent_path).ok_or_else(|| {
                Diagnostic::error("L041", "parent `do` not found", Span::default())
            })?;
            let Expr::Do(exprs) = &parent.node else {
                return Err(Diagnostic::error("L041", "expected `do`", Span::default()));
            };
            let len = exprs.len();
            let swapped_pair = match direction {
                MoveDirection::Up if idx > 0 => Some((idx, idx - 1)),
                MoveDirection::Down if idx + 1 < len => Some((idx, idx + 1)),
                _ => None,
            };
            if let Some((a, b)) = swapped_pair {
                let involves_last = a + 1 == len || b + 1 == len;
                let mut used_ids = HashSet::new();
                if involves_last {
                    collect_used_step_ids(&wf.body.node, None, &mut used_ids);
                }
                let parent = expr_at_path_mut(&mut wf.body, parent_path).ok_or_else(|| {
                    Diagnostic::error("L041", "parent `do` not found", Span::default())
                })?;
                if let Expr::Do(exprs) = &mut parent.node {
                    exprs.swap(a, b);
                    if involves_last {
                        let moved_from_last = if a + 1 == len { b } else { a };
                        ensure_valid_checkpoint_ids(
                            &mut exprs[moved_from_last].node,
                            None,
                            &mut used_ids,
                        );
                    }
                }
            }
            Ok(())
        }
        _ => Err(Diagnostic::error(
            "L040",
            format!("node `{node_id}` is not directly bound in a `let` or `do` sequence"),
            Span::default(),
        )),
    }
}

// ============================================================================
// Inspector Edit Handlers
// ============================================================================

struct StepConfigPatch {
    id: Option<Option<String>>,
    name: Option<Option<String>>,
    breakpoint: Option<bool>,
    durable: Option<Option<bool>>,
    timeout_ms: Option<Option<String>>,
    max_retries: Option<Option<u32>>,
    retry_delay_ms: Option<Option<u64>>,
    duration_ms: Option<String>,
    log_level: Option<LispLogLevel>,
    message: Option<String>,
    context: Option<BTreeMap<String, String>>,
    error_category: Option<ErrorCategory>,
    error_code: Option<String>,
    error_severity: Option<Option<ErrorSeverity>>,
    state_values: Option<BTreeMap<String, String>>,
    instance_ids: Option<String>,
    wait_mode: Option<WaitForInstancesMode>,
    deadline_ms: Option<Option<String>>,
    response_schema: Option<BTreeMap<String, SchemaFieldInput>>,
    action_key: Option<Option<String>>,
    action_correlation: Option<BTreeMap<String, String>>,
    action_context: Option<BTreeMap<String, String>>,
    on_wait_signal_var: Option<Option<String>>,
    parallelism: Option<Option<String>>,
    batch_size: Option<Option<u32>>,
    dont_stop_on_failed: Option<Option<bool>>,
    max_iterations: Option<Option<u32>>,
}

fn parse_optional_expr_patch(
    wf: &LispWorkflow,
    patch: Option<Option<String>>,
) -> Result<Option<Option<Box<Spanned<Expr>>>>, Diagnostic> {
    match patch {
        None => Ok(None),
        Some(None) => Ok(Some(None)),
        Some(Some(src)) => {
            let expr = parse_expr_in_wf(wf, &src)?;
            Ok(Some(Some(Box::new(expr))))
        }
    }
}

fn parse_expr_map_from_strings(
    wf: &LispWorkflow,
    m: BTreeMap<String, String>,
) -> Result<BTreeMap<String, Spanned<Expr>>, Diagnostic> {
    let mut out = BTreeMap::new();
    for (k, v_src) in m {
        let v = parse_expr_in_wf(wf, &v_src)?;
        out.insert(k, v);
    }
    Ok(out)
}

fn convert_schema_field_input(
    wf: &LispWorkflow,
    input: SchemaFieldInput,
) -> Result<LispSchemaField, Diagnostic> {
    let reqs = parse_reqs_with_defaults(&wf.requires);
    let items = input
        .items
        .map(|i| convert_schema_field_input(wf, *i).map(Box::new))
        .transpose()?;
    let properties = input
        .properties
        .map(|props| {
            let mut out = BTreeMap::new();
            for (k, v) in props {
                out.insert(k, convert_schema_field_input(wf, v)?);
            }
            Ok::<_, Diagnostic>(out)
        })
        .transpose()?;
    let visible_when = input
        .visible_when
        .as_deref()
        .map(|s| parse_schema_condition_str(s, &reqs, &wf.helpers))
        .transpose()?;
    let required_when = input
        .required_when
        .as_deref()
        .map(|s| parse_schema_condition_str(s, &reqs, &wf.helpers))
        .transpose()?;
    Ok(LispSchemaField {
        field_type: input.field_type,
        description: input.description,
        required: input.required,
        nullable: input.nullable,
        default: input.default,
        example: input.example,
        items,
        enum_values: input.enum_values,
        integration: input.integration,
        properties,
        label: input.label,
        placeholder: input.placeholder,
        order: input.order,
        format: input.format,
        min: input.min,
        max: input.max,
        pattern: input.pattern,
        visible_when,
        required_when,
    })
}

fn convert_schema_map_input(
    wf: &LispWorkflow,
    m: BTreeMap<String, SchemaFieldInput>,
) -> Result<BTreeMap<String, LispSchemaField>, Diagnostic> {
    let mut out = BTreeMap::new();
    for (k, v) in m {
        out.insert(k, convert_schema_field_input(wf, v)?);
    }
    Ok(out)
}

fn handle_update_step_config(
    wf: &mut LispWorkflow,
    node_id: &str,
    patch: StepConfigPatch,
) -> Result<(), Diagnostic> {
    let path = resolve_target_path(wf, node_id)?;
    let timeout_patch = parse_optional_expr_patch(wf, patch.timeout_ms)?;
    let duration_parsed = patch
        .duration_ms
        .as_deref()
        .map(|s| parse_expr_in_wf(wf, s))
        .transpose()?;
    let message_parsed = patch
        .message
        .as_deref()
        .map(|s| parse_expr_in_wf(wf, s))
        .transpose()?;
    let context_parsed = patch
        .context
        .map(|m| parse_expr_map_from_strings(wf, m))
        .transpose()?;
    let state_values_parsed = patch
        .state_values
        .map(|m| parse_expr_map_from_strings(wf, m))
        .transpose()?;
    let instance_ids_parsed = patch
        .instance_ids
        .as_deref()
        .map(|s| parse_expr_in_wf(wf, s))
        .transpose()?;
    let deadline_patch = parse_optional_expr_patch(wf, patch.deadline_ms)?;
    let response_schema_parsed = patch
        .response_schema
        .map(|m| convert_schema_map_input(wf, m))
        .transpose()?;
    let action_corr_parsed = patch
        .action_correlation
        .map(|m| parse_expr_map_from_strings(wf, m))
        .transpose()?;
    let action_ctx_parsed = patch
        .action_context
        .map(|m| parse_expr_map_from_strings(wf, m))
        .transpose()?;
    let on_wait_var_patch = match patch.on_wait_signal_var {
        None => None,
        Some(None) => Some(None),
        Some(Some(v)) => Some(Some(parse_ident_str(&v, "signal variable")?.node)),
    };
    let parallelism_patch = match patch.parallelism {
        None => None,
        Some(None) => Some(None),
        Some(Some(p)) => Some(Some(parse_parallelism_str(&p)?)),
    };
    let batch_size_patch = match patch.batch_size {
        None => None,
        Some(None) => Some(None),
        Some(Some(n)) => Some(Some(NonZeroU32::new(n).ok_or_else(|| {
            Diagnostic::error("L023", "`:batch-size` must be positive", Span::default())
        })?)),
    };
    let max_iter_patch = match patch.max_iterations {
        None => None,
        Some(None) => Some(None),
        Some(Some(n)) => Some(Some(NonZeroU32::new(n).ok_or_else(|| {
            Diagnostic::error(
                "L023",
                "`:max-iterations` must be positive",
                Span::default(),
            )
        })?)),
    };

    let mut promoted_split = false;
    let id_cleared = matches!(patch.id, Some(None));
    let breakpoint_enabled = patch.breakpoint == Some(true);
    {
        let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
            Diagnostic::error(
                "L041",
                format!("node `{node_id}` not found"),
                Span::default(),
            )
        })?;
        if !target.node.is_effect_step() {
            return Err(Diagnostic::error(
                "L040",
                format!("node `{node_id}` is not an effectful step"),
                Span::default(),
            ));
        }

        if let Some(id_opt) = patch.id {
            set_step_id(&mut target.node, id_opt);
        }
        if let Some(name_opt) = patch.name {
            set_step_name(&mut target.node, name_opt);
        }
        if let Some(bp) = patch.breakpoint {
            set_step_breakpoint(&mut target.node, if bp { Some(true) } else { None });
        }
        if let Some(dur_opt) = patch.durable {
            match &mut target.node {
                Expr::Agent(s) => s.durable = dur_opt,
                Expr::AiAgent(s) => s.durable = dur_opt,
                Expr::EmbedWorkflow(s) => s.durable = dur_opt,
                Expr::Split(s) => s.durable = dur_opt,
                Expr::Loop(s) => s.durable = dur_opt,
                _ => {
                    return Err(Diagnostic::error(
                        "L040",
                        format!("step `{node_id}` does not support `:durable`"),
                        Span::default(),
                    ));
                }
            }
        }
        if let Some(t_opt) = timeout_patch {
            let ok = match &mut target.node {
                Expr::Agent(s) => {
                    s.timeout_ms = t_opt;
                    true
                }
                Expr::AiAgent(s) => {
                    s.timeout_ms = t_opt;
                    true
                }
                Expr::EmbedWorkflow(s) => {
                    s.timeout_ms = t_opt;
                    true
                }
                Expr::Split(s) => {
                    s.timeout_ms = t_opt;
                    true
                }
                Expr::Loop(s) => {
                    s.timeout_ms = t_opt;
                    true
                }
                Expr::WaitForSignal(s) => {
                    s.timeout_ms = t_opt;
                    true
                }
                _ => false,
            };
            if !ok {
                return Err(Diagnostic::error(
                    "L040",
                    format!("step `{node_id}` does not support `:timeout-ms`"),
                    Span::default(),
                ));
            }
        }
        if let Some(mr_opt) = patch.max_retries {
            match &mut target.node {
                Expr::Agent(s) => s.max_retries = mr_opt,
                Expr::AiAgent(s) => s.max_retries = mr_opt,
                Expr::EmbedWorkflow(s) => s.max_retries = mr_opt,
                Expr::Split(s) => s.max_retries = mr_opt,
                _ => {
                    return Err(Diagnostic::error(
                        "L040",
                        format!("step `{node_id}` does not support `:max-retries`"),
                        Span::default(),
                    ));
                }
            }
        }
        if let Some(rd_opt) = patch.retry_delay_ms {
            match &mut target.node {
                Expr::Agent(s) => s.retry_delay_ms = rd_opt,
                Expr::AiAgent(s) => s.retry_delay_ms = rd_opt,
                Expr::EmbedWorkflow(s) => s.retry_delay_ms = rd_opt,
                Expr::Split(s) => s.retry_delay_ms = rd_opt,
                _ => {
                    return Err(Diagnostic::error(
                        "L040",
                        format!("step `{node_id}` does not support `:retry-delay-ms`"),
                        Span::default(),
                    ));
                }
            }
        }

        // Step-specific mutations
        if let Some(dur) = duration_parsed {
            let Expr::Delay(d) = &mut target.node else {
                return Err(Diagnostic::error(
                    "L040",
                    format!("step `{node_id}` is not a `wf/delay` step"),
                    Span::default(),
                ));
            };
            *d.duration_ms = dur;
        }
        if let Some(lvl) = patch.log_level {
            let Expr::Log(l) = &mut target.node else {
                return Err(Diagnostic::error(
                    "L040",
                    format!("step `{node_id}` is not a `wf/log` step"),
                    Span::default(),
                ));
            };
            l.level = lvl;
        }
        if let Some(msg) = message_parsed {
            match &mut target.node {
                Expr::Log(l) => *l.message = msg,
                Expr::Error(e) => *e.message = msg,
                _ => {
                    return Err(Diagnostic::error(
                        "L040",
                        format!("step `{node_id}` does not have a `:message`"),
                        Span::default(),
                    ));
                }
            }
        }
        if let Some(ctx) = context_parsed {
            match &mut target.node {
                Expr::Log(l) => l.context = ctx,
                Expr::Error(e) => e.context = ctx,
                _ => {
                    return Err(Diagnostic::error(
                        "L040",
                        format!("step `{node_id}` does not have a `:context`"),
                        Span::default(),
                    ));
                }
            }
        }
        if let Some(cat) = patch.error_category {
            let Expr::Error(e) = &mut target.node else {
                return Err(Diagnostic::error(
                    "L040",
                    format!("step `{node_id}` is not a `wf/fail` step"),
                    Span::default(),
                ));
            };
            e.category = cat;
        }
        if let Some(code) = patch.error_code {
            let Expr::Error(e) = &mut target.node else {
                return Err(Diagnostic::error(
                    "L040",
                    format!("step `{node_id}` is not a `wf/fail` step"),
                    Span::default(),
                ));
            };
            e.code = code;
        }
        if let Some(sev_opt) = patch.error_severity {
            let Expr::Error(e) = &mut target.node else {
                return Err(Diagnostic::error(
                    "L040",
                    format!("step `{node_id}` is not a `wf/fail` step"),
                    Span::default(),
                ));
            };
            e.severity = sev_opt;
        }
        if let Some(sv) = state_values_parsed {
            let Expr::SetState(s) = &mut target.node else {
                return Err(Diagnostic::error(
                    "L040",
                    format!("step `{node_id}` is not a `wf/set-state` step"),
                    Span::default(),
                ));
            };
            s.values = sv;
        }
        if let Some(ids) = instance_ids_parsed {
            let Expr::WaitForInstances(w) = &mut target.node else {
                return Err(Diagnostic::error(
                    "L040",
                    format!("step `{node_id}` is not a `wf/wait-for-instances` step"),
                    Span::default(),
                ));
            };
            *w.instance_ids = ids;
        }
        if let Some(mode) = patch.wait_mode {
            let Expr::WaitForInstances(w) = &mut target.node else {
                return Err(Diagnostic::error(
                    "L040",
                    format!("step `{node_id}` is not a `wf/wait-for-instances` step"),
                    Span::default(),
                ));
            };
            w.mode = mode;
        }
        if let Some(dl) = deadline_patch {
            let Expr::WaitForInstances(w) = &mut target.node else {
                return Err(Diagnostic::error(
                    "L040",
                    format!("step `{node_id}` is not a `wf/wait-for-instances` step"),
                    Span::default(),
                ));
            };
            w.deadline_ms = dl;
        }
        if let Some(rs) = response_schema_parsed {
            let Expr::WaitForSignal(w) = &mut target.node else {
                return Err(Diagnostic::error(
                    "L040",
                    format!("step `{node_id}` is not a `wf/wait-for-signal` step"),
                    Span::default(),
                ));
            };
            w.response_schema = rs;
        }
        if let Some(ak) = patch.action_key {
            let Expr::WaitForSignal(w) = &mut target.node else {
                return Err(Diagnostic::error(
                    "L040",
                    format!("step `{node_id}` is not a `wf/wait-for-signal` step"),
                    Span::default(),
                ));
            };
            if let Some(k) = ak {
                let act = w.action.get_or_insert(LispWaitForSignalAction {
                    key: None,
                    correlation: BTreeMap::new(),
                    context: BTreeMap::new(),
                });
                act.key = Some(k);
            } else if let Some(act) = &mut w.action {
                act.key = None;
                if act.correlation.is_empty() && act.context.is_empty() {
                    w.action = None;
                }
            }
        }
        if let Some(corr) = action_corr_parsed {
            let Expr::WaitForSignal(w) = &mut target.node else {
                return Err(Diagnostic::error(
                    "L040",
                    format!("step `{node_id}` is not a `wf/wait-for-signal` step"),
                    Span::default(),
                ));
            };
            let act = w.action.get_or_insert(LispWaitForSignalAction {
                key: None,
                correlation: BTreeMap::new(),
                context: BTreeMap::new(),
            });
            act.correlation = corr;
        }
        if let Some(ctx) = action_ctx_parsed {
            let Expr::WaitForSignal(w) = &mut target.node else {
                return Err(Diagnostic::error(
                    "L040",
                    format!("step `{node_id}` is not a `wf/wait-for-signal` step"),
                    Span::default(),
                ));
            };
            let act = w.action.get_or_insert(LispWaitForSignalAction {
                key: None,
                correlation: BTreeMap::new(),
                context: BTreeMap::new(),
            });
            act.context = ctx;
        }
        if let Some(ow_patch) = on_wait_var_patch {
            let Expr::WaitForSignal(w) = &mut target.node else {
                return Err(Diagnostic::error(
                    "L040",
                    format!("step `{node_id}` is not a `wf/wait-for-signal` step"),
                    Span::default(),
                ));
            };
            match ow_patch {
                None => w.on_wait = None,
                Some(var) => {
                    if let Some(ow) = &mut w.on_wait {
                        ow.signal_var = Spanned::new(var, Span::default());
                    } else {
                        w.on_wait = Some(OnWaitClause {
                            signal_var: Spanned::new(var, Span::default()),
                            body: Box::new(Spanned::new(Expr::Nil, Span::default())),
                        });
                    }
                }
            }
        }
        if let Some(par_opt) = parallelism_patch {
            let Expr::Split(s) = &mut target.node else {
                return Err(Diagnostic::error(
                    "L040",
                    format!("step `{node_id}` is not a split (`mapv`/`pmap` over an effect)"),
                    Span::default(),
                ));
            };
            s.parallelism = par_opt;
        }
        if let Some(bs_opt) = batch_size_patch {
            let Expr::Split(s) = &mut target.node else {
                return Err(Diagnostic::error(
                    "L040",
                    format!("step `{node_id}` is not a split (`mapv`/`pmap` over an effect)"),
                    Span::default(),
                ));
            };
            s.batch_size = bs_opt;
        }
        if let Some(Some(true)) = patch.dont_stop_on_failed {
            return Err(dont_stop_on_failed_refused());
        }
        if let Some(Some(_)) = max_iter_patch {
            return Err(loop_shape_refused("maxIterations"));
        }

        if let Expr::Split(s) = &target.node
            && (s.id.is_some()
                || s.name.is_some()
                || s.parallelism.is_some()
                || s.batch_size.is_some()
                || s.max_retries.is_some()
                || s.retry_delay_ms.is_some()
                || s.timeout_ms.is_some()
                || s.durable.is_some()
                || s.breakpoint.is_some())
        {
            promoted_split = true;
        }
    }

    if id_cleared || breakpoint_enabled {
        ensure_updated_step_checkpoint_id(wf, &path);
        if let Some(target) = expr_at_path_mut(&mut wf.body, &path)
            && let Expr::Split(s) = &target.node
            && s.id.is_some()
        {
            promoted_split = true;
        }
    }
    if promoted_split {
        ensure_core_require(&mut wf.requires);
    }
    let body_clone = wf.body.node.clone();
    ensure_requires_for_expr(&mut wf.requires, &body_clone);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn handle_update_agent_step(
    wf: &mut LispWorkflow,
    node_id: &str,
    id: Option<Option<String>>,
    name: Option<Option<String>>,
    agent_id: Option<String>,
    capability_id: Option<String>,
    connection: Option<Option<String>>,
    inputs: Option<BTreeMap<String, String>>,
    max_retries: Option<Option<u32>>,
    retry_delay_ms: Option<Option<u64>>,
    timeout_ms: Option<Option<String>>,
    durable: Option<Option<bool>>,
    breakpoint: Option<bool>,
) -> Result<(), Diagnostic> {
    let path = resolve_target_path(wf, node_id)?;
    let conn_patch = parse_optional_expr_patch(wf, connection)?;
    let timeout_patch = parse_optional_expr_patch(wf, timeout_ms)?;
    let inputs_parsed = inputs
        .map(|m| parse_expr_map_from_strings(wf, m))
        .transpose()?;
    let new_alias = agent_id
        .as_deref()
        .map(|aid| ensure_agent_require_alias(&mut wf.requires, aid));

    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
        Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )
    })?;
    let Expr::Agent(a) = &mut target.node else {
        return Err(Diagnostic::error(
            "L040",
            format!("node `{node_id}` is not an Agent step"),
            Span::default(),
        ));
    };

    let id_cleared = matches!(id, Some(None));
    let breakpoint_enabled = breakpoint == Some(true);
    if let Some(id_opt) = id {
        a.id = id_opt;
    }
    if let Some(name_opt) = name {
        a.name = name_opt;
    }
    if let Some(aid) = agent_id {
        a.agent_id = aid;
        a.invoke_alias = new_alias;
    }
    if let Some(cap) = capability_id {
        a.capability_id = cap;
    }
    if let Some(conn_opt) = conn_patch {
        a.connection = conn_opt;
    }
    if let Some(inps) = inputs_parsed {
        a.input = inps;
    }
    if let Some(mr_opt) = max_retries {
        a.max_retries = mr_opt;
    }
    if let Some(rd_opt) = retry_delay_ms {
        a.retry_delay_ms = rd_opt;
    }
    if let Some(t_opt) = timeout_patch {
        a.timeout_ms = t_opt;
    }
    if let Some(dur_opt) = durable {
        a.durable = dur_opt;
    }
    if let Some(bp) = breakpoint {
        a.breakpoint = if bp { Some(true) } else { None };
    }
    if id_cleared || breakpoint_enabled {
        ensure_updated_step_checkpoint_id(wf, &path);
    }
    let body_clone = wf.body.node.clone();
    ensure_requires_for_expr(&mut wf.requires, &body_clone);
    Ok(())
}

struct AiAgentPatch {
    id: Option<Option<String>>,
    name: Option<Option<String>>,
    connection: Option<Option<String>>,
    system: Option<String>,
    user: Option<String>,
    model: Option<Option<String>>,
    temperature: Option<Option<String>>,
    max_tokens: Option<Option<String>>,
    max_iterations: Option<Option<u32>>,
    max_retries: Option<Option<u32>>,
    retry_delay_ms: Option<Option<u64>>,
    timeout_ms: Option<Option<String>>,
    turn_timeout_ms: Option<Option<u64>>,
    output_schema: Option<BTreeMap<String, SchemaFieldInput>>,
    tools: Option<BTreeMap<String, AiToolInput>>,
    memory: Option<Option<AiMemoryInput>>,
    mcp: Option<BTreeMap<String, AiMcpInput>>,
    durable: Option<Option<bool>>,
    breakpoint: Option<bool>,
}

fn handle_update_ai_agent_step(
    wf: &mut LispWorkflow,
    node_id: &str,
    patch: AiAgentPatch,
) -> Result<(), Diagnostic> {
    let path = resolve_target_path(wf, node_id)?;
    let conn_patch = parse_optional_expr_patch(wf, patch.connection)?;
    let system_parsed = patch
        .system
        .as_deref()
        .map(|s| parse_expr_in_wf(wf, s))
        .transpose()?;
    let user_parsed = patch
        .user
        .as_deref()
        .map(|s| parse_expr_in_wf(wf, s))
        .transpose()?;
    let model_patch = parse_optional_expr_patch(wf, patch.model)?;
    let temp_patch = parse_optional_expr_patch(wf, patch.temperature)?;
    let max_tok_patch = parse_optional_expr_patch(wf, patch.max_tokens)?;
    let timeout_patch = parse_optional_expr_patch(wf, patch.timeout_ms)?;
    let max_iter_patch = match patch.max_iterations {
        None => None,
        Some(None) => Some(None),
        Some(Some(n)) => Some(Some(NonZeroU32::new(n).ok_or_else(|| {
            Diagnostic::error(
                "L023",
                "`:max-iterations` must be positive",
                Span::default(),
            )
        })?)),
    };
    let output_schema_parsed = patch
        .output_schema
        .map(|m| convert_schema_map_input(wf, m))
        .transpose()?;
    let tools_parsed = patch
        .tools
        .map(|tm| {
            let mut out = BTreeMap::new();
            for (k, t) in tm {
                out.insert(k, convert_ai_tool_input(wf, t)?);
            }
            Ok::<_, Diagnostic>(out)
        })
        .transpose()?;
    let memory_patch = match patch.memory {
        None => None,
        Some(None) => Some(None),
        Some(Some(m)) => {
            let conn = m
                .connection
                .as_deref()
                .map(|s| parse_expr_in_wf(wf, s).map(Box::new))
                .transpose()?;
            let conv_id = Box::new(parse_expr_in_wf(wf, &m.conversation_id)?);
            let strategy = match m.strategy.as_deref() {
                None => None,
                Some("summarize") => Some(LispCompactionStrategy::Summarize),
                Some("sliding-window") => Some(LispCompactionStrategy::SlidingWindow),
                Some(other) => {
                    return Err(Diagnostic::error(
                        "L023",
                        format!("invalid `:strategy` `{other}`"),
                        Span::default(),
                    ));
                }
            };
            let max_messages = match m.max_messages {
                None => None,
                Some(n) => Some(NonZeroU32::new(n).ok_or_else(|| {
                    Diagnostic::error("L023", "`:max-messages` must be positive", Span::default())
                })?),
            };
            let compaction = if max_messages.is_some() || strategy.is_some() {
                Some(LispCompactionConfig {
                    max_messages,
                    strategy,
                })
            } else {
                None
            };
            Some(Some(LispAiMemory {
                agent_id: m.agent_id,
                connection: conn,
                conversation_id: conv_id,
                compaction,
            }))
        }
    };
    let mcp_parsed = patch
        .mcp
        .map(|mm| {
            let mut out = BTreeMap::new();
            for (k, srv) in mm {
                let conn = Box::new(parse_expr_in_wf(wf, &srv.connection)?);
                out.insert(k, LispAiMcpServer { connection: conn });
            }
            Ok::<_, Diagnostic>(out)
        })
        .transpose()?;

    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
        Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )
    })?;
    let Expr::AiAgent(a) = &mut target.node else {
        return Err(Diagnostic::error(
            "L040",
            format!("node `{node_id}` is not an AiAgent step"),
            Span::default(),
        ));
    };

    let id_cleared = matches!(patch.id, Some(None));
    let breakpoint_enabled = patch.breakpoint == Some(true);
    if let Some(id_opt) = patch.id {
        a.id = id_opt;
    }
    if let Some(name_opt) = patch.name {
        a.name = name_opt;
    }
    if let Some(conn_opt) = conn_patch {
        a.connection = conn_opt;
    }
    if let Some(sys) = system_parsed {
        *a.system = sys;
    }
    if let Some(usr) = user_parsed {
        *a.user = usr;
    }
    if let Some(m_opt) = model_patch {
        a.model = m_opt;
    }
    if let Some(t_opt) = temp_patch {
        a.temperature = t_opt;
    }
    if let Some(mt_opt) = max_tok_patch {
        a.max_tokens = mt_opt;
    }
    if let Some(mi_opt) = max_iter_patch {
        a.max_iterations = mi_opt;
    }
    if let Some(mr_opt) = patch.max_retries {
        a.max_retries = mr_opt;
    }
    if let Some(rd_opt) = patch.retry_delay_ms {
        a.retry_delay_ms = rd_opt;
    }
    if let Some(t_opt) = timeout_patch {
        a.timeout_ms = t_opt;
    }
    if let Some(tt_opt) = patch.turn_timeout_ms {
        a.turn_timeout_ms = tt_opt;
    }
    if let Some(os) = output_schema_parsed {
        a.output_schema = os;
    }
    if let Some(ts) = tools_parsed {
        a.tools = ts;
    }
    if let Some(mem_opt) = memory_patch {
        a.memory = mem_opt;
    }
    if let Some(ms) = mcp_parsed {
        a.mcp = ms;
    }
    if let Some(dur_opt) = patch.durable {
        a.durable = dur_opt;
    }
    if let Some(bp) = patch.breakpoint {
        a.breakpoint = if bp { Some(true) } else { None };
    }
    if id_cleared || breakpoint_enabled {
        ensure_updated_step_checkpoint_id(wf, &path);
    }
    let body_clone = wf.body.node.clone();
    ensure_requires_for_expr(&mut wf.requires, &body_clone);
    Ok(())
}

fn convert_ai_tool_input(wf: &LispWorkflow, input: AiToolInput) -> Result<LispAiTool, Diagnostic> {
    match input {
        AiToolInput::Agent {
            description,
            agent_id,
            capability_id,
            connection,
            fixed_inputs,
            max_retries,
            retry_delay_ms,
            timeout_ms,
        } => Ok(LispAiTool::Agent {
            description,
            agent_id,
            capability_id,
            connection: connection
                .as_deref()
                .map(|s| parse_expr_in_wf(wf, s).map(Box::new))
                .transpose()?,
            fixed_inputs: parse_expr_map_from_strings(wf, fixed_inputs)?,
            max_retries,
            retry_delay_ms,
            timeout_ms: timeout_ms
                .as_deref()
                .map(|s| parse_expr_in_wf(wf, s).map(Box::new))
                .transpose()?,
        }),
        AiToolInput::EmbedWorkflow {
            description,
            child_workflow_id,
            child_version,
            fixed_inputs,
            max_retries,
            retry_delay_ms,
            timeout_ms,
        } => {
            let cv = match child_version.as_deref() {
                None | Some("latest") | Some(":latest") => LispChildVersion::Latest,
                Some(v) => parse_child_version_str(v)?,
            };
            Ok(LispAiTool::EmbedWorkflow {
                description,
                child_workflow_id,
                child_version: cv,
                fixed_inputs: parse_expr_map_from_strings(wf, fixed_inputs)?,
                max_retries,
                retry_delay_ms,
                timeout_ms: timeout_ms
                    .as_deref()
                    .map(|s| parse_expr_in_wf(wf, s).map(Box::new))
                    .transpose()?,
            })
        }
        AiToolInput::WaitForSignal {
            description,
            timeout_ms,
            response_schema,
            action_key,
            action_correlation,
            action_context,
        } => {
            let action = if action_key.is_some()
                || !action_correlation.is_empty()
                || !action_context.is_empty()
            {
                Some(LispWaitForSignalAction {
                    key: action_key,
                    correlation: parse_expr_map_from_strings(wf, action_correlation)?,
                    context: parse_expr_map_from_strings(wf, action_context)?,
                })
            } else {
                None
            };
            Ok(LispAiTool::WaitForSignal {
                description,
                timeout_ms: timeout_ms
                    .as_deref()
                    .map(|s| parse_expr_in_wf(wf, s).map(Box::new))
                    .transpose()?,
                response_schema: convert_schema_map_input(wf, response_schema)?,
                action,
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_update_embed_step(
    wf: &mut LispWorkflow,
    node_id: &str,
    id: Option<Option<String>>,
    name: Option<Option<String>>,
    child_workflow_id: Option<String>,
    child_version: Option<String>,
    inputs: Option<BTreeMap<String, String>>,
    max_retries: Option<Option<u32>>,
    retry_delay_ms: Option<Option<u64>>,
    timeout_ms: Option<Option<String>>,
    durable: Option<Option<bool>>,
    breakpoint: Option<bool>,
) -> Result<(), Diagnostic> {
    let path = resolve_target_path(wf, node_id)?;
    let cv_parsed = match child_version.as_deref() {
        None => None,
        Some("latest") | Some(":latest") => Some(LispChildVersion::Latest),
        Some(v) => Some(parse_child_version_str(v)?),
    };
    let timeout_patch = parse_optional_expr_patch(wf, timeout_ms)?;
    let inputs_parsed = inputs
        .map(|m| parse_expr_map_from_strings(wf, m))
        .transpose()?;
    let new_alias = child_workflow_id
        .as_deref()
        .map(|cid| ensure_workflow_require_alias(&mut wf.requires, cid));

    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
        Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )
    })?;
    let Expr::EmbedWorkflow(e) = &mut target.node else {
        return Err(Diagnostic::error(
            "L040",
            format!("node `{node_id}` is not an EmbedWorkflow step"),
            Span::default(),
        ));
    };

    let id_cleared = matches!(id, Some(None));
    let breakpoint_enabled = breakpoint == Some(true);
    if let Some(id_opt) = id {
        e.id = id_opt;
    }
    if let Some(name_opt) = name {
        e.name = name_opt;
    }
    if let Some(cid) = child_workflow_id {
        e.child_workflow_id = cid;
        e.invoke_alias = new_alias;
    }
    if let Some(cv) = cv_parsed {
        e.child_version = cv;
    }
    if let Some(inps) = inputs_parsed {
        e.input = inps;
    }
    if let Some(mr_opt) = max_retries {
        e.max_retries = mr_opt;
    }
    if let Some(rd_opt) = retry_delay_ms {
        e.retry_delay_ms = rd_opt;
    }
    if let Some(t_opt) = timeout_patch {
        e.timeout_ms = t_opt;
    }
    if let Some(dur_opt) = durable {
        e.durable = dur_opt;
    }
    if let Some(bp) = breakpoint {
        e.breakpoint = if bp { Some(true) } else { None };
    }
    if id_cleared || breakpoint_enabled {
        ensure_updated_step_checkpoint_id(wf, &path);
    }
    let body_clone = wf.body.node.clone();
    ensure_requires_for_expr(&mut wf.requires, &body_clone);
    Ok(())
}

struct ControlExprPatch {
    cond_expr: Option<String>,
    scrutinee_expr: Option<String>,
    case_match_values: Option<Vec<Value>>,
    arm_tests: Option<Vec<String>>,
    error_var: Option<String>,
    catch_conds: Option<Vec<String>>,
    branch_names: Option<Vec<String>>,
    item_var: Option<String>,
    index_var: Option<Option<String>>,
    collection_expr: Option<String>,
    parallelism: Option<Option<String>>,
    batch_size: Option<Option<u32>>,
    dont_stop_on_failed: Option<Option<bool>>,
    prev_var: Option<String>,
    condition_expr: Option<String>,
    max_iterations: Option<Option<u32>>,
    id: Option<Option<String>>,
    name: Option<Option<String>>,
    max_retries: Option<Option<u32>>,
    retry_delay_ms: Option<Option<u64>>,
    timeout_ms: Option<Option<String>>,
    durable: Option<Option<bool>>,
    breakpoint: Option<bool>,
    remove_arm_index: Option<usize>,
    remove_else: Option<bool>,
}

fn json_to_case_literal(v: &Value, prev: Option<&CaseLiteral>) -> Result<CaseLiteral, Diagnostic> {
    match v {
        Value::Null => Ok(CaseLiteral::Nil),
        Value::Bool(b) => Ok(CaseLiteral::Bool(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(CaseLiteral::Int(i))
            } else {
                Ok(CaseLiteral::Float(n.as_f64().unwrap_or(0.0)))
            }
        }
        Value::String(s) => {
            if let Some(stripped) = s.strip_prefix(':') {
                let ident = parse_ident_str(stripped, "case keyword").map_err(|err| {
                    Diagnostic::error(
                        "L020",
                        format!("invalid `case` keyword literal `{s}`: {}", err.message),
                        Span::default(),
                    )
                })?;
                Ok(CaseLiteral::Keyword(ident.node))
            } else if matches!(prev, Some(CaseLiteral::Keyword(old)) if old == s) {
                Ok(CaseLiteral::Keyword(s.clone()))
            } else {
                Ok(CaseLiteral::Str(s.clone()))
            }
        }
        other => Ok(CaseLiteral::Str(other.to_string())),
    }
}

fn handle_update_control_expr(
    wf: &mut LispWorkflow,
    node_id: &str,
    patch: ControlExprPatch,
) -> Result<(), Diagnostic> {
    let path = resolve_target_path(wf, node_id)?;
    let wrapped = group_is_wrapped(wf, &path);

    let cond_parsed = patch
        .cond_expr
        .as_deref()
        .map(|s| parse_expr_in_wf(wf, s))
        .transpose()?;
    let scrutinee_parsed = patch
        .scrutinee_expr
        .as_deref()
        .map(|s| parse_expr_in_wf(wf, s))
        .transpose()?;
    let arm_tests_parsed = patch
        .arm_tests
        .map(|tests| {
            tests
                .iter()
                .map(|t| parse_expr_in_wf(wf, t))
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    let error_var_parsed = patch
        .error_var
        .as_deref()
        .map(|s| parse_ident_str(s, "error variable"))
        .transpose()?;
    let catch_conds_parsed = patch
        .catch_conds
        .map(|conds| {
            conds
                .iter()
                .map(|c| parse_expr_in_wf(wf, c))
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    let branch_names_parsed = patch
        .branch_names
        .map(|names| {
            let mut seen = HashSet::new();
            let mut out = Vec::with_capacity(names.len());
            for n in names {
                let ident = parse_ident_str(&n, "parallel branch name")?;
                if !seen.insert(ident.node.clone()) {
                    return Err(Diagnostic::error(
                        "L012",
                        format!("duplicate branch name `:{}`", ident.node),
                        Span::default(),
                    ));
                }
                out.push(ident);
            }
            Ok::<_, Diagnostic>(out)
        })
        .transpose()?;
    let item_var_parsed = patch
        .item_var
        .as_deref()
        .map(|s| parse_ident_str(s, "item variable"))
        .transpose()?;
    let index_var_patch = match patch.index_var {
        None => None,
        Some(None) => Some(None),
        Some(Some(s)) => Some(Some(parse_ident_str(&s, "index variable")?)),
    };
    let collection_parsed = patch
        .collection_expr
        .as_deref()
        .map(|s| parse_expr_in_wf(wf, s))
        .transpose()?;
    let parallelism_patch = match patch.parallelism {
        None => None,
        Some(None) => Some(None),
        Some(Some(s)) => Some(Some(parse_parallelism_str(&s)?)),
    };
    let batch_size_patch = match patch.batch_size {
        None => None,
        Some(None) => Some(None),
        Some(Some(n)) => Some(Some(NonZeroU32::new(n).ok_or_else(|| {
            Diagnostic::error("L023", "`:batch-size` must be positive", Span::default())
        })?)),
    };
    let prev_var_parsed = patch
        .prev_var
        .as_deref()
        .map(|s| parse_ident_str(s, "prev variable"))
        .transpose()?;
    let condition_parsed = patch
        .condition_expr
        .as_deref()
        .map(|s| parse_expr_in_wf(wf, s))
        .transpose()?;
    let max_iter_patch = match patch.max_iterations {
        None => None,
        Some(None) => Some(None),
        Some(Some(n)) => Some(Some(NonZeroU32::new(n).ok_or_else(|| {
            Diagnostic::error(
                "L023",
                "`:max-iterations` must be positive",
                Span::default(),
            )
        })?)),
    };
    let timeout_patch = parse_optional_expr_patch(wf, patch.timeout_ms)?;

    let mut promoted_split = false;
    let id_cleared = matches!(patch.id, Some(None));
    let breakpoint_enabled = patch.breakpoint == Some(true);
    {
        let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
            Diagnostic::error(
                "L041",
                format!("node `{node_id}` not found"),
                Span::default(),
            )
        })?;
        match &mut target.node {
            Expr::If {
                cond, else_branch, ..
            } => {
                if let Some(c) = cond_parsed {
                    **cond = c;
                }
                if patch.remove_else == Some(true) {
                    *else_branch = None;
                }
            }
            Expr::Case {
                scrutinee,
                arms,
                else_branch,
            } => {
                if let Some(s) = scrutinee_parsed {
                    **scrutinee = s;
                }
                if let Some(vals) = patch.case_match_values {
                    if vals.len() != arms.len() {
                        return Err(Diagnostic::error(
                            "L040",
                            format!(
                                "caseMatchValues length ({}) does not match arm count ({})",
                                vals.len(),
                                arms.len()
                            ),
                            Span::default(),
                        ));
                    }
                    let parsed_lits = arms
                        .iter()
                        .zip(vals.iter())
                        .map(|((lit, _), v)| json_to_case_literal(v, Some(&lit.node)))
                        .collect::<Result<Vec<_>, _>>()?;
                    for ((lit, _), new_lit) in arms.iter_mut().zip(parsed_lits) {
                        lit.node = new_lit;
                    }
                }
                if let Some(idx) = patch.remove_arm_index {
                    if idx >= arms.len() {
                        return Err(Diagnostic::error(
                            "L041",
                            format!("arm index `{idx}` out of bounds"),
                            Span::default(),
                        ));
                    }
                    if arms.len() <= 1 {
                        return Err(Diagnostic::error(
                            "L022",
                            "`case` must keep at least one match arm",
                            Span::default(),
                        ));
                    }
                    arms.remove(idx);
                }
                if patch.remove_else == Some(true) {
                    *else_branch = None;
                }
            }
            Expr::Cond { arms, else_branch } => {
                if let Some(tests) = arm_tests_parsed {
                    if tests.len() != arms.len() {
                        return Err(Diagnostic::error(
                            "L040",
                            format!(
                                "armTests length ({}) does not match arm count ({})",
                                tests.len(),
                                arms.len()
                            ),
                            Span::default(),
                        ));
                    }
                    for ((t, _), new_t) in arms.iter_mut().zip(tests) {
                        *t = new_t;
                    }
                }
                if let Some(idx) = patch.remove_arm_index {
                    if idx >= arms.len() {
                        return Err(Diagnostic::error(
                            "L041",
                            format!("arm index `{idx}` out of bounds"),
                            Span::default(),
                        ));
                    }
                    if arms.len() <= 1 && else_branch.is_none() {
                        return Err(Diagnostic::error(
                            "L022",
                            "`cond` cannot remove its last arm without an `:else` branch",
                            Span::default(),
                        ));
                    }
                    arms.remove(idx);
                }
                if patch.remove_else == Some(true) {
                    if arms.is_empty() {
                        return Err(Diagnostic::error(
                            "L022",
                            "`cond` cannot remove `:else` when it has no conditional arms",
                            Span::default(),
                        ));
                    }
                    *else_branch = None;
                }
            }
            Expr::Try {
                error_var,
                catch_arms,
                else_branch,
                ..
            } => {
                if let Some(ev) = error_var_parsed {
                    *error_var = ev;
                }
                if let Some(conds) = catch_conds_parsed {
                    if conds.len() != catch_arms.len() {
                        return Err(Diagnostic::error(
                            "L040",
                            format!(
                                "catchConds length ({}) does not match catch arm count ({})",
                                conds.len(),
                                catch_arms.len()
                            ),
                            Span::default(),
                        ));
                    }
                    for ((c, _), new_c) in catch_arms.iter_mut().zip(conds) {
                        *c = new_c;
                    }
                }
                if let Some(idx) = patch.remove_arm_index {
                    if idx >= catch_arms.len() {
                        return Err(Diagnostic::error(
                            "L041",
                            format!("catch arm index `{idx}` out of bounds"),
                            Span::default(),
                        ));
                    }
                    catch_arms.remove(idx);
                    if catch_arms.is_empty() && else_branch.is_none() {
                        *else_branch = Some(Box::new(Spanned::new(Expr::Nil, Span::default())));
                    }
                }
                if patch.remove_else == Some(true) {
                    if catch_arms.is_empty() {
                        *else_branch = Some(Box::new(Spanned::new(Expr::Nil, Span::default())));
                    } else {
                        *else_branch = None;
                    }
                }
            }
            Expr::Parallel { branches } => {
                if let Some(names) = branch_names_parsed {
                    // A future's name is what its `@` reads use: only the group of a `let` a
                    // wrap made, whose reads are its result map, is renamed here.
                    if !wrapped
                        && names.len() == branches.len()
                        && names
                            .iter()
                            .zip(branches.iter())
                            .any(|(n, b)| n.node != b.name.node)
                    {
                        return Err(Diagnostic::error(
                            "L040",
                            "a future's name is what `@` reads it by: rename it in the source",
                            Span::default(),
                        ));
                    }
                    if names.len() != branches.len() {
                        return Err(Diagnostic::error(
                            "L040",
                            format!(
                                "branchNames length ({}) does not match branch count ({})",
                                names.len(),
                                branches.len()
                            ),
                            Span::default(),
                        ));
                    }
                    let mut taken_branches = std::mem::take(branches);
                    let mut used_ids = HashSet::new();
                    collect_used_step_ids(&wf.body.node, None, &mut used_ids);
                    for br in &taken_branches {
                        collect_used_step_ids(&br.value.node, None, &mut used_ids);
                    }
                    for (br, n) in taken_branches.iter_mut().zip(names) {
                        br.name = n;
                        ensure_valid_checkpoint_ids(
                            &mut br.value.node,
                            Some(&br.name.node),
                            &mut used_ids,
                        );
                    }
                    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
                        Diagnostic::error(
                            "L041",
                            format!("node `{node_id}` not found"),
                            Span::default(),
                        )
                    })?;
                    if let Expr::Parallel { branches } = &mut target.node {
                        *branches = taken_branches;
                    }
                    refresh_futures_let(wf, &path, wrapped);
                }
            }
            Expr::Split(s) => {
                if let Some(iv) = item_var_parsed {
                    s.item_var = iv;
                }
                if let Some(idx_opt) = index_var_patch {
                    s.index_var = idx_opt;
                }
                if let Some(coll) = collection_parsed {
                    *s.collection = coll;
                }
                if let Some(p_opt) = parallelism_patch {
                    s.parallelism = p_opt;
                }
                if let Some(bs_opt) = batch_size_patch {
                    s.batch_size = bs_opt;
                }
                if let Some(Some(true)) = patch.dont_stop_on_failed {
                    return Err(dont_stop_on_failed_refused());
                }
                if let Some(id_opt) = patch.id {
                    s.id = id_opt;
                }
                if let Some(name_opt) = patch.name {
                    s.name = name_opt;
                }
                if let Some(mr_opt) = patch.max_retries {
                    s.max_retries = mr_opt;
                }
                if let Some(rd_opt) = patch.retry_delay_ms {
                    s.retry_delay_ms = rd_opt;
                }
                if let Some(t_opt) = timeout_patch {
                    s.timeout_ms = t_opt;
                }
                if let Some(dur_opt) = patch.durable {
                    s.durable = dur_opt;
                }
                if let Some(bp) = patch.breakpoint {
                    s.breakpoint = if bp { Some(true) } else { None };
                }
                if s.id.is_some()
                    || s.name.is_some()
                    || s.parallelism.is_some()
                    || s.batch_size.is_some()
                    || s.max_retries.is_some()
                    || s.retry_delay_ms.is_some()
                    || s.timeout_ms.is_some()
                    || s.durable.is_some()
                    || s.breakpoint.is_some()
                {
                    promoted_split = true;
                }
            }
            Expr::Loop(w) => {
                if prev_var_parsed.is_some() {
                    return Err(loop_shape_refused("prevVar"));
                }
                if let Some(Some(_)) = index_var_patch {
                    return Err(loop_shape_refused("indexVar"));
                }
                if condition_parsed.is_some() {
                    return Err(loop_shape_refused("conditionExpr"));
                }
                if let Some(Some(_)) = max_iter_patch {
                    return Err(loop_shape_refused("maxIterations"));
                }
                if let Some(id_opt) = patch.id {
                    w.id = id_opt;
                }
                if let Some(name_opt) = patch.name {
                    w.name = name_opt;
                }
                if let Some(t_opt) = timeout_patch {
                    w.timeout_ms = t_opt;
                }
                if let Some(dur_opt) = patch.durable {
                    w.durable = dur_opt;
                }
                if let Some(bp) = patch.breakpoint {
                    w.breakpoint = if bp { Some(true) } else { None };
                }
            }
            _ => {
                return Err(Diagnostic::error(
                    "L040",
                    format!("node `{node_id}` is not a control-flow container"),
                    Span::default(),
                ));
            }
        }
    }

    if id_cleared || breakpoint_enabled {
        ensure_updated_step_checkpoint_id(wf, &path);
        if let Some(target) = expr_at_path_mut(&mut wf.body, &path)
            && let Expr::Split(s) = &target.node
            && s.id.is_some()
        {
            promoted_split = true;
        }
    }
    if promoted_split {
        ensure_core_require(&mut wf.requires);
    }
    let body_clone = wf.body.node.clone();
    ensure_requires_for_expr(&mut wf.requires, &body_clone);
    Ok(())
}

fn handle_update_binding_expr(
    wf: &mut LispWorkflow,
    node_id: &str,
    pattern: Option<&str>,
    expr_source: Option<&str>,
) -> Result<(), Diagnostic> {
    let path = resolve_target_path(wf, node_id)?;
    let Some((&AstHop::LetBinding(idx), parent_path)) = path.split_last() else {
        return Err(Diagnostic::error(
            "L040",
            format!("node `{node_id}` is not a `let` binding"),
            Span::default(),
        ));
    };

    let reqs = parse_reqs_with_defaults(&wf.requires);
    let parsed_pattern = pattern
        .map(|p| parse_let_pattern_str(p, &reqs, &wf.helpers))
        .transpose()?;
    let parsed_expr = expr_source.map(|s| parse_expr_in_wf(wf, s)).transpose()?;

    if let Some(ref e) = parsed_expr {
        ensure_requires_for_expr(&mut wf.requires, &e.node);
    }

    let mut saved_binding = {
        let parent = expr_at_path_mut(&mut wf.body, parent_path)
            .ok_or_else(|| Diagnostic::error("L041", "parent `let` not found", Span::default()))?;
        let Expr::Let { bindings, .. } = &mut parent.node else {
            return Err(Diagnostic::error("L041", "expected `let`", Span::default()));
        };
        if idx >= bindings.len() {
            return Err(Diagnostic::error(
                "L041",
                "binding index out of bounds",
                Span::default(),
            ));
        }
        std::mem::replace(
            &mut bindings[idx],
            LetBinding {
                pattern: LetPattern::Wildcard,
                value: Spanned::new(Expr::Nil, Span::default()),
            },
        )
    };

    let mut used_ids = HashSet::new();
    collect_used_step_ids(&wf.body.node, None, &mut used_ids);

    if let Some(pat) = parsed_pattern {
        saved_binding.pattern = pat;
    }
    if let Some(val) = parsed_expr {
        saved_binding.value = val;
    }
    let bn = saved_binding.pattern.single_name().map(str::to_string);
    ensure_valid_checkpoint_ids_for_new_subtree(
        &mut saved_binding.value.node,
        bn.as_deref(),
        &mut used_ids,
    );

    let parent = expr_at_path_mut(&mut wf.body, parent_path)
        .ok_or_else(|| Diagnostic::error("L041", "parent `let` not found", Span::default()))?;
    if let Expr::Let { bindings, .. } = &mut parent.node {
        bindings[idx] = saved_binding;
    }
    Ok(())
}

fn handle_update_return_expr(wf: &mut LispWorkflow, expr_source: &str) -> Result<(), Diagnostic> {
    let new_expr = parse_expr_in_wf(wf, expr_source)?;
    ensure_requires_for_expr(&mut wf.requires, &new_expr.node);
    let mut used_ids = HashSet::new();
    collect_used_step_ids(&wf.body.node, None, &mut used_ids);
    replace_tail_return_expr(&mut wf.body, new_expr, &mut used_ids);
    Ok(())
}

fn replace_tail_return_expr(
    target: &mut Spanned<Expr>,
    mut new_expr: Spanned<Expr>,
    used_ids: &mut HashSet<String>,
) {
    match &mut target.node {
        Expr::Let { body, .. } => replace_tail_return_expr(body, new_expr, used_ids),
        Expr::Do(exprs) => {
            if let Some(last) = exprs.last_mut() {
                replace_tail_return_expr(last, new_expr, used_ids);
            } else {
                ensure_valid_checkpoint_ids_for_new_subtree(&mut new_expr.node, None, used_ids);
                exprs.push(new_expr);
            }
        }
        other if !other.is_effectful() => {
            ensure_valid_checkpoint_ids_for_new_subtree(&mut new_expr.node, None, used_ids);
            // The new return value takes the old one's place, and keeps the note above it.
            new_expr.span = target.span;
            *target = new_expr;
        }
        _ => {
            let mut old = std::mem::replace(&mut target.node, Expr::Nil);
            materialize_inherited_step_ids(&mut old, None, used_ids);
            ensure_valid_checkpoint_ids_for_new_subtree(&mut new_expr.node, None, used_ids);
            target.node = Expr::Let {
                bindings: vec![LetBinding {
                    pattern: LetPattern::Wildcard,
                    value: Spanned::new(old, target.span),
                }],
                body: Box::new(new_expr),
            };
        }
    }
}

// ============================================================================
// Container Refactor Handlers
// ============================================================================

fn handle_wrap_in_if(
    wf: &mut LispWorkflow,
    node_id: &str,
    cond_source: &str,
    else_source: Option<&str>,
) -> Result<(), Diagnostic> {
    let path = resolve_target_path(wf, node_id)?;
    let binding_name = binding_name_at_path(&wf.body.node, &path);
    let cond = parse_expr_in_wf(wf, cond_source)?;
    let mut else_expr = else_source.map(|s| parse_expr_in_wf(wf, s)).transpose()?;
    ensure_requires_for_expr(&mut wf.requires, &cond.node);
    if let Some(el) = &else_expr {
        ensure_requires_for_expr(&mut wf.requires, &el.node);
    }

    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
        Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )
    })?;
    let orig_span = target.span;
    let mut original = std::mem::replace(&mut target.node, Expr::Nil);
    let mut used_ids = HashSet::new();
    collect_used_step_ids(&wf.body.node, None, &mut used_ids);
    if let Some(el) = &else_expr {
        collect_explicit_step_ids(&el.node, &mut used_ids);
    }
    ensure_valid_checkpoint_ids(&mut original, binding_name.as_deref(), &mut used_ids);
    if let Some(el) = &mut else_expr {
        ensure_valid_checkpoint_ids_for_new_subtree(
            &mut el.node,
            binding_name.as_deref(),
            &mut used_ids,
        );
    }

    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
        Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )
    })?;
    target.node = Expr::If {
        cond: Box::new(cond),
        then_branch: Box::new(Spanned::new(original, orig_span)),
        else_branch: else_expr.map(Box::new),
    };
    Ok(())
}

fn handle_wrap_in_try(
    wf: &mut LispWorkflow,
    node_id: &str,
    error_var: Option<&str>,
    catch_cond_source: Option<&str>,
    catch_handler_source: Option<&str>,
    else_source: Option<&str>,
) -> Result<(), Diagnostic> {
    let path = resolve_target_path(wf, node_id)?;
    let binding_name = binding_name_at_path(&wf.body.node, &path);

    let err_ident = match error_var {
        Some(v) => parse_ident_str(v, "error variable")?,
        None => Spanned::new("err".to_string(), Span::default()),
    };

    let (mut catch_arms, mut else_branch) = if let Some(cond_src) = catch_cond_source {
        let cond = parse_expr_in_wf(wf, cond_src)?;
        let handler_src = catch_handler_source.unwrap_or("nil");
        let handler = parse_expr_in_wf(wf, handler_src)?;
        ensure_requires_for_expr(&mut wf.requires, &cond.node);
        ensure_requires_for_expr(&mut wf.requires, &handler.node);
        let el = else_source.map(|s| parse_expr_in_wf(wf, s)).transpose()?;
        if let Some(e) = &el {
            ensure_requires_for_expr(&mut wf.requires, &e.node);
        }
        (vec![(cond, handler)], el.map(Box::new))
    } else {
        let handler_src = else_source.or(catch_handler_source).unwrap_or("nil");
        let el = parse_expr_in_wf(wf, handler_src)?;
        ensure_requires_for_expr(&mut wf.requires, &el.node);
        (Vec::new(), Some(Box::new(el)))
    };

    ensure_core_require(&mut wf.requires);

    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
        Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )
    })?;
    let mut original = std::mem::replace(&mut target.node, Expr::Nil);
    let orig_span = target.span;
    let mut used_ids = HashSet::new();
    collect_used_step_ids(&wf.body.node, None, &mut used_ids);
    collect_used_step_ids(&original, None, &mut used_ids);
    for (_, handler) in &catch_arms {
        collect_explicit_step_ids(&handler.node, &mut used_ids);
    }
    if let Some(el) = &else_branch {
        collect_explicit_step_ids(&el.node, &mut used_ids);
    }
    materialize_inherited_step_ids(&mut original, binding_name.as_deref(), &mut used_ids);
    for (_, handler) in &mut catch_arms {
        ensure_valid_checkpoint_ids_for_new_subtree(
            &mut handler.node,
            binding_name.as_deref(),
            &mut used_ids,
        );
    }
    if let Some(el) = &mut else_branch {
        ensure_valid_checkpoint_ids_for_new_subtree(
            &mut el.node,
            binding_name.as_deref(),
            &mut used_ids,
        );
    }
    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
        Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )
    })?;
    target.node = Expr::Try {
        body: Box::new(Spanned::new(original, orig_span)),
        error_var: err_ident,
        catch_arms,
        else_branch,
    };
    Ok(())
}

fn handle_wrap_in_split(
    wf: &mut LispWorkflow,
    node_id: &str,
    collection_source: &str,
    item_var: Option<&str>,
    index_var: Option<&str>,
) -> Result<(), Diagnostic> {
    let path = resolve_target_path(wf, node_id)?;
    let direct_bn = direct_binding_name_at_path(&wf.body.node, &path);
    let binding_name = binding_name_at_path(&wf.body.node, &path);

    let collection = parse_expr_in_wf(wf, collection_source)?;
    ensure_requires_for_expr(&mut wf.requires, &collection.node);
    ensure_core_require(&mut wf.requires);

    let item_ident = match item_var {
        Some(v) => parse_ident_str(v, "item variable")?,
        None => Spanned::new("item".to_string(), Span::default()),
    };
    let index_ident = index_var
        .map(|v| parse_ident_str(v, "index variable"))
        .transpose()?;

    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
        Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )
    })?;
    let mut original = std::mem::replace(&mut target.node, Expr::Nil);
    let orig_span = target.span;
    let mut used_ids = HashSet::new();
    collect_used_step_ids(&wf.body.node, None, &mut used_ids);
    collect_used_step_ids(&original, None, &mut used_ids);
    materialize_inherited_step_ids(&mut original, None, &mut used_ids);
    // `(mapv (fn [item] ...) coll)`, or `map-indexed` with an index.
    let syntax = if index_ident.is_some() {
        SplitSyntax::MapIndexed
    } else {
        SplitSyntax::Mapv
    };
    let mut wrapped = Expr::Split(SplitExpr {
        id: None,
        name: None,
        syntax,
        item_var: item_ident,
        index_var: index_ident,
        collection: Box::new(collection),
        parallelism: None,
        batch_size: None,
        input_schema: BTreeMap::new(),
        output_schema: BTreeMap::new(),
        max_retries: None,
        retry_delay_ms: None,
        timeout_ms: None,
        durable: None,
        breakpoint: None,
        body: Box::new(Spanned::new(original, orig_span)),
    });
    if direct_bn.is_none() {
        materialize_step_id(&mut wrapped, None, &mut used_ids);
    } else if let Some(bn) = binding_name.as_deref()
        && used_ids.contains(bn)
    {
        materialize_step_id(&mut wrapped, Some(bn), &mut used_ids);
    }
    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
        Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )
    })?;
    target.node = wrapped;
    Ok(())
}

fn handle_wrap_in_while(
    wf: &mut LispWorkflow,
    node_id: &str,
    condition_source: &str,
    prev_var: Option<&str>,
    index_var: Option<&str>,
    max_iterations: Option<u32>,
) -> Result<(), Diagnostic> {
    let path = resolve_target_path(wf, node_id)?;
    let direct_bn = direct_binding_name_at_path(&wf.body.node, &path);
    let binding_name = binding_name_at_path(&wf.body.node, &path);

    let condition = parse_expr_in_wf(wf, condition_source)?;
    ensure_requires_for_expr(&mut wf.requires, &condition.node);
    ensure_core_require(&mut wf.requires);

    let prev_ident = match prev_var {
        Some(v) => parse_ident_str(v, "prev variable")?,
        None => Spanned::new("prev".to_string(), Span::default()),
    };
    let index_ident = index_var
        .map(|v| parse_ident_str(v, "index variable"))
        .transpose()?;
    let max_iter = max_iterations
        .map(|n| {
            NonZeroU32::new(n).ok_or_else(|| {
                Diagnostic::error(
                    "L023",
                    "`:max-iterations` must be positive",
                    Span::default(),
                )
            })
        })
        .transpose()?;

    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
        Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )
    })?;
    let mut original = std::mem::replace(&mut target.node, Expr::Nil);
    let orig_span = target.span;
    let mut used_ids = HashSet::new();
    collect_used_step_ids(&wf.body.node, None, &mut used_ids);
    collect_used_step_ids(&original, None, &mut used_ids);
    materialize_inherited_step_ids(&mut original, None, &mut used_ids);
    // `(loop [prev nil idx 0] (if (and (< idx max) cond) (recur step (inc idx)) prev))`: the
    // loop a while was, its condition checked before each run of the step.
    let idx_ident = index_ident.unwrap_or_else(|| Spanned::new("idx".to_string(), Span::default()));
    let max = max_iter.map(|m| m.get()).unwrap_or(10);
    let at = |e: Expr| Spanned::new(e, orig_span);
    let path_of = |name: &str| {
        at(Expr::Path(PathExpr {
            root: name.to_string(),
            segments: Vec::new(),
        }))
    };
    let under_max = at(Expr::PureCall {
        op: PureOp::Lt,
        args: vec![path_of(&idx_ident.node), at(Expr::Int(i64::from(max)))],
    });
    let test = at(Expr::If {
        cond: Box::new(under_max.clone()),
        then_branch: Box::new(condition),
        else_branch: Some(Box::new(under_max)),
    });
    let next = at(Expr::Recur(vec![
        Spanned::new(original, orig_span),
        at(Expr::PureCall {
            op: PureOp::Inc,
            args: vec![path_of(&idx_ident.node)],
        }),
    ]));
    let mut wrapped = Expr::Loop(LoopExpr {
        id: None,
        name: None,
        bindings: vec![
            LetBinding {
                pattern: LetPattern::Ident(prev_ident.clone()),
                value: at(Expr::Nil),
            },
            LetBinding {
                pattern: LetPattern::Ident(idx_ident.clone()),
                value: at(Expr::Int(0)),
            },
        ],
        timeout_ms: None,
        durable: None,
        breakpoint: None,
        body: Box::new(at(Expr::If {
            cond: Box::new(test),
            then_branch: Box::new(next),
            else_branch: Some(Box::new(path_of(&prev_ident.node))),
        })),
    });
    if direct_bn.is_none() {
        materialize_step_id(&mut wrapped, None, &mut used_ids);
    } else if let Some(bn) = binding_name.as_deref()
        && used_ids.contains(bn)
    {
        materialize_step_id(&mut wrapped, Some(bn), &mut used_ids);
    }
    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
        Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )
    })?;
    target.node = wrapped;
    Ok(())
}

fn handle_wrap_in_parallel(
    wf: &mut LispWorkflow,
    node_id: &str,
    branch_name: Option<&str>,
    second_branch_name: Option<&str>,
    second_branch_source: Option<&str>,
) -> Result<(), Diagnostic> {
    let path = resolve_target_path(wf, node_id)?;
    let binding_name = binding_name_at_path(&wf.body.node, &path);

    let b1 = match branch_name {
        Some(n) => parse_ident_str(n, "parallel branch name")?,
        None => Spanned::new("branchA".to_string(), Span::default()),
    };
    let b2_name_str = second_branch_name.unwrap_or(if b1.node == "branchB" {
        "branchA"
    } else {
        "branchB"
    });
    let b2 = parse_ident_str(b2_name_str, "second parallel branch name")?;
    if b1.node == b2.node {
        return Err(Diagnostic::error(
            "L012",
            format!("duplicate parallel branch name `:{}`", b1.node),
            Span::default(),
        ));
    }

    // The group is a `let` of its own, so its names shadow nothing outside it; but the second
    // future sees the first's name.
    if second_branch_source.is_some_and(|src| {
        super::sexpr::parse_many_sexprs(src).is_ok_and(|forms| {
            let mut used = false;
            super::sexpr::for_each_collection(&forms, &mut |_, children| {
                used |= children
                    .iter()
                    .any(|c| matches!(&c.node, super::sexpr::SExpr::Symbol(s) if *s == b1.node));
            });
            used
        })
    }) {
        return Err(Diagnostic::error(
            "L012",
            format!(
                "the second branch uses `{}`, the first branch's name",
                b1.node
            ),
            Span::default(),
        ));
    }
    let mut b2_expr = match second_branch_source {
        Some(s) => {
            let e = parse_expr_in_wf(wf, s)?;
            ensure_requires_for_expr(&mut wf.requires, &e.node);
            e
        }
        None => Spanned::new(Expr::Nil, Span::default()),
    };
    ensure_core_require(&mut wf.requires);

    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
        Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )
    })?;
    let mut original = std::mem::replace(&mut target.node, Expr::Nil);
    let orig_span = target.span;
    let mut used_ids = HashSet::new();
    collect_used_step_ids(&wf.body.node, None, &mut used_ids);
    collect_used_step_ids(&original, None, &mut used_ids);
    collect_explicit_step_ids(&b2_expr.node, &mut used_ids);

    materialize_inherited_step_ids(&mut original, binding_name.as_deref(), &mut used_ids);
    ensure_valid_checkpoint_ids_for_new_subtree(&mut b2_expr.node, Some(&b2.node), &mut used_ids);

    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
        Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )
    })?;
    target.node = futures_let(
        vec![
            ParallelBinding {
                name: b1,
                value: Spanned::new(original, orig_span),
            },
            ParallelBinding {
                name: b2,
                value: b2_expr,
            },
        ],
        orig_span,
    );
    Ok(())
}

/// `(let [a (future x) b (future y)] {:a @a :b @b})`: parallel branches whose value is the map
/// of their results.
fn futures_let(branches: Vec<ParallelBinding>, span: Span) -> Expr {
    let group = format!("{}{}", super::parse::FUTURES_PREFIX, span.start);
    let result = branches
        .iter()
        .map(|b| {
            (
                Spanned::new(MapKey::Keyword(b.name.node.clone()), span),
                Spanned::new(
                    Expr::PureCall {
                        op: PureOp::Deref,
                        args: vec![super::parse::future_read(&b.name.node, &group, span)],
                    },
                    span,
                ),
            )
        })
        .collect();
    Expr::Let {
        bindings: vec![LetBinding {
            pattern: LetPattern::Ident(Spanned::new(group, span)),
            value: Spanned::new(Expr::Parallel { branches }, span),
        }],
        body: Box::new(Spanned::new(Expr::Map(result), span)),
    }
}

/// Refuse `name` for a new future when the workflow already uses the symbol: a future binds its
/// name in the `let`, so it would shadow a name in use.
fn ensure_fresh_future_name(wf: &LispWorkflow, name: &str) -> Result<(), Diagnostic> {
    let source = super::format::format_workflow(wf);
    let forms = super::sexpr::parse_many_sexprs(&source)?;
    let mut used = false;
    super::sexpr::for_each_collection(&forms, &mut |_, children| {
        used |= children
            .iter()
            .any(|c| matches!(&c.node, super::sexpr::SExpr::Symbol(s) if s == name));
    });
    if used {
        return Err(Diagnostic::error(
            "L012",
            format!(
                "`{name}` is already a name in this workflow: a future named `{name}` would shadow it"
            ),
            Span::default(),
        ));
    }
    Ok(())
}

/// Whether `e` is a `let` [`futures_let`] made: one futures group, and the map of its results.
pub(crate) fn is_futures_let(e: &Expr) -> bool {
    let Expr::Let { bindings, body } = e else {
        return false;
    };
    let [group] = bindings.as_slice() else {
        return false;
    };
    let (Expr::Parallel { branches }, Expr::Map(entries)) = (&group.value.node, &body.node) else {
        return false;
    };
    group
        .pattern
        .single_name()
        .is_some_and(|n| n.starts_with(super::parse::FUTURES_PREFIX))
        && entries.len() == branches.len()
        && entries.iter().zip(branches).all(|((k, v), b)| {
            matches!(&k.node, MapKey::Keyword(k) if *k == b.name.node)
                && matches!(&v.node, Expr::PureCall { op: PureOp::Deref, args }
                    if matches!(args.as_slice(), [a] if matches!(&a.node, Expr::KeywordLookup { key, .. } if *key == b.name.node)))
        })
}

/// After the branches of the group at `path` changed: when it is the group of a `let`
/// [`futures_let`] made, that `let`'s result map is made again from them. Returns whether it was.
fn refresh_futures_let(wf: &mut LispWorkflow, path: &[AstHop], was_wrapped: bool) -> bool {
    let Some((AstHop::LetBinding(0), parent)) = path.split_last() else {
        return false;
    };
    if !was_wrapped {
        return false;
    }
    let Some(target) = expr_at_path_mut(&mut wf.body, parent) else {
        return false;
    };
    let Expr::Let { bindings, .. } = std::mem::replace(&mut target.node, Expr::Nil) else {
        unreachable!("a futures `let`")
    };
    let group = bindings.into_iter().next().expect("one binding");
    let Expr::Parallel { branches } = group.value.node else {
        unreachable!("a futures group")
    };
    target.node = futures_let(branches, group.value.span);
    true
}

/// Whether the group at `path` is the group of a `let` [`futures_let`] made.
fn group_is_wrapped(wf: &mut LispWorkflow, path: &[AstHop]) -> bool {
    match path.split_last() {
        Some((AstHop::LetBinding(0), parent)) => {
            expr_at_path_mut(&mut wf.body, parent).is_some_and(|e| is_futures_let(&e.node))
        }
        _ => false,
    }
}

fn nil_spanned() -> Spanned<Expr> {
    Spanned::new(Expr::Nil, Span::default())
}

fn handle_unwrap_container(
    wf: &mut LispWorkflow,
    node_id: &str,
    keep_slot: Option<&str>,
) -> Result<(), Diagnostic> {
    let mut path = resolve_target_path(wf, node_id)?;
    let mut unwrapping_group = false;
    // A parallel block is the futures group of a `let`: unwrapping it replaces the whole
    // `let`, when it is one a wrap made.
    if let Some((AstHop::LetBinding(0), parent)) = path.split_last() {
        let parent = parent.to_vec();
        if expr_at_path_mut(&mut wf.body, &parent).is_some_and(|e| is_futures_let(&e.node)) {
            let target = expr_at_path_mut(&mut wf.body, &parent).expect("checked");
            let Expr::Let { mut bindings, .. } = std::mem::replace(&mut target.node, Expr::Nil)
            else {
                unreachable!()
            };
            let parallel = bindings.remove(0).value;
            target.node = parallel.node;
            path = parent;
            unwrapping_group = true;
        }
    }
    let binding_name = binding_name_at_path(&wf.body.node, &path);
    let mut inner = {
        let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
            Diagnostic::error(
                "L041",
                format!("node `{node_id}` not found"),
                Span::default(),
            )
        })?;
        let container = std::mem::replace(&mut target.node, Expr::Nil);
        match container {
            Expr::If {
                then_branch,
                else_branch,
                ..
            } => match keep_slot {
                Some("else") => else_branch.map(|b| *b).unwrap_or_else(nil_spanned),
                _ => *then_branch,
            },
            Expr::Case {
                arms, else_branch, ..
            } => match keep_slot {
                Some("else") => else_branch.map(|b| *b).unwrap_or_else(nil_spanned),
                Some(s) if s.starts_with("arm:") => {
                    let idx = s
                        .strip_prefix("arm:")
                        .unwrap()
                        .parse::<usize>()
                        .map_err(|_| {
                            Diagnostic::error(
                                "L040",
                                format!("invalid slot `{s}`"),
                                Span::default(),
                            )
                        })?;
                    arms.into_iter().nth(idx).map(|(_, b)| b).ok_or_else(|| {
                        Diagnostic::error("L041", format!("arm `{idx}` not found"), Span::default())
                    })?
                }
                _ => arms
                    .into_iter()
                    .next()
                    .map(|(_, b)| b)
                    .or_else(|| else_branch.map(|b| *b))
                    .unwrap_or_else(nil_spanned),
            },
            Expr::Cond { arms, else_branch } => match keep_slot {
                Some("else") => else_branch.map(|b| *b).unwrap_or_else(nil_spanned),
                Some(s) if s.starts_with("arm:") => {
                    let idx = s
                        .strip_prefix("arm:")
                        .unwrap()
                        .parse::<usize>()
                        .map_err(|_| {
                            Diagnostic::error(
                                "L040",
                                format!("invalid slot `{s}`"),
                                Span::default(),
                            )
                        })?;
                    arms.into_iter().nth(idx).map(|(_, b)| b).ok_or_else(|| {
                        Diagnostic::error("L041", format!("arm `{idx}` not found"), Span::default())
                    })?
                }
                _ => arms
                    .into_iter()
                    .next()
                    .map(|(_, b)| b)
                    .or_else(|| else_branch.map(|b| *b))
                    .unwrap_or_else(nil_spanned),
            },
            Expr::Try {
                body,
                catch_arms,
                else_branch,
                ..
            } => match keep_slot {
                Some("catch:else") => else_branch.map(|b| *b).unwrap_or_else(nil_spanned),
                Some(s) if s.starts_with("catch:") => {
                    let idx = s
                        .strip_prefix("catch:")
                        .unwrap()
                        .parse::<usize>()
                        .map_err(|_| {
                            Diagnostic::error(
                                "L040",
                                format!("invalid slot `{s}`"),
                                Span::default(),
                            )
                        })?;
                    catch_arms
                        .into_iter()
                        .nth(idx)
                        .map(|(_, h)| h)
                        .ok_or_else(|| {
                            Diagnostic::error(
                                "L041",
                                format!("catch arm `{idx}` not found"),
                                Span::default(),
                            )
                        })?
                }
                _ => *body,
            },
            Expr::Parallel { branches } if !unwrapping_group => {
                target.node = Expr::Parallel { branches };
                return Err(Diagnostic::error(
                    "L040",
                    format!(
                        "node `{node_id}` is a parallel block written into a larger `let`: its futures are read by name there, so edit it in the source"
                    ),
                    Span::default(),
                ));
            }
            Expr::Parallel { branches } => match keep_slot {
                Some(s) if s.starts_with("branch:") => {
                    let name = s.strip_prefix("branch:").unwrap();
                    branches
                        .into_iter()
                        .find(|b| b.name.node == name)
                        .map(|b| b.value)
                        .ok_or_else(|| {
                            Diagnostic::error(
                                "L041",
                                format!("branch `{name}` not found"),
                                Span::default(),
                            )
                        })?
                }
                _ => branches
                    .into_iter()
                    .next()
                    .map(|b| b.value)
                    .unwrap_or_else(nil_spanned),
            },
            Expr::Split(s) => *s.body,
            Expr::Loop(l) => {
                target.node = Expr::Loop(l);
                return Err(Diagnostic::error(
                    "L040",
                    "a loop's body ends in `recur`, which only a loop can hold: edit the loop in its source",
                    Span::default(),
                ));
            }
            Expr::WaitForSignal(w) => {
                if let Some(ow) = w.on_wait {
                    *ow.body
                } else {
                    target.node = Expr::WaitForSignal(w);
                    return Err(Diagnostic::error(
                        "L040",
                        format!(
                            "`wf/wait-for-signal` `{node_id}` has no `:on-wait` body to unwrap"
                        ),
                        Span::default(),
                    ));
                }
            }
            other => {
                target.node = other;
                return Err(Diagnostic::error(
                    "L040",
                    format!("node `{node_id}` is not an unwrappable container"),
                    Span::default(),
                ));
            }
        }
    };
    let mut used_ids = HashSet::new();
    collect_used_step_ids(&wf.body.node, None, &mut used_ids);
    collect_used_step_ids(&inner.node, None, &mut used_ids);
    if binding_name.is_none() {
        materialize_inherited_step_ids(&mut inner.node, None, &mut used_ids);
    } else if let Some(bn) = binding_name.as_deref()
        && used_ids.contains(bn)
    {
        materialize_inherited_step_ids(&mut inner.node, Some(bn), &mut used_ids);
    }
    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
        Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )
    })?;
    // The construct that takes the container's place keeps its own span, so its note stays
    // with it; `apply_ui_edit` moves the container's note onto it.
    *target = inner;
    Ok(())
}

fn handle_add_parallel_branch(
    wf: &mut LispWorkflow,
    node_id: &str,
    branch_name: &str,
    expr_source: Option<&str>,
) -> Result<(), Diagnostic> {
    let path = resolve_target_path(wf, node_id)?;
    let name_ident = parse_ident_str(branch_name, "parallel branch name")?;
    ensure_fresh_future_name(wf, &name_ident.node)?;
    let mut val_expr = match expr_source {
        Some(s) => {
            let e = parse_expr_in_wf(wf, s)?;
            ensure_requires_for_expr(&mut wf.requires, &e.node);
            e
        }
        None => Spanned::new(Expr::Nil, Span::default()),
    };

    let mut used_ids = HashSet::new();
    collect_used_step_ids(&wf.body.node, None, &mut used_ids);
    let wrapped = group_is_wrapped(wf, &path);

    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
        Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )
    })?;
    let Expr::Parallel { branches } = &mut target.node else {
        return Err(Diagnostic::error(
            "L040",
            format!("node `{node_id}` is not a parallel block"),
            Span::default(),
        ));
    };
    if branches.iter().any(|b| b.name.node == name_ident.node) {
        return Err(Diagnostic::error(
            "L012",
            format!(
                "duplicate branch `:{}` in the parallel block",
                name_ident.node
            ),
            Span::default(),
        ));
    }
    ensure_valid_checkpoint_ids_for_new_subtree(
        &mut val_expr.node,
        Some(&name_ident.node),
        &mut used_ids,
    );
    branches.push(ParallelBinding {
        name: name_ident,
        value: val_expr,
    });
    refresh_futures_let(wf, &path, wrapped);
    Ok(())
}

fn handle_remove_parallel_branch(
    wf: &mut LispWorkflow,
    node_id: &str,
    branch_name: &str,
) -> Result<(), Diagnostic> {
    let path = resolve_target_path(wf, node_id)?;
    let wrapped = group_is_wrapped(wf, &path);
    if !wrapped {
        return Err(Diagnostic::error(
            "L040",
            format!(
                "node `{node_id}` is a parallel block written into a larger `let`: its futures are read by name there, so remove one in the source"
            ),
            Span::default(),
        ));
    }
    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
        Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )
    })?;
    let Expr::Parallel { branches } = &mut target.node else {
        return Err(Diagnostic::error(
            "L040",
            format!("node `{node_id}` is not a parallel block"),
            Span::default(),
        ));
    };
    let pos = branches
        .iter()
        .position(|b| b.name.node == branch_name)
        .ok_or_else(|| {
            Diagnostic::error(
                "L041",
                format!("branch `{branch_name}` not found on `{node_id}`"),
                Span::default(),
            )
        })?;
    if branches.len() <= 1 {
        return Err(Diagnostic::error(
            "L023",
            "a parallel block keeps at least one future",
            Span::default(),
        ));
    }
    branches.remove(pos);
    refresh_futures_let(wf, &path, wrapped);
    Ok(())
}

fn handle_add_cond_arm(
    wf: &mut LispWorkflow,
    node_id: &str,
    test_source: Option<&str>,
    body_source: Option<&str>,
) -> Result<(), Diagnostic> {
    let path = resolve_target_path(wf, node_id)?;
    let binding_name = binding_name_at_path(&wf.body.node, &path);
    let test_expr = parse_expr_in_wf(wf, test_source.unwrap_or("true"))?;
    let mut body_expr = parse_expr_in_wf(wf, body_source.unwrap_or("nil"))?;
    ensure_requires_for_expr(&mut wf.requires, &test_expr.node);
    ensure_requires_for_expr(&mut wf.requires, &body_expr.node);

    let mut used_ids = HashSet::new();
    collect_used_step_ids(&wf.body.node, None, &mut used_ids);

    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
        Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )
    })?;
    let Expr::Cond { arms, .. } = &mut target.node else {
        return Err(Diagnostic::error(
            "L040",
            format!("node `{node_id}` is not a `cond` expression"),
            Span::default(),
        ));
    };
    ensure_valid_checkpoint_ids_for_new_subtree(
        &mut body_expr.node,
        binding_name.as_deref(),
        &mut used_ids,
    );
    arms.push((test_expr, body_expr));
    Ok(())
}

fn handle_add_case_arm(
    wf: &mut LispWorkflow,
    node_id: &str,
    match_value: Option<Value>,
    body_source: Option<&str>,
) -> Result<(), Diagnostic> {
    let path = resolve_target_path(wf, node_id)?;
    let binding_name = binding_name_at_path(&wf.body.node, &path);
    let mut body_expr = parse_expr_in_wf(wf, body_source.unwrap_or("nil"))?;
    ensure_requires_for_expr(&mut wf.requires, &body_expr.node);

    let mut used_ids = HashSet::new();
    collect_used_step_ids(&wf.body.node, None, &mut used_ids);

    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
        Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )
    })?;
    let Expr::Case { arms, .. } = &mut target.node else {
        return Err(Diagnostic::error(
            "L040",
            format!("node `{node_id}` is not a `case` expression"),
            Span::default(),
        ));
    };
    let lit = match match_value {
        Some(v) => json_to_case_literal(&v, None)?,
        None => CaseLiteral::Str(format!("arm-{}", arms.len() + 1)),
    };
    ensure_valid_checkpoint_ids_for_new_subtree(
        &mut body_expr.node,
        binding_name.as_deref(),
        &mut used_ids,
    );
    arms.push((Spanned::new(lit, Span::default()), body_expr));
    Ok(())
}

fn handle_add_try_catch_arm(
    wf: &mut LispWorkflow,
    node_id: &str,
    cond_source: Option<&str>,
    handler_source: Option<&str>,
) -> Result<(), Diagnostic> {
    let path = resolve_target_path(wf, node_id)?;
    let binding_name = binding_name_at_path(&wf.body.node, &path);
    let cond_expr = parse_expr_in_wf(wf, cond_source.unwrap_or("true"))?;
    let mut handler_expr = parse_expr_in_wf(wf, handler_source.unwrap_or("nil"))?;
    ensure_requires_for_expr(&mut wf.requires, &cond_expr.node);
    ensure_requires_for_expr(&mut wf.requires, &handler_expr.node);

    let mut used_ids = HashSet::new();
    collect_used_step_ids(&wf.body.node, None, &mut used_ids);

    let target = expr_at_path_mut(&mut wf.body, &path).ok_or_else(|| {
        Diagnostic::error(
            "L041",
            format!("node `{node_id}` not found"),
            Span::default(),
        )
    })?;
    let Expr::Try { catch_arms, .. } = &mut target.node else {
        return Err(Diagnostic::error(
            "L040",
            format!("node `{node_id}` is not a `wf/try` container"),
            Span::default(),
        ));
    };
    ensure_valid_checkpoint_ids_for_new_subtree(
        &mut handler_expr.node,
        binding_name.as_deref(),
        &mut used_ids,
    );
    catch_arms.push((cond_expr, handler_expr));
    Ok(())
}

// ============================================================================
// Workflow Config, Schema, Variable & Helper Handlers
// ============================================================================

struct WorkflowConfigPatch {
    namespace: Option<String>,
    name: Option<String>,
    description: Option<Option<String>>,
    durable: Option<Option<bool>>,
    carry_state_forward: Option<Option<bool>>,
    keep_latest_per_label: Option<Option<bool>>,
    label_concurrency: Option<Option<LabelConcurrency>>,
    label_required: Option<Option<bool>>,
    execution_timeout_ms: Option<Option<u64>>,
    rate_limit_budget_ms: Option<u64>,
    data_param: Option<String>,
    ctx_param: Option<Option<String>>,
}

fn handle_update_workflow_config(
    wf: &mut LispWorkflow,
    patch: WorkflowConfigPatch,
) -> Result<(), Diagnostic> {
    if let Some(ns_raw) = patch.namespace {
        let ns = parse_namespace_str(&ns_raw)?;
        wf.namespace = Some(ns);
    }
    if let Some(name) = patch.name {
        if name.trim().is_empty() {
            return Err(Diagnostic::error(
                "L040",
                "workflow name cannot be empty",
                Span::default(),
            ));
        }
        wf.name = name;
    }
    if let Some(desc_opt) = patch.description {
        wf.description = desc_opt;
    }
    if let Some(dur_opt) = patch.durable {
        wf.durable = dur_opt;
    }
    if let Some(csf_opt) = patch.carry_state_forward {
        wf.carry_state_forward = csf_opt;
    }
    if let Some(klpl_opt) = patch.keep_latest_per_label {
        wf.keep_latest_per_label = klpl_opt;
    }
    if let Some(lc_opt) = patch.label_concurrency {
        wf.label_concurrency = lc_opt;
    }
    if let Some(lr_opt) = patch.label_required {
        wf.label_required = lr_opt;
    }
    if let Some(et_opt) = patch.execution_timeout_ms {
        wf.execution_timeout_ms = match et_opt {
            None => None,
            Some(ms) => Some(NonZeroU64::new(ms).ok_or_else(|| {
                Diagnostic::error(
                    "L023",
                    "`:execution-timeout-ms` must be positive",
                    Span::default(),
                )
            })?),
        };
    }
    if let Some(budget) = patch.rate_limit_budget_ms {
        wf.rate_limit_budget_ms = budget;
    }
    if let Some(dp_src) = patch.data_param {
        let reqs = parse_reqs_with_defaults(&wf.requires);
        let dp = parse_run_data_param_str(&dp_src, &reqs, &wf.helpers)?;
        wf.run_params.data = dp;
    }
    if let Some(cp_opt) = patch.ctx_param {
        wf.run_params.ctx = match cp_opt {
            None => None,
            Some(src) => parse_run_ctx_param_str(&src)?,
        };
    }
    Ok(())
}

fn schema_map_mut(
    wf: &mut LispWorkflow,
    target: SchemaTarget,
) -> &mut BTreeMap<String, LispSchemaField> {
    match target {
        SchemaTarget::Inputs => &mut wf.inputs,
        SchemaTarget::Outputs => &mut wf.outputs,
        SchemaTarget::State => &mut wf.state,
    }
}

fn handle_upsert_schema_field(
    wf: &mut LispWorkflow,
    target: SchemaTarget,
    field_name: &str,
    previous_name: Option<&str>,
    field: SchemaFieldInput,
) -> Result<(), Diagnostic> {
    if field_name.trim().is_empty() {
        return Err(Diagnostic::error(
            "L023",
            "schema field name cannot be empty",
            Span::default(),
        ));
    }
    let converted = convert_schema_field_input(wf, field)?;
    let map = schema_map_mut(wf, target);
    if let Some(prev) = previous_name
        && prev != field_name
    {
        map.remove(prev);
    }
    map.insert(field_name.to_string(), converted);
    Ok(())
}

fn handle_delete_schema_field(
    wf: &mut LispWorkflow,
    target: SchemaTarget,
    field_name: &str,
) -> Result<(), Diagnostic> {
    let map = schema_map_mut(wf, target);
    if map.remove(field_name).is_none() {
        return Err(Diagnostic::error(
            "L041",
            format!("schema field `{field_name}` not found"),
            Span::default(),
        ));
    }
    Ok(())
}

fn handle_upsert_variable(
    wf: &mut LispWorkflow,
    name: &str,
    previous_name: Option<&str>,
    variable: VariableInput,
) -> Result<(), Diagnostic> {
    if name.trim().is_empty() {
        return Err(Diagnostic::error(
            "L023",
            "variable name cannot be empty",
            Span::default(),
        ));
    }
    if let Some(prev) = previous_name
        && prev != name
    {
        wf.variables.remove(prev);
    }
    wf.variables.insert(
        name.to_string(),
        LispVariable {
            var_type: variable.var_type,
            value: variable.value,
            description: variable.description,
        },
    );
    Ok(())
}

fn handle_delete_variable(wf: &mut LispWorkflow, name: &str) -> Result<(), Diagnostic> {
    if wf.variables.remove(name).is_none() {
        return Err(Diagnostic::error(
            "L041",
            format!("variable `{name}` not found"),
            Span::default(),
        ));
    }
    Ok(())
}

fn handle_upsert_helper(
    wf: &mut LispWorkflow,
    name: &str,
    previous_name: Option<&str>,
    params: &[String],
    body_source: &str,
) -> Result<(), Diagnostic> {
    let name_ident = parse_ident_str(name, "helper name")?;
    if name_ident.node == "run" || name_ident.node == "config" {
        return Err(Diagnostic::error(
            "L020",
            format!("helper name `{}` is reserved", name_ident.node),
            Span::default(),
        ));
    }
    let mut parsed_params = Vec::with_capacity(params.len());
    let mut seen_params = HashSet::new();
    for p in params {
        let p_ident = parse_ident_str(p, "helper parameter")?;
        if p_ident.node != "_" && !seen_params.insert(p_ident.node.clone()) {
            return Err(Diagnostic::error(
                "L012",
                format!(
                    "duplicate parameter `{}` in `(defn- {} ...)`",
                    p_ident.node, name_ident.node
                ),
                Span::default(),
            ));
        }
        parsed_params.push(p_ident);
    }

    let lookup_name = previous_name.unwrap_or(&name_ident.node);
    let existing_idx = wf.helpers.iter().position(|h| h.name.node == lookup_name);
    let preceding_helpers: Vec<LispHelper> = match existing_idx {
        Some(idx) => wf.helpers[..idx].to_vec(),
        None => wf.helpers.clone(),
    };

    let reqs = parse_reqs_with_defaults(&wf.requires);
    let body = parse_body_with_requires_and_helpers(
        body_source,
        &reqs,
        &preceding_helpers,
        Some(&name_ident.node),
    )?;
    if body.node.is_effectful() {
        return Err(Diagnostic::error(
            "L030",
            format!("helper `(defn- {} ...)` must be pure", name_ident.node),
            body.span,
        ));
    }
    ensure_requires_for_expr(&mut wf.requires, &body.node);

    let new_helper = LispHelper {
        name: name_ident.clone(),
        params: parsed_params,
        body,
        span: Span::default(),
    };

    if let Some(idx) = existing_idx {
        if let Some(prev) = previous_name
            && prev != name_ident.node
        {
            // Remove any colliding target helper if renamed onto an existing name
            if wf
                .helpers
                .iter()
                .enumerate()
                .any(|(i, h)| i != idx && h.name.node == name_ident.node)
            {
                return Err(Diagnostic::error(
                    "L012",
                    format!("helper `(defn- {} ...)` already exists", name_ident.node),
                    Span::default(),
                ));
            }
            rename_helper_calls_in_schema_map(&mut wf.inputs, prev, &name_ident.node);
            rename_helper_calls_in_schema_map(&mut wf.outputs, prev, &name_ident.node);
            rename_helper_calls_in_schema_map(&mut wf.state, prev, &name_ident.node);
            if let DataParam::Destructured { defaults, .. } = &mut wf.run_params.data {
                for def in defaults.values_mut() {
                    rename_helper_calls_in_expr(&mut def.node, prev, &name_ident.node);
                }
            }
            rename_helper_calls_in_expr(&mut wf.body.node, prev, &name_ident.node);
            for h in wf.helpers.iter_mut().skip(idx + 1) {
                rename_helper_calls_in_expr(&mut h.body.node, prev, &name_ident.node);
            }
        }
        wf.helpers[idx] = new_helper;
    } else if let Some(dup_idx) = wf
        .helpers
        .iter()
        .position(|h| h.name.node == name_ident.node)
    {
        wf.helpers[dup_idx] = new_helper;
    } else {
        wf.helpers.push(new_helper);
    }
    Ok(())
}

fn rename_helper_calls_in_let_pattern(pattern: &mut LetPattern, old_name: &str, new_name: &str) {
    match pattern {
        LetPattern::Wildcard | LetPattern::Ident(_) => {}
        LetPattern::Keys { defaults, .. } => {
            for def in defaults.values_mut() {
                rename_helper_calls_in_expr(&mut def.node, old_name, new_name);
            }
        }
        LetPattern::Vector { items, rest } => {
            for item in items {
                rename_helper_calls_in_let_pattern(item, old_name, new_name);
            }
            if let Some(r) = rest {
                rename_helper_calls_in_let_pattern(r, old_name, new_name);
            }
        }
    }
}

fn rename_helper_calls_in_schema_field(
    field: &mut LispSchemaField,
    old_name: &str,
    new_name: &str,
) {
    if let Some(sc) = &mut field.visible_when {
        rename_helper_calls_in_expr(&mut sc.body.node, old_name, new_name);
    }
    if let Some(sc) = &mut field.required_when {
        rename_helper_calls_in_expr(&mut sc.body.node, old_name, new_name);
    }
    if let Some(items) = &mut field.items {
        rename_helper_calls_in_schema_field(items, old_name, new_name);
    }
    if let Some(props) = &mut field.properties {
        rename_helper_calls_in_schema_map(props, old_name, new_name);
    }
}

fn rename_helper_calls_in_schema_map(
    schema: &mut BTreeMap<String, LispSchemaField>,
    old_name: &str,
    new_name: &str,
) {
    for field in schema.values_mut() {
        rename_helper_calls_in_schema_field(field, old_name, new_name);
    }
}

fn rename_helper_calls_in_expr(expr: &mut Expr, old_name: &str, new_name: &str) {
    match expr {
        Expr::Nil
        | Expr::Bool(_)
        | Expr::Int(_)
        | Expr::BigInt(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Keyword(_)
        | Expr::Path(_)
        | Expr::GetState(_) => {}
        Expr::HelperCall {
            name,
            args,
            inlined,
        } => {
            if name == old_name {
                *name = new_name.to_string();
            }
            for a in args {
                rename_helper_calls_in_expr(&mut a.node, old_name, new_name);
            }
            rename_helper_calls_in_expr(&mut inlined.node, old_name, new_name);
        }
        Expr::Vector(items) | Expr::Set(items) | Expr::Do(items) => {
            for i in items {
                rename_helper_calls_in_expr(&mut i.node, old_name, new_name);
            }
        }
        Expr::Map(entries) => {
            for (_, v) in entries {
                rename_helper_calls_in_expr(&mut v.node, old_name, new_name);
            }
        }
        Expr::KeywordLookup {
            target, default, ..
        } => {
            rename_helper_calls_in_expr(&mut target.node, old_name, new_name);
            if let Some(d) = default {
                rename_helper_calls_in_expr(&mut d.node, old_name, new_name);
            }
        }
        Expr::PureCall { args, .. } => {
            for a in args {
                rename_helper_calls_in_expr(&mut a.node, old_name, new_name);
            }
        }
        Expr::Coll {
            init,
            collection,
            body,
            ..
        } => {
            if let Some(i) = init {
                rename_helper_calls_in_expr(&mut i.node, old_name, new_name);
            }
            rename_helper_calls_in_expr(&mut collection.node, old_name, new_name);
            rename_helper_calls_in_expr(&mut body.node, old_name, new_name);
        }
        Expr::Let { bindings, body } => {
            for b in bindings {
                rename_helper_calls_in_let_pattern(&mut b.pattern, old_name, new_name);
                rename_helper_calls_in_expr(&mut b.value.node, old_name, new_name);
            }
            rename_helper_calls_in_expr(&mut body.node, old_name, new_name);
        }
        Expr::Parallel { branches } => {
            for br in branches {
                rename_helper_calls_in_expr(&mut br.value.node, old_name, new_name);
            }
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            rename_helper_calls_in_expr(&mut cond.node, old_name, new_name);
            rename_helper_calls_in_expr(&mut then_branch.node, old_name, new_name);
            if let Some(el) = else_branch {
                rename_helper_calls_in_expr(&mut el.node, old_name, new_name);
            }
        }
        Expr::Case {
            scrutinee,
            arms,
            else_branch,
        } => {
            rename_helper_calls_in_expr(&mut scrutinee.node, old_name, new_name);
            for (_, a) in arms {
                rename_helper_calls_in_expr(&mut a.node, old_name, new_name);
            }
            if let Some(el) = else_branch {
                rename_helper_calls_in_expr(&mut el.node, old_name, new_name);
            }
        }
        Expr::Cond { arms, else_branch } => {
            for (t, a) in arms {
                rename_helper_calls_in_expr(&mut t.node, old_name, new_name);
                rename_helper_calls_in_expr(&mut a.node, old_name, new_name);
            }
            if let Some(el) = else_branch {
                rename_helper_calls_in_expr(&mut el.node, old_name, new_name);
            }
        }
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            rename_helper_calls_in_expr(&mut body.node, old_name, new_name);
            for (c, h) in catch_arms {
                rename_helper_calls_in_expr(&mut c.node, old_name, new_name);
                rename_helper_calls_in_expr(&mut h.node, old_name, new_name);
            }
            if let Some(el) = else_branch {
                rename_helper_calls_in_expr(&mut el.node, old_name, new_name);
            }
        }
        Expr::Split(s) => {
            rename_helper_calls_in_expr(&mut s.collection.node, old_name, new_name);
            if let Some(t) = &mut s.timeout_ms {
                rename_helper_calls_in_expr(&mut t.node, old_name, new_name);
            }
            rename_helper_calls_in_schema_map(&mut s.input_schema, old_name, new_name);
            rename_helper_calls_in_schema_map(&mut s.output_schema, old_name, new_name);
            rename_helper_calls_in_expr(&mut s.body.node, old_name, new_name);
        }
        Expr::Loop(l) => {
            if let Some(t) = &mut l.timeout_ms {
                rename_helper_calls_in_expr(&mut t.node, old_name, new_name);
            }
            for b in &mut l.bindings {
                rename_helper_calls_in_expr(&mut b.value.node, old_name, new_name);
            }
            rename_helper_calls_in_expr(&mut l.body.node, old_name, new_name);
        }
        Expr::Recur(args) => {
            for a in args {
                rename_helper_calls_in_expr(&mut a.node, old_name, new_name);
            }
        }
        Expr::WaitForSignal(w) => {
            if let Some(t) = &mut w.timeout_ms {
                rename_helper_calls_in_expr(&mut t.node, old_name, new_name);
            }
            rename_helper_calls_in_schema_map(&mut w.response_schema, old_name, new_name);
            if let Some(act) = &mut w.action {
                for v in act.correlation.values_mut().chain(act.context.values_mut()) {
                    rename_helper_calls_in_expr(&mut v.node, old_name, new_name);
                }
            }
            if let Some(ow) = &mut w.on_wait {
                rename_helper_calls_in_expr(&mut ow.body.node, old_name, new_name);
            }
        }
        Expr::Agent(a) => {
            if let Some(conn) = &mut a.connection {
                rename_helper_calls_in_expr(&mut conn.node, old_name, new_name);
            }
            for v in a.input.values_mut() {
                rename_helper_calls_in_expr(&mut v.node, old_name, new_name);
            }
            if let Some(t) = &mut a.timeout_ms {
                rename_helper_calls_in_expr(&mut t.node, old_name, new_name);
            }
        }
        Expr::AiAgent(ai) => {
            if let Some(conn) = &mut ai.connection {
                rename_helper_calls_in_expr(&mut conn.node, old_name, new_name);
            }
            rename_helper_calls_in_expr(&mut ai.system.node, old_name, new_name);
            rename_helper_calls_in_expr(&mut ai.user.node, old_name, new_name);
            if let Some(model) = &mut ai.model {
                rename_helper_calls_in_expr(&mut model.node, old_name, new_name);
            }
            if let Some(temp) = &mut ai.temperature {
                rename_helper_calls_in_expr(&mut temp.node, old_name, new_name);
            }
            if let Some(max_tok) = &mut ai.max_tokens {
                rename_helper_calls_in_expr(&mut max_tok.node, old_name, new_name);
            }
            if let Some(t) = &mut ai.timeout_ms {
                rename_helper_calls_in_expr(&mut t.node, old_name, new_name);
            }
            rename_helper_calls_in_schema_map(&mut ai.output_schema, old_name, new_name);
            if let Some(mem) = &mut ai.memory {
                if let Some(conn) = &mut mem.connection {
                    rename_helper_calls_in_expr(&mut conn.node, old_name, new_name);
                }
                rename_helper_calls_in_expr(&mut mem.conversation_id.node, old_name, new_name);
            }
            for server in ai.mcp.values_mut() {
                rename_helper_calls_in_expr(&mut server.connection.node, old_name, new_name);
            }
            for tool in ai.tools.values_mut() {
                match tool {
                    LispAiTool::Agent {
                        connection,
                        fixed_inputs,
                        timeout_ms,
                        ..
                    } => {
                        if let Some(conn) = connection {
                            rename_helper_calls_in_expr(&mut conn.node, old_name, new_name);
                        }
                        for v in fixed_inputs.values_mut() {
                            rename_helper_calls_in_expr(&mut v.node, old_name, new_name);
                        }
                        if let Some(t) = timeout_ms {
                            rename_helper_calls_in_expr(&mut t.node, old_name, new_name);
                        }
                    }
                    LispAiTool::EmbedWorkflow {
                        fixed_inputs,
                        timeout_ms,
                        ..
                    } => {
                        for v in fixed_inputs.values_mut() {
                            rename_helper_calls_in_expr(&mut v.node, old_name, new_name);
                        }
                        if let Some(t) = timeout_ms {
                            rename_helper_calls_in_expr(&mut t.node, old_name, new_name);
                        }
                    }
                    LispAiTool::WaitForSignal {
                        timeout_ms,
                        response_schema,
                        action,
                        ..
                    } => {
                        if let Some(t) = timeout_ms {
                            rename_helper_calls_in_expr(&mut t.node, old_name, new_name);
                        }
                        rename_helper_calls_in_schema_map(response_schema, old_name, new_name);
                        if let Some(act) = action {
                            for v in act.correlation.values_mut().chain(act.context.values_mut()) {
                                rename_helper_calls_in_expr(&mut v.node, old_name, new_name);
                            }
                        }
                    }
                }
            }
        }
        Expr::EmbedWorkflow(e) => {
            for v in e.input.values_mut() {
                rename_helper_calls_in_expr(&mut v.node, old_name, new_name);
            }
            if let Some(t) = &mut e.timeout_ms {
                rename_helper_calls_in_expr(&mut t.node, old_name, new_name);
            }
        }
        Expr::Delay(d) => rename_helper_calls_in_expr(&mut d.duration_ms.node, old_name, new_name),
        Expr::Journal(j) => {
            if let Some(b) = &mut j.bound {
                rename_helper_calls_in_expr(&mut b.node, old_name, new_name);
            }
        }
        Expr::WaitForInstances(w) => {
            rename_helper_calls_in_expr(&mut w.instance_ids.node, old_name, new_name);
            if let Some(dl) = &mut w.deadline_ms {
                rename_helper_calls_in_expr(&mut dl.node, old_name, new_name);
            }
        }
        Expr::SetState(s) => {
            for v in s.values.values_mut() {
                rename_helper_calls_in_expr(&mut v.node, old_name, new_name);
            }
        }
        Expr::Log(l) => {
            rename_helper_calls_in_expr(&mut l.message.node, old_name, new_name);
            for v in l.context.values_mut() {
                rename_helper_calls_in_expr(&mut v.node, old_name, new_name);
            }
        }
        Expr::Error(e) => {
            rename_helper_calls_in_expr(&mut e.message.node, old_name, new_name);
            for v in e.context.values_mut() {
                rename_helper_calls_in_expr(&mut v.node, old_name, new_name);
            }
        }
    }
}

fn handle_delete_helper(wf: &mut LispWorkflow, name: &str) -> Result<(), Diagnostic> {
    let pos = wf
        .helpers
        .iter()
        .position(|h| h.name.node == name)
        .ok_or_else(|| {
            Diagnostic::error(
                "L041",
                format!("helper `(defn- {name} ...)` not found"),
                Span::default(),
            )
        })?;
    wf.helpers.remove(pos);
    Ok(())
}

/// `dontStopOnFailed` stays in the edit API's shape, and is refused: a split's items fail
/// the split, and an item that should not handles its failure with `wf/try`.
fn dont_stop_on_failed_refused() -> Diagnostic {
    Diagnostic::error(
        "L040",
        "`dontStopOnFailed` is no longer an option of a split",
        Span::default(),
    )
    .with_hint(
        "handle an item's failure inside the function: `(fn [x] (wf/try (fn [] ...) (fn [err] {:failed x})))`",
    )
}

/// A loop's shape (its bindings, condition and `recur`) is edited in its source; the edit API
/// keeps the while fields so its shape does not change, and refuses them on a loop.
fn loop_shape_refused(field: &str) -> Diagnostic {
    Diagnostic::error(
        "L040",
        format!("`{field}` is a while's; a loop's bindings and `recur` are edited in its source"),
        Span::default(),
    )
}

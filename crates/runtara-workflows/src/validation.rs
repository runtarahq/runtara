// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Workflow validation for security and correctness.
//!
//! This module validates workflows before compilation to ensure:
//! - Graph structure is valid (entry point exists, no unreachable steps)
//! - References point to valid steps
//! - Agents and capabilities exist
//! - Configuration values are reasonable
//! - Data and variable references are properly defined
//! - Child workflow inputs match their schemas
//!
//! # Validation Phases
//!
//! The validator runs multiple phases in sequence:
//!
//! | Phase | Description |
//! |-------|-------------|
//! | 1 | Graph structure (entry point, reachability) |
//! | 2 | Step reference validation |
//! | 2.5 | Execution order validation |
//! | 3 | Agent/capability validation |
//! | 3.1 | Operation-scoped step contexts (`runtara_dsl::step_context_rules`) |
//! | 4 | Configuration warnings |
//! | 5 | Child workflow validation (version format) |
//! | 7.5 | Data and variable reference validation |
//! | 8 | Step name validation (duplicates) |
//! | 10 | Edge condition validation (priorities) |
//!
//! # Cross-Workflow Validation
//!
//! Use [`validate_workflow_with_children`] to validate a parent workflow along with
//! its child workflows. This enables additional validation:
//! - Verifying EmbedWorkflow inputs match child inputSchema
//! - Detecting circular dependencies between workflows
//!
//! # Error Codes
//!
//! | Code | Variant | Description |
//! |------|---------|-------------|
//! | E001 | EntryPointNotFound | Entry point step doesn't exist |
//! | E002 | UnreachableStep | Step not reachable from entry |
//! | E003 | EmptyWorkflow | No steps defined |
//! | E010 | InvalidStepReference | Reference to non-existent step |
//! | E011 | InvalidReferencePath | Malformed reference path |
//! | E020 | UnknownAgent | Agent doesn't exist |
//! | E021 | UnknownCapability | Capability doesn't exist |
//! | E022 | MissingRequiredInput | Required agent input missing |
//! | E026 | AgentMissingConnection | Agent capability requires connectionId |
//! | E027 | QueryOnlyConditionOperator | Operator only valid in object-model query conditions |
//! | E028 | SuspendingCapabilityNotDurable | Suspending step (or its embed call site) is not durable |
//! | E029 | SuspendingCapabilityMissingTimeout | Suspending step has no timeout, or timeout 0 |
//! | E131 | SuspendingCapabilityUnsupportedContext | Suspending step in onError, onWait or an AiAgent tool/memory |
//! | E132 | ControlCapabilityUnsupportedContext | Control step in onWait or an AiAgent tool/memory |
//! | E133 | InvalidWaitForInstancesConfig | WaitForInstances literal instanceIds or timeoutMs out of range |
//! | E134 | StateStepWithoutStateSchema | SetState/GetState in a workflow without stateSchema |
//! | E135 | UndeclaredStateField | SetState writes a field not declared in stateSchema |
//! | E136 | ReservedStepId | A step id collides with the onError error context (`error`, `__error`) |
//! | E137 | ReservedVariableName | A declared or config variable shadows a runtime-owned binding (`_instance_id`, `_item`, …) |
//! | E138 | UnsupportedGraphShape | An otherwise valid graph the compiler's support gate rejects (save-time backstop) |
//! | E139 | ConditionedEdgesWithoutDefault | Conditioned normal edges without a default edge |
//! | E140 | ConditionalMissingBranch | Conditional without a `true` or `false` edge |
//! | E141 | RoutingSwitchMissingDefault | Routing Switch without a `default` edge |
//! | E142 | OnErrorUnsupportedSource | onError edge from a step type that cannot route failures |
//! | E143 | UnknownEdgeLabel | Edge label the source step type does not route on |
//! | E144 | FanoutBranchConditionedExit | Parallel fan-out branch with a conditioned exit before the merge |
//! | E145 | NonDurableDelay | Delay in a non-durable workflow, body or step (a Delay must park) |
//! | E146 | MissingStepConfig | Split or Switch without the config its value lives in |
//! | E147 | InvalidMillisecondsValue | Literal Delay.durationMs / WaitForSignal.timeoutMs that is not a non-negative number |
//! | E148 | InvalidTemplateSyntax | A template value that does not parse |
//! | L… | Lisp | A diagnostic of the Lisp checker (`runtara_dsl::lisp`), with its code and source position |
//! | E149 | OnErrorNestingTooDeep | onError handlers nested more than 4 levels, or a handler chain that loops |
//! | E150 | VariableTypeMismatch | A declared variable's value does not match its `type` |
//! | E151 | FieldConditionWithoutTest | `visibleWhen`/`requiredWhen` with neither `equals` nor `notEquals` |
//! | E152 | OnWaitStepIdReused | A step id used twice at one position: in a graph and an `onWait` graph under it |
//! | E050 | InvalidChildVersion | Invalid child workflow version format |
//! | E051 | UndefinedDataReference | `data.*` field not in inputSchema |
//! | E052 | MissingInputSchema | `data.*` used but no inputSchema defined |
//! | E053 | UndefinedVariableReference | `variables.*` field not in variables |
//! | E054 | ChildMissingInputSchema | EmbedWorkflow provides inputs but child has no schema |
//! | E055 | MissingChildRequiredInputs | EmbedWorkflow missing required child inputs |
//! | E056 | CircularDependency | Circular dependency between workflows |
//! | E058 | UndefinedReferenceField | Nested `data.*`/`variables.*` field not known under a validated prefix |
//! | E059 | ReferenceNonObjectTraversal | Reference tries to traverse through a scalar or invalid container |
//! | E060 | StepNotYetExecuted | Reference to step that hasn't executed |
//! | E128 | Retired | Agent and EmbedWorkflow timeouts now use cooperative guest deadlines |
//! | E129 | RetryCountOverflow | Retries plus the initial attempt exceed u32 |
//! | E130 | StepIdMismatch | A step map key differs from its declared ID |
//! | E126 | UnknownReferenceRoot | Reference root is not one of the runtime's supported roots |
//! | E127 | ReferenceRootOutOfScope | `iteration`/`loop`/`item` root used where the runtime never populates it |
//! | E070 | UnknownVariable | Variable doesn't exist |
//! | E072 | InvalidConditionalEdge | Conditional outgoing edge is not a true/false branch |
//! | E080 | TypeMismatch | Value type doesn't match expected |
//! | E081 | InvalidEnumValue | Enum value not in allowed set |
//! | E090 | DuplicateStepName | Multiple steps with same name |
//! | E100 | DuplicateEdgePriority | Edges with duplicate priority |
//! | E101 | MultipleDefaultEdges | Multiple unconditional edges |
//! | E117 | FinishOutputMissingName | Finish output has no name |
//! | E118 | FinishOutputMissingSource | Finish output has no source |

use crate::dependency_analysis::{DependencyGraph, WorkflowReference};
use runtara_dsl::{
    CompositeInner, ExecutionGraph, InputMapping, MappingValue, SchemaField, SchemaFieldType, Step,
};
// The runtime's own path tokenizer, so validation splits a reference into
// exactly the segments a lookup will walk — in particular treating a
// bracket-quoted body like `data["a.b"]` as one opaque key, not a nested path.
use runtara_workflow_stdlib::reference_path::{
    PathDefect, WORKFLOW_REFERENCE_ROOTS, array_index, is_array_index_token, reference_root,
    reference_segments, tokenize_reference,
};
use std::collections::{BTreeMap, HashMap, HashSet};

#[path = "validation_operation_scoped.rs"]
mod operation_scoped;

#[path = "validation_state_schema.rs"]
mod state_schema;

// ============================================================================
// Validation Result Types
// ============================================================================

/// Result of workflow validation containing errors and warnings.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ValidationResult {
    /// Hard errors that prevent compilation.
    pub errors: Vec<ValidationError>,
    /// Soft warnings that don't prevent compilation but indicate potential issues.
    pub warnings: Vec<ValidationWarning>,
    /// Graph (container step ids from the root) findings are pushed for now.
    graph_path: Vec<String>,
    /// Every change of `graph_path`, in push order, with the finding counts at
    /// that moment, so each finding's graph can be looked up by its index.
    graph_path_marks: Vec<GraphPathMark>,
}

/// `graph_path` from the moment `errors`/`warnings` had these lengths.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct GraphPathMark {
    errors: usize,
    warnings: usize,
    path: Vec<String>,
}

impl ValidationResult {
    /// The graph of `errors[index]`: the ids of the Split, While or
    /// WaitForSignal steps whose bodies hold it, outermost first. Empty for
    /// the root graph. Step ids are unique per graph only, so this is what
    /// tells two same-named steps in different bodies apart.
    pub fn error_graph_path(&self, index: usize) -> &[String] {
        self.graph_path_at(index, |mark| mark.errors)
    }

    /// The graph of `warnings[index]`; see [`Self::error_graph_path`].
    pub fn warning_graph_path(&self, index: usize) -> &[String] {
        self.graph_path_at(index, |mark| mark.warnings)
    }

    fn graph_path_at(&self, index: usize, count: impl Fn(&GraphPathMark) -> usize) -> &[String] {
        // The latest mark set before the finding was pushed.
        let marks_before = self
            .graph_path_marks
            .partition_point(|mark| count(mark) <= index);
        match marks_before.checked_sub(1) {
            Some(mark) => &self.graph_path_marks[mark].path,
            None => &[],
        }
    }

    fn set_graph_path(&mut self, path: Vec<String>) {
        if self.graph_path != path {
            self.graph_path = path;
            self.graph_path_marks.push(GraphPathMark {
                errors: self.errors.len(),
                warnings: self.warnings.len(),
                path: self.graph_path.clone(),
            });
        }
    }

    /// Run `validate` with its findings attributed to the body of
    /// `container_step_id` (a Split, While or WaitForSignal `onWait`).
    pub(crate) fn in_subgraph(
        &mut self,
        container_step_id: &str,
        validate: impl FnOnce(&mut Self),
    ) {
        let outer = self.graph_path.clone();
        let mut inner = outer.clone();
        inner.push(container_step_id.to_string());
        self.set_graph_path(inner);
        validate(self);
        self.set_graph_path(outer);
    }

    /// Run `validate` with its findings attributed to `relative_path` below
    /// the current graph, for walkers that visit nested bodies themselves.
    pub(crate) fn at_relative_path(
        &mut self,
        relative_path: &[String],
        validate: impl FnOnce(&mut Self),
    ) {
        let outer = self.graph_path.clone();
        self.set_graph_path(outer.iter().chain(relative_path).cloned().collect());
        validate(self);
        self.set_graph_path(outer);
    }

    /// Returns true if there are no errors (warnings are allowed).
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }

    /// Returns true if there are any errors.
    pub fn has_errors(&self) -> bool {
        !self.errors.is_empty()
    }

    /// Returns true if there are any warnings.
    pub fn has_warnings(&self) -> bool {
        !self.warnings.is_empty()
    }

    /// Merge another validation result into this one.
    pub fn merge(&mut self, other: ValidationResult) {
        // `other`'s graphs are relative to the graph current here.
        let outer = self.graph_path.clone();
        for mark in other.graph_path_marks {
            self.graph_path_marks.push(GraphPathMark {
                errors: self.errors.len() + mark.errors,
                warnings: self.warnings.len() + mark.warnings,
                path: outer.iter().chain(&mark.path).cloned().collect(),
            });
        }
        self.errors.extend(other.errors);
        self.warnings.extend(other.warnings);
        // Findings pushed from here on are back in the current graph.
        self.graph_path_marks.push(GraphPathMark {
            errors: self.errors.len(),
            warnings: self.warnings.len(),
            path: outer,
        });
    }
}

// ============================================================================
// Validation Errors
// ============================================================================

/// A diagnostic of the Lisp checker, with its position in the source it was
/// found in (the root's, or an embedded child's).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LispIssue {
    /// The checker's code (`L…`).
    pub code: String,
    /// What is wrong.
    pub message: String,
    /// How to fix it, when the checker knows.
    pub hint: Option<String>,
    /// 1-based line where the construct starts.
    pub line: usize,
    /// 1-based column (in characters) where the construct starts.
    pub col: usize,
    /// 1-based line where the construct ends.
    pub end_line: usize,
    /// 1-based column where the construct ends (exclusive).
    pub end_col: usize,
    /// The runtime step id of the step the construct is in, when it is in one.
    pub step_id: Option<String>,
}

impl LispIssue {
    /// Convert a Lisp [`Diagnostic`](runtara_dsl::lisp::Diagnostic) against the
    /// source it was found in. `nodes` (the workflow's projected flow nodes)
    /// give the step the diagnostic is in; pass none for a parse error.
    pub fn from_diagnostic(
        source: &str,
        diag: &runtara_dsl::lisp::Diagnostic,
        nodes: &[runtara_dsl::lisp::FlowNode],
    ) -> Self {
        let view = runtara_dsl::lisp::LineIndex::new(source).span_view(diag.span);
        let step_id = runtara_dsl::lisp::find_node_at_span(nodes, diag.span.start, diag.span.end)
            .and_then(|n| n.runtime_step_id.clone());
        Self {
            code: diag.code.clone(),
            message: diag.message.clone(),
            hint: diag.hint.clone(),
            line: view.start_line,
            col: view.start_col,
            end_line: view.end_line,
            end_col: view.end_col,
            step_id,
        }
    }
}

impl std::fmt::Display for LispIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "[{}] {}:{}: {}",
            self.code, self.line, self.col, self.message
        )?;
        if let Some(hint) = &self.hint {
            write!(f, " (hint: {hint})")?;
        }
        Ok(())
    }
}

/// Errors that can occur during validation.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[allow(missing_docs)] // Fields are self-documenting from variant docs
pub enum ValidationError {
    /// A diagnostic of the Lisp checker, with its source position.
    Lisp(LispIssue),
    // === Graph Structure Errors ===
    /// A map key disagrees with the step's inner ID. Enforcing equality also
    /// guarantees unique IDs within each graph, since map keys are unique.
    StepIdMismatch {
        graph_path: String,
        step_key: String,
        step_id: String,
    },
    /// Entry point step does not exist in the workflow.
    EntryPointNotFound {
        entry_point: String,
        available_steps: Vec<String>,
    },
    /// A step is not reachable from the entry point.
    UnreachableStep { step_id: String },
    /// A `Finish` step is defined but not reachable from the entry point.
    /// Calls out the missing edge specifically — without it, the subgraph
    /// silently falls through to a `null` result.
    UnreachableFinish {
        step_id: String,
        entry_point: String,
        defined_edges: usize,
    },
    /// Workflow has no steps defined.
    EmptyWorkflow,
    /// A Finish output mapping has an empty output name.
    FinishOutputMissingName { step_id: String },
    /// A Finish output mapping names an output but has no source value.
    FinishOutputMissingSource {
        step_id: String,
        output_name: String,
    },

    // === Reference Errors ===
    /// A step reference points to a non-existent step.
    InvalidStepReference {
        step_id: String,
        reference_path: String,
        referenced_step_id: String,
        available_steps: Vec<String>,
    },
    /// A reference path has invalid syntax.
    InvalidReferencePath {
        step_id: String,
        reference_path: String,
        reason: String,
    },
    /// An executionPlan edge references a step id absent from `steps`. Such a
    /// dangling edge passes the other structural checks but breaks the direct
    /// compiler's coverage invariant, surfacing only at compile time as a
    /// confusing `execution-plan-routing` cascade. Flag it here so curators can
    /// fix the graph before deploy.
    EdgeReferencesUnknownStep {
        from_step: String,
        to_step: String,
        /// Which endpoint is missing: `"fromStep"` or `"toStep"`.
        endpoint: String,
        /// The specific step id that does not exist.
        missing_step: String,
        /// Edge label when present (e.g. `"true"` / `"false"` / `"onError"`).
        label: Option<String>,
        available_steps: Vec<String>,
    },

    // === Agent/Capability Errors ===
    /// Agent does not exist.
    UnknownAgent {
        step_id: String,
        agent_id: String,
        available_agents: Vec<String>,
    },
    /// Capability does not exist for the agent.
    UnknownCapability {
        step_id: String,
        agent_id: String,
        capability_id: String,
        available_capabilities: Vec<String>,
    },
    /// Required capability input is missing.
    MissingRequiredInput {
        step_id: String,
        agent_id: String,
        capability_id: String,
        input_name: String,
    },
    /// Agent capability requires a connection_id but none was configured.
    AgentMissingConnection {
        step_id: String,
        agent_id: String,
        capability_id: String,
    },

    // === Child Workflow Errors ===
    /// Invalid child workflow version format.
    InvalidChildVersion {
        step_id: String,
        child_workflow_id: String,
        version: String,
        reason: String,
    },

    // === Reference Validation Errors ===
    /// A data reference is used but not defined in inputSchema.
    UndefinedDataReference {
        step_id: String,
        reference: String,
        field_name: String,
        available_fields: Vec<String>,
    },

    /// A data reference is used but no inputSchema is defined.
    MissingInputSchema { step_id: String, reference: String },

    /// A variable reference is used but not defined in variables.
    UndefinedVariableReference {
        step_id: String,
        reference: String,
        variable_name: String,
        available_variables: Vec<String>,
    },

    /// A reference enters a known object/schema area and names a field that is
    /// known not to exist.
    UndefinedReferenceField {
        step_id: String,
        reference: String,
        known_prefix: String,
        missing_field: String,
        available_fields: Vec<String>,
    },

    /// A reference tries to traverse through a value/schema that is known not
    /// to be an object or array container.
    ReferenceNonObjectTraversal {
        step_id: String,
        reference: String,
        known_prefix: String,
        actual_type: String,
        attempted_field: String,
    },

    /// A reference's root segment is not one of the runtime's recognized
    /// scope roots (`data`, `variables`, `workflow`, `steps`, `loop`, `item`
    /// — see `is_qualified_workflow_path` in the direct-json runtime). The
    /// runtime resolves any other root to `null` via the same lookup path as
    /// a legitimate reference, so a typo'd or invented root compiles,
    /// deploys, and runs silently instead of failing loudly.
    UnknownReferenceRoot {
        step_id: String,
        reference: String,
        root: String,
        legal_roots: Vec<String>,
    },

    /// A reference uses the `loop` or `item` root outside the scope where the
    /// runtime actually populates it (`item` outside a Filter step's own
    /// condition or a Split subgraph; `loop` outside a While step's own
    /// condition or a While/Split subgraph). The root is real, just
    /// unpopulated here — same silent-null failure mode as
    /// [`Self::UnknownReferenceRoot`].
    ReferenceRootOutOfScope {
        step_id: String,
        reference: String,
        root: String,
        reason: String,
    },

    // === EmbedWorkflow Input Validation Errors ===
    /// EmbedWorkflow provides inputs but child has no inputSchema.
    ChildMissingInputSchema {
        step_id: String,
        child_workflow_id: String,
    },

    /// EmbedWorkflow is missing required inputs for child workflow.
    MissingChildRequiredInputs {
        step_id: String,
        child_workflow_id: String,
        missing_fields: Vec<MissingInputField>,
        provided_fields: Vec<String>,
    },

    /// EmbedWorkflow references a child workflow that is not present in the
    /// validation closure (e.g. it does not exist, or was not provided).
    /// A workflow with a dangling child reference can never compile.
    MissingChildWorkflow {
        step_id: String,
        child_workflow_id: String,
    },

    /// The same step id is used by more than one `EmbedWorkflow` step across
    /// the workflow closure (parent, children, grandchildren, …). The direct
    /// emitter keys the flattened child list by embed step id, so this can
    /// never compile (`embed-workflow-duplicate-child`).
    DuplicateEmbedStepId { step_id: String },

    /// Circular dependency detected between workflows.
    CircularDependency { cycle_path: Vec<String> },

    // === Execution Order Errors ===
    /// A step references another step that hasn't executed yet.
    StepNotYetExecuted {
        step_id: String,
        referenced_step_id: String,
    },

    // === Variable Errors ===
    /// A variable reference points to a non-existent variable.
    UnknownVariable {
        step_id: String,
        variable_name: String,
        available_variables: Vec<String>,
    },

    // === Type Errors ===
    /// An immediate value has the wrong type for the expected field.
    TypeMismatch {
        step_id: String,
        field_name: String,
        expected_type: String,
        actual_type: String,
    },
    /// An enum value is not in the allowed set.
    InvalidEnumValue {
        step_id: String,
        field_name: String,
        value: String,
        allowed_values: Vec<String>,
    },
    /// A condition payload inside an agent input mapping has a shape that the
    /// agent/runtime boundary will reject.
    InvalidConditionShape {
        step_id: String,
        field_name: String,
        path: String,
        message: String,
    },
    /// A workflow condition (Conditional/While/Filter step or executionPlan
    /// edge) uses an operator that only exists for object-model query
    /// conditions. The workflow runtime has no evaluator for these operators,
    /// so the condition can never hold.
    QueryOnlyConditionOperator {
        step_id: String,
        /// Where the condition lives: `"condition"` for step conditions, or a
        /// human-readable edge description for executionPlan edges.
        location: String,
        operator: String,
    },

    // === Unsupported Step Configuration Errors ===
    /// Retries plus the initial attempt cannot fit in the runtime u32 counter.
    RetryCountOverflow { step_id: String, max_retries: u32 },

    // === Naming Errors ===
    /// Multiple steps have the same name.
    DuplicateStepName { name: String, step_ids: Vec<String> },

    // === Edge Condition Errors ===
    /// Multiple conditional edges from the same step have the same priority.
    DuplicateEdgePriority {
        from_step: String,
        label: Option<String>,
        priority: i32,
        duplicate_targets: Vec<String>,
    },
    /// More than one edge without a condition from the same step (for same label).
    MultipleDefaultEdges {
        from_step: String,
        label: Option<String>,
        targets: Vec<String>,
    },
    /// A step fans out to multiple unconditional (parallel) successors whose
    /// branches never re-converge at a single merge point. Parallel branches all
    /// run, so non-converging branches produce more than one independent exit —
    /// an ambiguous workflow result. Valid parallel fan-out must rejoin (a
    /// diamond) before terminating.
    ParallelFanoutNoMerge {
        from_step: String,
        targets: Vec<String>,
    },
    /// Conditional outgoing edge is not a true/false branch.
    InvalidConditionalEdge {
        from_step: String,
        to_step: String,
        label: Option<String>,
        reason: String,
    },

    // === AI Agent Errors ===
    /// AI Agent step has duplicate tool labels, including generated MCP names.
    AiAgentDuplicateToolLabel { step_id: String, label: String },
    /// AI Agent step has an invalid tool edge label (must be alphanumeric + underscore).
    AiAgentInvalidToolLabel { step_id: String, label: String },
    /// AI Agent step is missing connection_id (required for LLM access).
    AiAgentMissingConnection { step_id: String },
    /// AI Agent step has multiple "memory" labeled edges (at most one allowed).
    AiAgentMultipleMemoryEdges { step_id: String },
    /// AI Agent step has a "memory" edge pointing to a non-Agent step.
    AiAgentMemoryEdgeNotAgent {
        step_id: String,
        target_step_id: String,
    },
    /// AI Agent step has memory config but no "memory" edge in the execution plan.
    AiAgentMemoryConfigWithoutEdge { step_id: String },
    /// AI Agent step has a "memory" edge but no memory config.
    AiAgentMemoryEdgeWithoutConfig { step_id: String },
    /// AI Agent step has an `mcp.*` edge whose target is not an Agent step.
    AiAgentMcpEdgeNotAgent {
        step_id: String,
        target_step_id: String,
        label: String,
    },
    /// AI Agent step has an `mcp.*` edge whose target Agent step has
    /// `agent_id != "mcp"`.
    AiAgentMcpEdgeWrongAgentId {
        step_id: String,
        target_step_id: String,
        label: String,
        actual_agent_id: String,
    },
    /// AI Agent step has an `mcp.*` edge with an empty toolset suffix.
    AiAgentMcpEdgeEmptySuffix { step_id: String, label: String },
    /// AI Agent step has two `mcp.*` edges with the same toolset suffix.
    AiAgentMcpEdgeDuplicateSuffix { step_id: String, toolset: String },

    // === Operation-Scoped Step Errors (runtara_dsl::step_context_rules) ===
    /// A suspending capability runs on a non-durable step, or under a
    /// non-durable EmbedWorkflow call site.
    SuspendingCapabilityNotDurable {
        /// The Agent step, or the EmbedWorkflow call site to make durable.
        step_id: String,
        /// `agent:capability` of the suspending call.
        capability: String,
        /// Set when `step_id` is an EmbedWorkflow call site whose workflow
        /// (closure) holds the suspending call.
        child_workflow_id: Option<String>,
    },
    /// A suspending capability runs on a step without a timeout (or timeout 0).
    SuspendingCapabilityMissingTimeout { step_id: String, capability: String },
    /// A suspending capability in a context v1 does not support.
    SuspendingCapabilityUnsupportedContext {
        step_id: String,
        capability: String,
        /// Key of the violated rule (`runtara_dsl::step_context_rules`).
        context: String,
        child_workflow_id: Option<String>,
    },
    /// A control-agent capability in a context v1 does not support.
    ControlCapabilityUnsupportedContext {
        step_id: String,
        capability: String,
        /// Key of the violated rule (`runtara_dsl::step_context_rules`).
        context: String,
        child_workflow_id: Option<String>,
    },
    /// A WaitForInstances step's literal `instanceIds` or `timeoutMs` can
    /// never run: not an array of ids, empty, over the target cap, or a
    /// timeout that is not a positive integer.
    InvalidWaitForInstancesConfig {
        step_id: String,
        /// `instanceIds` or `timeoutMs`.
        field: String,
        message: String,
    },
    /// A SetState or GetState step in a workflow that declares no
    /// `stateSchema`.
    StateStepWithoutStateSchema { step_id: String, step_type: String },
    /// A SetState step writes a field that `stateSchema` does not declare.
    UndeclaredStateField {
        step_id: String,
        field_name: String,
        declared: Vec<String>,
    },
    /// A step id that onError handlers reuse for the error context
    /// (`steps.error` / `steps.__error`), so the step's output would be
    /// replaced by the error envelope inside handlers.
    ReservedStepId { step_id: String },
    /// An authored variable named like a runtime-owned binding
    /// (`_instance_id`, `_tenant_id`, `_item`, …; see
    /// `runtara_dsl::RUNTIME_VARIABLE_NAMES`), which it would shadow. `scope`
    /// names where it was declared.
    ReservedVariableName { scope: String, name: String },
    /// The graph is otherwise valid, but the compiler cannot lower this shape
    /// yet, so saving it would only fail at compile. Carries the compiler's
    /// own reason.
    UnsupportedGraphShape {
        step_id: Option<String>,
        feature: String,
        reason: String,
    },
    /// A step has conditioned normal edges but no unconditioned one to take
    /// when none matches.
    ConditionedEdgesWithoutDefault { from_step: String },
    /// A Conditional step is missing its `true` or `false` edge.
    ConditionalMissingBranch { step_id: String, branch: String },
    /// A routing Switch (a case has a `route`) has no `default` edge.
    RoutingSwitchMissingDefault { step_id: String },
    /// An `onError` edge leaves a step type that cannot route its failures.
    OnErrorUnsupportedSource { step_id: String, step_type: String },
    /// An edge label the source step type does not route on.
    UnknownEdgeLabel {
        from_step: String,
        step_type: String,
        label: String,
        allowed: Vec<String>,
    },
    /// A parallel fan-out branch leaves through a conditioned edge before
    /// reaching the merge point, so the branches cannot run as one region.
    FanoutBranchConditionedExit {
        from_step: String,
        branch_step: String,
    },
    /// A Delay that is not durable (its own `durable: false`, or a
    /// non-durable workflow or body): a Delay parks the run, which needs
    /// durability, so it cannot be built.
    NonDurableDelay { step_id: String },
    /// A Split or Switch without `config`, whose `value` it requires.
    MissingStepConfig { step_id: String, step_type: String },
    /// A literal duration or timeout that is not a non-negative number of
    /// milliseconds, which the runtime would reject on every run.
    InvalidMillisecondsValue {
        step_id: String,
        field: String,
        value: String,
    },
    /// A template value that does not parse.
    InvalidTemplateSyntax {
        step_id: String,
        template: String,
        reason: String,
    },
    /// onError handlers that themselves have onError handlers nest deeper
    /// than the compiler lowers, or a handler chain leads back to a step
    /// already in it.
    OnErrorNestingTooDeep {
        step_id: String,
        max_depth: usize,
        cyclic: bool,
    },
    /// A declared variable whose value does not match its `type`.
    VariableTypeMismatch {
        name: String,
        declared: String,
        actual: String,
    },
    /// A `visibleWhen` / `requiredWhen` with neither `equals` nor `notEquals`.
    FieldConditionWithoutTest {
        location: String,
        field: String,
        condition: String,
    },
    /// A step id used twice at one position: in a graph and in an `onWait`
    /// graph under it, or in two such `onWait` graphs. An `onWait` graph runs
    /// at its WaitForSignal step's position, so steps with one id there share
    /// their checkpoints.
    OnWaitStepIdReused {
        step_id: String,
        /// The graphs that use the id, outermost first.
        places: Vec<String>,
    },
}

/// Information about a missing required input field.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MissingInputField {
    /// Field name
    pub name: String,
    /// Field type (String, Integer, etc.)
    pub field_type: String,
    /// Optional description from schema
    pub description: Option<String>,
}

impl ValidationError {
    /// Stable machine-readable code for this error — the `[EXXX]` prefix of
    /// the [`Display`](std::fmt::Display) message. Single source of truth:
    /// API DTOs must derive their `code` field from this method so the
    /// rendered text and the structured code can never disagree.
    pub fn code(&self) -> &str {
        match self {
            Self::Lisp(issue) => &issue.code,
            Self::EntryPointNotFound { .. } => "E001",
            Self::UnreachableStep { .. } => "E002",
            Self::UnreachableFinish { .. } => "E003",
            Self::EmptyWorkflow => "E004",
            Self::FinishOutputMissingName { .. } => "E117",
            Self::FinishOutputMissingSource { .. } => "E118",
            Self::InvalidStepReference { .. } => "E010",
            Self::InvalidReferencePath { .. } => "E011",
            Self::EdgeReferencesUnknownStep { .. } => "E014",
            Self::UnknownAgent { .. } => "E020",
            Self::UnknownCapability { .. } => "E021",
            Self::MissingRequiredInput { .. } => "E022",
            Self::AgentMissingConnection { .. } => "E026",
            Self::InvalidChildVersion { .. } => "E050",
            Self::UndefinedDataReference { .. } => "E051",
            Self::MissingInputSchema { .. } => "E052",
            Self::UndefinedVariableReference { .. } => "E053",
            Self::UndefinedReferenceField { .. } => "E058",
            Self::ReferenceNonObjectTraversal { .. } => "E059",
            Self::UnknownReferenceRoot { .. } => "E126",
            Self::ReferenceRootOutOfScope { .. } => "E127",
            Self::ChildMissingInputSchema { .. } => "E054",
            Self::MissingChildWorkflow { .. } => "E124",
            Self::DuplicateEmbedStepId { .. } => "E125",
            Self::MissingChildRequiredInputs { .. } => "E055",
            Self::CircularDependency { .. } => "E056",
            Self::StepNotYetExecuted { .. } => "E012",
            Self::UnknownVariable { .. } => "E013",
            Self::TypeMismatch { .. } => "E023",
            Self::InvalidEnumValue { .. } => "E024",
            Self::InvalidConditionShape { .. } => "E025",
            Self::QueryOnlyConditionOperator { .. } => "E027",
            Self::RetryCountOverflow { .. } => "E129",
            Self::StepIdMismatch { .. } => "E130",
            Self::DuplicateStepName { .. } => "E060",
            Self::DuplicateEdgePriority { .. } => "E070",
            Self::MultipleDefaultEdges { .. } => "E071",
            Self::ParallelFanoutNoMerge { .. } => "E073",
            Self::InvalidConditionalEdge { .. } => "E072",
            Self::AiAgentDuplicateToolLabel { .. } => "E110",
            Self::AiAgentInvalidToolLabel { .. } => "E111",
            Self::AiAgentMissingConnection { .. } => "E112",
            Self::AiAgentMultipleMemoryEdges { .. } => "E113",
            Self::AiAgentMemoryEdgeNotAgent { .. } => "E114",
            Self::AiAgentMemoryConfigWithoutEdge { .. } => "E115",
            Self::AiAgentMemoryEdgeWithoutConfig { .. } => "E116",
            Self::AiAgentMcpEdgeNotAgent { .. } => "E120",
            Self::AiAgentMcpEdgeWrongAgentId { .. } => "E121",
            Self::AiAgentMcpEdgeEmptySuffix { .. } => "E122",
            Self::AiAgentMcpEdgeDuplicateSuffix { .. } => "E123",
            Self::SuspendingCapabilityNotDurable { .. } => "E028",
            Self::SuspendingCapabilityMissingTimeout { .. } => "E029",
            Self::SuspendingCapabilityUnsupportedContext { .. } => "E131",
            Self::ControlCapabilityUnsupportedContext { .. } => "E132",
            Self::InvalidWaitForInstancesConfig { .. } => "E133",
            Self::StateStepWithoutStateSchema { .. } => "E134",
            Self::UndeclaredStateField { .. } => "E135",
            Self::ReservedStepId { .. } => "E136",
            Self::ReservedVariableName { .. } => "E137",
            Self::UnsupportedGraphShape { .. } => "E138",
            Self::ConditionedEdgesWithoutDefault { .. } => "E139",
            Self::ConditionalMissingBranch { .. } => "E140",
            Self::RoutingSwitchMissingDefault { .. } => "E141",
            Self::OnErrorUnsupportedSource { .. } => "E142",
            Self::UnknownEdgeLabel { .. } => "E143",
            Self::FanoutBranchConditionedExit { .. } => "E144",
            Self::NonDurableDelay { .. } => "E145",
            Self::MissingStepConfig { .. } => "E146",
            Self::InvalidMillisecondsValue { .. } => "E147",
            Self::InvalidTemplateSyntax { .. } => "E148",
            Self::OnErrorNestingTooDeep { .. } => "E149",
            Self::VariableTypeMismatch { .. } => "E150",
            Self::FieldConditionWithoutTest { .. } => "E151",
            Self::OnWaitStepIdReused { .. } => "E152",
        }
    }
}

impl std::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ValidationError::Lisp(issue) => issue.fmt(f),
            ValidationError::StepIdMismatch {
                graph_path,
                step_key,
                step_id,
            } => write!(
                f,
                "[E130] {}",
                crate::graph_identity::identity_message(graph_path, step_key, step_id)
            ),
            // Graph Structure Errors
            ValidationError::EntryPointNotFound {
                entry_point,
                available_steps,
            } => {
                write!(
                    f,
                    "[E001] Entry point '{}' not found in steps. Available steps: {}",
                    entry_point,
                    if available_steps.is_empty() {
                        "(none)".to_string()
                    } else {
                        available_steps.join(", ")
                    }
                )
            }
            ValidationError::UnreachableStep { step_id } => {
                write!(
                    f,
                    "[E002] Step '{}' is unreachable from the entry point",
                    step_id
                )
            }
            ValidationError::UnreachableFinish {
                step_id,
                entry_point,
                defined_edges,
            } => {
                write!(
                    f,
                    "[E003] Finish step '{}' is defined but not reachable from entry point '{}'. \
                     Without an executionPlan edge ending at '{}', the workflow (or Split iteration) \
                     silently returns null. Add an edge ending at '{}' (the executionPlan currently has \
                     {} edge(s)), or remove the step.",
                    step_id, entry_point, step_id, step_id, defined_edges
                )
            }
            ValidationError::EmptyWorkflow => {
                write!(f, "[E004] Workflow has no steps defined")
            }
            ValidationError::FinishOutputMissingName { step_id } => {
                write!(
                    f,
                    "[E117] Finish step '{}' has an output with no name",
                    step_id
                )
            }
            ValidationError::FinishOutputMissingSource {
                step_id,
                output_name,
            } => {
                write!(
                    f,
                    "[E118] Finish step '{}' output '{}' is missing a source",
                    step_id, output_name
                )
            }

            // Reference Errors
            ValidationError::InvalidStepReference {
                step_id,
                reference_path,
                referenced_step_id,
                available_steps,
            } => {
                let suggestion = find_similar_name(referenced_step_id, available_steps);
                let suggestion_text = suggestion
                    .map(|s| format!(". Did you mean '{}'?", s))
                    .unwrap_or_default();
                write!(
                    f,
                    "[E010] Step '{}' references '{}' but step '{}' does not exist{}",
                    step_id, reference_path, referenced_step_id, suggestion_text
                )
            }
            ValidationError::InvalidReferencePath {
                step_id,
                reference_path,
                reason,
            } => {
                write!(
                    f,
                    "[E011] Step '{}' has invalid reference path '{}': {}",
                    step_id, reference_path, reason
                )
            }
            ValidationError::EdgeReferencesUnknownStep {
                from_step,
                to_step,
                endpoint,
                missing_step,
                label,
                available_steps,
            } => {
                let suggestion = find_similar_name(missing_step, available_steps);
                let suggestion_text = suggestion
                    .map(|s| format!(". Did you mean '{}'?", s))
                    .unwrap_or_default();
                let label_text = label
                    .as_deref()
                    .map(|l| format!(" (label '{}')", l))
                    .unwrap_or_default();
                write!(
                    f,
                    "[E014] Execution plan edge '{}' -> '{}'{} references {} '{}', which does not exist in steps{}",
                    from_step, to_step, label_text, endpoint, missing_step, suggestion_text
                )
            }

            // Agent/Capability Errors
            ValidationError::UnknownAgent {
                step_id,
                agent_id,
                available_agents,
            } => {
                let suggestion = find_similar_name(agent_id, available_agents);
                let suggestion_text = suggestion
                    .map(|s| format!(". Did you mean '{}'?", s))
                    .unwrap_or_default();
                write!(
                    f,
                    "[E020] Step '{}' uses unknown agent '{}'{}\n       Available agents: {}",
                    step_id,
                    agent_id,
                    suggestion_text,
                    available_agents.join(", ")
                )
            }
            ValidationError::UnknownCapability {
                step_id,
                agent_id,
                capability_id,
                available_capabilities,
            } => {
                let suggestion = find_similar_name(capability_id, available_capabilities);
                let suggestion_text = suggestion
                    .map(|s| format!(". Did you mean '{}'?", s))
                    .unwrap_or_default();
                write!(
                    f,
                    "[E021] Step '{}': agent '{}' has no capability '{}'{}\n       Available capabilities: {}",
                    step_id,
                    agent_id,
                    capability_id,
                    suggestion_text,
                    if available_capabilities.is_empty() {
                        "(none)".to_string()
                    } else {
                        available_capabilities.join(", ")
                    }
                )
            }
            ValidationError::MissingRequiredInput {
                step_id,
                agent_id,
                capability_id,
                input_name,
            } => {
                write!(
                    f,
                    "[E022] Step '{}': capability '{}:{}' requires input '{}' but it is not provided",
                    step_id, agent_id, capability_id, input_name
                )
            }
            ValidationError::AgentMissingConnection {
                step_id,
                agent_id,
                capability_id,
            } => {
                write!(
                    f,
                    "[E026] Step '{}': capability '{}:{}' requires connection_id but no connectionId is configured",
                    step_id, agent_id, capability_id
                )
            }

            // Child Workflow Errors
            ValidationError::InvalidChildVersion {
                step_id,
                child_workflow_id,
                version,
                reason,
            } => {
                write!(
                    f,
                    "[E050] Step '{}': child workflow '{}' has invalid version '{}': {}",
                    step_id, child_workflow_id, version, reason
                )
            }

            // Reference Validation Errors
            ValidationError::UndefinedDataReference {
                step_id,
                reference,
                field_name,
                available_fields,
            } => {
                let suggestion = find_similar_name(field_name, available_fields);
                let suggestion_text = suggestion
                    .map(|s| format!(". Did you mean '{}'?", s))
                    .unwrap_or_default();
                write!(
                    f,
                    "[E051] Step '{}' references '{}' but field '{}' is not defined in inputSchema{}\n       Available fields: {}",
                    step_id,
                    reference,
                    field_name,
                    suggestion_text,
                    if available_fields.is_empty() {
                        "(none)".to_string()
                    } else {
                        available_fields.join(", ")
                    }
                )
            }
            ValidationError::MissingInputSchema { step_id, reference } => {
                write!(
                    f,
                    "[E052] Step '{}' references '{}' but no inputSchema is defined.\n       Add an inputSchema to define expected input fields.",
                    step_id, reference
                )
            }
            ValidationError::UndefinedVariableReference {
                step_id,
                reference,
                variable_name,
                available_variables,
            } => {
                let suggestion = find_similar_name(variable_name, available_variables);
                let suggestion_text = suggestion
                    .map(|s| format!(". Did you mean '{}'?", s))
                    .unwrap_or_default();
                write!(
                    f,
                    "[E053] Step '{}' references '{}' but variable '{}' is not defined{}\n       Available variables: {}",
                    step_id,
                    reference,
                    variable_name,
                    suggestion_text,
                    if available_variables.is_empty() {
                        "(none)".to_string()
                    } else {
                        available_variables.join(", ")
                    }
                )
            }
            ValidationError::UndefinedReferenceField {
                step_id,
                reference,
                known_prefix,
                missing_field,
                available_fields,
            } => {
                let suggestion = find_similar_name(missing_field, available_fields);
                let suggestion_text = suggestion
                    .map(|s| format!(". Did you mean '{}'?", s))
                    .unwrap_or_default();
                write!(
                    f,
                    "[E058] Step '{}' references '{}' but '{}' has no field '{}'{}\n       Available fields: {}",
                    step_id,
                    reference,
                    known_prefix,
                    missing_field,
                    suggestion_text,
                    if available_fields.is_empty() {
                        "(none)".to_string()
                    } else {
                        available_fields.join(", ")
                    }
                )
            }
            ValidationError::ReferenceNonObjectTraversal {
                step_id,
                reference,
                known_prefix,
                actual_type,
                attempted_field,
            } => {
                write!(
                    f,
                    "[E059] Step '{}' references '{}' but '{}' is '{}' and cannot be traversed to '{}'",
                    step_id, reference, known_prefix, actual_type, attempted_field
                )
            }
            ValidationError::UnknownReferenceRoot {
                step_id,
                reference,
                root,
                legal_roots,
            } => {
                write!(
                    f,
                    "[E126] Step '{}' references '{}' but '{}' is not a recognized reference root.\n       Legal roots: {}",
                    step_id,
                    reference,
                    root,
                    legal_roots.join(", ")
                )
            }
            ValidationError::ReferenceRootOutOfScope {
                step_id,
                reference,
                root,
                reason,
            } => {
                write!(
                    f,
                    "[E127] Step '{}' references '{}' but the '{}' root is not available here: {}",
                    step_id, reference, root, reason
                )
            }
            ValidationError::ChildMissingInputSchema {
                step_id,
                child_workflow_id,
            } => {
                write!(
                    f,
                    "[E054] EmbedWorkflow step '{}' provides inputs to child '{}' but child has no inputSchema defined.\n       Add inputSchema to the child workflow or remove inputMapping.",
                    step_id, child_workflow_id
                )
            }
            ValidationError::MissingChildWorkflow {
                step_id,
                child_workflow_id,
            } => {
                write!(
                    f,
                    "[E124] EmbedWorkflow step '{}' references child workflow '{}', which was not found.\n       The workflow cannot compile until the child exists.",
                    step_id, child_workflow_id
                )
            }
            ValidationError::DuplicateEmbedStepId { step_id } => {
                write!(
                    f,
                    "[E125] Step id '{}' is used by more than one EmbedWorkflow step across this workflow and its embedded children.\n       Embed step ids must be unique across the whole closure — rename one of the steps.",
                    step_id
                )
            }
            ValidationError::MissingChildRequiredInputs {
                step_id,
                child_workflow_id,
                missing_fields,
                provided_fields,
            } => {
                let mut msg = format!(
                    "[E055] EmbedWorkflow step '{}' is missing required inputs for child workflow '{}':\n",
                    step_id, child_workflow_id
                );
                msg.push_str("       Missing fields:\n");
                for field in missing_fields {
                    msg.push_str(&format!("         - {} ({})", field.name, field.field_type));
                    if let Some(ref desc) = field.description {
                        msg.push_str(&format!(": {}", desc));
                    }
                    msg.push('\n');
                }
                if !provided_fields.is_empty() {
                    msg.push_str("       Provided fields:\n");
                    for field in provided_fields {
                        msg.push_str(&format!("         - {} ✓\n", field));
                    }
                }
                write!(f, "{}", msg.trim_end())
            }
            ValidationError::CircularDependency { cycle_path } => {
                let mut msg =
                    String::from("[E056] Circular dependency detected in workflow graph:\n");
                for (i, workflow) in cycle_path.iter().enumerate() {
                    if i == 0 {
                        msg.push_str(&format!("         {}\n", workflow));
                    } else if i == cycle_path.len() - 1 {
                        msg.push_str(&format!("       → {} ← cycle\n", workflow));
                    } else {
                        msg.push_str(&format!("       → {}\n", workflow));
                    }
                }
                msg.push_str("\n       Remove the EmbedWorkflow step that creates this cycle.");
                write!(f, "{}", msg)
            }

            // Execution Order Errors
            ValidationError::StepNotYetExecuted {
                step_id,
                referenced_step_id,
            } => {
                write!(
                    f,
                    "[E012] Step '{}' references step '{}' which has not executed yet. \
                     Steps can only reference outputs from steps that execute before them.",
                    step_id, referenced_step_id
                )
            }

            // Variable Errors
            ValidationError::UnknownVariable {
                step_id,
                variable_name,
                available_variables,
            } => {
                let suggestion = find_similar_name(variable_name, available_variables);
                let suggestion_text = suggestion
                    .map(|s| format!(". Did you mean '{}'?", s))
                    .unwrap_or_default();
                write!(
                    f,
                    "[E013] Step '{}' references unknown variable '{}'{}\n       Available variables: {}",
                    step_id,
                    variable_name,
                    suggestion_text,
                    if available_variables.is_empty() {
                        "(none)".to_string()
                    } else {
                        available_variables.join(", ")
                    }
                )
            }

            // Type Errors
            ValidationError::TypeMismatch {
                step_id,
                field_name,
                expected_type,
                actual_type,
            } => {
                write!(
                    f,
                    "[E023] Step '{}': field '{}' expects type '{}' but got '{}'",
                    step_id, field_name, expected_type, actual_type
                )
            }
            ValidationError::InvalidEnumValue {
                step_id,
                field_name,
                value,
                allowed_values,
            } => {
                write!(
                    f,
                    "[E024] Step '{}': field '{}' has invalid value '{}'. Allowed values: {}",
                    step_id,
                    field_name,
                    value,
                    allowed_values.join(", ")
                )
            }
            ValidationError::InvalidConditionShape {
                step_id,
                field_name,
                path,
                message,
            } => {
                write!(
                    f,
                    "[E025] Step '{}': condition input '{}' has invalid shape at {}: {}",
                    step_id, field_name, path, message
                )
            }
            ValidationError::QueryOnlyConditionOperator {
                step_id,
                location,
                operator,
            } => {
                write!(
                    f,
                    "[E027] Step '{}': operator '{}' in {} is only valid inside object-model \
                     query conditions; the workflow runtime cannot evaluate it",
                    step_id, operator, location
                )
            }
            ValidationError::RetryCountOverflow {
                step_id,
                max_retries,
            } => {
                write!(
                    f,
                    "[E129] Step '{step_id}': {}",
                    crate::retry_budget::retry_count_message(u64::from(*max_retries))
                )
            }
            ValidationError::DuplicateStepName { name, step_ids } => {
                write!(
                    f,
                    "[E060] Multiple steps have the same name '{}': {}",
                    name,
                    step_ids.join(", ")
                )
            }

            // Edge Condition Errors
            ValidationError::DuplicateEdgePriority {
                from_step,
                label,
                priority,
                duplicate_targets,
            } => {
                let label_str = label.as_deref().unwrap_or("(default)");
                write!(
                    f,
                    "[E070] Step '{}' has multiple '{}' edges with the same priority {}. \
                     Conditional edges must have unique priorities. Targets: {}",
                    from_step,
                    label_str,
                    priority,
                    duplicate_targets.join(", ")
                )
            }
            ValidationError::MultipleDefaultEdges {
                from_step,
                label,
                targets,
            } => {
                let label_str = label.as_deref().unwrap_or("(default)");
                write!(
                    f,
                    "[E071] Step '{}' has multiple '{}' edges without conditions. \
                     At most one default (condition-less) edge is allowed. Targets: {}",
                    from_step,
                    label_str,
                    targets.join(", ")
                )
            }
            ValidationError::ParallelFanoutNoMerge { from_step, targets } => {
                write!(
                    f,
                    "[E073] Step '{}' fans out to parallel branches that never re-converge: {}. \
                     Unconditional parallel branches all execute, so non-merging branches \
                     produce more than one independent exit (an ambiguous result). Re-join the \
                     branches at a single merge step, or make the edges conditional so exactly \
                     one runs.",
                    from_step,
                    targets.join(", ")
                )
            }
            ValidationError::InvalidConditionalEdge {
                from_step,
                to_step,
                label,
                reason,
            } => {
                let label_str = label.as_deref().unwrap_or("(default)");
                write!(
                    f,
                    "[E072] Conditional step '{}' has invalid edge to '{}' with label '{}': {}",
                    from_step, to_step, label_str, reason
                )
            }
            ValidationError::AiAgentDuplicateToolLabel { step_id, label } => {
                write!(
                    f,
                    "[E110] AI Agent step '{}' has duplicate tool label '{}' (including generated MCP names)",
                    step_id, label
                )
            }
            ValidationError::AiAgentInvalidToolLabel { step_id, label } => {
                write!(
                    f,
                    "[E111] AI Agent step '{}' has invalid tool edge label '{}'. \
                     Labels must contain only alphanumeric characters and underscores.",
                    step_id, label
                )
            }
            ValidationError::AiAgentMissingConnection { step_id } => {
                write!(
                    f,
                    "[E112] AI Agent step '{}' is missing connection_id. \
                     An LLM connection is required for AI Agent steps.",
                    step_id
                )
            }
            ValidationError::AiAgentMultipleMemoryEdges { step_id } => {
                write!(
                    f,
                    "[E113] AI Agent step '{}' has multiple 'memory' edges. \
                     At most one memory provider is allowed.",
                    step_id
                )
            }
            ValidationError::AiAgentMemoryEdgeNotAgent {
                step_id,
                target_step_id,
            } => {
                write!(
                    f,
                    "[E114] AI Agent step '{}' has a 'memory' edge pointing to '{}', \
                     which is not an Agent step. Memory providers must be Agent steps.",
                    step_id, target_step_id
                )
            }
            ValidationError::AiAgentMemoryConfigWithoutEdge { step_id } => {
                write!(
                    f,
                    "[E115] AI Agent step '{}' has memory config but no 'memory' edge. \
                     Add a 'memory' labeled edge to a memory provider Agent step.",
                    step_id
                )
            }
            ValidationError::AiAgentMemoryEdgeWithoutConfig { step_id } => {
                write!(
                    f,
                    "[E116] AI Agent step '{}' has a 'memory' edge but no memory config. \
                     Add a memory configuration with at least a conversation_id.",
                    step_id
                )
            }
            ValidationError::AiAgentMcpEdgeNotAgent {
                step_id,
                target_step_id,
                label,
            } => {
                write!(
                    f,
                    "[E120] AI Agent step '{}' has an '{}' edge pointing to '{}', \
                     which is not an Agent step. MCP toolsets must be Agent steps \
                     (with agent_id = 'mcp').",
                    step_id, label, target_step_id
                )
            }
            ValidationError::AiAgentMcpEdgeWrongAgentId {
                step_id,
                target_step_id,
                label,
                actual_agent_id,
            } => {
                write!(
                    f,
                    "[E121] AI Agent step '{}' has an '{}' edge pointing to Agent step '{}', \
                     which uses agent_id = '{}'. MCP toolsets must target the 'mcp' agent.",
                    step_id, label, target_step_id, actual_agent_id
                )
            }
            ValidationError::AiAgentMcpEdgeEmptySuffix { step_id, label } => {
                write!(
                    f,
                    "[E122] AI Agent step '{}' has an MCP edge with empty toolset suffix \
                     ('{}'). Use a non-empty name like 'mcp.linear' or 'mcp.slack'.",
                    step_id, label
                )
            }
            ValidationError::AiAgentMcpEdgeDuplicateSuffix { step_id, toolset } => {
                write!(
                    f,
                    "[E123] AI Agent step '{}' has multiple MCP edges with the same \
                     toolset suffix '{}'. Each mcp.<toolset> name must be unique \
                     within one AI Agent step.",
                    step_id, toolset
                )
            }
            ValidationError::SuspendingCapabilityNotDurable {
                step_id,
                capability,
                child_workflow_id: None,
            } => write!(
                f,
                "[E028] Step '{}' {} but is not durable. \
                 A suspending step parks its run and replays to it, so it must be \
                 durable: remove durable: false from the step and the workflow.",
                step_id,
                suspending_site(capability)
            ),
            ValidationError::SuspendingCapabilityNotDurable {
                step_id,
                capability,
                child_workflow_id: Some(child),
            } => write!(
                f,
                "[E028] EmbedWorkflow step '{}' is not durable, but workflow '{}' it \
                 embeds {}. The call site of a suspending \
                 step must be durable: remove durable: false from the step and the workflow.",
                step_id,
                child,
                embedded_suspending_site(capability)
            ),
            ValidationError::SuspendingCapabilityMissingTimeout {
                step_id,
                capability,
            } => write!(
                f,
                "[E029] Step '{}' calls suspending capability '{}' without a timeout. \
                 Set timeoutMs (> 0): it is the hard deadline of the step, \
                 parked time included.",
                step_id, capability
            ),
            ValidationError::SuspendingCapabilityUnsupportedContext {
                step_id,
                capability,
                context,
                child_workflow_id,
            } => write!(
                f,
                "[E131] Step '{}'{} {} in an unsupported context ({}): {}",
                step_id,
                embedded_suffix(child_workflow_id.as_deref()),
                suspending_site(capability),
                context,
                operation_rule_description(context)
            ),
            ValidationError::ControlCapabilityUnsupportedContext {
                step_id,
                capability,
                context,
                child_workflow_id,
            } => write!(
                f,
                "[E132] Step '{}'{} calls control capability '{}' in an unsupported \
                 context ({}): {}",
                step_id,
                embedded_suffix(child_workflow_id.as_deref()),
                capability,
                context,
                operation_rule_description(context)
            ),
            ValidationError::InvalidWaitForInstancesConfig {
                step_id,
                field,
                message,
            } => write!(
                f,
                "[E133] WaitForInstances step '{}' has an invalid {}: {}",
                step_id, field, message
            ),
            ValidationError::StateStepWithoutStateSchema { step_id, step_type } => write!(
                f,
                "[E134] {} step '{}' needs the workflow to declare its state: add a stateSchema",
                step_type, step_id
            ),
            ValidationError::UndeclaredStateField {
                step_id,
                field_name,
                declared,
            } => {
                write!(
                    f,
                    "[E135] SetState step '{}' writes field '{}', which stateSchema does not declare",
                    step_id, field_name
                )?;
                if !declared.is_empty() {
                    write!(f, ". Declared fields: {}", declared.join(", "))?;
                }
                Ok(())
            }
            ValidationError::ReservedStepId { step_id } => write!(
                f,
                "[E136] Step id '{}' is reserved: inside onError handlers `steps.{}` is the \
                 error context, so this step's output would be replaced. Rename the step.",
                step_id, step_id
            ),
            ValidationError::ReservedVariableName { scope, name } => write!(
                f,
                "[E137] Variable '{}' in {} is a runtime-owned binding and would shadow \
                 the value the runtime sets. Rename the variable.",
                name, scope
            ),
            ValidationError::UnsupportedGraphShape {
                step_id,
                feature,
                reason,
            } => match step_id {
                Some(step_id) => write!(
                    f,
                    "[E138] Step '{}' uses a graph shape the compiler cannot build ({}): {}",
                    step_id, feature, reason
                ),
                None => write!(
                    f,
                    "[E138] The workflow uses a graph shape the compiler cannot build ({}): {}",
                    feature, reason
                ),
            },
            ValidationError::ConditionedEdgesWithoutDefault { from_step } => write!(
                f,
                "[E139] Step '{}' has conditioned edges but no unconditioned edge to follow \
                 when none of the conditions match. Add one default edge.",
                from_step
            ),
            ValidationError::ConditionalMissingBranch { step_id, branch } => write!(
                f,
                "[E140] Conditional step '{}' has no '{}' edge. A Conditional needs both a \
                 'true' and a 'false' edge.",
                step_id, branch
            ),
            ValidationError::RoutingSwitchMissingDefault { step_id } => write!(
                f,
                "[E141] Routing Switch '{}' has no 'default' edge for values that match no \
                 case. Add an edge labelled 'default'.",
                step_id
            ),
            ValidationError::OnErrorUnsupportedSource { step_id, step_type } => write!(
                f,
                "[E142] {} step '{}' cannot route failures through onError. onError edges \
                 are supported on Agent, AiAgent, EmbedWorkflow, Split, While, \
                 WaitForSignal, WaitForInstances, SetState and GetState steps.",
                step_type, step_id
            ),
            ValidationError::UnknownEdgeLabel {
                from_step,
                step_type,
                label,
                allowed,
            } => write!(
                f,
                "[E143] Edge label '{}' on {} step '{}' is not one it routes on. Use one of: {}.",
                label,
                step_type,
                from_step,
                allowed.join(", ")
            ),
            ValidationError::FanoutBranchConditionedExit {
                from_step,
                branch_step,
            } => write!(
                f,
                "[E144] Parallel branch step '{}' (fanned out from '{}') has a conditioned \
                 exit. Branches of a fan-out must run straight to their merge point; route \
                 conditionally after the merge.",
                branch_step, from_step
            ),
            ValidationError::NonDurableDelay { step_id } => write!(
                f,
                "[E145] Delay step '{}' is not durable. A Delay parks the run instead of \
                 holding a runner, which needs durability: enable durability for the \
                 workflow or step, or remove the delay.",
                step_id
            ),
            ValidationError::MissingStepConfig { step_id, step_type } => write!(
                f,
                "[E146] {} step '{}' has no config. It needs config.value (and, for a \
                 Switch, config.cases).",
                step_type, step_id
            ),
            ValidationError::InvalidMillisecondsValue {
                step_id,
                field,
                value,
            } => write!(
                f,
                "[E147] Step '{}' sets {} to {}, but it must be a non-negative number of \
                 milliseconds (for example 5000, not \"5s\").",
                step_id, field, value
            ),
            ValidationError::InvalidTemplateSyntax {
                step_id,
                template,
                reason,
            } => write!(
                f,
                "[E148] Step '{}' has a template that does not parse: {}. Template: {}",
                step_id, reason, template
            ),
            ValidationError::OnErrorNestingTooDeep {
                step_id,
                max_depth,
                cyclic,
            } => {
                if *cyclic {
                    write!(
                        f,
                        "[E149] The onError handlers of step '{}' lead back to a step already \
                         in the same handler chain.",
                        step_id
                    )
                } else {
                    write!(
                        f,
                        "[E149] The onError handlers of step '{}' nest more than {} levels deep \
                         (handlers whose steps have their own onError handlers). Flatten the \
                         chain.",
                        step_id, max_depth
                    )
                }
            }
            ValidationError::VariableTypeMismatch {
                name,
                declared,
                actual,
            } => write!(
                f,
                "[E150] Variable '{}' is declared as {} but its value is {}.",
                name, declared, actual
            ),
            ValidationError::FieldConditionWithoutTest {
                location,
                field,
                condition,
            } => write!(
                f,
                "[E151] Field '{}' in {} has a {} with neither 'equals' nor 'notEquals'. \
                 Add one, or remove the condition.",
                field, location, condition
            ),
            ValidationError::OnWaitStepIdReused { step_id, places } => write!(
                f,
                "[E152] Step id '{}' is used in {}. An onWait graph runs at its WaitForSignal \
                 step's position, so steps with one id there share their checkpoints: one can \
                 return the other's result or delete its saved work. Rename one of them.",
                step_id,
                join_places(places)
            ),
        }
    }
}

/// `a`, `a and b`, `a, b and c`.
fn join_places(places: &[String]) -> String {
    match places {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// What a suspending site does, for diagnostics: a WaitForInstances step or
/// a call to a suspending capability.
fn suspending_site(capability: &str) -> String {
    if capability == "WaitForInstances" {
        "is a WaitForInstances step".to_string()
    } else {
        format!("calls suspending capability '{capability}'")
    }
}

/// [`suspending_site`] for a workflow reached through an embed.
fn embedded_suspending_site(capability: &str) -> String {
    if capability == "WaitForInstances" {
        "holds a WaitForInstances step".to_string()
    } else {
        format!("calls suspending capability '{capability}'")
    }
}

/// ` (embedding workflow 'x')` for a diagnostic reported at an embed site.
fn embedded_suffix(child_workflow_id: Option<&str>) -> String {
    child_workflow_id
        .map(|child| format!(" (embedding workflow '{child}')"))
        .unwrap_or_default()
}

/// Description of the operation-scoped context rule with `key`.
fn operation_rule_description(key: &str) -> &'static str {
    runtara_dsl::step_context_rules::STEP_CONTEXT_RULES
        .iter()
        .find(|rule| rule.key == key)
        .map_or("not supported in v1", |rule| rule.description)
}

impl std::error::Error for ValidationError {}

// ============================================================================
// Validation Warnings
// ============================================================================

/// Warnings that indicate potential issues but don't prevent compilation.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[allow(missing_docs)] // Fields are self-documenting from variant docs
pub enum ValidationWarning {
    /// A warning of the Lisp checker, with its source position.
    Lisp(LispIssue),
    /// Unknown input field in agent step.
    UnknownInputField {
        step_id: String,
        agent_id: String,
        capability_id: String,
        field_name: String,
        available_fields: Vec<String>,
    },
    /// High retry count may cause long execution times.
    HighRetryCount {
        step_id: String,
        max_retries: u32,
        recommended_max: u32,
    },
    /// Long retry delay may cause long execution times.
    LongRetryDelay {
        step_id: String,
        retry_delay_ms: u64,
        recommended_max_ms: u64,
    },
    /// High parallelism may cause resource issues.
    /// A Split step sets `parallelism` to a value that promises concurrency.
    /// Split iterations execute strictly sequentially in the WASM runtime —
    /// the field is accepted and ignored.
    SplitParallelismIgnored { step_id: String, parallelism: u32 },
    /// High max iterations may indicate infinite loop risk.
    HighMaxIterations {
        step_id: String,
        max_iterations: u32,
        recommended_max: u32,
    },
    /// Long timeout configured.
    LongTimeout {
        step_id: String,
        timeout_ms: u64,
        recommended_max_ms: u64,
    },
    /// Step references its own outputs (potential issue except in loops).
    SelfReference {
        step_id: String,
        reference_path: String,
    },
    /// A non-Finish step has no outgoing edges (terminal step without explicit Finish).
    DanglingStep { step_id: String, step_type: String },
    /// A step has both a normal-flow edge and an `onError` edge to the SAME
    /// target. The pair is redundant (the step continues to the target whether
    /// it succeeds or fails) — almost always an authoring artifact from adding
    /// the same target twice during graph editing.
    DuplicateEdgeToTarget {
        from_step: String,
        to_step: String,
        labels: Vec<String>,
    },
    /// An AiAgent tool edge targets a WaitForSignal step that has an `onWait`
    /// subgraph. The tool lowering emits the durable wait and feeds the signal
    /// payload back to the model, but never runs `onWait` (parity with the
    /// generated path) — the subgraph is dead code in this position.
    OnWaitIgnoredForAiAgentTool {
        step_id: String,
        tool_label: String,
        wait_step_id: String,
    },
    /// A reference is valid through a known prefix, but the remaining suffix is
    /// inside an open/dynamic object where static validation cannot prove fields.
    PartiallyUnverifiedReference {
        step_id: String,
        reference: String,
        known_prefix: String,
        unverified_suffix: String,
    },
    /// A Minijinja template contains an obvious static reference that could not
    /// be validated. This is a warning because undefined template values render
    /// at runtime under Minijinja's current behavior.
    TemplateReferenceIssue {
        step_id: String,
        reference: String,
        reason: String,
    },
    /// A reference reads the onError error context through a deprecated
    /// spelling: the bare `__error.*` / `error.*` roots older docs advertised,
    /// or the `steps.error.*` alias. All resolve for back-compat; the canonical
    /// path is `steps.__error.*`, and DSL 4.0 removes the others.
    BareErrorReference {
        step_id: String,
        reference_path: String,
        suggested_path: String,
    },
    /// A `data.*` reference inside a Split/While subgraph cannot be checked
    /// because no schema is declared for `data` in that scope. Declaring
    /// `inputSchema` on the enclosing Split step (or on the workflow, for a
    /// top-level While) makes the reference checkable — otherwise a typo
    /// silently resolves to null at runtime.
    UnverifiedDataReference { step_id: String, reference: String },
    /// A control `start` inside a Split or While uses a literal `runLabel`.
    /// Run labels are unique per parent, so the second iteration fails with
    /// `label-conflict`.
    ConstantRunLabelInLoop {
        step_id: String,
        loop_step_id: String,
    },
    /// An operation-scoped step sits in a parallel Split body or branch group,
    /// which therefore runs serialized.
    SerializedOperationScopedStep {
        /// The operation-scoped step, or the EmbedWorkflow call site holding one.
        step_id: String,
        /// Rule key: `parallel-split` or `parallel-branch-group`.
        context: String,
        /// The Split, or the step whose edges fan out.
        owner_step_id: String,
    },
    /// An operation-scoped step sits in a region an enclosing Split or
    /// EmbedWorkflow retries: a retry replays the operation's first outcome.
    OperationScopedStepUnderEnclosingRetry {
        /// The operation-scoped step, or the EmbedWorkflow call site holding one.
        step_id: String,
        /// The retrying Split or EmbedWorkflow.
        retry_step_id: String,
        child_workflow_id: Option<String>,
    },
    /// A control `start` whose `workflowId` is not a literal.
    DynamicControlStartTarget { step_id: String },
    /// A suspending step's timeout is at most the deadline margin, so it times
    /// out instead of parking.
    WaitTimeoutBelowDeadlineMargin {
        step_id: String,
        timeout_ms: u64,
        margin_ms: u64,
    },
    /// A `stateSchema` field sets `required`, `default` or `visibleWhen`.
    /// State starts empty and is written by steps, so these settings have
    /// no effect.
    IneffectiveStateSchemaSetting {
        field_name: String,
        /// The ineffective settings, in DSL spelling.
        settings: Vec<String>,
    },
    /// A SetState or GetState step in a non-durable workflow, whose state is
    /// local to the run and not published.
    NonDurableStateIsLocal { step_id: String, step_type: String },
    /// An EmbedWorkflow step embeds a child with state steps, whose state is
    /// local to the embedded run and not published.
    EmbeddedChildStateIsLocal {
        step_id: String,
        child_workflow_id: String,
    },
    /// A nested graph (Split/While body, onWait) sets a workflow-wide
    /// setting that only the workflow's own graph honours, such as
    /// `rateLimitBudgetMs`; the nested value has no effect.
    NestedGraphSettingIgnored { scope: String, setting: String },
    /// A reference reads a field the onError error context never carries
    /// (`steps.__error.mesage`); it resolves to null.
    UnknownErrorContextField {
        step_id: String,
        reference_path: String,
        field: String,
    },
    /// A key of the definition that no DSL field matches, such as
    /// `inputSchema.name.requird`; deserialization drops it.
    IgnoredField { path: String },
    /// A Split sets both `sequential: true` and `parallelism`; sequential
    /// wins and the window is ignored.
    SplitSequentialOverridesParallelism { step_id: String, parallelism: u32 },
    /// `WaitForSignal.pollIntervalMs` is deprecated: a waiting run resumes
    /// when the signal arrives, so the interval is never used.
    PollIntervalIgnored { step_id: String },
    /// A `visibleWhen` / `requiredWhen` whose `equals` and `notEquals` are
    /// the same value, so it can never hold.
    FieldConditionNeverMatches {
        location: String,
        field: String,
        condition: String,
    },
    /// An immediate value outside an Agent mapping holds a reference
    /// envelope. Only Agent inputs resolve references nested in immediates
    /// (that is how a condition inside one reads workflow data); here it is
    /// passed on literally.
    ImmediateReferenceNotResolved { step_id: String, field: String },
    /// `timeoutMs: 0` means different things by step type: no deadline for a
    /// Split or While, a deadline already passed for an Agent or
    /// EmbedWorkflow (the step fails before it runs).
    ZeroTimeout {
        step_id: String,
        step_type: String,
        fails: bool,
    },
    /// A routing Switch case without a `route`: when it matches, the switch
    /// outputs that case's `output` and takes the `default` edge.
    SwitchCaseWithoutRoute {
        step_id: String,
        case_indices: Vec<usize>,
    },
    /// A deprecated spelling that still reads as its canonical form until
    /// DSL 4.0: a millisecond field without its `Ms` suffix, the `json` type
    /// hint, GroupBy's `total_groups`.
    DeprecatedSpelling {
        path: String,
        found: String,
        canonical: String,
    },
    /// An AiAgent tool step that maps inputs: they are fixed arguments,
    /// merged over the model's, and the model is not asked for them.
    AiAgentToolFixedArguments {
        step_id: String,
        fields: Vec<String>,
    },
}

impl ValidationWarning {
    /// Stable machine-readable code — the `[WXXX]` prefix of the
    /// [`Display`](std::fmt::Display) message.
    pub fn code(&self) -> &str {
        match self {
            Self::Lisp(issue) => &issue.code,
            Self::UnknownInputField { .. } => "W020",
            Self::HighRetryCount { .. } => "W030",
            Self::LongRetryDelay { .. } => "W031",
            Self::SplitParallelismIgnored { .. } => "W073",
            Self::HighMaxIterations { .. } => "W033",
            Self::LongTimeout { .. } => "W034",
            Self::SelfReference { .. } => "W050",
            Self::DanglingStep { .. } => "W003",
            Self::DuplicateEdgeToTarget { .. } => "W040",
            Self::OnWaitIgnoredForAiAgentTool { .. } => "W072",
            Self::PartiallyUnverifiedReference { .. } => "W051",
            Self::TemplateReferenceIssue { .. } => "W052",
            Self::BareErrorReference { .. } => "W053",
            Self::UnverifiedDataReference { .. } => "W080",
            Self::ConstantRunLabelInLoop { .. } => "W074",
            Self::SerializedOperationScopedStep { .. } => "W075",
            Self::OperationScopedStepUnderEnclosingRetry { .. } => "W076",
            Self::DynamicControlStartTarget { .. } => "W077",
            Self::WaitTimeoutBelowDeadlineMargin { .. } => "W078",
            Self::IneffectiveStateSchemaSetting { .. } => "W081",
            Self::NonDurableStateIsLocal { .. } => "W082",
            Self::EmbeddedChildStateIsLocal { .. } => "W083",
            Self::NestedGraphSettingIgnored { .. } => "W084",
            Self::UnknownErrorContextField { .. } => "W085",
            Self::IgnoredField { .. } => "W086",
            Self::SplitSequentialOverridesParallelism { .. } => "W087",
            Self::PollIntervalIgnored { .. } => "W088",
            Self::FieldConditionNeverMatches { .. } => "W089",
            Self::ImmediateReferenceNotResolved { .. } => "W090",
            Self::ZeroTimeout { .. } => "W091",
            Self::SwitchCaseWithoutRoute { .. } => "W092",
            Self::DeprecatedSpelling { .. } => "W093",
            Self::AiAgentToolFixedArguments { .. } => "W094",
        }
    }
}

impl std::fmt::Display for ValidationWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ValidationWarning::Lisp(issue) => issue.fmt(f),
            ValidationWarning::UnknownInputField {
                step_id,
                agent_id,
                capability_id,
                field_name,
                available_fields,
            } => {
                let suggestion = find_similar_name(field_name, available_fields);
                let suggestion_text = suggestion
                    .map(|s| format!(". Did you mean '{}'?", s))
                    .unwrap_or_default();
                write!(
                    f,
                    "[W020] Step '{}': input '{}' is not a known field for '{}:{}'{}\n       Available fields: {}",
                    step_id,
                    field_name,
                    agent_id,
                    capability_id,
                    suggestion_text,
                    if available_fields.is_empty() {
                        "(none)".to_string()
                    } else {
                        available_fields.join(", ")
                    }
                )
            }
            ValidationWarning::HighRetryCount {
                step_id,
                max_retries,
                recommended_max,
            } => {
                write!(
                    f,
                    "[W030] Step '{}' has max_retries={}. Consider reducing to {} or less to avoid long execution times.",
                    step_id, max_retries, recommended_max
                )
            }
            ValidationWarning::LongRetryDelay {
                step_id,
                retry_delay_ms,
                recommended_max_ms,
            } => {
                write!(
                    f,
                    "[W031] Step '{}' has retry_delay={}ms ({}). Consider reducing to {}ms or less.",
                    step_id,
                    retry_delay_ms,
                    format_duration(*retry_delay_ms),
                    recommended_max_ms
                )
            }
            ValidationWarning::SplitParallelismIgnored {
                step_id,
                parallelism,
            } => {
                write!(
                    f,
                    "[W073] Split step '{}' sets parallelism={} — a concurrent window requires a single-Agent body whose maxRetries is 0 (unset defaults to 3, which forces sequential execution), with no breakpoint, not a workflow-agent child that runs in this run (a workflow-agent whose published version parks runs as a child run of its own, and at most 15 of those start at once) and no operation-scoped (suspending or control) step, on a Split with no retries; enclosing and Split timeouts retain the concurrent window, while other shapes run sequentially.",
                    step_id, parallelism
                )
            }
            ValidationWarning::HighMaxIterations {
                step_id,
                max_iterations,
                recommended_max,
            } => {
                write!(
                    f,
                    "[W033] While step '{}' has max_iterations={}. This may indicate an infinite loop risk. Consider {} or less.",
                    step_id, max_iterations, recommended_max
                )
            }
            ValidationWarning::LongTimeout {
                step_id,
                timeout_ms,
                recommended_max_ms,
            } => {
                write!(
                    f,
                    "[W034] Step '{}' has timeoutMs={} ({}). Consider {} or less, or breaking into smaller steps.",
                    step_id,
                    timeout_ms,
                    format_duration(*timeout_ms),
                    format_duration(*recommended_max_ms)
                )
            }
            ValidationWarning::SelfReference {
                step_id,
                reference_path,
            } => {
                write!(
                    f,
                    "[W050] Step '{}' references its own outputs via '{}'. This may cause issues unless in a loop.",
                    step_id, reference_path
                )
            }
            ValidationWarning::DanglingStep { step_id, step_type } => {
                write!(
                    f,
                    "[W003] Step '{}' ({}) has no outgoing edges but is not a Finish step. The workflow will terminate here without explicit output.",
                    step_id, step_type
                )
            }
            ValidationWarning::DuplicateEdgeToTarget {
                from_step,
                to_step,
                labels,
            } => {
                write!(
                    f,
                    "[W040] Step '{}' has two edges to '{}' differing only in label ({}). The duplicate is redundant — keep one and remove the other.",
                    from_step,
                    to_step,
                    labels.join(", ")
                )
            }
            ValidationWarning::OnWaitIgnoredForAiAgentTool {
                step_id,
                tool_label,
                wait_step_id,
            } => {
                write!(
                    f,
                    "[W072] Step '{}': tool '{}' targets WaitForSignal '{}' whose onWait subgraph is ignored for AiAgent tool waits — it will never run. Move that logic before the AiAgent step or into a tool the model can call.",
                    step_id, tool_label, wait_step_id
                )
            }
            ValidationWarning::PartiallyUnverifiedReference {
                step_id,
                reference,
                known_prefix,
                unverified_suffix,
            } => {
                write!(
                    f,
                    "[W051] Step '{}' references '{}'. The path is valid through '{}', but '{}' is inside a dynamic object and cannot be validated statically.",
                    step_id, reference, known_prefix, unverified_suffix
                )
            }
            ValidationWarning::TemplateReferenceIssue {
                step_id,
                reference,
                reason,
            } => {
                write!(
                    f,
                    "[W052] Step '{}' template references '{}': {}. A missing value renders empty, but reading a field of a missing value fails the run.",
                    step_id, reference, reason
                )
            }
            ValidationWarning::BareErrorReference {
                step_id,
                reference_path,
                suggested_path,
            } => {
                write!(
                    f,
                    "[W053] Step '{}' references the onError error context via '{}', a deprecated spelling that still resolves. Use the canonical '{}' instead; DSL 4.0 removes the other spellings.",
                    step_id, reference_path, suggested_path
                )
            }
            ValidationWarning::UnverifiedDataReference { step_id, reference } => {
                write!(
                    f,
                    "[W080] Step '{}': reference '{}' cannot be checked — no schema is declared for `data` in this scope. Declare inputSchema on the enclosing Split step (or the workflow) to catch typos; an unknown field silently resolves to null at runtime.",
                    step_id, reference
                )
            }
            ValidationWarning::ConstantRunLabelInLoop {
                step_id,
                loop_step_id,
            } => write!(
                f,
                "[W074] Step '{}' starts a child with a literal runLabel inside loop '{}'. Run labels are unique per parent, so the second iteration fails with label-conflict; build the label from the iteration (for example with a template).",
                step_id, loop_step_id
            ),
            ValidationWarning::SerializedOperationScopedStep {
                step_id,
                context,
                owner_step_id,
            } => write!(
                f,
                "[W075] Step '{}' is operation-scoped (suspending or control), so {} '{}' runs it serialized, never concurrently: {}",
                step_id,
                if context == "parallel-split" {
                    "parallel Split"
                } else {
                    "the branch group fanning out of"
                },
                owner_step_id,
                operation_rule_description(context)
            ),
            ValidationWarning::OperationScopedStepUnderEnclosingRetry {
                step_id,
                retry_step_id,
                child_workflow_id,
            } => write!(
                f,
                "[W076] Step '{}'{} is operation-scoped (suspending or control) and '{}' retries the region around it: a retry replays the operation's first outcome instead of repeating it. Set maxRetries: 0 on '{}' or retry the step itself.",
                step_id,
                embedded_suffix(child_workflow_id.as_deref()),
                retry_step_id,
                retry_step_id
            ),
            ValidationWarning::DynamicControlStartTarget { step_id } => write!(
                f,
                "[W077] Step '{}' starts a workflow whose workflowId is not a literal; the target is only checked when the step runs (not-found or not-runnable then).",
                step_id
            ),
            ValidationWarning::WaitTimeoutBelowDeadlineMargin {
                step_id,
                timeout_ms,
                margin_ms,
            } => write!(
                f,
                "[W078] Step '{}' calls a suspending capability with timeoutMs={}, at most the {}ms deadline margin: it times out instead of parking. Raise timeoutMs.",
                step_id, timeout_ms, margin_ms
            ),
            ValidationWarning::IneffectiveStateSchemaSetting {
                field_name,
                settings,
            } => write!(
                f,
                "[W081] State schema field '{}' sets {}, which has no effect: state starts empty and is written by steps. Remove the setting.",
                field_name,
                settings.join(", ")
            ),
            ValidationWarning::NonDurableStateIsLocal { step_id, step_type } => write!(
                f,
                "[W082] {} step '{}' keeps local state: a non-durable workflow does not publish its state to readers. Make the workflow durable to publish it.",
                step_type, step_id
            ),
            ValidationWarning::EmbeddedChildStateIsLocal {
                step_id,
                child_workflow_id,
            } => write!(
                f,
                "[W083] EmbedWorkflow step '{}' embeds '{}', whose SetState and GetState steps keep state local to the embedded run: only the outer run publishes state.",
                step_id, child_workflow_id
            ),
            ValidationWarning::NestedGraphSettingIgnored { scope, setting } => write!(
                f,
                "[W084] {} sets {}, which has no effect there: it applies to the whole workflow. Set it on the workflow instead.",
                scope, setting
            ),
            ValidationWarning::UnknownErrorContextField {
                step_id,
                reference_path,
                field,
            } => write!(
                f,
                "[W085] Step '{}' references '{}', but the error context has no '{}' field, so it resolves to null. Known fields: {}.",
                step_id,
                reference_path,
                field,
                ERROR_CONTEXT_FIELDS.join(", ")
            ),
            ValidationWarning::IgnoredField { path } => match path.as_str() {
                "trackEvents" | "memoryTier" => write!(
                    f,
                    "[W086] '{}' is not an executionGraph field and is ignored here. Set it on \
                     the workflow, beside executionGraph.",
                    path
                ),
                _ => write!(
                    f,
                    "[W086] '{}' is not a workflow field and is ignored. Check the spelling.",
                    path
                ),
            },
            ValidationWarning::SplitSequentialOverridesParallelism {
                step_id,
                parallelism,
            } => write!(
                f,
                "[W087] Split step '{}' sets sequential: true and parallelism {}. Iterations run \
                 one at a time; remove one of the two.",
                step_id, parallelism
            ),
            ValidationWarning::FieldConditionNeverMatches {
                location,
                field,
                condition,
            } => write!(
                f,
                "[W089] Field '{}' in {} has a {} whose equals and notEquals are the same \
                 value, so it can never hold.",
                field, location, condition
            ),
            ValidationWarning::ImmediateReferenceNotResolved { step_id, field } => write!(
                f,
                "[W090] Step '{}' field '{}' is an immediate value containing a reference \
                 envelope. Only Agent inputs resolve references nested in immediates; here \
                 it is passed on as literal JSON. Use a reference or composite mapping to \
                 read workflow data.",
                step_id, field
            ),
            ValidationWarning::ZeroTimeout {
                step_id,
                step_type,
                fails,
            } => {
                if *fails {
                    write!(
                        f,
                        "[W091] {} step '{}' sets timeoutMs 0, which is a deadline already \
                         passed: the step fails before it runs. Omit timeoutMs for no deadline.",
                        step_type, step_id
                    )
                } else {
                    write!(
                        f,
                        "[W091] {} step '{}' sets timeoutMs 0, which means no timeout here \
                         (unlike an Agent, where 0 fails the step). Omit it instead.",
                        step_type, step_id
                    )
                }
            }
            ValidationWarning::SwitchCaseWithoutRoute {
                step_id,
                case_indices,
            } => write!(
                f,
                "[W092] Routing Switch step '{}' has case(s) {} without a route. A matching \
                 case without a route outputs its own output and takes the default edge. \
                 Give it a route, or set route \"default\" to say so.",
                step_id,
                case_indices
                    .iter()
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            ValidationWarning::DeprecatedSpelling {
                path,
                found,
                canonical,
            } => write!(
                f,
                "[W093] '{}' uses the deprecated spelling '{}'. Use '{}' instead; both are \
                 read until DSL 4.0, which removes '{}'.",
                path, found, canonical, found
            ),
            ValidationWarning::AiAgentToolFixedArguments { step_id, fields } => write!(
                f,
                "[W094] Step '{}' is an AI Agent tool, and its input mapping fixes {}: the model \
                 is not asked for {} and cannot change {}. A tool's required inputs need no \
                 mapping; remove one written only to pass validation.",
                step_id,
                fields
                    .iter()
                    .map(|field| format!("'{field}'"))
                    .collect::<Vec<_>>()
                    .join(", "),
                if fields.len() == 1 { "it" } else { "them" },
                if fields.len() == 1 { "it" } else { "them" },
            ),
            ValidationWarning::PollIntervalIgnored { step_id } => write!(
                f,
                "[W088] WaitForSignal step '{}' sets pollIntervalMs, which is deprecated and has \
                 no effect: a waiting run resumes as soon as the signal arrives. Remove it.",
                step_id
            ),
        }
    }
}

// ============================================================================
// Main Validation Function
// ============================================================================

/// Validate a workflow for security and correctness.
///
/// Returns a `ValidationResult` containing errors and warnings.
/// Compilation should fail if there are any errors.
///
/// `catalog` is the runtime-loaded agent metadata snapshot — every agent +
/// capability + input/output type the validator can resolve against. On the
/// server it comes from `ComponentDispatcherService::catalog()`; the browser
/// WASM builds it from a JSON payload pushed by the host page.
pub fn validate_workflow(
    graph: &ExecutionGraph,
    catalog: &runtara_dsl::agent_meta::AgentCatalog,
) -> ValidationResult {
    let mut result = ValidationResult::default();

    // Validate every declaration before graph analysis, including onWait graphs
    // and nested graphs beneath an invalid or missing parent entry point.
    result.errors.extend(
        crate::graph_identity::identity_mismatches(graph, "")
            .into_iter()
            .map(|error| ValidationError::StepIdMismatch {
                graph_path: error.graph_path,
                step_key: error.step_key,
                step_id: error.step_id,
            }),
    );

    // Phase 0.5: names that collide with runtime-owned identifiers (E136, E137)
    validate_reserved_names(graph, &mut result);

    // Phase 0.6: step ids an onWait graph shares with the graph around it (E152)
    validate_step_ids_per_position(graph, &mut result);

    // Phase 1: Graph structure validation
    validate_graph_structure(graph, &mut result);

    // Phase 1.1: executionPlan edge endpoints must exist in steps (E014).
    // A dangling edge otherwise only fails at compile, as a confusing cascade.
    validate_edge_endpoints(graph, &mut result);

    // Phase 1.2: redundant normal+onError edges to the same target (W040).
    validate_duplicate_target_edges(graph, &mut result);

    // Phase 1.5: Finish output shape validation
    validate_finish_outputs(graph, &mut result);

    // Phase 2: Reference validation
    validate_references(graph, &mut result);

    // Phase 2.5: Execution order validation
    validate_execution_order(graph, &mut result);

    // Phase 2.6: Static Minijinja template reference validation
    validate_template_static_references(graph, &mut result);

    // Phase 3: Agent/capability validation
    validate_agents(graph, catalog, &mut result);

    // Phase 3.1: Where operation-scoped (suspending or control) steps may
    // appear (E028, E029, E131, E132, W074-W078)
    operation_scoped::validate_suspending_steps(graph, catalog, &mut result);

    // Phase 4: Configuration warnings
    validate_configuration(graph, &mut result);

    // Phase 4.1: stateSchema settings that have no effect for state (W081)
    state_schema::validate_state_schema(graph, &mut result);

    // Phase 4.2: SetState/GetState against stateSchema (E134, E135, W082)
    state_schema::validate_state_steps(graph, &mut result);

    // Phase 5: Child workflow validation
    validate_child_workflows(graph, &mut result);

    // Phase 7.5: Reference validation (data.* and variables.* definitions)
    validate_data_and_variable_references(graph, &mut result);

    // Phase 8: Step name validation
    validate_step_names(graph, &mut result);

    // Phase 10: Edge condition validation (unique priorities, at most one default)
    validate_edge_conditions(graph, &mut result);

    // Phase 10.5: Reject query-only condition operators in workflow conditions (E027)
    validate_condition_operators(graph, &mut result);

    // Phase 11: AI Agent validation
    validate_ai_agent_steps(graph, &mut result);

    result
}

/// Legacy function for backward compatibility.
/// Returns only errors (no warnings) as a Vec.
pub fn validate_workflow_errors(
    graph: &ExecutionGraph,
    catalog: &runtara_dsl::agent_meta::AgentCatalog,
) -> Vec<ValidationError> {
    validate_workflow(graph, catalog).errors
}

/// Validate a workflow with access to child workflow definitions.
///
/// This extended validation function can check EmbedWorkflow input mappings
/// against child workflow inputSchemas.
pub fn validate_workflow_with_children(
    graph: &ExecutionGraph,
    catalog: &runtara_dsl::agent_meta::AgentCatalog,
    child_workflows: &HashMap<String, ExecutionGraph>,
) -> ValidationResult {
    let mut result = validate_workflow(graph, catalog);

    // Check for circular dependencies first
    validate_circular_dependencies(graph, child_workflows, &mut result);

    // Then validate inputs (skip if cycles detected)
    if !result
        .errors
        .iter()
        .any(|e| matches!(e, ValidationError::CircularDependency { .. }))
    {
        validate_embed_workflow_inputs(graph, child_workflows, &mut result);
        validate_embed_workflow_outputs(graph, child_workflows, &mut result);
    }

    result
}

// ============================================================================
// Closure (recursive) Validation
// ============================================================================

/// One resolved child workflow in a validation closure.
///
/// Built by whoever resolves `EmbedWorkflow` references — the server loads
/// children from the database, `runtara-compile` from `--child` files.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ClosureChildGraph {
    /// The child's workflow id (as referenced by `childWorkflowId`).
    pub workflow_id: String,
    /// The resolved version of the provided graph.
    pub version: i32,
    /// The child's execution graph.
    pub execution_graph: ExecutionGraph,
}

/// One resolved Lisp child workflow in a validation closure.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LispClosureChild {
    /// The child's workflow id.
    pub workflow_id: String,
    /// The resolved version of the child workflow.
    pub version: i32,
    /// The child workflow's Lisp source.
    pub lisp_source: String,
}

/// Lisp workflow closure payload carried by [`ClosureValidationRequest`].
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LispClosureValidationInput {
    /// The root workflow's Lisp source.
    pub root_source: String,
    /// Every (grand)child Lisp workflow the closure embeds.
    #[serde(default)]
    pub children: Vec<LispClosureChild>,
}

/// A closure to validate elsewhere (a sandboxed validator), as
/// [`validate_workflow_closure`] or [`validate_lisp_workflow_closure`] takes it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ClosureValidationRequest {
    /// The root workflow's id.
    pub root_workflow_id: String,
    /// The root graph (unused when `lisp` is set).
    #[serde(default)]
    pub root: ExecutionGraph,
    /// The agent catalog the closure is validated against.
    pub catalog: runtara_dsl::agent_meta::AgentCatalog,
    /// Every (grand)child graph the closure embeds (unused when `lisp` is set).
    #[serde(default)]
    pub children: Vec<ClosureChildGraph>,
    /// Native Lisp DSL 4.0 closure payload; when present, `validate_closure_request`
    /// validates the Lisp closure directly with zero DSL 3.9 `ExecutionGraph` involvement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lisp: Option<LispClosureValidationInput>,
}

/// Dispatch a [`ClosureValidationRequest`] to either Lisp closure validation or
/// legacy JSON graph closure validation.
pub fn validate_closure_request(request: &ClosureValidationRequest) -> ClosureValidationReport {
    if let Some(lisp) = &request.lisp {
        validate_lisp_workflow_closure(
            &request.root_workflow_id,
            &lisp.root_source,
            &request.catalog,
            &lisp.children,
        )
    } else {
        validate_workflow_closure(
            &request.root_workflow_id,
            &request.root,
            &request.catalog,
            &request.children,
        )
    }
}

/// Validate a Lisp DSL 4.0 workflow and its static embedded child closure
/// (syntax, static Lisp diagnostics L001–L035 against `catalog`, missing child
/// references, and cross-workflow dependency cycles).
pub fn validate_lisp_workflow_closure(
    root_workflow_id: &str,
    root_source: &str,
    catalog: &runtara_dsl::agent_meta::AgentCatalog,
    children: &[LispClosureChild],
) -> ClosureValidationReport {
    use runtara_dsl::lisp::{
        DiagnosticSeverity, parse_workflow, validate_workflow as validate_lisp,
    };

    let mut report = ClosureValidationReport::default();

    let push_lisp_diags = |target: &mut ValidationResult,
                           source: &str,
                           wf: Option<&runtara_dsl::lisp::LispWorkflow>,
                           diags: Vec<runtara_dsl::lisp::Diagnostic>| {
        let nodes = match wf {
            Some(wf) if !diags.is_empty() => {
                runtara_dsl::lisp::project_flow_graph_with_options(
                    wf,
                    Some(source),
                    None,
                    &runtara_dsl::lisp::FlowProjectionOptions::default(),
                )
                .nodes
            }
            _ => Vec::new(),
        };
        for d in diags {
            let issue = LispIssue::from_diagnostic(source, &d, &nodes);
            match d.severity {
                DiagnosticSeverity::Error => target.errors.push(ValidationError::Lisp(issue)),
                DiagnosticSeverity::Warning => target.warnings.push(ValidationWarning::Lisp(issue)),
            }
        }
    };

    let root_wf = match parse_workflow(root_source) {
        Ok(wf) => wf,
        Err(diag) => {
            push_lisp_diags(&mut report.root, root_source, None, vec![diag]);
            return report;
        }
    };
    push_lisp_diags(
        &mut report.root,
        root_source,
        Some(&root_wf),
        validate_lisp(&root_wf, Some(catalog)),
    );

    // Index and parse each unique `(workflow_id, version)` child.
    let mut parsed_children: HashMap<String, (i32, runtara_dsl::lisp::LispWorkflow)> =
        HashMap::new();
    let mut seen_versions: HashSet<(String, i32)> = HashSet::new();
    for child in children {
        if !seen_versions.insert((child.workflow_id.clone(), child.version)) {
            continue;
        }
        let mut child_res = ValidationResult::default();
        match parse_workflow(&child.lisp_source) {
            Ok(cwf) => {
                push_lisp_diags(
                    &mut child_res,
                    &child.lisp_source,
                    Some(&cwf),
                    validate_lisp(&cwf, Some(catalog)),
                );
                parsed_children.insert(child.workflow_id.clone(), (child.version, cwf));
            }
            Err(diag) => {
                push_lisp_diags(&mut child_res, &child.lisp_source, None, vec![diag]);
            }
        }
        report.children.push(ChildValidationReport {
            workflow_id: child.workflow_id.clone(),
            version: child.version,
            result: child_res,
        });
    }

    // Check missing child references and cross-workflow dependency cycles.
    let mut dep_graph = crate::dependency_analysis::DependencyGraph::new();
    let root_ref = crate::dependency_analysis::WorkflowReference {
        workflow_id: root_workflow_id.to_string(),
        version: 0,
    };
    for embed in root_wf.collect_embed_steps() {
        if let Some((ver, _)) = parsed_children.get(&embed.child_workflow_id) {
            dep_graph.add_edge(
                root_ref.clone(),
                crate::dependency_analysis::WorkflowReference {
                    workflow_id: embed.child_workflow_id.clone(),
                    version: *ver,
                },
            );
        } else {
            report
                .root
                .errors
                .push(ValidationError::UnsupportedGraphShape {
                    step_id: Some(embed.step_id),
                    feature: "E124".to_string(),
                    reason: format!(
                        "embedded child workflow '{}' was not found",
                        embed.child_workflow_id
                    ),
                });
        }
    }
    for (cid, (ver, cwf)) in &parsed_children {
        let cref = crate::dependency_analysis::WorkflowReference {
            workflow_id: cid.clone(),
            version: *ver,
        };
        for embed in cwf.collect_embed_steps() {
            if let Some((gc_ver, _)) = parsed_children.get(&embed.child_workflow_id) {
                dep_graph.add_edge(
                    cref.clone(),
                    crate::dependency_analysis::WorkflowReference {
                        workflow_id: embed.child_workflow_id.clone(),
                        version: *gc_ver,
                    },
                );
            } else if let Some(entry) = report
                .children
                .iter_mut()
                .find(|c| c.workflow_id == *cid && c.version == *ver)
            {
                entry
                    .result
                    .errors
                    .push(ValidationError::UnsupportedGraphShape {
                        step_id: Some(embed.step_id),
                        feature: "E124".to_string(),
                        reason: format!(
                            "embedded child workflow '{}' was not found",
                            embed.child_workflow_id
                        ),
                    });
            }
        }
    }
    if let Err(cycle) = dep_graph.detect_cycles(&root_ref) {
        report
            .root
            .errors
            .push(ValidationError::UnsupportedGraphShape {
                step_id: None,
                feature: "E090".to_string(),
                reason: crate::dependency_analysis::DependencyGraph::format_cycle_error(&cycle),
            });
    }

    report
}

/// Validation results for one child workflow in a closure.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ChildValidationReport {
    /// The child's workflow id.
    pub workflow_id: String,
    /// The validated version.
    pub version: i32,
    /// The child's own validation result, including its embed-input checks
    /// against *its* children.
    pub result: ValidationResult,
}

/// Attributed validation results for a workflow and its full static
/// child-workflow closure: the root graph plus every (grand)child, each
/// fully validated, with errors attributed to the graph they occur in.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ClosureValidationReport {
    /// Results for the root graph (including root-level embed-input
    /// coverage, missing-child references, and cross-workflow cycles).
    pub root: ValidationResult,
    /// Results per unique `(workflow_id, version)` child in the closure.
    pub children: Vec<ChildValidationReport>,
}

impl ClosureValidationReport {
    /// True when no graph in the closure has errors (warnings are allowed).
    pub fn is_ok(&self) -> bool {
        self.root.is_ok() && self.children.iter().all(|c| c.result.is_ok())
    }

    /// Total error count across the closure.
    pub fn error_count(&self) -> usize {
        self.root.errors.len()
            + self
                .children
                .iter()
                .map(|c| c.result.errors.len())
                .sum::<usize>()
    }

    /// Every error in the closure with its origin; `None` means the root
    /// graph, `Some((workflow_id, version))` a child.
    pub fn errors(&self) -> impl Iterator<Item = (Option<(&str, i32)>, &ValidationError)> {
        self.root
            .errors
            .iter()
            .map(|e| (None, e))
            .chain(self.children.iter().flat_map(|c| {
                c.result
                    .errors
                    .iter()
                    .map(move |e| (Some((c.workflow_id.as_str(), c.version)), e))
            }))
    }

    /// Every error in the closure with its origin and the graph within that
    /// workflow it was found in (see [`ValidationResult::error_graph_path`]).
    pub fn errors_with_graph_paths(
        &self,
    ) -> impl Iterator<Item = (Option<(&str, i32)>, &[String], &ValidationError)> {
        let root = self
            .root
            .errors
            .iter()
            .enumerate()
            .map(|(index, e)| (None, self.root.error_graph_path(index), e));
        root.chain(self.children.iter().flat_map(|c| {
            c.result.errors.iter().enumerate().map(move |(index, e)| {
                (
                    Some((c.workflow_id.as_str(), c.version)),
                    c.result.error_graph_path(index),
                    e,
                )
            })
        }))
    }

    /// Every warning in the closure with its origin; `None` means the root
    /// graph, `Some((workflow_id, version))` a child.
    pub fn warnings(&self) -> impl Iterator<Item = (Option<(&str, i32)>, &ValidationWarning)> {
        self.root
            .warnings
            .iter()
            .map(|w| (None, w))
            .chain(self.children.iter().flat_map(|c| {
                c.result
                    .warnings
                    .iter()
                    .map(move |w| (Some((c.workflow_id.as_str(), c.version)), w))
            }))
    }
}

/// Save-time backstop: run the compiler's own support gate on a graph that
/// passed every other check, so a shape the emitter cannot lower is rejected
/// at save with the compiler's reason instead of only at compile (E138).
/// `children` is the closure keyed by call-site step id, as the compiler sees
/// it; a child's own unsupported shapes are reported on the child, so the
/// embed features that only repeat them are skipped here.
#[cfg(all(
    feature = "compiler",
    not(all(target_family = "wasm", not(target_os = "wasi")))
))]
fn report_unsupported_graph_shapes(
    graph: &ExecutionGraph,
    children: &[crate::compile::ChildWorkflowInput],
    result: &mut ValidationResult,
) {
    if result.has_errors() {
        return;
    }
    let report =
        crate::direct_wasm::analyze_direct_wasm_support_with_child_workflows(graph, children);
    let mut seen = HashSet::new();
    for feature in report.unsupported {
        if feature.feature.starts_with("embed-workflow")
            || !seen.insert((feature.step_id.clone(), feature.feature.clone()))
        {
            continue;
        }
        result.errors.push(ValidationError::UnsupportedGraphShape {
            step_id: feature.step_id,
            feature: feature.feature,
            reason: feature.reason,
        });
    }
}

/// Every EmbedWorkflow call site in `graph` (Split/While bodies included)
/// paired with the child graph it runs, in the compiler's input shape.
#[cfg(all(
    feature = "compiler",
    not(all(target_family = "wasm", not(target_os = "wasi")))
))]
fn collect_closure_call_sites(
    graph: &ExecutionGraph,
    children_map: &HashMap<String, ExecutionGraph>,
    out: &mut Vec<crate::compile::ChildWorkflowInput>,
) {
    for (step_id, step) in &graph.steps {
        match step {
            Step::EmbedWorkflow(embed) => {
                if let Some(child) = children_map.get(&embed.child_workflow_id) {
                    out.push(crate::compile::ChildWorkflowInput {
                        step_id: step_id.clone(),
                        workflow_id: embed.child_workflow_id.clone(),
                        version_requested: "latest".to_string(),
                        version_resolved: 0,
                        execution_graph: child.clone(),
                    });
                }
            }
            Step::Split(split_step) => {
                collect_closure_call_sites(&split_step.subgraph, children_map, out)
            }
            Step::While(while_step) => {
                collect_closure_call_sites(&while_step.subgraph, children_map, out)
            }
            _ => {}
        }
    }
}

#[cfg(all(
    feature = "compiler",
    not(all(target_family = "wasm", not(target_os = "wasi")))
))]
fn report_closure_unsupported_shapes(
    root: &ExecutionGraph,
    root_result: &mut ValidationResult,
    children: &[ClosureChildGraph],
    child_reports: &mut [ChildValidationReport],
    children_map: &HashMap<String, ExecutionGraph>,
) {
    let mut call_sites = Vec::new();
    collect_closure_call_sites(root, children_map, &mut call_sites);
    let mut seen = HashSet::new();
    for child in children {
        if seen.insert((child.workflow_id.as_str(), child.version)) {
            collect_closure_call_sites(&child.execution_graph, children_map, &mut call_sites);
        }
    }
    report_unsupported_graph_shapes(root, &call_sites, root_result);
    for report in child_reports {
        if let Some(child) = children
            .iter()
            .find(|c| c.workflow_id == report.workflow_id && c.version == report.version)
        {
            report_unsupported_graph_shapes(
                &child.execution_graph,
                &call_sites,
                &mut report.result,
            );
        }
    }
}

#[cfg(not(all(
    feature = "compiler",
    not(all(target_family = "wasm", not(target_os = "wasi")))
)))]
fn report_closure_unsupported_shapes(
    _root: &ExecutionGraph,
    _root_result: &mut ValidationResult,
    _children: &[ClosureChildGraph],
    _child_reports: &mut [ChildValidationReport],
    _children_map: &HashMap<String, ExecutionGraph>,
) {
}

/// Recursively validate a workflow and its full static child closure.
///
/// Every graph in the closure — the root and each unique child at any
/// nesting depth — gets the complete single-graph validation, plus:
///
/// - **Embed-input coverage at every level**: each graph's `EmbedWorkflow`
///   steps (including inside Split/While subgraphs) are checked against the
///   referenced child's `inputSchema`, so child→grandchild mismatches are
///   caught, not just root→child.
/// - **Missing children are errors** ([`ValidationError::MissingChildWorkflow`]):
///   a dangling `childWorkflowId` reference can never compile, so it can
///   never be valid. The error is attributed to the graph holding the
///   reference.
/// - **Cross-workflow cycle detection**, reported on the root.
/// - **Embed step ids must be unique across the closure**
///   ([`ValidationError::DuplicateEmbedStepId`]): the direct emitter keys
///   the flattened child list by embed step id, so two `EmbedWorkflow`
///   steps with the same id anywhere in the closure cannot compile
///   (`embed-workflow-duplicate-child`).
/// - **Operation-scoped calls through embeds**: each EmbedWorkflow call site
///   is judged against the suspending or control calls anywhere in the
///   workflow it embeds — a non-durable call site (E028), an embed used as an
///   AiAgent tool or inside `onWait` (E131/E132) or an onError region (E131),
///   a parallel window (W075) and retries around it, its own included (W076).
///
/// This is the validation entry behind both the server's save gate and
/// `runtara-compile`; the callers only differ in how they resolve `children`.
pub fn validate_workflow_closure(
    root_workflow_id: &str,
    root: &ExecutionGraph,
    catalog: &runtara_dsl::agent_meta::AgentCatalog,
    children: &[ClosureChildGraph],
) -> ClosureValidationReport {
    // Embed-input and cycle checks resolve children by workflow id (first
    // occurrence wins), matching the compile/runtime contract. The root is
    // part of its own closure: a child that embeds the root again must
    // surface as a cycle, not as a missing child.
    let mut children_map: HashMap<String, ExecutionGraph> = HashMap::new();
    children_map.insert(root_workflow_id.to_string(), root.clone());
    for child in children {
        children_map
            .entry(child.workflow_id.clone())
            .or_insert_with(|| child.execution_graph.clone());
    }

    let mut root_result = validate_workflow(root, catalog);
    report_missing_child_references(root, &children_map, &mut root_result);
    operation_scoped::validate_operation_scoped_embed_sites(
        root,
        &children_map,
        catalog,
        &mut root_result,
    );
    validate_closure_cycles(root_workflow_id, root, &children_map, &mut root_result);
    if !root_result
        .errors
        .iter()
        .any(|e| matches!(e, ValidationError::CircularDependency { .. }))
    {
        validate_embed_workflow_inputs(root, &children_map, &mut root_result);
        validate_embed_workflow_outputs(root, &children_map, &mut root_result);
    }
    state_schema::validate_embedded_state_steps(root, &children_map, &mut root_result);

    let mut seen: HashSet<(String, i32)> = HashSet::new();
    let mut child_reports = Vec::new();
    let mut unique_child_graphs: Vec<&ExecutionGraph> = Vec::new();
    for child in children {
        if !seen.insert((child.workflow_id.clone(), child.version)) {
            continue;
        }
        let mut result = validate_workflow(&child.execution_graph, catalog);
        report_missing_child_references(&child.execution_graph, &children_map, &mut result);
        operation_scoped::validate_operation_scoped_embed_sites(
            &child.execution_graph,
            &children_map,
            catalog,
            &mut result,
        );
        validate_embed_workflow_inputs(&child.execution_graph, &children_map, &mut result);
        validate_embed_workflow_outputs(&child.execution_graph, &children_map, &mut result);
        unique_child_graphs.push(&child.execution_graph);
        child_reports.push(ChildValidationReport {
            workflow_id: child.workflow_id.clone(),
            version: child.version,
            result,
        });
    }

    // The direct emitter keys the flattened child list by embed step id —
    // each unique graph contributes its embed steps once, exactly like the
    // server/CLI resolvers traverse. A step id used by two EmbedWorkflow
    // steps anywhere in the closure can never compile
    // (`embed-workflow-duplicate-child`), so it can never be valid.
    let mut embed_step_counts: HashMap<String, usize> = HashMap::new();
    count_embed_step_ids(root, &mut embed_step_counts);
    for graph in &unique_child_graphs {
        count_embed_step_ids(graph, &mut embed_step_counts);
    }
    let mut duplicate_ids: Vec<String> = embed_step_counts
        .into_iter()
        .filter(|(_, count)| *count > 1)
        .map(|(step_id, _)| step_id)
        .collect();
    duplicate_ids.sort();
    for step_id in duplicate_ids {
        root_result
            .errors
            .push(ValidationError::DuplicateEmbedStepId { step_id });
    }
    report_closure_unsupported_shapes(
        root,
        &mut root_result,
        children,
        &mut child_reports,
        &children_map,
    );

    ClosureValidationReport {
        root: root_result,
        children: child_reports,
    }
}

/// Count `EmbedWorkflow` step ids in one graph, including inside
/// Split/While subgraphs.
fn count_embed_step_ids(graph: &ExecutionGraph, counts: &mut HashMap<String, usize>) {
    for (step_id, step) in &graph.steps {
        match step {
            Step::EmbedWorkflow(_) => {
                *counts.entry(step_id.clone()).or_insert(0) += 1;
            }
            Step::Split(split_step) => count_embed_step_ids(&split_step.subgraph, counts),
            Step::While(while_step) => count_embed_step_ids(&while_step.subgraph, counts),
            _ => {}
        }
    }
}

/// Flag `EmbedWorkflow` steps (including inside Split/While subgraphs)
/// whose referenced child is absent from the closure.
fn report_missing_child_references(
    graph: &ExecutionGraph,
    children_map: &HashMap<String, ExecutionGraph>,
    result: &mut ValidationResult,
) {
    for (step_id, step) in &graph.steps {
        if let Step::EmbedWorkflow(start_step) = step
            && !children_map.contains_key(&start_step.child_workflow_id)
        {
            result.errors.push(ValidationError::MissingChildWorkflow {
                step_id: step_id.clone(),
                child_workflow_id: start_step.child_workflow_id.clone(),
            });
        }
    }
    for step in graph.steps.values() {
        match step {
            Step::Split(split_step) => {
                result.in_subgraph(&split_step.id, |result| {
                    report_missing_child_references(&split_step.subgraph, children_map, result)
                });
            }
            Step::While(while_step) => {
                result.in_subgraph(&while_step.id, |result| {
                    report_missing_child_references(&while_step.subgraph, children_map, result)
                });
            }
            _ => {}
        }
    }
}

/// Cross-workflow cycle detection with the real root workflow id, so the
/// reported cycle path names actual workflows.
fn validate_closure_cycles(
    root_workflow_id: &str,
    root: &ExecutionGraph,
    children_map: &HashMap<String, ExecutionGraph>,
    result: &mut ValidationResult,
) {
    let mut dep_graph = DependencyGraph::new();
    let mut visited = HashSet::new();

    let root_ref = WorkflowReference {
        workflow_id: root_workflow_id.to_string(),
        version: 1,
    };

    build_dependency_graph(root, &root_ref, children_map, &mut dep_graph, &mut visited);

    if let Err(cycle) = dep_graph.detect_cycles(&root_ref) {
        let cycle_path: Vec<String> = cycle.iter().map(|r| r.workflow_id.clone()).collect();
        if !cycle_path.is_empty() {
            result
                .errors
                .push(ValidationError::CircularDependency { cycle_path });
        }
    }
}

// ============================================================================
// Circular Dependency Detection
// ============================================================================

/// Check for circular dependencies in the workflow graph.
fn validate_circular_dependencies(
    graph: &ExecutionGraph,
    child_workflows: &HashMap<String, ExecutionGraph>,
    result: &mut ValidationResult,
) {
    let mut dep_graph = DependencyGraph::new();
    let mut visited = HashSet::new();

    // Build dependency graph recursively
    let root = WorkflowReference {
        workflow_id: "root".to_string(),
        version: 1,
    };

    build_dependency_graph(graph, &root, child_workflows, &mut dep_graph, &mut visited);

    // Check for cycles
    if let Err(cycle) = dep_graph.detect_cycles(&root) {
        let cycle_path: Vec<String> = cycle
            .iter()
            .skip(1) // Skip "root" placeholder
            .map(|r| format!("{} (v{})", r.workflow_id, r.version))
            .collect();

        if !cycle_path.is_empty() {
            result
                .errors
                .push(ValidationError::CircularDependency { cycle_path });
        }
    }
}

/// Recursively build the dependency graph from a workflow.
fn build_dependency_graph(
    graph: &ExecutionGraph,
    parent_ref: &WorkflowReference,
    child_workflows: &HashMap<String, ExecutionGraph>,
    dep_graph: &mut DependencyGraph,
    visited: &mut HashSet<String>,
) {
    for step in graph.steps.values() {
        if let Step::EmbedWorkflow(start_step) = step {
            let child_ref = WorkflowReference {
                workflow_id: start_step.child_workflow_id.clone(),
                version: 1, // Simplified - use version 1 for detection
            };

            dep_graph.add_edge(parent_ref.clone(), child_ref.clone());

            // Recursively add child's dependencies (only if not already visited)
            if !visited.contains(&start_step.child_workflow_id) {
                visited.insert(start_step.child_workflow_id.clone());
                if let Some(child_graph) = child_workflows.get(&start_step.child_workflow_id) {
                    build_dependency_graph(
                        child_graph,
                        &child_ref,
                        child_workflows,
                        dep_graph,
                        visited,
                    );
                }
            }
        }

        // Check subgraphs
        match step {
            Step::Split(split_step) => {
                build_dependency_graph(
                    &split_step.subgraph,
                    parent_ref,
                    child_workflows,
                    dep_graph,
                    visited,
                );
            }
            Step::While(while_step) => {
                build_dependency_graph(
                    &while_step.subgraph,
                    parent_ref,
                    child_workflows,
                    dep_graph,
                    visited,
                );
            }
            _ => {}
        }
    }
}

// ============================================================================
// EmbedWorkflow Input Validation (requires child workflows)
// ============================================================================

/// Validate EmbedWorkflow input mappings against child workflow inputSchemas.
/// Checks `steps.<embed>.outputs.<field>` references against the embedded
/// child's declared output schema (E058). Children without an output schema
/// are not checked: their outputs are whatever their Finish returns. Nor is a
/// schema whose only field is `outputs`: it describes a Finish that maps only
/// `outputs`, which returns that value unwrapped, so the caller's fields are
/// the inner value's.
fn validate_embed_workflow_outputs(
    graph: &ExecutionGraph,
    child_workflows: &HashMap<String, ExecutionGraph>,
    result: &mut ValidationResult,
) {
    fn embeds<'a>(
        graph: &'a ExecutionGraph,
        children: &'a HashMap<String, ExecutionGraph>,
        out: &mut HashMap<String, &'a ExecutionGraph>,
    ) {
        for (id, step) in &graph.steps {
            match step {
                Step::EmbedWorkflow(embed) => {
                    if let Some(child) = children.get(&embed.child_workflow_id).filter(|c| {
                        !c.output_schema.is_empty()
                            && !(c.output_schema.len() == 1
                                && c.output_schema.contains_key("outputs"))
                    }) {
                        out.insert(id.clone(), child);
                    }
                }
                Step::Split(split) => embeds(&split.subgraph, children, out),
                Step::While(w) => embeds(&w.subgraph, children, out),
                _ => {}
            }
        }
    }
    fn references(value: &serde_json::Value, out: &mut Vec<String>) {
        match value {
            serde_json::Value::Object(map) => {
                match (
                    map.get("valueType").and_then(|v| v.as_str()),
                    map.get("value").and_then(|v| v.as_str()),
                ) {
                    (Some("reference"), Some(path)) => out.push(path.to_string()),
                    (Some("template"), Some(text)) => {
                        // Template paths: `steps.<id>.outputs.<field>`.
                        let mut rest = text;
                        while let Some(i) = rest.find("steps.") {
                            let tail = &rest[i..];
                            let end = tail
                                .find(|c: char| !(c.is_alphanumeric() || "._-".contains(c)))
                                .unwrap_or(tail.len());
                            out.push(tail[..end].to_string());
                            rest = &tail[end..];
                        }
                    }
                    _ => {}
                }
                map.values().for_each(|v| references(v, out));
            }
            serde_json::Value::Array(items) => items.iter().for_each(|v| references(v, out)),
            _ => {}
        }
    }
    let mut checked = HashMap::new();
    embeds(graph, child_workflows, &mut checked);
    if checked.is_empty() {
        return;
    }
    let mut steps: Vec<_> = graph.steps.iter().collect();
    steps.sort_by_key(|(id, _)| *id);
    let mut seen = HashSet::new();
    for (step_id, step) in steps {
        let Ok(value) = serde_json::to_value(step) else {
            continue;
        };
        let mut found = Vec::new();
        references(&value, &mut found);
        for reference in found {
            // A malformed path is already reported, once, where the reference
            // itself is validated. Its repaired segments would only add a
            // second error, named after a key the author never wrote.
            if malformed_path_reason(&reference).is_some() {
                continue;
            }
            // Tokenized as the runtime resolves it, so a bracketed reference
            // value (`steps["embed"].outputs.x`, `outputs["x"]`) is checked too.
            // Template text is only scanned for dotted `steps.` paths above.
            let segments = reference_segments(&reference);
            let [root, embed, top_field, field, ..] = segments.as_slice() else {
                continue;
            };
            if root != "steps" || top_field != "outputs" {
                continue;
            }
            let Some(child) = checked.get(embed) else {
                continue;
            };
            if child.output_schema.contains_key(field)
                || !seen.insert((step_id.clone(), reference.clone()))
            {
                continue;
            }
            let mut available: Vec<String> = child.output_schema.keys().cloned().collect();
            available.sort();
            result
                .errors
                .push(ValidationError::UndefinedReferenceField {
                    step_id: step_id.clone(),
                    reference: reference.clone(),
                    known_prefix: format!("steps.{embed}.outputs"),
                    missing_field: field.to_string(),
                    available_fields: available,
                });
        }
    }
}

fn validate_embed_workflow_inputs(
    graph: &ExecutionGraph,
    child_workflows: &HashMap<String, ExecutionGraph>,
    result: &mut ValidationResult,
) {
    // An AiAgent tool's child input is the model's arguments, but for a
    // connection, which the model cannot know.
    let tool_targets = ai_agent_tool_targets(graph);
    for (step_id, step) in &graph.steps {
        if let Step::EmbedWorkflow(start_step) = step {
            let child_id = &start_step.child_workflow_id;
            let is_tool = tool_targets.contains(step_id.as_str());

            // Skip if we don't have the child workflow
            let Some(child_graph) = child_workflows.get(child_id) else {
                continue;
            };

            let has_input_mapping = start_step
                .input_mapping
                .as_ref()
                .map(|m| !m.is_empty())
                .unwrap_or(false);

            let child_has_schema = !child_graph.input_schema.is_empty();
            let child_required_fields: Vec<(&String, &runtara_dsl::SchemaField)> = child_graph
                .input_schema
                .iter()
                .filter(|(_, field)| field.required)
                .collect();

            // Case 1: Parent provides inputs but child has no schema
            if has_input_mapping && !child_has_schema {
                result
                    .errors
                    .push(ValidationError::ChildMissingInputSchema {
                        step_id: step_id.clone(),
                        child_workflow_id: child_id.clone(),
                    });
                continue;
            }

            // Case 2: Child has required fields - check they're all provided
            if !child_required_fields.is_empty() {
                let provided_keys: HashSet<&String> = start_step
                    .input_mapping
                    .as_ref()
                    .map(|m| m.keys().collect())
                    .unwrap_or_default();

                let mut missing_fields = Vec::new();
                for (field_name, field_def) in &child_required_fields {
                    if is_tool && field_def.field_type != runtara_dsl::SchemaFieldType::Connection {
                        continue;
                    }
                    if !provided_keys.contains(field_name) {
                        missing_fields.push(MissingInputField {
                            name: (*field_name).clone(),
                            field_type: format!("{:?}", field_def.field_type),
                            description: field_def.description.clone(),
                        });
                    }
                }

                if !missing_fields.is_empty() {
                    result
                        .errors
                        .push(ValidationError::MissingChildRequiredInputs {
                            step_id: step_id.clone(),
                            child_workflow_id: child_id.clone(),
                            missing_fields,
                            provided_fields: provided_keys.into_iter().cloned().collect(),
                        });
                }
            }
        }
    }

    // Recursively validate subgraphs
    for step in graph.steps.values() {
        match step {
            Step::Split(split_step) => {
                result.in_subgraph(&split_step.id, |result| {
                    validate_embed_workflow_inputs(&split_step.subgraph, child_workflows, result)
                });
            }
            Step::While(while_step) => {
                result.in_subgraph(&while_step.id, |result| {
                    validate_embed_workflow_inputs(&while_step.subgraph, child_workflows, result)
                });
            }
            _ => {}
        }
    }
}

// ============================================================================
// Phase 1: Graph Structure Validation
// ============================================================================

/// W084: workflow-wide settings on a nested graph, which only the workflow's
/// own graph honours. `rateLimitBudgetMs` is compared with its default because
/// an unset value deserializes to it.
fn ignored_nested_settings(graph: &ExecutionGraph, scope: &str, result: &mut ValidationResult) {
    let mut settings = Vec::new();
    if graph.rate_limit_budget_ms != ExecutionGraph::default().rate_limit_budget_ms {
        settings.push("rateLimitBudgetMs");
    }
    if graph.execution_timeout_seconds.is_some() {
        settings.push("executionTimeoutSeconds");
    }
    if graph.label_concurrency.is_some() {
        settings.push("labelConcurrency");
    }
    if graph.label_required.is_some() {
        settings.push("labelRequired");
    }
    if graph.keep_latest_per_label.is_some() {
        settings.push("keepLatestPerLabel");
    }
    if graph.carry_state_forward.is_some() {
        settings.push("carryStateForward");
    }
    for setting in settings {
        result
            .warnings
            .push(ValidationWarning::NestedGraphSettingIgnored {
                scope: scope.to_string(),
                setting: setting.to_string(),
            });
    }
}

/// Step ids reused by onError handlers for the error context.
const RESERVED_STEP_IDS: [&str; 2] = ["error", "__error"];

/// E136/E137 across the root and every nested graph (Split/While subgraphs,
/// WaitForSignal onWait).
fn validate_reserved_names(graph: &ExecutionGraph, result: &mut ValidationResult) {
    fn reserved_variables<'a>(
        names: impl Iterator<Item = &'a String>,
        scope: &str,
        result: &mut ValidationResult,
    ) {
        let mut names: Vec<&String> = names
            .filter(|name| runtara_dsl::is_runtime_variable_name(name))
            .collect();
        names.sort();
        for name in names {
            result.errors.push(ValidationError::ReservedVariableName {
                scope: scope.to_string(),
                name: name.clone(),
            });
        }
    }

    /// `nested` names a nested graph (`None` for the workflow's own graph).
    fn walk(graph: &ExecutionGraph, nested: Option<&str>, result: &mut ValidationResult) {
        match nested {
            Some(nested) => {
                reserved_variables(
                    graph.variables.keys(),
                    &format!("{nested} variables"),
                    result,
                );
                ignored_nested_settings(graph, nested, result);
            }
            None => reserved_variables(graph.variables.keys(), "workflow variables", result),
        }
        let mut step_ids: Vec<&String> = graph.steps.keys().collect();
        step_ids.sort();
        for step_id in step_ids {
            if RESERVED_STEP_IDS.contains(&step_id.as_str()) {
                result.errors.push(ValidationError::ReservedStepId {
                    step_id: step_id.clone(),
                });
            }
            match &graph.steps[step_id] {
                Step::Split(step) => {
                    if let Some(variables) = step.config.as_ref().and_then(|c| c.variables.as_ref())
                    {
                        reserved_variables(
                            variables.keys(),
                            &format!("Split '{step_id}' config.variables"),
                            result,
                        );
                    }
                    walk(
                        &step.subgraph,
                        Some(&format!("Split '{step_id}' subgraph")),
                        result,
                    );
                }
                Step::While(step) => {
                    if let Some(variables) = step.config.as_ref().and_then(|c| c.variables.as_ref())
                    {
                        reserved_variables(
                            variables.keys(),
                            &format!("While '{step_id}' config.variables"),
                            result,
                        );
                    }
                    walk(
                        &step.subgraph,
                        Some(&format!("While '{step_id}' subgraph")),
                        result,
                    );
                }
                Step::WaitForSignal(step) => {
                    if let Some(on_wait) = &step.on_wait {
                        walk(
                            on_wait,
                            Some(&format!("WaitForSignal '{step_id}' onWait")),
                            result,
                        );
                    }
                }
                _ => {}
            }
        }
    }

    walk(graph, None, result);
}

/// E152: a step that keeps checkpoints has an id no other such step uses at
/// its position. An `onWait` graph runs at its WaitForSignal step's position:
/// its steps' checkpoint keys keep the wait step's loop path and namespace,
/// and step ids are unique only per graph. So a position is a graph plus every
/// `onWait` graph under it, through `onWait` graphs only; a Split or While
/// body starts a new one (its iterations extend the loop path), as does an
/// embedded child (its own namespace). The `onWait` of a WaitForSignal that
/// only an AiAgent tool reaches never runs (W072), so its steps are skipped.
/// The error sits on the deepest graph that uses the id.
fn validate_step_ids_per_position(graph: &ExecutionGraph, result: &mut ValidationResult) {
    /// Where an id is used: a graph's label and its path below the position.
    type Place = (String, Vec<String>);
    /// A nested Split or While body: its path below the position, its graph
    /// and its label.
    type Body<'a> = (Vec<String>, &'a ExecutionGraph, String);

    fn collect<'a>(
        graph: &'a ExecutionGraph,
        label: &str,
        path: &[String],
        places: &mut BTreeMap<String, Vec<Place>>,
        bodies: &mut Vec<Body<'a>>,
    ) {
        let tool_only_waits = tool_only_waits(graph);
        let mut step_ids: Vec<&String> = graph.steps.keys().collect();
        step_ids.sort();
        for step_id in step_ids {
            let step = &graph.steps[step_id];
            if keeps_checkpoints(step) {
                places
                    .entry(step_id.clone())
                    .or_default()
                    .push((label.to_string(), path.to_vec()));
            }
            let below = || path.iter().cloned().chain([step_id.clone()]).collect();
            match step {
                Step::Split(step) => bodies.push((
                    below(),
                    &step.subgraph,
                    format!("the body of Split '{step_id}'"),
                )),
                Step::While(step) => bodies.push((
                    below(),
                    &step.subgraph,
                    format!("the body of While '{step_id}'"),
                )),
                Step::WaitForSignal(step) if !tool_only_waits.contains(step_id.as_str()) => {
                    if let Some(on_wait) = &step.on_wait {
                        collect(
                            on_wait,
                            &format!("the onWait graph of WaitForSignal '{step_id}'"),
                            &below(),
                            places,
                            bodies,
                        );
                    }
                }
                _ => {}
            }
        }
    }

    /// Whether `step` writes checkpoints keyed by its id: a result, a child
    /// namespace, a wait, a sleep, a state record, or a breakpoint. A Finish,
    /// Log, Error, Conditional, Switch, Filter or GroupBy writes none.
    fn keeps_checkpoints(step: &Step) -> bool {
        matches!(
            step,
            Step::Agent(_)
                | Step::AiAgent(_)
                | Step::EmbedWorkflow(_)
                | Step::Split(_)
                | Step::While(_)
                | Step::WaitForSignal(_)
                | Step::WaitForInstances(_)
                | Step::Delay(_)
                | Step::SetState(_)
                | Step::GetState(_)
        ) || crate::workflow_features::step_has_breakpoint(step)
    }

    /// WaitForSignal steps of `graph` that only AiAgent tool edges reach: the
    /// tool lowering emits the wait but never runs its `onWait`.
    fn tool_only_waits(graph: &ExecutionGraph) -> HashSet<&str> {
        let is_tool_edge = |edge: &runtara_dsl::ExecutionPlanEdge| {
            matches!(graph.steps.get(&edge.from_step), Some(Step::AiAgent(_)))
                && edge.label.as_deref().is_some_and(|label| {
                    !matches!(label, "next" | "onError" | "memory") && !label.starts_with("mcp.")
                })
        };
        let mut tool_targets: HashSet<&str> = HashSet::new();
        let mut other_targets: HashSet<&str> = HashSet::new();
        for edge in &graph.execution_plan {
            if is_tool_edge(edge) {
                tool_targets.insert(&edge.to_step);
            } else {
                other_targets.insert(&edge.to_step);
            }
        }
        tool_targets
            .into_iter()
            .filter(|step_id| {
                !other_targets.contains(step_id)
                    && *step_id != graph.entry_point
                    && matches!(graph.steps.get(*step_id), Some(Step::WaitForSignal(_)))
            })
            .collect()
    }

    fn position(graph: &ExecutionGraph, label: &str, result: &mut ValidationResult) {
        let mut places = BTreeMap::new();
        let mut bodies = Vec::new();
        collect(graph, label, &[], &mut places, &mut bodies);
        for (step_id, mut used) in places {
            if used.len() < 2 {
                continue;
            }
            used.sort_by_key(|(_, path)| path.len());
            let deepest = used
                .last()
                .map(|(_, path)| path.clone())
                .unwrap_or_default();
            let places = used.into_iter().map(|(label, _)| label).collect();
            result.at_relative_path(&deepest, |result| {
                result
                    .errors
                    .push(ValidationError::OnWaitStepIdReused { step_id, places });
            });
        }
        for (path, body, label) in bodies {
            result.at_relative_path(&path, |result| position(body, &label, result));
        }
    }

    position(graph, "the workflow", result);
}

fn validate_graph_structure(graph: &ExecutionGraph, result: &mut ValidationResult) {
    // Check for empty workflow
    if graph.steps.is_empty() {
        result.errors.push(ValidationError::EmptyWorkflow);
        return;
    }

    // Check entry point exists
    if !graph.steps.contains_key(&graph.entry_point) {
        let available_steps: Vec<String> = graph.steps.keys().cloned().collect();
        result.errors.push(ValidationError::EntryPointNotFound {
            entry_point: graph.entry_point.clone(),
            available_steps,
        });
        return;
    }

    // Build reachability set from entry point
    let reachable = compute_reachable_steps(graph);

    // Check for unreachable steps. Finish steps get a more pointed message
    // because their absence is what causes the silent `null` fallback in
    // generated subgraph code (e.g. inside a Split iteration).
    for (step_id, step) in &graph.steps {
        if !reachable.contains(step_id) {
            if matches!(step, Step::Finish(_)) {
                result.errors.push(ValidationError::UnreachableFinish {
                    step_id: step_id.clone(),
                    entry_point: graph.entry_point.clone(),
                    defined_edges: graph.execution_plan.len(),
                });
            } else {
                result.errors.push(ValidationError::UnreachableStep {
                    step_id: step_id.clone(),
                });
            }
        }
    }

    // Check for dangling steps (non-Finish steps with no outgoing edges)
    let steps_with_outgoing: HashSet<String> = graph
        .execution_plan
        .iter()
        .map(|e| e.from_step.clone())
        .collect();

    for (step_id, step) in &graph.steps {
        // Finish steps are allowed to have no outgoing edges
        if matches!(step, Step::Finish(_)) {
            continue;
        }

        // Check if this step has any outgoing edges
        if !steps_with_outgoing.contains(step_id) {
            result.warnings.push(ValidationWarning::DanglingStep {
                step_id: step_id.clone(),
                step_type: get_step_type_name(step).to_string(),
            });
        }
    }

    // Recursively validate subgraph structure (entry point, reachability, etc.)
    // Note: Each individual validation phase (validate_references, validate_agents, etc.)
    // handles its own subgraph recursion. This allows parent context (like config.variables
    // from Split steps) to be properly passed to subgraphs during reference validation.
    for step in graph.steps.values() {
        match step {
            Step::Split(split_step) => {
                result.in_subgraph(&split_step.id, |result| {
                    validate_graph_structure(&split_step.subgraph, result)
                });
            }
            Step::While(while_step) => {
                result.in_subgraph(&while_step.id, |result| {
                    validate_graph_structure(&while_step.subgraph, result)
                });
            }
            _ => {}
        }
    }
}

/// Compute the set of steps reachable from the entry point.
/// Whether the unconditional parallel branches starting at `branch_starts` all
/// re-converge at a shared downstream step (a diamond). Used by the E073
/// parallel-fan-out-no-merge check. Self-contained (no `codegen` dependency) so
/// it also compiles for the browser validation WASM target, where `codegen` is
/// gated out.
fn parallel_branches_reconverge(graph: &ExecutionGraph, branch_starts: &[String]) -> bool {
    if branch_starts.len() < 2 {
        return false;
    }
    let reachable_sets: Vec<HashSet<String>> = branch_starts
        .iter()
        .map(|start| reachable_over_normal_flow(graph, start))
        .collect();
    let Some((first, rest)) = reachable_sets.split_first() else {
        return false;
    };
    // A merge point is any step reachable from EVERY branch start.
    first
        .iter()
        .any(|node| rest.iter().all(|set| set.contains(node)))
}

/// The edge shapes the compiler can lower, checked with author-facing
/// messages (E139–E144) instead of the support gate's cascade (E138).
fn validate_edge_shapes(graph: &ExecutionGraph, result: &mut ValidationResult) {
    fn normal_label(edge: &runtara_dsl::ExecutionPlanEdge) -> Option<&str> {
        edge.label.as_deref().filter(|label| *label != "next")
    }
    let outgoing = |step_id: &str| {
        graph
            .execution_plan
            .iter()
            .filter(|edge| edge.from_step == step_id)
            .collect::<Vec<_>>()
    };
    let mut step_ids: Vec<&String> = graph.steps.keys().collect();
    step_ids.sort();
    for step_id in step_ids {
        let step = &graph.steps[step_id];
        let edges = outgoing(step_id);
        let step_type = crate::workflow_features::step_type_name(step);
        let routing_switch = matches!(
            step,
            Step::Switch(switch) if switch.config.as_ref().is_some_and(|c| c.is_routing())
        );
        match step {
            Step::Conditional(_) => {
                for branch in ["true", "false"] {
                    if !edges.iter().any(|edge| normal_label(edge) == Some(branch)) {
                        result
                            .errors
                            .push(ValidationError::ConditionalMissingBranch {
                                step_id: step_id.clone(),
                                branch: branch.to_string(),
                            });
                    }
                }
            }
            Step::Switch(switch) if routing_switch => {
                let routes: Vec<String> = switch
                    .config
                    .as_ref()
                    .map(|config| {
                        config
                            .route_labels()
                            .into_iter()
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default();
                if !edges
                    .iter()
                    .any(|edge| normal_label(edge) == Some("default"))
                {
                    result
                        .errors
                        .push(ValidationError::RoutingSwitchMissingDefault {
                            step_id: step_id.clone(),
                        });
                }
                let mut allowed = routes.clone();
                allowed.push("default".to_string());
                for edge in &edges {
                    if let Some(label) = normal_label(edge)
                        && !allowed.iter().any(|known| known == label)
                    {
                        result.errors.push(ValidationError::UnknownEdgeLabel {
                            from_step: step_id.clone(),
                            step_type: step_type.to_string(),
                            label: label.to_string(),
                            allowed: allowed.clone(),
                        });
                    }
                }
            }
            // Tool, memory and MCP labels are checked by the AiAgent rules.
            Step::AiAgent(_) => {}
            _ => {
                for edge in &edges {
                    if let Some(label) = normal_label(edge)
                        && label != "onError"
                    {
                        result.errors.push(ValidationError::UnknownEdgeLabel {
                            from_step: step_id.clone(),
                            step_type: step_type.to_string(),
                            label: label.to_string(),
                            allowed: vec!["next".to_string(), "onError".to_string()],
                        });
                    }
                }
            }
        }

        if edges
            .iter()
            .any(|edge| edge.label.as_deref() == Some("onError"))
            && !matches!(
                step,
                Step::Agent(_)
                    | Step::AiAgent(_)
                    | Step::EmbedWorkflow(_)
                    | Step::Split(_)
                    | Step::While(_)
                    | Step::WaitForSignal(_)
                    | Step::WaitForInstances(_)
                    | Step::SetState(_)
                    | Step::GetState(_)
            )
        {
            result
                .errors
                .push(ValidationError::OnErrorUnsupportedSource {
                    step_id: step_id.clone(),
                    step_type: step_type.to_string(),
                });
        }

        if !matches!(step, Step::Conditional(_)) && !routing_switch {
            let normal: Vec<_> = edges
                .iter()
                .filter(|edge| normal_label(edge).is_none())
                .collect();
            if normal.iter().any(|edge| edge.condition.is_some())
                && !normal.iter().any(|edge| edge.condition.is_none())
            {
                result
                    .errors
                    .push(ValidationError::ConditionedEdgesWithoutDefault {
                        from_step: step_id.clone(),
                    });
            }
        }
    }
    validate_fanout_branch_exits(graph, result);

    for step in graph.steps.values() {
        match step {
            Step::Split(split_step) => result.in_subgraph(&split_step.id, |result| {
                validate_edge_shapes(&split_step.subgraph, result)
            }),
            Step::While(while_step) => result.in_subgraph(&while_step.id, |result| {
                validate_edge_shapes(&while_step.subgraph, result)
            }),
            Step::WaitForSignal(wait_step) => {
                if let Some(on_wait) = &wait_step.on_wait {
                    result.in_subgraph(&wait_step.id, |result| {
                        validate_edge_shapes(on_wait, result)
                    })
                }
            }
            _ => {}
        }
    }
}

/// W090: immediates holding a reference envelope in mappings that keep
/// immediates literal (everything but Agent / AiAgent inputs).
fn validate_unresolved_immediate_references(graph: &ExecutionGraph, result: &mut ValidationResult) {
    fn holds_reference(value: &serde_json::Value) -> bool {
        match value {
            serde_json::Value::Object(map) => {
                map.get("valueType").and_then(serde_json::Value::as_str) == Some("reference")
                    || map.values().any(holds_reference)
            }
            serde_json::Value::Array(items) => items.iter().any(holds_reference),
            _ => false,
        }
    }
    let mut step_ids: Vec<&String> = graph.steps.keys().collect();
    step_ids.sort();
    for step_id in step_ids {
        let step = &graph.steps[step_id];
        if matches!(step, Step::Agent(_) | Step::AiAgent(_)) {
            continue;
        }
        for mapping in collect_step_mappings(step) {
            let mut fields: Vec<&String> = mapping.keys().collect();
            fields.sort();
            for field in fields {
                if let MappingValue::Immediate(immediate) = &mapping[field]
                    && holds_reference(&immediate.value)
                {
                    result
                        .warnings
                        .push(ValidationWarning::ImmediateReferenceNotResolved {
                            step_id: step_id.clone(),
                            field: field.clone(),
                        });
                }
            }
        }
    }
    for step in graph.steps.values() {
        match step {
            Step::Split(split_step) => result.in_subgraph(&split_step.id, |result| {
                validate_unresolved_immediate_references(&split_step.subgraph, result)
            }),
            Step::While(while_step) => result.in_subgraph(&while_step.id, |result| {
                validate_unresolved_immediate_references(&while_step.subgraph, result)
            }),
            _ => {}
        }
    }
}

/// E150: a declared variable's value must match its `type` (`null` is
/// allowed as "no value yet"). Runtime-owned names are reported by E137.
fn validate_variable_types(graph: &ExecutionGraph, result: &mut ValidationResult) {
    use runtara_dsl::VariableType;
    let mut names: Vec<&String> = graph.variables.keys().collect();
    names.sort();
    for name in names {
        let variable = &graph.variables[name];
        let value = &variable.value;
        let matches = value.is_null()
            || match variable.var_type {
                VariableType::String => value.is_string(),
                VariableType::Number => value.is_number(),
                VariableType::Integer => {
                    value.is_i64()
                        || value.is_u64()
                        || value.as_f64().is_some_and(|n| n.fract() == 0.0)
                }
                VariableType::Boolean => value.is_boolean(),
                VariableType::Array => value.is_array(),
                VariableType::Object | VariableType::File => value.is_object(),
                VariableType::Connection => value.is_string(),
            };
        if !matches {
            let actual = match value {
                serde_json::Value::String(_) => "a string",
                serde_json::Value::Number(_) => "a number",
                serde_json::Value::Bool(_) => "a boolean",
                serde_json::Value::Array(_) => "an array",
                serde_json::Value::Object(_) => "an object",
                serde_json::Value::Null => "null",
            };
            result.errors.push(ValidationError::VariableTypeMismatch {
                name: name.clone(),
                declared: serde_json::to_value(&variable.var_type)
                    .ok()
                    .and_then(|v| v.as_str().map(String::from))
                    .unwrap_or_else(|| format!("{:?}", variable.var_type)),
                actual: actual.to_string(),
            });
        }
    }
    for step in graph.steps.values() {
        match step {
            Step::Split(split_step) => result.in_subgraph(&split_step.id, |result| {
                validate_variable_types(&split_step.subgraph, result)
            }),
            Step::While(while_step) => result.in_subgraph(&while_step.id, |result| {
                validate_variable_types(&while_step.subgraph, result)
            }),
            Step::WaitForSignal(wait_step) => {
                if let Some(on_wait) = &wait_step.on_wait {
                    result.in_subgraph(&wait_step.id, |result| {
                        validate_variable_types(on_wait, result)
                    })
                }
            }
            _ => {}
        }
    }
}

/// E151 / W089: `visibleWhen` and `requiredWhen` on every schema the graph
/// declares — its own, its steps' and nested properties and items.
fn validate_field_conditions(graph: &ExecutionGraph, result: &mut ValidationResult) {
    fn check_fields(
        location: &str,
        fields: &HashMap<String, SchemaField>,
        result: &mut ValidationResult,
    ) {
        let mut names: Vec<&String> = fields.keys().collect();
        names.sort();
        for name in names {
            let field = &fields[name];
            for (kind, condition) in [
                ("visibleWhen", field.visible_when.as_ref()),
                ("requiredWhen", field.required_when.as_ref()),
            ] {
                let Some(condition) = condition else {
                    continue;
                };
                match (&condition.equals, &condition.not_equals) {
                    (None, None) => {
                        result
                            .errors
                            .push(ValidationError::FieldConditionWithoutTest {
                                location: location.to_string(),
                                field: name.clone(),
                                condition: kind.to_string(),
                            })
                    }
                    (Some(equals), Some(not_equals))
                        if runtara_dsl::condition_eval::values_equal(equals, not_equals) =>
                    {
                        result
                            .warnings
                            .push(ValidationWarning::FieldConditionNeverMatches {
                                location: location.to_string(),
                                field: name.clone(),
                                condition: kind.to_string(),
                            })
                    }
                    _ => {}
                }
            }
            if let Some(properties) = &field.properties {
                check_fields(&format!("{location}.{name}"), properties, result);
            }
            if let Some(items) = &field.items
                && let Some(properties) = &items.properties
            {
                check_fields(&format!("{location}.{name}[]"), properties, result);
            }
        }
    }
    check_fields("inputSchema", &graph.input_schema, result);
    check_fields("outputSchema", &graph.output_schema, result);
    check_fields("stateSchema", &graph.state_schema, result);
    let mut step_ids: Vec<&String> = graph.steps.keys().collect();
    step_ids.sort();
    for step_id in step_ids {
        match &graph.steps[step_id] {
            Step::Split(split_step) => {
                check_fields(
                    &format!("step '{step_id}' inputSchema"),
                    &split_step.input_schema,
                    result,
                );
                check_fields(
                    &format!("step '{step_id}' outputSchema"),
                    &split_step.output_schema,
                    result,
                );
                result.in_subgraph(&split_step.id, |result| {
                    validate_field_conditions(&split_step.subgraph, result)
                });
            }
            Step::While(while_step) => result.in_subgraph(&while_step.id, |result| {
                validate_field_conditions(&while_step.subgraph, result)
            }),
            Step::WaitForSignal(wait_step) => {
                if let Some(schema) = &wait_step.response_schema {
                    check_fields(&format!("step '{step_id}' responseSchema"), schema, result);
                }
                if let Some(on_wait) = &wait_step.on_wait {
                    result.in_subgraph(&wait_step.id, |result| {
                        validate_field_conditions(on_wait, result)
                    })
                }
            }
            _ => {}
        }
    }
}

/// Deepest onError handler nesting the compiler lowers (its
/// `MAX_NESTED_ON_ERROR_DEPTH`).
const MAX_NESTED_ON_ERROR_DEPTH: usize = 4;

/// E149: a handler region (the steps a handler reaches through normal flow)
/// may contain steps with their own handlers, down to
/// [`MAX_NESTED_ON_ERROR_DEPTH`] levels, and a chain may not lead back to a
/// step already in it.
fn validate_on_error_nesting(graph: &ExecutionGraph, result: &mut ValidationResult) {
    fn handler_depth(
        graph: &ExecutionGraph,
        step_id: &str,
        chain: &mut Vec<String>,
        memo: &mut HashMap<String, Option<usize>>,
    ) -> Option<usize> {
        if let Some(known) = memo.get(step_id) {
            return *known;
        }
        if chain.iter().any(|visited| visited == step_id) {
            return None;
        }
        chain.push(step_id.to_string());
        let mut depth = Some(0);
        for edge in graph
            .execution_plan
            .iter()
            .filter(|edge| edge.from_step == step_id && edge.label.as_deref() == Some("onError"))
        {
            let mut region: Vec<String> = reachable_over_normal_flow(graph, &edge.to_step)
                .into_iter()
                .collect();
            region.sort();
            for node in region {
                depth = match (depth, handler_depth(graph, &node, chain, memo)) {
                    (Some(current), Some(inner)) => Some(current.max(inner + 1)),
                    _ => None,
                };
                if depth.is_none() {
                    break;
                }
            }
            if depth.is_none() {
                break;
            }
            depth = depth.map(|current| current.max(1));
        }
        chain.pop();
        // A cycle depends on the chain it was reached through; only memoize
        // finite answers.
        if depth.is_some() {
            memo.insert(step_id.to_string(), depth);
        }
        depth
    }

    let mut memo = HashMap::new();
    let mut step_ids: Vec<&String> = graph.steps.keys().collect();
    step_ids.sort();
    for step_id in step_ids {
        match handler_depth(graph, step_id, &mut Vec::new(), &mut memo) {
            None => {
                result.errors.push(ValidationError::OnErrorNestingTooDeep {
                    step_id: step_id.clone(),
                    max_depth: MAX_NESTED_ON_ERROR_DEPTH,
                    cyclic: true,
                });
                return;
            }
            Some(depth) if depth > MAX_NESTED_ON_ERROR_DEPTH => {
                result.errors.push(ValidationError::OnErrorNestingTooDeep {
                    step_id: step_id.clone(),
                    max_depth: MAX_NESTED_ON_ERROR_DEPTH,
                    cyclic: false,
                });
                return;
            }
            Some(_) => {}
        }
    }
    for step in graph.steps.values() {
        match step {
            Step::Split(split_step) => result.in_subgraph(&split_step.id, |result| {
                validate_on_error_nesting(&split_step.subgraph, result)
            }),
            Step::While(while_step) => result.in_subgraph(&while_step.id, |result| {
                validate_on_error_nesting(&while_step.subgraph, result)
            }),
            _ => {}
        }
    }
}

/// E146/E147: values the runtime would reject on every run, caught at save.
/// Only literals are checked; references and templates resolve at runtime.
fn validate_static_step_values(graph: &ExecutionGraph, result: &mut ValidationResult) {
    fn check_millis(
        step_id: &str,
        field: &str,
        value: Option<&MappingValue>,
        allow_null: bool,
        result: &mut ValidationResult,
    ) {
        let Some(MappingValue::Immediate(immediate)) = value else {
            return;
        };
        let literal = &immediate.value;
        let valid =
            literal.as_f64().is_some_and(|ms| ms >= 0.0) || (allow_null && literal.is_null());
        if !valid {
            result
                .errors
                .push(ValidationError::InvalidMillisecondsValue {
                    step_id: step_id.to_string(),
                    field: field.to_string(),
                    value: literal.to_string(),
                });
        }
    }
    let mut step_ids: Vec<&String> = graph.steps.keys().collect();
    step_ids.sort();
    for step_id in step_ids {
        let step = &graph.steps[step_id];
        let missing_config = match step {
            Step::Split(split) => split.config.is_none(),
            Step::Switch(switch) => switch.config.is_none(),
            _ => false,
        };
        if missing_config {
            result.errors.push(ValidationError::MissingStepConfig {
                step_id: step_id.clone(),
                step_type: crate::workflow_features::step_type_name(step).to_string(),
            });
        }
        let zero_timeout = match step {
            Step::Agent(agent) => (agent.timeout == Some(0)).then_some(true),
            Step::EmbedWorkflow(embed) => (embed.timeout == Some(0)).then_some(true),
            Step::Split(split) => split
                .config
                .as_ref()
                .is_some_and(|config| config.timeout == Some(0))
                .then_some(false),
            Step::While(while_step) => while_step
                .config
                .as_ref()
                .is_some_and(|config| config.timeout == Some(0))
                .then_some(false),
            _ => None,
        };
        if let Some(fails) = zero_timeout {
            result.warnings.push(ValidationWarning::ZeroTimeout {
                step_id: step_id.clone(),
                step_type: crate::workflow_features::step_type_name(step).to_string(),
                fails,
            });
        }
        if let Step::Switch(switch) = step
            && let Some(config) = switch.config.as_ref()
            && config.is_routing()
        {
            let case_indices: Vec<usize> = config
                .cases
                .iter()
                .enumerate()
                .filter(|(_, case)| case.route.is_none())
                .map(|(index, _)| index)
                .collect();
            if !case_indices.is_empty() {
                result
                    .warnings
                    .push(ValidationWarning::SwitchCaseWithoutRoute {
                        step_id: step_id.clone(),
                        case_indices,
                    });
            }
        }
        match step {
            Step::Delay(delay) => check_millis(
                step_id,
                "durationMs",
                Some(&delay.duration_ms),
                false,
                result,
            ),
            Step::WaitForSignal(wait) => {
                check_millis(step_id, "timeoutMs", wait.timeout_ms.as_ref(), true, result);
                if wait.poll_interval_ms.is_some() {
                    result
                        .warnings
                        .push(ValidationWarning::PollIntervalIgnored {
                            step_id: step_id.clone(),
                        });
                }
            }
            _ => {}
        }
        match step {
            Step::Split(split_step) => result.in_subgraph(&split_step.id, |result| {
                validate_static_step_values(&split_step.subgraph, result)
            }),
            Step::While(while_step) => result.in_subgraph(&while_step.id, |result| {
                validate_static_step_values(&while_step.subgraph, result)
            }),
            Step::WaitForSignal(wait_step) => {
                if let Some(on_wait) = &wait_step.on_wait {
                    result.in_subgraph(&wait_step.id, |result| {
                        validate_static_step_values(on_wait, result)
                    })
                }
            }
            _ => {}
        }
    }
}

/// E145: a Delay parks the run, so it needs effective durability. The rule
/// matches the compiler's: nearest explicit `durable` wins and nested bodies
/// inherit it, and a Delay's own `durable: false` opts it out.
fn validate_delay_durability(
    graph: &ExecutionGraph,
    inherited_durable: bool,
    result: &mut ValidationResult,
) {
    let durable = graph.durable.unwrap_or(inherited_durable);
    let mut step_ids: Vec<&String> = graph.steps.keys().collect();
    step_ids.sort();
    for step_id in step_ids {
        match &graph.steps[step_id] {
            Step::Delay(delay) if !durable || delay.durable == Some(false) => {
                result.errors.push(ValidationError::NonDurableDelay {
                    step_id: step_id.clone(),
                });
            }
            Step::Split(split_step) => result.in_subgraph(&split_step.id, |result| {
                validate_delay_durability(&split_step.subgraph, durable, result)
            }),
            Step::While(while_step) => result.in_subgraph(&while_step.id, |result| {
                validate_delay_durability(&while_step.subgraph, durable, result)
            }),
            Step::WaitForSignal(wait_step) => {
                if let Some(on_wait) = &wait_step.on_wait {
                    result.in_subgraph(&wait_step.id, |result| {
                        validate_delay_durability(on_wait, durable, result)
                    })
                }
            }
            _ => {}
        }
    }
}

/// E144: in a parallel fan-out (two or more unconditioned normal edges and no
/// conditioned ones), no step between a branch start and the merge point may
/// leave the region through a conditioned edge.
fn validate_fanout_branch_exits(graph: &ExecutionGraph, result: &mut ValidationResult) {
    let is_normal = |edge: &&runtara_dsl::ExecutionPlanEdge| {
        matches!(edge.label.as_deref(), None | Some("next"))
    };
    let mut sources: Vec<&String> = graph.steps.keys().collect();
    sources.sort();
    for from_step in sources {
        let normal: Vec<_> = graph
            .execution_plan
            .iter()
            .filter(|edge| edge.from_step == *from_step)
            .filter(is_normal)
            .collect();
        if normal.len() < 2 || normal.iter().any(|edge| edge.condition.is_some()) {
            continue;
        }
        let starts: Vec<String> = normal.iter().map(|edge| edge.to_step.clone()).collect();
        let reachable: Vec<HashSet<String>> = starts
            .iter()
            .map(|start| reachable_over_normal_flow(graph, start))
            .collect();
        let merge: HashSet<&String> = reachable[0]
            .iter()
            .filter(|node| reachable[1..].iter().all(|set| set.contains(*node)))
            .collect();
        let mut flagged: Vec<String> = reachable
            .iter()
            .flatten()
            .filter(|node| !merge.contains(node))
            .filter(|node| {
                // Only a conditioned edge that leaves the fan-out region; one
                // into the merge point is harmless.
                graph.execution_plan.iter().any(|edge| {
                    edge.from_step == **node
                        && is_normal(&edge)
                        && edge.condition.is_some()
                        && !merge.contains(&edge.to_step)
                })
            })
            .cloned()
            .collect();
        flagged.sort();
        flagged.dedup();
        for branch_step in flagged {
            result
                .errors
                .push(ValidationError::FanoutBranchConditionedExit {
                    from_step: from_step.clone(),
                    branch_step,
                });
        }
    }
}

/// Steps reachable from `start` following normal-flow edges (everything except
/// `onError` handlers). Includes `start` itself.
fn reachable_over_normal_flow(graph: &ExecutionGraph, start: &str) -> HashSet<String> {
    let mut adjacency: HashMap<&str, Vec<&str>> = HashMap::new();
    for edge in &graph.execution_plan {
        if edge.label.as_deref() != Some("onError") {
            adjacency
                .entry(edge.from_step.as_str())
                .or_default()
                .push(edge.to_step.as_str());
        }
    }

    let mut reachable = HashSet::new();
    let mut stack = vec![start.to_string()];
    while let Some(step_id) = stack.pop() {
        if !reachable.insert(step_id.clone()) {
            continue;
        }
        if let Some(neighbors) = adjacency.get(step_id.as_str()) {
            for neighbor in neighbors {
                if !reachable.contains(*neighbor) {
                    stack.push((*neighbor).to_string());
                }
            }
        }
    }
    reachable
}

fn compute_reachable_steps(graph: &ExecutionGraph) -> HashSet<String> {
    let mut reachable = HashSet::new();
    let mut queue = vec![graph.entry_point.clone()];

    // Build adjacency list from execution plan
    let mut adjacency: HashMap<String, Vec<String>> = HashMap::new();
    for edge in &graph.execution_plan {
        adjacency
            .entry(edge.from_step.clone())
            .or_default()
            .push(edge.to_step.clone());
    }

    while let Some(step_id) = queue.pop() {
        if reachable.contains(&step_id) {
            continue;
        }
        reachable.insert(step_id.clone());

        if let Some(neighbors) = adjacency.get(&step_id) {
            for neighbor in neighbors {
                if !reachable.contains(neighbor) {
                    queue.push(neighbor.clone());
                }
            }
        }
    }

    reachable
}

// ============================================================================
// Phase 2: Reference Validation
// ============================================================================

fn validate_references(graph: &ExecutionGraph, result: &mut ValidationResult) {
    validate_references_with_inherited(graph, &HashSet::new(), result);
}

fn validate_finish_outputs(graph: &ExecutionGraph, result: &mut ValidationResult) {
    for (step_id, step) in &graph.steps {
        let Step::Finish(finish_step) = step else {
            continue;
        };

        let Some(input_mapping) = finish_step.input_mapping.as_ref() else {
            continue;
        };

        for (output_name, value) in input_mapping {
            if output_name.trim().is_empty() {
                result
                    .errors
                    .push(ValidationError::FinishOutputMissingName {
                        step_id: step_id.clone(),
                    });
            }

            if finish_output_source_is_missing(value) {
                result
                    .errors
                    .push(ValidationError::FinishOutputMissingSource {
                        step_id: step_id.clone(),
                        output_name: output_name.clone(),
                    });
            }
        }
    }
}

fn finish_output_source_is_missing(value: &MappingValue) -> bool {
    match value {
        MappingValue::Reference(reference) => reference.value.trim().is_empty(),
        MappingValue::Template(template) => template.value.trim().is_empty(),
        MappingValue::Immediate(immediate) => immediate
            .value
            .as_str()
            .is_some_and(|value| value.trim().is_empty()),
        MappingValue::Composite(_) => false,
    }
}

/// Variables the runtime unconditionally injects into a Split iteration scope
/// (see `split_iteration_variables` in `runtara_workflow_stdlib::direct_json`),
/// referenceable as `variables.<name>` inside a Split subgraph. Does **not**
/// include `_loop`: Split never sets it itself — `split_iteration_variables`
/// only clones whatever the *enclosing* scope already had, so `_loop` is only
/// present when a Split is nested inside a While. Callers must add `_loop`
/// conditionally (only if the enclosing scope already has it) rather than
/// folding it into this unconditional list.
const SPLIT_SCOPE_VARIABLES: &[&str] = &["_index", "_item", "_loop_indices"];

/// Variables the runtime unconditionally injects into a While iteration scope
/// (see `while_iteration_variables` in `runtara_workflow_stdlib::direct_json`),
/// referenceable as `variables.<name>` inside a While subgraph. Does **not**
/// include `_item`: While never sets it itself — like Split above, `_item` is
/// only present when a While is nested inside a Split and inherits it from the
/// enclosing scope. Callers must add `_item` conditionally.
const WHILE_SCOPE_VARIABLES: &[&str] = &["_index", "_previousOutputs", "_loop", "_loop_indices"];

/// Variables the runtime injects into a WaitForSignal `onWait` scope (see
/// `wait_on_wait_variables` in `runtara_workflow_stdlib::direct_json`),
/// referenceable as `variables.<name>` inside the onWait subgraph.
/// `_instance_id` is also injected there but is already a global built-in.
const WAIT_ON_WAIT_SCOPE_VARIABLES: &[&str] = &["_signal_id"];

/// Top-level fields the onError error context can carry: the agent error
/// envelope (`error-info` in the agent WIT plus `stepId`/`agentId`/
/// `capabilityId`), the Error step's `context`, the EmbedWorkflow child
/// failure, and the missing-input failure (see `parse_error_envelope`,
/// `DirectJsonManifest::error` and `child_failure_envelope` in the stdlib).
const ERROR_CONTEXT_FIELDS: &[&str] = &[
    "code",
    "message",
    "category",
    "severity",
    "retryable",
    "retryAfterMs",
    "attributes",
    "details",
    "context",
    "stepId",
    "stepName",
    "stepType",
    "agentId",
    "capabilityId",
    "childWorkflowId",
    "childError",
    "missingInputs",
];

/// Steer the bare `__error`/`error` roots and the `steps.error` alias to
/// `steps.__error.*` (W053), and flag a field the error context never has
/// (W085). Roots are read as the runtime reads them, so `["__error"].message`
/// and `__error["message"]` are treated like the dotted spelling.
fn check_error_context_reference(step_id: &str, ref_path: &str, result: &mut ValidationResult) {
    let segments = reference_segments(ref_path);
    let (bare, field) = match segments.first().map(String::as_str) {
        Some("steps")
            if matches!(
                segments.get(1).map(String::as_str),
                Some("__error" | "error")
            ) =>
        {
            (false, segments.get(2))
        }
        Some("__error" | "error") => (true, segments.get(1)),
        _ => return,
    };
    if !bare && segments.get(1).map(String::as_str) == Some("error") {
        // `steps.error`, `steps["error"]`: the step segment is the first
        // `error` after the `steps` root.
        let at = "steps".len() + ref_path["steps".len()..].find("error").unwrap_or(0);
        result.warnings.push(ValidationWarning::BareErrorReference {
            step_id: step_id.to_string(),
            reference_path: ref_path.to_string(),
            suggested_path: format!("{}__error{}", &ref_path[..at], &ref_path[at + 5..]),
        });
    }
    if bare {
        let suggested_path = if let Some(rest) = ref_path.strip_prefix("__error") {
            format!("steps.__error{rest}")
        } else if let Some(rest) = ref_path.strip_prefix("error") {
            format!("steps.__error{rest}")
        } else {
            // Bracketed root: `["error"].message` -> `steps["__error"].message`.
            let rest = ref_path.find(']').map_or("", |end| &ref_path[end + 1..]);
            format!("steps[\"__error\"]{rest}")
        };
        result.warnings.push(ValidationWarning::BareErrorReference {
            step_id: step_id.to_string(),
            reference_path: ref_path.to_string(),
            suggested_path,
        });
    }
    if let Some(field) = field
        && !ERROR_CONTEXT_FIELDS.contains(&field.as_str())
    {
        result
            .warnings
            .push(ValidationWarning::UnknownErrorContextField {
                step_id: step_id.to_string(),
                reference_path: ref_path.to_string(),
                field: field.clone(),
            });
    }
}

/// Step ids the runtime injects implicitly rather than as authored steps —
/// `steps.__error` is the error context populated inside onError handlers.
/// Referencing one outside its scope resolves to null at runtime, matching the
/// other built-in bindings, so it is accepted everywhere.
/// Step ids the runtime injects rather than the author declaring them.
/// `error_steps` in the direct-json runtime writes the captured envelope under
/// both `__error` and its `error` alias, so a reference to either resolves.
const RESERVED_IMPLICIT_STEP_IDS: &[&str] = &["__error", "error"];

/// Validates references in a graph, considering inherited variables from parent scope.
///
/// `inherited_variables` contains variable names that are injected from a parent scope
/// (e.g., from `config.variables` in a Split step). These are valid in addition to
/// the graph's own declared variables.
fn validate_references_with_inherited(
    graph: &ExecutionGraph,
    inherited_variables: &HashSet<String>,
    result: &mut ValidationResult,
) {
    let step_ids: HashSet<String> = graph.steps.keys().cloned().collect();
    // Step id -> PascalCase type name, in this scope only (mirrors `step_ids`),
    // so reference validation can check a `steps.<id>.outputs.*` tail against the
    // step's declared output shape.
    let step_types: HashMap<String, &'static str> = graph
        .steps
        .iter()
        .map(|(id, step)| (id.clone(), crate::workflow_features::step_type_name(step)))
        .collect();

    // Merge inherited variables with graph's own variables + built-in runtime variables
    let mut variable_names: HashSet<String> = graph.variables.keys().cloned().collect();
    variable_names.extend(inherited_variables.iter().cloned());
    variable_names.insert("_workflow_id".to_string());
    variable_names.insert("_instance_id".to_string());
    variable_names.insert("_tenant_id".to_string());

    for (step_id, step) in &graph.steps {
        let mappings = collect_step_mappings(step);

        for mapping in mappings {
            for value in mapping.values() {
                validate_mapping_value_references(
                    step_id,
                    value,
                    &step_ids,
                    &step_types,
                    &variable_names,
                    result,
                );
            }
        }

        // A step's `connection_ref` is a bare MappingValue outside the input
        // mapping — a typo'd reference (`data.con` vs `data.conn`) must fail
        // at save time like any other reference, not opaquely at runtime as a
        // "connection resolved to nothing" error.
        let connection_ref = match step {
            Step::Agent(agent_step) => agent_step.connection_ref.as_ref(),
            Step::AiAgent(ai_step) => ai_step.connection_ref.as_ref(),
            _ => None,
        };
        if let Some(value) = connection_ref {
            validate_mapping_value_references(
                step_id,
                value,
                &step_ids,
                &step_types,
                &variable_names,
                result,
            );
        }

        // Conditions and bare config values never pass through an
        // `InputMapping`, so the walk above cannot see them. Only their step
        // references are resolved here — the roots, variables and paths in
        // these same references are checked against the reference roots later,
        // and running the full mapping walk over them would report every such
        // mistake twice.
        for reference in collect_unmapped_step_references(step) {
            validate_step_reference(step_id, &reference, &step_ids, &step_types, true, result);
        }

        // A typed mapping value cannot hold a non-string reference `value`,
        // but a Switch output is bare JSON: one there saves, and the runtime
        // fails the step when it resolves it.
        if let Step::Switch(switch_step) = step
            && let Some(config) = &switch_step.config
        {
            visit_switch_output_references(config, &mut |value| {
                if !value.is_string() {
                    result.errors.push(ValidationError::InvalidReferencePath {
                        step_id: step_id.clone(),
                        reference_path: value.to_string(),
                        reason: format!(
                            "reference value must be a string path, not {}",
                            get_json_type_name(value)
                        ),
                    });
                }
            });
        }
    }

    // Edge conditions live on the graph, not on a step, so no per-step walk
    // reaches them.
    for edge in collect_edge_condition_references(graph, extract_references_from_condition) {
        for reference in &edge.references {
            validate_step_reference(
                edge.from_step,
                reference,
                &step_ids,
                &step_types,
                edge.warn_on_self_reference,
                result,
            );
        }
    }

    // Recursively validate subgraphs
    for step in graph.steps.values() {
        match step {
            Step::Split(split_step) => {
                // config.variables keys + the runtime's per-iteration vars become
                // available as variables.<name> in the subgraph.
                let mut injected_vars: HashSet<String> = split_step
                    .config
                    .as_ref()
                    .and_then(|c| c.variables.as_ref())
                    .map(|v| v.keys().cloned().collect())
                    .unwrap_or_default();
                injected_vars.remove("_loop");
                injected_vars.extend(SPLIT_SCOPE_VARIABLES.iter().map(|s| s.to_string()));
                // Split never sets `_loop` itself — it's only present here if
                // this Split is nested inside a While and inherits it.
                if variable_names.contains("_loop") {
                    injected_vars.insert("_loop".to_string());
                }
                // The body runs on a copy of the parent's variables.
                injected_vars.extend(variable_names.iter().cloned());
                result.in_subgraph(&split_step.id, |result| {
                    validate_references_with_inherited(&split_step.subgraph, &injected_vars, result)
                });
            }
            Step::While(while_step) => {
                let mut injected_vars: HashSet<String> = while_step
                    .config
                    .as_ref()
                    .and_then(|config| config.variables.as_ref())
                    .map(|variables| variables.keys().cloned().collect())
                    .unwrap_or_default();
                injected_vars.remove("_item");
                injected_vars.extend(WHILE_SCOPE_VARIABLES.iter().map(|s| s.to_string()));
                // While never sets `_item` itself — it's only present here if
                // this While is nested inside a Split and inherits it.
                if variable_names.contains("_item") {
                    injected_vars.insert("_item".to_string());
                }
                // The body runs on a copy of the parent's variables.
                injected_vars.extend(variable_names.iter().cloned());
                result.in_subgraph(&while_step.id, |result| {
                    validate_references_with_inherited(&while_step.subgraph, &injected_vars, result)
                });
            }
            Step::WaitForSignal(wait_step) => {
                if let Some(on_wait) = &wait_step.on_wait {
                    // An onWait handler runs on a copy of the parent's
                    // variables, plus `_signal_id` and the global built-ins.
                    let mut injected_vars = variable_names.clone();
                    injected_vars
                        .extend(WAIT_ON_WAIT_SCOPE_VARIABLES.iter().map(|s| s.to_string()));
                    result.in_subgraph(&wait_step.id, |result| {
                        validate_references_with_inherited(on_wait, &injected_vars, result)
                    });
                }
            }
            _ => {}
        }
    }
}

/// Recursively validate references in a MappingValue, including nested Composites.
fn validate_mapping_value_references(
    step_id: &str,
    value: &MappingValue,
    valid_step_ids: &HashSet<String>,
    step_types: &HashMap<String, &'static str>,
    valid_variable_names: &HashSet<String>,
    result: &mut ValidationResult,
) {
    match value {
        MappingValue::Reference(ref_value) => {
            validate_reference(
                step_id,
                &ref_value.value,
                valid_step_ids,
                step_types,
                valid_variable_names,
                result,
            );
        }
        MappingValue::Immediate(_) => {
            // Immediate values have no references to validate
        }
        MappingValue::Composite(comp_value) => {
            // Recursively validate all nested MappingValues
            match &comp_value.value {
                CompositeInner::Object(map) => {
                    for nested_value in map.values() {
                        validate_mapping_value_references(
                            step_id,
                            nested_value,
                            valid_step_ids,
                            step_types,
                            valid_variable_names,
                            result,
                        );
                    }
                }
                CompositeInner::Array(arr) => {
                    for nested_value in arr {
                        validate_mapping_value_references(
                            step_id,
                            nested_value,
                            valid_step_ids,
                            step_types,
                            valid_variable_names,
                            result,
                        );
                    }
                }
            }
        }
        MappingValue::Template(tmpl_value) => {
            // Validate template syntax at compile time;
            // reference resolution happens at runtime via minijinja context
            if let Some(err) = validate_template_syntax(&tmpl_value.value) {
                result.errors.push(ValidationError::InvalidTemplateSyntax {
                    step_id: step_id.to_string(),
                    template: tmpl_value.value.clone(),
                    reason: err,
                });
            }
        }
    }
}

/// Resolve the `steps.<id>` part of a reference against the graph.
///
/// Split out of [`validate_reference`] so the references that never pass through
/// an `InputMapping` — conditions and bare config values, see
/// [`collect_unmapped_step_references`] — get the same step-reference checks
/// without also re-running the variable checks that already reach them through
/// reference-root validation, which would report each mistake twice.
///
/// `warn_on_self_reference` is off for edge conditions, which are attributed
/// to the edge's source step and routinely read that step's own outputs.
///
/// Every reference the reference phase sees — input mappings, `connection_ref`,
/// conditions, bare config values, edge conditions — passes through here, so
/// this is also where a malformed path (one the tokenizer had to repair) is
/// reported, once. Returns `false` for such a path so the caller skips its
/// remaining checks; reference-root validation skips it too (see
/// [`validate_reference_root`]), as its segments are not what was written.
fn validate_step_reference(
    step_id: &str,
    ref_path: &str,
    valid_step_ids: &HashSet<String>,
    step_types: &HashMap<String, &'static str>,
    warn_on_self_reference: bool,
    result: &mut ValidationResult,
) -> bool {
    if let Some(reason) = malformed_path_reason(ref_path) {
        result.errors.push(ValidationError::InvalidReferencePath {
            step_id: step_id.to_string(),
            reference_path: ref_path.to_string(),
            reason: reason.to_string(),
        });
        return false;
    }

    check_error_context_reference(step_id, ref_path, result);

    let Some(referenced_step_id) = extract_step_id_from_reference(ref_path) else {
        return true;
    };

    // Check if step references itself (warning, not error)
    if warn_on_self_reference && referenced_step_id == step_id {
        result.warnings.push(ValidationWarning::SelfReference {
            step_id: step_id.to_string(),
            reference_path: ref_path.to_string(),
        });
    }

    // Check if referenced step exists (reserved implicit steps like
    // `__error` are injected by the runtime and always allowed).
    if !valid_step_ids.contains(&referenced_step_id)
        && !RESERVED_IMPLICIT_STEP_IDS.contains(&referenced_step_id.as_str())
    {
        result.errors.push(ValidationError::InvalidStepReference {
            step_id: step_id.to_string(),
            reference_path: ref_path.to_string(),
            referenced_step_id: referenced_step_id.clone(),
            available_steps: valid_step_ids.iter().cloned().collect(),
        });
    } else if let Some(step_type) = step_types.get(referenced_step_id.as_str()) {
        // The step exists and its type is known: reject a mistyped tail into a
        // statically-shaped output (e.g. `steps.split.outputs.result`).
        validate_step_output_reference(step_id, ref_path, &referenced_step_id, step_type, result);
    }

    true
}

fn validate_reference(
    step_id: &str,
    ref_path: &str,
    valid_step_ids: &HashSet<String>,
    step_types: &HashMap<String, &'static str>,
    valid_variable_names: &HashSet<String>,
    result: &mut ValidationResult,
) {
    // The captured onError envelope is exposed at `steps.__error.*` (alias
    // `steps.error.*`). Older docs advertised a bare `__error.*` root; the
    // runtime still mirrors it to the source root for back-compat (see
    // `build_source`), but the bare form bypasses step-id typo checking, so
    // steer authors to the canonical `steps.__error.*` path.
    //
    // A malformed path is reported there and nothing else is checked.
    if !validate_step_reference(step_id, ref_path, valid_step_ids, step_types, true, result) {
        return;
    }

    // Check for variable references
    if let Some(variable_name) = extract_variable_name_from_reference(ref_path)
        && !valid_variable_names.contains(&variable_name)
    {
        result.errors.push(ValidationError::UnknownVariable {
            step_id: step_id.to_string(),
            variable_name: variable_name.clone(),
            available_variables: valid_variable_names.iter().cloned().collect(),
        });
    }
}

/// Reject a mistyped reference into a step's output whose shape is statically
/// known — e.g. `steps.split.outputs.result`, where a Split's `outputs` is the
/// collected array (not an object with a `result` field). The runtime resolver
/// now fails loud on these too, but catching them at preflight turns a failed
/// run into an author-time error.
///
/// Deliberately conservative to avoid false positives that would block a save:
/// - only `steps.<id>.outputs.<field>` tails are inspected; sibling fields
///   (Split's `data`/`stats`/`hasFailures`, Switch's `route`) and any other
///   top-level field are left alone;
/// - dynamic outputs (agents, GroupBy/Switch results, EmbedWorkflow, Finish) are
///   never flagged;
/// - only the first segment after `outputs` is checked (deeper shape is dynamic).
///
/// The path is tokenized exactly as the runtime resolves it, so every spelling
/// of the same segments is judged alike: `steps["split"].outputs.result` and
/// `steps.split.outputs["result"]` are the same mistake as the dotted form, and
/// a step id containing a dot (`steps["a.b"]`) stays one segment.
///
/// Emits E059 (array indexed by a named key) or E058 (unknown field on a closed
/// object), reusing the existing nested-reference diagnostics.
fn validate_step_output_reference(
    step_id: &str,
    ref_path: &str,
    referenced_step_id: &str,
    referenced_step_type: &str,
    result: &mut ValidationResult,
) {
    use runtara_dsl::step_output_shape::{OutputsShape, step_output_shape};

    let Some(shape) = step_output_shape(referenced_step_type) else {
        return;
    };

    // Expect `steps.<id>.<field>[.<rest>]`; bail on anything else.
    let segments = reference_segments(ref_path);
    let [root, id, top_field, rest @ ..] = segments.as_slice() else {
        return;
    };
    if root != "steps" || id != referenced_step_id {
        return;
    }

    // Sibling fields are valid references; only `outputs` has a declared shape.
    if shape.siblings.iter().any(|s| s.name == top_field) || top_field != "outputs" {
        return;
    }
    // `steps.<id>.outputs` with no further tail references the whole value: fine.
    let Some(after) = rest.first().map(String::as_str) else {
        return;
    };

    match shape.outputs {
        OutputsShape::Array => {
            // Elements are addressed by numeric index (incl. Python-style
            // negatives), read the way the runtime's array descent reads them.
            if !is_array_index_token(after) {
                result
                    .errors
                    .push(ValidationError::ReferenceNonObjectTraversal {
                        step_id: step_id.to_string(),
                        reference: ref_path.to_string(),
                        known_prefix: format!("steps.{referenced_step_id}.outputs"),
                        actual_type: "array".to_string(),
                        attempted_field: after.to_string(),
                    });
            }
        }
        OutputsShape::Object(fields) => {
            if !fields.iter().any(|f| f.name == after) {
                result
                    .errors
                    .push(ValidationError::UndefinedReferenceField {
                        step_id: step_id.to_string(),
                        reference: ref_path.to_string(),
                        known_prefix: format!("steps.{referenced_step_id}.outputs"),
                        missing_field: after.to_string(),
                        available_fields: fields.iter().map(|f| f.name.to_string()).collect(),
                    });
            }
        }
        OutputsShape::Dynamic => {}
    }
}

/// Collect all input mappings from a step.
fn collect_step_mappings(step: &Step) -> Vec<&InputMapping> {
    let mut mappings = Vec::new();

    match step {
        Step::Agent(agent_step) => {
            if let Some(m) = &agent_step.input_mapping {
                mappings.push(m);
            }
        }
        Step::Finish(finish_step) => {
            if let Some(m) = &finish_step.input_mapping {
                mappings.push(m);
            }
        }
        Step::EmbedWorkflow(start_step) => {
            if let Some(m) = &start_step.input_mapping {
                mappings.push(m);
            }
        }
        Step::Log(log_step) => {
            if let Some(m) = &log_step.context {
                mappings.push(m);
            }
        }
        Step::Split(split_step) => {
            if let Some(config) = &split_step.config
                && let Some(m) = &config.variables
            {
                mappings.push(m);
            }
        }
        Step::While(while_step) => {
            if let Some(config) = &while_step.config
                && let Some(m) = &config.variables
            {
                mappings.push(m);
            }
        }
        Step::Error(error_step) => {
            if let Some(m) = &error_step.context {
                mappings.push(m);
            }
        }
        Step::Filter(_) => {
            // Filter step has condition expressions, not input mappings
            // The condition references are validated separately
        }
        Step::GroupBy(_) => {
            // GroupBy step has config.value which is a MappingValue, not input mappings
            // The value references are validated separately
        }
        Step::WaitForSignal(wait_step) => {
            // Not typed as `InputMapping`, but structurally one: the runtime
            // resolves both through `apply_input_mapping` when the wait is
            // reached, with the same source as any other step input.
            if let Some(action) = &wait_step.action {
                mappings.push(&action.correlation);
                mappings.push(&action.context);
            }
        }
        Step::SetState(set_state) => mappings.push(&set_state.values),
        Step::Conditional(_)
        | Step::Switch(_)
        | Step::Delay(_)
        | Step::WaitForInstances(_)
        | Step::GetState(_)
        | Step::AiAgent(_) => {}
    }

    mappings
}

/// Reference strings from the places [`collect_step_mappings`] cannot reach.
///
/// That collector yields `&InputMapping`s, so every reference written as a bare
/// `MappingValue` — a condition expression, a `config.value`, a prompt — never
/// reaches step-reference checking. This is its complement.
///
/// `connection_ref` is absent on purpose: it is a bare
/// values too, but `validate_references_with_inherited` already routes them
/// through the full mapping walk.
///
/// The match is exhaustive over step *variants*, so a new variant will not
/// compile until someone has decided which collector owns its references. That
/// is not the same as covering every reference-bearing *field*: a new
/// `MappingValue` field on an existing variant still has to be added here by
/// hand. `ExecutionPlanEdge::condition` is not a step field at all; see
/// [`collect_edge_condition_references`].
fn collect_unmapped_step_references(step: &Step) -> Vec<String> {
    let mut refs = Vec::new();

    match step {
        Step::Conditional(cond_step) => {
            extract_references_from_condition(&cond_step.condition, &mut refs);
        }
        Step::While(while_step) => {
            extract_references_from_condition(&while_step.condition, &mut refs);
        }
        Step::Filter(filter_step) => {
            extract_references_from_condition(&filter_step.config.condition, &mut refs);
            extract_references_from_mapping_value(&filter_step.config.value, &mut refs);
        }
        Step::Switch(switch_step) => {
            if let Some(config) = &switch_step.config {
                extract_references_from_mapping_value(&config.value, &mut refs);
                extract_references_from_switch_outputs(config, &mut refs);
            }
        }
        Step::GroupBy(group_step) => {
            extract_references_from_mapping_value(&group_step.config.value, &mut refs);
        }
        Step::Split(split_step) => {
            if let Some(config) = &split_step.config {
                extract_references_from_mapping_value(&config.value, &mut refs);
            }
        }
        Step::Delay(delay_step) => {
            extract_references_from_mapping_value(&delay_step.duration_ms, &mut refs);
        }
        Step::WaitForSignal(wait_step) => {
            if let Some(timeout) = &wait_step.timeout_ms {
                extract_references_from_mapping_value(timeout, &mut refs);
            }
            if let Some(action) = &wait_step.action {
                if let Some(runtara_dsl::ActionWarningConfig::Mapping(mv)) = &action.warning {
                    extract_references_from_mapping_value(mv, &mut refs);
                }
                if let Some(runtara_dsl::ActionAssigneeConfig::Dynamic(assignee)) = &action.assignee
                {
                    extract_references_from_mapping_value(&assignee.id, &mut refs);
                }
            }
        }
        Step::WaitForInstances(wait_step) => {
            extract_references_from_mapping_value(&wait_step.instance_ids, &mut refs);
            if let Some(timeout) = &wait_step.timeout_ms {
                extract_references_from_mapping_value(timeout, &mut refs);
            }
        }
        Step::AiAgent(ai_agent_step) => {
            if let Some(config) = &ai_agent_step.config {
                extract_references_from_mapping_value(&config.system_prompt, &mut refs);
                extract_references_from_mapping_value(&config.user_prompt, &mut refs);
                if let Some(model) = &config.model {
                    extract_references_from_mapping_value(model, &mut refs);
                }
                if let Some(temperature) = &config.temperature {
                    extract_references_from_mapping_value(temperature, &mut refs);
                }
                if let Some(max_tokens) = &config.max_tokens {
                    extract_references_from_mapping_value(max_tokens, &mut refs);
                }
                if let Some(memory) = &config.memory {
                    extract_references_from_mapping_value(&memory.conversation_id, &mut refs);
                }
            }
        }
        // Everything below routes its references through `collect_step_mappings`
        // or the `connection_ref` walk.
        Step::Agent(_)
        | Step::Finish(_)
        | Step::EmbedWorkflow(_)
        | Step::Log(_)
        | Step::Error(_)
        | Step::SetState(_)
        | Step::GetState(_) => {}
    }

    refs
}

/// The references in one edge's condition, attributed to its source step.
struct EdgeConditionReferences<'a> {
    from_step: &'a str,
    /// Whether a reference back to `from_step` should warn as a
    /// self-reference. Normally it should not: the condition runs after the
    /// source step completes and reading its outputs is the usual case. On an
    /// `onError` route the source step failed instead, and the runtime adds
    /// only `__error`/`error` to `steps` (see `error_steps` in the direct-json
    /// runtime), so a reference to the source step there always reads null.
    warn_on_self_reference: bool,
    references: Vec<String>,
}

/// References from each conditional edge in `graph` (not its subgraphs), as
/// pulled out by `extract` — plain references or template-embedded ones.
///
/// An edge condition is evaluated once its source step has finished, against
/// the same scope as that graph's steps, so every check a step's own condition
/// gets applies here with the source step standing in for the step. Edges
/// whose source step does not exist are skipped — that is a structural error
/// reported elsewhere, and attributing references to a missing step would
/// only add noise to it.
fn collect_edge_condition_references(
    graph: &ExecutionGraph,
    extract: fn(&runtara_dsl::ConditionExpression, &mut Vec<String>),
) -> Vec<EdgeConditionReferences<'_>> {
    graph
        .execution_plan
        .iter()
        .filter(|edge| graph.steps.contains_key(&edge.from_step))
        .filter_map(|edge| {
            let condition = edge.condition.as_ref()?;
            let mut references = Vec::new();
            extract(condition, &mut references);
            (!references.is_empty()).then(|| EdgeConditionReferences {
                from_step: edge.from_step.as_str(),
                warn_on_self_reference: edge.label.as_deref() == Some("onError"),
                references,
            })
        })
        .collect()
}

// ============================================================================
// Phase 2.5: Execution Order Validation
// ============================================================================

/// Validate that step references only refer to steps that have already executed.
/// The step a reference names, for execution-order checks — `None` for a
/// malformed path. That path is already reported (once) by the reference
/// phase, and the id here would come from the tokenizer's repair of it, so an
/// ordering error on top would name a step the author never wrote.
fn ordered_step_id(reference: &str) -> Option<String> {
    if malformed_path_reason(reference).is_some() {
        return None;
    }
    extract_step_id_from_reference(reference)
}

fn validate_execution_order(graph: &ExecutionGraph, result: &mut ValidationResult) {
    let adjacency = build_adjacency(graph);

    // Check each step's references
    for (step_id, step) in &graph.steps {
        let mappings = collect_step_mappings(step);

        for mapping in mappings {
            for value in mapping.values() {
                // Extract all step references from this mapping value (including nested composites)
                let referenced_step_ids = extract_step_ids_from_mapping_value(value);
                for referenced_step_id in referenced_step_ids {
                    // Skip self-references - they're handled separately as warnings
                    if referenced_step_id == *step_id {
                        continue;
                    }

                    if graph.steps.contains_key(&referenced_step_id)
                        && !has_path(&adjacency, &referenced_step_id, step_id)
                    {
                        result.errors.push(ValidationError::StepNotYetExecuted {
                            step_id: step_id.clone(),
                            referenced_step_id: referenced_step_id.clone(),
                        });
                    }
                    // If referenced step not in position_map, it doesn't exist
                    // (already caught by reference validation)
                }
            }
        }

        // Same blind spot as the reference walk: a condition or bare config
        // value can name a step that exists but has not run yet.
        for reference in collect_unmapped_step_references(step) {
            let Some(referenced_step_id) = ordered_step_id(&reference) else {
                continue;
            };
            if referenced_step_id == *step_id {
                continue;
            }
            if graph.steps.contains_key(&referenced_step_id)
                && !has_path(&adjacency, &referenced_step_id, step_id)
            {
                result.errors.push(ValidationError::StepNotYetExecuted {
                    step_id: step_id.clone(),
                    referenced_step_id,
                });
            }
        }
    }

    // An edge condition runs as its source step finishes, so it may read that
    // step and anything upstream of it — nothing downstream.
    for edge in collect_edge_condition_references(graph, extract_references_from_condition) {
        for reference in &edge.references {
            let Some(referenced_step_id) = ordered_step_id(reference) else {
                continue;
            };
            if referenced_step_id == edge.from_step {
                continue;
            }
            if graph.steps.contains_key(&referenced_step_id)
                && !has_path(&adjacency, &referenced_step_id, edge.from_step)
            {
                result.errors.push(ValidationError::StepNotYetExecuted {
                    step_id: edge.from_step.to_string(),
                    referenced_step_id,
                });
            }
        }
    }

    // Recursively validate subgraphs
    for step in graph.steps.values() {
        match step {
            Step::Split(split_step) => {
                result.in_subgraph(&split_step.id, |result| {
                    validate_execution_order(&split_step.subgraph, result)
                });
            }
            Step::While(while_step) => {
                result.in_subgraph(&while_step.id, |result| {
                    validate_execution_order(&while_step.subgraph, result)
                });
            }
            Step::WaitForSignal(wait_step) => {
                if let Some(on_wait) = &wait_step.on_wait {
                    result.in_subgraph(&wait_step.id, |result| {
                        validate_execution_order(on_wait, result)
                    });
                }
            }
            _ => {}
        }
    }
}

// ============================================================================
// Phase 2.6: Static Template Reference Validation
// ============================================================================

/// What `data.*` resolves against in the scope currently being validated.
///
/// The runtime rebinds `data` per scope: a Split subgraph sees the current
/// array element, a While subgraph sees the enclosing scope's `data`
/// unchanged, and the top-level graph sees the workflow input. Reference
/// validation mirrors that by threading the governing schema (when one is
/// declared) into subgraph recursion instead of skipping `data.*` checks.
#[derive(Clone, Copy)]
enum DataScope<'a> {
    /// Top-level graph or WaitForSignal `onWait` handler: `data.*` references
    /// require the graph's own `inputSchema` and error when it is absent.
    RequireSchema,
    /// Subgraph whose `data` has a known schema: a Split's declared
    /// `input_schema`, or the schema a While body inherits from its enclosing
    /// scope. Non-empty by construction.
    Declared(&'a HashMap<String, SchemaField>),
    /// Subgraph whose `data` has no declared schema anywhere in the enclosing
    /// chain: `data.*` references are unverifiable and only warn.
    Unchecked,
}

impl<'a> DataScope<'a> {
    /// The scope a Split body validates `data.*` against: the step's declared
    /// iteration schema, or unverifiable when none is declared.
    fn for_split_body(input_schema: &'a HashMap<String, SchemaField>) -> DataScope<'a> {
        if input_schema.is_empty() {
            DataScope::Unchecked
        } else {
            DataScope::Declared(input_schema)
        }
    }

    /// The scope a While body validates `data.*` against. While passes the
    /// enclosing `data` through unchanged, so the body inherits the enclosing
    /// schema — materializing the enclosing graph's own `inputSchema` when
    /// validation was anchored to it (the subgraph is a different graph, so
    /// `RequireSchema` cannot simply be forwarded).
    fn for_while_body(self, enclosing_graph: &'a ExecutionGraph) -> DataScope<'a> {
        match self {
            DataScope::RequireSchema => {
                if enclosing_graph.input_schema.is_empty() {
                    DataScope::Unchecked
                } else {
                    DataScope::Declared(&enclosing_graph.input_schema)
                }
            }
            other => other,
        }
    }
}

fn validate_template_static_references(graph: &ExecutionGraph, result: &mut ValidationResult) {
    validate_template_static_references_with_context(
        graph,
        &HashSet::new(),
        DataScope::RequireSchema,
        result,
    );
}

fn validate_template_static_references_with_context(
    graph: &ExecutionGraph,
    inherited_variables: &HashSet<String>,
    data_scope: DataScope<'_>,
    result: &mut ValidationResult,
) {
    let step_ids: HashSet<String> = graph.steps.keys().cloned().collect();
    let adjacency = build_adjacency(graph);

    let mut variable_names: HashSet<String> = graph.variables.keys().cloned().collect();
    variable_names.extend(inherited_variables.iter().cloned());
    variable_names.insert("_workflow_id".to_string());
    variable_names.insert("_instance_id".to_string());
    variable_names.insert("_tenant_id".to_string());
    let mut available_variables: Vec<String> = variable_names.iter().cloned().collect();
    available_variables.sort();

    let context = TemplateStaticReferenceContext {
        graph,
        step_ids: &step_ids,
        variable_names: &variable_names,
        available_variables: &available_variables,
        data_scope,
        adjacency: &adjacency,
    };

    for (step_id, step) in &graph.steps {
        for reference in collect_template_static_references_from_step(step) {
            validate_template_static_reference(step_id, &reference, true, &context, result);
        }
    }

    // A template argument in an edge condition names steps just like a plain
    // reference does — see `collect_edge_condition_references`.
    for edge in
        collect_edge_condition_references(graph, extract_template_static_references_from_condition)
    {
        for reference in &edge.references {
            validate_template_static_reference(
                edge.from_step,
                reference,
                edge.warn_on_self_reference,
                &context,
                result,
            );
        }
    }

    for step in graph.steps.values() {
        match step {
            Step::Split(split_step) => {
                let mut injected_vars: HashSet<String> = split_step
                    .config
                    .as_ref()
                    .and_then(|c| c.variables.as_ref())
                    .map(|v| v.keys().cloned().collect())
                    .unwrap_or_default();
                injected_vars.remove("_loop");
                injected_vars.extend(SPLIT_SCOPE_VARIABLES.iter().map(|s| s.to_string()));
                if variable_names.contains("_loop") {
                    injected_vars.insert("_loop".to_string());
                }
                // The body runs on a copy of the parent's variables.
                injected_vars.extend(variable_names.iter().cloned());
                result.in_subgraph(&split_step.id, |result| {
                    validate_template_static_references_with_context(
                        &split_step.subgraph,
                        &injected_vars,
                        DataScope::for_split_body(&split_step.input_schema),
                        result,
                    )
                });
            }
            Step::While(while_step) => {
                let mut injected_vars: HashSet<String> = while_step
                    .config
                    .as_ref()
                    .and_then(|config| config.variables.as_ref())
                    .map(|variables| variables.keys().cloned().collect())
                    .unwrap_or_default();
                injected_vars.remove("_item");
                injected_vars.extend(WHILE_SCOPE_VARIABLES.iter().map(|s| s.to_string()));
                if variable_names.contains("_item") {
                    injected_vars.insert("_item".to_string());
                }
                // The body runs on a copy of the parent's variables.
                injected_vars.extend(variable_names.iter().cloned());
                result.in_subgraph(&while_step.id, |result| {
                    validate_template_static_references_with_context(
                        &while_step.subgraph,
                        &injected_vars,
                        data_scope.for_while_body(graph),
                        result,
                    )
                });
            }
            Step::WaitForSignal(wait_step) => {
                if let Some(ref on_wait) = wait_step.on_wait {
                    let mut injected_vars = variable_names.clone();
                    injected_vars
                        .extend(WAIT_ON_WAIT_SCOPE_VARIABLES.iter().map(|s| s.to_string()));
                    result.in_subgraph(&wait_step.id, |result| {
                        validate_template_static_references_with_context(
                            on_wait,
                            &injected_vars,
                            DataScope::RequireSchema,
                            result,
                        )
                    });
                }
            }
            _ => {}
        }
    }
}

struct TemplateStaticReferenceContext<'a> {
    graph: &'a ExecutionGraph,
    step_ids: &'a HashSet<String>,
    variable_names: &'a HashSet<String>,
    available_variables: &'a [String],
    data_scope: DataScope<'a>,
    adjacency: &'a HashMap<String, Vec<String>>,
}

/// Why a reference path is malformed, if it is — judged from the defects the
/// shared tokenizer reports, so the validator never disagrees with how the
/// runtime splits the path. Each of these would otherwise resolve silently to
/// something other than what was written: the tokenizer drops an empty dot
/// segment or an empty bracket key, reads an unterminated bracket's remainder
/// as one key, ends a malformed quoted key at the first `]`, and keeps a stray
/// `]` as key text.
///
/// A path with no segments at all (`""`, what the editor stores until a path
/// is picked) is reported too. It has no root, so it would otherwise reach the
/// root check as an unrecognized root named `''`.
fn malformed_path_reason(path: &str) -> Option<&'static str> {
    let tokenized = tokenize_reference(path);
    if tokenized.segments.is_empty() && tokenized.defects.is_empty() {
        return Some("empty reference path");
    }
    tokenized
        .defects
        .into_iter()
        .map(defect_reason)
        .min_by_key(|(precedence, _)| *precedence)
        .map(|(_, reason)| reason)
}

/// The reason reported for a path defect, with its precedence when a path has
/// several (lowest wins). `PathDefect` is non-exhaustive, so a defect kind
/// added later is rejected under a generic reason rather than silently
/// accepted.
fn defect_reason(defect: PathDefect) -> (u8, &'static str) {
    match defect {
        PathDefect::ConsecutiveDots => (0, "empty path segment (consecutive dots)"),
        PathDefect::EmptyBracketKey => (1, "empty bracket key"),
        PathDefect::UnterminatedBracket => (2, "unterminated bracket (missing `]`)"),
        PathDefect::UnclosedQuote => (3, "unclosed quote in bracket key"),
        PathDefect::TextAfterClosingQuote => (
            4,
            "text after the closing quote of a bracket key (expected `]`)",
        ),
        PathDefect::StrayCloseBracket => (5, "stray `]` outside a bracket"),
        PathDefect::LeadingDot => (6, "empty path segment (leading dot)"),
        PathDefect::TrailingDot => (7, "empty path segment (trailing dot)"),
        _ => (8, "malformed reference path"),
    }
}

fn validate_template_static_reference(
    step_id: &str,
    reference: &str,
    warn_on_self_reference: bool,
    context: &TemplateStaticReferenceContext<'_>,
    result: &mut ValidationResult,
) {
    if let Some(reason) = malformed_path_reason(reference) {
        push_template_reference_issue(result, step_id, reference, reason);
        return;
    }

    check_error_context_reference(step_id, reference, result);
    if let Some(referenced_step_id) = extract_step_id_from_reference(reference)
        && !RESERVED_IMPLICIT_STEP_IDS.contains(&referenced_step_id.as_str())
    {
        if warn_on_self_reference && referenced_step_id == step_id {
            result.warnings.push(ValidationWarning::SelfReference {
                step_id: step_id.to_string(),
                reference_path: reference.to_string(),
            });
        }

        if !context.step_ids.contains(&referenced_step_id) {
            push_template_reference_issue(
                result,
                step_id,
                reference,
                format!("step '{}' does not exist", referenced_step_id),
            );
        } else if referenced_step_id != step_id
            && !has_path(context.adjacency, &referenced_step_id, step_id)
        {
            push_template_reference_issue(
                result,
                step_id,
                reference,
                format!(
                    "step '{}' has not executed before this step",
                    referenced_step_id
                ),
            );
        }
    }

    if let Some((root, field_name)) = parse_reference(reference) {
        let field_name = field_name.as_str();
        match root.as_str() {
            "data" => match context.data_scope {
                DataScope::RequireSchema => {
                    if context.graph.input_schema.is_empty() {
                        push_template_reference_issue(
                            result,
                            step_id,
                            reference,
                            "no inputSchema is defined for data.* references",
                        );
                    } else {
                        let mut nested_result = ValidationResult::default();
                        validate_schema_reference_path(
                            step_id,
                            reference,
                            &["data"],
                            &context.graph.input_schema,
                            &mut nested_result,
                        );
                        push_template_nested_issues(result, step_id, reference, nested_result);
                    }
                }
                DataScope::Declared(schema) => {
                    let mut nested_result = ValidationResult::default();
                    validate_schema_reference_path(
                        step_id,
                        reference,
                        &["data"],
                        schema,
                        &mut nested_result,
                    );
                    push_template_nested_issues(result, step_id, reference, nested_result);
                }
                DataScope::Unchecked => {
                    push_template_reference_issue(
                        result,
                        step_id,
                        reference,
                        "no schema is declared for `data` in this scope; declare inputSchema on the enclosing Split step (or the workflow) to make it checkable",
                    );
                }
            },
            "variables" => {
                if !context.variable_names.contains(field_name) {
                    let suggestion = find_similar_name(field_name, context.available_variables);
                    let suggestion_text = suggestion
                        .map(|s| format!(". Did you mean '{}'?", s))
                        .unwrap_or_default();
                    push_template_reference_issue(
                        result,
                        step_id,
                        reference,
                        format!(
                            "variable '{}' is not defined{}",
                            field_name, suggestion_text
                        ),
                    );
                } else if let Some(variable) = context.graph.variables.get(field_name) {
                    let mut nested_result = ValidationResult::default();
                    validate_variable_reference_path(
                        step_id,
                        reference,
                        &["variables"],
                        field_name,
                        &variable.value,
                        &mut nested_result,
                    );
                    push_template_nested_issues(result, step_id, reference, nested_result);
                }
            }
            _ => {}
        }
    }
}

fn push_template_reference_issue(
    result: &mut ValidationResult,
    step_id: &str,
    reference: &str,
    reason: impl Into<String>,
) {
    result
        .warnings
        .push(ValidationWarning::TemplateReferenceIssue {
            step_id: step_id.to_string(),
            reference: reference.to_string(),
            reason: reason.into(),
        });
}

fn push_template_nested_issues(
    result: &mut ValidationResult,
    step_id: &str,
    reference: &str,
    nested_result: ValidationResult,
) {
    for error in nested_result.errors {
        push_template_reference_issue(result, step_id, reference, template_error_reason(&error));
    }
    for warning in nested_result.warnings {
        push_template_reference_issue(
            result,
            step_id,
            reference,
            template_warning_reason(&warning),
        );
    }
}

fn template_error_reason(error: &ValidationError) -> String {
    match error {
        ValidationError::UndefinedDataReference {
            field_name,
            available_fields,
            ..
        } => {
            let suggestion = find_similar_name(field_name, available_fields);
            let suggestion_text = suggestion
                .map(|s| format!(". Did you mean '{}'?", s))
                .unwrap_or_default();
            format!(
                "field '{}' is not defined in inputSchema{}",
                field_name, suggestion_text
            )
        }
        ValidationError::MissingInputSchema { .. } => {
            "no inputSchema is defined for data.* references".to_string()
        }
        ValidationError::UndefinedVariableReference {
            variable_name,
            available_variables,
            ..
        } => {
            let suggestion = find_similar_name(variable_name, available_variables);
            let suggestion_text = suggestion
                .map(|s| format!(". Did you mean '{}'?", s))
                .unwrap_or_default();
            format!(
                "variable '{}' is not defined{}",
                variable_name, suggestion_text
            )
        }
        ValidationError::UndefinedReferenceField {
            known_prefix,
            missing_field,
            available_fields,
            ..
        } => {
            let suggestion = find_similar_name(missing_field, available_fields);
            let suggestion_text = suggestion
                .map(|s| format!(". Did you mean '{}'?", s))
                .unwrap_or_default();
            format!(
                "'{}' has no field '{}'{}",
                known_prefix, missing_field, suggestion_text
            )
        }
        ValidationError::ReferenceNonObjectTraversal {
            known_prefix,
            actual_type,
            attempted_field,
            ..
        } => format!(
            "'{}' is '{}' and cannot be traversed to '{}'",
            known_prefix, actual_type, attempted_field
        ),
        _ => error.to_string(),
    }
}

fn template_warning_reason(warning: &ValidationWarning) -> String {
    match warning {
        ValidationWarning::PartiallyUnverifiedReference {
            known_prefix,
            unverified_suffix,
            ..
        } => format!(
            "path is valid through '{}', but '{}' is inside a dynamic object and cannot be validated statically",
            known_prefix, unverified_suffix
        ),
        _ => warning.to_string(),
    }
}

fn build_adjacency(graph: &ExecutionGraph) -> HashMap<String, Vec<String>> {
    let mut adjacency: HashMap<String, Vec<String>> = HashMap::new();
    for edge in &graph.execution_plan {
        adjacency
            .entry(edge.from_step.clone())
            .or_default()
            .push(edge.to_step.clone());
    }
    adjacency
}

fn has_path(adjacency: &HashMap<String, Vec<String>>, from: &str, to: &str) -> bool {
    let mut visited = HashSet::new();
    let mut queue = std::collections::VecDeque::new();

    queue.push_back(from.to_string());

    while let Some(step_id) = queue.pop_front() {
        if step_id == to {
            return true;
        }
        if visited.contains(&step_id) {
            continue;
        }
        visited.insert(step_id.clone());

        if let Some(neighbors) = adjacency.get(&step_id) {
            for neighbor in neighbors {
                if !visited.contains(neighbor) {
                    queue.push_back(neighbor.clone());
                }
            }
        }
    }

    false
}

// ============================================================================
// Phase 3: Agent/Capability Validation
// ============================================================================

fn validate_agents(
    graph: &ExecutionGraph,
    catalog: &runtara_dsl::agent_meta::AgentCatalog,
    result: &mut ValidationResult,
) {
    // Get available agents from the runtime catalog
    let available_agents: Vec<String> = catalog.agents().iter().map(|a| a.id.clone()).collect();

    // An AiAgent tool's inputs are the model's arguments: its required inputs
    // need no mapping, except one the model cannot give (a connection). An
    // MCP provider's are the model's search and invoke calls.
    let tool_targets = ai_agent_tool_targets(graph);
    let mcp_providers = ai_agent_mcp_providers(graph);
    for (step_id, step) in &graph.steps {
        if let Step::Agent(agent_step) = step {
            // Agent ids are canonically kebab (e.g. `object-model`), but a
            // workflow may author the legacy snake form (`object_model`).
            // Compare against the canonical id so id-specific rules below fire
            // regardless of which form the author used — matching how the
            // catalog lookup and the compile path already fold the two.
            let agent_id_canonical =
                runtara_dsl::agent_meta::canonical_agent_id(&agent_step.agent_id);

            // Validate agent exists in the runtime catalog
            let Some(agent) = catalog.agent(&agent_step.agent_id) else {
                result.errors.push(ValidationError::UnknownAgent {
                    step_id: step_id.clone(),
                    agent_id: agent_step.agent_id.clone(),
                    available_agents: available_agents.clone(),
                });
                continue;
            };

            // Validate capability exists
            let capability = catalog.capability(&agent_step.agent_id, &agent_step.capability_id);

            if agent_id_canonical == "object-model"
                && let Some(mapping) = &agent_step.input_mapping
                && let Some(condition) = mapping.get("condition")
            {
                validate_condition_input_mapping(step_id, "condition", condition, result);
            }

            if capability.is_none() {
                let available_capabilities: Vec<String> =
                    agent.capabilities.iter().map(|c| c.id.clone()).collect();
                result.errors.push(ValidationError::UnknownCapability {
                    step_id: step_id.clone(),
                    agent_id: agent_step.agent_id.clone(),
                    capability_id: agent_step.capability_id.clone(),
                    available_capabilities,
                });
                continue;
            }

            // A resolvable `connection_ref` binds the connection at runtime, so
            // it satisfies the requirement even with no literal `connection_id`.
            if agent_capability_requires_connection(
                &agent_step.agent_id,
                &agent_step.capability_id,
                agent,
            ) && connection_id_is_missing(agent_step.connection_id.as_ref())
                && agent_step.connection_ref.is_none()
            {
                result.errors.push(ValidationError::AgentMissingConnection {
                    step_id: step_id.clone(),
                    agent_id: agent_step.agent_id.clone(),
                    capability_id: agent_step.capability_id.clone(),
                });
            }

            // Validate required inputs are provided
            if let Some(capability) = capability {
                let inputs = &capability.inputs;
                // Extract root field names from provided keys.
                // Input mappings can use nested paths like "data.field_name" to build nested objects.
                // We need to extract the root field name ("data") to check if it's provided.
                let provided_keys: HashSet<String> = agent_step
                    .input_mapping
                    .as_ref()
                    .map(|m| {
                        m.keys()
                            .map(|k| {
                                // Extract root field name from nested path
                                k.split('.').next().unwrap_or(k).to_string()
                            })
                            .collect()
                    })
                    .unwrap_or_default();

                let available_fields: Vec<String> = inputs.iter().map(|f| f.name.clone()).collect();

                // Check for missing required inputs
                for input in inputs {
                    if input.required && !provided_keys.contains(&input.name) {
                        // Skip _connection as it's injected automatically
                        if input.name == "_connection" {
                            continue;
                        }
                        // The model gives a tool's input, unless it is a
                        // connection, which it cannot know.
                        if tool_targets.contains(step_id.as_str())
                            && input.type_name != "connection"
                        {
                            continue;
                        }
                        if mcp_providers.contains(step_id.as_str()) {
                            continue;
                        }
                        result.errors.push(ValidationError::MissingRequiredInput {
                            step_id: step_id.clone(),
                            agent_id: agent_step.agent_id.clone(),
                            capability_id: agent_step.capability_id.clone(),
                            input_name: input.name.clone(),
                        });
                    }
                }

                // Check for unknown input fields (warning)
                for key in &provided_keys {
                    // Skip internal fields
                    if key.starts_with('_') {
                        continue;
                    }

                    if !available_fields.contains(key) {
                        result.warnings.push(ValidationWarning::UnknownInputField {
                            step_id: step_id.clone(),
                            agent_id: agent_step.agent_id.clone(),
                            capability_id: agent_step.capability_id.clone(),
                            field_name: key.clone(),
                            available_fields: available_fields.clone(),
                        });
                    }
                }

                // Validate immediate value types and enum values
                if let Some(mapping) = &agent_step.input_mapping {
                    // Build field lookup map
                    let field_map: HashMap<&str, &runtara_dsl::agent_meta::CapabilityField> =
                        inputs.iter().map(|f| (f.name.as_str(), f)).collect();

                    for (field_name, value) in mapping {
                        if agent_id_canonical != "object-model"
                            && let Some(field_meta) = field_map.get(field_name.as_str())
                            && is_condition_input(
                                &agent_step.agent_id,
                                &agent_step.capability_id,
                                field_name,
                                &field_meta.type_name,
                            )
                        {
                            validate_condition_input_mapping(step_id, field_name, value, result);
                        }

                        if let MappingValue::Immediate(imm) = value
                            && let Some(field_meta) = field_map.get(field_name.as_str())
                        {
                            // Check type compatibility
                            if let Some(error) = check_type_compatibility(
                                step_id,
                                field_name,
                                &field_meta.type_name,
                                &imm.value,
                            ) {
                                result.errors.push(error);
                            }

                            // Check enum values
                            if let Some(enum_values) = &field_meta.enum_values
                                && let Some(value_str) = imm.value.as_str()
                                && !enum_values.contains(&value_str.to_string())
                            {
                                result.errors.push(ValidationError::InvalidEnumValue {
                                    step_id: step_id.clone(),
                                    field_name: field_name.clone(),
                                    value: value_str.to_string(),
                                    allowed_values: enum_values.clone(),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // Recursively validate subgraphs
    for step in graph.steps.values() {
        match step {
            Step::Split(split_step) => {
                result.in_subgraph(&split_step.id, |result| {
                    validate_agents(&split_step.subgraph, catalog, result)
                });
            }
            Step::While(while_step) => {
                result.in_subgraph(&while_step.id, |result| {
                    validate_agents(&while_step.subgraph, catalog, result)
                });
            }
            _ => {}
        }
    }
}

fn connection_id_is_missing(connection_id: Option<&String>) -> bool {
    match connection_id.map(|id| id.trim()) {
        None | Some("") | Some("__none__") => true,
        Some(_) => false,
    }
}

fn agent_capability_requires_connection(
    agent_id: &str,
    _capability_id: &str,
    agent: &runtara_dsl::agent_meta::AgentInfo,
) -> bool {
    // `http` supports optional auth connections, but can still make public
    // unauthenticated requests. Other connection-capable agents require
    // the host to inject a concrete connection for their capabilities.
    agent.supports_connections && !agent_id.eq_ignore_ascii_case("http")
}

fn is_condition_input(
    agent_id: &str,
    _capability_id: &str,
    field_name: &str,
    type_name: &str,
) -> bool {
    type_name.contains("ConditionExpression")
        || (runtara_dsl::agent_meta::canonical_agent_id(agent_id) == "object-model"
            && field_name == "condition")
}

fn validate_condition_input_mapping(
    step_id: &str,
    field_name: &str,
    value: &MappingValue,
    result: &mut ValidationResult,
) {
    match value {
        MappingValue::Immediate(imm) => {
            let path = format!("inputMapping.{}.value", field_name);
            match serde_json::from_value::<runtara_dsl::ConditionExpression>(imm.value.clone()) {
                Ok(condition) => {
                    validate_agent_condition_expression(
                        step_id,
                        field_name,
                        &path,
                        &condition,
                        result,
                    );
                }
                Err(err) => result.errors.push(ValidationError::InvalidConditionShape {
                    step_id: step_id.to_string(),
                    field_name: field_name.to_string(),
                    path,
                    message: format!(
                        "expected ConditionExpression JSON with top-level `type` (`operation` or `value`); deserializer reported: {}",
                        err
                    ),
                }),
            }
        }
        MappingValue::Composite(_) => result.errors.push(ValidationError::InvalidConditionShape {
            step_id: step_id.to_string(),
            field_name: field_name.to_string(),
            path: format!("inputMapping.{}", field_name),
            message: "do not wrap a condition in `valueType: \"composite\"`; use `valueType: \"immediate\"` with a ConditionExpression object, and use bare MappingValue objects for each argument".to_string(),
        }),
        MappingValue::Reference(_) | MappingValue::Template(_) => {
            // A whole condition may be supplied at runtime. Its shape cannot be
            // validated statically because the referenced/template value is not
            // available in the graph.
        }
    }
}

fn validate_agent_condition_expression(
    step_id: &str,
    field_name: &str,
    path: &str,
    expr: &runtara_dsl::ConditionExpression,
    result: &mut ValidationResult,
) {
    match expr {
        runtara_dsl::ConditionExpression::Operation(op) => {
            use runtara_dsl::ConditionOperator;

            match op.op {
                ConditionOperator::And | ConditionOperator::Or => {
                    if op.arguments.is_empty() {
                        result.errors.push(ValidationError::InvalidConditionShape {
                            step_id: step_id.to_string(),
                            field_name: field_name.to_string(),
                            path: format!("{path}.arguments"),
                            message: format!("{:?} requires at least one nested condition", op.op),
                        });
                    }
                    for (index, arg) in op.arguments.iter().enumerate() {
                        let arg_path = format!("{path}.arguments[{index}]");
                        match arg {
                            runtara_dsl::ConditionArgument::Expression(nested) => {
                                validate_agent_condition_expression(
                                    step_id, field_name, &arg_path, nested, result,
                                );
                            }
                            runtara_dsl::ConditionArgument::Value(_) => {
                                result.errors.push(ValidationError::InvalidConditionShape {
                                    step_id: step_id.to_string(),
                                    field_name: field_name.to_string(),
                                    path: arg_path,
                                    message: "AND/OR arguments must be nested ConditionExpression objects, not MappingValue arguments".to_string(),
                                });
                            }
                        }
                    }
                }
                ConditionOperator::Not => {
                    if op.arguments.len() != 1 {
                        result.errors.push(ValidationError::InvalidConditionShape {
                            step_id: step_id.to_string(),
                            field_name: field_name.to_string(),
                            path: format!("{path}.arguments"),
                            message: "NOT requires exactly one nested condition".to_string(),
                        });
                    }
                    if let Some(arg) = op.arguments.first() {
                        let arg_path = format!("{path}.arguments[0]");
                        match arg {
                            runtara_dsl::ConditionArgument::Expression(nested) => {
                                validate_agent_condition_expression(
                                    step_id, field_name, &arg_path, nested, result,
                                );
                            }
                            runtara_dsl::ConditionArgument::Value(_) => {
                                result.errors.push(ValidationError::InvalidConditionShape {
                                    step_id: step_id.to_string(),
                                    field_name: field_name.to_string(),
                                    path: arg_path,
                                    message:
                                        "NOT argument must be a nested ConditionExpression object"
                                            .to_string(),
                                });
                            }
                        }
                    }
                }
                ConditionOperator::Length => {
                    result.errors.push(ValidationError::InvalidConditionShape {
                        step_id: step_id.to_string(),
                        field_name: field_name.to_string(),
                        path: path.to_string(),
                        message: "LENGTH is a workflow runtime operator and is not supported by object-model condition inputs".to_string(),
                    });
                }
                _ => {
                    validate_field_condition_operation(step_id, field_name, path, op, result);
                }
            }
        }
        runtara_dsl::ConditionExpression::Value(value) => {
            validate_condition_field_mapping(
                step_id,
                field_name,
                path,
                value,
                "top-level value condition must name a field with `valueType:\"reference\"` or an immediate string",
                result,
            );
        }
    }
}

fn validate_field_condition_operation(
    step_id: &str,
    field_name: &str,
    path: &str,
    op: &runtara_dsl::ConditionOperation,
    result: &mut ValidationResult,
) {
    use runtara_dsl::ConditionOperator;

    let expected = match op.op {
        ConditionOperator::IsDefined
        | ConditionOperator::IsEmpty
        | ConditionOperator::IsNotEmpty => 1,
        ConditionOperator::SimilarityGte
        | ConditionOperator::CosineDistanceLte
        | ConditionOperator::L2DistanceLte => 3,
        ConditionOperator::Eq
        | ConditionOperator::Ne
        | ConditionOperator::Gt
        | ConditionOperator::Gte
        | ConditionOperator::Lt
        | ConditionOperator::Lte
        | ConditionOperator::StartsWith
        | ConditionOperator::EndsWith
        | ConditionOperator::Contains
        | ConditionOperator::In
        | ConditionOperator::NotIn
        | ConditionOperator::Match => 2,
        ConditionOperator::And
        | ConditionOperator::Or
        | ConditionOperator::Not
        | ConditionOperator::Length => {
            return;
        }
    };

    if op.arguments.len() != expected {
        result.errors.push(ValidationError::InvalidConditionShape {
            step_id: step_id.to_string(),
            field_name: field_name.to_string(),
            path: format!("{path}.arguments"),
            message: format!("{:?} requires exactly {expected} argument(s)", op.op),
        });
    }

    if let Some(first_arg) = op.arguments.first() {
        let arg_path = format!("{path}.arguments[0]");
        match first_arg {
            runtara_dsl::ConditionArgument::Value(value) => {
                validate_condition_field_mapping(
                    step_id,
                    field_name,
                    &arg_path,
                    value,
                    "first argument must be a field name: use bare `{ \"valueType\": \"reference\", \"value\": \"field_name\" }` or `{ \"valueType\": \"immediate\", \"value\": \"field_name\" }`",
                    result,
                );
            }
            runtara_dsl::ConditionArgument::Expression(_) => {
                result.errors.push(ValidationError::InvalidConditionShape {
                    step_id: step_id.to_string(),
                    field_name: field_name.to_string(),
                    path: arg_path,
                    message: "first argument must be a field name, not a nested condition"
                        .to_string(),
                });
            }
        }
    }

    for (index, arg) in op.arguments.iter().enumerate().skip(1) {
        validate_non_field_condition_argument(
            step_id,
            field_name,
            &format!("{path}.arguments[{index}]"),
            arg,
            result,
        );
    }
}

fn validate_condition_field_mapping(
    step_id: &str,
    field_name: &str,
    path: &str,
    value: &MappingValue,
    base_message: &str,
    result: &mut ValidationResult,
) {
    let invalid = match value {
        MappingValue::Reference(r) => validate_condition_field_name(&r.value)
            .err()
            .map(|reason| format!("{base_message}; {reason}")),
        MappingValue::Immediate(imm) => {
            if let Some(field) = imm.value.as_str() {
                validate_condition_field_name(field)
                    .err()
                    .map(|reason| format!("{base_message}; {reason}"))
            } else if looks_like_mapping_value_envelope(&imm.value) {
                Some("deprecated wrapping: do not use `{ valueType:\"immediate\", value:{ valueType:\"reference\", ... } }`; put the reference object directly in the argument slot".to_string())
            } else {
                Some(format!(
                    "{base_message}; immediate field arguments must contain a string"
                ))
            }
        }
        MappingValue::Composite(_) => Some(format!(
            "{base_message}; composite-wrapped condition arguments are not accepted"
        )),
        MappingValue::Template(_) => Some(format!(
            "{base_message}; template field names are not accepted"
        )),
    };

    if let Some(message) = invalid {
        result.errors.push(ValidationError::InvalidConditionShape {
            step_id: step_id.to_string(),
            field_name: field_name.to_string(),
            path: path.to_string(),
            message,
        });
    }
}

fn validate_non_field_condition_argument(
    step_id: &str,
    field_name: &str,
    path: &str,
    arg: &runtara_dsl::ConditionArgument,
    result: &mut ValidationResult,
) {
    match arg {
        runtara_dsl::ConditionArgument::Expression(nested) => {
            validate_agent_condition_expression(step_id, field_name, path, nested, result);
        }
        runtara_dsl::ConditionArgument::Value(MappingValue::Immediate(imm))
            if looks_like_mapping_value_envelope(&imm.value) =>
        {
            result.errors.push(ValidationError::InvalidConditionShape {
                step_id: step_id.to_string(),
                field_name: field_name.to_string(),
                path: path.to_string(),
                message: "deprecated wrapping: do not nest a MappingValue inside `valueType:\"immediate\"`; use the bare reference/immediate/template object directly in the argument slot".to_string(),
            });
        }
        runtara_dsl::ConditionArgument::Value(MappingValue::Composite(_)) => {
            result.errors.push(ValidationError::InvalidConditionShape {
                step_id: step_id.to_string(),
                field_name: field_name.to_string(),
                path: path.to_string(),
                message: "composite-wrapped condition arguments are not accepted; use immediate arrays/objects for literals or bare references for runtime values".to_string(),
            });
        }
        runtara_dsl::ConditionArgument::Value(_) => {}
    }
}

fn validate_condition_field_name(field: &str) -> Result<(), String> {
    if field.is_empty() {
        return Err("field name cannot be empty".to_string());
    }
    if !field
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err("field name may only contain letters, digits, `_`, and `-`".to_string());
    }
    Ok(())
}

fn looks_like_mapping_value_envelope(value: &serde_json::Value) -> bool {
    value
        .get("valueType")
        .and_then(|v| v.as_str())
        .is_some_and(|value_type| {
            matches!(
                value_type,
                "reference" | "immediate" | "composite" | "template"
            )
        })
}

// ============================================================================
// Phase 4: Configuration Validation
// ============================================================================

// Thresholds for configuration warnings
const MAX_RETRY_RECOMMENDED: u32 = 50;
const MAX_RETRY_DELAY_MS: u64 = 3_600_000; // 1 hour
const MAX_ITERATIONS_RECOMMENDED: u32 = 10_000;
const MAX_TIMEOUT_MS: u64 = 3_600_000; // 1 hour

/// Most distinct runs one WaitForInstances step may wait on.
pub const MAX_WAIT_FOR_INSTANCES_TARGETS: usize = 1000;

/// E133: literal `instanceIds` must be a non-empty array of non-empty string
/// ids with at most [`MAX_WAIT_FOR_INSTANCES_TARGETS`] distinct ones, and a
/// literal `timeoutMs` a positive integer. References are checked when the
/// step runs.
fn validate_wait_for_instances_config(
    step_id: &str,
    wait: &runtara_dsl::WaitForInstancesStep,
    result: &mut ValidationResult,
) {
    let mut invalid = |field: &str, message: String| {
        result
            .errors
            .push(ValidationError::InvalidWaitForInstancesConfig {
                step_id: step_id.to_string(),
                field: field.to_string(),
                message,
            });
    };
    if let MappingValue::Immediate(immediate) = &wait.instance_ids {
        match immediate.value.as_array() {
            None => invalid(
                "instanceIds",
                "must be an array of instance ids".to_string(),
            ),
            Some(ids) if ids.is_empty() => invalid(
                "instanceIds",
                "names no runs; a wait needs at least one".to_string(),
            ),
            Some(ids) => {
                let mut distinct = HashSet::new();
                for id in ids {
                    match id.as_str() {
                        Some(id) if !id.trim().is_empty() => {
                            distinct.insert(id);
                        }
                        _ => {
                            invalid(
                                "instanceIds",
                                "must hold only non-empty string ids".to_string(),
                            );
                            return;
                        }
                    }
                }
                if distinct.len() > MAX_WAIT_FOR_INSTANCES_TARGETS {
                    invalid(
                        "instanceIds",
                        format!(
                            "names {} distinct runs; a wait names at most {}",
                            distinct.len(),
                            MAX_WAIT_FOR_INSTANCES_TARGETS
                        ),
                    );
                }
            }
        }
    }
    if let Some(MappingValue::Immediate(immediate)) = &wait.timeout_ms
        && !immediate.value.as_u64().is_some_and(|ms| ms > 0)
    {
        invalid(
            "timeoutMs",
            "must be a positive integer number of milliseconds".to_string(),
        );
    }
}

fn validate_configuration(graph: &ExecutionGraph, result: &mut ValidationResult) {
    for (step_id, step) in &graph.steps {
        if let Some(max_retries) = crate::retry_budget::step_max_retries(step)
            && max_retries > crate::retry_budget::MAX_RETRIES
        {
            result.errors.push(ValidationError::RetryCountOverflow {
                step_id: step_id.clone(),
                max_retries,
            });
        }
        match step {
            Step::WaitForInstances(wait) => {
                validate_wait_for_instances_config(step_id, wait, result);
            }
            Step::AiAgent(ai_step) => {
                // Retry hygiene applies to LLM calls too (each retry re-bills).
                if let Some(config) = ai_step.config.as_ref() {
                    if let Some(max_retries) = config.max_retries
                        && max_retries > MAX_RETRY_RECOMMENDED
                    {
                        result.warnings.push(ValidationWarning::HighRetryCount {
                            step_id: step_id.clone(),
                            max_retries,
                            recommended_max: MAX_RETRY_RECOMMENDED,
                        });
                    }
                    if let Some(retry_delay) = config.retry_delay
                        && retry_delay > MAX_RETRY_DELAY_MS
                    {
                        result.warnings.push(ValidationWarning::LongRetryDelay {
                            step_id: step_id.clone(),
                            retry_delay_ms: retry_delay,
                            recommended_max_ms: MAX_RETRY_DELAY_MS,
                        });
                    }
                }
            }
            Step::Agent(agent_step) => {
                // Check retry count
                if let Some(max_retries) = agent_step.max_retries
                    && max_retries > MAX_RETRY_RECOMMENDED
                {
                    result.warnings.push(ValidationWarning::HighRetryCount {
                        step_id: step_id.clone(),
                        max_retries,
                        recommended_max: MAX_RETRY_RECOMMENDED,
                    });
                }

                // Check retry delay
                if let Some(retry_delay) = agent_step.retry_delay
                    && retry_delay > MAX_RETRY_DELAY_MS
                {
                    result.warnings.push(ValidationWarning::LongRetryDelay {
                        step_id: step_id.clone(),
                        retry_delay_ms: retry_delay,
                        recommended_max_ms: MAX_RETRY_DELAY_MS,
                    });
                }
            }

            Step::Split(split_step) => {
                if let Some(config) = &split_step.config {
                    // W073: parallelism is a request, not a guarantee — only
                    // eligible shapes get a concurrent window and everything
                    // else silently runs sequentially. The advisory states the
                    // rule rather than judging this step, because eligibility
                    // is decided by the emitter (see `split_parallel.rs`).
                    // parallelism=1 matches actual behavior, so only other
                    // values (0 = "unlimited", >1) warn. `sequential` also
                    // matches actual behavior and never warns.
                    if config.sequential == Some(true)
                        && let Some(parallelism) = config.parallelism
                        && parallelism != 1
                    {
                        // W087: sequential forces a window of one.
                        result.warnings.push(
                            ValidationWarning::SplitSequentialOverridesParallelism {
                                step_id: step_id.clone(),
                                parallelism,
                            },
                        );
                    } else if let Some(parallelism) = config.parallelism
                        && parallelism != 1
                    {
                        result
                            .warnings
                            .push(ValidationWarning::SplitParallelismIgnored {
                                step_id: step_id.clone(),
                                parallelism,
                            });
                    }

                    // Check retry count
                    if let Some(max_retries) = config.max_retries
                        && max_retries > MAX_RETRY_RECOMMENDED
                    {
                        result.warnings.push(ValidationWarning::HighRetryCount {
                            step_id: step_id.clone(),
                            max_retries,
                            recommended_max: MAX_RETRY_RECOMMENDED,
                        });
                    }

                    // Check timeout
                    if let Some(timeout) = config.timeout
                        && timeout > MAX_TIMEOUT_MS
                    {
                        result.warnings.push(ValidationWarning::LongTimeout {
                            step_id: step_id.clone(),
                            timeout_ms: timeout,
                            recommended_max_ms: MAX_TIMEOUT_MS,
                        });
                    }
                }

                // Recursively validate subgraph
                result.in_subgraph(&split_step.id, |result| {
                    validate_configuration(&split_step.subgraph, result)
                });
            }

            Step::While(while_step) => {
                if let Some(config) = &while_step.config {
                    // Check max iterations
                    if let Some(max_iterations) = config.max_iterations
                        && max_iterations > MAX_ITERATIONS_RECOMMENDED
                    {
                        result.warnings.push(ValidationWarning::HighMaxIterations {
                            step_id: step_id.clone(),
                            max_iterations,
                            recommended_max: MAX_ITERATIONS_RECOMMENDED,
                        });
                    }

                    // Check timeout
                    if let Some(timeout) = config.timeout
                        && timeout > MAX_TIMEOUT_MS
                    {
                        result.warnings.push(ValidationWarning::LongTimeout {
                            step_id: step_id.clone(),
                            timeout_ms: timeout,
                            recommended_max_ms: MAX_TIMEOUT_MS,
                        });
                    }
                }

                // Recursively validate subgraph
                result.in_subgraph(&while_step.id, |result| {
                    validate_configuration(&while_step.subgraph, result)
                });
            }

            Step::EmbedWorkflow(start_step) => {
                // Check retry count
                if let Some(max_retries) = start_step.max_retries
                    && max_retries > MAX_RETRY_RECOMMENDED
                {
                    result.warnings.push(ValidationWarning::HighRetryCount {
                        step_id: step_id.clone(),
                        max_retries,
                        recommended_max: MAX_RETRY_RECOMMENDED,
                    });
                }

                // Check retry delay
                if let Some(retry_delay) = start_step.retry_delay
                    && retry_delay > MAX_RETRY_DELAY_MS
                {
                    result.warnings.push(ValidationWarning::LongRetryDelay {
                        step_id: step_id.clone(),
                        retry_delay_ms: retry_delay,
                        recommended_max_ms: MAX_RETRY_DELAY_MS,
                    });
                }
            }

            Step::WaitForSignal(wait) => {
                if let Some(on_wait) = &wait.on_wait {
                    result.in_subgraph(&wait.id, |result| validate_configuration(on_wait, result));
                }
            }
            _ => {}
        }
    }
}

// ============================================================================
// Phase 5: Child Workflow Validation
// ============================================================================

fn validate_child_workflows(graph: &ExecutionGraph, result: &mut ValidationResult) {
    for (step_id, step) in &graph.steps {
        if let Step::EmbedWorkflow(start_step) = step {
            // Validate version format
            match &start_step.child_version {
                runtara_dsl::ChildVersion::Latest(s) => {
                    let s_lower = s.to_lowercase();
                    if s_lower != "latest" && s_lower != "current" {
                        result.errors.push(ValidationError::InvalidChildVersion {
                            step_id: step_id.clone(),
                            child_workflow_id: start_step.child_workflow_id.clone(),
                            version: s.clone(),
                            reason: "must be 'latest', 'current', or a version number".to_string(),
                        });
                    }
                }
                runtara_dsl::ChildVersion::Specific(n) => {
                    if *n < 1 {
                        result.errors.push(ValidationError::InvalidChildVersion {
                            step_id: step_id.clone(),
                            child_workflow_id: start_step.child_workflow_id.clone(),
                            version: n.to_string(),
                            reason: "version number must be positive".to_string(),
                        });
                    }
                }
            }
        }
    }

    // Recursively validate subgraphs
    for step in graph.steps.values() {
        match step {
            Step::Split(split_step) => {
                result.in_subgraph(&split_step.id, |result| {
                    validate_child_workflows(&split_step.subgraph, result)
                });
            }
            Step::While(while_step) => {
                result.in_subgraph(&while_step.id, |result| {
                    validate_child_workflows(&while_step.subgraph, result)
                });
            }
            _ => {}
        }
    }
}

// ============================================================================
// Phase 8: Step Name Validation
// ============================================================================

/// Validate that step names are unique across the workflow.
fn validate_step_names(graph: &ExecutionGraph, result: &mut ValidationResult) {
    let mut name_to_steps: HashMap<String, Vec<(String, Vec<String>)>> = HashMap::new();

    // Collect all step names recursively
    collect_step_names(graph, &mut Vec::new(), &mut name_to_steps);

    // One error per step sharing a name, in that step's own body and naming
    // it first: the steps may sit in different bodies, and a step id may
    // repeat across bodies, so a single error could not point at each one.
    let mut duplicates: Vec<_> = name_to_steps
        .into_iter()
        .filter(|(_, steps)| steps.len() > 1)
        .collect();
    duplicates.sort_by(|(a, _), (b, _)| a.cmp(b));
    for (name, steps) in duplicates {
        for (index, (step_id, graph_path)) in steps.iter().enumerate() {
            let mut step_ids = vec![step_id.clone()];
            step_ids.extend(
                steps
                    .iter()
                    .enumerate()
                    .filter(|(other, _)| *other != index)
                    .map(|(_, (other_id, _))| other_id.clone()),
            );
            result.at_relative_path(graph_path, |result| {
                result.errors.push(ValidationError::DuplicateStepName {
                    name: name.clone(),
                    step_ids,
                });
            });
        }
    }
}

/// Recursively collect step names into the map, with each step's body path.
/// Skips EmbedWorkflow subgraphs as they have their own namespace.
fn collect_step_names(
    graph: &ExecutionGraph,
    graph_path: &mut Vec<String>,
    name_to_steps: &mut HashMap<String, Vec<(String, Vec<String>)>>,
) {
    for (step_id, step) in &graph.steps {
        // Get the step name (if any)
        let name = match step {
            Step::Agent(s) => s.name.as_ref(),
            Step::Finish(s) => s.name.as_ref(),
            Step::Conditional(s) => s.name.as_ref(),
            Step::Split(s) => s.name.as_ref(),
            Step::Switch(s) => s.name.as_ref(),
            Step::EmbedWorkflow(s) => s.name.as_ref(),
            Step::While(s) => s.name.as_ref(),
            Step::Log(s) => s.name.as_ref(),
            Step::Error(s) => s.name.as_ref(),
            Step::Filter(s) => s.name.as_ref(),
            Step::GroupBy(s) => s.name.as_ref(),
            Step::Delay(s) => s.name.as_ref(),
            Step::WaitForSignal(s) => s.name.as_ref(),
            Step::WaitForInstances(s) => s.name.as_ref(),
            Step::SetState(s) => s.name.as_ref(),
            Step::GetState(s) => s.name.as_ref(),
            Step::AiAgent(s) => s.name.as_ref(),
        };

        if let Some(name) = name {
            name_to_steps
                .entry(name.clone())
                .or_default()
                .push((step_id.clone(), graph_path.clone()));
        }

        // Recursively collect from subgraphs
        // NOTE: EmbedWorkflow steps do NOT have subgraphs in runtara_dsl,
        // they reference child workflows by ID. So we only recurse into Split/While.
        let body = match step {
            Step::Split(split_step) => Some(&split_step.subgraph),
            Step::While(while_step) => Some(&while_step.subgraph),
            _ => None,
        };
        if let Some(body) = body {
            graph_path.push(step_id.clone());
            collect_step_names(body, graph_path, name_to_steps);
            graph_path.pop();
        }
    }
}

// ============================================================================
// Phase 10: Edge Condition Validation
// ============================================================================

/// Validate edge conditions for proper priority uniqueness and default edge rules.
///
/// Rules:
/// - Conditional edges from the same step (with the same label) must have unique priorities
/// - At most one edge without a condition is allowed per (from_step, label) pair
/// - Edges without conditions and without labels work in parallel (no validation needed)
/// - Conditional step outgoing edges must be unconditioned `true`/`false` branches
fn validate_edge_conditions(graph: &ExecutionGraph, result: &mut ValidationResult) {
    validate_edge_conditions_recursive(graph, result);
    validate_edge_shapes(graph, result);
    validate_delay_durability(graph, true, result);
    validate_static_step_values(graph, result);
    validate_on_error_nesting(graph, result);
    validate_variable_types(graph, result);
    validate_field_conditions(graph, result);
    validate_unresolved_immediate_references(graph, result);
}

/// E027: workflow conditions must not use operators that only exist for
/// object-model query conditions (`SIMILARITY_GTE`, `MATCH`,
/// `COSINE_DISTANCE_LTE`, `L2_DISTANCE_LTE`). Those are evaluated server-side
/// inside an object-model query; the workflow runtime has no evaluator for
/// them, so a Conditional/While/Filter/edge condition using one can never
/// hold. Checks step conditions and executionPlan edge conditions (including
/// `onError` edges), recursing into Split/While subgraphs and WaitForSignal
/// `onWait` graphs. Object-model query conditions travel inside agent
/// `inputMapping` values and are deliberately NOT visited here.
fn validate_condition_operators(graph: &ExecutionGraph, result: &mut ValidationResult) {
    for (step_id, step) in &graph.steps {
        match step {
            Step::Conditional(conditional) => check_condition_expression_operators(
                step_id,
                "condition",
                &conditional.condition,
                result,
            ),
            Step::Filter(filter) => check_condition_expression_operators(
                step_id,
                "condition",
                &filter.config.condition,
                result,
            ),
            Step::While(while_step) => {
                check_condition_expression_operators(
                    step_id,
                    "condition",
                    &while_step.condition,
                    result,
                );
                result.in_subgraph(&while_step.id, |result| {
                    validate_condition_operators(&while_step.subgraph, result)
                });
            }
            Step::Split(split) => result.in_subgraph(&split.id, |result| {
                validate_condition_operators(&split.subgraph, result)
            }),
            Step::WaitForSignal(wait) => {
                if let Some(on_wait) = &wait.on_wait {
                    result.in_subgraph(&wait.id, |result| {
                        validate_condition_operators(on_wait, result)
                    });
                }
            }
            _ => {}
        }
    }

    for edge in &graph.execution_plan {
        if let Some(condition) = &edge.condition {
            let location = match edge.label.as_deref() {
                Some("onError") => format!("the onError edge to '{}'", edge.to_step),
                _ => format!("the edge to '{}'", edge.to_step),
            };
            check_condition_expression_operators(&edge.from_step, &location, condition, result);
        }
    }
}

fn check_condition_expression_operators(
    step_id: &str,
    location: &str,
    expr: &runtara_dsl::ConditionExpression,
    result: &mut ValidationResult,
) {
    match expr {
        runtara_dsl::ConditionExpression::Operation(operation) => {
            if let Some(operator) = query_only_operator_name(&operation.op) {
                result
                    .errors
                    .push(ValidationError::QueryOnlyConditionOperator {
                        step_id: step_id.to_string(),
                        location: location.to_string(),
                        operator: operator.to_string(),
                    });
            }
            for argument in &operation.arguments {
                if let runtara_dsl::ConditionArgument::Expression(nested) = argument {
                    check_condition_expression_operators(step_id, location, nested, result);
                }
            }
        }
        runtara_dsl::ConditionExpression::Value(_) => {}
    }
}

fn query_only_operator_name(op: &runtara_dsl::ConditionOperator) -> Option<&'static str> {
    use runtara_dsl::ConditionOperator;
    match op {
        ConditionOperator::SimilarityGte => Some("SIMILARITY_GTE"),
        ConditionOperator::Match => Some("MATCH"),
        ConditionOperator::CosineDistanceLte => Some("COSINE_DISTANCE_LTE"),
        ConditionOperator::L2DistanceLte => Some("L2_DISTANCE_LTE"),
        _ => None,
    }
}

/// W040: a step has both a normal-flow edge and an `onError` edge to the SAME
/// target. The pair is redundant (the step continues to the target whether it
/// succeeds or fails) and is almost always an authoring artifact. Emitted as a
/// warning, not an error — the compiler accepts it (the inert handler-step
/// onError is lowered as dead). Recurses into Split / While subgraphs.
fn validate_duplicate_target_edges(graph: &ExecutionGraph, result: &mut ValidationResult) {
    let mut pairs: std::collections::BTreeMap<(String, String), Vec<String>> =
        std::collections::BTreeMap::new();
    for edge in &graph.execution_plan {
        // Dangling edges are reported by E014; ignore them here.
        if !graph.steps.contains_key(&edge.from_step) || !graph.steps.contains_key(&edge.to_step) {
            continue;
        }
        let label = match edge.label.as_deref() {
            None | Some("") | Some("next") => "next".to_string(),
            Some(other) => other.to_string(),
        };
        pairs
            .entry((edge.from_step.clone(), edge.to_step.clone()))
            .or_default()
            .push(label);
    }
    for ((from_step, to_step), mut labels) in pairs {
        let has_normal = labels.iter().any(|l| l == "next");
        let has_on_error = labels.iter().any(|l| l == "onError");
        if has_normal && has_on_error {
            labels.sort();
            labels.dedup();
            result
                .warnings
                .push(ValidationWarning::DuplicateEdgeToTarget {
                    from_step,
                    to_step,
                    labels,
                });
        }
    }

    for step in graph.steps.values() {
        match step {
            Step::Split(split_step) => result.in_subgraph(&split_step.id, |result| {
                validate_duplicate_target_edges(&split_step.subgraph, result)
            }),
            Step::While(while_step) => result.in_subgraph(&while_step.id, |result| {
                validate_duplicate_target_edges(&while_step.subgraph, result)
            }),
            _ => {}
        }
    }
}

/// E014: every executionPlan edge endpoint (`fromStep` / `toStep`) must name a
/// step present in `steps`. A dangling edge otherwise passes validation and only
/// fails at compile, where the direct gate's coverage invariant turns it into an
/// `execution-plan-routing` cascade across every step. Recurses into Split /
/// While subgraphs (mirrors `validate_edge_conditions_recursive`).
fn validate_edge_endpoints(graph: &ExecutionGraph, result: &mut ValidationResult) {
    let mut available: Vec<String> = graph.steps.keys().cloned().collect();
    available.sort();
    for edge in &graph.execution_plan {
        if !graph.steps.contains_key(&edge.from_step) {
            result
                .errors
                .push(ValidationError::EdgeReferencesUnknownStep {
                    from_step: edge.from_step.clone(),
                    to_step: edge.to_step.clone(),
                    endpoint: "fromStep".to_string(),
                    missing_step: edge.from_step.clone(),
                    label: edge.label.clone(),
                    available_steps: available.clone(),
                });
        }
        if !graph.steps.contains_key(&edge.to_step) {
            result
                .errors
                .push(ValidationError::EdgeReferencesUnknownStep {
                    from_step: edge.from_step.clone(),
                    to_step: edge.to_step.clone(),
                    endpoint: "toStep".to_string(),
                    missing_step: edge.to_step.clone(),
                    label: edge.label.clone(),
                    available_steps: available.clone(),
                });
        }
    }

    for step in graph.steps.values() {
        match step {
            Step::Split(split_step) => result.in_subgraph(&split_step.id, |result| {
                validate_edge_endpoints(&split_step.subgraph, result)
            }),
            Step::While(while_step) => result.in_subgraph(&while_step.id, |result| {
                validate_edge_endpoints(&while_step.subgraph, result)
            }),
            _ => {}
        }
    }
}

fn validate_edge_conditions_recursive(graph: &ExecutionGraph, result: &mut ValidationResult) {
    validate_conditional_branch_edges(graph, result);

    // Group edges by (from_step, label)
    let mut edges_by_from_label: HashMap<
        (String, Option<String>),
        Vec<&runtara_dsl::ExecutionPlanEdge>,
    > = HashMap::new();

    for edge in &graph.execution_plan {
        // Normalize "next" label to None — "next" is a reserved label meaning
        // "continue to next step" and is semantically equivalent to no label.
        let normalized_label = match edge.label.as_deref() {
            Some("next") => None,
            other => other.map(|s| s.to_string()),
        };
        let key = (edge.from_step.clone(), normalized_label);
        edges_by_from_label.entry(key).or_default().push(edge);
    }

    // Validate each group
    for ((from_step, label), edges) in edges_by_from_label {
        // Skip groups with only one edge - no conflicts possible
        if edges.len() <= 1 {
            continue;
        }

        // Special case: Conditional step uses true/false labels which are mutually exclusive
        // Check if this is a Conditional step
        if let Some(step) = graph.steps.get(&from_step)
            && matches!(step, Step::Conditional(_))
        {
            // Conditional branch labels are exclusive and codegen follows a single
            // target for each label.
            if matches!(label.as_deref(), Some("true") | Some("false")) {
                result.errors.push(ValidationError::MultipleDefaultEdges {
                    from_step: from_step.clone(),
                    label: label.clone(),
                    targets: edges.iter().map(|e| e.to_step.clone()).collect(),
                });
            }
            continue;
        }

        // Separate edges with conditions from those without
        let (conditional_edges, default_edges): (Vec<_>, Vec<_>) =
            edges.into_iter().partition(|e| e.condition.is_some());

        // Check for multiple default edges (edges without conditions)
        // Only applies when there are conditional edges OR when edges have a label (like onError)
        if default_edges.len() > 1 && (label.is_some() || !conditional_edges.is_empty()) {
            result.errors.push(ValidationError::MultipleDefaultEdges {
                from_step: from_step.clone(),
                label: label.clone(),
                targets: default_edges.iter().map(|e| e.to_step.clone()).collect(),
            });
        }

        // Genuine parallel fan-out: an unlabeled step with 2+ unconditional
        // successors and no conditional edges. All branches execute, so they must
        // re-converge at a single merge point — otherwise the parallel branches
        // terminate independently and the workflow has more than one exit (an
        // ambiguous result). Conditional/Switch branches are exclusive and so are
        // exempt; a re-joining diamond (e.g. fan-out that rejoins at a Finish) is
        // allowed.
        if label.is_none() && conditional_edges.is_empty() && default_edges.len() > 1 {
            let branch_starts: Vec<String> =
                default_edges.iter().map(|e| e.to_step.clone()).collect();
            if !parallel_branches_reconverge(graph, &branch_starts) {
                result.errors.push(ValidationError::ParallelFanoutNoMerge {
                    from_step: from_step.clone(),
                    targets: branch_starts,
                });
            }
        }

        // Check for duplicate priorities among conditional edges
        if conditional_edges.len() > 1 {
            let mut priorities_to_targets: HashMap<i32, Vec<String>> = HashMap::new();

            for edge in conditional_edges {
                let priority = edge.priority.unwrap_or(0);
                priorities_to_targets
                    .entry(priority)
                    .or_default()
                    .push(edge.to_step.clone());
            }

            for (priority, targets) in priorities_to_targets {
                if targets.len() > 1 {
                    result.errors.push(ValidationError::DuplicateEdgePriority {
                        from_step: from_step.clone(),
                        label: label.clone(),
                        priority,
                        duplicate_targets: targets,
                    });
                }
            }
        }
    }

    // Recursively validate subgraphs
    for step in graph.steps.values() {
        match step {
            Step::Split(split_step) => {
                result.in_subgraph(&split_step.id, |result| {
                    validate_edge_conditions_recursive(&split_step.subgraph, result)
                });
            }
            Step::While(while_step) => {
                result.in_subgraph(&while_step.id, |result| {
                    validate_edge_conditions_recursive(&while_step.subgraph, result)
                });
            }
            _ => {}
        }
    }
}

fn validate_conditional_branch_edges(graph: &ExecutionGraph, result: &mut ValidationResult) {
    for edge in &graph.execution_plan {
        let Some(step) = graph.steps.get(&edge.from_step) else {
            continue;
        };
        if !matches!(step, Step::Conditional(_)) {
            continue;
        }

        let label = edge.label.as_deref();
        let reason = if !matches!(label, Some("true") | Some("false")) {
            Some(
                "Conditional steps route only through edges labeled 'true' or 'false'; put the predicate in the step.condition, not in edge.condition.".to_string(),
            )
        } else if edge.condition.is_some() {
            Some(
                "Conditional true/false branch edges must not define edge.condition; the step.condition chooses the branch.".to_string(),
            )
        } else if edge.priority.is_some() {
            Some(
                "Conditional true/false branch edges must not define priority; branch labels are mutually exclusive.".to_string(),
            )
        } else {
            None
        };

        if let Some(reason) = reason {
            result.errors.push(ValidationError::InvalidConditionalEdge {
                from_step: edge.from_step.clone(),
                to_step: edge.to_step.clone(),
                label: edge.label.clone(),
                reason,
            });
        }
    }
}

// ============================================================================
// Helper Functions
// ============================================================================

/// Check if an immediate value's type is compatible with the expected field type.
/// Returns Some(ValidationError::TypeMismatch) if incompatible, None if compatible.
fn check_type_compatibility(
    step_id: &str,
    field_name: &str,
    expected_type: &str,
    actual_value: &serde_json::Value,
) -> Option<ValidationError> {
    // Normalize the expected type to lowercase for matching
    let expected_lower = expected_type.to_lowercase();

    let is_compatible = match expected_lower.as_str() {
        "any" => true, // "any" type accepts any JSON value
        "string" => actual_value.is_string(),
        "integer" | "int" | "i32" | "i64" | "u32" | "u64" | "isize" | "usize" => {
            actual_value.is_i64() || actual_value.is_u64()
        }
        "number" | "float" | "f32" | "f64" => actual_value.is_number(),
        "boolean" | "bool" => actual_value.is_boolean(),
        "array" => actual_value.is_array(),
        "object" => actual_value.is_object(),
        // For complex types like Vec<T>, HashMap<K,V>, Option<T>, Value, etc. - allow any value
        _ if expected_lower.starts_with("vec<")
            || expected_lower.starts_with("hashmap<")
            || expected_lower.starts_with("option<")
            || expected_lower == "value"
            || expected_lower == "json" =>
        {
            true
        }
        // Unknown types - skip validation (allow any value)
        _ => true,
    };

    if is_compatible {
        None
    } else {
        let actual_type = get_json_type_name(actual_value);
        Some(ValidationError::TypeMismatch {
            step_id: step_id.to_string(),
            field_name: field_name.to_string(),
            expected_type: expected_type.to_string(),
            actual_type,
        })
    }
}

/// Get a human-readable name for a JSON value's type.
fn get_json_type_name(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => "null".to_string(),
        serde_json::Value::Bool(_) => "boolean".to_string(),
        serde_json::Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                "integer".to_string()
            } else {
                "number".to_string()
            }
        }
        serde_json::Value::String(_) => "string".to_string(),
        serde_json::Value::Array(_) => "array".to_string(),
        serde_json::Value::Object(_) => "object".to_string(),
    }
}

/// Recursively extract all step IDs from a MappingValue, including nested Composites.
fn extract_step_ids_from_mapping_value(value: &MappingValue) -> Vec<String> {
    let mut step_ids = Vec::new();
    match value {
        MappingValue::Reference(ref_value) => {
            if let Some(step_id) = ordered_step_id(&ref_value.value) {
                step_ids.push(step_id);
            }
        }
        MappingValue::Immediate(_) => {
            // Immediate values have no step references
        }
        MappingValue::Composite(comp_value) => match &comp_value.value {
            CompositeInner::Object(map) => {
                for nested_value in map.values() {
                    step_ids.extend(extract_step_ids_from_mapping_value(nested_value));
                }
            }
            CompositeInner::Array(arr) => {
                for nested_value in arr {
                    step_ids.extend(extract_step_ids_from_mapping_value(nested_value));
                }
            }
        },
        MappingValue::Template(_) => {
            // Template references are resolved at runtime by minijinja
        }
    }
    step_ids
}

/// Extract step ID from a reference path like "steps.my_step.outputs.foo"
/// or "steps['my-step'].outputs.foo" (bracket notation for IDs with special chars)
/// The step a `steps.*` reference names, or `None` for any other root.
///
/// Tokenized rather than split on the first `.`, so a bracketed tail belongs to
/// the path instead of the step id: `steps.init["outputs"]` names `init`, not
/// `init["outputs"]`. Splitting naively here reported the whole bracketed text
/// as a step that does not exist, rejecting a reference the runtime resolves.
fn extract_step_id_from_reference(ref_path: &str) -> Option<String> {
    let mut segments = reference_segments(ref_path).into_iter();
    if segments.next().as_deref() != Some("steps") {
        return None;
    }
    segments.next()
}

/// Extract variable name from a reference path like "variables.my_var" or "variables.counter.value"
/// The variable a `variables.*` reference names, or `None` for any other root.
///
/// Tokenized rather than split on the first `.`, so a bracketed tail belongs to
/// the path instead of the name: `variables.rows[-1].sku` names `rows`, not
/// `rows[-1]`. Splitting naively here reported the whole `rows[-1]` as an
/// unknown variable and stopped the reference ever reaching the path walk.
fn extract_variable_name_from_reference(ref_path: &str) -> Option<String> {
    let mut segments = reference_segments(ref_path).into_iter();
    if segments.next().as_deref() != Some("variables") {
        return None;
    }
    segments.next()
}

/// Get the step type name for error messages.
fn get_step_type_name(step: &Step) -> &'static str {
    match step {
        Step::Agent(_) => "Agent",
        Step::Finish(_) => "Finish",
        Step::Conditional(_) => "Conditional",
        Step::Split(_) => "Split",
        Step::Switch(_) => "Switch",
        Step::EmbedWorkflow(_) => "EmbedWorkflow",
        Step::While(_) => "While",
        Step::Log(_) => "Log",
        Step::Error(_) => "Error",
        Step::Filter(_) => "Filter",
        Step::GroupBy(_) => "GroupBy",
        Step::Delay(_) => "Delay",
        Step::WaitForSignal(_) => "WaitForSignal",
        Step::WaitForInstances(_) => "WaitForInstances",
        Step::SetState(_) => "SetState",
        Step::GetState(_) => "GetState",
        Step::AiAgent(_) => "AiAgent",
    }
}

/// Find the most similar name using Levenshtein distance.
fn find_similar_name(target: &str, candidates: &[String]) -> Option<String> {
    let target_lower = target.to_lowercase();

    candidates
        .iter()
        .filter_map(|candidate| {
            let distance = levenshtein_distance(&target_lower, &candidate.to_lowercase());
            // Only suggest if distance is reasonable (less than half the target length + 2)
            if distance <= target.len() / 2 + 2 {
                Some((candidate.clone(), distance))
            } else {
                None
            }
        })
        .min_by_key(|(_, d)| *d)
        .map(|(name, _)| name)
}

/// Simple Levenshtein distance implementation.
fn levenshtein_distance(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let m = a_chars.len();
    let n = b_chars.len();

    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }

    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0; n + 1];

    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            let cost = if a_chars[i - 1] == b_chars[j - 1] {
                0
            } else {
                1
            };
            curr[j] = (prev[j] + 1).min((curr[j - 1] + 1).min(prev[j - 1] + cost));
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[n]
}

/// Format milliseconds as human-readable duration.
fn format_duration(ms: u64) -> String {
    if ms < 1000 {
        format!("{}ms", ms)
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else if ms < 3_600_000 {
        format!("{:.1}min", ms as f64 / 60_000.0)
    } else {
        format!("{:.1}h", ms as f64 / 3_600_000.0)
    }
}

// ============================================================================
// Reference Extraction Utilities
// ============================================================================

/// Parse a reference string and return (root, field_name) if it's a data or variables reference.
/// Returns None for steps.* or other reference types.
///
/// Tokenizing with the shared path tokenizer rather than splitting on `.` is what lets
/// bracket forms reach validation: `data["a.b"]` yields the opaque key `a.b`, and
/// `variables.rows[0].sku` yields the variable name `rows` rather than `rows[0]`.
fn parse_reference(reference: &str) -> Option<(String, String)> {
    let mut segments = reference_segments(reference).into_iter();

    let root = segments.next()?;
    if root != "data" && root != "variables" {
        return None;
    }

    Some((root, segments.next()?))
}

/// True when `segments` begins with exactly `prefix` (caller has already
/// checked `segments.len() > prefix.len()`).
fn segments_start_with(segments: &[String], prefix: &[&str]) -> bool {
    segments
        .iter()
        .zip(prefix.iter())
        .all(|(segment, expected)| segment == expected)
}

fn validate_schema_reference_path(
    step_id: &str,
    reference: &str,
    root_segments: &[&str],
    schema: &HashMap<String, SchemaField>,
    result: &mut ValidationResult,
) {
    let segments = reference_segments(reference);
    if segments.len() <= root_segments.len() || !segments_start_with(&segments, root_segments) {
        return;
    }

    let Some(first_field) = segments.get(root_segments.len()) else {
        return;
    };

    let Some(mut current_field) = schema.get(first_field) else {
        result.errors.push(ValidationError::UndefinedDataReference {
            step_id: step_id.to_string(),
            reference: reference.to_string(),
            field_name: first_field.clone(),
            available_fields: sorted_keys(schema),
        });
        return;
    };

    let mut known_prefix = format!("{}.{}", root_segments.join("."), first_field);
    let mut index = root_segments.len() + 1;

    while index < segments.len() {
        let segment = &segments[index];

        if current_field.field_type == SchemaFieldType::Array {
            if is_array_index_token(segment) {
                if let Some(item_schema) = current_field.items.as_deref() {
                    current_field = item_schema;
                    known_prefix.push_str(&format!("[{}]", segment));
                    index += 1;
                    continue;
                }

                let suffix = segments[index + 1..].join(".");
                if !suffix.is_empty() {
                    result
                        .warnings
                        .push(ValidationWarning::PartiallyUnverifiedReference {
                            step_id: step_id.to_string(),
                            reference: reference.to_string(),
                            known_prefix,
                            unverified_suffix: suffix,
                        });
                }
                return;
            }

            result
                .errors
                .push(ValidationError::ReferenceNonObjectTraversal {
                    step_id: step_id.to_string(),
                    reference: reference.to_string(),
                    known_prefix,
                    actual_type: "array".to_string(),
                    attempted_field: segment.clone(),
                });
            return;
        }

        if current_field.field_type != SchemaFieldType::Object {
            result
                .errors
                .push(ValidationError::ReferenceNonObjectTraversal {
                    step_id: step_id.to_string(),
                    reference: reference.to_string(),
                    known_prefix,
                    actual_type: schema_field_type_name(&current_field.field_type).to_string(),
                    attempted_field: segment.clone(),
                });
            return;
        }

        let Some(properties) = current_field.properties.as_ref() else {
            let suffix = segments[index..].join(".");
            if !suffix.is_empty() {
                result
                    .warnings
                    .push(ValidationWarning::PartiallyUnverifiedReference {
                        step_id: step_id.to_string(),
                        reference: reference.to_string(),
                        known_prefix,
                        unverified_suffix: suffix,
                    });
            }
            return;
        };

        let Some(next_field) = properties.get(segment) else {
            result
                .errors
                .push(ValidationError::UndefinedReferenceField {
                    step_id: step_id.to_string(),
                    reference: reference.to_string(),
                    known_prefix,
                    missing_field: segment.clone(),
                    available_fields: sorted_keys(properties),
                });
            return;
        };

        current_field = next_field;
        known_prefix.push('.');
        known_prefix.push_str(segment);
        index += 1;
    }
}

fn validate_variable_reference_path(
    step_id: &str,
    reference: &str,
    root_segments: &[&str],
    variable_name: &str,
    value: &serde_json::Value,
    result: &mut ValidationResult,
) {
    let segments = reference_segments(reference);
    let skip = root_segments.len() + 1;
    if segments.len() <= skip || !segments_start_with(&segments, root_segments) {
        return;
    }

    let mut current_value = value;
    let mut known_prefix = format!("{}.{}", root_segments.join("."), variable_name);

    for segment in segments.iter().skip(skip) {
        match current_value {
            serde_json::Value::Object(map) => {
                let Some(next_value) = map.get(segment) else {
                    result
                        .errors
                        .push(ValidationError::UndefinedReferenceField {
                            step_id: step_id.to_string(),
                            reference: reference.to_string(),
                            known_prefix,
                            missing_field: segment.clone(),
                            available_fields: sorted_value_keys(map),
                        });
                    return;
                };
                current_value = next_value;
                known_prefix.push('.');
                known_prefix.push_str(segment);
            }
            serde_json::Value::Array(items) => {
                // Mirrors the runtime's `descend`: a non-index segment on an
                // array is a shape error, while an index that lands out of
                // range is a plain miss. Negative indices resolve from the end.
                if !is_array_index_token(segment) {
                    result
                        .errors
                        .push(ValidationError::ReferenceNonObjectTraversal {
                            step_id: step_id.to_string(),
                            reference: reference.to_string(),
                            known_prefix,
                            actual_type: "array".to_string(),
                            attempted_field: segment.clone(),
                        });
                    return;
                }
                let Some(next_value) =
                    array_index(segment, items.len()).and_then(|index| items.get(index))
                else {
                    result
                        .errors
                        .push(ValidationError::UndefinedReferenceField {
                            step_id: step_id.to_string(),
                            reference: reference.to_string(),
                            known_prefix,
                            missing_field: segment.clone(),
                            available_fields: (0..items.len()).map(|i| i.to_string()).collect(),
                        });
                    return;
                };
                current_value = next_value;
                known_prefix.push_str(&format!("[{}]", segment));
            }
            other => {
                result
                    .errors
                    .push(ValidationError::ReferenceNonObjectTraversal {
                        step_id: step_id.to_string(),
                        reference: reference.to_string(),
                        known_prefix,
                        actual_type: get_json_type_name(other),
                        attempted_field: segment.clone(),
                    });
                return;
            }
        }
    }
}

fn sorted_keys(map: &HashMap<String, SchemaField>) -> Vec<String> {
    let mut keys: Vec<String> = map.keys().cloned().collect();
    keys.sort();
    keys
}

fn sorted_value_keys(map: &serde_json::Map<String, serde_json::Value>) -> Vec<String> {
    let mut keys: Vec<String> = map.keys().cloned().collect();
    keys.sort();
    keys
}

pub(super) fn schema_field_type_name(field_type: &SchemaFieldType) -> &'static str {
    match field_type {
        SchemaFieldType::String => "string",
        SchemaFieldType::Integer => "integer",
        SchemaFieldType::Number => "number",
        SchemaFieldType::Boolean => "boolean",
        SchemaFieldType::Array => "array",
        SchemaFieldType::Object => "object",
        SchemaFieldType::File => "file",
        SchemaFieldType::Connection => "connection",
    }
}

/// Extract all reference strings from a MappingValue.
fn extract_references_from_mapping_value(value: &MappingValue, refs: &mut Vec<String>) {
    match value {
        MappingValue::Reference(ref_val) => {
            refs.push(ref_val.value.clone());
        }
        MappingValue::Immediate(_) => {}
        MappingValue::Composite(composite) => {
            extract_references_from_composite(&composite.value, refs);
        }
        MappingValue::Template(_) => {
            // Template references are resolved at runtime by minijinja
        }
    }
}

fn extract_template_static_references(template_str: &str) -> Vec<String> {
    let mut env = minijinja::Environment::new();
    if env.add_template("__check", template_str).is_err() {
        return Vec::new();
    }

    let Ok(template) = env.get_template("__check") else {
        return Vec::new();
    };

    let mut refs: Vec<String> = template
        .undeclared_variables(true)
        .into_iter()
        .filter(|reference| {
            reference.starts_with("data.")
                || reference.starts_with("variables.")
                || reference.starts_with("steps.")
        })
        .collect();
    refs.sort();
    refs.dedup();
    refs
}

fn extract_template_static_references_from_mapping_value(
    value: &MappingValue,
    refs: &mut Vec<String>,
) {
    match value {
        MappingValue::Reference(_) | MappingValue::Immediate(_) => {}
        MappingValue::Composite(composite) => {
            extract_template_static_references_from_composite(&composite.value, refs);
        }
        MappingValue::Template(tmpl_value) => {
            refs.extend(extract_template_static_references(&tmpl_value.value));
        }
    }
}

fn extract_template_static_references_from_composite(
    inner: &CompositeInner,
    refs: &mut Vec<String>,
) {
    match inner {
        CompositeInner::Object(map) => {
            for value in map.values() {
                extract_template_static_references_from_mapping_value(value, refs);
            }
        }
        CompositeInner::Array(arr) => {
            for value in arr {
                extract_template_static_references_from_mapping_value(value, refs);
            }
        }
    }
}

/// Extract references from a CompositeInner value recursively.
fn extract_references_from_composite(inner: &CompositeInner, refs: &mut Vec<String>) {
    match inner {
        CompositeInner::Object(map) => {
            for value in map.values() {
                extract_references_from_mapping_value(value, refs);
            }
        }
        CompositeInner::Array(arr) => {
            for value in arr {
                extract_references_from_mapping_value(value, refs);
            }
        }
    }
}

/// Extract all references from an InputMapping.
fn extract_references_from_input_mapping(mapping: &InputMapping, refs: &mut Vec<String>) {
    for value in mapping.values() {
        extract_references_from_mapping_value(value, refs);
    }
}

/// Extract the references in every case `output` and the `default` of a
/// Switch. Those are bare JSON rather than `MappingValue`s, so the walkers
/// above never reach them. A non-string reference `value` is not a path; the
/// reference phase rejects it (see [`visit_switch_output_references`]).
fn extract_references_from_switch_outputs(
    config: &runtara_dsl::SwitchConfig,
    refs: &mut Vec<String>,
) {
    visit_switch_output_references(config, &mut |value| {
        if let Some(path) = value.as_str() {
            refs.push(path.to_string());
        }
    });
}

/// Call `visit` with the `value` of every reference in a Switch's case
/// outputs and `default`, string or not.
fn visit_switch_output_references(
    config: &runtara_dsl::SwitchConfig,
    visit: &mut impl FnMut(&serde_json::Value),
) {
    for case in &config.cases {
        visit_switch_output_reference_values(&case.output, visit);
    }
    if let Some(default) = &config.default {
        visit_switch_output_reference_values(default, visit);
    }
}

/// Walk one Switch output the way `process_switch_output` in the workflow
/// stdlib resolves it: a `{valueType: "reference", value: ...}` at any depth
/// is a reference (its own `default` is a literal), an `immediate` is
/// returned as written, and every other object or array, a `composite`
/// included, is recursed into.
fn visit_switch_output_reference_values(
    output: &serde_json::Value,
    visit: &mut impl FnMut(&serde_json::Value),
) {
    match output {
        serde_json::Value::Object(map) => {
            if let (Some(value_type), Some(value)) = (map.get("valueType"), map.get("value")) {
                match value_type.as_str() {
                    Some("reference") => {
                        visit(value);
                        return;
                    }
                    Some("immediate") => return,
                    _ => {}
                }
            }
            for value in map.values() {
                visit_switch_output_reference_values(value, visit);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                visit_switch_output_reference_values(item, visit);
            }
        }
        _ => {}
    }
}

// ============================================================================
// Phase 7.5: Data and Variable Reference Validation
// ============================================================================

/// Validate that all data.* and variables.* references are defined.
fn validate_data_and_variable_references(graph: &ExecutionGraph, result: &mut ValidationResult) {
    // Start validation with no inherited variables and require inputSchema for data references
    validate_data_and_variable_references_with_context(
        graph,
        &HashSet::new(),          // No inherited variables at top level
        DataScope::RequireSchema, // Top level requires inputSchema for data references
        &graph.input_schema,      // What `workflow.inputs.data` is, in every scope
        result,
    );
}

/// Internal validation function that supports inherited variables and data context.
///
/// # Arguments
/// * `graph` - The execution graph to validate
/// * `inherited_variables` - Variable names inherited from parent scope (e.g., Split config.variables)
/// * `data_scope` - What `data.*` references resolve against in this scope (see [`DataScope`])
/// * `run_input` - The workflow's own `inputSchema`, which `workflow.inputs.data`
///   resolves against in every scope (a body's `data` may be its item instead)
/// * `result` - Accumulator for validation errors
fn validate_data_and_variable_references_with_context(
    graph: &ExecutionGraph,
    inherited_variables: &HashSet<String>,
    data_scope: DataScope<'_>,
    run_input: &HashMap<String, SchemaField>,
    result: &mut ValidationResult,
) {
    // Merge inherited variables with graph's own variables + built-in runtime variables.
    // Built-in variables are injected at runtime by the codegen (program.rs) and propagated
    // through all subgraphs (Split, While, EmbedWorkflow, WaitForSignal).
    let mut all_variables: HashSet<String> = graph.variables.keys().cloned().collect();
    all_variables.extend(inherited_variables.iter().cloned());
    all_variables.insert("_workflow_id".to_string());
    all_variables.insert("_instance_id".to_string());
    all_variables.insert("_tenant_id".to_string());
    let available_variables: Vec<String> = all_variables.iter().cloned().collect();

    // `loop`/`item` are only populated at runtime when the corresponding
    // scope variable is present (see `build_source` in the direct-json
    // runtime, which mirrors `variables._loop`/`variables._item` to
    // `source.loop`/`source.item`) — reuse the same variable set that already
    // drives variable-existence checks so this tracks Split/While subgraph
    // inheritance for free.
    let has_loop_context = all_variables.contains("_loop");
    let has_item_context = all_variables.contains("_item");
    let has_iteration_context = all_variables.contains("_loop_indices");

    // Check each step for references
    for (step_id, step) in &graph.steps {
        let refs = collect_references_from_step(step);
        for reference in &refs {
            validate_reference_root(
                step_id,
                reference,
                graph,
                data_scope,
                run_input,
                &all_variables,
                &available_variables,
                has_loop_context,
                has_item_context,
                has_iteration_context,
                result,
            );
        }

        // Filter's own `condition` and While's own `condition` run with
        // `item`/`loop` populated regardless of the graph-level context above
        // (see `collect_step_scoped_references`).
        let (item_refs, loop_refs) = collect_step_scoped_references(step);
        for reference in &item_refs {
            validate_reference_root(
                step_id,
                reference,
                graph,
                data_scope,
                run_input,
                &all_variables,
                &available_variables,
                has_loop_context,
                true,
                has_iteration_context,
                result,
            );
        }
        for reference in &loop_refs {
            validate_reference_root(
                step_id,
                reference,
                graph,
                data_scope,
                run_input,
                &all_variables,
                &available_variables,
                true,
                has_item_context,
                true,
                result,
            );
        }
    }

    // Edge conditions see the same scope as the graph's steps.
    for edge in collect_edge_condition_references(graph, extract_references_from_condition) {
        for reference in &edge.references {
            validate_reference_root(
                edge.from_step,
                reference,
                graph,
                data_scope,
                run_input,
                &all_variables,
                &available_variables,
                has_loop_context,
                has_item_context,
                has_iteration_context,
                result,
            );
        }
    }

    // Recursively validate subgraphs
    for step in graph.steps.values() {
        match step {
            Step::Split(split_step) => {
                // Split subgraphs:
                // 1. Inherit config.variables as available variables
                // 2. Rebind `data` to the current iteration item, whose shape
                //    is the step's declared `input_schema` (when present)
                let mut injected_vars: HashSet<String> = split_step
                    .config
                    .as_ref()
                    .and_then(|c| c.variables.as_ref())
                    .map(|v| v.keys().cloned().collect())
                    .unwrap_or_default();
                injected_vars.remove("_loop");
                injected_vars.extend(SPLIT_SCOPE_VARIABLES.iter().map(|s| s.to_string()));
                // Split never sets `_loop` itself — it's only present here if
                // this Split is nested inside a While and inherits it.
                if all_variables.contains("_loop") {
                    injected_vars.insert("_loop".to_string());
                }
                // The body runs on a copy of the parent's variables.
                injected_vars.extend(all_variables.iter().cloned());
                result.in_subgraph(&split_step.id, |result| {
                    validate_data_and_variable_references_with_context(
                        &split_step.subgraph,
                        &injected_vars,
                        DataScope::for_split_body(&split_step.input_schema),
                        run_input,
                        result,
                    )
                });
            }
            Step::While(while_step) => {
                // While subgraphs:
                // 1. See the enclosing scope's `data` unchanged (the runtime
                //    passes it through), so they inherit the enclosing schema
                // 2. Inherit config.variables and the runtime's per-iteration vars
                let mut injected_vars: HashSet<String> = while_step
                    .config
                    .as_ref()
                    .and_then(|config| config.variables.as_ref())
                    .map(|variables| variables.keys().cloned().collect())
                    .unwrap_or_default();
                injected_vars.remove("_item");
                injected_vars.extend(WHILE_SCOPE_VARIABLES.iter().map(|s| s.to_string()));
                // While never sets `_item` itself — it's only present here if
                // this While is nested inside a Split and inherits it.
                if all_variables.contains("_item") {
                    injected_vars.insert("_item".to_string());
                }
                // The body runs on a copy of the parent's variables.
                injected_vars.extend(all_variables.iter().cloned());
                result.in_subgraph(&while_step.id, |result| {
                    validate_data_and_variable_references_with_context(
                        &while_step.subgraph,
                        &injected_vars,
                        data_scope.for_while_body(graph),
                        run_input,
                        result,
                    )
                });
            }
            Step::WaitForSignal(wait_step) => {
                if let Some(ref on_wait) = wait_step.on_wait {
                    // WaitForSignal on_wait handlers run on a copy of the
                    // parent's variables (but no implicit data), plus
                    // `_signal_id` and the global built-ins.
                    let mut injected_vars = all_variables.clone();
                    injected_vars
                        .extend(WAIT_ON_WAIT_SCOPE_VARIABLES.iter().map(|s| s.to_string()));
                    result.in_subgraph(&wait_step.id, |result| {
                        validate_data_and_variable_references_with_context(
                            on_wait,
                            &injected_vars,
                            DataScope::RequireSchema,
                            run_input,
                            result,
                        )
                    });
                }
            }
            _ => {}
        }
    }
}

/// Dispatch a single reference by its root segment: validate `data`/
/// `variables`/`workflow` paths against schema, defer `steps`/`__error`/
/// `error` to the checks that already cover them elsewhere, gate `iteration`/
/// `loop`/`item` by whether this call site actually populates them, and reject
/// anything else as an unrecognized root. Shared between a step's own
/// (unscoped) references and the item/loop-scoped ones from
/// `collect_step_scoped_references` — the scope flags are the only thing that
/// differs between those call sites.
#[allow(clippy::too_many_arguments)]
fn validate_reference_root(
    step_id: &str,
    reference: &str,
    graph: &ExecutionGraph,
    data_scope: DataScope<'_>,
    run_input: &HashMap<String, SchemaField>,
    all_variables: &HashSet<String>,
    available_variables: &[String],
    loop_allowed: bool,
    item_allowed: bool,
    iteration_allowed: bool,
    result: &mut ValidationResult,
) {
    // A malformed path was already reported, once, by the reference phase
    // (`validate_step_reference`), which sees every reference this phase does.
    // Its segments are the tokenizer's repair, not what was written, so
    // checking them here would only add a misleading second error (an
    // undefined field or variable named after the repaired key).
    if malformed_path_reason(reference).is_some() {
        return;
    }

    // The root as the runtime reads it, so `["data"].x` is the `data` reference
    // it resolves to. Anything outside `WORKFLOW_REFERENCE_ROOTS` would fall
    // through `lookup_source_path` to a silent `null`, so it is rejected here
    // instead (`loop`/`item` are further gated by scope below).
    match reference_root(reference).as_deref().unwrap_or("") {
        "data" => {
            if parse_reference(reference).is_none() {
                return;
            }
            validate_data_reference_in_scope(
                step_id,
                reference,
                &["data"],
                graph,
                data_scope,
                result,
            );
        }
        "variables" => {
            let Some((_, field_name)) = parse_reference(reference) else {
                return;
            };
            let field_name = field_name.as_str();
            if !all_variables.contains(field_name) {
                result
                    .errors
                    .push(ValidationError::UndefinedVariableReference {
                        step_id: step_id.to_string(),
                        reference: reference.to_string(),
                        variable_name: field_name.to_string(),
                        available_variables: available_variables.to_vec(),
                    });
            } else if let Some(variable) = graph.variables.get(field_name) {
                validate_variable_reference_path(
                    step_id,
                    reference,
                    &["variables"],
                    field_name,
                    &variable.value,
                    result,
                );
            }
        }
        "workflow" => {
            validate_workflow_reference(
                step_id,
                reference,
                graph,
                run_input,
                all_variables,
                available_variables,
                result,
            );
        }
        "steps" | "__error" | "error" => {
            // Step existence is checked in the reference phase
            // (`InvalidStepReference`) — through the mapping walk for anything
            // inside an `InputMapping`, and through
            // `collect_unmapped_step_references` for conditions and bare config
            // values, and through `collect_edge_condition_references` for
            // edge conditions. The bare `__error`/`error` alias gets its own
            // `BareErrorReference` warning there too.
            //
            // Deliberately not re-checked here: a reference that reached this
            // arm has already been through one of those two walks, which
            // descend into the same subgraphs this one does, so resolving it
            // again would report each dangling step twice.
        }
        "iteration" => {
            if !iteration_allowed {
                result.errors.push(ValidationError::ReferenceRootOutOfScope {
                    step_id: step_id.to_string(),
                    reference: reference.to_string(),
                    root: "iteration".to_string(),
                    reason: "`iteration.*` is only populated inside a Split/While subgraph or a While step's own condition".to_string(),
                });
            } else if let Some(field) = reference_segments(reference).get(1)
                && !matches!(field.as_str(), "index" | "indices" | "item")
            {
                result.errors.push(ValidationError::InvalidReferencePath {
                    step_id: step_id.to_string(),
                    reference_path: reference.to_string(),
                    reason: format!(
                        "'iteration.*' references must use 'index', 'indices', or 'item', not '{field}'"
                    ),
                });
            }
        }
        "loop" => {
            if !loop_allowed {
                result.errors.push(ValidationError::ReferenceRootOutOfScope {
                    step_id: step_id.to_string(),
                    reference: reference.to_string(),
                    root: "loop".to_string(),
                    reason: "`loop.*` is only populated inside a While step's own condition or a While/Split subgraph".to_string(),
                });
            }
        }
        "item" => {
            if !item_allowed {
                result.errors.push(ValidationError::ReferenceRootOutOfScope {
                    step_id: step_id.to_string(),
                    reference: reference.to_string(),
                    root: "item".to_string(),
                    reason: "`item.*` is only populated inside a Filter step's own condition or a Split subgraph".to_string(),
                });
            }
        }
        other => {
            result.errors.push(ValidationError::UnknownReferenceRoot {
                step_id: step_id.to_string(),
                reference: reference.to_string(),
                root: other.to_string(),
                legal_roots: WORKFLOW_REFERENCE_ROOTS
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
            });
        }
    }
}

/// Validate a data-rooted reference against whatever governs `data` in the
/// current scope (see [`DataScope`]): the graph's own required `inputSchema`,
/// a schema inherited from an enclosing Split, or nothing — in which case the
/// reference is unverifiable and only warns.
fn validate_data_reference_in_scope(
    step_id: &str,
    reference: &str,
    root_segments: &[&str],
    graph: &ExecutionGraph,
    data_scope: DataScope<'_>,
    result: &mut ValidationResult,
) {
    match data_scope {
        DataScope::RequireSchema => {
            if graph.input_schema.is_empty() {
                result.errors.push(ValidationError::MissingInputSchema {
                    step_id: step_id.to_string(),
                    reference: reference.to_string(),
                });
            } else {
                validate_schema_reference_path(
                    step_id,
                    reference,
                    root_segments,
                    &graph.input_schema,
                    result,
                );
            }
        }
        DataScope::Declared(schema) => {
            validate_schema_reference_path(step_id, reference, root_segments, schema, result);
        }
        DataScope::Unchecked => {
            result
                .warnings
                .push(ValidationWarning::UnverifiedDataReference {
                    step_id: step_id.to_string(),
                    reference: reference.to_string(),
                });
        }
    }
}

/// Validate a `workflow.*` reference. `build_source` in the direct-json
/// runtime mirrors `workflow.inputs.data`/`workflow.inputs.variables` from the
/// exact same `data`/`variables` scope as the bare roots, so those two shapes
/// get identical treatment to `data.*`/`variables.*`. Any other `workflow.*`
/// path has no runtime meaning — `workflow.inputs` only ever has those two
/// keys — and would otherwise silently resolve to `null`.
#[allow(clippy::too_many_arguments)]
fn validate_workflow_reference(
    step_id: &str,
    reference: &str,
    graph: &ExecutionGraph,
    run_input: &HashMap<String, SchemaField>,
    all_variables: &HashSet<String>,
    available_variables: &[String],
    result: &mut ValidationResult,
) {
    // Matched on tokenized segments rather than literal dotted prefixes: a
    // bracketed root carries no `.` after `workflow`, so a prefix test sends
    // `workflow.inputs.variables["rows"]` to the catch-all and rejects a
    // reference the runtime resolves exactly like its dotted spelling.
    let segments = reference_segments(reference);
    let segments: Vec<&str> = segments.iter().map(String::as_str).collect();

    let tail = match segments.as_slice() {
        ["workflow"] => return,
        ["workflow", "inputs", tail @ ..] => tail,
        _ => {
            push_invalid_workflow_reference(step_id, reference, result);
            return;
        }
    };

    match tail {
        // `workflow.inputs` and either bare scope address a whole object;
        // there is nothing below them to check.
        [] | ["data"] | ["variables"] => {}
        // The run's input, in every scope (a body's `data` may be its item).
        ["data", ..] => validate_data_reference_in_scope(
            step_id,
            reference,
            &["workflow", "inputs", "data"],
            graph,
            if run_input.is_empty() {
                DataScope::RequireSchema
            } else {
                DataScope::Declared(run_input)
            },
            result,
        ),
        ["variables", field_name, ..] => {
            let field_name = *field_name;
            if !all_variables.contains(field_name) {
                result
                    .errors
                    .push(ValidationError::UndefinedVariableReference {
                        step_id: step_id.to_string(),
                        reference: reference.to_string(),
                        variable_name: field_name.to_string(),
                        available_variables: available_variables.to_vec(),
                    });
            } else if let Some(variable) = graph.variables.get(field_name) {
                validate_variable_reference_path(
                    step_id,
                    reference,
                    &["workflow", "inputs", "variables"],
                    field_name,
                    &variable.value,
                    result,
                );
            }
        }
        _ => push_invalid_workflow_reference(step_id, reference, result),
    }
}

/// The catch-all for a `workflow.*` reference that names neither input scope.
fn push_invalid_workflow_reference(step_id: &str, reference: &str, result: &mut ValidationResult) {
    result.errors.push(ValidationError::InvalidReferencePath {
        step_id: step_id.to_string(),
        reference_path: reference.to_string(),
        reason: format!(
            "'workflow.*' references must be 'workflow.inputs.data.*' or 'workflow.inputs.variables.*', not '{}'",
            reference
        ),
    });
}

/// Collect all reference strings from a step's inputs/mappings.
fn collect_references_from_step(step: &Step) -> Vec<String> {
    let mut refs = Vec::new();

    match step {
        Step::Agent(agent_step) => {
            if let Some(ref inputs) = agent_step.input_mapping {
                extract_references_from_input_mapping(inputs, &mut refs);
            }
        }
        Step::EmbedWorkflow(start_step) => {
            if let Some(ref mapping) = start_step.input_mapping {
                extract_references_from_input_mapping(mapping, &mut refs);
            }
        }
        Step::Finish(finish_step) => {
            if let Some(ref outputs) = finish_step.input_mapping {
                extract_references_from_input_mapping(outputs, &mut refs);
            }
        }
        Step::Log(log_step) => {
            if let Some(ref context) = log_step.context {
                extract_references_from_input_mapping(context, &mut refs);
            }
        }
        Step::Conditional(cond_step) => {
            extract_references_from_condition(&cond_step.condition, &mut refs);
        }
        Step::Switch(switch_step) => {
            if let Some(ref config) = switch_step.config {
                extract_references_from_mapping_value(&config.value, &mut refs);
                extract_references_from_switch_outputs(config, &mut refs);
            }
        }
        Step::Filter(filter_step) => {
            // `filter_step.config.condition` is collected separately by
            // `collect_step_scoped_references`: it runs per-item, so its
            // `item.*` references need different root permission than this
            // (unscoped) source-array reference.
            extract_references_from_mapping_value(&filter_step.config.value, &mut refs);
        }
        Step::GroupBy(group_step) => {
            extract_references_from_mapping_value(&group_step.config.value, &mut refs);
        }
        Step::Split(split_step) => {
            if let Some(ref config) = split_step.config {
                extract_references_from_mapping_value(&config.value, &mut refs);
            }
        }
        Step::While(while_step) => {
            // `while_step.condition` is collected separately by
            // `collect_step_scoped_references`: the runtime evaluates it with
            // a `loop` context injected (see `while_condition_source` in the
            // direct-json runtime), so it needs different root permission
            // than a step with no such context.
            if let Some(config) = &while_step.config
                && let Some(variables) = &config.variables
            {
                extract_references_from_input_mapping(variables, &mut refs);
            }
        }
        Step::Delay(delay_step) => {
            extract_references_from_mapping_value(&delay_step.duration_ms, &mut refs);
        }
        Step::WaitForSignal(wait_step) => {
            if let Some(ref timeout) = wait_step.timeout_ms {
                extract_references_from_mapping_value(timeout, &mut refs);
            }
            if let Some(ref action) = wait_step.action {
                extract_references_from_input_mapping(&action.correlation, &mut refs);
                extract_references_from_input_mapping(&action.context, &mut refs);
                if let Some(runtara_dsl::ActionWarningConfig::Mapping(ref mv)) = action.warning {
                    extract_references_from_mapping_value(mv, &mut refs);
                }
                if let Some(runtara_dsl::ActionAssigneeConfig::Dynamic(ref assignee)) =
                    action.assignee
                {
                    extract_references_from_mapping_value(&assignee.id, &mut refs);
                }
            }
        }
        Step::WaitForInstances(wait_step) => {
            extract_references_from_mapping_value(&wait_step.instance_ids, &mut refs);
            if let Some(ref timeout) = wait_step.timeout_ms {
                extract_references_from_mapping_value(timeout, &mut refs);
            }
        }
        Step::SetState(set_state) => {
            extract_references_from_input_mapping(&set_state.values, &mut refs);
        }
        Step::GetState(_) => {}
        Step::Error(error_step) => {
            if let Some(ref context) = error_step.context {
                extract_references_from_input_mapping(context, &mut refs);
            }
        }
        Step::AiAgent(ai_agent_step) => {
            if let Some(ref config) = ai_agent_step.config {
                extract_references_from_mapping_value(&config.system_prompt, &mut refs);
                extract_references_from_mapping_value(&config.user_prompt, &mut refs);
                if let Some(model) = &config.model {
                    extract_references_from_mapping_value(model, &mut refs);
                }
                if let Some(temperature) = &config.temperature {
                    extract_references_from_mapping_value(temperature, &mut refs);
                }
                if let Some(max_tokens) = &config.max_tokens {
                    extract_references_from_mapping_value(max_tokens, &mut refs);
                }
                if let Some(ref memory) = config.memory {
                    extract_references_from_mapping_value(&memory.conversation_id, &mut refs);
                }
            }
        }
    }

    refs
}

/// Collect references from the one field per step type where the runtime
/// injects a per-item (`item.*`) or per-iteration (`loop.*`) context: a
/// Filter step's own `condition` (evaluated once per array element — see the
/// `FilterConfig` doc comment) and a While step's own `condition` (evaluated
/// with `loop` injected by `while_condition_source` in the direct-json
/// runtime, ahead of the subgraph). Kept separate from
/// `collect_references_from_step` so `item`/`loop` root permission can be
/// granted at this specific field rather than the whole step — e.g. Filter's
/// own `config.value` (the source array) does not get `item` scope.
fn collect_step_scoped_references(step: &Step) -> (Vec<String>, Vec<String>) {
    let mut item_refs = Vec::new();
    let mut loop_refs = Vec::new();

    match step {
        Step::Filter(filter_step) => {
            extract_references_from_condition(&filter_step.config.condition, &mut item_refs);
        }
        Step::While(while_step) => {
            extract_references_from_condition(&while_step.condition, &mut loop_refs);
        }
        _ => {}
    }

    (item_refs, loop_refs)
}

fn collect_template_static_references_from_step(step: &Step) -> Vec<String> {
    let mut refs = Vec::new();

    match step {
        Step::Agent(agent_step) => {
            if let Some(ref inputs) = agent_step.input_mapping {
                extract_template_static_references_from_input_mapping(inputs, &mut refs);
            }
        }
        Step::EmbedWorkflow(start_step) => {
            if let Some(ref mapping) = start_step.input_mapping {
                extract_template_static_references_from_input_mapping(mapping, &mut refs);
            }
        }
        Step::Finish(finish_step) => {
            if let Some(ref outputs) = finish_step.input_mapping {
                extract_template_static_references_from_input_mapping(outputs, &mut refs);
            }
        }
        Step::Log(log_step) => {
            if let Some(ref context) = log_step.context {
                extract_template_static_references_from_input_mapping(context, &mut refs);
            }
        }
        Step::Conditional(cond_step) => {
            extract_template_static_references_from_condition(&cond_step.condition, &mut refs);
        }
        Step::Switch(switch_step) => {
            // Case outputs and `default` are not walked: the runtime returns a
            // `template` value there as a literal object, never rendering it.
            if let Some(ref config) = switch_step.config {
                extract_template_static_references_from_mapping_value(&config.value, &mut refs);
            }
        }
        Step::Filter(filter_step) => {
            extract_template_static_references_from_mapping_value(
                &filter_step.config.value,
                &mut refs,
            );
            extract_template_static_references_from_condition(
                &filter_step.config.condition,
                &mut refs,
            );
        }
        Step::GroupBy(group_step) => {
            extract_template_static_references_from_mapping_value(
                &group_step.config.value,
                &mut refs,
            );
        }
        Step::Split(split_step) => {
            if let Some(ref config) = split_step.config {
                extract_template_static_references_from_mapping_value(&config.value, &mut refs);
                if let Some(ref variables) = config.variables {
                    extract_template_static_references_from_input_mapping(variables, &mut refs);
                }
            }
        }
        Step::While(while_step) => {
            extract_template_static_references_from_condition(&while_step.condition, &mut refs);
            if let Some(config) = &while_step.config
                && let Some(variables) = &config.variables
            {
                extract_template_static_references_from_input_mapping(variables, &mut refs);
            }
        }
        Step::Delay(delay_step) => {
            extract_template_static_references_from_mapping_value(
                &delay_step.duration_ms,
                &mut refs,
            );
        }
        Step::WaitForSignal(wait_step) => {
            if let Some(ref timeout) = wait_step.timeout_ms {
                extract_template_static_references_from_mapping_value(timeout, &mut refs);
            }
            if let Some(ref action) = wait_step.action {
                extract_template_static_references_from_input_mapping(
                    &action.correlation,
                    &mut refs,
                );
                extract_template_static_references_from_input_mapping(&action.context, &mut refs);
                if let Some(runtara_dsl::ActionWarningConfig::Mapping(ref mv)) = action.warning {
                    extract_template_static_references_from_mapping_value(mv, &mut refs);
                }
                if let Some(runtara_dsl::ActionAssigneeConfig::Dynamic(ref assignee)) =
                    action.assignee
                {
                    extract_template_static_references_from_mapping_value(&assignee.id, &mut refs);
                }
            }
        }
        Step::WaitForInstances(wait_step) => {
            extract_template_static_references_from_mapping_value(
                &wait_step.instance_ids,
                &mut refs,
            );
            if let Some(ref timeout) = wait_step.timeout_ms {
                extract_template_static_references_from_mapping_value(timeout, &mut refs);
            }
        }
        Step::SetState(set_state) => {
            extract_template_static_references_from_input_mapping(&set_state.values, &mut refs);
        }
        Step::GetState(_) => {}
        Step::Error(error_step) => {
            if let Some(ref context) = error_step.context {
                extract_template_static_references_from_input_mapping(context, &mut refs);
            }
        }
        Step::AiAgent(ai_agent_step) => {
            if let Some(ref config) = ai_agent_step.config {
                extract_template_static_references_from_mapping_value(
                    &config.system_prompt,
                    &mut refs,
                );
                extract_template_static_references_from_mapping_value(
                    &config.user_prompt,
                    &mut refs,
                );
                if let Some(model) = &config.model {
                    extract_template_static_references_from_mapping_value(model, &mut refs);
                }
                if let Some(temperature) = &config.temperature {
                    extract_template_static_references_from_mapping_value(temperature, &mut refs);
                }
                if let Some(max_tokens) = &config.max_tokens {
                    extract_template_static_references_from_mapping_value(max_tokens, &mut refs);
                }
                if let Some(ref memory) = config.memory {
                    extract_template_static_references_from_mapping_value(
                        &memory.conversation_id,
                        &mut refs,
                    );
                }
            }
        }
    }

    refs.sort();
    refs.dedup();
    refs
}

fn extract_template_static_references_from_input_mapping(
    mapping: &InputMapping,
    refs: &mut Vec<String>,
) {
    for value in mapping.values() {
        extract_template_static_references_from_mapping_value(value, refs);
    }
}

/// Extract references from a ConditionExpression.
fn extract_references_from_condition(
    condition: &runtara_dsl::ConditionExpression,
    refs: &mut Vec<String>,
) {
    match condition {
        runtara_dsl::ConditionExpression::Operation(op) => {
            for arg in &op.arguments {
                extract_references_from_condition_argument(arg, refs);
            }
        }
        runtara_dsl::ConditionExpression::Value(val) => {
            extract_references_from_mapping_value(val, refs);
        }
    }
}

fn extract_template_static_references_from_condition(
    condition: &runtara_dsl::ConditionExpression,
    refs: &mut Vec<String>,
) {
    match condition {
        runtara_dsl::ConditionExpression::Operation(op) => {
            for arg in &op.arguments {
                extract_template_static_references_from_condition_argument(arg, refs);
            }
        }
        runtara_dsl::ConditionExpression::Value(val) => {
            extract_template_static_references_from_mapping_value(val, refs);
        }
    }
}

/// Extract references from a ConditionArgument.
fn extract_references_from_condition_argument(
    arg: &runtara_dsl::ConditionArgument,
    refs: &mut Vec<String>,
) {
    match arg {
        runtara_dsl::ConditionArgument::Expression(expr) => {
            extract_references_from_condition(expr, refs);
        }
        runtara_dsl::ConditionArgument::Value(val) => {
            extract_references_from_mapping_value(val, refs);
        }
    }
}

fn extract_template_static_references_from_condition_argument(
    arg: &runtara_dsl::ConditionArgument,
    refs: &mut Vec<String>,
) {
    match arg {
        runtara_dsl::ConditionArgument::Expression(expr) => {
            extract_template_static_references_from_condition(expr, refs);
        }
        runtara_dsl::ConditionArgument::Value(val) => {
            extract_template_static_references_from_mapping_value(val, refs);
        }
    }
}

// ============================================================================
// Phase 11: AI Agent Validation
// ============================================================================

/// MCP meta-tools and authored tool labels share one model-visible namespace.
/// Keep this check shared with direct compilation, which can run without the
/// catalog-backed validator. Report each colliding name once in stable order.
pub(crate) fn ai_agent_mcp_tool_name_collisions(
    graph: &ExecutionGraph,
    step_id: &str,
) -> Vec<String> {
    let labels: HashSet<&str> = graph
        .execution_plan
        .iter()
        .filter(|edge| edge.from_step == step_id)
        .filter_map(|edge| edge.label.as_deref())
        .collect();
    let ordinary_labels: HashSet<&str> = labels
        .iter()
        .copied()
        .filter(|label| {
            !matches!(*label, "next" | "onError" | "memory") && !label.starts_with("mcp.")
        })
        .collect();
    let mut collisions = Vec::new();
    for toolset in labels.iter().filter_map(|label| label.strip_prefix("mcp.")) {
        if toolset.is_empty() {
            continue;
        }
        for operation in ["search", "invoke"] {
            let name = format!("{toolset}_{operation}");
            if ordinary_labels.contains(name.as_str()) {
                collisions.push(name);
            }
        }
    }
    collisions.sort();
    collisions
}

/// Validate AI Agent steps for correct configuration.
/// The steps an AiAgent step's tool edges lead to in `graph`: what their
/// tools run. `next`, `onError`, `memory` and `mcp.<toolset>` are not tools.
fn ai_agent_tool_targets(graph: &ExecutionGraph) -> HashSet<&str> {
    graph
        .execution_plan
        .iter()
        .filter(|edge| matches!(graph.steps.get(&edge.from_step), Some(Step::AiAgent(_))))
        .filter(|edge| {
            edge.label.as_deref().is_some_and(|label| {
                !matches!(label, "next" | "onError" | "memory") && !label.starts_with("mcp.")
            })
        })
        .map(|edge| edge.to_step.as_str())
        .collect()
}

/// The steps an AiAgent step's `mcp.<toolset>` edges lead to in `graph`: MCP
/// providers, whose inputs (a search query, a tool and its arguments) are the
/// model's search and invoke calls, and whose mapping is not used.
fn ai_agent_mcp_providers(graph: &ExecutionGraph) -> HashSet<&str> {
    graph
        .execution_plan
        .iter()
        .filter(|edge| matches!(graph.steps.get(&edge.from_step), Some(Step::AiAgent(_))))
        .filter(|edge| {
            edge.label
                .as_deref()
                .is_some_and(|label| label.starts_with("mcp."))
        })
        .map(|edge| edge.to_step.as_str())
        .collect()
}

fn validate_ai_agent_steps(graph: &ExecutionGraph, result: &mut ValidationResult) {
    // A tool step's mapped inputs are fixed arguments (W094).
    let mut tool_targets: Vec<&str> = ai_agent_tool_targets(graph).into_iter().collect();
    tool_targets.sort_unstable();
    for target in tool_targets {
        let mapping = match graph.steps.get(target) {
            Some(Step::Agent(agent)) => agent.input_mapping.as_ref(),
            Some(Step::EmbedWorkflow(embed)) => embed.input_mapping.as_ref(),
            _ => None,
        };
        let mut fields: Vec<String> = mapping
            .map(|mapping| mapping.keys().cloned().collect())
            .unwrap_or_default();
        if !fields.is_empty() {
            fields.sort();
            result
                .warnings
                .push(ValidationWarning::AiAgentToolFixedArguments {
                    step_id: target.to_string(),
                    fields,
                });
        }
    }

    for (step_id, step) in &graph.steps {
        if let Step::AiAgent(ai_step) = step {
            // Must have a connection — a literal `connection_id` or a
            // resolvable `connection_ref` bound at runtime.
            if connection_id_is_missing(ai_step.connection_id.as_ref())
                && ai_step.connection_ref.is_none()
            {
                result
                    .errors
                    .push(ValidationError::AiAgentMissingConnection {
                        step_id: step_id.clone(),
                    });
            }

            // Collect labeled edges for this step.
            // "next" is a reserved label meaning "continue to next step" — skip it.
            // "memory" and "mcp.<toolset>" are also reserved (validated below) but
            // we still want them in the duplicate-label check, so they go through
            // a separate name-format gate.
            let mut seen_labels: HashSet<String> = HashSet::new();
            for edge in &graph.execution_plan {
                if edge.from_step == *step_id
                    && let Some(ref label) = edge.label
                {
                    // "next" and "onError" route the step itself; neither is a
                    // tool label (two conditioned onError edges are valid).
                    if label == "next" || label == "onError" {
                        continue;
                    }

                    // Check for duplicate labels
                    if !seen_labels.insert(label.clone()) {
                        result
                            .errors
                            .push(ValidationError::AiAgentDuplicateToolLabel {
                                step_id: step_id.clone(),
                                label: label.clone(),
                            });
                    }

                    // Check label format (alphanumeric + underscore).
                    // Reserved labels with a different shape are exempted:
                    //   - "memory" — handled by the memory rule below.
                    //   - "mcp.<toolset>" — handled by the MCP rule below.
                    let is_reserved = label == "memory" || label.starts_with("mcp.");
                    if !is_reserved && !label.chars().all(|c| c.is_alphanumeric() || c == '_') {
                        result
                            .errors
                            .push(ValidationError::AiAgentInvalidToolLabel {
                                step_id: step_id.clone(),
                                label: label.clone(),
                            });
                    }
                }
            }

            for label in ai_agent_mcp_tool_name_collisions(graph, step_id) {
                result
                    .errors
                    .push(ValidationError::AiAgentDuplicateToolLabel {
                        step_id: step_id.clone(),
                        label,
                    });
            }

            // === Memory edge validation ===
            let memory_edges: Vec<&runtara_dsl::ExecutionPlanEdge> = graph
                .execution_plan
                .iter()
                .filter(|e| e.from_step == *step_id && e.label.as_deref() == Some("memory"))
                .collect();

            // At most one memory edge
            if memory_edges.len() > 1 {
                result
                    .errors
                    .push(ValidationError::AiAgentMultipleMemoryEdges {
                        step_id: step_id.clone(),
                    });
            }

            // Memory edge must point to an Agent step
            for edge in &memory_edges {
                if !matches!(graph.steps.get(&edge.to_step), Some(Step::Agent(_))) {
                    result
                        .errors
                        .push(ValidationError::AiAgentMemoryEdgeNotAgent {
                            step_id: step_id.clone(),
                            target_step_id: edge.to_step.clone(),
                        });
                }
            }

            // Memory config ↔ memory edge consistency
            let has_memory_config = ai_step
                .config
                .as_ref()
                .and_then(|c| c.memory.as_ref())
                .is_some();
            let has_memory_edge = !memory_edges.is_empty();

            if has_memory_config && !has_memory_edge {
                result
                    .errors
                    .push(ValidationError::AiAgentMemoryConfigWithoutEdge {
                        step_id: step_id.clone(),
                    });
            }
            if has_memory_edge && !has_memory_config {
                result
                    .errors
                    .push(ValidationError::AiAgentMemoryEdgeWithoutConfig {
                        step_id: step_id.clone(),
                    });
            }

            // === MCP edge validation ===
            // Each `mcp.<toolset>` edge must:
            //   1. point to an Agent step
            //   2. that Agent's `agent_id` must be "mcp"
            //   3. the suffix after "mcp." must be non-empty
            //   4. no two edges from this AI Agent may share the same suffix
            let mcp_edges: Vec<&runtara_dsl::ExecutionPlanEdge> = graph
                .execution_plan
                .iter()
                .filter(|e| {
                    e.from_step == *step_id
                        && e.label.as_deref().is_some_and(|l| l.starts_with("mcp."))
                })
                .collect();

            let mut seen_suffixes: HashSet<String> = HashSet::new();
            for edge in &mcp_edges {
                let label = edge
                    .label
                    .as_deref()
                    .expect("filtered to Some(label) above");
                let suffix = &label[4..]; // strip "mcp."

                if suffix.is_empty() {
                    result
                        .errors
                        .push(ValidationError::AiAgentMcpEdgeEmptySuffix {
                            step_id: step_id.clone(),
                            label: label.to_string(),
                        });
                    continue;
                }

                if !seen_suffixes.insert(suffix.to_string()) {
                    result
                        .errors
                        .push(ValidationError::AiAgentMcpEdgeDuplicateSuffix {
                            step_id: step_id.clone(),
                            toolset: suffix.to_string(),
                        });
                }

                match graph.steps.get(&edge.to_step) {
                    Some(Step::Agent(agent_step)) => {
                        if agent_step.agent_id != "mcp" {
                            result
                                .errors
                                .push(ValidationError::AiAgentMcpEdgeWrongAgentId {
                                    step_id: step_id.clone(),
                                    target_step_id: edge.to_step.clone(),
                                    label: label.to_string(),
                                    actual_agent_id: agent_step.agent_id.clone(),
                                });
                        }
                    }
                    _ => {
                        result.errors.push(ValidationError::AiAgentMcpEdgeNotAgent {
                            step_id: step_id.clone(),
                            target_step_id: edge.to_step.clone(),
                            label: label.to_string(),
                        });
                    }
                }
            }

            // === W072: WaitForSignal tools never run their onWait subgraph ===
            // A tool edge (any label except next/onError/memory/mcp.*) whose
            // target is a WaitForSignal step emits the durable wait, but the
            // tool lowering ignores `onWait` entirely (parity with the
            // generated path) — warn so authors don't rely on dead logic.
            for edge in &graph.execution_plan {
                if edge.from_step != *step_id {
                    continue;
                }
                let Some(ref label) = edge.label else {
                    continue;
                };
                if label == "next"
                    || label == "onError"
                    || label == "memory"
                    || label.starts_with("mcp.")
                {
                    continue;
                }
                if let Some(Step::WaitForSignal(wait_step)) = graph.steps.get(&edge.to_step)
                    && wait_step.on_wait.is_some()
                {
                    result
                        .warnings
                        .push(ValidationWarning::OnWaitIgnoredForAiAgentTool {
                            step_id: step_id.clone(),
                            tool_label: label.clone(),
                            wait_step_id: edge.to_step.clone(),
                        });
                }
            }
        }
    }

    // Recurse into subgraphs
    for step in graph.steps.values() {
        match step {
            Step::Split(split_step) => {
                result.in_subgraph(&split_step.id, |result| {
                    validate_ai_agent_steps(&split_step.subgraph, result)
                });
            }
            Step::While(while_step) => {
                result.in_subgraph(&while_step.id, |result| {
                    validate_ai_agent_steps(&while_step.subgraph, result)
                });
            }
            _ => {}
        }
    }
}

// ============================================================================
// Template Validation Utilities
// ============================================================================

/// Validate that a minijinja template string has correct syntax.
/// Returns Some(error_message) if the template has a parse error.
fn validate_template_syntax(template_str: &str) -> Option<String> {
    let mut env = minijinja::Environment::new();
    match env.add_template("__check", template_str) {
        Ok(_) => None,
        Err(e) => Some(format!("Template syntax error: {e}")),
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_dsl::{
        AgentStep, AiAgentStep, EmbedWorkflowStep, FinishStep, LogLevel, LogStep, ReferenceValue,
    };

    /// Validator unit tests run against a committed snapshot of the real
    /// component `meta.json` for the agents these tests reference
    /// (transform / http / object-model / utils) — NOT the static agent
    /// registry. Regenerate the fixture with `emit-meta` if those agents'
    /// schemas change. The object-model agent's id is the canonical kebab
    /// `object-model`, exactly as the production catalog advertises it; the
    /// validator's id-specific rules and `AgentCatalog` lookups canonicalize
    /// ids, so tests that author the legacy snake `object_model` still resolve.
    /// See `tests/catalog/agent_catalog.json`.
    pub(super) fn test_catalog() -> runtara_dsl::agent_meta::AgentCatalog {
        runtara_dsl::agent_meta::AgentCatalog::from_json(include_str!(
            "../tests/catalog/agent_catalog.json"
        ))
        .expect("agent_catalog.json fixture should parse")
    }

    fn create_agent_step(id: &str, agent_id: &str, mapping: Option<InputMapping>) -> Step {
        // Use a real capability for the agent
        let capability_id = if agent_id == "transform" {
            "extract".to_string() // requires `value` (array) + `property_path` (string)
        } else if agent_id == "http" {
            "http-request".to_string()
        } else {
            "extract".to_string() // Default to transform/extract
        };
        Step::Agent(AgentStep {
            id: id.to_string(),
            name: None,
            agent_id: agent_id.to_string(),
            capability_id,
            connection_id: None,
            connection_ref: None,
            input_mapping: mapping,
            max_retries: None,
            retry_delay: None,
            timeout: None,
            breakpoint: None,
            durable: None,
        })
    }

    fn create_finish_step(id: &str, mapping: Option<InputMapping>) -> Step {
        Step::Finish(FinishStep {
            id: id.to_string(),
            name: None,
            input_mapping: mapping,
            breakpoint: None,
        })
    }

    fn create_log_step(id: &str, context: Option<InputMapping>) -> Step {
        Step::Log(LogStep {
            id: id.to_string(),
            name: None,
            level: LogLevel::Info,
            message: "test".to_string(),
            context,
            breakpoint: None,
        })
    }

    fn ref_value(path: &str) -> MappingValue {
        MappingValue::Reference(ReferenceValue {
            value: path.to_string(),
            type_hint: None,
            default: None,
        })
    }

    fn schema_field(field_type: SchemaFieldType) -> SchemaField {
        SchemaField {
            field_type,
            description: None,
            required: false,
            default: None,
            example: None,
            items: None,
            enum_values: None,
            enum_options: None,
            integration: None,
            label: None,
            placeholder: None,
            order: None,
            format: None,
            min: None,
            max: None,
            pattern: None,
            properties: None,
            visible_when: None,
            required_when: None,
            nullable: None,
        }
    }

    fn object_schema_field(properties: HashMap<String, SchemaField>) -> SchemaField {
        let mut field = schema_field(SchemaFieldType::Object);
        field.properties = Some(properties);
        field
    }

    fn create_basic_graph(steps: HashMap<String, Step>, entry_point: &str) -> ExecutionGraph {
        ExecutionGraph {
            name: None,
            description: None,
            steps,
            entry_point: entry_point.to_string(),
            execution_plan: vec![],
            variables: HashMap::new(),
            input_schema: HashMap::new(),
            output_schema: HashMap::new(),
            notes: None,
            nodes: None,
            edges: None,
            ..Default::default()
        }
    }

    #[test]
    fn test_finish_output_missing_name_is_rejected() {
        let mut mapping = InputMapping::new();
        mapping.insert("".to_string(), ref_value("data.order_id"));

        let mut steps = HashMap::new();
        steps.insert(
            "finish".to_string(),
            create_finish_step("finish", Some(mapping)),
        );
        let graph = create_basic_graph(steps, "finish");

        let result = validate_workflow(&graph, &test_catalog());

        assert!(result.errors.iter().any(|error| matches!(
            error,
            ValidationError::FinishOutputMissingName { step_id } if step_id == "finish"
        )));
    }

    #[test]
    fn test_finish_output_empty_reference_source_is_rejected() {
        let mut mapping = InputMapping::new();
        mapping.insert("orderId".to_string(), ref_value("   "));

        let mut steps = HashMap::new();
        steps.insert(
            "finish".to_string(),
            create_finish_step("finish", Some(mapping)),
        );
        let graph = create_basic_graph(steps, "finish");

        let result = validate_workflow(&graph, &test_catalog());

        assert!(result.errors.iter().any(|error| matches!(
            error,
            ValidationError::FinishOutputMissingSource {
                step_id,
                output_name,
            } if step_id == "finish" && output_name == "orderId"
        )));
    }

    #[test]
    fn test_finish_output_empty_template_source_is_rejected() {
        let mut mapping = InputMapping::new();
        mapping.insert(
            "summary".to_string(),
            MappingValue::Template(runtara_dsl::TemplateValue {
                value: " ".to_string(),
            }),
        );

        let mut steps = HashMap::new();
        steps.insert(
            "finish".to_string(),
            create_finish_step("finish", Some(mapping)),
        );
        let graph = create_basic_graph(steps, "finish");

        let result = validate_workflow(&graph, &test_catalog());

        assert!(result.errors.iter().any(|error| matches!(
            error,
            ValidationError::FinishOutputMissingSource {
                step_id,
                output_name,
            } if step_id == "finish" && output_name == "summary"
        )));
    }

    #[test]
    fn test_finish_output_empty_immediate_string_source_is_rejected() {
        let mut mapping = InputMapping::new();
        mapping.insert(
            "status".to_string(),
            MappingValue::Immediate(runtara_dsl::ImmediateValue {
                value: serde_json::Value::String(" ".to_string()),
            }),
        );

        let mut steps = HashMap::new();
        steps.insert(
            "finish".to_string(),
            create_finish_step("finish", Some(mapping)),
        );
        let graph = create_basic_graph(steps, "finish");

        let result = validate_workflow(&graph, &test_catalog());

        assert!(result.errors.iter().any(|error| matches!(
            error,
            ValidationError::FinishOutputMissingSource {
                step_id,
                output_name,
            } if step_id == "finish" && output_name == "status"
        )));
    }

    // === Graph Structure Tests ===

    #[test]
    fn test_empty_workflow() {
        let graph = create_basic_graph(HashMap::new(), "start");
        let result = validate_workflow(&graph, &test_catalog());
        assert!(result.has_errors());
        assert!(
            result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::EmptyWorkflow))
        );
    }

    #[test]
    fn test_entry_point_not_found() {
        let mut steps = HashMap::new();
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let graph = create_basic_graph(steps, "nonexistent");
        let result = validate_workflow(&graph, &test_catalog());
        assert!(result.has_errors());
        assert!(result.errors.iter().any(
            |e| matches!(e, ValidationError::EntryPointNotFound { entry_point, .. } if entry_point == "nonexistent")
        ));
    }

    #[test]
    fn test_valid_simple_workflow() {
        let mut steps = HashMap::new();
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let graph = create_basic_graph(steps, "finish");
        let result = validate_workflow(&graph, &test_catalog());
        // Finish step with no outgoing edges is valid
        assert!(!result.has_errors());
    }

    // === Agent Validation Tests ===

    #[test]
    fn test_agent_capability_requires_connection_id_when_static_metadata_requires_connection() {
        let mut input_mapping = InputMapping::new();
        input_mapping.insert(
            "schema_name".to_string(),
            MappingValue::Immediate(runtara_dsl::ImmediateValue {
                value: serde_json::json!("Product"),
            }),
        );

        let mut steps = HashMap::new();
        steps.insert(
            "query".to_string(),
            Step::Agent(AgentStep {
                id: "query".to_string(),
                name: None,
                agent_id: "object_model".to_string(),
                capability_id: "query-instances".to_string(),
                connection_id: None,
                connection_ref: None,
                input_mapping: Some(input_mapping),
                max_retries: None,
                retry_delay: None,
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );

        let graph = create_basic_graph(steps, "query");
        let result = validate_workflow(&graph, &test_catalog());

        assert!(result.errors.iter().any(|error| matches!(
            error,
            ValidationError::AgentMissingConnection {
                step_id,
                agent_id,
                capability_id,
            } if step_id == "query"
                && agent_id == "object_model"
                && capability_id == "query-instances"
        )));
    }

    #[test]
    fn test_agent_capability_accepts_present_connection_id() {
        let mut input_mapping = InputMapping::new();
        input_mapping.insert(
            "schema_name".to_string(),
            MappingValue::Immediate(runtara_dsl::ImmediateValue {
                value: serde_json::json!("Product"),
            }),
        );

        let mut steps = HashMap::new();
        steps.insert(
            "query".to_string(),
            Step::Agent(AgentStep {
                id: "query".to_string(),
                name: None,
                agent_id: "object_model".to_string(),
                capability_id: "query-instances".to_string(),
                connection_id: Some("conn-postgres".to_string()),
                connection_ref: None,
                input_mapping: Some(input_mapping),
                max_retries: None,
                retry_delay: None,
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );

        let graph = create_basic_graph(steps, "query");
        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            !result
                .errors
                .iter()
                .any(|error| matches!(error, ValidationError::AgentMissingConnection { .. }))
        );
    }

    #[test]
    fn test_agent_connection_ref_satisfies_connection_requirement() {
        let mut input_mapping = InputMapping::new();
        input_mapping.insert(
            "schema_name".to_string(),
            MappingValue::Immediate(runtara_dsl::ImmediateValue {
                value: serde_json::json!("Product"),
            }),
        );

        let mut steps = HashMap::new();
        steps.insert(
            "query".to_string(),
            Step::Agent(AgentStep {
                id: "query".to_string(),
                name: None,
                agent_id: "object_model".to_string(),
                capability_id: "query-instances".to_string(),
                // No literal id — bound at runtime via a `connection` input.
                connection_id: None,
                connection_ref: Some(MappingValue::Reference(runtara_dsl::ReferenceValue {
                    value: "data.db".to_string(),
                    type_hint: None,
                    default: None,
                })),
                input_mapping: Some(input_mapping),
                max_retries: None,
                retry_delay: None,
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );

        let graph = create_basic_graph(steps, "query");
        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            !result
                .errors
                .iter()
                .any(|error| matches!(error, ValidationError::AgentMissingConnection { .. })),
            "connection_ref should satisfy E026, got {:?}",
            result.errors
        );
    }

    #[test]
    fn test_http_agent_connection_id_remains_optional() {
        let mut input_mapping = InputMapping::new();
        input_mapping.insert(
            "url".to_string(),
            MappingValue::Immediate(runtara_dsl::ImmediateValue {
                value: serde_json::json!("https://example.com"),
            }),
        );

        let mut steps = HashMap::new();
        steps.insert(
            "request".to_string(),
            Step::Agent(AgentStep {
                id: "request".to_string(),
                name: None,
                agent_id: "http".to_string(),
                capability_id: "http-request".to_string(),
                connection_id: None,
                connection_ref: None,
                input_mapping: Some(input_mapping),
                max_retries: None,
                retry_delay: None,
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );

        let graph = create_basic_graph(steps, "request");
        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            !result
                .errors
                .iter()
                .any(|error| matches!(error, ValidationError::AgentMissingConnection { .. }))
        );
    }

    #[test]
    fn test_ai_agent_empty_connection_id_is_missing() {
        let mut steps = HashMap::new();
        steps.insert(
            "assistant".to_string(),
            Step::AiAgent(AiAgentStep {
                id: "assistant".to_string(),
                name: None,
                connection_id: Some("   ".to_string()),
                connection_ref: None,
                config: None,
                breakpoint: None,
                durable: None,
            }),
        );

        let graph = create_basic_graph(steps, "assistant");
        let result = validate_workflow(&graph, &test_catalog());

        assert!(result.errors.iter().any(|error| matches!(
            error,
            ValidationError::AiAgentMissingConnection { step_id } if step_id == "assistant"
        )));
    }

    // === MCP Edge Validation Tests ===

    fn ai_agent_with_connection(id: &str) -> Step {
        use runtara_dsl::{AiAgentConfig, ImmediateValue, MappingValue};
        Step::AiAgent(AiAgentStep {
            id: id.to_string(),
            name: None,
            connection_id: Some("conn-openai".to_string()),
            connection_ref: None,
            config: Some(AiAgentConfig {
                system_prompt: MappingValue::Immediate(ImmediateValue {
                    value: serde_json::json!("you are helpful"),
                }),
                user_prompt: MappingValue::Immediate(ImmediateValue {
                    value: serde_json::json!("hi"),
                }),
                legacy_provider: Some(Box::new(MappingValue::Immediate(ImmediateValue {
                    value: serde_json::json!("openai"),
                }))),
                model: Some(Box::new(MappingValue::Immediate(ImmediateValue {
                    value: serde_json::json!("gpt-4o"),
                }))),
                max_iterations: None,
                temperature: None,
                max_tokens: None,
                max_retries: None,
                retry_delay: None,
                turn_timeout: None,
                memory: None,
                output_schema: None,
            }),
            breakpoint: None,
            durable: None,
        })
    }

    #[test]
    fn ai_agent_runtime_parameter_references_are_collected_for_validation() {
        fn reference(path: &str, type_hint: runtara_dsl::ValueType) -> MappingValue {
            MappingValue::Reference(ReferenceValue {
                value: path.to_string(),
                type_hint: Some(type_hint),
                default: None,
            })
        }

        let mut step = ai_agent_with_connection("ai");
        let Step::AiAgent(ai) = &mut step else {
            panic!("expected ai step");
        };
        let config = ai.config.as_mut().expect("config");
        config.legacy_provider = Some(Box::new(reference(
            "data.provider",
            runtara_dsl::ValueType::String,
        )));
        config.model = Some(Box::new(reference(
            "data.model",
            runtara_dsl::ValueType::String,
        )));
        config.temperature = Some(Box::new(reference(
            "data.temperature",
            runtara_dsl::ValueType::Number,
        )));
        config.max_tokens = Some(Box::new(reference(
            "data.maxTokens",
            runtara_dsl::ValueType::Integer,
        )));

        let references = collect_references_from_step(&step);
        assert!(!references.iter().any(|actual| actual == "data.provider"));
        for expected in ["data.model", "data.temperature", "data.maxTokens"] {
            assert!(
                references.iter().any(|actual| actual == expected),
                "missing {expected}: {references:?}"
            );
        }
    }

    fn mcp_agent_step(id: &str) -> Step {
        Step::Agent(AgentStep {
            id: id.to_string(),
            name: None,
            agent_id: "mcp".to_string(),
            capability_id: "mcp-tool-search".to_string(),
            connection_id: Some("conn-mcp".to_string()),
            connection_ref: None,
            input_mapping: None,
            max_retries: None,
            retry_delay: None,
            timeout: None,
            breakpoint: None,
            durable: None,
        })
    }

    fn edge(from: &str, to: &str, label: Option<&str>) -> runtara_dsl::ExecutionPlanEdge {
        runtara_dsl::ExecutionPlanEdge {
            from_step: from.to_string(),
            to_step: to.to_string(),
            label: label.map(|s| s.to_string()),
            condition: None,
            priority: None,
        }
    }

    #[test]
    fn test_mcp_edge_to_valid_target_is_ok() {
        let mut steps = HashMap::new();
        steps.insert("ai".to_string(), ai_agent_with_connection("ai"));
        steps.insert("linear".to_string(), mcp_agent_step("linear"));
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "ai");
        graph.execution_plan = vec![
            edge("ai", "linear", Some("mcp.linear")),
            edge("ai", "finish", Some("next")),
        ];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            !result.errors.iter().any(|e| matches!(
                e,
                ValidationError::AiAgentMcpEdgeNotAgent { .. }
                    | ValidationError::AiAgentMcpEdgeWrongAgentId { .. }
                    | ValidationError::AiAgentMcpEdgeEmptySuffix { .. }
                    | ValidationError::AiAgentMcpEdgeDuplicateSuffix { .. }
            )),
            "no MCP errors expected, got: {:?}",
            result.errors
        );
    }

    fn mcp_with_ordinary_tool(label: &str, reverse: bool) -> ExecutionGraph {
        let mut graph: ExecutionGraph =
            serde_json::from_str(include_str!("../tests/fixtures/ai_agent_mcp.json")).unwrap();
        graph.steps.insert(
            "ordinary".into(),
            create_agent_step("ordinary", "transform", None),
        );
        graph
            .execution_plan
            .push(edge("ai", "ordinary", Some(label)));
        if reverse {
            graph.execution_plan.reverse();
        }
        graph
    }

    #[test]
    fn mcp_generated_names_reject_ordinary_tool_collisions_in_either_order() {
        for label in ["github_search", "github_invoke"] {
            for reverse in [false, true] {
                for timeout in [None, Some(0), Some(400)] {
                    let mut graph = mcp_with_ordinary_tool(label, reverse);
                    let Step::Agent(provider) = graph.steps.get_mut("mcp_github").unwrap() else {
                        unreachable!()
                    };
                    provider.timeout = timeout;
                    let result = validate_workflow(&graph, &test_catalog());
                    let collisions: Vec<_> = result
                        .errors
                        .iter()
                        .filter(|error| {
                            matches!(error, ValidationError::AiAgentDuplicateToolLabel { .. })
                        })
                        .collect();
                    assert_eq!(
                        collisions.len(),
                        1,
                        "{label}, reverse={reverse}, timeout={timeout:?}: {:?}",
                        result.errors
                    );
                    assert!(
                        matches!(collisions[0], ValidationError::AiAgentDuplicateToolLabel { step_id, label: actual } if step_id == "ai" && actual == label)
                    );
                    assert_eq!(collisions[0].code(), "E110");
                }
            }
        }
    }

    #[test]
    fn mcp_generated_names_allow_distinct_labels_and_separate_callers() {
        for label in [
            "github",
            "github_search_extra",
            "github_invoke_extra",
            "other_search",
        ] {
            let graph = mcp_with_ordinary_tool(label, false);
            let support = crate::direct_wasm::analyze_direct_wasm_support(&graph);
            assert!(support.supported, "{label}: {support:?}");
            let result = validate_workflow(&graph, &test_catalog());
            assert!(
                !result.errors.iter().any(|error| matches!(
                    error,
                    ValidationError::AiAgentDuplicateToolLabel { .. }
                )),
                "{label}: {:?}",
                result.errors
            );
        }
        for label in ["github_search", "github_invoke"] {
            let mut graph = mcp_with_ordinary_tool(label, false);
            graph
                .steps
                .insert("other_ai".into(), ai_agent_with_connection("other_ai"));
            graph.execution_plan.last_mut().unwrap().from_step = "other_ai".into();
            graph
                .execution_plan
                .push(edge("ai", "other_ai", Some("next")));
            graph
                .execution_plan
                .retain(|edge| !(edge.from_step == "ai" && edge.to_step == "finish"));
            graph
                .execution_plan
                .push(edge("other_ai", "finish", Some("next")));
            let result = validate_workflow(&graph, &test_catalog());
            assert!(
                !result.errors.iter().any(|error| matches!(
                    error,
                    ValidationError::AiAgentDuplicateToolLabel { .. }
                )),
                "{label}: {:?}",
                result.errors
            );
        }
    }

    #[test]
    fn mcp_generated_names_rejected_in_nested_graphs_and_public_compilation() {
        use crate::direct_wasm::{
            DirectCompilationInput, DirectCompileError, compile_direct_workflow,
        };
        use serde_json::json;

        for label in ["github_search", "github_invoke"] {
            for scope in ["root", "While", "Split", "EmbedWorkflow"] {
                let child = mcp_with_ordinary_tool(label, false);
                let mut children = Vec::new();
                let graph = match scope {
                    "While" | "Split" => {
                        let step = if scope == "While" {
                            json!({"id":"outer","stepType":"While","config":{"maxIterations":1},
                                "condition":{"type":"operation","op":"EQ","arguments":[{"valueType":"immediate","value":1},{"valueType":"immediate","value":1}]},"subgraph":child})
                        } else {
                            json!({"id":"outer","stepType":"Split","config":{"value":{"valueType":"immediate","value":[{}]},"sequential":true},"subgraph":child})
                        };
                        serde_json::from_value(json!({"entryPoint":"outer","steps":{
                            "outer":step,"finish":{"id":"finish","stepType":"Finish"}},
                            "executionPlan":[{"fromStep":"outer","toStep":"finish"}]}))
                        .unwrap()
                    }
                    "EmbedWorkflow" => {
                        children.push(crate::ChildWorkflowInput {
                            step_id: "outer".into(),
                            workflow_id: "child".into(),
                            version_requested: "latest".into(),
                            version_resolved: 1,
                            execution_graph: child,
                        });
                        serde_json::from_value(json!({"entryPoint":"outer","steps":{
                            "outer":{"id":"outer","stepType":"EmbedWorkflow","childWorkflowId":"child","childVersion":"latest"},
                            "finish":{"id":"finish","stepType":"Finish"}},
                            "executionPlan":[{"fromStep":"outer","toStep":"finish"}]})).unwrap()
                    }
                    _ => child,
                };
                let closure_children: Vec<_> = children
                    .iter()
                    .map(|child| ClosureChildGraph {
                        workflow_id: child.workflow_id.clone(),
                        version: child.version_resolved,
                        execution_graph: child.execution_graph.clone(),
                    })
                    .collect();
                let result =
                    validate_workflow_closure("root", &graph, &test_catalog(), &closure_children);
                let expected_origin = (scope == "EmbedWorkflow").then_some(("child", 1));
                assert!(
                    result
                        .errors()
                        .any(|(origin, error)| origin == expected_origin
                            && matches!(error,
                    ValidationError::AiAgentDuplicateToolLabel { step_id, label: actual }
                    if step_id == "ai" && actual == label)),
                    "{scope}: {result:?}"
                );

                let dir = tempfile::tempdir().unwrap();
                let error = compile_direct_workflow(DirectCompilationInput {
                    workflow_id: "mcp-name-collision".into(),
                    version: 1,
                    source_checksum: None,
                    execution_graph: graph,
                    child_workflows: children,
                    output_dir: dir.path().into(),
                    track_events: false,
                    agent_catalog: None,
                    agent_slug: None,
                })
                .unwrap_err();
                let DirectCompileError::Unsupported { report } = error else {
                    panic!("expected a public support rejection for {scope}: {error:?}");
                };
                assert!(
                    report
                        .unsupported
                        .iter()
                        .any(|feature| feature.feature == "ai-agent-tool-name-collision"
                            && feature.step_id.as_deref() == Some("ai")
                            && feature.reason.contains(label)),
                    "{scope}: {report:?}"
                );
                assert_eq!(
                    std::fs::read_dir(dir.path()).unwrap().count(),
                    0,
                    "invalid graph must not produce artifacts: {scope}"
                );
            }
        }
    }

    #[test]
    fn test_mcp_edge_with_empty_suffix_fails() {
        let mut steps = HashMap::new();
        steps.insert("ai".to_string(), ai_agent_with_connection("ai"));
        steps.insert("linear".to_string(), mcp_agent_step("linear"));
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "ai");
        graph.execution_plan = vec![
            edge("ai", "linear", Some("mcp.")),
            edge("ai", "finish", Some("next")),
        ];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::AiAgentMcpEdgeEmptySuffix { .. }))
        );
    }

    #[test]
    fn test_mcp_edge_to_non_agent_step_fails() {
        let mut steps = HashMap::new();
        steps.insert("ai".to_string(), ai_agent_with_connection("ai"));
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "ai");
        graph.execution_plan = vec![edge("ai", "finish", Some("mcp.linear"))];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::AiAgentMcpEdgeNotAgent { .. }))
        );
    }

    #[test]
    fn test_mcp_edge_to_wrong_agent_id_fails() {
        let mut steps = HashMap::new();
        steps.insert("ai".to_string(), ai_agent_with_connection("ai"));
        // An Agent step targeting transform, NOT mcp.
        steps.insert("tx".to_string(), create_agent_step("tx", "transform", None));
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "ai");
        graph.execution_plan = vec![
            edge("ai", "tx", Some("mcp.something")),
            edge("ai", "finish", Some("next")),
        ];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(result.errors.iter().any(|e| matches!(
            e,
            ValidationError::AiAgentMcpEdgeWrongAgentId { actual_agent_id, .. } if actual_agent_id == "transform"
        )));
    }

    #[test]
    fn test_mcp_edge_duplicate_suffix_fails() {
        let mut steps = HashMap::new();
        steps.insert("ai".to_string(), ai_agent_with_connection("ai"));
        steps.insert("linear_a".to_string(), mcp_agent_step("linear_a"));
        steps.insert("linear_b".to_string(), mcp_agent_step("linear_b"));
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "ai");
        graph.execution_plan = vec![
            edge("ai", "linear_a", Some("mcp.linear")),
            edge("ai", "linear_b", Some("mcp.linear")),
            edge("ai", "finish", Some("next")),
        ];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(result.errors.iter().any(|e| matches!(
            e,
            ValidationError::AiAgentMcpEdgeDuplicateSuffix { toolset, .. } if toolset == "linear"
        )));
    }

    // === Reference Tests ===

    #[test]
    fn test_invalid_step_reference() {
        let mut steps = HashMap::new();
        let mut mapping = HashMap::new();
        mapping.insert("data".to_string(), ref_value("steps.nonexistent.outputs"));
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "agent");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "agent".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(result.has_errors());
        assert!(result.errors.iter().any(
            |e| matches!(e, ValidationError::InvalidStepReference { referenced_step_id, .. } if referenced_step_id == "nonexistent")
        ));
    }

    #[test]
    fn test_invalid_reference_path_double_dots() {
        let mut steps = HashMap::new();
        let mut mapping = HashMap::new();
        mapping.insert("data".to_string(), ref_value("steps..outputs"));
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "agent");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "agent".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(result.has_errors());
        assert!(
            result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::InvalidReferencePath { .. }))
        );
    }

    fn validate_data_reference_with_schema_key(reference: &str, key: &str) -> ValidationResult {
        let mut mapping = HashMap::new();
        mapping.insert("value".to_string(), ref_value(reference));

        let mut steps = HashMap::new();
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );

        let mut graph = create_basic_graph(steps, "agent");
        graph
            .input_schema
            .insert(key.to_string(), schema_field(SchemaFieldType::String));

        validate_workflow(&graph, &test_catalog())
    }

    /// A bracket body is one opaque key, so `data["a..b"]` names the literal
    /// key `a..b` — the runtime resolves it, and the validator must not reject
    /// it for the dots in its spelling.
    #[test]
    fn test_consecutive_dots_inside_bracket_key_are_part_of_the_key() {
        let declared = validate_data_reference_with_schema_key(r#"data["a..b"]"#, "a..b");
        assert!(
            !declared.errors.iter().any(|error| matches!(
                error,
                ValidationError::InvalidReferencePath { .. }
                    | ValidationError::UndefinedDataReference { .. }
            )),
            "declared key `a..b` must validate: {:?}",
            declared.errors
        );

        // No longer short-circuited: an undeclared dotted key now reaches the
        // schema walk and is rejected there, by name.
        let undeclared = validate_data_reference_with_schema_key(r#"data["x..y"]"#, "a..b");
        assert!(
            !undeclared
                .errors
                .iter()
                .any(|error| matches!(error, ValidationError::InvalidReferencePath { .. })),
            "`x..y` is a well-formed key: {:?}",
            undeclared.errors
        );
        assert!(
            undeclared.errors.iter().any(|error| matches!(
                error,
                ValidationError::UndefinedDataReference { field_name, .. }
                    if field_name == "x..y"
            )),
            "undeclared key `x..y` must be rejected by the schema walk: {:?}",
            undeclared.errors
        );
    }

    #[test]
    fn test_consecutive_dots_outside_bracket_key_stay_rejected() {
        for reference in [
            r#"data["a..b"]..c"#,
            "data..a",
            r#"data.a..b["c"]"#,
            "data[a..b",
        ] {
            let result = validate_data_reference_with_schema_key(reference, "a..b");
            assert!(
                result.errors.iter().any(|error| matches!(
                    error,
                    ValidationError::InvalidReferencePath { reference_path, reason, .. }
                        if reference_path == reference && reason.contains("consecutive dots")
                )),
                "`{reference}` must stay rejected: {:?}",
                result.errors
            );
        }
    }

    /// Same rule on the template path. Templates only surface dotted attribute
    /// access today, so the guard is exercised directly.
    #[test]
    fn test_template_consecutive_dots_guard_ignores_bracket_keys() {
        let mut graph = create_basic_graph(HashMap::new(), "agent");
        graph
            .input_schema
            .insert("a..b".to_string(), schema_field(SchemaFieldType::String));
        let step_ids = HashSet::new();
        let variable_names = HashSet::new();
        let adjacency = HashMap::new();
        let context = TemplateStaticReferenceContext {
            graph: &graph,
            step_ids: &step_ids,
            variable_names: &variable_names,
            available_variables: &[],
            data_scope: DataScope::RequireSchema,
            adjacency: &adjacency,
        };
        let check = |reference: &str| {
            let mut result = ValidationResult::default();
            validate_template_static_reference("agent", reference, true, &context, &mut result);
            result
                .warnings
                .into_iter()
                .filter_map(|warning| match warning {
                    ValidationWarning::TemplateReferenceIssue { reason, .. } => Some(reason),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        assert_eq!(check(r#"data["a..b"]"#), Vec::<String>::new());

        let undeclared = check(r#"data["x..y"]"#);
        assert!(
            !undeclared.is_empty()
                && undeclared
                    .iter()
                    .all(|reason| !reason.contains("consecutive dots")),
            "`x..y` must reach the schema check: {undeclared:?}"
        );

        let dotted = check("data..a");
        assert!(
            dotted
                .iter()
                .any(|reason| reason.contains("consecutive dots")),
            "{dotted:?}"
        );

        assert_eq!(check(r#"data[""]"#), ["empty bracket key"]);
        assert_eq!(check("data[a"), ["unterminated bracket (missing `]`)"]);
        assert_eq!(check(r#"data["a]"#), ["unclosed quote in bracket key"]);
        assert_eq!(check("data.a]"), ["stray `]` outside a bracket"]);

        let undeclared = check(r#"data["a]b"]"#);
        assert!(
            !undeclared.is_empty()
                && undeclared
                    .iter()
                    .all(|reason| !reason.contains("quote") && !reason.contains("stray")),
            "`a]b` is a well-formed key and must reach the schema check: {undeclared:?}"
        );
    }

    /// An empty bracket key yields no segment, so `data[""]` used to resolve
    /// to the whole `data` object while skipping the schema check entirely.
    #[test]
    fn test_empty_bracket_key_is_rejected() {
        for reference in [
            "data[]",
            r#"data[""]"#,
            "data['']",
            r#"data[ "" ]"#,
            "variables['']",
            "steps.agent.outputs[ ]",
            "data[].a",
        ] {
            let result = validate_data_reference_with_schema_key(reference, "a");
            assert!(
                result.errors.iter().any(|error| matches!(
                    error,
                    ValidationError::InvalidReferencePath { reference_path, reason, .. }
                        if reference_path == reference && reason == "empty bracket key"
                )),
                "`{reference}` must be rejected: {:?}",
                result.errors
            );
        }
    }

    /// An unterminated `[` swallows the rest of the path as one key, so
    /// `data[a` is a malformed path rather than a reference to key `a`.
    #[test]
    fn test_unterminated_bracket_is_rejected() {
        for (reference, expected) in [
            ("data[a", "unterminated bracket (missing `]`)"),
            ("data[", "unterminated bracket (missing `]`)"),
            (r#"data["a"#, "unterminated bracket (missing `]`)"),
            // Consecutive dots take precedence, as before.
            ("data[a..b", "empty path segment (consecutive dots)"),
        ] {
            let result = validate_data_reference_with_schema_key(reference, "a");
            assert!(
                result.errors.iter().any(|error| matches!(
                    error,
                    ValidationError::InvalidReferencePath { reference_path, reason, .. }
                        if reference_path == reference && reason == expected
                )),
                "`{reference}` must be rejected with `{expected}`: {:?}",
                result.errors
            );
        }
    }

    /// A quoted key runs to its closing quote, so `data["a]b"]` names the key
    /// `a]b`. Its body used to end at the first `]`, so the schema walk looked
    /// for a key `"a` and the runtime resolved `"a` then `b"]` to null.
    #[test]
    fn test_quoted_key_containing_close_bracket_is_one_key() {
        for reference in [r#"data["a]b"]"#, "data['a]b']", r#"data[ "a]b" ]"#] {
            let declared = validate_data_reference_with_schema_key(reference, "a]b");
            assert!(
                !declared.errors.iter().any(|error| matches!(
                    error,
                    ValidationError::InvalidReferencePath { .. }
                        | ValidationError::UndefinedDataReference { .. }
                )),
                "`{reference}` must validate against declared key `a]b`: {:?}",
                declared.errors
            );
        }

        let undeclared = validate_data_reference_with_schema_key(r#"data["x]y"]"#, "a]b");
        assert!(
            undeclared.errors.iter().any(|error| matches!(
                error,
                ValidationError::UndefinedDataReference { field_name, .. }
                    if field_name == "x]y"
            )),
            "undeclared key `x]y` must be rejected by name: {:?}",
            undeclared.errors
        );
    }

    /// A malformed quoted key or a stray `]` resolves to keys the author never
    /// wrote, so it is rejected rather than checked as those keys.
    #[test]
    fn test_malformed_quoted_key_and_stray_close_bracket_are_rejected() {
        let unclosed = "unclosed quote in bracket key";
        let text_after = "text after the closing quote of a bracket key (expected `]`)";
        let stray = "stray `]` outside a bracket";
        for (reference, expected) in [
            (r#"data["a]"#, unclosed),
            ("data['a\"]", unclosed),
            (r#"variables["a].b"#, unclosed),
            (r#"data["a"b"]"#, text_after),
            // A dropped closing quote, closed by the next key's opening one.
            (r#"data["a].b["c"]"#, text_after),
            ("data.a]", stray),
            ("data.a]b", stray),
            ("data.items[0]]", stray),
            ("steps.agent.outputs.x]", stray),
            // Missing the `]` as well: still reported as unterminated.
            (r#"data["a"#, "unterminated bracket (missing `]`)"),
            // Missing only the `]`, with one inside the quotes.
            (r#"data["a]b""#, "unterminated bracket (missing `]`)"),
            (r#"variables["a]b""#, "unterminated bracket (missing `]`)"),
        ] {
            let result = validate_data_reference_with_schema_key(reference, "a");
            assert!(
                result.errors.iter().any(|error| matches!(
                    error,
                    ValidationError::InvalidReferencePath { reference_path, reason, .. }
                        if reference_path == reference && reason == expected
                )),
                "`{reference}` must be rejected with `{expected}`: {:?}",
                result.errors
            );
        }
    }

    /// A graph with `reference` placed in one location that never passes
    /// through an input mapping. `data.a` is declared in the input schema.
    fn graph_with_unmapped_reference(location: &str, reference: &str) -> ExecutionGraph {
        let reference = serde_json::to_string(reference).unwrap();
        let eq = format!(
            r#"{{"type":"operation","op":"EQ","arguments":[
                {{"valueType":"reference","value":{reference}}},
                {{"valueType":"immediate","value":1}}]}}"#
        );
        let always = r#"{"type":"operation","op":"EQ","arguments":[
                {"valueType":"immediate","value":1},{"valueType":"immediate","value":1}]}"#;
        let (entry, step, edge_condition) = match location {
            "conditional" => (
                "check",
                format!(r#""check": {{"id":"check","stepType":"Conditional","condition":{eq}}},"#),
                None,
            ),
            "filter_condition" => (
                "check",
                format!(
                    r#""check": {{"id":"check","stepType":"Filter","config":{{
                        "value":{{"valueType":"immediate","value":[1]}},"condition":{eq}}}}},"#
                ),
                None,
            ),
            "filter_value" => (
                "check",
                format!(
                    r#""check": {{"id":"check","stepType":"Filter","config":{{
                        "value":{{"valueType":"reference","value":{reference}}},"condition":{always}}}}},"#
                ),
                None,
            ),
            "edge_condition" => (
                "check",
                r#""check": {"id":"check","stepType":"Log","message":"x","level":"info"},"#
                    .to_string(),
                Some(eq.clone()),
            ),
            other => panic!("unknown location {other}"),
        };
        let edge = match edge_condition {
            Some(condition) => {
                format!(r#"{{"fromStep":"check","toStep":"finish","condition":{condition}}}"#)
            }
            None => r#"{"fromStep":"check","toStep":"finish"}"#.to_string(),
        };
        let json = format!(
            r#"{{
              "entryPoint": "{entry}",
              "executionPlan": [{edge}],
              "steps": {{
                {step}
                "finish": {{"id":"finish","stepType":"Finish"}}
              }},
              "inputSchema": {{"a": {{"type": "string"}}}}
            }}"#
        );
        serde_json::from_str(&json).unwrap_or_else(|e| panic!("{location}: {e}\n{json}"))
    }

    fn malformed_path_errors<'a>(
        result: &'a ValidationResult,
        reference: &str,
    ) -> Vec<&'a ValidationError> {
        result
            .errors
            .iter()
            .filter(|error| {
                matches!(
                    error,
                    ValidationError::InvalidReferencePath { reference_path, .. }
                        if reference_path == reference
                )
            })
            .collect()
    }

    /// Conditions, bare config values and edge conditions never pass through
    /// an input mapping, and used to skip the malformed-path check entirely —
    /// `data[""]` in a condition resolved to the whole `data` object.
    #[test]
    fn test_malformed_paths_are_rejected_outside_input_mappings() {
        for location in [
            "conditional",
            "filter_condition",
            "filter_value",
            "edge_condition",
        ] {
            for reference in [r#"data[""]"#, "data[a", "steps..check", "data."] {
                let graph = graph_with_unmapped_reference(location, reference);
                let result = validate_workflow(&graph, &test_catalog());
                assert_eq!(
                    malformed_path_errors(&result, reference).len(),
                    1,
                    "{location}: `{reference}` must be rejected exactly once: {:?}",
                    result.errors
                );
            }

            let graph = graph_with_unmapped_reference(location, "data.a");
            let result = validate_workflow(&graph, &test_catalog());
            assert!(
                malformed_path_errors(&result, "data.a").is_empty(),
                "{location}: `data.a` is well-formed: {:?}",
                result.errors
            );
        }
    }

    /// A malformed path is reported once. The root checks used to run on the
    /// tokenizer's repaired segments too, adding an undefined field/variable
    /// error named after a key the author never wrote.
    #[test]
    fn test_malformed_mapping_reference_reports_a_single_error() {
        for reference in [
            "data[foo",
            "variables[x",
            r#"data[""]"#,
            "data.",
            "variables.x.",
        ] {
            let result = validate_data_reference_with_schema_key(reference, "a");
            assert_eq!(
                malformed_path_errors(&result, reference).len(),
                1,
                "`{reference}` must be rejected exactly once: {:?}",
                result.errors
            );
            assert!(
                !result.errors.iter().any(|error| matches!(
                    error,
                    ValidationError::UndefinedDataReference { .. }
                        | ValidationError::UndefinedVariableReference { .. }
                        | ValidationError::UnknownVariable { .. }
                )),
                "`{reference}` must not also report its repaired key: {:?}",
                result.errors
            );
        }
    }

    #[test]
    fn test_trailing_dot_is_rejected() {
        for reference in ["data.", "variables.x.", r#"data["a"]."#] {
            let result = validate_data_reference_with_schema_key(reference, "a");
            assert!(
                result.errors.iter().any(|error| matches!(
                    error,
                    ValidationError::InvalidReferencePath { reference_path, reason, .. }
                        if reference_path == reference
                            && reason == "empty path segment (trailing dot)"
                )),
                "`{reference}` must be rejected: {:?}",
                result.errors
            );
        }

        // Inside a closed bracket the dot belongs to the key.
        let result = validate_data_reference_with_schema_key(r#"data["a."]"#, "a.");
        assert!(
            !result
                .errors
                .iter()
                .any(|error| matches!(error, ValidationError::InvalidReferencePath { .. })),
            "{:?}",
            result.errors
        );
    }

    /// One step of every type, with every reference-bearing field set to a
    /// distinct reference built by `r(field)`. The `match` in
    /// [`step_type_label`] is exhaustive, so a new step type does not compile
    /// until it is added here.
    fn one_step_of_every_type(r: impl Fn(&str) -> serde_json::Value) -> Vec<(String, Step)> {
        let cond = |field: &str| {
            serde_json::json!({"type":"operation","op":"EQ","arguments":[
                r(field), {"valueType":"immediate","value":1}]})
        };
        let subgraph = serde_json::json!({
            "entryPoint":"inner",
            "steps":{"inner":{"id":"inner","stepType":"Finish"}}
        });
        [
            serde_json::json!({"id":"finish","stepType":"Finish",
                "inputMapping":{"o":r("finish.inputMapping")}}),
            serde_json::json!({"id":"agent","stepType":"Agent","agentId":"transform",
                "capabilityId":"extract",
                "inputMapping":{"i":r("agent.inputMapping")},
                "connectionRef":r("agent.connectionRef")}),
            serde_json::json!({"id":"conditional","stepType":"Conditional",
                "condition":cond("conditional.condition")}),
            serde_json::json!({"id":"split","stepType":"Split","subgraph":subgraph,
                "config":{"value":r("split.value"),"variables":{"v":r("split.variables")}}}),
            serde_json::json!({"id":"switch","stepType":"Switch",
                "config":{"value":r("switch.value"),
                          "cases":[{"matchType":"EQ","match":1,
                                    "output":{"o":r("switch.cases.output")}}],
                          "default":[r("switch.default")]}}),
            serde_json::json!({"id":"embed","stepType":"EmbedWorkflow",
                "childWorkflowId":"child","childVersion":"latest",
                "inputMapping":{"i":r("embed.inputMapping")}}),
            serde_json::json!({"id":"while","stepType":"While",
                "condition":cond("while.condition"),"subgraph":subgraph,
                "config":{"variables":{"v":r("while.variables")}}}),
            serde_json::json!({"id":"log","stepType":"Log","message":"m",
                "context":{"c":r("log.context")}}),
            serde_json::json!({"id":"error","stepType":"Error","code":"E","message":"m",
                "context":{"c":r("error.context")}}),
            serde_json::json!({"id":"filter","stepType":"Filter",
                "config":{"value":r("filter.value"),"condition":cond("filter.condition")}}),
            serde_json::json!({"id":"groupby","stepType":"GroupBy",
                "config":{"value":r("groupby.value"),"key":"k"}}),
            serde_json::json!({"id":"delay","stepType":"Delay",
                "durationMs":r("delay.durationMs")}),
            serde_json::json!({"id":"waitsignal","stepType":"WaitForSignal",
                "timeoutMs":r("waitsignal.timeoutMs"),
                "action":{"correlation":{"c":r("waitsignal.correlation")},
                          "context":{"c":r("waitsignal.context")}}}),
            serde_json::json!({"id":"waitinstances","stepType":"WaitForInstances",
                "instanceIds":r("waitinstances.instanceIds"),
                "timeoutMs":r("waitinstances.timeoutMs")}),
            serde_json::json!({"id":"setstate","stepType":"SetState",
                "values":{"k":r("setstate.values")}}),
            serde_json::json!({"id":"getstate","stepType":"GetState"}),
            serde_json::json!({"id":"aiagent","stepType":"AiAgent",
                "connectionRef":r("aiagent.connectionRef"),
                "config":{"systemPrompt":r("aiagent.systemPrompt"),
                          "userPrompt":r("aiagent.userPrompt"),
                          "model":r("aiagent.model"),
                          "temperature":r("aiagent.temperature"),
                          "maxTokens":r("aiagent.maxTokens"),
                          "memory":{"conversationId":r("aiagent.conversationId")}}}),
        ]
        .into_iter()
        .map(|json| {
            let id = json["id"].as_str().unwrap().to_string();
            let step = serde_json::from_value::<Step>(json.clone())
                .unwrap_or_else(|e| panic!("{e}: {json}"));
            (id, step)
        })
        .collect()
    }

    fn step_type_label(step: &Step) -> &'static str {
        match step {
            Step::Finish(_) => "Finish",
            Step::Agent(_) => "Agent",
            Step::Conditional(_) => "Conditional",
            Step::Split(_) => "Split",
            Step::Switch(_) => "Switch",
            Step::EmbedWorkflow(_) => "EmbedWorkflow",
            Step::While(_) => "While",
            Step::Log(_) => "Log",
            Step::Error(_) => "Error",
            Step::Filter(_) => "Filter",
            Step::GroupBy(_) => "GroupBy",
            Step::Delay(_) => "Delay",
            Step::WaitForSignal(_) => "WaitForSignal",
            Step::WaitForInstances(_) => "WaitForInstances",
            Step::SetState(_) => "SetState",
            Step::GetState(_) => "GetState",
            Step::AiAgent(_) => "AiAgent",
        }
    }

    /// References the reference phase passes to `validate_step_reference`.
    fn reference_phase_references(step: &Step) -> HashSet<String> {
        let mut refs = Vec::new();
        for mapping in collect_step_mappings(step) {
            extract_references_from_input_mapping(mapping, &mut refs);
        }
        let connection_ref = match step {
            Step::Agent(agent_step) => agent_step.connection_ref.as_ref(),
            Step::AiAgent(ai_step) => ai_step.connection_ref.as_ref(),
            _ => None,
        };
        if let Some(value) = connection_ref {
            extract_references_from_mapping_value(value, &mut refs);
        }
        refs.extend(collect_unmapped_step_references(step));
        refs.into_iter().collect()
    }

    /// `validate_reference_root` skips a malformed path silently because the
    /// reference phase has already reported it. That is only sound while the
    /// reference phase sees every reference the root phase does — the two are
    /// fed by separate collectors, so pin it here for every step type.
    #[test]
    fn test_root_phase_references_are_a_subset_of_the_reference_phase() {
        let steps = one_step_of_every_type(
            |field| serde_json::json!({"valueType":"reference","value":format!("data.{field}")}),
        );
        assert_eq!(steps.len(), 17, "one step per Step variant");

        for (_, step) in &steps {
            let reference_phase = reference_phase_references(step);
            let (item_refs, loop_refs) = collect_step_scoped_references(step);
            let root_phase: HashSet<String> = collect_references_from_step(step)
                .into_iter()
                .chain(item_refs)
                .chain(loop_refs)
                .collect();
            let missing: Vec<_> = root_phase.difference(&reference_phase).collect();
            assert!(
                missing.is_empty(),
                "{}: the root phase checks {missing:?}, which the reference phase never sees",
                step_type_label(step)
            );
        }
    }

    /// Every reference-bearing field, end to end: a malformed path anywhere is
    /// rejected exactly once.
    #[test]
    fn test_malformed_paths_are_rejected_once_in_every_step_field() {
        let steps = one_step_of_every_type(
            |field| serde_json::json!({"valueType":"reference","value":format!("data[\"\"].{field}")}),
        );
        let expected: Vec<String> = steps
            .iter()
            .flat_map(|(_, step)| reference_phase_references(step))
            .collect();
        assert_eq!(
            expected.len(),
            31,
            "every field set in the fixture is walked: {expected:?}"
        );

        let mut graph = create_basic_graph(HashMap::new(), "finish");
        for (id, step) in steps {
            graph.steps.insert(id, step);
        }
        let result = validate_workflow(&graph, &test_catalog());
        for reference in &expected {
            assert_eq!(
                malformed_path_errors(&result, reference).len(),
                1,
                "`{reference}` must be rejected exactly once: {:?}",
                result.errors
            );
        }
    }

    /// An empty path in every reference-bearing field is one E011 per field
    /// and never an E126. A Split's `config.variables` and a `connectionRef`
    /// never reach the root check, so `""` there used to save, and resolved
    /// to the whole scope at run time.
    #[test]
    fn test_empty_paths_are_rejected_once_in_every_step_field() {
        let steps =
            one_step_of_every_type(|_| serde_json::json!({"valueType":"reference","value":""}));
        let mut graph = create_basic_graph(HashMap::new(), "finish");
        for (id, step) in steps {
            graph.steps.insert(id, step);
        }
        let result = validate_workflow(&graph, &test_catalog());
        // The fixture sets 31 reference fields; see
        // `test_malformed_paths_are_rejected_once_in_every_step_field`.
        assert_eq!(
            malformed_path_errors(&result, "").len(),
            31,
            "{:?}",
            result.errors
        );
        assert!(
            !result
                .errors
                .iter()
                .any(|error| matches!(error, ValidationError::UnknownReferenceRoot { .. })),
            "{:?}",
            result.errors
        );
    }

    /// A malformed path naming a later step used to add a `StepNotYetExecuted`
    /// for the tokenizer's repaired step id on top of the E011.
    #[test]
    fn test_malformed_path_to_later_step_reports_no_ordering_error() {
        for reference in [
            "steps..later.outputs",
            "steps[later",
            "steps.later.outputs.",
        ] {
            let json = format!(
                r#"{{
                  "entryPoint": "check",
                  "executionPlan": [
                    {{"fromStep":"check","toStep":"later"}},
                    {{"fromStep":"check","toStep":"finish","condition":{{
                      "type":"operation","op":"EQ","arguments":[
                        {{"valueType":"reference","value":{reference_json}}},
                        {{"valueType":"immediate","value":1}}]}}}}
                  ],
                  "steps": {{
                    "check": {{"id":"check","stepType":"Conditional","condition":{{
                      "type":"operation","op":"EQ","arguments":[
                        {{"valueType":"reference","value":{reference_json}}},
                        {{"valueType":"immediate","value":1}}]}}}},
                    "later": {{"id":"later","stepType":"Finish","inputMapping":{{}}}},
                    "finish": {{"id":"finish","stepType":"Finish"}}
                  }}
                }}"#,
                reference_json = serde_json::to_string(reference).unwrap()
            );
            let graph: ExecutionGraph = serde_json::from_str(&json).unwrap();
            let result = validate_workflow(&graph, &test_catalog());
            assert!(
                !malformed_path_errors(&result, reference).is_empty(),
                "`{reference}`: {:?}",
                result.errors
            );
            assert!(
                !result
                    .errors
                    .iter()
                    .any(|error| matches!(error, ValidationError::StepNotYetExecuted { .. })),
                "`{reference}` must not also report an ordering error: {:?}",
                result.errors
            );
        }
    }

    /// Well-formed bracket keys — including a quoted blank key, which is a
    /// real key — stay accepted.
    #[test]
    fn test_well_formed_bracket_keys_are_not_malformed() {
        for (reference, key) in [
            (r#"data[" "]"#, " "),
            ("data['a']", "a"),
            (r#"data["a..b"]"#, "a..b"),
        ] {
            let result = validate_data_reference_with_schema_key(reference, key);
            assert!(
                !result
                    .errors
                    .iter()
                    .any(|error| matches!(error, ValidationError::InvalidReferencePath { .. })),
                "`{reference}` is well-formed: {:?}",
                result.errors
            );
        }
    }

    /// `split` (a Split, whose outputs are an array) runs before the Switch
    /// `sw`, and `later` runs after it. `output` is the single case's output
    /// and `default` the Switch's default.
    fn switch_output_graph(
        output: serde_json::Value,
        default: Option<serde_json::Value>,
    ) -> ExecutionGraph {
        let mut config = serde_json::json!({
            "value": {"valueType": "reference", "value": "data.x"},
            "cases": [{"matchType": "EQ", "match": 1, "output": output}]
        });
        if let Some(default) = default {
            config["default"] = default;
        }
        serde_json::from_value(serde_json::json!({
            "entryPoint": "split",
            "inputSchema": {"items": {"type": "array"}, "x": {"type": "integer"}},
            "variables": {"known": {"type": "string", "value": "v"}},
            "executionPlan": [
                {"fromStep": "split", "toStep": "sw"},
                {"fromStep": "sw", "toStep": "later"},
                {"fromStep": "later", "toStep": "finish"}
            ],
            "steps": {
                "split": {"id": "split", "stepType": "Split",
                    "config": {"value": {"valueType": "reference", "value": "data.items"}},
                    "subgraph": {"entryPoint": "body",
                        "steps": {"body": {"id": "body", "stepType": "Finish"}}}},
                "sw": {"id": "sw", "stepType": "Switch", "config": config},
                "later": {"id": "later", "stepType": "Log", "message": "m"},
                "finish": {"id": "finish", "stepType": "Finish"}
            }
        }))
        .unwrap()
    }

    /// Every place a Switch output can hold a reference: directly as a case
    /// output or the `default`, and nested in an array, an object or a
    /// `composite` wrapper, all of which the runtime resolves.
    fn switch_output_placements(
        reference_value: serde_json::Value,
    ) -> Vec<(&'static str, ExecutionGraph)> {
        let r = serde_json::json!({"valueType": "reference", "value": reference_value});
        let constant = serde_json::json!("c");
        vec![
            ("case output", switch_output_graph(r.clone(), None)),
            (
                "default",
                switch_output_graph(constant.clone(), Some(r.clone())),
            ),
            (
                "array in a case output",
                switch_output_graph(serde_json::json!([1, r.clone()]), None),
            ),
            (
                "object in the default",
                switch_output_graph(
                    constant.clone(),
                    Some(serde_json::json!({"a": {"b": r.clone()}})),
                ),
            ),
            (
                "composite in a case output",
                switch_output_graph(
                    serde_json::json!({"valueType": "composite", "value": {"k": r}}),
                    None,
                ),
            ),
        ]
    }

    /// Switch case outputs and `default` used to be skipped by every
    /// reference check, so each of these saved cleanly. Each must now be the
    /// one error the graph has, reported against the Switch, in every
    /// placement and in both spellings.
    #[test]
    fn test_switch_output_references_are_validated() {
        type Expect = fn(&ValidationError) -> bool;
        let cases: &[(&str, Expect)] = &[
            ("steps.gone.outputs.x", |e| {
                matches!(e, ValidationError::InvalidStepReference { step_id, referenced_step_id, .. }
                    if step_id == "sw" && referenced_step_id == "gone")
            }),
            ("steps['gone'].outputs.x", |e| {
                matches!(e, ValidationError::InvalidStepReference { step_id, referenced_step_id, .. }
                    if step_id == "sw" && referenced_step_id == "gone")
            }),
            ("", |e| {
                matches!(e, ValidationError::InvalidReferencePath { step_id, reference_path, reason }
                    if step_id == "sw" && reference_path.is_empty() && reason == "empty reference path")
            }),
            (
                "steps.",
                |e| matches!(e, ValidationError::InvalidReferencePath { step_id, .. } if step_id == "sw"),
            ),
            (
                "steps['split",
                |e| matches!(e, ValidationError::InvalidReferencePath { step_id, .. } if step_id == "sw"),
            ),
            ("steps.split.outputs.result", |e| {
                matches!(e, ValidationError::ReferenceNonObjectTraversal { step_id, attempted_field, .. }
                    if step_id == "sw" && attempted_field == "result")
            }),
            ("steps['split'].outputs['result']", |e| {
                matches!(e, ValidationError::ReferenceNonObjectTraversal { step_id, attempted_field, .. }
                    if step_id == "sw" && attempted_field == "result")
            }),
            ("steps.later.outputs", |e| {
                matches!(e, ValidationError::StepNotYetExecuted { step_id, referenced_step_id }
                    if step_id == "sw" && referenced_step_id == "later")
            }),
            ("steps[\"later\"].outputs", |e| {
                matches!(e, ValidationError::StepNotYetExecuted { step_id, referenced_step_id }
                    if step_id == "sw" && referenced_step_id == "later")
            }),
            ("data.missing", |e| {
                matches!(e, ValidationError::UndefinedDataReference { step_id, field_name, .. }
                    if step_id == "sw" && field_name == "missing")
            }),
            ("data['missing']", |e| {
                matches!(e, ValidationError::UndefinedDataReference { step_id, field_name, .. }
                    if step_id == "sw" && field_name == "missing")
            }),
            ("variables.nope", |e| {
                matches!(e, ValidationError::UndefinedVariableReference { step_id, variable_name, .. }
                    if step_id == "sw" && variable_name == "nope")
            }),
            ("variables['nope']", |e| {
                matches!(e, ValidationError::UndefinedVariableReference { step_id, variable_name, .. }
                    if step_id == "sw" && variable_name == "nope")
            }),
            ("stepz.split", |e| {
                matches!(e, ValidationError::UnknownReferenceRoot { step_id, root, .. }
                    if step_id == "sw" && root == "stepz")
            }),
        ];

        for (reference, expect) in cases {
            for (placement, graph) in switch_output_placements(serde_json::json!(reference)) {
                let result = validate_workflow(&graph, &test_catalog());
                assert!(
                    matches!(result.errors.as_slice(), [error] if expect(error)),
                    "`{reference}` in a Switch {placement}: {:?}",
                    result.errors
                );
            }
        }
    }

    /// The walk follows the runtime: an `immediate` is returned as written and
    /// a reference's own `default` is a literal, so neither is looked into,
    /// and a `template` is never rendered there.
    #[test]
    fn test_switch_output_valid_and_literal_references_are_accepted() {
        let gone = serde_json::json!({"valueType": "reference", "value": "steps.gone"});
        for output in [
            serde_json::json!({"valueType": "reference", "value": "steps.split.outputs"}),
            serde_json::json!({"valueType": "reference", "value": "steps['split'].outputs[0]"}),
            serde_json::json!({"valueType": "reference", "value": "steps[\"split\"].outputs.-1"}),
            serde_json::json!({"valueType": "reference", "value": "data['x']"}),
            serde_json::json!({"valueType": "reference", "value": "variables.known"}),
            serde_json::json!({"valueType": "reference", "value": "steps.__error.message"}),
            serde_json::json!({"valueType": "immediate", "value": gone.clone()}),
            serde_json::json!({"valueType": "reference", "value": "data.x", "default": gone}),
            serde_json::json!({"valueType": "template", "value": "{{ steps.gone.outputs }}"}),
        ] {
            let graph = switch_output_graph(output.clone(), Some(output.clone()));
            let result = validate_workflow(&graph, &test_catalog());
            assert!(!result.has_errors(), "{output}: {:?}", result.errors);
        }
    }

    /// A typed mapping value cannot hold a reference whose `value` is not a
    /// string, but a Switch output is bare JSON and used to save one. The
    /// runtime fails the step on it ("reference mapping value must be a
    /// string path"), so it is rejected once, in every placement.
    #[test]
    fn test_switch_output_non_string_reference_value_is_rejected() {
        for (value, type_name) in [
            (serde_json::json!(42), "integer"),
            (serde_json::json!(null), "null"),
            (serde_json::json!(true), "boolean"),
            (serde_json::json!(["steps.split"]), "array"),
            (
                serde_json::json!({"valueType": "reference", "value": "steps.gone"}),
                "object",
            ),
        ] {
            let expected_path = value.to_string();
            let expected_reason = format!("reference value must be a string path, not {type_name}");
            for (placement, graph) in switch_output_placements(value.clone()) {
                let result = validate_workflow(&graph, &test_catalog());
                assert!(
                    matches!(
                        result.errors.as_slice(),
                        [ValidationError::InvalidReferencePath { step_id, reference_path, reason }]
                            if step_id == "sw"
                                && *reference_path == expected_path
                                && *reason == expected_reason
                    ),
                    "`{value}` in a Switch {placement}: {:?}",
                    result.errors
                );
            }
        }
    }

    #[test]
    fn test_switch_output_self_reference_warns() {
        let graph = switch_output_graph(
            serde_json::json!({"valueType": "reference", "value": "steps['sw'].outputs"}),
            None,
        );
        let result = validate_workflow(&graph, &test_catalog());
        assert!(!result.has_errors(), "{:?}", result.errors);
        assert!(
            result.warnings.iter().any(|w| matches!(
                w,
                ValidationWarning::SelfReference { step_id, .. } if step_id == "sw"
            )),
            "{:?}",
            result.warnings
        );
    }

    /// An empty path has no root, so it used to reach the root check and be
    /// rejected as an unrecognized root named `''`. It is reported as a
    /// malformed path instead, once, in every field.
    #[test]
    fn test_empty_reference_path_is_malformed_not_an_unknown_root() {
        let graph: ExecutionGraph = serde_json::from_value(serde_json::json!({
            "entryPoint": "log",
            "executionPlan": [{"fromStep": "log", "toStep": "finish"}],
            "steps": {
                "log": {"id": "log", "stepType": "Log", "message": "m",
                    "context": {"c": {"valueType": "reference", "value": ""}}},
                "finish": {"id": "finish", "stepType": "Finish"}
            }
        }))
        .unwrap();
        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            matches!(
                result.errors.as_slice(),
                [ValidationError::InvalidReferencePath { step_id, reference_path, reason }]
                    if step_id == "log" && reference_path.is_empty() && reason == "empty reference path"
            ),
            "{:?}",
            result.errors
        );
    }

    /// A `connection_ref` referencing a nonexistent step must fail at save
    /// time like any input-mapping reference — previously it was excluded
    /// from reference validation and only failed opaquely at runtime.
    #[test]
    fn test_connection_ref_reference_is_validated() {
        let mut steps = HashMap::new();
        let mut agent = match create_agent_step("agent", "transform", None) {
            Step::Agent(agent_step) => agent_step,
            _ => unreachable!(),
        };
        agent.connection_ref = Some(ref_value("steps.no_such_step.outputs.conn"));
        steps.insert("agent".to_string(), Step::Agent(agent));
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "agent");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "agent".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.has_errors(),
            "a connection_ref to a nonexistent step must be a save-time error"
        );
    }

    // === Configuration Warning Tests ===

    #[test]
    fn test_high_retry_count_warning() {
        let mut steps = HashMap::new();
        steps.insert(
            "agent".to_string(),
            Step::Agent(AgentStep {
                id: "agent".to_string(),
                name: None,
                agent_id: "transform".to_string(),
                capability_id: "map".to_string(),
                connection_id: None,
                connection_ref: None,
                input_mapping: None,
                max_retries: Some(100),
                retry_delay: None,
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "agent");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "agent".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(result.has_warnings());
        assert!(result.warnings.iter().any(|w| matches!(
            w,
            ValidationWarning::HighRetryCount {
                max_retries: 100,
                ..
            }
        )));
    }

    // === Child Workflow Tests ===

    #[test]
    fn test_invalid_child_version() {
        let mut steps = HashMap::new();
        steps.insert(
            "start_child".to_string(),
            Step::EmbedWorkflow(EmbedWorkflowStep {
                id: "start_child".to_string(),
                name: None,
                child_workflow_id: "child-workflow".to_string(),
                child_version: runtara_dsl::ChildVersion::Latest("invalid".to_string()),
                input_mapping: None,
                max_retries: None,
                retry_delay: None,
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "start_child");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "start_child".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(result.has_errors());
        assert!(
            result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::InvalidChildVersion { .. }))
        );
    }

    #[test]
    fn test_valid_child_version_latest() {
        let mut steps = HashMap::new();
        steps.insert(
            "start_child".to_string(),
            Step::EmbedWorkflow(EmbedWorkflowStep {
                id: "start_child".to_string(),
                name: None,
                child_workflow_id: "child-workflow".to_string(),
                child_version: runtara_dsl::ChildVersion::Latest("latest".to_string()),
                input_mapping: None,
                max_retries: None,
                retry_delay: None,
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "start_child");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "start_child".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            !result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::InvalidChildVersion { .. }))
        );
    }

    // === Helper Function Tests ===

    #[test]
    fn test_levenshtein_distance() {
        assert_eq!(levenshtein_distance("http", "http"), 0);
        // "http" → "htpp": h=h, t=t, t≠p (sub), p=p → distance 1
        assert_eq!(levenshtein_distance("http", "htpp"), 1);
        // "transform" → "transfrom": transf-r-o-m vs transf-o-r-m → 2 swaps = 2 substitutions
        assert_eq!(levenshtein_distance("transform", "transfrom"), 2);
        assert_eq!(levenshtein_distance("", "abc"), 3);
        assert_eq!(levenshtein_distance("abc", ""), 3);
    }

    #[test]
    fn test_find_similar_name() {
        let candidates = vec![
            "http".to_string(),
            "transform".to_string(),
            "utils".to_string(),
        ];
        assert_eq!(
            find_similar_name("htpp", &candidates),
            Some("http".to_string())
        );
        assert_eq!(
            find_similar_name("transfrom", &candidates),
            Some("transform".to_string())
        );
        assert_eq!(find_similar_name("completely_different", &candidates), None);
    }

    #[test]
    fn test_format_duration() {
        assert_eq!(format_duration(500), "500ms");
        assert_eq!(format_duration(1500), "1.5s");
        assert_eq!(format_duration(90_000), "1.5min");
        assert_eq!(format_duration(5_400_000), "1.5h");
    }

    #[test]
    fn test_extract_step_id_bracket_notation() {
        assert_eq!(
            extract_step_id_from_reference("steps['my-step'].outputs"),
            Some("my-step".to_string())
        );
        assert_eq!(
            extract_step_id_from_reference("steps[\"my-step\"].outputs"),
            Some("my-step".to_string())
        );
    }

    #[test]
    fn test_extract_step_id_dot_notation() {
        assert_eq!(
            extract_step_id_from_reference("steps.my_step.outputs"),
            Some("my_step".to_string())
        );
        assert_eq!(
            extract_step_id_from_reference("steps.another_step.outputs.data"),
            Some("another_step".to_string())
        );
        // Edge case: just steps.step_id
        assert_eq!(
            extract_step_id_from_reference("steps.simple"),
            Some("simple".to_string())
        );
    }

    #[test]
    fn test_extract_step_id_non_step_reference() {
        // References that don't start with "steps." should return None
        assert_eq!(extract_step_id_from_reference("variables.foo"), None);
        assert_eq!(extract_step_id_from_reference("inputs.data"), None);
        assert_eq!(extract_step_id_from_reference("foo.bar"), None);
    }

    #[test]
    fn bare_error_reference_warns_with_canonical_suggestion() {
        let steps = HashSet::new();
        let step_types = HashMap::new();
        let vars = HashSet::new();

        // Bare `__error.*` (the historically-documented form) warns (W053) but
        // is not an error — the runtime mirrors it to the source root.
        let mut bare = ValidationResult::default();
        validate_reference(
            "handler",
            "__error.message",
            &steps,
            &step_types,
            &vars,
            &mut bare,
        );
        assert!(!bare.has_errors());
        assert!(matches!(
            bare.warnings.as_slice(),
            [ValidationWarning::BareErrorReference { suggested_path, .. }]
                if suggested_path == "steps.__error.message"
        ));

        // Canonical `steps.__error.*` does not warn (`__error` is a reserved
        // implicit step id, so it is also not an InvalidStepReference error).
        let mut canonical = ValidationResult::default();
        validate_reference(
            "handler",
            "steps.__error.message",
            &steps,
            &step_types,
            &vars,
            &mut canonical,
        );
        assert!(!canonical.has_errors());
        assert!(!canonical.has_warnings());
    }

    /// The `error` alias of the bare root warns like `__error`, and a field
    /// the error context never has is flagged on every spelling.
    #[test]
    fn error_context_alias_and_unknown_fields_warn() {
        let codes = |reference: &str| {
            let mut result = ValidationResult::default();
            validate_reference(
                "handler",
                reference,
                &HashSet::new(),
                &HashMap::new(),
                &HashSet::new(),
                &mut result,
            );
            assert!(!result.has_errors(), "{reference}: {:?}", result.errors);
            result
                .warnings
                .iter()
                .map(|warning| warning.to_string())
                .collect::<Vec<_>>()
        };
        let bare = codes("error.message");
        assert_eq!(bare.len(), 1, "{bare:?}");
        assert!(bare[0].contains("[W053]") && bare[0].contains("'steps.__error.message'"));
        assert!(codes(r#"error["code"]"#)[0].contains(r#"'steps.__error["code"]'"#));
        // The `steps.error` alias is deprecated too (C7).
        for (alias, canonical) in [
            ("steps.error.code", "'steps.__error.code'"),
            (r#"steps["error"].code"#, r#"'steps["__error"].code'"#),
        ] {
            let warned = codes(alias);
            assert_eq!(warned.len(), 1, "{alias}: {warned:?}");
            assert!(
                warned[0].contains("[W053]") && warned[0].contains(canonical),
                "{alias}: {warned:?}"
            );
        }

        for typo in [
            "steps.__error.mesage",
            "steps.error.mesage",
            "__error.mesage",
        ] {
            let warnings = codes(typo);
            assert!(
                warnings
                    .iter()
                    .any(|w| w.starts_with("[W085]") && w.contains("no 'mesage' field")),
                "{typo}: {warnings:?}"
            );
        }
        for known in [
            "steps.__error.code",
            "steps.__error.attributes.status_code",
            "steps.__error.childError.code",
            "steps.__error",
        ] {
            assert!(codes(known).is_empty(), "{known}");
        }
    }

    /// Templates read the error context like mappings: no false "step does
    /// not exist", and the same field check.
    #[test]
    fn template_error_context_references_are_checked_not_rejected() {
        let graph: ExecutionGraph = serde_json::from_value(serde_json::json!({
            "entryPoint": "done",
            "steps": {"done": {"id": "done", "stepType": "Finish", "inputMapping": {
                "ok": {"valueType": "template", "value": "{{ steps.__error.message }}"},
                "typo": {"valueType": "template", "value": "{{ steps.__error.mesage }}"}
            }}}
        }))
        .expect("graph parses");
        let warnings: Vec<String> =
            validate_workflow(&graph, &runtara_dsl::agent_meta::AgentCatalog::new())
                .warnings
                .iter()
                .map(|warning| warning.to_string())
                .collect();
        assert!(
            !warnings.iter().any(|w| w.contains("does not exist")),
            "{warnings:?}"
        );
        assert_eq!(
            warnings.iter().filter(|w| w.starts_with("[W085]")).count(),
            1,
            "{warnings:?}"
        );
    }

    /// The bare root is read with the runtime's tokenizer, so every spelling of
    /// it warns, not only the dotted one, and the suggestion stays a valid path.
    #[test]
    fn bare_error_reference_warns_for_bracket_spellings() {
        for (reference, suggested) in [
            (r#"__error["message"]"#, r#"steps.__error["message"]"#),
            (r#"["__error"].message"#, r#"steps["__error"].message"#),
            ("__error", "steps.__error"),
        ] {
            let mut result = ValidationResult::default();
            validate_reference(
                "handler",
                reference,
                &HashSet::new(),
                &HashMap::new(),
                &HashSet::new(),
                &mut result,
            );
            assert!(!result.has_errors(), "{reference}: {:?}", result.errors);
            assert!(
                matches!(
                    result.warnings.as_slice(),
                    [ValidationWarning::BareErrorReference { suggested_path, .. }]
                        if suggested_path == suggested
                ),
                "{reference}: {:?}",
                result.warnings
            );
            assert_eq!(
                reference_segments(suggested)[..2],
                ["steps", "__error"],
                "the suggestion for {reference} must be the canonical path"
            );
        }

        // A root that merely starts with `__error` is not the alias.
        let mut other = ValidationResult::default();
        validate_reference(
            "handler",
            "__errors.message",
            &HashSet::new(),
            &HashMap::new(),
            &HashSet::new(),
            &mut other,
        );
        assert!(!other.has_warnings(), "{:?}", other.warnings);
    }

    // === Output-shape preflight (reporter's `steps.split.outputs.result` bug) ===

    #[test]
    fn output_shape_preflight_flags_named_key_into_array() {
        // A Split's `outputs` is the collected array; `.result` (a named key) is
        // an E059 ReferenceNonObjectTraversal.
        let mut r = ValidationResult::default();
        validate_step_output_reference(
            "filter_step",
            "steps.split_users.outputs.result",
            "split_users",
            "Split",
            &mut r,
        );
        assert!(matches!(
            r.errors.as_slice(),
            [ValidationError::ReferenceNonObjectTraversal { actual_type, attempted_field, known_prefix, .. }]
                if actual_type == "array"
                    && attempted_field == "result"
                    && known_prefix == "steps.split_users.outputs"
        ));
    }

    #[test]
    fn output_shape_preflight_allows_index_whole_array_and_siblings() {
        // Numeric index, negative index, and the whole array are all valid; so
        // are the config-gated sibling fields a Split emits.
        for path in [
            "steps.split_users.outputs.0",
            "steps.split_users.outputs.-1",
            "steps.split_users.outputs",
            "steps.split_users.data.success",
            "steps.split_users.stats.total",
            "steps.split_users.hasFailures",
        ] {
            let mut r = ValidationResult::default();
            validate_step_output_reference("f", path, "split_users", "Split", &mut r);
            assert!(!r.has_errors(), "wrongly flagged valid path: {path}");
        }
    }

    #[test]
    fn output_shape_preflight_flags_unknown_field_on_closed_object() {
        // While's outputs is the closed object {iterations, outputs}.
        let mut bad = ValidationResult::default();
        validate_step_output_reference("f", "steps.loop.outputs.bogus", "loop", "While", &mut bad);
        assert!(matches!(
            bad.errors.as_slice(),
            [ValidationError::UndefinedReferenceField { missing_field, .. }] if missing_field == "bogus"
        ));
        for path in [
            "steps.loop.outputs.iterations",
            "steps.loop.outputs.outputs",
        ] {
            let mut ok = ValidationResult::default();
            validate_step_output_reference("f", path, "loop", "While", &mut ok);
            assert!(!ok.has_errors(), "known While field flagged: {path}");
        }
    }

    #[test]
    fn output_shape_preflight_skips_dynamic_outputs() {
        // Agent outputs are dynamic (shape from the capability) -> never flagged,
        // in either spelling.
        for path in [
            "steps.fetch.outputs.anything.nested",
            r#"steps["fetch"].outputs["anything"]"#,
        ] {
            let mut dynamic = ValidationResult::default();
            validate_step_output_reference("f", path, "fetch", "Agent", &mut dynamic);
            assert!(!dynamic.has_errors(), "dynamic output flagged: {path}");
        }
    }

    /// Bracket spellings tokenize to the same segments as the dotted form, so
    /// they are the same mistake and must be caught the same way. The check
    /// used to return early on any `[`, accepting every one of these.
    #[test]
    fn output_shape_preflight_checks_bracket_spellings() {
        let check = |path: &str, id: &str, step_type: &str| {
            let mut r = ValidationResult::default();
            validate_step_output_reference("f", path, id, step_type, &mut r);
            r.errors
        };

        for path in [
            r#"steps["split_users"].outputs.result"#,
            "steps['split_users'].outputs.result",
            r#"steps.split_users.outputs["result"]"#,
            r#"steps.split_users["outputs"]["result"]"#,
            // The tail after the checked segment used to hide it too.
            "steps.split_users.outputs.result[0]",
        ] {
            assert!(
                matches!(
                    check(path, "split_users", "Split").as_slice(),
                    [ValidationError::ReferenceNonObjectTraversal { attempted_field, known_prefix, .. }]
                        if attempted_field == "result" && known_prefix == "steps.split_users.outputs"
                ),
                "named key into a Split's array not flagged: {path}"
            );
        }

        assert!(matches!(
            check(r#"steps["loop"].outputs["bogus"]"#, "loop", "While").as_slice(),
            [ValidationError::UndefinedReferenceField { missing_field, .. }] if missing_field == "bogus"
        ));

        // A step id containing a dot is one bracketed segment; a positional
        // split on `.` could not line it up with the step id at all.
        assert!(matches!(
            check(r#"steps["a.b"].outputs.result"#, "a.b", "Split").as_slice(),
            [ValidationError::ReferenceNonObjectTraversal { attempted_field, .. }]
                if attempted_field == "result"
        ));
    }

    #[test]
    fn output_shape_preflight_allows_valid_bracket_spellings() {
        for (path, id, step_type) in [
            ("steps.split_users.outputs[0]", "split_users", "Split"),
            ("steps.split_users.outputs[-1]", "split_users", "Split"),
            (r#"steps.split_users.outputs["0"]"#, "split_users", "Split"),
            (
                "steps.split_users.outputs[0].result",
                "split_users",
                "Split",
            ),
            (
                r#"steps["split_users"]["data"]["success"]"#,
                "split_users",
                "Split",
            ),
            (r#"steps["a.b"].outputs[0]"#, "a.b", "Split"),
            (r#"steps.loop.outputs["iterations"]"#, "loop", "While"),
            (r#"steps["loop"]["outputs"]"#, "loop", "While"),
        ] {
            let mut r = ValidationResult::default();
            validate_step_output_reference("f", path, id, step_type, &mut r);
            assert!(
                !r.has_errors(),
                "wrongly flagged valid path: {path}: {:?}",
                r.errors
            );
        }
    }

    /// An element of a Split's array is addressed exactly when the runtime's
    /// array descent treats the segment as an index. `parse::<i64>` disagreed
    /// both ways: it accepted `+1` (a named key at run time, which fails) and
    /// rejected an index too large for `i64` (an out-of-range miss at run time,
    /// which resolves to null).
    #[test]
    fn output_shape_preflight_reads_array_indexes_like_the_runtime() {
        let mut signed = ValidationResult::default();
        validate_step_output_reference("f", "steps.s.outputs[+1]", "s", "Split", &mut signed);
        assert!(
            matches!(
                signed.errors.as_slice(),
                [ValidationError::ReferenceNonObjectTraversal { attempted_field, .. }]
                    if attempted_field == "+1"
            ),
            "{:?}",
            signed.errors
        );

        let mut huge = ValidationResult::default();
        validate_step_output_reference(
            "f",
            "steps.s.outputs.99999999999999999999",
            "s",
            "Split",
            &mut huge,
        );
        assert!(!huge.has_errors(), "{:?}", huge.errors);
    }

    /// End to end through the public entry point: a bracket-spelled reference
    /// into a Split's collected array is rejected at authoring time, like the
    /// dotted one, instead of deploying and failing at run time.
    #[test]
    fn validate_workflow_rejects_bracket_spelled_output_shape_mistakes() {
        let graph = |reference: &str| -> ExecutionGraph {
            serde_json::from_value(serde_json::json!({
                "steps": {
                    "split_users": { "stepType": "Split", "id": "split_users",
                        "config": { "value": { "valueType": "immediate", "value": [1] } },
                        "subgraph": {
                            "entryPoint": "item_finish",
                            "steps": { "item_finish": { "stepType": "Finish", "id": "item_finish" } }
                        } },
                    "finish": { "stepType": "Finish", "id": "finish", "inputMapping": {
                        "out": { "valueType": "reference", "value": reference }
                    } }
                },
                "entryPoint": "split_users",
                "executionPlan": [{ "fromStep": "split_users", "toStep": "finish" }]
            }))
            .unwrap()
        };
        let traversals = |reference: &str| {
            validate_workflow(&graph(reference), &test_catalog())
                .errors
                .into_iter()
                .filter(|e| matches!(e, ValidationError::ReferenceNonObjectTraversal { .. }))
                .count()
        };

        for reference in [
            "steps.split_users.outputs.result",
            r#"steps["split_users"].outputs.result"#,
            r#"steps.split_users.outputs["result"]"#,
        ] {
            assert_eq!(traversals(reference), 1, "not rejected: {reference}");
        }
        for reference in [
            r#"steps["split_users"].outputs[0]"#,
            r#"steps["split_users"].outputs"#,
        ] {
            assert_eq!(traversals(reference), 0, "wrongly rejected: {reference}");
        }
    }

    #[test]
    fn validate_reference_wires_output_shape_check() {
        // End-to-end through validate_reference: the step exists and is known to
        // be a Split, so the bad output tail is caught.
        let step_ids: HashSet<String> = ["split_users".to_string()].into_iter().collect();
        let step_types: HashMap<String, &'static str> =
            [("split_users".to_string(), "Split")].into_iter().collect();
        let vars = HashSet::new();

        let mut bad = ValidationResult::default();
        validate_reference(
            "filter",
            "steps.split_users.outputs.result",
            &step_ids,
            &step_types,
            &vars,
            &mut bad,
        );
        assert!(matches!(
            bad.errors.as_slice(),
            [ValidationError::ReferenceNonObjectTraversal { .. }]
        ));

        // The blessed bare-array reference produces no error.
        let mut good = ValidationResult::default();
        validate_reference(
            "filter",
            "steps.split_users.outputs",
            &step_ids,
            &step_types,
            &vars,
            &mut good,
        );
        assert!(!good.has_errors());
    }

    // === ValidationResult Tests ===

    #[test]
    fn test_validation_result_is_ok() {
        let result = ValidationResult::default();
        assert!(result.is_ok());
        assert!(!result.has_errors());
        assert!(!result.has_warnings());
    }

    #[test]
    fn test_validation_result_with_errors() {
        let mut result = ValidationResult::default();
        result.errors.push(ValidationError::EmptyWorkflow);
        assert!(!result.is_ok());
        assert!(result.has_errors());
    }

    #[test]
    fn test_validation_result_with_warnings() {
        let mut result = ValidationResult::default();
        result.warnings.push(ValidationWarning::SelfReference {
            step_id: "test".to_string(),
            reference_path: "steps.test.outputs".to_string(),
        });
        assert!(result.is_ok()); // Warnings don't prevent compilation
        assert!(!result.has_errors());
        assert!(result.has_warnings());
    }

    #[test]
    fn test_validation_result_merge() {
        let mut result1 = ValidationResult::default();
        result1.errors.push(ValidationError::EmptyWorkflow);

        let mut result2 = ValidationResult::default();
        result2.warnings.push(ValidationWarning::SelfReference {
            step_id: "step".to_string(),
            reference_path: "steps.step.outputs".to_string(),
        });

        result1.merge(result2);
        assert_eq!(result1.errors.len(), 1);
        assert_eq!(result1.warnings.len(), 1);
    }

    // === Error Display Tests ===

    #[test]
    fn test_error_display_entry_point_not_found() {
        let error = ValidationError::EntryPointNotFound {
            entry_point: "start".to_string(),
            available_steps: vec!["step1".to_string(), "step2".to_string()],
        };
        let display = format!("{}", error);
        assert!(display.contains("[E001]"));
        assert!(display.contains("start"));
        assert!(display.contains("step1, step2"));
    }

    #[test]
    fn test_error_display_unreachable_step() {
        let error = ValidationError::UnreachableStep {
            step_id: "orphan".to_string(),
        };
        let display = format!("{}", error);
        assert!(display.contains("[E002]"));
        assert!(display.contains("orphan"));
        assert!(display.contains("unreachable"));
    }

    #[test]
    fn test_warning_display_dangling_step() {
        let warning = ValidationWarning::DanglingStep {
            step_id: "dead_end".to_string(),
            step_type: "Agent".to_string(),
        };
        let display = format!("{}", warning);
        assert!(display.contains("[W003]"));
        assert!(display.contains("dead_end"));
        assert!(display.contains("Agent"));
    }

    #[test]
    fn test_error_display_with_suggestion() {
        let error = ValidationError::UnknownAgent {
            step_id: "step1".to_string(),
            agent_id: "htpp".to_string(),
            available_agents: vec!["http".to_string(), "transform".to_string()],
        };
        let display = format!("{}", error);
        assert!(display.contains("[E020]"));
        assert!(display.contains("htpp"));
        assert!(display.contains("Did you mean 'http'?"));
    }

    #[test]
    fn test_error_display_agent_missing_connection() {
        let error = ValidationError::AgentMissingConnection {
            step_id: "query".to_string(),
            agent_id: "object_model".to_string(),
            capability_id: "query-instances".to_string(),
        };
        let display = format!("{}", error);
        assert!(display.contains("[E026]"));
        assert!(display.contains("query"));
        assert!(display.contains("object_model:query-instances"));
        assert!(display.contains("connectionId"));
    }

    // === Warning Display Tests ===

    #[test]
    fn test_warning_display_high_retry() {
        let warning = ValidationWarning::HighRetryCount {
            step_id: "step1".to_string(),
            max_retries: 100,
            recommended_max: 50,
        };
        let display = format!("{}", warning);
        assert!(display.contains("[W030]"));
        assert!(display.contains("100"));
        assert!(display.contains("50"));
    }

    #[test]
    fn test_warning_display_long_timeout() {
        let warning = ValidationWarning::LongTimeout {
            step_id: "step1".to_string(),
            timeout_ms: 7_200_000,         // 2 hours
            recommended_max_ms: 3_600_000, // 1 hour
        };
        let display = format!("{}", warning);
        assert!(display.contains("[W034]"));
        assert!(display.contains("2.0h"));
        assert!(display.contains("1.0h"));
    }

    #[test]
    fn test_warning_display_self_reference() {
        let warning = ValidationWarning::SelfReference {
            step_id: "loop_step".to_string(),
            reference_path: "steps.loop_step.outputs.data".to_string(),
        };
        let display = format!("{}", warning);
        assert!(display.contains("[W050]"));
        assert!(display.contains("loop_step"));
        assert!(display.contains("references its own outputs"));
    }

    // === Graph Structure Edge Cases ===

    #[test]
    fn test_unreachable_step_detection() {
        let mut steps = HashMap::new();
        steps.insert("start".to_string(), create_finish_step("start", None));
        steps.insert("orphan".to_string(), create_finish_step("orphan", None));

        let graph = create_basic_graph(steps, "start");
        let result = validate_workflow(&graph, &test_catalog());

        // Finish steps get the more specific UnreachableFinish variant —
        // their absence is what causes the silent `null` fallback in
        // generated subgraph code, so it's worth calling out.
        assert!(result.errors.iter().any(|e| matches!(
            e,
            ValidationError::UnreachableFinish { step_id, .. } if step_id == "orphan"
        )));
    }

    #[test]
    fn test_dangling_agent_step() {
        let mut steps = HashMap::new();
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", None),
        );
        // No execution plan edge from agent to anywhere

        let graph = create_basic_graph(steps, "agent");
        let result = validate_workflow(&graph, &test_catalog());

        // Dangling steps are now warnings, not errors
        assert!(result.warnings.iter().any(
            |w| matches!(w, ValidationWarning::DanglingStep { step_id, .. } if step_id == "agent")
        ));
    }

    #[test]
    fn test_finish_step_allowed_no_outgoing() {
        // Finish steps don't need outgoing edges - they're terminal
        let mut steps = HashMap::new();
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let graph = create_basic_graph(steps, "finish");
        let result = validate_workflow(&graph, &test_catalog());

        // Should not have dangling step warning for Finish
        assert!(
            !result
                .warnings
                .iter()
                .any(|w| matches!(w, ValidationWarning::DanglingStep { .. }))
        );
    }

    /// Reproduces the runtime-`null` failure mode from the LLM debugging
    /// session: a Split subgraph where the inner Finish exists in `steps` but
    /// has no executionPlan edge ending at it. Validation should now flag
    /// this with the dedicated `UnreachableFinish` variant whose message
    /// explicitly tells the author to add the missing edge.
    #[test]
    fn test_unreachable_finish_in_subgraph_has_actionable_message() {
        use runtara_dsl::{
            AgentStep, ExecutionGraph, ExecutionPlanEdge, MappingValue, ReferenceValue,
            SplitConfig, SplitStep, Step,
        };
        use std::collections::HashMap;

        // Subgraph with a Finish step that's NOT wired into the executionPlan
        // — the entry_point goes to `classify` and stops there.
        let mut sub_steps = HashMap::new();
        sub_steps.insert(
            "classify".to_string(),
            Step::Agent(AgentStep {
                id: "classify".to_string(),
                name: None,
                agent_id: "transform".to_string(),
                capability_id: "passthrough".to_string(),
                connection_id: None,
                connection_ref: None,
                input_mapping: None,
                max_retries: None,
                retry_delay: None,
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );
        sub_steps.insert(
            "finish_iter".to_string(),
            Step::Finish(runtara_dsl::FinishStep {
                id: "finish_iter".to_string(),
                name: None,
                input_mapping: None,
                breakpoint: None,
            }),
        );
        let subgraph = ExecutionGraph {
            entry_point: "classify".to_string(),
            steps: sub_steps,
            execution_plan: vec![], // no edge to finish_iter — silent null bug
            ..Default::default()
        };

        let mut top_steps = HashMap::new();
        top_steps.insert(
            "split_rows".to_string(),
            Step::Split(SplitStep {
                id: "split_rows".to_string(),
                name: None,
                subgraph: Box::new(subgraph),
                config: Some(SplitConfig {
                    value: MappingValue::Reference(ReferenceValue {
                        value: "data.items".to_string(),
                        type_hint: None,
                        default: None,
                    }),
                    variables: None,
                    parallelism: None,
                    sequential: None,
                    dont_stop_on_failed: None,
                    max_retries: None,
                    retry_delay: None,
                    timeout: None,
                    allow_null: None,
                    convert_single_value: None,
                    batch_size: None,
                }),
                input_schema: HashMap::new(),
                output_schema: HashMap::new(),
                breakpoint: None,
                durable: None,
            }),
        );
        top_steps.insert(
            "finish".to_string(),
            Step::Finish(runtara_dsl::FinishStep {
                id: "finish".to_string(),
                name: None,
                input_mapping: None,
                breakpoint: None,
            }),
        );
        let graph = ExecutionGraph {
            entry_point: "split_rows".to_string(),
            steps: top_steps,
            execution_plan: vec![ExecutionPlanEdge {
                from_step: "split_rows".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            }],
            ..Default::default()
        };

        let result = validate_workflow(&graph, &test_catalog());

        let unreachable = result
            .errors
            .iter()
            .find(|e| matches!(e, ValidationError::UnreachableFinish { step_id, .. } if step_id == "finish_iter"))
            .expect("must report UnreachableFinish for the orphaned inner Finish");

        // The message must point at the missing edge, name the entry point,
        // and warn about the silent-null fallback so an LLM can self-correct.
        let msg = format!("{}", unreachable);
        assert!(msg.contains("finish_iter"), "msg={}", msg);
        assert!(msg.contains("classify"), "msg={}", msg);
        assert!(msg.contains("executionPlan"), "msg={}", msg);
        assert!(msg.contains("null"), "msg={}", msg);
    }

    // === Self-Reference Warning ===

    #[test]
    fn test_self_reference_warning() {
        let mut steps = HashMap::new();
        let mut mapping = HashMap::new();
        // Step references itself
        mapping.insert(
            "data".to_string(),
            ref_value("steps.my_step.outputs.previous"),
        );
        steps.insert(
            "my_step".to_string(),
            create_agent_step("my_step", "transform", Some(mapping)),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "my_step");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "my_step".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(result.warnings.iter().any(
            |w| matches!(w, ValidationWarning::SelfReference { step_id, .. } if step_id == "my_step")
        ));
    }

    // === Configuration Warning Edge Cases ===

    #[test]
    fn test_long_retry_delay_warning() {
        let mut steps = HashMap::new();
        steps.insert(
            "agent".to_string(),
            Step::Agent(AgentStep {
                id: "agent".to_string(),
                name: None,
                agent_id: "transform".to_string(),
                capability_id: "map".to_string(),
                connection_id: None,
                connection_ref: None,
                input_mapping: None,
                max_retries: None,
                retry_delay: Some(5_000_000), // 5000 seconds
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "agent");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "agent".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(result.warnings.iter().any(|w| matches!(
            w,
            ValidationWarning::LongRetryDelay {
                retry_delay_ms: 5_000_000,
                ..
            }
        )));
    }

    #[test]
    fn test_normal_config_no_warnings() {
        let mut steps = HashMap::new();
        steps.insert(
            "agent".to_string(),
            Step::Agent(AgentStep {
                id: "agent".to_string(),
                name: None,
                agent_id: "transform".to_string(),
                capability_id: "map".to_string(),
                connection_id: None,
                connection_ref: None,
                input_mapping: None,
                max_retries: Some(3),    // Normal
                retry_delay: Some(1000), // 1 second - normal
                timeout: Some(30_000),   // 30 seconds - normal
                breakpoint: None,
                durable: None,
            }),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "agent");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "agent".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        // Should have no configuration warnings
        let config_warnings = result.warnings.iter().any(|w| {
            matches!(
                w,
                ValidationWarning::HighRetryCount { .. }
                    | ValidationWarning::LongRetryDelay { .. }
                    | ValidationWarning::LongTimeout { .. }
            )
        });
        assert!(!config_warnings);
    }

    // === Child Workflow Version Tests ===

    #[test]
    fn test_child_version_current_valid() {
        let mut steps = HashMap::new();
        steps.insert(
            "child".to_string(),
            Step::EmbedWorkflow(EmbedWorkflowStep {
                id: "child".to_string(),
                name: None,
                child_workflow_id: "other-workflow".to_string(),
                child_version: runtara_dsl::ChildVersion::Latest("current".to_string()),
                input_mapping: None,
                max_retries: None,
                retry_delay: None,
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "child");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "child".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            !result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::InvalidChildVersion { .. }))
        );
    }

    #[test]
    fn test_child_version_specific_valid() {
        let mut steps = HashMap::new();
        steps.insert(
            "child".to_string(),
            Step::EmbedWorkflow(EmbedWorkflowStep {
                id: "child".to_string(),
                name: None,
                child_workflow_id: "other-workflow".to_string(),
                child_version: runtara_dsl::ChildVersion::Specific(5),
                input_mapping: None,
                max_retries: None,
                retry_delay: None,
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "child");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "child".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            !result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::InvalidChildVersion { .. }))
        );
    }

    #[test]
    fn test_child_version_zero_invalid() {
        let mut steps = HashMap::new();
        steps.insert(
            "child".to_string(),
            Step::EmbedWorkflow(EmbedWorkflowStep {
                id: "child".to_string(),
                name: None,
                child_workflow_id: "other-workflow".to_string(),
                child_version: runtara_dsl::ChildVersion::Specific(0),
                input_mapping: None,
                max_retries: None,
                retry_delay: None,
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "child");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "child".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(result.errors.iter().any(|e| matches!(
            e,
            ValidationError::InvalidChildVersion { reason, .. } if reason.contains("positive")
        )));
    }

    // === Levenshtein Edge Cases ===

    #[test]
    fn test_levenshtein_single_char_diff() {
        assert_eq!(levenshtein_distance("cat", "bat"), 1);
        assert_eq!(levenshtein_distance("cat", "car"), 1);
        assert_eq!(levenshtein_distance("cat", "cats"), 1);
    }

    #[test]
    fn test_levenshtein_insertions_deletions() {
        assert_eq!(levenshtein_distance("abc", "ab"), 1);
        assert_eq!(levenshtein_distance("ab", "abc"), 1);
        assert_eq!(levenshtein_distance("", ""), 0);
    }

    #[test]
    fn test_find_similar_name_no_close_match() {
        let candidates = vec!["alpha".to_string(), "beta".to_string()];
        // "xyz" is too different from any candidate
        assert_eq!(find_similar_name("xyz", &candidates), None);
    }

    #[test]
    fn test_find_similar_name_empty_candidates() {
        let candidates: Vec<String> = vec![];
        assert_eq!(find_similar_name("anything", &candidates), None);
    }

    #[test]
    fn test_find_similar_name_case_insensitive() {
        let candidates = vec!["HTTP".to_string(), "Transform".to_string()];
        assert_eq!(
            find_similar_name("http", &candidates),
            Some("HTTP".to_string())
        );
    }

    // ============================================================================
    // While Step Tests
    // ============================================================================

    fn create_while_step(
        id: &str,
        condition: runtara_dsl::ConditionExpression,
        subgraph: ExecutionGraph,
        max_iterations: Option<u32>,
    ) -> Step {
        use runtara_dsl::{WhileConfig, WhileStep};
        Step::While(WhileStep {
            id: id.to_string(),
            name: None,
            condition,
            subgraph: Box::new(subgraph),
            config: Some(WhileConfig {
                max_iterations,
                variables: None,
                timeout: None,
            }),
            breakpoint: None,
        })
    }

    fn create_lt_condition(left_ref: &str, right_ref: &str) -> runtara_dsl::ConditionExpression {
        use runtara_dsl::{
            ConditionArgument, ConditionExpression, ConditionOperation, ConditionOperator,
        };
        ConditionExpression::Operation(ConditionOperation {
            op: ConditionOperator::Lt,
            arguments: vec![
                ConditionArgument::Value(ref_value(left_ref)),
                ConditionArgument::Value(ref_value(right_ref)),
            ],
        })
    }

    fn create_simple_subgraph() -> ExecutionGraph {
        let mut steps = HashMap::new();
        steps.insert("finish".to_string(), create_finish_step("finish", None));
        ExecutionGraph {
            name: None,
            description: None,
            steps,
            entry_point: "finish".to_string(),
            execution_plan: vec![],
            variables: HashMap::new(),
            input_schema: HashMap::new(),
            output_schema: HashMap::new(),
            notes: None,
            nodes: None,
            edges: None,
            ..Default::default()
        }
    }

    #[test]
    fn test_while_step_valid_condition() {
        let mut steps = HashMap::new();

        // Create an init step that sets up counter and target
        let mut init_mapping = HashMap::new();
        init_mapping.insert("counter".to_string(), ref_value("data.counter"));
        init_mapping.insert("target".to_string(), ref_value("data.target"));
        steps.insert(
            "init".to_string(),
            create_agent_step("init", "transform", Some(init_mapping)),
        );

        // Create while step with LT condition
        let condition =
            create_lt_condition("steps.init.outputs.counter", "steps.init.outputs.target");
        let subgraph = create_simple_subgraph();
        steps.insert(
            "loop".to_string(),
            create_while_step("loop", condition, subgraph, Some(10)),
        );

        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "init");
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "init".to_string(),
                to_step: "loop".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "loop".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        // Should not have reference errors for valid references
        let ref_errors = result
            .errors
            .iter()
            .any(|e| matches!(e, ValidationError::InvalidStepReference { .. }));
        assert!(!ref_errors, "Expected no invalid step reference errors");
    }

    #[test]
    fn test_while_step_nested_subgraph_validation() {
        let mut steps = HashMap::new();

        // Init step
        steps.insert(
            "init".to_string(),
            create_agent_step("init", "transform", None),
        );

        // Create subgraph with its own agent step
        let mut subgraph_steps = HashMap::new();
        let mut mapping = HashMap::new();
        mapping.insert("data".to_string(), ref_value("data.value"));
        subgraph_steps.insert(
            "process".to_string(),
            create_agent_step("process", "transform", Some(mapping)),
        );
        subgraph_steps.insert("finish".to_string(), create_finish_step("finish", None));

        let subgraph = ExecutionGraph {
            name: None,
            description: None,
            steps: subgraph_steps,
            entry_point: "process".to_string(),
            execution_plan: vec![runtara_dsl::ExecutionPlanEdge {
                from_step: "process".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            }],
            variables: HashMap::new(),
            input_schema: HashMap::new(),
            output_schema: HashMap::new(),
            notes: None,
            nodes: None,
            edges: None,
            ..Default::default()
        };

        // Create a simple condition that always evaluates
        use runtara_dsl::{ConditionExpression, ImmediateValue, MappingValue};
        let condition = ConditionExpression::Value(MappingValue::Immediate(ImmediateValue {
            value: serde_json::json!(true),
        }));

        steps.insert(
            "loop".to_string(),
            create_while_step("loop", condition, subgraph, Some(5)),
        );

        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "init");
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "init".to_string(),
                to_step: "loop".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "loop".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        // Should validate subgraph steps
        // Check there's no error about the subgraph entry point
        let subgraph_errors = result.errors.iter().any(|e| {
            matches!(e, ValidationError::EntryPointNotFound { entry_point, .. } if entry_point == "process")
        });
        assert!(!subgraph_errors, "Expected no subgraph entry point errors");
    }

    /// An immediate value, for fixtures that need a required input satisfied
    /// without introducing a reference of their own.
    fn immediate_value(value: serde_json::Value) -> MappingValue {
        MappingValue::Immediate(runtara_dsl::ImmediateValue { value })
    }

    /// The inputs `transform:extract` declares as required in the test catalog.
    /// Supplying them keeps a fixture's only defect the one under test, instead
    /// of two `MissingRequiredInput` errors masking it.
    fn extract_inputs() -> InputMapping {
        let mut inputs = HashMap::new();
        inputs.insert("value".to_string(), immediate_value(serde_json::json!([])));
        inputs.insert(
            "property_path".to_string(),
            immediate_value(serde_json::json!("id")),
        );
        inputs
    }

    #[test]
    fn test_while_step_invalid_reference_in_condition() {
        let mut steps = HashMap::new();

        steps.insert(
            "init".to_string(),
            create_agent_step("init", "transform", Some(extract_inputs())),
        );

        // Create condition referencing non-existent step
        let condition = create_lt_condition(
            "steps.nonexistent.outputs.value",
            "steps.init.outputs.target",
        );
        let subgraph = create_simple_subgraph();
        steps.insert(
            "loop".to_string(),
            create_while_step("loop", condition, subgraph, Some(10)),
        );

        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "init");
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "init".to_string(),
                to_step: "loop".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "loop".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.errors.iter().any(|error| matches!(
                error,
                ValidationError::InvalidStepReference {
                    referenced_step_id, ..
                } if referenced_step_id == "nonexistent"
            )),
            "a condition naming a step that does not exist must be an error: {:?}",
            result.errors
        );
    }

    /// A While condition is evaluated on the step itself against the parent
    /// envelope — `while_condition_source` in the direct-json runtime injects
    /// only `loop` and `iteration` — so a step inside the loop body is not
    /// addressable from the condition and resolves to null at run time.
    #[test]
    fn test_while_condition_cannot_reference_its_own_subgraph_steps() {
        let mut steps = HashMap::new();
        steps.insert(
            "init".to_string(),
            create_agent_step("init", "transform", Some(extract_inputs())),
        );

        let mut subgraph = create_simple_subgraph();
        subgraph.steps.insert(
            "inner".to_string(),
            create_agent_step("inner", "transform", Some(extract_inputs())),
        );

        let condition =
            create_lt_condition("steps.inner.outputs.value", "steps.init.outputs.value");
        steps.insert(
            "loop".to_string(),
            create_while_step("loop", condition, subgraph, Some(10)),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "init");
        graph.execution_plan = vec![plan_edge("init", "loop"), plan_edge("loop", "finish")];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.errors.iter().any(|error| matches!(
                error,
                ValidationError::InvalidStepReference {
                    referenced_step_id, ..
                } if referenced_step_id == "inner"
            )),
            "a loop-body step is not addressable from the condition: {:?}",
            result.errors
        );
    }

    fn plan_edge(from: &str, to: &str) -> runtara_dsl::ExecutionPlanEdge {
        runtara_dsl::ExecutionPlanEdge {
            from_step: from.to_string(),
            to_step: to.to_string(),
            label: None,
            condition: None,
            priority: None,
        }
    }

    /// Build `init -> subject -> finish` where `subject` is the step under test.
    fn graph_with_subject(subject_id: &str, subject: Step) -> ExecutionGraph {
        let mut steps = HashMap::new();
        steps.insert(
            "init".to_string(),
            create_agent_step("init", "transform", Some(extract_inputs())),
        );
        steps.insert(subject_id.to_string(), subject);
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "init");
        graph.execution_plan = vec![
            plan_edge("init", subject_id),
            plan_edge(subject_id, "finish"),
        ];
        graph
    }

    fn assert_dangling(result: &ValidationResult, missing: &str, what: &str) {
        assert!(
            result.errors.iter().any(|error| matches!(
                error,
                ValidationError::InvalidStepReference {
                    referenced_step_id, ..
                } if referenced_step_id == missing
            )),
            "{what} must report the dangling step `{missing}`: {:?}",
            result.errors
        );
    }

    /// A Conditional's condition never passes through an `InputMapping`, so it
    /// escaped step-reference checking entirely.
    #[test]
    fn test_conditional_condition_rejects_dangling_step_reference() {
        let subject = Step::Conditional(runtara_dsl::ConditionalStep {
            id: "branch".to_string(),
            name: None,
            condition: create_lt_condition(
                "steps.nowhere.outputs.value",
                "steps.init.outputs.value",
            ),
            breakpoint: None,
        });
        let result = validate_workflow(&graph_with_subject("branch", subject), &test_catalog());
        assert_dangling(&result, "nowhere", "a Conditional condition");

        // Negative half: the same position with a real step stays clean.
        let ok = Step::Conditional(runtara_dsl::ConditionalStep {
            id: "branch".to_string(),
            name: None,
            condition: create_lt_condition("steps.init.outputs.value", "steps.init.outputs.value"),
            breakpoint: None,
        });
        let result = validate_workflow(&graph_with_subject("branch", ok), &test_catalog());
        assert!(
            !result
                .errors
                .iter()
                .any(|error| matches!(error, ValidationError::InvalidStepReference { .. })),
            "a condition naming a real step must stay clean: {:?}",
            result.errors
        );
    }

    /// Filter carries both a condition and a bare `config.value`; neither was
    /// reachable from the mapping walk.
    #[test]
    fn test_filter_condition_and_value_reject_dangling_step_references() {
        let subject = Step::Filter(runtara_dsl::FilterStep {
            id: "pick".to_string(),
            name: None,
            config: runtara_dsl::FilterConfig {
                value: ref_value("steps.absent_value.outputs.rows"),
                condition: create_lt_condition(
                    "steps.absent_cond.outputs.value",
                    "steps.init.outputs.value",
                ),
            },
            breakpoint: None,
        });
        let result = validate_workflow(&graph_with_subject("pick", subject), &test_catalog());
        assert_dangling(&result, "absent_cond", "a Filter condition");
        assert_dangling(&result, "absent_value", "a Filter config.value");
    }

    /// The same blind spot on bare `MappingValue` config fields that carry no
    /// condition at all.
    #[test]
    fn test_bare_config_values_reject_dangling_step_references() {
        let delay = Step::Delay(runtara_dsl::DelayStep {
            id: "wait".to_string(),
            name: None,
            duration_ms: ref_value("steps.absent_delay.outputs.ms"),
            breakpoint: None,
            durable: None,
        });
        let result = validate_workflow(&graph_with_subject("wait", delay), &test_catalog());
        assert_dangling(&result, "absent_delay", "a Delay duration_ms");

        let switch = Step::Switch(runtara_dsl::SwitchStep {
            id: "route".to_string(),
            name: None,
            config: Some(runtara_dsl::SwitchConfig {
                value: ref_value("steps.absent_switch.outputs.key"),
                cases: Vec::new(),
                default: None,
            }),
            breakpoint: None,
        });
        let result = validate_workflow(&graph_with_subject("route", switch), &test_catalog());
        assert_dangling(&result, "absent_switch", "a Switch config.value");
    }

    /// A condition may only name steps that have already run.
    #[test]
    fn test_condition_referencing_a_later_step_is_out_of_order() {
        let subject = Step::Conditional(runtara_dsl::ConditionalStep {
            id: "branch".to_string(),
            name: None,
            condition: create_lt_condition(
                "steps.finish.outputs.value",
                "steps.init.outputs.value",
            ),
            breakpoint: None,
        });
        let result = validate_workflow(&graph_with_subject("branch", subject), &test_catalog());
        assert!(
            result.errors.iter().any(|error| matches!(
                error,
                ValidationError::StepNotYetExecuted {
                    referenced_step_id, ..
                } if referenced_step_id == "finish"
            )),
            "a condition naming a downstream step must be out-of-order: {:?}",
            result.errors
        );
    }

    /// An `onWait` handler is a subgraph like any other, but the reference and
    /// ordering phases used to descend only into Split/While bodies, so the
    /// same dangling reference went unreported inside one.
    #[test]
    fn test_on_wait_handler_references_are_validated() {
        let mut on_wait_steps = HashMap::new();
        let mut context = HashMap::new();
        context.insert(
            "v".to_string(),
            ref_value("steps.absent_on_wait.outputs.value"),
        );
        on_wait_steps.insert(
            "notify".to_string(),
            create_log_step("notify", Some(context)),
        );
        on_wait_steps.insert(
            "branch".to_string(),
            Step::Conditional(runtara_dsl::ConditionalStep {
                id: "branch".to_string(),
                name: None,
                condition: create_lt_condition(
                    "steps.absent_on_wait_cond.outputs.value",
                    "steps.notify.outputs.value",
                ),
                breakpoint: None,
            }),
        );
        let on_wait = create_basic_graph(on_wait_steps, "notify");

        let subject = Step::WaitForSignal(runtara_dsl::WaitForSignalStep {
            id: "wait".to_string(),
            name: None,
            on_wait: Some(Box::new(on_wait)),
            timeout_ms: None,
            poll_interval_ms: None,
            response_schema: None,
            action: None,
            breakpoint: None,
        });

        let result = validate_workflow(&graph_with_subject("wait", subject), &test_catalog());
        assert_dangling(
            &result,
            "absent_on_wait",
            "a mapping inside an onWait handler",
        );
        assert_dangling(
            &result,
            "absent_on_wait_cond",
            "a condition inside an onWait handler",
        );
    }

    /// A bracketed *tail* is part of the path, not the step id. Extracting the
    /// id by splitting on the first `.` read `steps.init["outputs"]` as a step
    /// literally named `init["outputs"]`, so the bracket spelling of a valid
    /// reference was rejected while its dotted twin passed.
    #[test]
    fn test_bracket_spelled_step_reference_is_accepted() {
        let switch_on = |reference: &str| {
            Step::Switch(runtara_dsl::SwitchStep {
                id: "route".to_string(),
                name: None,
                config: Some(runtara_dsl::SwitchConfig {
                    value: ref_value(reference),
                    cases: Vec::new(),
                    default: None,
                }),
                breakpoint: None,
            })
        };

        for reference in [
            "steps.init.outputs",
            r#"steps.init["outputs"]"#,
            r#"steps['init']["outputs"]"#,
        ] {
            let result = validate_workflow(
                &graph_with_subject("route", switch_on(reference)),
                &test_catalog(),
            );
            assert!(
                !result
                    .errors
                    .iter()
                    .any(|error| matches!(error, ValidationError::InvalidStepReference { .. })),
                "`{reference}` names the existing step `init`: {:?}",
                result.errors
            );
        }

        // The discriminating half: the bracket spelling of a *missing* step is
        // still rejected, and names the step rather than the bracket text.
        let result = validate_workflow(
            &graph_with_subject("route", switch_on(r#"steps.absent["outputs"]"#)),
            &test_catalog(),
        );
        assert_dangling(&result, "absent", "a bracketed reference to a missing step");
    }

    /// `error_steps` in the direct-json runtime writes the captured envelope
    /// under both `__error` and its `error` alias, so both spellings resolve and
    /// neither may be reported as a step that does not exist.
    #[test]
    fn test_both_implicit_error_step_aliases_are_accepted() {
        for reference in ["steps.__error.message", "steps.error.message"] {
            let subject = Step::Conditional(runtara_dsl::ConditionalStep {
                id: "branch".to_string(),
                name: None,
                condition: create_lt_condition(reference, "steps.init.outputs.value"),
                breakpoint: None,
            });
            let result = validate_workflow(&graph_with_subject("branch", subject), &test_catalog());
            assert!(
                !result
                    .errors
                    .iter()
                    .any(|error| matches!(error, ValidationError::InvalidStepReference { .. })),
                "`{reference}` is injected by the runtime: {:?}",
                result.errors
            );
        }
    }

    /// The bare `__error` alias still earns its steer toward the canonical
    /// spelling, from a condition as well as from a mapping.
    #[test]
    fn test_condition_reference_diagnostics_match_the_mapping_walk() {
        let bare_error = Step::Conditional(runtara_dsl::ConditionalStep {
            id: "branch".to_string(),
            name: None,
            condition: create_lt_condition("__error.message", "steps.init.outputs.value"),
            breakpoint: None,
        });
        let result = validate_workflow(&graph_with_subject("branch", bare_error), &test_catalog());
        assert!(
            result
                .warnings
                .iter()
                .any(|warning| matches!(warning, ValidationWarning::BareErrorReference { .. })),
            "the bare `__error` alias must warn from a condition too: {:?}",
            result.warnings
        );
    }

    /// Guard against double-reporting: an ordinary mapping reference is seen by
    /// the mapping walk only, never by the unmapped-reference walk.
    #[test]
    fn test_ordinary_dangling_mapping_reference_reports_one_error() {
        let mut inputs = extract_inputs();
        inputs.insert(
            "value".to_string(),
            ref_value("steps.absent_mapping.outputs.rows"),
        );
        let subject = create_agent_step("work", "transform", Some(inputs));

        let result = validate_workflow(&graph_with_subject("work", subject), &test_catalog());
        let count = result
            .errors
            .iter()
            .filter(|error| {
                matches!(
                    error,
                    ValidationError::InvalidStepReference {
                        referenced_step_id, ..
                    } if referenced_step_id == "absent_mapping"
                )
            })
            .count();
        assert_eq!(
            count, 1,
            "an ordinary mapping reference must be reported exactly once: {:?}",
            result.errors
        );
    }

    /// `graph_with_subject` with a condition on the `subject -> finish` edge.
    fn graph_with_edge_condition(
        subject_id: &str,
        subject: Step,
        condition: runtara_dsl::ConditionExpression,
    ) -> ExecutionGraph {
        let mut graph = graph_with_subject(subject_id, subject);
        graph.execution_plan[1].condition = Some(condition);
        graph
    }

    fn assert_no_step_reference_diagnostics(result: &ValidationResult, what: &str) {
        assert!(
            !result.errors.iter().any(|error| matches!(
                error,
                ValidationError::InvalidStepReference { .. }
                    | ValidationError::StepNotYetExecuted { .. }
            )),
            "{what} must stay clean: {:?}",
            result.errors
        );
        assert!(
            !result
                .warnings
                .iter()
                .any(|warning| matches!(warning, ValidationWarning::SelfReference { .. })),
            "{what} must not warn about a self-reference: {:?}",
            result.warnings
        );
    }

    /// Edge conditions live on the graph, not on a step, so no per-step
    /// collector could see them — a dangling step id passed clean.
    #[test]
    fn test_edge_condition_rejects_dangling_step_reference() {
        let graph = graph_with_edge_condition(
            "work",
            create_log_step("work", None),
            create_lt_condition("steps.totally_absent.outputs.v", "steps.init.outputs.value"),
        );
        let result = validate_workflow(&graph, &test_catalog());
        assert_dangling(&result, "totally_absent", "an edge condition");
        assert!(
            result.errors.iter().any(|error| matches!(
                error,
                ValidationError::InvalidStepReference { step_id, .. } if step_id == "work"
            )),
            "the error must be attributed to the edge's source step: {:?}",
            result.errors
        );
    }

    /// An edge condition is evaluated once its source step has finished, so
    /// reading that step's own outputs — the usual case — is neither a
    /// self-reference nor out of order, and upstream steps are fine too.
    #[test]
    fn test_edge_condition_may_read_its_source_and_upstream_steps() {
        let graph = graph_with_edge_condition(
            "work",
            create_log_step("work", None),
            create_lt_condition("steps.work.outputs.value", "steps.init.outputs.value"),
        );
        let result = validate_workflow(&graph, &test_catalog());
        assert_no_step_reference_diagnostics(&result, "an edge condition reading its source step");
    }

    /// The captured error envelope is what an `onError` edge condition is for.
    #[test]
    fn test_on_error_edge_condition_may_read_the_error_envelope() {
        let mut graph = graph_with_subject("work", create_log_step("work", None));
        graph.execution_plan.push(runtara_dsl::ExecutionPlanEdge {
            label: Some("onError".to_string()),
            condition: Some(create_lt_condition(
                "steps.__error.category",
                "steps.error.message",
            )),
            ..plan_edge("work", "finish")
        });
        let result = validate_workflow(&graph, &test_catalog());
        assert_no_step_reference_diagnostics(&result, "an onError edge reading steps.__error");
    }

    /// Non-step roots in an edge condition get the same root checks as a
    /// step's own references.
    #[test]
    fn test_edge_condition_rejects_undefined_variable() {
        let graph = graph_with_edge_condition(
            "work",
            create_log_step("work", None),
            create_lt_condition("variables.never_declared", "steps.work.outputs.value"),
        );
        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.errors.iter().any(|error| matches!(
                error,
                ValidationError::UndefinedVariableReference { variable_name, .. }
                    if variable_name == "never_declared"
            )),
            "an edge condition naming an undeclared variable must fail: {:?}",
            result.errors
        );
    }

    /// An edge condition runs before anything downstream of its source step.
    #[test]
    fn test_edge_condition_referencing_a_later_step_is_out_of_order() {
        let mut graph = graph_with_subject("work", create_log_step("work", None));
        graph.execution_plan[0].condition = Some(create_lt_condition(
            "steps.work.outputs.value",
            "steps.init.outputs.value",
        ));
        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.errors.iter().any(|error| matches!(
                error,
                ValidationError::StepNotYetExecuted {
                    step_id,
                    referenced_step_id,
                } if step_id == "init" && referenced_step_id == "work"
            )),
            "an edge condition naming a downstream step must be out-of-order: {:?}",
            result.errors
        );
    }

    /// Subgraph edges are resolved against that subgraph's own step ids.
    #[test]
    fn test_edge_condition_inside_a_subgraph_is_validated() {
        let mut sub_steps = HashMap::new();
        sub_steps.insert("a".to_string(), create_log_step("a", None));
        sub_steps.insert("b".to_string(), create_log_step("b", None));
        let mut subgraph = create_basic_graph(sub_steps, "a");
        subgraph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            condition: Some(create_lt_condition(
                "steps.absent_in_split.outputs.value",
                "steps.a.outputs.value",
            )),
            ..plan_edge("a", "b")
        }];

        let split = Step::Split(runtara_dsl::SplitStep {
            id: "split".to_string(),
            name: None,
            subgraph: Box::new(subgraph),
            config: Some(runtara_dsl::SplitConfig {
                value: ref_value("steps.init.outputs.rows"),
                variables: None,
                parallelism: None,
                sequential: None,
                dont_stop_on_failed: None,
                max_retries: None,
                retry_delay: None,
                timeout: None,
                allow_null: None,
                convert_single_value: None,
                batch_size: None,
            }),
            input_schema: HashMap::new(),
            output_schema: HashMap::new(),
            breakpoint: None,
            durable: None,
        });
        let result = validate_workflow(&graph_with_subject("split", split), &test_catalog());
        assert_dangling(
            &result,
            "absent_in_split",
            "an edge condition inside a Split",
        );
    }

    fn wait_with_action(
        correlation: HashMap<String, MappingValue>,
        context: HashMap<String, MappingValue>,
    ) -> Step {
        Step::WaitForSignal(runtara_dsl::WaitForSignalStep {
            id: "wait".to_string(),
            name: None,
            on_wait: None,
            timeout_ms: None,
            poll_interval_ms: None,
            response_schema: None,
            action: Some(runtara_dsl::WaitForSignalActionConfig {
                key: Some("case_review_decision".to_string()),
                correlation,
                context,
                warning: None,
                assignee: None,
                on_timeout: None,
            }),
            breakpoint: None,
        })
    }

    /// `correlation`/`context` are `InputMapping`s in all but name, and no
    /// collector walked them — a wrong step id silently emitted `null` and
    /// action filtering stopped matching.
    #[test]
    fn test_wait_action_maps_reject_dangling_step_references() {
        let subject = wait_with_action(
            HashMap::from([(
                "case_id".to_string(),
                ref_value("steps.absent_correlation.outputs.id"),
            )]),
            HashMap::from([(
                "title".to_string(),
                ref_value("steps.absent_context.outputs.title"),
            )]),
        );
        let result = validate_workflow(&graph_with_subject("wait", subject), &test_catalog());
        assert_dangling(
            &result,
            "absent_correlation",
            "a WaitForSignal action.correlation",
        );
        assert_dangling(&result, "absent_context", "a WaitForSignal action.context");
    }

    #[test]
    fn test_wait_action_warning_and_assignee_reject_dangling_step_references() {
        let subject = Step::WaitForSignal(runtara_dsl::WaitForSignalStep {
            id: "wait".to_string(),
            name: None,
            on_wait: None,
            timeout_ms: None,
            poll_interval_ms: None,
            response_schema: None,
            action: Some(runtara_dsl::WaitForSignalActionConfig {
                key: Some("case_review_decision".to_string()),
                correlation: HashMap::new(),
                context: HashMap::new(),
                warning: Some(runtara_dsl::ActionWarningConfig::Mapping(ref_value(
                    "steps.absent_warning.outputs.text",
                ))),
                assignee: Some(runtara_dsl::ActionAssigneeConfig::Dynamic(
                    runtara_dsl::DynamicAssignee {
                        kind: runtara_dsl::AssigneeKind::Person,
                        id: ref_value("steps.absent_assignee.outputs.userId"),
                    },
                )),
                on_timeout: Some(runtara_dsl::ActionTimeoutBehavior::Remind),
            }),
            breakpoint: None,
        });
        let result = validate_workflow(&graph_with_subject("wait", subject), &test_catalog());
        assert_dangling(
            &result,
            "absent_warning",
            "a WaitForSignal action.warning mapping",
        );
        assert_dangling(
            &result,
            "absent_assignee",
            "a WaitForSignal action.assignee.id mapping",
        );
    }

    #[test]
    fn test_wait_action_maps_reject_out_of_order_and_accept_upstream_references() {
        let subject = wait_with_action(
            HashMap::from([("case_id".to_string(), ref_value("steps.init.outputs.id"))]),
            HashMap::from([("title".to_string(), ref_value("steps.finish.outputs.title"))]),
        );
        let result = validate_workflow(&graph_with_subject("wait", subject), &test_catalog());
        let out_of_order: Vec<_> = result
            .errors
            .iter()
            .filter_map(|error| match error {
                ValidationError::StepNotYetExecuted {
                    referenced_step_id, ..
                } => Some(referenced_step_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            out_of_order,
            vec!["finish"],
            "only the downstream reference is out of order: {:?}",
            result.errors
        );
        assert!(
            !result
                .errors
                .iter()
                .any(|error| matches!(error, ValidationError::InvalidStepReference { .. })),
            "both steps exist: {:?}",
            result.errors
        );
    }

    fn template(value: &str) -> MappingValue {
        MappingValue::Template(runtara_dsl::TemplateValue {
            value: value.to_string(),
        })
    }

    fn template_issue_steps(result: &ValidationResult) -> Vec<(&str, &str)> {
        result
            .warnings
            .iter()
            .filter_map(|warning| match warning {
                ValidationWarning::TemplateReferenceIssue {
                    step_id, reference, ..
                } => Some((step_id.as_str(), reference.as_str())),
                _ => None,
            })
            .collect()
    }

    /// Templates in the action maps go through the static template-reference
    /// check like any other step's input mapping.
    #[test]
    fn test_wait_action_map_templates_are_checked() {
        let subject = wait_with_action(
            HashMap::from([(
                "case_id".to_string(),
                template("{{ steps.absent_tmpl_corr.outputs.id }}"),
            )]),
            HashMap::from([(
                "title".to_string(),
                template("{{ steps.init.outputs.title }}"),
            )]),
        );
        let result = validate_workflow(&graph_with_subject("wait", subject), &test_catalog());
        assert_eq!(
            template_issue_steps(&result),
            vec![("wait", "steps.absent_tmpl_corr.outputs.id")],
            "only the dangling template reference is flagged: {:?}",
            result.warnings
        );
    }

    /// A template argument in an edge condition names steps just like a plain
    /// reference, so it gets the same template-reference check a Conditional
    /// step's condition does.
    #[test]
    fn test_edge_condition_templates_are_checked() {
        use runtara_dsl::{ConditionArgument, ConditionExpression, ConditionOperation};
        let condition = |left: &str| {
            ConditionExpression::Operation(ConditionOperation {
                op: runtara_dsl::ConditionOperator::Eq,
                arguments: vec![
                    ConditionArgument::Value(template(left)),
                    ConditionArgument::Value(ref_value("steps.init.outputs.value")),
                ],
            })
        };

        let graph = graph_with_edge_condition(
            "work",
            create_log_step("work", None),
            condition("{{ steps.absent_tmpl_edge.outputs.v }}"),
        );
        let result = validate_workflow(&graph, &test_catalog());
        assert_eq!(
            template_issue_steps(&result),
            vec![("work", "steps.absent_tmpl_edge.outputs.v")],
            "a dangling template reference in an edge condition must be flagged: {:?}",
            result.warnings
        );

        // Reading the source step through a template is the usual case too.
        let graph = graph_with_edge_condition(
            "work",
            create_log_step("work", None),
            condition("{{ steps.work.outputs.v }}"),
        );
        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            template_issue_steps(&result).is_empty(),
            "a template reading the source step must stay clean: {:?}",
            result.warnings
        );
        assert_no_step_reference_diagnostics(&result, "a template reading the source step");
    }

    /// On an `onError` route the source step failed and its outputs are never
    /// in `steps`, so reading them always yields null — worth a warning there,
    /// unlike on a normal edge.
    #[test]
    fn test_on_error_edge_reading_its_failed_source_step_warns() {
        let mut graph = graph_with_subject("work", create_log_step("work", None));
        graph.execution_plan.push(runtara_dsl::ExecutionPlanEdge {
            label: Some("onError".to_string()),
            condition: Some(create_lt_condition(
                "steps.work.outputs.value",
                "steps.init.outputs.value",
            )),
            ..plan_edge("work", "finish")
        });
        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.warnings.iter().any(|warning| matches!(
                warning,
                ValidationWarning::SelfReference { step_id, reference_path }
                    if step_id == "work" && reference_path == "steps.work.outputs.value"
            )),
            "an onError edge reading its failed source step must warn: {:?}",
            result.warnings
        );
        assert!(
            !result
                .errors
                .iter()
                .any(|error| matches!(error, ValidationError::StepNotYetExecuted { .. })),
            "it is a warning, not an ordering error: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_while_step_complex_and_condition() {
        use runtara_dsl::{
            ConditionArgument, ConditionExpression, ConditionOperation, ConditionOperator,
        };

        let mut steps = HashMap::new();

        steps.insert(
            "init".to_string(),
            create_agent_step("init", "transform", None),
        );

        // Create complex AND condition
        let condition = ConditionExpression::Operation(ConditionOperation {
            op: ConditionOperator::And,
            arguments: vec![
                ConditionArgument::Expression(Box::new(ConditionExpression::Operation(
                    ConditionOperation {
                        op: ConditionOperator::Gte,
                        arguments: vec![
                            ConditionArgument::Value(ref_value("steps.init.outputs.counter")),
                            ConditionArgument::Value(ref_value("steps.init.outputs.min")),
                        ],
                    },
                ))),
                ConditionArgument::Expression(Box::new(ConditionExpression::Operation(
                    ConditionOperation {
                        op: ConditionOperator::Lt,
                        arguments: vec![
                            ConditionArgument::Value(ref_value("steps.init.outputs.counter")),
                            ConditionArgument::Value(ref_value("steps.init.outputs.max")),
                        ],
                    },
                ))),
            ],
        });

        let subgraph = create_simple_subgraph();
        steps.insert(
            "loop".to_string(),
            create_while_step("loop", condition, subgraph, Some(50)),
        );

        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "init");
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "init".to_string(),
                to_step: "loop".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "loop".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        // Should not have reference errors for nested conditions
        let ref_errors = result
            .errors
            .iter()
            .any(|e| matches!(e, ValidationError::InvalidStepReference { .. }));
        assert!(
            !ref_errors,
            "Expected no invalid step reference errors in complex condition"
        );
    }

    #[test]
    fn test_while_step_with_loop_index_reference() {
        let mut steps = HashMap::new();

        steps.insert(
            "init".to_string(),
            create_agent_step("init", "transform", None),
        );

        // Condition using loop.index (special loop context variable)
        let condition = create_lt_condition("loop.index", "steps.init.outputs.maxIterations");

        // Subgraph that references _index variable
        let mut subgraph_steps = HashMap::new();
        let mut mapping = HashMap::new();
        mapping.insert("index".to_string(), ref_value("variables._index"));
        subgraph_steps.insert(
            "process".to_string(),
            create_agent_step("process", "transform", Some(mapping)),
        );
        subgraph_steps.insert("finish".to_string(), create_finish_step("finish", None));

        let subgraph = ExecutionGraph {
            name: None,
            description: None,
            steps: subgraph_steps,
            entry_point: "process".to_string(),
            execution_plan: vec![runtara_dsl::ExecutionPlanEdge {
                from_step: "process".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            }],
            variables: HashMap::new(),
            input_schema: HashMap::new(),
            output_schema: HashMap::new(),
            notes: None,
            nodes: None,
            edges: None,
            ..Default::default()
        };

        steps.insert(
            "loop".to_string(),
            create_while_step("loop", condition, subgraph, Some(100)),
        );

        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "init");
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "init".to_string(),
                to_step: "loop".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "loop".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        // loop.index is a valid reference in while conditions
        // Should not have errors for this special context variable
        let loop_ref_errors = result.errors.iter().any(|e| {
            matches!(e, ValidationError::InvalidReferencePath { reference_path, .. } if reference_path.contains("loop.index"))
        });
        assert!(
            !loop_ref_errors,
            "loop.index should be a valid reference in while conditions"
        );
        // `loop.index` in a While step's own condition must not be treated as
        // out-of-scope or unrecognized — this is exactly the scope where the
        // runtime injects `loop` (see `while_condition_source`).
        assert!(
            !result.errors.iter().any(|e| matches!(
                e,
                ValidationError::ReferenceRootOutOfScope { .. }
                    | ValidationError::UnknownReferenceRoot { .. }
            )),
            "loop.index in a While step's own condition should not be out-of-scope or unknown: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_unknown_reference_root_is_rejected() {
        let mut steps = HashMap::new();

        let mut mapping = HashMap::new();
        mapping.insert("value".to_string(), ref_value("step.foo"));
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "agent");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "agent".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.errors.iter().any(|e| matches!(
                e,
                ValidationError::UnknownReferenceRoot { step_id, root, .. }
                    if step_id == "agent" && root == "step"
            )),
            "expected UnknownReferenceRoot for 'step.foo' (typo for 'steps'), got: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_loop_root_outside_while_is_rejected() {
        let mut steps = HashMap::new();

        let mut mapping = HashMap::new();
        mapping.insert("value".to_string(), ref_value("loop.index"));
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "agent");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "agent".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.errors.iter().any(|e| matches!(
                e,
                ValidationError::ReferenceRootOutOfScope { step_id, root, .. }
                    if step_id == "agent" && root == "loop"
            )),
            "expected ReferenceRootOutOfScope for 'loop.index' outside any While, got: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_item_root_outside_filter_or_split_is_rejected() {
        let mut steps = HashMap::new();

        let mut mapping = HashMap::new();
        mapping.insert("value".to_string(), ref_value("item.status"));
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "agent");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "agent".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.errors.iter().any(|e| matches!(
                e,
                ValidationError::ReferenceRootOutOfScope { step_id, root, .. }
                    if step_id == "agent" && root == "item"
            )),
            "expected ReferenceRootOutOfScope for 'item.status' outside any Filter/Split, got: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_item_root_inside_filter_condition_is_allowed() {
        let graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "filter",
              "executionPlan": [
                {"fromStep":"filter","toStep":"finish"}
              ],
              "steps": {
                "filter": {"id":"filter","stepType":"Filter","config":{
                  "value": {"valueType":"immediate","value":[1,2,3]},
                  "condition": {"type":"operation","op":"EQ","arguments":[
                    {"valueType":"reference","value":"item.status"},
                    {"valueType":"immediate","value":"active"}
                  ]}}},
                "finish": {"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .unwrap();

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            !result.errors.iter().any(|e| matches!(
                e,
                ValidationError::ReferenceRootOutOfScope { .. }
                    | ValidationError::UnknownReferenceRoot { .. }
            )),
            "item.status inside a Filter step's own condition should be allowed, got: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_item_root_inside_while_subgraph_is_rejected() {
        // While subgraphs get an implicit `loop` context but not `item`
        // (`WHILE_SCOPE_VARIABLES` has no `_item`) — unlike Split, a While has
        // no "current element" to expose.
        let mut steps = HashMap::new();
        steps.insert(
            "init".to_string(),
            create_agent_step("init", "transform", None),
        );

        let condition =
            create_lt_condition("steps.init.outputs.counter", "steps.init.outputs.target");

        let mut subgraph_steps = HashMap::new();
        let mut mapping = HashMap::new();
        mapping.insert("value".to_string(), ref_value("item.x"));
        subgraph_steps.insert(
            "process".to_string(),
            create_agent_step("process", "transform", Some(mapping)),
        );
        subgraph_steps.insert("finish".to_string(), create_finish_step("finish", None));

        let subgraph = ExecutionGraph {
            name: None,
            description: None,
            steps: subgraph_steps,
            entry_point: "process".to_string(),
            execution_plan: vec![runtara_dsl::ExecutionPlanEdge {
                from_step: "process".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            }],
            variables: HashMap::new(),
            input_schema: HashMap::new(),
            output_schema: HashMap::new(),
            notes: None,
            nodes: None,
            edges: None,
            ..Default::default()
        };

        steps.insert(
            "loop".to_string(),
            create_while_step("loop", condition, subgraph, Some(10)),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "init");
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "init".to_string(),
                to_step: "loop".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "loop".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.errors.iter().any(|e| matches!(
                e,
                ValidationError::ReferenceRootOutOfScope { step_id, root, .. }
                    if step_id == "process" && root == "item"
            )),
            "expected ReferenceRootOutOfScope for 'item.x' inside a While (not Split) subgraph, got: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_loop_root_inside_standalone_split_subgraph_is_rejected() {
        // Split never sets `_loop` itself (see `split_iteration_variables` in
        // the direct-json runtime) — only a Split nested inside a While
        // inherits it. A standalone Split must not grant `loop` scope.
        let graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "split",
              "executionPlan": [
                {"fromStep":"split","toStep":"finish"}
              ],
              "steps": {
                "split": {"id":"split","stepType":"Split","config":{
                    "value": {"valueType":"immediate","value":[1,2,3]},
                    "variables": {
                      "_loop": {"valueType":"immediate","value":{"index":99}}
                    }
                  },
                  "subgraph": {
                    "entryPoint": "process",
                    "executionPlan": [
                      {"fromStep":"process","toStep":"sub_finish"}
                    ],
                    "steps": {
                      "process": {"id":"process","stepType":"Agent","agentId":"testkit",
                        "capabilityId":"get-current-iso-datetime",
                        "inputMapping":{"value":{"valueType":"reference","value":"loop.index"}}},
                      "sub_finish": {"id":"sub_finish","stepType":"Finish"}
                    }
                  }},
                "finish": {"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .unwrap();

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.errors.iter().any(|e| matches!(
                e,
                ValidationError::ReferenceRootOutOfScope { step_id, root, .. }
                    if step_id == "process" && root == "loop"
            )),
            "expected ReferenceRootOutOfScope for 'loop.index' inside a standalone (not While) Split subgraph, got: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_loop_root_inside_split_nested_in_while_is_allowed() {
        // A Split nested inside a While's subgraph inherits `_loop` from the
        // enclosing scope (`split_iteration_variables` clones the outer
        // `variables` map, which already has `_loop` set by the While) — so
        // `loop.*` must be allowed here, unlike the standalone-Split case.
        let graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "loop",
              "executionPlan": [
                {"fromStep":"loop","toStep":"finish"}
              ],
              "steps": {
                "loop": {"id":"loop","stepType":"While","condition":{
                    "type":"operation","op":"EQ","arguments":[
                      {"valueType":"immediate","value":1},
                      {"valueType":"immediate","value":2}
                    ]},
                  "config": {"maxIterations": 2},
                  "subgraph": {
                    "entryPoint": "split",
                    "executionPlan": [
                      {"fromStep":"split","toStep":"sub_finish"}
                    ],
                    "steps": {
                      "split": {"id":"split","stepType":"Split","config":{
                          "value": {"valueType":"immediate","value":[1,2,3]}
                        },
                        "subgraph": {
                          "entryPoint": "process",
                          "executionPlan": [
                            {"fromStep":"process","toStep":"inner_finish"}
                          ],
                          "steps": {
                            "process": {"id":"process","stepType":"Agent","agentId":"testkit",
                              "capabilityId":"get-current-iso-datetime",
                              "inputMapping":{"value":{"valueType":"reference","value":"loop.index"}}},
                            "inner_finish": {"id":"inner_finish","stepType":"Finish"}
                          }
                        }},
                      "sub_finish": {"id":"sub_finish","stepType":"Finish"}
                    }
                  }},
                "finish": {"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .unwrap();

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            !result.errors.iter().any(|e| matches!(
                e,
                ValidationError::ReferenceRootOutOfScope { .. }
                    | ValidationError::UnknownReferenceRoot { .. }
            )),
            "loop.index inside a Split nested in a While should be allowed (inherited `_loop`), got: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_item_root_inside_while_nested_in_split_is_allowed() {
        // Symmetric to the Split-in-While case above: a While nested inside a
        // Split's subgraph inherits `_item` from the enclosing scope
        // (`while_iteration_variables` clones the outer `variables` map, which
        // already has `_item` set by the Split) — so `item.*` must be allowed
        // here, unlike the standalone-While case
        // (`test_item_root_inside_while_subgraph_is_rejected`).
        let graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "split",
              "executionPlan": [
                {"fromStep":"split","toStep":"finish"}
              ],
              "steps": {
                "split": {"id":"split","stepType":"Split","config":{
                    "value": {"valueType":"immediate","value":[1,2,3]}
                  },
                  "subgraph": {
                    "entryPoint": "loop",
                    "executionPlan": [
                      {"fromStep":"loop","toStep":"sub_finish"}
                    ],
                    "steps": {
                      "loop": {"id":"loop","stepType":"While","condition":{
                          "type":"operation","op":"EQ","arguments":[
                            {"valueType":"immediate","value":1},
                            {"valueType":"immediate","value":2}
                          ]},
                        "config": {"maxIterations": 2},
                        "subgraph": {
                          "entryPoint": "process",
                          "executionPlan": [
                            {"fromStep":"process","toStep":"inner_finish"}
                          ],
                          "steps": {
                            "process": {"id":"process","stepType":"Agent","agentId":"testkit",
                              "capabilityId":"get-current-iso-datetime",
                              "inputMapping":{"value":{"valueType":"reference","value":"item.x"}}},
                            "inner_finish": {"id":"inner_finish","stepType":"Finish"}
                          }
                        }},
                      "sub_finish": {"id":"sub_finish","stepType":"Finish"}
                    }
                  }},
                "finish": {"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .unwrap();

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            !result.errors.iter().any(|e| matches!(
                e,
                ValidationError::ReferenceRootOutOfScope { .. }
                    | ValidationError::UnknownReferenceRoot { .. }
            )),
            "item.x inside a While nested in a Split should be allowed (inherited `_item`), got: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_iteration_root_outside_split_or_while_is_rejected() {
        let graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "finish",
              "steps": {
                "finish": {"id":"finish","stepType":"Finish","inputMapping":{
                  "index":{"valueType":"reference","value":"iteration.index"}
                }}
              }
            }"##,
        )
        .unwrap();

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.errors.iter().any(|error| matches!(
                error,
                ValidationError::ReferenceRootOutOfScope { step_id, root, .. }
                    if step_id == "finish" && root == "iteration"
            )),
            "expected iteration to be scope-gated, got: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_while_variables_and_iteration_context_are_validated() {
        let graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "loop",
              "executionPlan": [{"fromStep":"loop","toStep":"finish"}],
              "inputSchema": {
                "limit": {"type":"integer","required":true},
                "tenant": {"type":"string","required":true}
              },
              "steps": {
                "loop": {
                  "id":"loop",
                  "stepType":"While",
                  "condition":{"type":"operation","op":"LT","arguments":[
                    {"valueType":"reference","value":"iteration.index"},
                    {"valueType":"reference","value":"data.limit"}
                  ]},
                  "config": {
                    "maxIterations":4,
                    "variables":{
                      "tenant":{"valueType":"reference","value":"data.tenant"}
                    }
                  },
                  "subgraph": {
                    "entryPoint":"sub_finish",
                    "steps": {
                      "sub_finish":{"id":"sub_finish","stepType":"Finish","inputMapping":{
                        "tenant":{"valueType":"reference","value":"variables.tenant"},
                        "index":{"valueType":"reference","value":"iteration.index"},
                        "indices":{"valueType":"reference","value":"iteration.indices"},
                        "item":{"valueType":"reference","value":"iteration.item"}
                      }}
                    }
                  }
                },
                "finish":{"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .unwrap();

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            !result.errors.iter().any(|error| matches!(
                error,
                ValidationError::ReferenceRootOutOfScope { .. }
                    | ValidationError::UnknownReferenceRoot { .. }
                    | ValidationError::InvalidReferencePath { .. }
                    | ValidationError::UndefinedDataReference { .. }
                    | ValidationError::UndefinedVariableReference { .. }
            )),
            "new While references should validate, got: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_workflow_inputs_data_validates_like_data() {
        let mut steps = HashMap::new();

        let mut mapping = HashMap::new();
        mapping.insert("value".to_string(), ref_value("workflow.inputs.data.email"));
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "agent");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "agent".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];
        graph
            .input_schema
            .insert("email".to_string(), schema_field(SchemaFieldType::String));

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            !result.errors.iter().any(|e| matches!(
                e,
                ValidationError::UndefinedDataReference { .. }
                    | ValidationError::UnknownReferenceRoot { .. }
                    | ValidationError::ReferenceRootOutOfScope { .. }
                    | ValidationError::InvalidReferencePath { .. }
            )),
            "workflow.inputs.data.email should validate like data.email, got: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_workflow_inputs_data_unknown_field_is_rejected() {
        let mut steps = HashMap::new();

        let mut mapping = HashMap::new();
        mapping.insert("value".to_string(), ref_value("workflow.inputs.data.bogus"));
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "agent");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "agent".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];
        graph
            .input_schema
            .insert("email".to_string(), schema_field(SchemaFieldType::String));

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.errors.iter().any(|e| matches!(
                e,
                ValidationError::UndefinedDataReference { reference, field_name, .. }
                    if reference == "workflow.inputs.data.bogus" && field_name == "bogus"
            )),
            "expected UndefinedDataReference for 'workflow.inputs.data.bogus', got: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_workflow_inputs_variables_validates_like_variables() {
        use runtara_dsl::{Variable, VariableType};

        let mut steps = HashMap::new();

        let mut mapping = HashMap::new();
        mapping.insert(
            "value".to_string(),
            ref_value("workflow.inputs.variables.myVar"),
        );
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "agent");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "agent".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];
        graph.variables.insert(
            "myVar".to_string(),
            Variable {
                var_type: VariableType::String,
                value: serde_json::json!("some value"),
                description: None,
            },
        );

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            !result.errors.iter().any(|e| matches!(
                e,
                ValidationError::UndefinedVariableReference { .. }
                    | ValidationError::UnknownReferenceRoot { .. }
                    | ValidationError::ReferenceRootOutOfScope { .. }
                    | ValidationError::InvalidReferencePath { .. }
            )),
            "workflow.inputs.variables.myVar should validate like variables.myVar, got: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_workflow_inputs_variables_unknown_is_rejected() {
        let mut steps = HashMap::new();

        let mut mapping = HashMap::new();
        mapping.insert(
            "value".to_string(),
            ref_value("workflow.inputs.variables.bogus"),
        );
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "agent");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "agent".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.errors.iter().any(|e| matches!(
                e,
                ValidationError::UndefinedVariableReference { reference, variable_name, .. }
                    if reference == "workflow.inputs.variables.bogus" && variable_name == "bogus"
            )),
            "expected UndefinedVariableReference for 'workflow.inputs.variables.bogus', got: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_workflow_unknown_path_is_rejected() {
        let mut steps = HashMap::new();

        let mut mapping = HashMap::new();
        mapping.insert("value".to_string(), ref_value("workflow.foo"));
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "agent");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "agent".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.errors.iter().any(|e| matches!(
                e,
                ValidationError::InvalidReferencePath { reference_path, .. }
                    if reference_path == "workflow.foo"
            )),
            "expected InvalidReferencePath for 'workflow.foo', got: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_implicit_runtime_bindings_do_not_false_positive() {
        // Runtime-injected bindings the emitter and stdlib provide but that are
        // not authored steps/variables: the `__error` context in onError
        // handlers and the per-iteration loop vars inside Split/While scopes.
        // Validation must not flag references to them. Guards against the
        // E010/E013/E053 regressions these fixtures used to trip.
        let cases: &[(&str, &str)] = &[
            (
                "split_on_error",
                include_str!("../tests/fixtures/split_on_error.json"),
            ),
            (
                "while_with_previous_outputs",
                include_str!("../tests/fixtures/while_with_previous_outputs.json"),
            ),
            (
                "split_nested_split",
                include_str!("../tests/fixtures/split_nested_split.json"),
            ),
            (
                "while_direct_index_only",
                include_str!("../tests/fixtures/while_direct_index_only.json"),
            ),
        ];
        let catalog = test_catalog();
        for (name, json) in cases {
            let value: serde_json::Value = serde_json::from_str(json).expect("fixture parses");
            let graph_value = value
                .get("executionGraph")
                .cloned()
                .unwrap_or_else(|| value.clone());
            let graph: ExecutionGraph =
                serde_json::from_value(graph_value).expect("fixture is a graph");
            let result = validate_workflow(&graph, &catalog);
            let binding_errors: Vec<_> = result
                .errors
                .iter()
                .filter(|e| {
                    matches!(
                        e,
                        ValidationError::InvalidStepReference { .. }
                            | ValidationError::UnknownVariable { .. }
                            | ValidationError::UndefinedVariableReference { .. }
                    )
                })
                .collect();
            assert!(
                binding_errors.is_empty(),
                "{name}: implicit runtime bindings flagged as invalid: {binding_errors:#?}"
            );
        }
    }

    // ============================================================================
    // Log Step Tests
    // ============================================================================

    fn create_log_step_with_level(
        id: &str,
        level: LogLevel,
        message: &str,
        context: Option<InputMapping>,
    ) -> Step {
        Step::Log(LogStep {
            id: id.to_string(),
            name: None,
            level,
            message: message.to_string(),
            context,
            breakpoint: None,
        })
    }

    #[test]
    fn test_log_step_valid_info() {
        let mut steps = HashMap::new();
        steps.insert(
            "log".to_string(),
            create_log_step_with_level("log", LogLevel::Info, "Test message", None),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "log");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "log".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        // Basic log step should pass
        assert!(
            !result.has_errors(),
            "Basic log step should not cause errors"
        );
    }

    #[test]
    fn test_log_step_valid_all_levels() {
        let mut steps = HashMap::new();
        steps.insert(
            "log_debug".to_string(),
            create_log_step_with_level("log_debug", LogLevel::Debug, "Debug", None),
        );
        steps.insert(
            "log_info".to_string(),
            create_log_step_with_level("log_info", LogLevel::Info, "Info", None),
        );
        steps.insert(
            "log_warn".to_string(),
            create_log_step_with_level("log_warn", LogLevel::Warn, "Warn", None),
        );
        steps.insert(
            "log_error".to_string(),
            create_log_step_with_level("log_error", LogLevel::Error, "Error", None),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "log_debug");
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "log_debug".to_string(),
                to_step: "log_info".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "log_info".to_string(),
                to_step: "log_warn".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "log_warn".to_string(),
                to_step: "log_error".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "log_error".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        // All log levels should be valid
        assert!(!result.has_errors(), "All log levels should be valid");
    }

    #[test]
    fn test_log_step_valid_context_mapping() {
        let mut steps = HashMap::new();

        // First, an agent step to produce outputs
        steps.insert(
            "process".to_string(),
            create_agent_step("process", "transform", None),
        );

        // Log step with context referencing process outputs
        let mut context = HashMap::new();
        context.insert(
            "processResult".to_string(),
            ref_value("steps.process.outputs"),
        );
        context.insert("inputData".to_string(), ref_value("data"));
        steps.insert(
            "log".to_string(),
            create_log_step_with_level("log", LogLevel::Info, "Processing done", Some(context)),
        );

        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "process");
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "process".to_string(),
                to_step: "log".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "log".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        // Valid context references should pass
        let ref_errors = result
            .errors
            .iter()
            .any(|e| matches!(e, ValidationError::InvalidStepReference { .. }));
        assert!(
            !ref_errors,
            "Valid context references should not cause errors"
        );
    }

    #[test]
    fn test_log_step_invalid_context_reference() {
        let mut steps = HashMap::new();

        // Log step with context referencing non-existent step
        let mut context = HashMap::new();
        context.insert("result".to_string(), ref_value("steps.nonexistent.outputs"));
        steps.insert(
            "log".to_string(),
            create_log_step_with_level("log", LogLevel::Info, "Test", Some(context)),
        );

        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "log");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "log".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        // Should have invalid reference error
        assert!(result.errors.iter().any(|e| {
            matches!(e, ValidationError::InvalidStepReference { referenced_step_id, .. } if referenced_step_id == "nonexistent")
        }));
    }

    #[test]
    fn test_log_step_empty_context() {
        let mut steps = HashMap::new();

        // Log step with empty context (not None, but empty HashMap)
        let context = HashMap::new();
        steps.insert(
            "log".to_string(),
            create_log_step_with_level("log", LogLevel::Debug, "Empty context test", Some(context)),
        );

        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "log");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "log".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        // Empty context should be valid
        assert!(
            !result.has_errors(),
            "Empty context should not cause errors"
        );
    }

    // ============================================================================
    // New Validation Tests - Execution Order, Variables, Types, Enums, Duplicate Names
    // ============================================================================

    // --- Execution Order Validation Tests ---

    #[test]
    fn test_forward_reference_error() {
        // step1 references step2, but step1 executes before step2
        let mut steps = HashMap::new();

        // step1 references step2's output, but executes first
        let mut mapping = HashMap::new();
        mapping.insert("data".to_string(), ref_value("steps.step2.outputs.result"));
        steps.insert(
            "step1".to_string(),
            create_agent_step("step1", "transform", Some(mapping)),
        );

        steps.insert(
            "step2".to_string(),
            create_agent_step("step2", "transform", None),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "step1");
        // step1 -> step2 -> finish (step1 executes before step2)
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "step1".to_string(),
                to_step: "step2".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "step2".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.errors.iter().any(|e| {
                matches!(e, ValidationError::StepNotYetExecuted { step_id, referenced_step_id }
                if step_id == "step1" && referenced_step_id == "step2")
            }),
            "Expected StepNotYetExecuted error for forward reference"
        );
    }

    #[test]
    fn test_valid_backward_reference() {
        // step2 references step1, and step1 executes before step2 - should be valid
        let mut steps = HashMap::new();

        steps.insert(
            "step1".to_string(),
            create_agent_step("step1", "transform", None),
        );

        // step2 references step1's output - valid because step1 executes first
        let mut mapping = HashMap::new();
        mapping.insert("data".to_string(), ref_value("steps.step1.outputs.result"));
        steps.insert(
            "step2".to_string(),
            create_agent_step("step2", "transform", Some(mapping)),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "step1");
        // step1 -> step2 -> finish (step1 executes before step2)
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "step1".to_string(),
                to_step: "step2".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "step2".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        // Should not have StepNotYetExecuted error
        assert!(
            !result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::StepNotYetExecuted { .. })),
            "Expected no StepNotYetExecuted error for valid backward reference"
        );
    }

    #[test]
    fn test_fan_in_step_can_reference_all_incoming_predecessors() {
        let mut steps = HashMap::new();

        steps.insert(
            "start".to_string(),
            create_agent_step("start", "transform", None),
        );
        steps.insert(
            "left".to_string(),
            create_agent_step("left", "transform", None),
        );
        steps.insert(
            "right".to_string(),
            create_agent_step("right", "transform", None),
        );

        let mut mapping = HashMap::new();
        mapping.insert("left".to_string(), ref_value("steps.left.outputs.result"));
        mapping.insert("right".to_string(), ref_value("steps.right.outputs.result"));
        steps.insert(
            "join".to_string(),
            create_agent_step("join", "transform", Some(mapping)),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "start");
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "start".to_string(),
                to_step: "left".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "start".to_string(),
                to_step: "right".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "left".to_string(),
                to_step: "join".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "right".to_string(),
                to_step: "join".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "join".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            !result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::StepNotYetExecuted { .. })),
            "Expected no StepNotYetExecuted error for fan-in predecessor references"
        );
    }

    // --- Variable Existence Validation Tests ---

    #[test]
    fn test_unknown_variable_error() {
        let mut steps = HashMap::new();

        // Reference a variable that doesn't exist
        let mut mapping = HashMap::new();
        mapping.insert("data".to_string(), ref_value("variables.nonexistent"));
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "agent");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "agent".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.errors.iter().any(|e| {
                matches!(e, ValidationError::UnknownVariable { variable_name, .. }
                if variable_name == "nonexistent")
            }),
            "Expected UnknownVariable error"
        );
    }

    #[test]
    fn test_valid_variable_reference() {
        use runtara_dsl::{Variable, VariableType};

        let mut steps = HashMap::new();

        // Reference a variable that exists
        let mut mapping = HashMap::new();
        mapping.insert("data".to_string(), ref_value("variables.myVar"));
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "agent");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "agent".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];
        // Add the variable to the graph
        graph.variables.insert(
            "myVar".to_string(),
            Variable {
                var_type: VariableType::String,
                value: serde_json::json!("some value"),
                description: None,
            },
        );

        let result = validate_workflow(&graph, &test_catalog());
        // Should not have UnknownVariable error
        assert!(
            !result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::UnknownVariable { .. })),
            "Expected no UnknownVariable error for valid variable reference"
        );
    }

    #[test]
    fn test_variable_nested_path_valid() {
        use runtara_dsl::{Variable, VariableType};

        // Test that variables.myVar.nested.path correctly extracts "myVar"
        let mut steps = HashMap::new();

        let mut mapping = HashMap::new();
        mapping.insert(
            "data".to_string(),
            ref_value("variables.config.database.host"),
        );
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "agent");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "agent".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];
        // Add the variable to the graph
        graph.variables.insert(
            "config".to_string(),
            Variable {
                var_type: VariableType::Object,
                value: serde_json::json!({"database": {"host": "localhost"}}),
                description: None,
            },
        );

        let result = validate_workflow(&graph, &test_catalog());
        // Should not have UnknownVariable error
        assert!(
            !result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::UnknownVariable { .. })),
            "Expected no UnknownVariable error for nested variable path"
        );
    }

    // --- Duplicate Step Name Tests ---

    #[test]
    fn test_duplicate_step_names_error() {
        let mut steps = HashMap::new();

        // Two steps with the same name
        steps.insert(
            "step1".to_string(),
            Step::Agent(AgentStep {
                id: "step1".to_string(),
                name: Some("Fetch Data".to_string()),
                agent_id: "transform".to_string(),
                capability_id: "map".to_string(),
                connection_id: None,
                connection_ref: None,
                input_mapping: None,
                max_retries: None,
                retry_delay: None,
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );
        steps.insert(
            "step2".to_string(),
            Step::Agent(AgentStep {
                id: "step2".to_string(),
                name: Some("Fetch Data".to_string()), // Duplicate name!
                agent_id: "transform".to_string(),
                capability_id: "map".to_string(),
                connection_id: None,
                connection_ref: None,
                input_mapping: None,
                max_retries: None,
                retry_delay: None,
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "step1");
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "step1".to_string(),
                to_step: "step2".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "step2".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.errors.iter().any(|e| {
                matches!(e, ValidationError::DuplicateStepName { name, step_ids }
                if name == "Fetch Data" && step_ids.len() == 2)
            }),
            "Expected DuplicateStepName error"
        );
    }

    #[test]
    fn test_duplicate_names_in_subgraph() {
        use runtara_dsl::SplitStep;

        let mut steps = HashMap::new();

        // Main graph step with a name
        steps.insert(
            "main_step".to_string(),
            Step::Agent(AgentStep {
                id: "main_step".to_string(),
                name: Some("Process Item".to_string()),
                agent_id: "transform".to_string(),
                capability_id: "map".to_string(),
                connection_id: None,
                connection_ref: None,
                input_mapping: None,
                max_retries: None,
                retry_delay: None,
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );

        // Create subgraph with a step that has the same name
        let mut subgraph_steps = HashMap::new();
        subgraph_steps.insert(
            "sub_step".to_string(),
            Step::Agent(AgentStep {
                id: "sub_step".to_string(),
                name: Some("Process Item".to_string()), // Duplicate name!
                agent_id: "transform".to_string(),
                capability_id: "map".to_string(),
                connection_id: None,
                connection_ref: None,
                input_mapping: None,
                max_retries: None,
                retry_delay: None,
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );
        subgraph_steps.insert(
            "sub_finish".to_string(),
            create_finish_step("sub_finish", None),
        );

        let subgraph = ExecutionGraph {
            name: None,
            description: None,
            steps: subgraph_steps,
            entry_point: "sub_step".to_string(),
            execution_plan: vec![runtara_dsl::ExecutionPlanEdge {
                from_step: "sub_step".to_string(),
                to_step: "sub_finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            }],
            variables: HashMap::new(),
            input_schema: HashMap::new(),
            output_schema: HashMap::new(),
            notes: None,
            nodes: None,
            edges: None,
            ..Default::default()
        };

        // Create split step containing the subgraph
        steps.insert(
            "split".to_string(),
            Step::Split(SplitStep {
                id: "split".to_string(),
                name: None,
                subgraph: Box::new(subgraph),
                config: None,
                input_schema: HashMap::new(),
                output_schema: HashMap::new(),
                breakpoint: None,
                durable: None,
            }),
        );

        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "main_step");
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "main_step".to_string(),
                to_step: "split".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "split".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.errors.iter().any(|e| {
                matches!(e, ValidationError::DuplicateStepName { name, step_ids }
                if name == "Process Item" && step_ids.len() == 2)
            }),
            "Expected DuplicateStepName error across main graph and subgraph"
        );
    }

    #[test]
    fn test_unique_step_names_no_error() {
        let mut steps = HashMap::new();

        steps.insert(
            "step1".to_string(),
            Step::Agent(AgentStep {
                id: "step1".to_string(),
                name: Some("First Step".to_string()),
                agent_id: "transform".to_string(),
                capability_id: "map".to_string(),
                connection_id: None,
                connection_ref: None,
                input_mapping: None,
                max_retries: None,
                retry_delay: None,
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );
        steps.insert(
            "step2".to_string(),
            Step::Agent(AgentStep {
                id: "step2".to_string(),
                name: Some("Second Step".to_string()), // Different name
                agent_id: "transform".to_string(),
                capability_id: "map".to_string(),
                connection_id: None,
                connection_ref: None,
                input_mapping: None,
                max_retries: None,
                retry_delay: None,
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "step1");
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "step1".to_string(),
                to_step: "step2".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "step2".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            !result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::DuplicateStepName { .. })),
            "Expected no DuplicateStepName error for unique names"
        );
    }

    // --- Error Display Tests for New Errors ---

    #[test]
    fn test_error_display_step_not_yet_executed() {
        let error = ValidationError::StepNotYetExecuted {
            step_id: "step1".to_string(),
            referenced_step_id: "step2".to_string(),
        };
        let display = format!("{}", error);
        assert!(display.contains("[E012]"));
        assert!(display.contains("step1"));
        assert!(display.contains("step2"));
        assert!(display.contains("has not executed yet"));
    }

    #[test]
    fn test_error_display_unknown_variable() {
        let error = ValidationError::UnknownVariable {
            step_id: "step1".to_string(),
            variable_name: "missing".to_string(),
            available_variables: vec!["foo".to_string(), "bar".to_string()],
        };
        let display = format!("{}", error);
        assert!(display.contains("[E013]"));
        assert!(display.contains("step1"));
        assert!(display.contains("missing"));
        assert!(display.contains("foo, bar"));
    }

    #[test]
    fn test_error_display_type_mismatch() {
        let error = ValidationError::TypeMismatch {
            step_id: "step1".to_string(),
            field_name: "count".to_string(),
            expected_type: "integer".to_string(),
            actual_type: "string".to_string(),
        };
        let display = format!("{}", error);
        assert!(display.contains("[E023]"));
        assert!(display.contains("step1"));
        assert!(display.contains("count"));
        assert!(display.contains("integer"));
        assert!(display.contains("string"));
    }

    #[test]
    fn test_error_display_invalid_enum_value() {
        let error = ValidationError::InvalidEnumValue {
            step_id: "step1".to_string(),
            field_name: "method".to_string(),
            value: "INVALID".to_string(),
            allowed_values: vec!["GET".to_string(), "POST".to_string()],
        };
        let display = format!("{}", error);
        assert!(display.contains("[E024]"));
        assert!(display.contains("step1"));
        assert!(display.contains("method"));
        assert!(display.contains("INVALID"));
        assert!(display.contains("GET, POST"));
    }

    fn create_object_model_bulk_update_step(
        id: &str,
        agent_id: &str,
        condition: serde_json::Value,
    ) -> Step {
        let mut mapping = InputMapping::new();
        mapping.insert(
            "schema_name".to_string(),
            MappingValue::Immediate(runtara_dsl::ImmediateValue {
                value: serde_json::json!("Product"),
            }),
        );
        mapping.insert(
            "properties".to_string(),
            MappingValue::Immediate(runtara_dsl::ImmediateValue {
                value: serde_json::json!({"reviewed": true}),
            }),
        );
        mapping.insert(
            "condition".to_string(),
            MappingValue::Immediate(runtara_dsl::ImmediateValue { value: condition }),
        );

        Step::Agent(AgentStep {
            id: id.to_string(),
            name: None,
            agent_id: agent_id.to_string(),
            capability_id: "bulk-update-instances".to_string(),
            connection_id: None,
            connection_ref: None,
            input_mapping: Some(mapping),
            max_retries: None,
            retry_delay: None,
            timeout: None,
            breakpoint: None,
            durable: None,
        })
    }

    #[test]
    fn object_model_condition_rejects_immediate_wrapped_field_reference() {
        let condition = serde_json::json!({
            "type": "operation",
            "op": "EQ",
            "arguments": [
                {"valueType": "immediate", "value": {"valueType": "reference", "value": "category_leaf_id"}},
                {"valueType": "reference", "value": "data.selected_category"}
            ]
        });
        let mut steps = HashMap::new();
        steps.insert(
            "bulk".to_string(),
            create_object_model_bulk_update_step("bulk", "object_model", condition),
        );
        let graph = create_basic_graph(steps, "bulk");

        let result = validate_workflow(&graph, &test_catalog());

        assert!(result.errors.iter().any(|error| matches!(
            error,
            ValidationError::InvalidConditionShape { path, message, .. }
                if path == "inputMapping.condition.value.arguments[0]"
                    && message.contains("deprecated wrapping")
        )));
    }

    #[test]
    fn object_model_condition_accepts_canonical_field_and_runtime_refs() {
        let condition = serde_json::json!({
            "type": "operation",
            "op": "EQ",
            "arguments": [
                {"valueType": "reference", "value": "category_leaf_id"},
                {"valueType": "reference", "value": "data.selected_category"}
            ]
        });
        let mut steps = HashMap::new();
        steps.insert(
            "bulk".to_string(),
            create_object_model_bulk_update_step("bulk", "object_model", condition),
        );
        let graph = create_basic_graph(steps, "bulk");

        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            !result
                .errors
                .iter()
                .any(|error| matches!(error, ValidationError::InvalidConditionShape { .. })),
            "{:?}",
            result.errors
        );
    }

    /// Regression: an object-model step authored with the **canonical kebab
    /// id** (`object-model`, exactly as `GET /api/runtime/agents` advertises
    /// it) must (a) resolve against the kebab-keyed catalog — no
    /// `UnknownAgent` — and (b) still trip the object-model-specific
    /// `condition` validation. Before agent ids were canonicalized at catalog
    /// lookup and in the validator's special-cases, the kebab catalog returned
    /// `UnknownAgent` for the snake-keyed `== "object_model"` checks, and a
    /// kebab-authored step skipped the condition rule entirely — so a
    /// malformed `condition` slipped through unvalidated.
    #[test]
    fn object_model_condition_validation_fires_for_canonical_kebab_id() {
        let condition = serde_json::json!({
            "type": "operation",
            "op": "EQ",
            "arguments": [
                {"valueType": "immediate", "value": {"valueType": "reference", "value": "category_leaf_id"}},
                {"valueType": "reference", "value": "data.selected_category"}
            ]
        });
        let mut steps = HashMap::new();
        steps.insert(
            "bulk".to_string(),
            create_object_model_bulk_update_step("bulk", "object-model", condition),
        );
        let graph = create_basic_graph(steps, "bulk");

        let result = validate_workflow(&graph, &test_catalog());

        // (a) The kebab id resolves in the (kebab-keyed) catalog.
        assert!(
            !result
                .errors
                .iter()
                .any(|error| matches!(error, ValidationError::UnknownAgent { .. })),
            "kebab `object-model` should resolve in the catalog, got: {:?}",
            result.errors
        );
        // (b) The object-model-specific condition rule fires for the kebab id.
        assert!(
            result.errors.iter().any(|error| matches!(
                error,
                ValidationError::InvalidConditionShape { path, message, .. }
                    if path == "inputMapping.condition.value.arguments[0]"
                        && message.contains("deprecated wrapping")
            )),
            "object-model condition validation should fire for the kebab id, got: {:?}",
            result.errors
        );
    }

    #[test]
    fn object_model_query_instances_accepts_object_score_expression() {
        let mut mapping = InputMapping::new();
        mapping.insert(
            "schema_name".to_string(),
            MappingValue::Immediate(runtara_dsl::ImmediateValue {
                value: serde_json::json!("UnspscNode"),
            }),
        );
        mapping.insert(
            "score_expression".to_string(),
            MappingValue::Immediate(runtara_dsl::ImmediateValue {
                value: serde_json::json!({
                    "alias": "vec_dist",
                    "expression": {
                        "fn": "COSINE_DISTANCE",
                        "arguments": [
                            {"valueType": "reference", "value": "embedding"},
                            {"valueType": "immediate", "value": [0.1, 0.2, 0.3]}
                        ]
                    }
                }),
            }),
        );
        mapping.insert(
            "order_by".to_string(),
            MappingValue::Immediate(runtara_dsl::ImmediateValue {
                value: serde_json::json!([{
                    "expression": {"kind": "alias", "name": "vec_dist"},
                    "direction": "ASC"
                }]),
            }),
        );
        mapping.insert(
            "limit".to_string(),
            MappingValue::Immediate(runtara_dsl::ImmediateValue {
                value: serde_json::json!(25),
            }),
        );

        let mut steps = HashMap::new();
        steps.insert(
            "knn".to_string(),
            Step::Agent(AgentStep {
                id: "knn".to_string(),
                name: None,
                agent_id: "object_model".to_string(),
                capability_id: "query-instances".to_string(),
                connection_id: None,
                connection_ref: None,
                input_mapping: Some(mapping),
                max_retries: None,
                retry_delay: None,
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "knn");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "knn".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            !result.errors.iter().any(|error| matches!(
                error,
                ValidationError::TypeMismatch { field_name, expected_type, actual_type, .. }
                    if field_name == "score_expression"
                        && expected_type == "string"
                        && actual_type == "object"
            )),
            "{:?}",
            result.errors
        );
    }

    #[test]
    fn test_error_display_duplicate_step_name() {
        let error = ValidationError::DuplicateStepName {
            name: "Fetch Data".to_string(),
            step_ids: vec!["step1".to_string(), "step2".to_string()],
        };
        let display = format!("{}", error);
        assert!(display.contains("[E060]"));
        assert!(display.contains("Fetch Data"));
        assert!(display.contains("step1"));
        assert!(display.contains("step2"));
    }

    // --- Helper Function Tests for New Functions ---

    #[test]
    fn test_extract_variable_name_simple() {
        assert_eq!(
            extract_variable_name_from_reference("variables.myVar"),
            Some("myVar".to_string())
        );
    }

    #[test]
    fn test_extract_variable_name_nested() {
        assert_eq!(
            extract_variable_name_from_reference("variables.config.database"),
            Some("config".to_string())
        );
    }

    #[test]
    fn test_extract_variable_name_bracket_notation() {
        // Bracket notation now resolves through the shared tokenizer, so a
        // quoted name is the variable and a bracketed tail stays part of the
        // path. Previously every one of these returned `None`, so the variable
        // went unchecked entirely.
        assert_eq!(
            extract_variable_name_from_reference("variables['my-var']"),
            Some("my-var".to_string())
        );
        assert_eq!(
            extract_variable_name_from_reference("variables[\"my-var\"]"),
            Some("my-var".to_string())
        );
        // A quoted name keeps its dots instead of being split.
        assert_eq!(
            extract_variable_name_from_reference("variables[\"a.b\"]"),
            Some("a.b".to_string())
        );
        // An indexed tail belongs to the path, not the name.
        assert_eq!(
            extract_variable_name_from_reference("variables.rows[-1].sku"),
            Some("rows".to_string())
        );
        assert_eq!(
            extract_variable_name_from_reference("variables.rows[0]"),
            Some("rows".to_string())
        );
    }

    #[test]
    fn test_extract_variable_name_not_variable() {
        assert_eq!(
            extract_variable_name_from_reference("steps.step1.outputs"),
            None
        );
        assert_eq!(extract_variable_name_from_reference("data.value"), None);
    }

    #[test]
    fn test_get_json_type_name() {
        assert_eq!(get_json_type_name(&serde_json::json!("hello")), "string");
        // Whole numbers are reported as "integer"
        assert_eq!(get_json_type_name(&serde_json::json!(42)), "integer");
        // Floating point numbers are reported as "number"
        assert_eq!(get_json_type_name(&serde_json::json!(42.5)), "number");
        assert_eq!(get_json_type_name(&serde_json::json!(true)), "boolean");
        assert_eq!(get_json_type_name(&serde_json::json!([1, 2, 3])), "array");
        assert_eq!(get_json_type_name(&serde_json::json!({"a": 1})), "object");
        assert_eq!(get_json_type_name(&serde_json::json!(null)), "null");
    }

    #[test]
    fn test_data_reference_nested_known_path_is_valid() {
        let mut mapping = HashMap::new();
        mapping.insert("value".to_string(), ref_value("data.a.b.c"));

        let mut steps = HashMap::new();
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );

        let mut b_props = HashMap::new();
        b_props.insert("c".to_string(), schema_field(SchemaFieldType::String));
        let mut a_props = HashMap::new();
        a_props.insert("b".to_string(), object_schema_field(b_props));

        let mut graph = create_basic_graph(steps, "agent");
        graph
            .input_schema
            .insert("a".to_string(), object_schema_field(a_props));

        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            !result.errors.iter().any(|error| matches!(
                error,
                ValidationError::UndefinedDataReference { .. }
                    | ValidationError::UndefinedReferenceField { .. }
                    | ValidationError::ReferenceNonObjectTraversal { .. }
            )),
            "{:?}",
            result.errors
        );
    }

    #[test]
    fn test_data_reference_unknown_nested_field_errors() {
        let mut mapping = HashMap::new();
        mapping.insert("value".to_string(), ref_value("data.a.d"));

        let mut steps = HashMap::new();
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );

        let mut a_props = HashMap::new();
        a_props.insert("b".to_string(), schema_field(SchemaFieldType::String));

        let mut graph = create_basic_graph(steps, "agent");
        graph
            .input_schema
            .insert("a".to_string(), object_schema_field(a_props));

        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            result.errors.iter().any(|error| matches!(
                error,
                ValidationError::UndefinedReferenceField {
                    known_prefix,
                    missing_field,
                    ..
                } if known_prefix == "data.a" && missing_field == "d"
            )),
            "{:?}",
            result.errors
        );
    }

    /// A bracket-quoted body is one opaque key, so `data.nested["a.b"]`
    /// addresses the literal field `a.b` under `nested` rather than descending
    /// `a` then `b`. Validation and the runtime resolver share one tokenizer
    /// (`runtara_workflow_stdlib::reference_path`), so what validates here is
    /// what resolves at run time — previously the runtime split this path and
    /// silently produced null for a reference the validator had accepted.
    ///
    /// Anchored one level down; the root-level spelling `data["a.b"]` is
    /// covered by `test_root_level_bracket_reference_reaches_schema_validation`.
    #[test]
    fn test_data_reference_bracket_quoted_dotted_key_resolves_flat() {
        // Both halves run against the same schema, so the assertions can only
        // both hold if the bracket body is genuinely matched as one key.
        let declared = validate_nested_bracket_reference(r#"data.nested["a.b"]"#);
        assert!(
            !declared.errors.iter().any(|error| matches!(
                error,
                ValidationError::UndefinedReferenceField { .. }
                    | ValidationError::InvalidReferencePath { .. }
            )),
            "declared key `a.b` must validate: {:?}",
            declared.errors
        );

        // The discriminating half: an undeclared key must be rejected, proving
        // the reference actually reached the schema walk.
        let undeclared = validate_nested_bracket_reference(r#"data.nested["a.c"]"#);
        assert!(
            undeclared.errors.iter().any(|error| matches!(
                error,
                ValidationError::UndefinedReferenceField { missing_field, .. }
                    if missing_field == "a.c"
            )),
            "undeclared key `a.c` must be rejected: {:?}",
            undeclared.errors
        );
    }

    /// Validate a single-mapping workflow whose only reference is `reference`,
    /// against an input schema declaring exactly `nested: { "a.b": string }`.
    fn validate_nested_bracket_reference(reference: &str) -> ValidationResult {
        let mut mapping = HashMap::new();
        mapping.insert("value".to_string(), ref_value(reference));

        let mut steps = HashMap::new();
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );

        let mut nested_props = HashMap::new();
        nested_props.insert("a.b".to_string(), schema_field(SchemaFieldType::String));

        let mut graph = create_basic_graph(steps, "agent");
        graph
            .input_schema
            .insert("nested".to_string(), object_schema_field(nested_props));

        validate_workflow(&graph, &test_catalog())
    }

    /// A *root*-level bracket reference must reach the schema walk like any
    /// other. It previously did not: the root was taken by splitting on `.`,
    /// which sees `data["a` and matches no known root, so the reference was
    /// accepted against any schema at all — no error, no warning.
    #[test]
    fn test_root_level_bracket_reference_reaches_schema_validation() {
        let declared = validate_root_bracket_reference(r#"data["a.b"]"#);
        assert!(
            !declared
                .errors
                .iter()
                .any(|error| matches!(error, ValidationError::UndefinedDataReference { .. })),
            "declared root key `a.b` must validate: {:?}",
            declared.errors
        );

        // The discriminating half: an undeclared key must be rejected rather
        // than silently accepted.
        let undeclared = validate_root_bracket_reference(r#"data["c.d"]"#);
        assert!(
            undeclared.errors.iter().any(|error| matches!(
                error,
                ValidationError::UndefinedDataReference { field_name, .. }
                    if field_name == "c.d"
            )),
            "undeclared root key `c.d` must be rejected: {:?}",
            undeclared.errors
        );

        // Single quotes tokenize identically.
        let single = validate_root_bracket_reference(r#"data['c.d']"#);
        assert!(
            single.errors.iter().any(|error| matches!(
                error,
                ValidationError::UndefinedDataReference { field_name, .. }
                    if field_name == "c.d"
            )),
            "single-quoted body must behave like the double-quoted one: {:?}",
            single.errors
        );
    }

    /// A path whose *root* is bracketed (`["data"]`) is the `data` reference
    /// the runtime resolves it to. The root used to be read up to the first
    /// `.` or `[`, which is the empty string here, so it was rejected as an
    /// unknown root `''` and never reached the schema walk.
    #[test]
    fn test_bracketed_root_is_read_like_the_runtime() {
        let root_errors = |result: &ValidationResult| -> Vec<String> {
            result
                .errors
                .iter()
                .filter_map(|error| match error {
                    ValidationError::UnknownReferenceRoot { root, .. } => {
                        Some(format!("unknown root `{root}`"))
                    }
                    ValidationError::UndefinedDataReference { field_name, .. } => {
                        Some(format!("undefined `{field_name}`"))
                    }
                    _ => None,
                })
                .collect()
        };

        let declared = validate_root_bracket_reference(r#"["data"]["a.b"]"#);
        assert_eq!(root_errors(&declared), Vec::<String>::new());

        let undeclared = validate_root_bracket_reference(r#"["data"]["c.d"]"#);
        assert_eq!(root_errors(&undeclared), ["undefined `c.d`"]);
    }

    /// Validate a single-mapping workflow whose only reference is `reference`,
    /// against an input schema declaring exactly one literal dotted key `a.b`.
    fn validate_root_bracket_reference(reference: &str) -> ValidationResult {
        let mut mapping = HashMap::new();
        mapping.insert("value".to_string(), ref_value(reference));

        let mut steps = HashMap::new();
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );

        let mut graph = create_basic_graph(steps, "agent");
        graph
            .input_schema
            .insert("a.b".to_string(), schema_field(SchemaFieldType::String));

        validate_workflow(&graph, &test_catalog())
    }

    /// An indexed variable reference names the variable `rows`, not `rows[0]`.
    /// The field was previously taken by splitting on `.`, so the bracket form
    /// was reported as an undefined variable and never reached the value walk —
    /// a false positive on a reference the runtime resolves fine.
    #[test]
    fn test_indexed_variable_reference_names_the_variable() {
        let result = validate_indexed_variable_reference("variables.rows[0].sku");
        assert!(
            !result
                .errors
                .iter()
                .any(|error| matches!(error, ValidationError::UndefinedVariableReference { .. })),
            "`rows[0]` must resolve to the variable `rows`: {:?}",
            result.errors
        );

        // The discriminating half: a genuinely missing variable is still
        // reported, under its own name rather than with the index attached.
        let missing = validate_indexed_variable_reference("variables.absent[0].sku");
        assert!(
            missing.errors.iter().any(|error| matches!(
                error,
                ValidationError::UndefinedVariableReference { variable_name, .. }
                    if variable_name == "absent"
            )),
            "missing variable must be reported as `absent`: {:?}",
            missing.errors
        );
    }

    /// The same extraction on the `workflow.inputs.variables.*` spelling, which
    /// carried its own copy of the naive split.
    #[test]
    fn test_indexed_workflow_inputs_variable_reference_names_the_variable() {
        let result = validate_indexed_variable_reference("workflow.inputs.variables.rows[0].sku");
        assert!(
            !result
                .errors
                .iter()
                .any(|error| matches!(error, ValidationError::UndefinedVariableReference { .. })),
            "`rows[0]` must resolve to the variable `rows`: {:?}",
            result.errors
        );

        let missing =
            validate_indexed_variable_reference("workflow.inputs.variables.absent[0].sku");
        assert!(
            missing.errors.iter().any(|error| matches!(
                error,
                ValidationError::UndefinedVariableReference { variable_name, .. }
                    if variable_name == "absent"
            )),
            "missing variable must be reported as `absent`: {:?}",
            missing.errors
        );
    }

    /// Validate a single-mapping workflow whose only reference is `reference`,
    /// against a workflow declaring one array variable `rows`.
    fn validate_indexed_variable_reference(reference: &str) -> ValidationResult {
        use runtara_dsl::{Variable, VariableType};

        let mut mapping = HashMap::new();
        mapping.insert("value".to_string(), ref_value(reference));

        let mut steps = HashMap::new();
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );

        let mut graph = create_basic_graph(steps, "agent");
        graph.variables.insert(
            "rows".to_string(),
            Variable {
                var_type: VariableType::Array,
                value: serde_json::json!([{ "sku": "a" }, { "sku": "b" }]),
                description: None,
            },
        );

        validate_workflow(&graph, &test_catalog())
    }

    /// The `workflow.inputs.*` spelling selected its branch with literal dotted
    /// prefixes. A bracketed root carries no `.` after `workflow`, so it missed
    /// every branch and was rejected outright — though the runtime resolves it
    /// exactly like the dotted form.
    #[test]
    fn test_bracketed_workflow_inputs_reference_takes_the_same_branch() {
        let variables = validate_indexed_variable_reference(r#"workflow.inputs.variables["rows"]"#);
        assert!(
            !variables.errors.iter().any(|error| matches!(
                error,
                ValidationError::InvalidReferencePath { .. }
                    | ValidationError::UndefinedVariableReference { .. }
            )),
            "bracketed variables root must resolve to `rows`: {:?}",
            variables.errors
        );

        // Fully bracketed — the tokenizer flattens this to the same segments.
        let nested =
            validate_indexed_variable_reference(r#"workflow["inputs"]["variables"]["rows"]"#);
        assert!(
            !nested.errors.iter().any(|error| matches!(
                error,
                ValidationError::InvalidReferencePath { .. }
                    | ValidationError::UndefinedVariableReference { .. }
            )),
            "fully bracketed variables root must resolve to `rows`: {:?}",
            nested.errors
        );

        // The data side reaches the schema walk rather than the catch-all.
        let declared = validate_root_bracket_reference(r#"workflow.inputs.data["a.b"]"#);
        assert!(
            !declared.errors.iter().any(|error| matches!(
                error,
                ValidationError::InvalidReferencePath { .. }
                    | ValidationError::UndefinedDataReference { .. }
            )),
            "declared key `a.b` must validate through workflow.inputs.data: {:?}",
            declared.errors
        );

        let undeclared = validate_root_bracket_reference(r#"workflow.inputs.data["c.d"]"#);
        assert!(
            undeclared.errors.iter().any(|error| matches!(
                error,
                ValidationError::UndefinedDataReference { field_name, .. }
                    if field_name == "c.d"
            )),
            "undeclared key `c.d` must be rejected: {:?}",
            undeclared.errors
        );
    }

    /// Selecting the branch from segments must not widen what `workflow.*`
    /// accepts: a reference naming neither input scope is still rejected, and
    /// the bare scopes still pass without a diagnostic.
    #[test]
    fn test_workflow_reference_scope_rejections_are_preserved() {
        for reference in [
            "workflow.foo",
            "workflow.inputs.other",
            "workflow.inputs.other.field",
            r#"workflow["inputs"]["other"]"#,
        ] {
            let result = validate_root_bracket_reference(reference);
            assert!(
                result.errors.iter().any(|error| matches!(
                    error,
                    ValidationError::InvalidReferencePath { reference_path, .. }
                        if reference_path == reference
                )),
                "`{reference}` must stay rejected: {:?}",
                result.errors
            );
        }

        for reference in [
            "workflow",
            "workflow.inputs",
            "workflow.inputs.data",
            "workflow.inputs.variables",
        ] {
            let result = validate_root_bracket_reference(reference);
            assert!(
                !result
                    .errors
                    .iter()
                    .any(|error| matches!(error, ValidationError::InvalidReferencePath { .. })),
                "`{reference}` addresses a whole object and must pass: {:?}",
                result.errors
            );
        }
    }

    /// Negative array indices resolve Python-style at run time, so authoring
    /// must accept them too. The schema walk previously gated on
    /// `parse::<usize>()`, which rejects `-1`, so a declared array raised a
    /// bogus traversal error for a reference the runtime resolves fine.
    #[test]
    fn test_data_reference_negative_array_index_is_accepted() {
        let mut mapping = HashMap::new();
        mapping.insert("last".to_string(), ref_value("data.items[-1].sku"));

        let mut steps = HashMap::new();
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );

        let mut item_props = HashMap::new();
        item_props.insert("sku".to_string(), schema_field(SchemaFieldType::String));
        let mut items = schema_field(SchemaFieldType::Array);
        items.items = Some(Box::new(object_schema_field(item_props)));

        let mut graph = create_basic_graph(steps, "agent");
        graph.input_schema.insert("items".to_string(), items);

        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            !result.errors.iter().any(|error| matches!(
                error,
                ValidationError::ReferenceNonObjectTraversal { .. }
                    | ValidationError::UndefinedReferenceField { .. }
            )),
            "negative index must validate against a declared array: {:?}",
            result.errors
        );
    }

    /// The same rule on the concrete-value walk used for `variables.*`, where
    /// the index is resolved against the literal array rather than a schema.
    ///
    /// Spelled in bracket form, which the shared tokenizer reads as an index
    /// segment on the variable `rows` — the spelling an author reaches for.
    #[test]
    fn test_variable_reference_negative_array_index_resolves_from_the_end() {
        use runtara_dsl::{Variable, VariableType};

        let mut mapping = HashMap::new();
        mapping.insert("last".to_string(), ref_value("variables.rows[-1].sku"));
        mapping.insert("past".to_string(), ref_value("variables.rows[-4].sku"));

        let mut steps = HashMap::new();
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );

        let mut graph = create_basic_graph(steps, "agent");
        graph.variables.insert(
            "rows".to_string(),
            Variable {
                var_type: VariableType::Array,
                value: serde_json::json!([{ "sku": "a" }, { "sku": "b" }, { "sku": "c" }]),
                description: None,
            },
        );

        let result = validate_workflow(&graph, &test_catalog());

        // `-1` is the last element, so `.sku` beyond it is a real field.
        assert!(
            !result.errors.iter().any(|error| matches!(
                error,
                ValidationError::ReferenceNonObjectTraversal { attempted_field, .. }
                    if attempted_field == "-1"
            )),
            "`-1` must resolve to the last element: {:?}",
            result.errors
        );
        // `-4` is past the front of a 3-element array — still out of range.
        assert!(
            result.errors.iter().any(|error| matches!(
                error,
                ValidationError::UndefinedReferenceField { missing_field, .. }
                    if missing_field == "-4"
            )),
            "`-4` must stay out of range: {:?}",
            result.errors
        );
    }

    /// The counterpart: with only a flat `a.b` key in the schema, the dotted
    /// spelling is a genuine miss — it asks for a nested `a`, which is absent.
    #[test]
    fn test_data_reference_dotted_path_does_not_match_flat_key() {
        let mut mapping = HashMap::new();
        mapping.insert("value".to_string(), ref_value("data.a.b"));

        let mut steps = HashMap::new();
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );

        let mut graph = create_basic_graph(steps, "agent");
        graph
            .input_schema
            .insert("a.b".to_string(), schema_field(SchemaFieldType::String));

        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            result.errors.iter().any(|error| matches!(
                error,
                ValidationError::UndefinedDataReference { field_name, .. }
                    if field_name == "a"
            )),
            "{:?}",
            result.errors
        );
    }

    #[test]
    fn test_data_reference_dynamic_object_suffix_warns() {
        let mut mapping = HashMap::new();
        mapping.insert("value".to_string(), ref_value("data.a.b.anything"));

        let mut steps = HashMap::new();
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );

        let mut a_props = HashMap::new();
        a_props.insert("b".to_string(), schema_field(SchemaFieldType::Object));

        let mut graph = create_basic_graph(steps, "agent");
        graph
            .input_schema
            .insert("a".to_string(), object_schema_field(a_props));

        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            !result.errors.iter().any(|error| matches!(
                error,
                ValidationError::UndefinedReferenceField { .. }
                    | ValidationError::ReferenceNonObjectTraversal { .. }
            )),
            "{:?}",
            result.errors
        );
        assert!(
            result.warnings.iter().any(|warning| matches!(
                warning,
                ValidationWarning::PartiallyUnverifiedReference {
                    known_prefix,
                    unverified_suffix,
                    ..
                } if known_prefix == "data.a.b" && unverified_suffix == "anything"
            )),
            "{:?}",
            result.warnings
        );
    }

    #[test]
    fn test_data_reference_non_object_traversal_errors() {
        let mut mapping = HashMap::new();
        mapping.insert("value".to_string(), ref_value("data.a.b"));

        let mut steps = HashMap::new();
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );

        let mut graph = create_basic_graph(steps, "agent");
        graph
            .input_schema
            .insert("a".to_string(), schema_field(SchemaFieldType::String));

        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            result.errors.iter().any(|error| matches!(
                error,
                ValidationError::ReferenceNonObjectTraversal {
                    known_prefix,
                    actual_type,
                    attempted_field,
                    ..
                } if known_prefix == "data.a" && actual_type == "string" && attempted_field == "b"
            )),
            "{:?}",
            result.errors
        );
    }

    #[test]
    fn test_variable_reference_known_object_unknown_field_errors() {
        let mut mapping = HashMap::new();
        mapping.insert("value".to_string(), ref_value("variables.config.timeout"));

        let mut steps = HashMap::new();
        steps.insert(
            "agent".to_string(),
            create_agent_step("agent", "transform", Some(mapping)),
        );

        let mut graph = create_basic_graph(steps, "agent");
        graph.variables.insert(
            "config".to_string(),
            runtara_dsl::Variable {
                var_type: runtara_dsl::VariableType::Object,
                value: serde_json::json!({ "url": "https://example.com" }),
                description: None,
            },
        );

        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            result.errors.iter().any(|error| matches!(
                error,
                ValidationError::UndefinedReferenceField {
                    known_prefix,
                    missing_field,
                    ..
                } if known_prefix == "variables.config" && missing_field == "timeout"
            )),
            "{:?}",
            result.errors
        );
    }

    #[test]
    fn test_check_type_compatibility_string() {
        // None means compatible
        assert!(
            check_type_compatibility("step", "field", "string", &serde_json::json!("hello"))
                .is_none()
        );
        // Some(error) means incompatible
        assert!(
            check_type_compatibility("step", "field", "string", &serde_json::json!(42)).is_some()
        );
    }

    #[test]
    fn test_check_type_compatibility_integer() {
        assert!(
            check_type_compatibility("step", "field", "integer", &serde_json::json!(42)).is_none()
        );
        assert!(
            check_type_compatibility("step", "field", "integer", &serde_json::json!(-10)).is_none()
        );
        assert!(
            check_type_compatibility("step", "field", "integer", &serde_json::json!(42.5))
                .is_some()
        );
        assert!(
            check_type_compatibility("step", "field", "integer", &serde_json::json!("42"))
                .is_some()
        );
    }

    #[test]
    fn test_check_type_compatibility_number() {
        assert!(
            check_type_compatibility("step", "field", "number", &serde_json::json!(42)).is_none()
        );
        assert!(
            check_type_compatibility("step", "field", "number", &serde_json::json!(42.5)).is_none()
        );
        assert!(
            check_type_compatibility("step", "field", "number", &serde_json::json!("42")).is_some()
        );
    }

    #[test]
    fn test_check_type_compatibility_boolean() {
        assert!(
            check_type_compatibility("step", "field", "boolean", &serde_json::json!(true))
                .is_none()
        );
        assert!(
            check_type_compatibility("step", "field", "boolean", &serde_json::json!(false))
                .is_none()
        );
        assert!(
            check_type_compatibility("step", "field", "boolean", &serde_json::json!("true"))
                .is_some()
        );
    }

    #[test]
    fn test_check_type_compatibility_array() {
        assert!(
            check_type_compatibility("step", "field", "array", &serde_json::json!([1, 2, 3]))
                .is_none()
        );
        assert!(
            check_type_compatibility("step", "field", "array", &serde_json::json!([])).is_none()
        );
        assert!(
            check_type_compatibility("step", "field", "array", &serde_json::json!({"a": 1}))
                .is_some()
        );
    }

    #[test]
    fn test_check_type_compatibility_object() {
        assert!(
            check_type_compatibility("step", "field", "object", &serde_json::json!({"a": 1}))
                .is_none()
        );
        assert!(
            check_type_compatibility("step", "field", "object", &serde_json::json!({})).is_none()
        );
        assert!(
            check_type_compatibility("step", "field", "object", &serde_json::json!([1, 2]))
                .is_some()
        );
    }

    #[test]
    fn test_check_type_compatibility_unknown_type_passes() {
        // Unknown types should pass (return None) - e.g., Vec<String>, HashMap, custom types
        assert!(
            check_type_compatibility(
                "step",
                "field",
                "Vec<String>",
                &serde_json::json!("anything")
            )
            .is_none()
        );
        assert!(
            check_type_compatibility("step", "field", "CustomType", &serde_json::json!(42))
                .is_none()
        );
    }

    // === Split config.variables Scope Tests ===

    #[test]
    fn test_split_config_variables_available_in_subgraph() {
        use runtara_dsl::{ImmediateValue, SplitConfig, SplitStep};

        // Create a subgraph that references a variable from config.variables
        let mut subgraph_steps = HashMap::new();
        let mut mapping = HashMap::new();
        mapping.insert("userId".to_string(), ref_value("variables.parentUserId")); // from config.variables
        subgraph_steps.insert(
            "sub_agent".to_string(),
            create_agent_step("sub_agent", "transform", Some(mapping)),
        );
        subgraph_steps.insert(
            "sub_finish".to_string(),
            create_finish_step("sub_finish", None),
        );

        let subgraph = ExecutionGraph {
            name: None,
            description: None,
            steps: subgraph_steps,
            entry_point: "sub_agent".to_string(),
            execution_plan: vec![runtara_dsl::ExecutionPlanEdge {
                from_step: "sub_agent".to_string(),
                to_step: "sub_finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            }],
            variables: HashMap::new(), // No variables declared here
            input_schema: HashMap::new(),
            output_schema: HashMap::new(),
            notes: None,
            nodes: None,
            edges: None,
            ..Default::default()
        };

        // config.variables injects parentUserId into the subgraph
        let mut config_variables = HashMap::new();
        config_variables.insert(
            "parentUserId".to_string(),
            MappingValue::Immediate(ImmediateValue {
                value: serde_json::json!("user-123"),
            }),
        );

        let config = SplitConfig {
            value: MappingValue::Immediate(ImmediateValue {
                value: serde_json::json!([1, 2, 3]),
            }),
            parallelism: None,
            sequential: None,
            dont_stop_on_failed: None,
            variables: Some(config_variables),
            max_retries: None,
            retry_delay: None,
            timeout: None,
            allow_null: None,
            convert_single_value: None,
            batch_size: None,
        };

        let mut steps = HashMap::new();
        steps.insert(
            "split".to_string(),
            Step::Split(SplitStep {
                id: "split".to_string(),
                name: None,
                subgraph: Box::new(subgraph),
                config: Some(config),
                input_schema: HashMap::new(),
                output_schema: HashMap::new(),
                breakpoint: None,
                durable: None,
            }),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "split");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "split".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());

        // Should NOT have UnknownVariable error for parentUserId
        let unknown_var_errors: Vec<_> = result
            .errors
            .iter()
            .filter(|e| matches!(e, ValidationError::UnknownVariable { .. }))
            .collect();
        assert!(
            unknown_var_errors.is_empty(),
            "config.variables should be available in subgraph; got errors: {:?}",
            unknown_var_errors
        );
    }

    #[test]
    fn test_split_subgraph_unknown_variable_still_caught() {
        use runtara_dsl::{ImmediateValue, SplitConfig, SplitStep};

        // Create a subgraph that references a variable NOT in config.variables
        let mut subgraph_steps = HashMap::new();
        let mut mapping = HashMap::new();
        mapping.insert("data".to_string(), ref_value("variables.undeclaredVar")); // NOT defined anywhere
        subgraph_steps.insert(
            "sub_agent".to_string(),
            create_agent_step("sub_agent", "transform", Some(mapping)),
        );
        subgraph_steps.insert(
            "sub_finish".to_string(),
            create_finish_step("sub_finish", None),
        );

        let subgraph = ExecutionGraph {
            name: None,
            description: None,
            steps: subgraph_steps,
            entry_point: "sub_agent".to_string(),
            execution_plan: vec![runtara_dsl::ExecutionPlanEdge {
                from_step: "sub_agent".to_string(),
                to_step: "sub_finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            }],
            variables: HashMap::new(),
            input_schema: HashMap::new(),
            output_schema: HashMap::new(),
            notes: None,
            nodes: None,
            edges: None,
            ..Default::default()
        };

        // config.variables has a different variable (not undeclaredVar)
        let mut config_variables = HashMap::new();
        config_variables.insert(
            "someOtherVar".to_string(),
            MappingValue::Immediate(ImmediateValue {
                value: serde_json::json!("value"),
            }),
        );

        let config = SplitConfig {
            value: MappingValue::Immediate(ImmediateValue {
                value: serde_json::json!([1]),
            }),
            parallelism: None,
            sequential: None,
            dont_stop_on_failed: None,
            variables: Some(config_variables),
            max_retries: None,
            retry_delay: None,
            timeout: None,
            allow_null: None,
            convert_single_value: None,
            batch_size: None,
        };

        let mut steps = HashMap::new();
        steps.insert(
            "split".to_string(),
            Step::Split(SplitStep {
                id: "split".to_string(),
                name: None,
                subgraph: Box::new(subgraph),
                config: Some(config),
                input_schema: HashMap::new(),
                output_schema: HashMap::new(),
                breakpoint: None,
                durable: None,
            }),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "split");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "split".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());

        // Should have UnknownVariable error for undeclaredVar
        assert!(
            result.errors.iter().any(|e| {
                matches!(e, ValidationError::UnknownVariable { variable_name, .. } if variable_name == "undeclaredVar")
            }),
            "Expected UnknownVariable error for 'undeclaredVar', got: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_split_both_config_and_subgraph_variables_available() {
        use runtara_dsl::{ImmediateValue, SplitConfig, SplitStep, Variable, VariableType};

        // Create a subgraph that references variables from both sources
        let mut subgraph_steps = HashMap::new();
        let mut mapping = HashMap::new();
        mapping.insert("fromConfig".to_string(), ref_value("variables.configVar"));
        mapping.insert(
            "fromSubgraph".to_string(),
            ref_value("variables.subgraphVar"),
        );
        subgraph_steps.insert(
            "sub_agent".to_string(),
            create_agent_step("sub_agent", "transform", Some(mapping)),
        );
        subgraph_steps.insert(
            "sub_finish".to_string(),
            create_finish_step("sub_finish", None),
        );

        // Declare a variable in the subgraph itself
        let mut subgraph_variables = HashMap::new();
        subgraph_variables.insert(
            "subgraphVar".to_string(),
            Variable {
                var_type: VariableType::String,
                value: serde_json::json!("subgraph-value"),
                description: None,
            },
        );

        let subgraph = ExecutionGraph {
            name: None,
            description: None,
            steps: subgraph_steps,
            entry_point: "sub_agent".to_string(),
            execution_plan: vec![runtara_dsl::ExecutionPlanEdge {
                from_step: "sub_agent".to_string(),
                to_step: "sub_finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            }],
            variables: subgraph_variables,
            input_schema: HashMap::new(),
            output_schema: HashMap::new(),
            notes: None,
            nodes: None,
            edges: None,
            ..Default::default()
        };

        // config.variables provides configVar
        let mut config_variables = HashMap::new();
        config_variables.insert(
            "configVar".to_string(),
            MappingValue::Immediate(ImmediateValue {
                value: serde_json::json!("config-value"),
            }),
        );

        let config = SplitConfig {
            value: MappingValue::Immediate(ImmediateValue {
                value: serde_json::json!([1]),
            }),
            parallelism: None,
            sequential: None,
            dont_stop_on_failed: None,
            variables: Some(config_variables),
            max_retries: None,
            retry_delay: None,
            timeout: None,
            allow_null: None,
            convert_single_value: None,
            batch_size: None,
        };

        let mut steps = HashMap::new();
        steps.insert(
            "split".to_string(),
            Step::Split(SplitStep {
                id: "split".to_string(),
                name: None,
                subgraph: Box::new(subgraph),
                config: Some(config),
                input_schema: HashMap::new(),
                output_schema: HashMap::new(),
                breakpoint: None,
                durable: None,
            }),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "split");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "split".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());

        // Should NOT have any UnknownVariable errors
        let unknown_var_errors: Vec<_> = result
            .errors
            .iter()
            .filter(|e| matches!(e, ValidationError::UnknownVariable { .. }))
            .collect();
        assert!(
            unknown_var_errors.is_empty(),
            "Both config.variables and subgraph.variables should be available; got errors: {:?}",
            unknown_var_errors
        );
    }

    #[test]
    fn test_split_subgraph_data_reference_valid() {
        use runtara_dsl::{ImmediateValue, SplitConfig, SplitStep};

        // Create a subgraph that references data.* (iteration item) - this should be valid
        // because Split subgraphs receive the current item as 'data'
        let mut subgraph_steps = HashMap::new();
        let mut mapping = HashMap::new();
        mapping.insert("item_id".to_string(), ref_value("data.id"));
        mapping.insert("item_name".to_string(), ref_value("data.name"));
        mapping.insert("nested".to_string(), ref_value("data.nested.property"));
        subgraph_steps.insert(
            "sub_agent".to_string(),
            create_agent_step("sub_agent", "transform", Some(mapping)),
        );
        subgraph_steps.insert(
            "sub_finish".to_string(),
            create_finish_step("sub_finish", None),
        );

        let subgraph = ExecutionGraph {
            name: None,
            description: None,
            steps: subgraph_steps,
            entry_point: "sub_agent".to_string(),
            execution_plan: vec![runtara_dsl::ExecutionPlanEdge {
                from_step: "sub_agent".to_string(),
                to_step: "sub_finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            }],
            variables: HashMap::new(),
            input_schema: HashMap::new(), // Note: no inputSchema defined
            output_schema: HashMap::new(),
            notes: None,
            nodes: None,
            edges: None,
            ..Default::default()
        };

        let config = SplitConfig {
            value: MappingValue::Immediate(ImmediateValue {
                value: serde_json::json!([{"id": 1, "name": "item1"}]),
            }),
            parallelism: None,
            sequential: None,
            dont_stop_on_failed: None,
            variables: None,
            max_retries: None,
            retry_delay: None,
            timeout: None,
            allow_null: None,
            convert_single_value: None,
            batch_size: None,
        };

        let mut steps = HashMap::new();
        steps.insert(
            "split".to_string(),
            Step::Split(SplitStep {
                id: "split".to_string(),
                name: None,
                subgraph: Box::new(subgraph),
                config: Some(config),
                input_schema: HashMap::new(),
                output_schema: HashMap::new(),
                breakpoint: None,
                durable: None,
            }),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "split");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "split".to_string(),
            to_step: "finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());

        // Should NOT have any MissingInputSchema or UndefinedDataReference errors
        // because Split subgraphs have implicit data access
        let data_ref_errors: Vec<_> = result
            .errors
            .iter()
            .filter(|e| {
                matches!(e, ValidationError::MissingInputSchema { .. })
                    || matches!(e, ValidationError::UndefinedDataReference { .. })
            })
            .collect();
        assert!(
            data_ref_errors.is_empty(),
            "Split subgraph should allow data.* references without inputSchema; got errors: {:?}",
            data_ref_errors
        );
    }

    #[test]
    fn test_split_subgraph_combined_data_and_config_variables() {
        use runtara_dsl::{ImmediateValue, SplitConfig, SplitStep};

        // Create a subgraph that references BOTH data.* (iteration item) AND config.variables
        // This tests the exact workflow from the user's bug report
        let mut subgraph_steps = HashMap::new();
        let mut mapping = HashMap::new();
        mapping.insert("item".to_string(), ref_value("data.node"));
        mapping.insert("dry_run".to_string(), ref_value("variables.dry_run"));
        mapping.insert("location".to_string(), ref_value("variables.location_id"));
        mapping.insert(
            "cutoff".to_string(),
            ref_value("variables.sync_cutoff_date"),
        );
        subgraph_steps.insert(
            "process".to_string(),
            create_agent_step("process", "transform", Some(mapping)),
        );
        subgraph_steps.insert("finish".to_string(), create_finish_step("finish", None));

        let subgraph = ExecutionGraph {
            name: None,
            description: None,
            steps: subgraph_steps,
            entry_point: "process".to_string(),
            execution_plan: vec![runtara_dsl::ExecutionPlanEdge {
                from_step: "process".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            }],
            variables: HashMap::new(),
            input_schema: HashMap::new(), // No inputSchema - data comes from iteration
            output_schema: HashMap::new(),
            notes: None,
            nodes: None,
            edges: None,
            ..Default::default()
        };

        // Define config.variables that inject variables into the subgraph
        let mut config_variables = HashMap::new();
        config_variables.insert(
            "dry_run".to_string(),
            MappingValue::Immediate(ImmediateValue {
                value: serde_json::json!(false),
            }),
        );
        config_variables.insert(
            "location_id".to_string(),
            MappingValue::Immediate(ImmediateValue {
                value: serde_json::json!("loc-123"),
            }),
        );
        config_variables.insert(
            "sync_cutoff_date".to_string(),
            MappingValue::Immediate(ImmediateValue {
                value: serde_json::json!("2024-01-01"),
            }),
        );

        let config = SplitConfig {
            value: MappingValue::Immediate(ImmediateValue {
                value: serde_json::json!([{"node": {"id": 1}}]),
            }),
            parallelism: Some(5),
            sequential: None,
            dont_stop_on_failed: Some(true),
            variables: Some(config_variables),
            max_retries: None,
            retry_delay: None,
            timeout: None,
            allow_null: None,
            convert_single_value: None,
            batch_size: None,
        };

        let mut steps = HashMap::new();
        steps.insert(
            "split".to_string(),
            Step::Split(SplitStep {
                id: "split".to_string(),
                name: Some("Process Each Product".to_string()),
                subgraph: Box::new(subgraph),
                config: Some(config),
                input_schema: HashMap::new(),
                output_schema: HashMap::new(),
                breakpoint: None,
                durable: None,
            }),
        );
        steps.insert(
            "main_finish".to_string(),
            create_finish_step("main_finish", None),
        );

        let mut graph = create_basic_graph(steps, "split");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "split".to_string(),
            to_step: "main_finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());

        // Should NOT have any errors - both data.* and variables.* should be valid
        let relevant_errors: Vec<_> = result
            .errors
            .iter()
            .filter(|e| {
                matches!(e, ValidationError::MissingInputSchema { .. })
                    || matches!(e, ValidationError::UndefinedDataReference { .. })
                    || matches!(e, ValidationError::UndefinedVariableReference { .. })
                    || matches!(e, ValidationError::UnknownVariable { .. })
            })
            .collect();
        assert!(
            relevant_errors.is_empty(),
            "Split subgraph should allow data.* and config.variables; got errors: {:?}",
            relevant_errors
        );
    }

    // === Split/While iteration-schema validation (E051 / W080) ===

    fn subgraph_with_agent_mapping(mapping: InputMapping) -> ExecutionGraph {
        let mut steps = HashMap::new();
        steps.insert(
            "sub_agent".to_string(),
            create_agent_step("sub_agent", "transform", Some(mapping)),
        );
        steps.insert(
            "sub_finish".to_string(),
            create_finish_step("sub_finish", None),
        );
        let mut graph = create_basic_graph(steps, "sub_agent");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "sub_agent".to_string(),
            to_step: "sub_finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];
        graph
    }

    fn split_step_with_schema(
        id: &str,
        subgraph: ExecutionGraph,
        input_schema: HashMap<String, SchemaField>,
    ) -> Step {
        use runtara_dsl::{ImmediateValue, SplitConfig, SplitStep};
        Step::Split(SplitStep {
            id: id.to_string(),
            name: None,
            subgraph: Box::new(subgraph),
            config: Some(SplitConfig {
                value: MappingValue::Immediate(ImmediateValue {
                    value: serde_json::json!([{ "id": 1, "name": "item1" }]),
                }),
                parallelism: None,
                sequential: None,
                dont_stop_on_failed: None,
                variables: None,
                max_retries: None,
                retry_delay: None,
                timeout: None,
                allow_null: None,
                convert_single_value: None,
                batch_size: None,
            }),
            input_schema,
            output_schema: HashMap::new(),
            breakpoint: None,
            durable: None,
        })
    }

    fn always_true_condition() -> runtara_dsl::ConditionExpression {
        use runtara_dsl::{
            ConditionArgument, ConditionExpression, ConditionOperation, ConditionOperator,
            ImmediateValue,
        };
        ConditionExpression::Operation(ConditionOperation {
            op: ConditionOperator::Lt,
            arguments: vec![
                ConditionArgument::Value(MappingValue::Immediate(ImmediateValue {
                    value: serde_json::json!(1),
                })),
                ConditionArgument::Value(MappingValue::Immediate(ImmediateValue {
                    value: serde_json::json!(2),
                })),
            ],
        })
    }

    fn wrap_in_main_graph(step_id: &str, step: Step) -> ExecutionGraph {
        let mut steps = HashMap::new();
        steps.insert(step_id.to_string(), step);
        steps.insert(
            "main_finish".to_string(),
            create_finish_step("main_finish", None),
        );
        let mut graph = create_basic_graph(steps, step_id);
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: step_id.to_string(),
            to_step: "main_finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];
        graph
    }

    fn item_schema() -> HashMap<String, SchemaField> {
        let mut nested_props = HashMap::new();
        nested_props.insert(
            "property".to_string(),
            schema_field(SchemaFieldType::String),
        );
        let mut schema = HashMap::new();
        schema.insert("id".to_string(), schema_field(SchemaFieldType::Integer));
        schema.insert("name".to_string(), schema_field(SchemaFieldType::String));
        schema.insert("nested".to_string(), object_schema_field(nested_props));
        schema
    }

    #[test]
    fn test_split_subgraph_data_typo_against_declared_schema_errors() {
        let mut mapping = InputMapping::new();
        mapping.insert("item_name".to_string(), ref_value("data.nmae"));

        let graph = wrap_in_main_graph(
            "split",
            split_step_with_schema("split", subgraph_with_agent_mapping(mapping), item_schema()),
        );
        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            result.errors.iter().any(|e| matches!(
                e,
                ValidationError::UndefinedDataReference { step_id, field_name, .. }
                    if step_id == "sub_agent" && field_name == "nmae"
            )),
            "typo against declared Split inputSchema should be an error; got: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_split_subgraph_data_refs_valid_against_declared_schema() {
        let mut mapping = InputMapping::new();
        mapping.insert("value".to_string(), ref_value("data.id"));
        mapping.insert(
            "property_path".to_string(),
            ref_value("data.nested.property"),
        );

        let graph = wrap_in_main_graph(
            "split",
            split_step_with_schema("split", subgraph_with_agent_mapping(mapping), item_schema()),
        );
        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            result.errors.is_empty(),
            "valid refs against declared Split inputSchema should pass; got: {:?}",
            result.errors
        );
        assert!(
            !result
                .warnings
                .iter()
                .any(|w| matches!(w, ValidationWarning::UnverifiedDataReference { .. })),
            "declared schema means refs are checked, not unverified; got: {:?}",
            result.warnings
        );
    }

    #[test]
    fn test_split_subgraph_without_schema_warns_unverified_data_reference() {
        let mut mapping = InputMapping::new();
        mapping.insert("value".to_string(), ref_value("data.id"));
        mapping.insert("property_path".to_string(), ref_value("data.name"));

        let graph = wrap_in_main_graph(
            "split",
            split_step_with_schema(
                "split",
                subgraph_with_agent_mapping(mapping),
                HashMap::new(),
            ),
        );
        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            result.errors.is_empty(),
            "schema-less Split must not error on data.* refs; got: {:?}",
            result.errors
        );
        assert!(
            result.warnings.iter().any(|w| matches!(
                w,
                ValidationWarning::UnverifiedDataReference { step_id, reference }
                    if step_id == "sub_agent" && reference == "data.id"
            )),
            "schema-less Split should warn that data.* refs are unverifiable; got: {:?}",
            result.warnings
        );
    }

    #[test]
    fn test_while_body_data_typo_validated_against_workflow_schema() {
        let mut mapping = InputMapping::new();
        mapping.insert("value".to_string(), ref_value("data.nmae"));

        let mut graph = wrap_in_main_graph(
            "loop",
            create_while_step(
                "loop",
                always_true_condition(),
                subgraph_with_agent_mapping(mapping),
                Some(3),
            ),
        );
        graph.input_schema = item_schema();
        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            result.errors.iter().any(|e| matches!(
                e,
                ValidationError::UndefinedDataReference { step_id, field_name, .. }
                    if step_id == "sub_agent" && field_name == "nmae"
            )),
            "While body sees the parent's data, so a typo against the workflow inputSchema should error; got: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_while_body_without_any_schema_warns_unverified_data_reference() {
        let mut mapping = InputMapping::new();
        mapping.insert("value".to_string(), ref_value("data.id"));
        mapping.insert("property_path".to_string(), ref_value("data.name"));

        let graph = wrap_in_main_graph(
            "loop",
            create_while_step(
                "loop",
                always_true_condition(),
                subgraph_with_agent_mapping(mapping),
                Some(3),
            ),
        );
        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            result.errors.is_empty(),
            "While body data.* refs without any schema must not error; got: {:?}",
            result.errors
        );
        assert!(
            result.warnings.iter().any(|w| matches!(
                w,
                ValidationWarning::UnverifiedDataReference { step_id, reference }
                    if step_id == "sub_agent" && reference == "data.id"
            )),
            "While body data.* refs without any schema should warn; got: {:?}",
            result.warnings
        );
    }

    #[test]
    fn test_while_nested_in_split_inherits_split_schema() {
        let mut mapping = InputMapping::new();
        mapping.insert("value".to_string(), ref_value("data.nmae"));

        let while_step = create_while_step(
            "inner_loop",
            always_true_condition(),
            subgraph_with_agent_mapping(mapping),
            Some(3),
        );
        let mut split_body_steps = HashMap::new();
        split_body_steps.insert("inner_loop".to_string(), while_step);
        split_body_steps.insert(
            "sub_finish".to_string(),
            create_finish_step("sub_finish", None),
        );
        let mut split_body = create_basic_graph(split_body_steps, "inner_loop");
        split_body.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "inner_loop".to_string(),
            to_step: "sub_finish".to_string(),
            label: None,
            condition: None,
            priority: None,
        }];

        let graph = wrap_in_main_graph(
            "split",
            split_step_with_schema("split", split_body, item_schema()),
        );
        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            result.errors.iter().any(|e| matches!(
                e,
                ValidationError::UndefinedDataReference { step_id, field_name, .. }
                    if step_id == "sub_agent" && field_name == "nmae"
            )),
            "While nested in a Split inherits the Split's iteration schema; got: {:?}",
            result.errors
        );
    }

    /// `workflow.inputs.data` is the run's input in a Split body too (not the
    /// item), so it is checked against the workflow's own inputSchema.
    #[test]
    fn test_split_subgraph_workflow_inputs_data_is_the_run_input() {
        let run_input = |path: &str| {
            let mut mapping = InputMapping::new();
            mapping.insert("value".to_string(), ref_value(path));
            let mut graph = wrap_in_main_graph(
                "split",
                split_step_with_schema(
                    "split",
                    subgraph_with_agent_mapping(mapping),
                    item_schema(),
                ),
            );
            graph
                .input_schema
                .insert("order".to_string(), schema_field(SchemaFieldType::Integer));
            validate_workflow(&graph, &test_catalog()).errors
        };
        let typo = run_input("workflow.inputs.data.ordr");
        assert!(
            typo.iter().any(|e| matches!(
                e,
                ValidationError::UndefinedDataReference { step_id, field_name, .. }
                    if step_id == "sub_agent" && field_name == "ordr"
            )),
            "{typo:?}"
        );
        // A run-input field the item does not have is valid in the body.
        let valid = run_input("workflow.inputs.data.order");
        assert!(
            !valid.iter().any(|e| matches!(
                e,
                ValidationError::UndefinedDataReference { .. }
                    | ValidationError::MissingInputSchema { .. }
            )),
            "{valid:?}"
        );
    }

    #[test]
    fn test_split_subgraph_template_data_typo_warns() {
        let mut mapping = InputMapping::new();
        mapping.insert(
            "item_name".to_string(),
            MappingValue::Template(runtara_dsl::TemplateValue {
                value: "{{ data.nmae }}".to_string(),
            }),
        );

        let graph = wrap_in_main_graph(
            "split",
            split_step_with_schema("split", subgraph_with_agent_mapping(mapping), item_schema()),
        );
        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            result.warnings.iter().any(|w| matches!(
                w,
                ValidationWarning::TemplateReferenceIssue { step_id, reference, .. }
                    if step_id == "sub_agent" && reference == "data.nmae"
            )),
            "template typo against declared Split inputSchema should warn; got: {:?}",
            result.warnings
        );
    }

    // === Cooperative Per-Step Timeout Validation ===

    #[test]
    fn test_agent_and_embed_timeouts_validate() {
        let mut graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "a",
              "executionPlan": [
                {"fromStep":"a","toStep":"embed"},
                {"fromStep":"embed","toStep":"finish"}
              ],
              "steps": {
                "a": {"id":"a","stepType":"Agent","agentId":"testkit",
                  "capabilityId":"get-current-iso-datetime","inputMapping":{},"timeout":5000},
                "embed": {"id":"embed","stepType":"EmbedWorkflow",
                  "childWorkflowId":"child","childVersion":"latest","timeout":9000},
                "finish": {"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .unwrap();

        let child: ExecutionGraph = serde_json::from_value(serde_json::json!({
            "entryPoint":"finish", "steps":{"finish":{"id":"finish","stepType":"Finish"}},
            "executionPlan":[]
        }))
        .unwrap();
        let children = [ClosureChildGraph {
            workflow_id: "child".into(),
            version: 1,
            execution_graph: child,
        }];
        for budget in [None, Some(0), Some(1), Some(u64::MAX)] {
            for step in graph.steps.values_mut() {
                match step {
                    Step::Agent(step) => step.timeout = budget,
                    Step::EmbedWorkflow(step) => step.timeout = budget,
                    _ => {}
                }
            }
            let result = validate_workflow_closure("root", &graph, &test_catalog(), &children);
            assert!(result.is_ok(), "budget={budget:?}: {result:?}");
        }
    }

    #[test]
    fn test_existing_loop_and_signal_timeouts_validate() {
        // Split / While / WaitForSignal timeouts ARE enforced and remain valid.
        // The Agent inside the Split subgraph has no timeout either.
        let graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "split",
              "executionPlan": [
                {"fromStep":"split","toStep":"loop"},
                {"fromStep":"loop","toStep":"wait"},
                {"fromStep":"wait","toStep":"finish"}
              ],
              "steps": {
                "split": {"id":"split","stepType":"Split","config":{
                    "value": {"valueType":"immediate","value":[1]},
                    "timeout": 10000
                  },
                  "subgraph": {
                    "entryPoint": "inner",
                    "executionPlan": [],
                    "steps": {"inner": {"id":"inner","stepType":"Finish"}}
                  }},
                "loop": {"id":"loop","stepType":"While","condition":{
                    "type":"operation","op":"EQ","arguments":[
                      {"valueType":"immediate","value":1},
                      {"valueType":"immediate","value":2}
                    ]},
                  "config": {"maxIterations": 2, "timeout": 10000},
                  "subgraph": {
                    "entryPoint": "wf",
                    "executionPlan": [],
                    "steps": {"wf": {"id":"wf","stepType":"Finish"}}
                  }},
                "wait": {"id":"wait","stepType":"WaitForSignal",
                  "timeoutMs": {"valueType":"immediate","value":10000}},
                "finish": {"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .unwrap();

        let result = validate_workflow(&graph, &test_catalog());

        assert!(!result.has_errors(), "{:?}", result.errors);
    }

    #[test]
    fn test_agent_timeout_validates_inside_while_subgraph() {
        let graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "loop",
              "executionPlan": [
                {"fromStep":"loop","toStep":"finish"}
              ],
              "steps": {
                "loop": {"id":"loop","stepType":"While","condition":{
                    "type":"operation","op":"EQ","arguments":[
                      {"valueType":"immediate","value":1},
                      {"valueType":"immediate","value":2}
                    ]},
                  "subgraph": {
                    "entryPoint": "inner",
                    "executionPlan": [
                      {"fromStep":"inner","toStep":"inner_finish"}
                    ],
                    "steps": {
                      "inner": {"id":"inner","stepType":"Agent","agentId":"testkit",
                        "capabilityId":"get-current-iso-datetime","inputMapping":{},"timeout":1000},
                      "inner_finish": {"id":"inner_finish","stepType":"Finish"}
                    }
                  }},
                "finish": {"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .unwrap();

        let result = validate_workflow(&graph, &test_catalog());

        assert!(!result.has_errors(), "{:?}", result.errors);
    }

    // === AiAgent WaitForSignal Tool onWait Tests (W072) ===

    fn w072_graph(with_on_wait: bool, tool_edge: bool) -> ExecutionGraph {
        let on_wait = if with_on_wait {
            r##","onWait":{"entryPoint":"notify_finish","executionPlan":[],"steps":{"notify_finish":{"id":"notify_finish","stepType":"Finish"}}}"##
        } else {
            ""
        };
        let edge_label = if tool_edge { "approval" } else { "next" };
        let json = format!(
            r##"{{
              "entryPoint": "ai",
              "executionPlan": [
                {{"fromStep":"ai","toStep":"wait","label":"{edge_label}"}},
                {{"fromStep":"ai","toStep":"finish","label":"next"}}
              ],
              "steps": {{
                "ai": {{"id":"ai","stepType":"AiAgent","connectionId":"conn-1","config":{{
                  "systemPrompt":{{"valueType":"immediate","value":"You are helpful"}},
                  "userPrompt":{{"valueType":"immediate","value":"Do the thing"}},
                  "provider":{{"valueType":"immediate","value":"openai"}}
                }}}},
                "wait": {{"id":"wait","stepType":"WaitForSignal"{on_wait}}},
                "finish": {{"id":"finish","stepType":"Finish"}}
              }}
            }}"##
        );
        serde_json::from_str(&json).unwrap()
    }

    #[test]
    fn test_wait_tool_with_on_wait_warns_w072() {
        let graph = w072_graph(true, true);
        let result = validate_workflow(&graph, &test_catalog());

        let w072: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| matches!(w, ValidationWarning::OnWaitIgnoredForAiAgentTool { .. }))
            .collect();
        assert_eq!(w072.len(), 1, "{:?}", result.warnings);
        let display = format!("{}", w072[0]);
        assert!(display.contains("[W072]"), "{display}");
        assert!(display.contains("'approval'"), "{display}");
        assert!(display.contains("'wait'"), "{display}");
    }

    #[test]
    fn test_wait_tool_without_on_wait_no_w072() {
        let graph = w072_graph(false, true);
        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            !result
                .warnings
                .iter()
                .any(|w| matches!(w, ValidationWarning::OnWaitIgnoredForAiAgentTool { .. })),
            "{:?}",
            result.warnings
        );
    }

    #[test]
    fn test_normal_flow_wait_with_on_wait_no_w072() {
        // The wait sits on the AiAgent's "next" edge (normal flow, not a
        // tool): onWait DOES run there, so no warning.
        let graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "ai",
              "executionPlan": [
                {"fromStep":"ai","toStep":"wait","label":"next"},
                {"fromStep":"wait","toStep":"finish"}
              ],
              "steps": {
                "ai": {"id":"ai","stepType":"AiAgent","connectionId":"conn-1","config":{
                  "systemPrompt":{"valueType":"immediate","value":"You are helpful"},
                  "userPrompt":{"valueType":"immediate","value":"Do the thing"},
                  "provider":{"valueType":"immediate","value":"openai"}
                }},
                "wait": {"id":"wait","stepType":"WaitForSignal",
                  "onWait":{"entryPoint":"nf","executionPlan":[],"steps":{"nf":{"id":"nf","stepType":"Finish"}}}},
                "finish": {"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .unwrap();
        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            !result
                .warnings
                .iter()
                .any(|w| matches!(w, ValidationWarning::OnWaitIgnoredForAiAgentTool { .. })),
            "{:?}",
            result.warnings
        );
    }

    // === WaitForSignal onWait scope variable tests ===

    #[test]
    fn test_on_wait_signal_id_variable_reference_is_valid() {
        // The runtime injects `_signal_id` (and `_instance_id`) into the
        // onWait scope (wait_on_wait_variables in runtara-workflow-stdlib);
        // the validator must accept `variables._signal_id` references there.
        let graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "wait",
              "executionPlan": [
                {"fromStep":"wait","toStep":"finish"}
              ],
              "steps": {
                "wait": {"id":"wait","stepType":"WaitForSignal",
                  "onWait":{"entryPoint":"notify","executionPlan":[],
                    "steps":{"notify":{"id":"notify","stepType":"Finish",
                      "inputMapping":{
                        "signalId":{"valueType":"reference","value":"variables._signal_id"},
                        "instanceId":{"valueType":"reference","value":"variables._instance_id"}
                      }}}}},
                "finish": {"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .unwrap();
        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            !result.errors.iter().any(|e| matches!(
                e,
                ValidationError::UndefinedVariableReference { variable_name, .. }
                    if variable_name == "_signal_id" || variable_name == "_instance_id"
            )),
            "{:?}",
            result.errors
        );
    }

    #[test]
    fn test_on_wait_unknown_variable_reference_is_rejected() {
        // `_signal_id` is scoped to onWait; an unknown variable there must
        // still be rejected so the injection isn't a blanket allow.
        let graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "wait",
              "executionPlan": [
                {"fromStep":"wait","toStep":"finish"}
              ],
              "steps": {
                "wait": {"id":"wait","stepType":"WaitForSignal",
                  "onWait":{"entryPoint":"notify","executionPlan":[],
                    "steps":{"notify":{"id":"notify","stepType":"Finish",
                      "inputMapping":{
                        "bogus":{"valueType":"reference","value":"variables._not_a_thing"}
                      }}}}},
                "finish": {"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .unwrap();
        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            result.errors.iter().any(|e| matches!(
                e,
                ValidationError::UndefinedVariableReference { variable_name, .. }
                    if variable_name == "_not_a_thing"
            )),
            "{:?}",
            result.errors
        );
    }

    // === Split Parallelism Advisory Tests (W073) ===

    fn split_graph_with_config(config_extra: &str) -> ExecutionGraph {
        let json = format!(
            r##"{{
              "entryPoint": "split",
              "executionPlan": [
                {{"fromStep":"split","toStep":"finish"}}
              ],
              "steps": {{
                "split": {{"id":"split","stepType":"Split","config":{{
                    "value": {{"valueType":"immediate","value":[1,2]}}{config_extra}
                  }},
                  "subgraph": {{
                    "entryPoint": "inner",
                    "executionPlan": [],
                    "steps": {{"inner": {{"id":"inner","stepType":"Finish"}}}}
                  }}}},
                "finish": {{"id":"finish","stepType":"Finish"}}
              }}
            }}"##
        );
        serde_json::from_str(&json).unwrap()
    }

    #[test]
    fn test_split_parallelism_warns_w073() {
        for (extra, expected_parallelism) in
            [(r#","parallelism":8"#, 8u32), (r#","parallelism":0"#, 0u32)]
        {
            let graph = split_graph_with_config(extra);
            let result = validate_workflow(&graph, &test_catalog());

            let w073: Vec<_> = result
                .warnings
                .iter()
                .filter_map(|w| match w {
                    ValidationWarning::SplitParallelismIgnored {
                        step_id,
                        parallelism,
                    } => Some((step_id.clone(), *parallelism)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                w073,
                vec![("split".to_string(), expected_parallelism)],
                "{:?}",
                result.warnings
            );
        }
        let display = format!(
            "{}",
            ValidationWarning::SplitParallelismIgnored {
                step_id: "split".to_string(),
                parallelism: 8,
            }
        );
        assert!(display.contains("[W073]"), "{display}");
        assert!(display.contains("sequentially"), "{display}");
        // The unset-maxRetries default is the trap that silently forces
        // sequential execution; the advisory must name it.
        assert!(display.contains("maxRetries"), "{display}");
        // A workflow-agent that parks runs as a child run, and runs
        // concurrently; the advisory must not claim every one serializes.
        assert!(display.contains("child run"), "{display}");
    }

    #[test]
    fn test_split_parallelism_one_or_sequential_no_w073() {
        // parallelism=1 and sequential=true match the actual (sequential)
        // behavior - no advisory.
        for extra in [r#","parallelism":1"#, r#","sequential":true"#, ""] {
            let graph = split_graph_with_config(extra);
            let result = validate_workflow(&graph, &test_catalog());

            assert!(
                !result
                    .warnings
                    .iter()
                    .any(|w| matches!(w, ValidationWarning::SplitParallelismIgnored { .. })),
                "extra={extra}: {:?}",
                result.warnings
            );
        }
    }

    // === Edge Condition Tests ===

    fn create_condition_eq(left_ref: &str, right_val: &str) -> runtara_dsl::ConditionExpression {
        runtara_dsl::ConditionExpression::Operation(runtara_dsl::ConditionOperation {
            op: runtara_dsl::ConditionOperator::Eq,
            arguments: vec![
                runtara_dsl::ConditionArgument::Value(MappingValue::Reference(ReferenceValue {
                    value: left_ref.to_string(),
                    type_hint: None,
                    default: None,
                })),
                runtara_dsl::ConditionArgument::Value(MappingValue::Immediate(
                    runtara_dsl::ImmediateValue {
                        value: serde_json::json!(right_val),
                    },
                )),
            ],
        })
    }

    fn create_conditional_step(id: &str) -> Step {
        Step::Conditional(runtara_dsl::ConditionalStep {
            id: id.to_string(),
            name: None,
            condition: runtara_dsl::ConditionExpression::Value(MappingValue::Immediate(
                runtara_dsl::ImmediateValue {
                    value: serde_json::json!(true),
                },
            )),
            breakpoint: None,
        })
    }

    fn create_true_condition() -> runtara_dsl::ConditionExpression {
        runtara_dsl::ConditionExpression::Value(MappingValue::Immediate(
            runtara_dsl::ImmediateValue {
                value: serde_json::json!(true),
            },
        ))
    }

    #[test]
    fn test_edge_condition_unique_priorities_pass() {
        // Two onError edges with different priorities should pass
        let mut steps = HashMap::new();
        // Use Log steps to avoid capability validation issues
        steps.insert("step1".to_string(), create_log_step("step1", None));
        steps.insert("error1".to_string(), create_finish_step("error1", None));
        steps.insert("error2".to_string(), create_finish_step("error2", None));
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "step1");
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "step1".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "step1".to_string(),
                to_step: "error1".to_string(),
                label: Some("onError".to_string()),
                condition: Some(create_condition_eq("__error.category", "transient")),
                priority: Some(10),
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "step1".to_string(),
                to_step: "error2".to_string(),
                label: Some("onError".to_string()),
                condition: Some(create_condition_eq("__error.category", "permanent")),
                priority: Some(5),
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        // Log keeps the fixture free of capability inputs; it cannot route
        // onError (E142), which is not what this test is about.
        let edge_errors: Vec<_> = result
            .errors
            .iter()
            .filter(|error| error.code() != "E142")
            .collect();
        assert!(
            edge_errors.is_empty(),
            "Should pass: unique priorities on onError edges. Errors: {:?}",
            edge_errors
        );
    }

    #[test]
    fn test_edge_condition_duplicate_priorities_fail() {
        // Two onError edges with the same priority should fail
        let mut steps = HashMap::new();
        // Use Log steps to avoid capability validation issues
        steps.insert("step1".to_string(), create_log_step("step1", None));
        steps.insert("error1".to_string(), create_finish_step("error1", None));
        steps.insert("error2".to_string(), create_finish_step("error2", None));
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "step1");
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "step1".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "step1".to_string(),
                to_step: "error1".to_string(),
                label: Some("onError".to_string()),
                condition: Some(create_condition_eq("__error.category", "transient")),
                priority: Some(5), // Same priority as error2
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "step1".to_string(),
                to_step: "error2".to_string(),
                label: Some("onError".to_string()),
                condition: Some(create_condition_eq("__error.category", "permanent")),
                priority: Some(5), // Same priority as error1
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(result.has_errors(), "Should fail: duplicate priorities");
        assert!(
            result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::DuplicateEdgePriority { .. })),
            "Should have DuplicateEdgePriority error"
        );
    }

    #[test]
    fn test_edge_condition_multiple_default_edges_fail() {
        // Two onError edges without conditions should fail
        let mut steps = HashMap::new();
        // Use Log steps to avoid capability validation issues
        steps.insert("step1".to_string(), create_log_step("step1", None));
        steps.insert("error1".to_string(), create_finish_step("error1", None));
        steps.insert("error2".to_string(), create_finish_step("error2", None));
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "step1");
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "step1".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "step1".to_string(),
                to_step: "error1".to_string(),
                label: Some("onError".to_string()),
                condition: None, // No condition
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "step1".to_string(),
                to_step: "error2".to_string(),
                label: Some("onError".to_string()),
                condition: None, // No condition - duplicate default
                priority: None,
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.has_errors(),
            "Should fail: multiple default onError edges"
        );
        assert!(
            result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::MultipleDefaultEdges { .. })),
            "Should have MultipleDefaultEdges error"
        );
    }

    #[test]
    fn test_edge_condition_single_default_with_conditional_pass() {
        // One default edge + one conditional edge should pass
        let mut steps = HashMap::new();
        // Use Log steps to avoid capability validation issues
        steps.insert("step1".to_string(), create_log_step("step1", None));
        steps.insert("error1".to_string(), create_finish_step("error1", None));
        steps.insert(
            "error_default".to_string(),
            create_finish_step("error_default", None),
        );
        steps.insert("finish".to_string(), create_finish_step("finish", None));

        let mut graph = create_basic_graph(steps, "step1");
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "step1".to_string(),
                to_step: "finish".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "step1".to_string(),
                to_step: "error1".to_string(),
                label: Some("onError".to_string()),
                condition: Some(create_condition_eq("__error.category", "transient")),
                priority: Some(10),
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "step1".to_string(),
                to_step: "error_default".to_string(),
                label: Some("onError".to_string()),
                condition: None, // Default fallback
                priority: None,
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        // Log keeps the fixture free of capability inputs; it cannot route
        // onError (E142), which is not what this test is about.
        let edge_errors: Vec<_> = result
            .errors
            .iter()
            .filter(|error| error.code() != "E142")
            .collect();
        assert!(
            edge_errors.is_empty(),
            "Should pass: one conditional + one default onError edge. Errors: {:?}",
            edge_errors
        );
    }

    #[test]
    fn test_edge_condition_unlabeled_parallel_fanout_to_distinct_finishes_rejected() {
        // Unconditional parallel fan-out to two distinct Finish steps that never
        // re-converge is an ambiguous exit: both branches run, so the workflow
        // would reach two independent terminals. This must be rejected.
        let mut steps = HashMap::new();
        // Use Log steps to avoid capability validation issues
        steps.insert("start".to_string(), create_log_step("start", None));
        steps.insert("branch1".to_string(), create_finish_step("branch1", None));
        steps.insert("branch2".to_string(), create_finish_step("branch2", None));

        let mut graph = create_basic_graph(steps, "start");
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "start".to_string(),
                to_step: "branch1".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "start".to_string(),
                to_step: "branch2".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.errors.iter().any(|e| matches!(
                e,
                ValidationError::ParallelFanoutNoMerge { from_step, .. } if from_step == "start"
            )),
            "Non-merging parallel fan-out to distinct finishes must be rejected. Errors: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_edge_condition_next_label_parallel_fanout_to_distinct_finishes_rejected() {
        // "next" is a reserved label meaning "continue to next step" and is
        // semantically equivalent to no label, so "next"-labeled parallel fan-out
        // to distinct finishes is the same ambiguous-exit case and is rejected too.
        let mut steps = HashMap::new();
        steps.insert("start".to_string(), create_log_step("start", None));
        steps.insert("branch1".to_string(), create_finish_step("branch1", None));
        steps.insert("branch2".to_string(), create_finish_step("branch2", None));

        let mut graph = create_basic_graph(steps, "start");
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "start".to_string(),
                to_step: "branch1".to_string(),
                label: Some("next".to_string()),
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "start".to_string(),
                to_step: "branch2".to_string(),
                label: Some("next".to_string()),
                condition: None,
                priority: None,
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.errors.iter().any(|e| matches!(
                e,
                ValidationError::ParallelFanoutNoMerge { from_step, .. } if from_step == "start"
            )),
            "'next'-labeled non-merging parallel fan-out must be rejected. Errors: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_edge_condition_parallel_fanout_rejoining_at_finish_passes() {
        // Valid parallel fan-out: both branches run and re-converge at a single
        // Finish (a diamond). One unambiguous exit — must pass.
        let mut steps = HashMap::new();
        steps.insert("start".to_string(), create_log_step("start", None));
        steps.insert("left".to_string(), create_log_step("left", None));
        steps.insert("right".to_string(), create_log_step("right", None));
        steps.insert("join".to_string(), create_finish_step("join", None));

        let mut graph = create_basic_graph(steps, "start");
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "start".to_string(),
                to_step: "left".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "start".to_string(),
                to_step: "right".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "left".to_string(),
                to_step: "join".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "right".to_string(),
                to_step: "join".to_string(),
                label: None,
                condition: None,
                priority: None,
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            !result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::ParallelFanoutNoMerge { .. })),
            "Re-joining parallel fan-out (diamond) must pass. Errors: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_conditional_true_false_edges_pass() {
        let mut steps = HashMap::new();
        steps.insert("check".to_string(), create_conditional_step("check"));
        steps.insert("yes".to_string(), create_finish_step("yes", None));
        steps.insert("no".to_string(), create_finish_step("no", None));

        let mut graph = create_basic_graph(steps, "check");
        graph.execution_plan = vec![
            runtara_dsl::ExecutionPlanEdge {
                from_step: "check".to_string(),
                to_step: "yes".to_string(),
                label: Some("true".to_string()),
                condition: None,
                priority: None,
            },
            runtara_dsl::ExecutionPlanEdge {
                from_step: "check".to_string(),
                to_step: "no".to_string(),
                label: Some("false".to_string()),
                condition: None,
                priority: None,
            },
        ];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            !result.has_errors(),
            "Should pass: Conditional branches use true/false labels. Errors: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_conditional_unlabeled_condition_edge_fails() {
        let mut steps = HashMap::new();
        steps.insert("check".to_string(), create_conditional_step("check"));
        steps.insert("yes".to_string(), create_finish_step("yes", None));

        let mut graph = create_basic_graph(steps, "check");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "check".to_string(),
            to_step: "yes".to_string(),
            label: None,
            condition: Some(create_true_condition()),
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::InvalidConditionalEdge { .. })),
            "Should fail: Conditional branch edges must be labeled true/false. Errors: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_conditional_labeled_condition_edge_fails() {
        let mut steps = HashMap::new();
        steps.insert("check".to_string(), create_conditional_step("check"));
        steps.insert("yes".to_string(), create_finish_step("yes", None));

        let mut graph = create_basic_graph(steps, "check");
        graph.execution_plan = vec![runtara_dsl::ExecutionPlanEdge {
            from_step: "check".to_string(),
            to_step: "yes".to_string(),
            label: Some("true".to_string()),
            condition: Some(create_true_condition()),
            priority: None,
        }];

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::InvalidConditionalEdge { .. })),
            "Should fail: Conditional true/false edges must not define edge.condition. Errors: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_edge_condition_error_display() {
        let err = ValidationError::DuplicateEdgePriority {
            from_step: "agent1".to_string(),
            label: Some("onError".to_string()),
            priority: 5,
            duplicate_targets: vec!["error1".to_string(), "error2".to_string()],
        };
        let display = format!("{}", err);
        assert!(display.contains("[E070]"), "Should have error code E070");
        assert!(display.contains("agent1"), "Should include from_step");
        assert!(display.contains("onError"), "Should include label");
        assert!(display.contains("priority 5"), "Should include priority");

        let err2 = ValidationError::MultipleDefaultEdges {
            from_step: "agent1".to_string(),
            label: Some("onError".to_string()),
            targets: vec!["error1".to_string(), "error2".to_string()],
        };
        let display2 = format!("{}", err2);
        assert!(display2.contains("[E071]"), "Should have error code E071");
        assert!(
            display2.contains("At most one"),
            "Should mention single default"
        );

        let err3 = ValidationError::InvalidConditionalEdge {
            from_step: "check".to_string(),
            to_step: "finish".to_string(),
            label: None,
            reason: "Conditional steps route only through edges labeled 'true' or 'false'"
                .to_string(),
        };
        let display3 = format!("{}", err3);
        assert!(display3.contains("[E072]"), "Should have error code E072");
        assert!(display3.contains("check"), "Should include from_step");
        assert!(
            display3.contains("(default)"),
            "Should include default label"
        );
    }

    #[test]
    fn test_validate_with_children_detects_missing_inputs() {
        // Parent workflow with EmbedWorkflow step
        let parent_json = r#"{
            "steps": {
                "start": {
                    "stepType": "EmbedWorkflow",
                    "id": "start",
                    "childWorkflowId": "child-1",
                    "childVersion": "latest",
                    "inputMapping": {
                        "provided_field": { "valueType": "immediate", "value": "test" }
                    }
                },
                "finish": { "stepType": "Finish", "id": "finish" }
            },
            "entryPoint": "start",
            "executionPlan": [{ "fromStep": "start", "toStep": "finish" }]
        }"#;

        // Child workflow with required fields
        let child_json = r#"{
            "steps": {
                "finish": { "stepType": "Finish", "id": "finish" }
            },
            "entryPoint": "finish",
            "inputSchema": {
                "required_field": { "type": "string", "required": true },
                "provided_field": { "type": "string", "required": true }
            }
        }"#;

        let parent: ExecutionGraph = serde_json::from_str(parent_json).unwrap();
        let child: ExecutionGraph = serde_json::from_str(child_json).unwrap();

        let mut children = HashMap::new();
        children.insert("child-1".to_string(), child);

        let result = validate_workflow_with_children(&parent, &test_catalog(), &children);

        assert!(result.has_errors());
        assert!(result.errors.iter().any(|e| matches!(
            e,
            ValidationError::MissingChildRequiredInputs { missing_fields, .. }
                if missing_fields.iter().any(|f| f.name == "required_field")
        )));
    }

    #[test]
    fn test_validate_with_children_checks_embed_output_references() {
        let parent: ExecutionGraph = serde_json::from_value(serde_json::json!({
            "steps": {
                "data": { "stepType": "EmbedWorkflow", "id": "data", "childWorkflowId": "child-1",
                    "childVersion": "latest" },
                "plain": { "stepType": "EmbedWorkflow", "id": "plain", "childWorkflowId": "child-2",
                    "childVersion": "latest" },
                "sub.flow": { "stepType": "EmbedWorkflow", "id": "sub.flow", "childWorkflowId": "child-1",
                    "childVersion": "latest" },
                "finish": { "stepType": "Finish", "id": "finish", "inputMapping": {
                    "rows": { "valueType": "reference", "value": "steps.data.outputs.rows" },
                    "first": { "valueType": "reference", "value": "steps.data.outputs.rows[0]" },
                    "typo": { "valueType": "reference", "value": "steps.data.outputs.rowz" },
                    "note": { "valueType": "template", "value": "{{ steps.data.outputs.totl }} total" },
                    "free": { "valueType": "reference", "value": "steps.plain.outputs.anything" },
                    // Bracket spellings tokenize like the dotted form, so they
                    // are checked like it — including a step id with a dot.
                    "bracket_root": { "valueType": "reference", "value": "steps[\"data\"].outputs.rowz" },
                    "bracket_field": { "valueType": "reference", "value": "steps.data.outputs[\"totl\"]" },
                    "bracket_ok": { "valueType": "reference", "value": "steps[\"data\"][\"outputs\"][\"rows\"][0]" },
                    "dotted_id": { "valueType": "reference", "value": "steps[\"sub.flow\"].outputs.rowz" }
                } }
            },
            "entryPoint": "data",
            "executionPlan": [
                { "fromStep": "data", "toStep": "plain" },
                { "fromStep": "plain", "toStep": "sub.flow" },
                { "fromStep": "sub.flow", "toStep": "finish" }
            ]
        }))
        .unwrap();
        let declared: ExecutionGraph = serde_json::from_value(serde_json::json!({
            "steps": { "finish": { "stepType": "Finish", "id": "finish" } },
            "entryPoint": "finish",
            "outputSchema": {
                "rows": { "type": "array" },
                "total": { "type": "number" }
            }
        }))
        .unwrap();
        // A child without an output schema is not checked.
        let undeclared: ExecutionGraph = serde_json::from_value(serde_json::json!({
            "steps": { "finish": { "stepType": "Finish", "id": "finish" } },
            "entryPoint": "finish"
        }))
        .unwrap();
        let children = HashMap::from([
            ("child-1".to_string(), declared),
            ("child-2".to_string(), undeclared),
        ]);
        let result = validate_workflow_with_children(&parent, &test_catalog(), &children);
        let missing: Vec<(&str, &str)> = result
            .errors
            .iter()
            .filter_map(|e| match e {
                ValidationError::UndefinedReferenceField {
                    missing_field,
                    reference,
                    available_fields,
                    ..
                } => {
                    assert_eq!(available_fields, &["rows", "total"]);
                    Some((missing_field.as_str(), reference.as_str()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            missing,
            [
                ("totl", r#"steps.data.outputs["totl"]"#),
                ("rowz", r#"steps["data"].outputs.rowz"#),
                ("rowz", r#"steps["sub.flow"].outputs.rowz"#),
                ("totl", "steps.data.outputs.totl"),
                ("rowz", "steps.data.outputs.rowz")
            ]
        );
    }

    /// A malformed path into an embed's outputs is reported once, as a
    /// malformed path. The embed check reads the tokenizer's repaired segments,
    /// so without its own guard it added an E058 named after a key the author
    /// never wrote (`"rowz`, quote included).
    #[test]
    fn test_malformed_embed_output_reference_reports_a_single_error() {
        let child: ExecutionGraph = serde_json::from_value(serde_json::json!({
            "steps": { "finish": { "stepType": "Finish", "id": "finish" } },
            "entryPoint": "finish",
            "outputSchema": { "rows": { "type": "array" } }
        }))
        .unwrap();
        let children = HashMap::from([("child-1".to_string(), child)]);

        for reference in [
            r#"steps.data.outputs["rowz"#,
            "steps.data.outputs[rowz",
            "steps.data..outputs.rowz",
            ".steps.data.outputs.rowz",
            "steps.data.outputs.rowz.",
        ] {
            let parent: ExecutionGraph = serde_json::from_value(serde_json::json!({
                "steps": {
                    "data": { "stepType": "EmbedWorkflow", "id": "data", "childWorkflowId": "child-1",
                        "childVersion": "latest" },
                    "finish": { "stepType": "Finish", "id": "finish", "inputMapping": {
                        "out": { "valueType": "reference", "value": reference }
                    } }
                },
                "entryPoint": "data",
                "executionPlan": [{ "fromStep": "data", "toStep": "finish" }]
            }))
            .unwrap();
            let result = validate_workflow_with_children(&parent, &test_catalog(), &children);
            assert_eq!(
                malformed_path_errors(&result, reference).len(),
                1,
                "`{reference}` must be rejected exactly once: {:?}",
                result.errors
            );
            assert!(
                !result
                    .errors
                    .iter()
                    .any(|error| matches!(error, ValidationError::UndefinedReferenceField { .. })),
                "`{reference}` must not also report its repaired key: {:?}",
                result.errors
            );
        }
    }

    #[test]
    fn test_validate_with_children_detects_cycles() {
        // Workflow A calls B, B calls A
        let workflow_a_json = r#"{
            "steps": {
                "call_b": {
                    "stepType": "EmbedWorkflow",
                    "id": "call_b",
                    "childWorkflowId": "workflow-b",
                    "childVersion": "latest"
                },
                "finish": { "stepType": "Finish", "id": "finish" }
            },
            "entryPoint": "call_b",
            "executionPlan": [{ "fromStep": "call_b", "toStep": "finish" }]
        }"#;

        let workflow_b_json = r#"{
            "steps": {
                "call_a": {
                    "stepType": "EmbedWorkflow",
                    "id": "call_a",
                    "childWorkflowId": "workflow-a",
                    "childVersion": "latest"
                },
                "finish": { "stepType": "Finish", "id": "finish" }
            },
            "entryPoint": "call_a",
            "executionPlan": [{ "fromStep": "call_a", "toStep": "finish" }]
        }"#;

        let workflow_a: ExecutionGraph = serde_json::from_str(workflow_a_json).unwrap();
        let workflow_b: ExecutionGraph = serde_json::from_str(workflow_b_json).unwrap();

        let mut children = HashMap::new();
        children.insert("workflow-a".to_string(), workflow_a.clone());
        children.insert("workflow-b".to_string(), workflow_b);

        let result = validate_workflow_with_children(&workflow_a, &test_catalog(), &children);

        assert!(result.has_errors());
        assert!(
            result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::CircularDependency { .. }))
        );
    }

    // --- E027: query-only condition operators in workflow conditions ---

    fn e027_operators(result: &ValidationResult) -> Vec<(String, String)> {
        result
            .errors
            .iter()
            .filter_map(|error| match error {
                ValidationError::QueryOnlyConditionOperator {
                    step_id, operator, ..
                } => Some((step_id.clone(), operator.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn e027_rejected_in_conditional_condition() {
        let graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "check",
              "executionPlan": [
                {"fromStep":"check","toStep":"finish_true","label":"true"},
                {"fromStep":"check","toStep":"finish_false","label":"false"}
              ],
              "steps": {
                "check": {"id":"check","stepType":"Conditional","condition":{
                  "type":"operation","op":"MATCH","arguments":[
                    {"valueType":"reference","value":"variables.text"},
                    {"valueType":"immediate","value":"needle"}
                  ]}},
                "finish_true": {"id":"finish_true","stepType":"Finish"},
                "finish_false": {"id":"finish_false","stepType":"Finish"}
              },
              "variables": {"text": {"type": "string", "value": "haystack"}}
            }"##,
        )
        .unwrap();

        let result = validate_workflow(&graph, &test_catalog());
        assert_eq!(
            e027_operators(&result),
            vec![("check".to_string(), "MATCH".to_string())],
            "{:?}",
            result.errors
        );
        let display = result
            .errors
            .iter()
            .find(|e| matches!(e, ValidationError::QueryOnlyConditionOperator { .. }))
            .map(|e| format!("{e}"))
            .unwrap();
        assert!(display.contains("[E027]"), "{display}");
        assert!(display.contains("MATCH"), "{display}");
    }

    #[test]
    fn e027_rejected_in_while_condition() {
        let graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "loop",
              "executionPlan": [
                {"fromStep":"loop","toStep":"finish"}
              ],
              "steps": {
                "loop": {"id":"loop","stepType":"While","condition":{
                  "type":"operation","op":"SIMILARITY_GTE","arguments":[
                    {"valueType":"reference","value":"variables.text"},
                    {"valueType":"immediate","value":"query"},
                    {"valueType":"immediate","value":0.8}
                  ]},
                  "subgraph": {
                    "entryPoint": "inner_finish",
                    "executionPlan": [],
                    "steps": {"inner_finish": {"id":"inner_finish","stepType":"Finish"}}
                  }},
                "finish": {"id":"finish","stepType":"Finish"}
              },
              "variables": {"text": {"type": "string", "value": "haystack"}}
            }"##,
        )
        .unwrap();

        let result = validate_workflow(&graph, &test_catalog());
        assert_eq!(
            e027_operators(&result),
            vec![("loop".to_string(), "SIMILARITY_GTE".to_string())],
            "{:?}",
            result.errors
        );
    }

    #[test]
    fn e027_rejected_in_filter_condition() {
        let graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "filter",
              "executionPlan": [
                {"fromStep":"filter","toStep":"finish"}
              ],
              "steps": {
                "filter": {"id":"filter","stepType":"Filter","config":{
                  "value": {"valueType":"immediate","value":[1,2,3]},
                  "condition": {"type":"operation","op":"COSINE_DISTANCE_LTE","arguments":[
                    {"valueType":"reference","value":"item.embedding"},
                    {"valueType":"immediate","value":[0.1,0.2]},
                    {"valueType":"immediate","value":0.3}
                  ]}}},
                "finish": {"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .unwrap();

        let result = validate_workflow(&graph, &test_catalog());
        assert_eq!(
            e027_operators(&result),
            vec![("filter".to_string(), "COSINE_DISTANCE_LTE".to_string())],
            "{:?}",
            result.errors
        );
    }

    #[test]
    fn e027_rejected_in_edge_and_on_error_edge_conditions() {
        let graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "a",
              "executionPlan": [
                {"fromStep":"a","toStep":"finish_match","condition":{
                  "type":"operation","op":"MATCH","arguments":[
                    {"valueType":"reference","value":"variables.text"},
                    {"valueType":"immediate","value":"needle"}
                  ]}},
                {"fromStep":"a","toStep":"finish_default"},
                {"fromStep":"a","toStep":"finish_err","label":"onError","condition":{
                  "type":"operation","op":"L2_DISTANCE_LTE","arguments":[
                    {"valueType":"reference","value":"steps.__error.embedding"},
                    {"valueType":"immediate","value":[0.0]},
                    {"valueType":"immediate","value":1.0}
                  ]}}
              ],
              "steps": {
                "a": {"id":"a","stepType":"Agent","agentId":"testkit","capabilityId":"get-current-iso-datetime","inputMapping":{}},
                "finish_match": {"id":"finish_match","stepType":"Finish"},
                "finish_default": {"id":"finish_default","stepType":"Finish"},
                "finish_err": {"id":"finish_err","stepType":"Finish"}
              },
              "variables": {"text": {"type": "string", "value": "haystack"}}
            }"##,
        )
        .unwrap();

        let result = validate_workflow(&graph, &test_catalog());
        let mut operators = e027_operators(&result);
        operators.sort();
        assert_eq!(
            operators,
            vec![
                ("a".to_string(), "L2_DISTANCE_LTE".to_string()),
                ("a".to_string(), "MATCH".to_string())
            ],
            "{:?}",
            result.errors
        );
    }

    #[test]
    fn e027_rejected_inside_split_subgraph_and_nested_under_and() {
        let graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "split",
              "executionPlan": [
                {"fromStep":"split","toStep":"finish"}
              ],
              "steps": {
                "split": {"id":"split","stepType":"Split","config":{
                    "value": {"valueType":"immediate","value":[1,2]}
                  },
                  "subgraph": {
                    "entryPoint": "check",
                    "executionPlan": [
                      {"fromStep":"check","toStep":"f_true","label":"true"},
                      {"fromStep":"check","toStep":"f_false","label":"false"}
                    ],
                    "steps": {
                      "check": {"id":"check","stepType":"Conditional","condition":{
                        "type":"operation","op":"AND","arguments":[
                          {"type":"operation","op":"MATCH","arguments":[
                            {"valueType":"reference","value":"data.text"},
                            {"valueType":"immediate","value":"needle"}
                          ]},
                          {"type":"operation","op":"EQ","arguments":[
                            {"valueType":"immediate","value":1},
                            {"valueType":"immediate","value":1}
                          ]}
                        ]}},
                      "f_true": {"id":"f_true","stepType":"Finish"},
                      "f_false": {"id":"f_false","stepType":"Finish"}
                    }
                  }},
                "finish": {"id":"finish","stepType":"Finish"}
              }
            }"##,
        )
        .unwrap();

        let result = validate_workflow(&graph, &test_catalog());
        assert_eq!(
            e027_operators(&result),
            vec![("check".to_string(), "MATCH".to_string())],
            "{:?}",
            result.errors
        );
    }

    #[test]
    fn e027_not_raised_for_object_model_query_conditions() {
        // SIMILARITY_GTE is legitimate inside an object-model query condition
        // (it travels as agent inputMapping JSON, not a workflow condition).
        let condition = serde_json::json!({
            "type": "operation",
            "op": "SIMILARITY_GTE",
            "arguments": [
                {"valueType": "reference", "value": "embedding"},
                {"valueType": "reference", "value": "data.query_embedding"},
                {"valueType": "immediate", "value": 0.8}
            ]
        });
        let mut steps = HashMap::new();
        steps.insert(
            "bulk".to_string(),
            create_object_model_bulk_update_step("bulk", "object_model", condition),
        );
        let graph = create_basic_graph(steps, "bulk");

        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            e027_operators(&result).is_empty(),
            "object-model query conditions must not trigger E027: {:?}",
            result.errors
        );
    }
}

#[cfg(test)]
mod reference_extraction_tests {
    use super::*;
    use runtara_dsl::{ImmediateValue, MappingValue, ReferenceValue};

    #[test]
    fn test_extract_references_from_mapping_value() {
        let mut refs = Vec::new();

        // Reference value
        let ref_val = MappingValue::Reference(ReferenceValue {
            value: "data.customer_id".to_string(),
            type_hint: None,
            default: None,
        });
        extract_references_from_mapping_value(&ref_val, &mut refs);
        assert_eq!(refs, vec!["data.customer_id"]);

        refs.clear();

        // Immediate value (no references)
        let imm_val = MappingValue::Immediate(ImmediateValue {
            value: serde_json::json!("test"),
        });
        extract_references_from_mapping_value(&imm_val, &mut refs);
        assert!(refs.is_empty());
    }

    #[test]
    fn test_parse_reference_parts() {
        // data reference
        let (root, field) = parse_reference("data.customer_id").unwrap();
        assert_eq!(root, "data");
        assert_eq!(field, "customer_id");

        // variables reference
        let (root, field) = parse_reference("variables.counter").unwrap();
        assert_eq!(root, "variables");
        assert_eq!(field, "counter");

        // nested reference - extract top-level field
        let (root, field) = parse_reference("data.order.items").unwrap();
        assert_eq!(root, "data");
        assert_eq!(field, "order");

        // steps reference (not data or variables)
        let result = parse_reference("steps.fetch.outputs");
        assert!(result.is_none());

        // root-level bracket: the body is one opaque key, not a split path
        let (root, field) = parse_reference(r#"data["a.b"]"#).unwrap();
        assert_eq!(root, "data");
        assert_eq!(field, "a.b");

        // single quotes tokenize identically
        let (root, field) = parse_reference(r#"data['a.b']"#).unwrap();
        assert_eq!(root, "data");
        assert_eq!(field, "a.b");

        // an indexed tail belongs to the path, not to the field name
        let (root, field) = parse_reference("variables.rows[0].sku").unwrap();
        assert_eq!(root, "variables");
        assert_eq!(field, "rows");

        // a root-level index still occupies the field position
        let (root, field) = parse_reference("data[0]").unwrap();
        assert_eq!(root, "data");
        assert_eq!(field, "0");

        // a bare root has no field to report
        assert!(parse_reference("data").is_none());
    }

    #[test]
    fn test_template_value_no_references_extracted() {
        let mut refs = Vec::new();
        let tmpl = MappingValue::Template(runtara_dsl::TemplateValue {
            value: "Bearer {{ steps.conn.outputs.api_key }}".to_string(),
        });
        extract_references_from_mapping_value(&tmpl, &mut refs);
        // Templates don't extract references statically — minijinja resolves at runtime
        assert!(refs.is_empty());
    }
}

#[cfg(test)]
mod template_validation_tests {
    use super::tests::test_catalog;
    use super::*;

    #[test]
    fn test_validate_template_syntax_valid() {
        assert!(validate_template_syntax("Hello {{ name }}").is_none());
        assert!(validate_template_syntax("{{ x | upper }}").is_none());
        assert!(validate_template_syntax("{% if a %}yes{% endif %}").is_none());
        assert!(validate_template_syntax("plain text").is_none());
    }

    #[test]
    fn test_validate_template_syntax_invalid() {
        let err = validate_template_syntax("{{ unclosed");
        assert!(err.is_some());
        assert!(err.unwrap().contains("syntax error"));
    }

    #[test]
    fn test_validate_template_syntax_invalid_block() {
        let err = validate_template_syntax("{% if %}");
        assert!(err.is_some());
    }

    #[test]
    fn test_template_in_mapping_passes_validation() {
        let json = r#"{
            "steps": {
                "fetch": {
                    "stepType": "Agent", "id": "fetch",
                    "agentId": "http", "capabilityId": "request",
                    "inputMapping": {
                        "url": {
                            "valueType": "template",
                            "value": "https://api.example.com/{{ data.path }}"
                        }
                    }
                },
                "finish": { "stepType": "Finish", "id": "finish" }
            },
            "entryPoint": "fetch",
            "executionPlan": [
                { "fromStep": "fetch", "toStep": "finish" }
            ]
        }"#;
        let graph: ExecutionGraph = serde_json::from_str(json).unwrap();
        let result = validate_workflow(&graph, &test_catalog());
        let template_errors: Vec<_> = result
            .errors
            .iter()
            .filter(|e| matches!(e, ValidationError::InvalidReferencePath { .. }))
            .collect();
        assert!(
            template_errors.is_empty(),
            "Unexpected template errors: {template_errors:?}"
        );
    }

    #[test]
    fn test_template_syntax_error_caught_at_validation() {
        let json = r#"{
            "steps": {
                "fetch": {
                    "stepType": "Agent", "id": "fetch",
                    "agentId": "http", "capabilityId": "request",
                    "inputMapping": {
                        "url": {
                            "valueType": "template",
                            "value": "{{ unclosed"
                        }
                    }
                },
                "finish": { "stepType": "Finish", "id": "finish" }
            },
            "entryPoint": "fetch",
            "executionPlan": [
                { "fromStep": "fetch", "toStep": "finish" }
            ]
        }"#;
        let graph: ExecutionGraph = serde_json::from_str(json).unwrap();
        let result = validate_workflow(&graph, &test_catalog());
        assert!(
            result.errors.iter().any(|e| matches!(
                e,
                ValidationError::InvalidTemplateSyntax { reason, .. }
                    if reason.contains("syntax error")
            )),
            "Expected template syntax error (E148), got: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_template_unknown_step_reference_warns_without_error() {
        let json = r#"{
            "steps": {
                "finish": {
                    "stepType": "Finish",
                    "id": "finish",
                    "inputMapping": {
                        "summary": {
                            "valueType": "template",
                            "value": "Archive: {{ steps.missing_archive.outputs.file }}"
                        }
                    }
                }
            },
            "entryPoint": "finish"
        }"#;
        let graph: ExecutionGraph = serde_json::from_str(json).unwrap();
        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            !result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::InvalidStepReference { .. })),
            "{:?}",
            result.errors
        );
        assert!(
            result.warnings.iter().any(|w| matches!(
                w,
                ValidationWarning::TemplateReferenceIssue {
                    reference,
                    reason,
                    ..
                } if reference == "steps.missing_archive.outputs.file"
                    && reason.contains("does not exist")
            )),
            "{:?}",
            result.warnings
        );
    }

    #[test]
    fn test_template_data_reference_missing_schema_warns_without_error() {
        let json = r#"{
            "steps": {
                "finish": {
                    "stepType": "Finish",
                    "id": "finish",
                    "inputMapping": {
                        "summary": {
                            "valueType": "template",
                            "value": "Customer: {{ data.customer.id }}"
                        }
                    }
                }
            },
            "entryPoint": "finish"
        }"#;
        let graph: ExecutionGraph = serde_json::from_str(json).unwrap();
        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            !result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::MissingInputSchema { .. })),
            "{:?}",
            result.errors
        );
        assert!(
            result.warnings.iter().any(|w| matches!(
                w,
                ValidationWarning::TemplateReferenceIssue {
                    reference,
                    reason,
                    ..
                } if reference == "data.customer.id"
                    && reason.contains("no inputSchema is defined")
            )),
            "{:?}",
            result.warnings
        );
    }

    #[test]
    fn test_template_static_references_valid_no_warning() {
        let json = r#"{
            "steps": {
                "source": {
                    "stepType": "Log",
                    "id": "source",
                    "message": "ok",
                    "level": "info"
                },
                "finish": {
                    "stepType": "Finish",
                    "id": "finish",
                    "inputMapping": {
                        "summary": {
                            "valueType": "template",
                            "value": "{{ steps.source.outputs.value }} {{ data.customer.id }} {{ variables.token }}"
                        }
                    }
                }
            },
            "entryPoint": "source",
            "executionPlan": [
                { "fromStep": "source", "toStep": "finish" }
            ],
            "inputSchema": {
                "customer": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" }
                    }
                }
            },
            "variables": {
                "token": { "type": "string", "value": "abc" }
            }
        }"#;
        let graph: ExecutionGraph = serde_json::from_str(json).unwrap();
        let result = validate_workflow(&graph, &test_catalog());

        assert!(
            !result
                .warnings
                .iter()
                .any(|w| matches!(w, ValidationWarning::TemplateReferenceIssue { .. })),
            "{:?}",
            result.warnings
        );
    }

    #[test]
    fn dangling_execution_plan_edge_is_e014() {
        let graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "now_ts",
              "executionPlan": [
                { "fromStep": "now_ts", "toStep": "finish" },
                { "fromStep": "parse_alias", "toStep": "create_alias" }
              ],
              "steps": {
                "now_ts": { "id": "now_ts", "stepType": "Agent", "agentId": "testkit", "capabilityId": "get-current-iso-datetime", "inputMapping": {} },
                "finish": { "id": "finish", "stepType": "Finish", "inputMapping": { "ts": { "value": "steps.now_ts.outputs", "valueType": "reference" } } }
              }
            }"##,
        )
        .unwrap();

        let mut result = ValidationResult::default();
        validate_edge_endpoints(&graph, &mut result);

        // Both endpoints of the dangling edge are absent from `steps`.
        assert!(result.errors.iter().any(|e| matches!(e,
            ValidationError::EdgeReferencesUnknownStep { missing_step, .. } if missing_step == "parse_alias")));
        assert!(result.errors.iter().any(|e| matches!(e,
            ValidationError::EdgeReferencesUnknownStep { missing_step, .. } if missing_step == "create_alias")));

        let msg = result
            .errors
            .iter()
            .find(|e| matches!(e, ValidationError::EdgeReferencesUnknownStep { .. }))
            .unwrap()
            .to_string();
        assert!(msg.contains("[E014]"), "{msg}");
    }

    #[test]
    fn wellformed_graph_has_no_e014() {
        let graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "now_ts",
              "executionPlan": [ { "fromStep": "now_ts", "toStep": "finish" } ],
              "steps": {
                "now_ts": { "id": "now_ts", "stepType": "Agent", "agentId": "testkit", "capabilityId": "get-current-iso-datetime", "inputMapping": {} },
                "finish": { "id": "finish", "stepType": "Finish", "inputMapping": { "ts": { "value": "steps.now_ts.outputs", "valueType": "reference" } } }
              }
            }"##,
        )
        .unwrap();

        let mut result = ValidationResult::default();
        validate_edge_endpoints(&graph, &mut result);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
    }

    #[test]
    fn redundant_normal_and_on_error_edge_to_same_target_warns_w040() {
        let graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "a",
              "executionPlan": [
                {"fromStep":"a","toStep":"b"},
                {"fromStep":"b","toStep":"finish_ok"},
                {"fromStep":"a","label":"onError","toStep":"err_persist"},
                {"fromStep":"err_persist","toStep":"finish_err"},
                {"fromStep":"err_persist","label":"onError","toStep":"finish_err"}
              ],
              "steps": {
                "a": {"id":"a","stepType":"Agent","agentId":"testkit","capabilityId":"get-current-iso-datetime","inputMapping":{}},
                "b": {"id":"b","stepType":"Agent","agentId":"testkit","capabilityId":"get-current-iso-datetime","inputMapping":{}},
                "err_persist": {"id":"err_persist","stepType":"Agent","agentId":"testkit","capabilityId":"get-current-iso-datetime","inputMapping":{}},
                "finish_ok": {"id":"finish_ok","stepType":"Finish","inputMapping":{"out":{"value":"ok","valueType":"immediate"}}},
                "finish_err": {"id":"finish_err","stepType":"Finish","inputMapping":{"out":{"value":"err","valueType":"immediate"}}}
              }
            }"##,
        )
        .unwrap();

        let mut result = ValidationResult::default();
        validate_duplicate_target_edges(&graph, &mut result);
        assert!(result.warnings.iter().any(|w| matches!(w,
            ValidationWarning::DuplicateEdgeToTarget { from_step, to_step, .. }
            if from_step == "err_persist" && to_step == "finish_err")));
        let msg = result
            .warnings
            .iter()
            .find(|w| matches!(w, ValidationWarning::DuplicateEdgeToTarget { .. }))
            .unwrap()
            .to_string();
        assert!(msg.contains("[W040]"), "{msg}");
    }

    #[test]
    fn normal_and_on_error_to_distinct_targets_does_not_warn_w040() {
        // The canonical happy/error split — must NOT warn.
        let graph: ExecutionGraph = serde_json::from_str(
            r##"{
              "entryPoint": "a",
              "executionPlan": [
                {"fromStep":"a","toStep":"finish_ok"},
                {"fromStep":"a","label":"onError","toStep":"finish_err"}
              ],
              "steps": {
                "a": {"id":"a","stepType":"Agent","agentId":"testkit","capabilityId":"get-current-iso-datetime","inputMapping":{}},
                "finish_ok": {"id":"finish_ok","stepType":"Finish","inputMapping":{"out":{"value":"ok","valueType":"immediate"}}},
                "finish_err": {"id":"finish_err","stepType":"Finish","inputMapping":{"out":{"value":"err","valueType":"immediate"}}}
              }
            }"##,
        )
        .unwrap();

        let mut result = ValidationResult::default();
        validate_duplicate_target_edges(&graph, &mut result);
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    }
}

#[cfg(test)]
mod closure_validation_tests {
    use super::*;
    use runtara_dsl::agent_meta::AgentCatalog;

    fn graph(json: &str) -> ExecutionGraph {
        serde_json::from_str(json).expect("test graph parses")
    }

    fn fixture(name: &str) -> ExecutionGraph {
        let json = match name {
            "nested_child" => include_str!("../tests/fixtures/embed_workflow_nested_child.json"),
            "nested_grandchild" => {
                include_str!("../tests/fixtures/embed_workflow_nested_grandchild.json")
            }
            "nested_great_grandchild" => {
                include_str!("../tests/fixtures/embed_workflow_nested_great_grandchild.json")
            }
            other => panic!("unknown fixture {other}"),
        };
        graph(json)
    }

    fn child(workflow_id: &str, execution_graph: ExecutionGraph) -> ClosureChildGraph {
        ClosureChildGraph {
            workflow_id: workflow_id.to_string(),
            version: 1,
            execution_graph,
        }
    }

    /// Root: nested_child (valid). The great-grandchild is corrupted by
    /// dropping its inputSchema — its own `data.*` reference becomes E052
    /// and the grandchild's inputMapping toward it becomes E054. Both must
    /// be attributed to the graph they live in, two levels below the root.
    #[test]
    fn errors_deep_in_the_closure_are_caught_and_attributed() {
        let mut broken_great = fixture("nested_great_grandchild");
        broken_great.input_schema.clear();

        let report = validate_workflow_closure(
            "root-wf",
            &fixture("nested_child"),
            &AgentCatalog::new(),
            &[
                child("grandchild_workflow", fixture("nested_grandchild")),
                child("great_grandchild_workflow", broken_great),
            ],
        );

        assert!(report.root.is_ok(), "root errors: {:?}", report.root.errors);
        assert!(!report.is_ok());

        let grandchild = report
            .children
            .iter()
            .find(|c| c.workflow_id == "grandchild_workflow")
            .expect("grandchild report");
        assert!(
            grandchild.result.errors.iter().any(
                |e| matches!(e, ValidationError::ChildMissingInputSchema { child_workflow_id, .. }
                    if child_workflow_id == "great_grandchild_workflow")
            ),
            "grandchild errors: {:?}",
            grandchild.result.errors
        );

        let great = report
            .children
            .iter()
            .find(|c| c.workflow_id == "great_grandchild_workflow")
            .expect("great-grandchild report");
        assert!(
            !great.result.errors.is_empty(),
            "great-grandchild should fail its own validation"
        );
    }

    /// The grandchild references a great-grandchild that is absent from the
    /// closure — an E124 error attributed to the grandchild.
    #[test]
    fn missing_child_anywhere_in_the_closure_is_an_error() {
        let report = validate_workflow_closure(
            "root-wf",
            &fixture("nested_child"),
            &AgentCatalog::new(),
            &[child("grandchild_workflow", fixture("nested_grandchild"))],
        );

        let origins: Vec<_> = report
            .errors()
            .filter(|(_, e)| matches!(e, ValidationError::MissingChildWorkflow { .. }))
            .map(|(origin, e)| (origin.map(|(id, _)| id.to_string()), e.clone()))
            .collect();
        assert_eq!(origins.len(), 1, "errors: {:?}", origins);
        assert_eq!(origins[0].0.as_deref(), Some("grandchild_workflow"));
        assert!(matches!(
            &origins[0].1,
            ValidationError::MissingChildWorkflow { step_id, child_workflow_id }
                if step_id == "call_greatgrandchild"
                    && child_workflow_id == "great_grandchild_workflow"
        ));
    }

    /// wf-a (root) embeds wf-b; wf-b embeds wf-a. Must be a cycle on the
    /// root — and NOT a missing-child error, since the root is part of its
    /// own closure.
    #[test]
    fn cycle_through_the_root_is_reported_with_real_ids() {
        let embeds = |target: &str| {
            graph(&format!(
                r#"{{
                    "steps": {{
                        "call": {{
                            "stepType": "EmbedWorkflow", "id": "call",
                            "childWorkflowId": "{target}", "childVersion": "latest"
                        }},
                        "finish": {{ "stepType": "Finish", "id": "finish" }}
                    }},
                    "entryPoint": "call",
                    "executionPlan": [{{ "fromStep": "call", "toStep": "finish" }}]
                }}"#
            ))
        };

        let report = validate_workflow_closure(
            "wf-a",
            &embeds("wf-b"),
            &AgentCatalog::new(),
            &[child("wf-b", embeds("wf-a"))],
        );

        assert!(
            report.root.errors.iter().any(|e| matches!(
                e,
                ValidationError::CircularDependency { cycle_path }
                    if cycle_path.contains(&"wf-a".to_string())
                        && cycle_path.contains(&"wf-b".to_string())
            )),
            "root errors: {:?}",
            report.root.errors
        );
        assert!(
            !report
                .errors()
                .any(|(_, e)| matches!(e, ValidationError::MissingChildWorkflow { .. })),
            "root reference must not be reported missing"
        );
    }

    /// A child required-input mismatch one level down: the child embeds the
    /// grandchild without mapping its required input.
    #[test]
    fn child_to_grandchild_required_inputs_are_checked() {
        let child_graph = graph(
            r#"{
                "steps": {
                    "call_gc": {
                        "stepType": "EmbedWorkflow", "id": "call_gc",
                        "childWorkflowId": "gc", "childVersion": "latest"
                    },
                    "finish": { "stepType": "Finish", "id": "finish" }
                },
                "entryPoint": "call_gc",
                "executionPlan": [{ "fromStep": "call_gc", "toStep": "finish" }],
                "inputSchema": { "msg": { "type": "string", "required": true } }
            }"#,
        );
        let grandchild_graph = graph(
            r#"{
                "steps": { "finish": { "stepType": "Finish", "id": "finish",
                    "inputMapping": { "out": { "valueType": "reference", "value": "data.need" } } } },
                "entryPoint": "finish",
                "executionPlan": [],
                "inputSchema": { "need": { "type": "string", "required": true } }
            }"#,
        );
        let root = graph(
            r#"{
                "steps": {
                    "call_child": {
                        "stepType": "EmbedWorkflow", "id": "call_child",
                        "childWorkflowId": "mid", "childVersion": "latest",
                        "inputMapping": { "msg": { "valueType": "reference", "value": "data.msg" } }
                    },
                    "finish": { "stepType": "Finish", "id": "finish" }
                },
                "entryPoint": "call_child",
                "executionPlan": [{ "fromStep": "call_child", "toStep": "finish" }],
                "inputSchema": { "msg": { "type": "string", "required": true } }
            }"#,
        );

        let report = validate_workflow_closure(
            "root-wf",
            &root,
            &AgentCatalog::new(),
            &[child("mid", child_graph), child("gc", grandchild_graph)],
        );

        let mid = report
            .children
            .iter()
            .find(|c| c.workflow_id == "mid")
            .expect("mid report");
        assert!(
            mid.result.errors.iter().any(|e| matches!(
                e,
                ValidationError::MissingChildRequiredInputs { step_id, child_workflow_id, .. }
                    if step_id == "call_gc" && child_workflow_id == "gc"
            )),
            "mid errors: {:?}",
            mid.result.errors
        );
    }

    /// The same step id used by EmbedWorkflow steps at two different
    /// nesting levels can never compile (the emitter keys the flattened
    /// child list by embed step id) — must be rejected as E125.
    #[test]
    fn duplicate_embed_step_id_across_levels_is_rejected() {
        let embeds_as = |step_id: &str, target: &str| {
            graph(&format!(
                r#"{{
                    "steps": {{
                        "{step_id}": {{
                            "stepType": "EmbedWorkflow", "id": "{step_id}",
                            "childWorkflowId": "{target}", "childVersion": "latest"
                        }},
                        "finish": {{ "stepType": "Finish", "id": "finish" }}
                    }},
                    "entryPoint": "{step_id}",
                    "executionPlan": [{{ "fromStep": "{step_id}", "toStep": "finish" }}]
                }}"#
            ))
        };
        let leaf = graph(
            r#"{
                "steps": { "finish": { "stepType": "Finish", "id": "finish" } },
                "entryPoint": "finish",
                "executionPlan": []
            }"#,
        );

        // root: step "call" embeds mid; mid: step "call" embeds leaf.
        let report = validate_workflow_closure(
            "root-wf",
            &embeds_as("call", "mid"),
            &AgentCatalog::new(),
            &[
                ClosureChildGraph {
                    workflow_id: "mid".to_string(),
                    version: 1,
                    execution_graph: embeds_as("call", "leaf"),
                },
                ClosureChildGraph {
                    workflow_id: "leaf".to_string(),
                    version: 1,
                    execution_graph: leaf,
                },
            ],
        );

        assert!(
            report.root.errors.iter().any(|e| matches!(
                e,
                ValidationError::DuplicateEmbedStepId { step_id } if step_id == "call"
            )),
            "root errors: {:?}",
            report.root.errors
        );

        // Renaming one of the embed steps fixes it.
        let report = validate_workflow_closure(
            "root-wf",
            &embeds_as("call_mid", "mid"),
            &AgentCatalog::new(),
            &[
                ClosureChildGraph {
                    workflow_id: "mid".to_string(),
                    version: 1,
                    execution_graph: embeds_as("call_leaf", "leaf"),
                },
                ClosureChildGraph {
                    workflow_id: "leaf".to_string(),
                    version: 1,
                    execution_graph: graph(
                        r#"{
                            "steps": { "finish": { "stepType": "Finish", "id": "finish" } },
                            "entryPoint": "finish",
                            "executionPlan": []
                        }"#,
                    ),
                },
            ],
        );
        assert!(
            report.is_ok(),
            "errors: {:?}",
            report.errors().collect::<Vec<_>>()
        );
    }

    /// The same child referenced from two steps is validated once.
    #[test]
    fn duplicate_child_references_validate_once() {
        let report = validate_workflow_closure(
            "root-wf",
            &fixture("nested_grandchild"),
            &AgentCatalog::new(),
            &[
                child(
                    "great_grandchild_workflow",
                    fixture("nested_great_grandchild"),
                ),
                child(
                    "great_grandchild_workflow",
                    fixture("nested_great_grandchild"),
                ),
            ],
        );

        assert!(
            report.is_ok(),
            "errors: {:?}",
            report.errors().collect::<Vec<_>>()
        );
        assert_eq!(report.children.len(), 1);
    }
}

#[cfg(test)]
mod error_code_consistency_tests {
    use super::*;

    /// `ValidationError::code()` is the single source for machine-readable
    /// codes — the Display message must carry the same `[EXXX]` prefix.
    /// Covers every variant whose code historically diverged between the
    /// Display string and the API DTO, plus representative others.
    #[test]
    fn display_prefix_matches_code() {
        let samples: Vec<ValidationError> = vec![
            ValidationError::UndefinedDataReference {
                step_id: "s".into(),
                reference: "data.x".into(),
                field_name: "x".into(),
                available_fields: vec![],
            },
            ValidationError::MissingInputSchema {
                step_id: "s".into(),
                reference: "data.x".into(),
            },
            ValidationError::UndefinedVariableReference {
                step_id: "s".into(),
                reference: "variables.x".into(),
                variable_name: "x".into(),
                available_variables: vec![],
            },
            ValidationError::ChildMissingInputSchema {
                step_id: "s".into(),
                child_workflow_id: "c".into(),
            },
            ValidationError::MissingChildRequiredInputs {
                step_id: "s".into(),
                child_workflow_id: "c".into(),
                missing_fields: vec![],
                provided_fields: vec![],
            },
            ValidationError::MissingChildWorkflow {
                step_id: "s".into(),
                child_workflow_id: "c".into(),
            },
            ValidationError::DuplicateEmbedStepId {
                step_id: "s".into(),
            },
            ValidationError::CircularDependency {
                cycle_path: vec!["a".into(), "b".into()],
            },
            ValidationError::StepNotYetExecuted {
                step_id: "s".into(),
                referenced_step_id: "t".into(),
            },
            ValidationError::UnknownVariable {
                step_id: "s".into(),
                variable_name: "v".into(),
                available_variables: vec![],
            },
            ValidationError::DuplicateStepName {
                name: "n".into(),
                step_ids: vec!["a".into(), "b".into()],
            },
            ValidationError::DuplicateEdgePriority {
                from_step: "s".into(),
                label: None,
                priority: 1,
                duplicate_targets: vec![],
            },
            ValidationError::MultipleDefaultEdges {
                from_step: "s".into(),
                label: None,
                targets: vec![],
            },
            ValidationError::ParallelFanoutNoMerge {
                from_step: "s".into(),
                targets: vec![],
            },
            ValidationError::EmptyWorkflow,
            ValidationError::EntryPointNotFound {
                entry_point: "e".into(),
                available_steps: vec![],
            },
        ];

        for error in samples {
            let display = error.to_string();
            let expected_prefix = format!("[{}]", error.code());
            assert!(
                display.starts_with(&expected_prefix),
                "Display/code mismatch: code()={} but Display starts with {:?}",
                error.code(),
                &display[..display.len().min(20)]
            );
        }
    }
}

#[cfg(test)]
mod graph_path_tests {
    use super::*;
    use runtara_dsl::agent_meta::AgentCatalog;
    use serde_json::json;

    fn graph(value: serde_json::Value) -> ExecutionGraph {
        serde_json::from_value(value).expect("valid DSL")
    }

    /// A Split whose body holds `log` and an `iter_finish`, wired when
    /// `wired` is set.
    fn split(id: &str, wired: bool, extra_steps: serde_json::Value) -> serde_json::Value {
        let mut steps = json!({
            "log": { "id": "log", "stepType": "Log", "message": "x" },
            "iter_finish": { "id": "iter_finish", "stepType": "Finish" }
        });
        if let (Some(steps), Some(extra)) = (steps.as_object_mut(), extra_steps.as_object()) {
            steps.extend(extra.clone());
        }
        json!({
            "id": id,
            "stepType": "Split",
            "config": { "value": { "valueType": "reference", "value": "data.rows" } },
            "subgraph": {
                "entryPoint": "log",
                "steps": steps,
                "executionPlan": if wired {
                    json!([{ "fromStep": "log", "toStep": "iter_finish", "label": "next" }])
                } else {
                    json!([])
                }
            }
        })
    }

    fn root(steps: serde_json::Value, plan: serde_json::Value) -> serde_json::Value {
        json!({
            "name": "paths",
            "entryPoint": "a",
            "inputSchema": { "rows": { "type": "array" } },
            "steps": steps,
            "executionPlan": plan
        })
    }

    fn error_paths(result: &ValidationResult, code: &str) -> Vec<Vec<String>> {
        result
            .errors
            .iter()
            .enumerate()
            .filter(|(_, error)| error.code() == code)
            .map(|(index, _)| result.error_graph_path(index).to_vec())
            .collect()
    }

    #[test]
    fn findings_carry_the_body_they_were_found_in() {
        // Both Splits hold an `iter_finish`; only Split b's is unwired.
        let workflow = graph(root(
            json!({
                "a": split("a", true, json!({})),
                "b": split("b", false, json!({})),
                "finish": { "id": "finish", "stepType": "Finish" }
            }),
            json!([
                { "fromStep": "a", "toStep": "b", "label": "next" },
                { "fromStep": "b", "toStep": "finish", "label": "next" }
            ]),
        ));

        let result = validate_workflow(&workflow, &AgentCatalog::new());

        assert_eq!(error_paths(&result, "E003"), vec![vec!["b".to_string()]]);
    }

    #[test]
    fn nested_bodies_report_the_full_path_and_root_findings_none() {
        // Split a holds While w, whose body's `iter_finish` is unwired; the
        // root's own Finish is unreachable too.
        let mut a = split(
            "a",
            true,
            json!({
                "w": {
                    "id": "w",
                    "stepType": "While",
                    "condition": {
                        "type": "operation",
                        "op": "LT",
                        "arguments": [
                            { "valueType": "immediate", "value": 1 },
                            { "valueType": "immediate", "value": 2 }
                        ]
                    },
                    "config": { "maxIterations": 2 },
                    "subgraph": {
                        "entryPoint": "inner_log",
                        "steps": {
                            "inner_log": { "id": "inner_log", "stepType": "Log", "message": "x" },
                            "iter_finish": { "id": "iter_finish", "stepType": "Finish" }
                        },
                        "executionPlan": []
                    }
                }
            }),
        );
        a["subgraph"]["executionPlan"] = json!([
            { "fromStep": "log", "toStep": "w", "label": "next" },
            { "fromStep": "w", "toStep": "iter_finish", "label": "next" }
        ]);
        let workflow = graph(root(
            json!({
                "a": a,
                "finish": { "id": "finish", "stepType": "Finish" }
            }),
            json!([]),
        ));

        let result = validate_workflow(&workflow, &AgentCatalog::new());

        let mut paths = error_paths(&result, "E003");
        paths.sort();
        assert_eq!(
            paths,
            vec![vec![], vec!["a".to_string(), "w".to_string()]],
            "{:?}",
            result.errors
        );
    }

    #[test]
    fn walker_phases_report_the_body_too() {
        // A SetState in Split b's body without a stateSchema (E134).
        let workflow = graph(root(
            json!({
                "a": split("a", true, json!({})),
                "b": split("b", true, json!({
                    "save": {
                        "id": "save",
                        "stepType": "SetState",
                        "values": { "x": { "valueType": "immediate", "value": 1 } }
                    }
                })),
            }),
            json!([{ "fromStep": "a", "toStep": "b", "label": "next" }]),
        ));

        let result = validate_workflow(&workflow, &AgentCatalog::new());

        assert_eq!(error_paths(&result, "E134"), vec![vec!["b".to_string()]]);
    }

    #[test]
    fn duplicate_names_are_reported_on_each_step_in_its_body() {
        // The v28 shape: both Splits' `iter_finish` are named the same.
        let mut a = split("a", true, json!({}));
        let mut b = split("b", true, json!({}));
        a["subgraph"]["steps"]["iter_finish"]["name"] = json!("Notification complete");
        b["subgraph"]["steps"]["iter_finish"]["name"] = json!("Notification complete");
        let workflow = graph(root(
            json!({ "a": a, "b": b }),
            json!([{ "fromStep": "a", "toStep": "b", "label": "next" }]),
        ));

        let result = validate_workflow(&workflow, &AgentCatalog::new());

        let mut paths = error_paths(&result, "E060");
        paths.sort();
        assert_eq!(paths, vec![vec!["a".to_string()], vec!["b".to_string()]]);
        for error in result.errors.iter().filter(|error| error.code() == "E060") {
            match error {
                ValidationError::DuplicateStepName { step_ids, .. } => {
                    assert_eq!(step_ids, &["iter_finish", "iter_finish"]);
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn merge_keeps_paths_relative_to_the_merging_graph() {
        let mut inner = ValidationResult::default();
        inner.in_subgraph("w", |result| {
            result.errors.push(ValidationError::EmptyWorkflow);
        });
        inner.errors.push(ValidationError::EmptyWorkflow);

        let mut outer = ValidationResult::default();
        outer.in_subgraph("a", |result| result.merge(inner));
        outer.errors.push(ValidationError::EmptyWorkflow);

        assert_eq!(outer.error_graph_path(0), ["a", "w"]);
        assert_eq!(outer.error_graph_path(1), ["a"]);
        assert!(outer.error_graph_path(2).is_empty());
    }
}

#[cfg(test)]
mod reserved_name_tests {
    use super::*;
    use runtara_dsl::agent_meta::AgentCatalog;
    use serde_json::json;

    fn codes(workflow: serde_json::Value) -> Vec<String> {
        let graph: ExecutionGraph = serde_json::from_value(workflow).expect("graph parses");
        validate_workflow(&graph, &AgentCatalog::new())
            .errors
            .iter()
            .map(|error| error.to_string())
            .filter(|message| message.starts_with("[E136]") || message.starts_with("[E137]"))
            .collect()
    }

    #[test]
    fn step_ids_used_for_the_error_context_are_reserved() {
        let found = codes(json!({
            "entryPoint": "error",
            "steps": {
                "error": {"id": "error", "stepType": "Finish"},
                "split": {
                    "id": "split", "stepType": "Split",
                    "config": {"value": {"valueType": "immediate", "value": [1]}},
                    "subgraph": {"entryPoint": "__error", "steps": {
                        "__error": {"id": "__error", "stepType": "Finish"}
                    }}
                }
            }
        }));
        assert!(
            found
                .iter()
                .any(|m| m.starts_with("[E136] Step id 'error'")),
            "{found:?}"
        );
        assert!(
            found
                .iter()
                .any(|m| m.starts_with("[E136] Step id '__error'")),
            "{found:?}"
        );
    }

    #[test]
    fn nested_bodies_see_the_parent_variables() {
        let body = |step: &str, value: &str| {
            json!({"entryPoint": step, "steps": {step: {
                "id": step, "stepType": "Finish",
                "inputMapping": {
                    "v": {"valueType": "reference", "value": value},
                    "t": {"valueType": "template", "value": format!("{{{{ {value} }}}}")}
                }
            }}})
        };
        let graph: ExecutionGraph = serde_json::from_value(json!({
            "entryPoint": "split",
            "variables": {"color": {"type": "string", "value": "red"}},
            "executionPlan": [
                {"fromStep": "split", "toStep": "loop"},
                {"fromStep": "loop", "toStep": "wait"},
                {"fromStep": "wait", "toStep": "done"}
            ],
            "steps": {
                "split": {"id": "split", "stepType": "Split",
                          "config": {"value": {"valueType": "immediate", "value": [1]}},
                          "subgraph": body("in_split", "variables.color")},
                "loop": {"id": "loop", "stepType": "While",
                         "condition": {"type": "value", "valueType": "immediate", "value": false},
                         "subgraph": body("in_loop", "variables.color")},
                "wait": {"id": "wait", "stepType": "WaitForSignal",
                         "onWait": body("in_wait", "variables.color")},
                "done": {"id": "done", "stepType": "Finish"}
            }
        }))
        .expect("graph parses");
        let errors: Vec<String> = validate_workflow(&graph, &AgentCatalog::new())
            .errors
            .iter()
            .map(|error| error.to_string())
            .collect();
        assert!(errors.is_empty(), "{errors:?}");

        // A name the parent doesn't have is still rejected.
        let mut unknown = graph.clone();
        unknown.variables.clear();
        let errors: Vec<String> = validate_workflow(&unknown, &AgentCatalog::new())
            .errors
            .iter()
            .map(|error| error.to_string())
            .filter(|message| message.contains("'color'"))
            .collect();
        assert!(errors.len() >= 3, "{errors:?}");
    }

    #[test]
    fn workflow_wide_settings_on_nested_graphs_warn() {
        let graph: ExecutionGraph = serde_json::from_value(json!({
            "entryPoint": "split",
            "rateLimitBudgetMs": 5000,
            "steps": {"split": {
                "id": "split", "stepType": "Split",
                "config": {"value": {"valueType": "immediate", "value": [1]}},
                "subgraph": {
                    "entryPoint": "f",
                    "rateLimitBudgetMs": 1500,
                    "executionTimeoutSeconds": 10,
                    "labelConcurrency": "queue",
                    "labelRequired": true,
                    "keepLatestPerLabel": true,
                    "carryStateForward": true,
                    "steps": {"f": {"id": "f", "stepType": "Finish"}}
                }
            }}
        }))
        .expect("graph parses");
        let warnings: Vec<String> = validate_workflow(&graph, &AgentCatalog::new())
            .warnings
            .iter()
            .map(|warning| warning.to_string())
            .filter(|message| message.starts_with("[W084]"))
            .collect();
        assert_eq!(warnings.len(), 6, "{warnings:?}");
        assert!(warnings[0].contains("Split 'split' subgraph sets rateLimitBudgetMs"));
        assert!(warnings[1].contains("executionTimeoutSeconds"));
        assert!(warnings[2].contains("labelConcurrency"));
        assert!(warnings[3].contains("labelRequired"));
        assert!(warnings[4].contains("keepLatestPerLabel"));
        assert!(warnings[5].contains("carryStateForward"));
    }

    #[test]
    fn runtime_owned_variable_names_are_rejected_wherever_authored() {
        let found = codes(json!({
            "entryPoint": "split",
            "variables": {
                "_instance_id": {"type": "string", "value": "forged"},
                "_cache_key_prefix": {"type": "string", "value": "legacy"},
                "color": {"type": "string", "value": "red"}
            },
            "steps": {
                "split": {
                    "id": "split", "stepType": "Split",
                    "config": {
                        "value": {"valueType": "immediate", "value": [1]},
                        "variables": {"_tenant_id": {"valueType": "immediate", "value": "t"}}
                    },
                    "subgraph": {"entryPoint": "f", "steps": {"f": {"id": "f", "stepType": "Finish"}}}
                }
            }
        }));
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(
            found
                .iter()
                .any(|m| m.contains("'_instance_id' in workflow variables"))
        );
        assert!(
            found
                .iter()
                .any(|m| m.contains("'_tenant_id' in Split 'split' config.variables"))
        );
    }
}

#[cfg(test)]
mod edge_shape_tests {
    use super::*;
    use serde_json::{Value, json};

    fn echo(id: &str) -> Value {
        json!({"stepType": "Agent", "id": id, "agentId": "testkit", "capabilityId": "return-input",
               "inputMapping": {"value": {"valueType": "immediate", "value": 1}}})
    }

    fn fin(id: &str) -> Value {
        json!({"stepType": "Finish", "id": id})
    }

    fn cond() -> Value {
        json!({"type": "operation", "op": "EQ", "arguments": [
            {"valueType": "immediate", "value": 1}, {"valueType": "immediate", "value": 1}]})
    }

    fn closure_codes(graph: Value) -> Vec<String> {
        let graph: ExecutionGraph = serde_json::from_value(graph).expect("graph parses");
        validate_workflow_closure("root", &graph, &super::tests::test_catalog(), &[])
            .errors()
            .map(|(_, error)| error.code().to_string())
            .collect()
    }

    /// A child's Finish that maps only `outputs` returns that value unwrapped
    /// (C3), so a schema declaring the lone `outputs` field does not describe
    /// the caller's fields and is not checked against them.
    #[test]
    fn a_lone_outputs_schema_field_is_not_checked_against_callers() {
        let codes = |child_schema: Value, reference: &str| -> Vec<String> {
            let child: ExecutionGraph = serde_json::from_value(json!({"entryPoint": "f",
                "outputSchema": child_schema,
                "steps": {"f": {"stepType": "Finish", "id": "f", "inputMapping": {"outputs": {
                    "valueType": "composite", "value": {"a": {"valueType": "immediate", "value": 1}}}}}}}))
            .unwrap();
            let parent: ExecutionGraph = serde_json::from_value(json!({"entryPoint": "e", "steps": {
                "e": {"stepType": "EmbedWorkflow", "id": "e", "childWorkflowId": "kid", "childVersion": 1},
                "f": {"stepType": "Finish", "id": "f", "inputMapping": {
                    "x": {"valueType": "reference", "value": reference}}}},
                "executionPlan": [{"fromStep": "e", "toStep": "f"}]}))
            .unwrap();
            let child = ClosureChildGraph {
                workflow_id: "kid".into(),
                version: 1,
                execution_graph: child,
            };
            validate_workflow_closure("root", &parent, &super::tests::test_catalog(), &[child])
                .errors()
                .map(|(_, error)| error.code().to_string())
                .collect()
        };
        assert!(codes(json!({"outputs": {"type": "object"}}), "steps.e.outputs.a").is_empty());
        // A schema of the real fields is still checked.
        assert_eq!(
            codes(json!({"a": {"type": "integer"}}), "steps.e.outputs.b"),
            ["E058"]
        );
        assert!(codes(json!({"a": {"type": "integer"}}), "steps.e.outputs.a").is_empty());
    }

    /// A routing Switch case without a route takes the default edge (C6).
    #[test]
    fn routing_switch_cases_without_a_route_warn() {
        let switch = |cases: Value| {
            json!({"entryPoint": "sw", "steps": {
                "sw": {"stepType": "Switch", "id": "sw", "config": {
                    "value": {"valueType": "immediate", "value": "y"}, "cases": cases, "default": "D"}},
                "fx": fin("fx"), "fd": fin("fd")},
                "executionPlan": [{"fromStep": "sw", "toStep": "fx", "label": "rx"},
                                  {"fromStep": "sw", "toStep": "fd", "label": "default"}]})
        };
        let warnings = |graph: Value| -> Vec<String> {
            let graph: ExecutionGraph = serde_json::from_value(graph).unwrap();
            let result = validate_workflow(&graph, &super::tests::test_catalog());
            assert!(result.errors.is_empty(), "{:?}", result.errors);
            result
                .warnings
                .iter()
                .filter(|warning| warning.code() == "W092")
                .map(ToString::to_string)
                .collect()
        };
        let routed = json!({"matchType": "EQ", "match": "x", "output": "X", "route": "rx"});
        let found = warnings(switch(json!([routed,
            {"matchType": "EQ", "match": "y", "output": "Y"},
            {"matchType": "EQ", "match": "z", "output": "Z"}])));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("case(s) 1, 2 without a route"),
            "{}",
            found[0]
        );
        // An explicit default route, or a value switch, is fine.
        assert!(
            warnings(switch(json!([routed,
            {"matchType": "EQ", "match": "y", "output": "Y", "route": "default"}])))
            .is_empty()
        );
    }

    /// A value condition can carry a reference's type hint (C1), and a nested
    /// operation needs no `"type": "operation"` tag (C2).
    #[test]
    fn hinted_value_conditions_and_untagged_operations_validate() {
        let hinted = json!({"valueType": "reference", "value": "data.count", "type": "integer"});
        let graph = json!({"entryPoint": "c",
            "inputSchema": {"count": {"type": "string"}},
            "steps": {
                "c": {"stepType": "Conditional", "id": "c", "condition": hinted},
                "w": {"stepType": "While", "id": "w", "condition": {"op": "AND", "arguments": [
                    {"op": "LT", "arguments": [
                        {"valueType": "reference", "value": "data.count", "type": "integer"},
                        {"valueType": "immediate", "value": 3}]},
                    hinted]},
                    "config": {"maxIterations": 3},
                    "subgraph": {"entryPoint": "inner", "steps": {"inner": fin("inner")}}},
                "f": fin("f")},
            "executionPlan": [
                {"fromStep": "c", "toStep": "w", "label": "true"},
                {"fromStep": "c", "toStep": "f", "label": "false"},
                {"fromStep": "w", "toStep": "f"}]});
        assert_eq!(closure_codes(graph), Vec::<String>::new());
    }

    /// The shapes the DSL audit found saving cleanly and failing only at
    /// compile (B3, B4, B6) each get one targeted error, not the gate's cascade.
    #[test]
    fn shapes_the_compiler_cannot_build_get_targeted_errors() {
        let cases = [
            (
                "E141",
                json!({"entryPoint": "sw", "steps": {
                "sw": {"stepType": "Switch", "id": "sw", "config": {
                    "value": {"valueType": "immediate", "value": "x"},
                    "cases": [{"matchType": "EQ", "match": "x", "output": "X", "route": "rx"}]}},
                "frx": fin("frx")},
                "executionPlan": [{"fromStep": "sw", "toStep": "frx", "label": "rx"}]}),
            ),
            (
                "E140",
                json!({"entryPoint": "c", "steps": {
                "c": {"stepType": "Conditional", "id": "c", "condition": cond()}, "t": fin("t")},
                "executionPlan": [{"fromStep": "c", "toStep": "t", "label": "true"}]}),
            ),
            (
                "E139",
                json!({"entryPoint": "a", "steps": {"a": echo("a"), "b": fin("b"), "c": fin("c")},
                "executionPlan": [
                    {"fromStep": "a", "toStep": "b", "condition": cond(), "priority": 2},
                    {"fromStep": "a", "toStep": "c", "condition": cond(), "priority": 1}]}),
            ),
            (
                "E142",
                json!({"entryPoint": "flt", "steps": {
                "flt": {"stepType": "Filter", "id": "flt", "config": {
                    "value": {"valueType": "immediate", "value": [1]}, "condition": cond()}},
                "ok": fin("ok"), "h": fin("h")},
                "executionPlan": [{"fromStep": "flt", "toStep": "ok"},
                                  {"fromStep": "flt", "toStep": "h", "label": "onError"}]}),
            ),
            (
                "E143",
                json!({"entryPoint": "a", "steps": {"a": echo("a"), "b": fin("b"), "c": fin("c")},
                "executionPlan": [{"fromStep": "a", "toStep": "b"},
                                  {"fromStep": "a", "toStep": "c", "label": "bogusLabel"}]}),
            ),
            (
                "E144",
                json!({"entryPoint": "a", "steps": {
                "a": echo("a"), "b": echo("b"), "c": echo("c"), "j": echo("j"),
                "fj": fin("fj"), "fc": fin("fc")},
                "executionPlan": [
                    {"fromStep": "a", "toStep": "b"}, {"fromStep": "a", "toStep": "c"},
                    {"fromStep": "b", "toStep": "j"}, {"fromStep": "c", "toStep": "j"},
                    {"fromStep": "c", "toStep": "fc", "condition": cond(), "priority": 1},
                    {"fromStep": "j", "toStep": "fj"}]}),
            ),
            // B6: "" is read as no label, so this is two default edges.
            (
                "E071",
                json!({"entryPoint": "a", "steps": {
                "a": echo("a"), "b": fin("b"), "c": fin("c"), "d": fin("d")},
                "executionPlan": [
                    {"fromStep": "a", "toStep": "b", "condition": cond(), "priority": 1},
                    {"fromStep": "a", "toStep": "c"},
                    {"fromStep": "a", "toStep": "d", "label": ""}]}),
            ),
        ];
        for (expected, graph) in cases {
            assert_eq!(
                closure_codes(graph),
                vec![expected.to_string()],
                "{expected}"
            );
        }
    }

    /// A Delay needs durability, as the compiler requires; the deliberate
    /// rejection fixtures fail at save with E145, not the backstop.
    #[test]
    fn non_durable_delays_are_rejected_at_save() {
        let delay = |durable: Option<bool>| {
            let mut step = json!({"stepType": "Delay", "id": "d",
                                  "durationMs": {"valueType": "immediate", "value": 10}});
            if let Some(durable) = durable {
                step["durable"] = json!(durable);
            }
            step
        };
        let flow = |delay: Value, durable: Option<bool>| {
            let mut graph = json!({"entryPoint": "d", "steps": {"d": delay, "done": fin("done")},
                                   "executionPlan": [{"fromStep": "d", "toStep": "done"}]});
            if let Some(durable) = durable {
                graph["durable"] = json!(durable);
            }
            graph
        };
        assert_eq!(closure_codes(flow(delay(Some(false)), None)), vec!["E145"]);
        assert_eq!(closure_codes(flow(delay(None), Some(false))), vec!["E145"]);
        assert!(closure_codes(flow(delay(None), None)).is_empty());
        // A durable step in a non-durable workflow is still non-durable.
        assert_eq!(
            closure_codes(flow(delay(Some(true)), Some(false))),
            vec!["E145"]
        );
        for fixture in [
            include_str!("../tests/fixtures/split_timeout.json"),
            include_str!("../tests/fixtures/while_timeout.json"),
        ] {
            let graph: Value = serde_json::from_str(fixture).unwrap();
            assert_eq!(closure_codes(graph), vec!["E145"]);
        }
    }

    /// Values the runtime always rejects fail at save: a Split or Switch
    /// without config, and a literal duration or timeout that is not a number.
    #[test]
    fn missing_configs_and_bad_literal_durations_are_rejected_at_save() {
        assert_eq!(
            closure_codes(json!({"entryPoint": "s", "steps": {
                "s": {"stepType": "Split", "id": "s",
                      "subgraph": {"entryPoint": "f", "steps": {"f": fin("f")}}},
                "done": fin("done")},
                "executionPlan": [{"fromStep": "s", "toStep": "done"}]})),
            vec!["E146"]
        );
        let delay = |value: Value| {
            json!({"entryPoint": "d", "steps": {
                "d": {"stepType": "Delay", "id": "d",
                      "durationMs": {"valueType": "immediate", "value": value}},
                "done": fin("done")},
                "executionPlan": [{"fromStep": "d", "toStep": "done"}]})
        };
        assert_eq!(closure_codes(delay(json!("5s"))), vec!["E147"]);
        assert_eq!(closure_codes(delay(json!(-1))), vec!["E147"]);
        assert!(closure_codes(delay(json!(5000))).is_empty());
        let referenced = json!({"entryPoint": "d", "variables": {"ms": {"type": "number", "value": 10}},
            "steps": {
                "d": {"stepType": "Delay", "id": "d",
                      "durationMs": {"valueType": "reference", "value": "variables.ms"}},
                "done": fin("done")},
            "executionPlan": [{"fromStep": "d", "toStep": "done"}]});
        assert!(closure_codes(referenced).is_empty());
    }

    /// `sequential: true` with a parallelism window warns W087 (not W073), and
    /// `pollIntervalMs` warns W088.
    #[test]
    fn sequential_and_poll_interval_warnings() {
        let warning_codes = |graph: Value| {
            let graph: ExecutionGraph = serde_json::from_value(graph).unwrap();
            validate_workflow(&graph, &super::tests::test_catalog())
                .warnings
                .iter()
                .map(|warning| warning.code().to_string())
                .collect::<Vec<_>>()
        };
        let split = |config: Value| {
            json!({"entryPoint": "s", "steps": {
                "s": {"stepType": "Split", "id": "s", "config": config,
                      "subgraph": {"entryPoint": "f", "steps": {"f": fin("f")}}},
                "done": fin("done")},
                "executionPlan": [{"fromStep": "s", "toStep": "done"}]})
        };
        let items = json!({"valueType": "immediate", "value": [1, 2]});
        let both = warning_codes(split(
            json!({"value": items, "sequential": true, "parallelism": 4}),
        ));
        assert!(
            both.contains(&"W087".to_string()) && !both.contains(&"W073".to_string()),
            "{both:?}"
        );
        let window = warning_codes(split(json!({"value": items, "parallelism": 4})));
        assert!(window.contains(&"W073".to_string()), "{window:?}");
        let wait = warning_codes(json!({"entryPoint": "w", "steps": {
            "w": {"stepType": "WaitForSignal", "id": "w", "pollIntervalMs": 500}, "done": fin("done")},
            "executionPlan": [{"fromStep": "w", "toStep": "done"}]}));
        assert!(wait.contains(&"W088".to_string()), "{wait:?}");
    }

    /// `timeout: 0` warns with what it means for the step type.
    #[test]
    fn zero_timeouts_warn_with_their_meaning() {
        let warnings = |graph: Value| {
            let graph: ExecutionGraph = serde_json::from_value(graph).unwrap();
            validate_workflow(&graph, &super::tests::test_catalog())
                .warnings
                .iter()
                .filter(|warning| warning.code() == "W091")
                .map(|warning| warning.to_string())
                .collect::<Vec<_>>()
        };
        let mut agent = echo("a");
        agent["timeout"] = json!(0);
        let agent_warnings = warnings(
            json!({"entryPoint": "a", "steps": {"a": agent, "done": fin("done")},
            "executionPlan": [{"fromStep": "a", "toStep": "done"}]}),
        );
        assert!(agent_warnings.len() == 1 && agent_warnings[0].contains("fails before it runs"));
        let split_warnings = warnings(json!({"entryPoint": "s", "steps": {
            "s": {"stepType": "Split", "id": "s", "config": {
                "value": {"valueType": "immediate", "value": [1]}, "timeout": 0},
                "subgraph": {"entryPoint": "f", "steps": {"f": fin("f")}}},
            "done": fin("done")},
            "executionPlan": [{"fromStep": "s", "toStep": "done"}]}));
        assert!(split_warnings.len() == 1 && split_warnings[0].contains("no timeout here"));
    }

    /// A reference inside an immediate resolves in Agent inputs and is literal
    /// elsewhere; the literal case warns.
    #[test]
    fn immediate_references_outside_agent_inputs_warn() {
        let warning_codes = |graph: Value| {
            let graph: ExecutionGraph = serde_json::from_value(graph).unwrap();
            validate_workflow(&graph, &super::tests::test_catalog())
                .warnings
                .iter()
                .map(|warning| warning.code().to_string())
                .collect::<Vec<_>>()
        };
        let nested = json!({"valueType": "immediate",
                            "value": {"inner": {"valueType": "reference", "value": "data.x"}}});
        let finish = json!({"entryPoint": "done", "steps": {"done": {"stepType": "Finish", "id": "done",
            "inputMapping": {"out": nested}}}});
        assert!(warning_codes(finish).contains(&"W090".to_string()));
        let agent = json!({"entryPoint": "a", "steps": {
            "a": {"stepType": "Agent", "id": "a", "agentId": "testkit", "capabilityId": "return-input",
                  "inputMapping": {"value": nested}},
            "done": fin("done")},
            "executionPlan": [{"fromStep": "a", "toStep": "done"}]});
        assert!(!warning_codes(agent).contains(&"W090".to_string()));
    }

    /// A variable's value must match its declared type, and a field condition
    /// needs a test.
    #[test]
    fn variable_types_and_field_conditions_are_checked() {
        let with_variable = |var_type: &str, value: Value| {
            json!({"entryPoint": "done", "steps": {"done": fin("done")},
                   "variables": {"v": {"type": var_type, "value": value}}})
        };
        assert_eq!(
            closure_codes(with_variable("integer", json!("hello"))),
            vec!["E150"]
        );
        assert_eq!(
            closure_codes(with_variable("boolean", json!(1))),
            vec!["E150"]
        );
        // `connection` joins the variable types, as in schema fields: an id.
        assert_eq!(
            closure_codes(with_variable("connection", json!(7))),
            vec!["E150"]
        );
        for (var_type, value) in [
            ("connection", json!("4f6c0d0e-conn")),
            ("integer", json!(3)),
            ("number", json!(2.5)),
            ("string", json!("x")),
            ("object", json!({})),
            ("array", json!([])),
            ("string", json!(null)),
        ] {
            assert!(
                closure_codes(with_variable(var_type, value)).is_empty(),
                "{var_type}"
            );
        }
        let with_condition = |condition: Value| {
            json!({"entryPoint": "done", "steps": {"done": fin("done")}, "inputSchema": {
                "kind": {"type": "string"},
                "note": {"type": "string", "visibleWhen": condition}}})
        };
        assert_eq!(
            closure_codes(with_condition(json!({"field": "kind"}))),
            vec!["E151"]
        );
        assert!(closure_codes(with_condition(json!({"field": "kind", "equals": "a"}))).is_empty());
        let graph: ExecutionGraph = serde_json::from_value(with_condition(
            json!({"field": "kind", "equals": "a", "notEquals": "a"}),
        ))
        .unwrap();
        let warnings: Vec<String> = validate_workflow(&graph, &super::tests::test_catalog())
            .warnings
            .iter()
            .map(|warning| warning.code().to_string())
            .collect();
        assert!(warnings.contains(&"W089".to_string()), "{warnings:?}");
    }

    /// Handlers of handlers nest up to the compiler's limit; deeper nesting
    /// and a chain that loops back are rejected at save.
    #[test]
    fn on_error_nesting_is_bounded_and_acyclic() {
        let chain = |levels: usize| {
            let mut steps = serde_json::Map::new();
            let mut plan = Vec::new();
            for level in 0..=levels {
                let id = format!("s{level}");
                steps.insert(id.clone(), echo(&id));
                steps.insert(format!("ok{level}"), fin(&format!("ok{level}")));
                plan.push(json!({"fromStep": id, "toStep": format!("ok{level}")}));
                if level < levels {
                    plan.push(json!({"fromStep": id, "toStep": format!("s{}", level + 1),
                                     "label": "onError"}));
                }
            }
            json!({"entryPoint": "s0", "steps": steps, "executionPlan": plan})
        };
        assert!(!closure_codes(chain(MAX_NESTED_ON_ERROR_DEPTH)).contains(&"E149".to_string()));
        assert_eq!(
            closure_codes(chain(MAX_NESTED_ON_ERROR_DEPTH + 1)),
            vec!["E149".to_string()]
        );
        let looped = json!({"entryPoint": "a", "steps": {"a": echo("a"), "b": echo("b"), "ok": fin("ok")},
            "executionPlan": [
                {"fromStep": "a", "toStep": "ok"},
                {"fromStep": "a", "toStep": "b", "label": "onError"},
                {"fromStep": "b", "toStep": "ok"},
                {"fromStep": "b", "toStep": "a", "label": "onError"}]});
        assert!(closure_codes(looped).contains(&"E149".to_string()));
    }

    /// A conditioned edge from a fan-out branch into the merge point is not a
    /// conditioned exit.
    #[test]
    fn a_conditioned_edge_into_the_merge_point_is_not_a_branch_exit() {
        let codes = closure_codes(json!({"entryPoint": "a", "steps": {
            "a": echo("a"), "b": echo("b"), "c": echo("c"), "j": echo("j"), "fj": fin("fj")},
            "executionPlan": [
                {"fromStep": "a", "toStep": "b"}, {"fromStep": "a", "toStep": "c"},
                {"fromStep": "b", "toStep": "j"},
                {"fromStep": "c", "toStep": "j", "condition": cond(), "priority": 1},
                {"fromStep": "c", "toStep": "j"},
                {"fromStep": "j", "toStep": "fj"}]}));
        assert!(!codes.contains(&"E144".to_string()), "{codes:?}");
    }

    /// Two conditioned onError edges on an AiAgent are a valid shape, not a
    /// duplicate tool label (the false E110 in B6).
    #[test]
    fn conditioned_on_error_edges_on_an_ai_agent_are_valid() {
        let codes = closure_codes(json!({"entryPoint": "ai", "steps": {
            "ai": {"stepType": "AiAgent", "id": "ai", "connectionId": "conn", "config": {
                "systemPrompt": {"valueType": "immediate", "value": "s"},
                "userPrompt": {"valueType": "immediate", "value": "u"}}},
            "ok": fin("ok"), "h1": fin("h1"), "h2": fin("h2")},
            "executionPlan": [
                {"fromStep": "ai", "toStep": "ok"},
                {"fromStep": "ai", "toStep": "h1", "label": "onError", "condition": cond(), "priority": 2},
                {"fromStep": "ai", "toStep": "h2", "label": "onError", "condition": cond(), "priority": 1}]}));
        assert!(codes.is_empty(), "{codes:?}");
    }

    /// The backstop reports the compiler's own reason for a shape no targeted
    /// rule names, and stays quiet once another error explains the graph.
    #[test]
    fn the_support_gate_backstop_reports_only_otherwise_valid_graphs() {
        let graph: ExecutionGraph = serde_json::from_value(json!({"entryPoint": "c", "steps": {
            "c": {"stepType": "Conditional", "id": "c", "condition": cond()}, "t": fin("t")},
            "executionPlan": [{"fromStep": "c", "toStep": "t", "label": "true"}]}))
        .unwrap();
        let mut clean = ValidationResult::default();
        report_unsupported_graph_shapes(&graph, &[], &mut clean);
        assert!(!clean.errors.is_empty());
        assert!(clean.errors.iter().all(|error| error.code() == "E138"));
        assert!(
            clean.errors[0]
                .to_string()
                .contains("compiler cannot build")
        );

        let mut explained = ValidationResult::default();
        explained
            .errors
            .push(ValidationError::ConditionalMissingBranch {
                step_id: "c".into(),
                branch: "false".into(),
            });
        report_unsupported_graph_shapes(&graph, &[], &mut explained);
        assert_eq!(explained.errors.len(), 1);
    }
}

#[cfg(test)]
mod step_ids_per_position_tests {
    use super::*;
    use serde_json::{Value, json};

    fn agent(id: &str) -> Value {
        json!({"stepType": "Agent", "id": id, "agentId": "testkit", "capabilityId": "random-double",
               "inputMapping": {}})
    }

    fn fin(id: &str) -> Value {
        json!({"stepType": "Finish", "id": id})
    }

    /// A graph running `steps` in order.
    fn graph(steps: Vec<Value>) -> Value {
        let ids: Vec<String> = steps
            .iter()
            .map(|step| step["id"].as_str().unwrap().to_string())
            .collect();
        let plan: Vec<Value> = ids
            .windows(2)
            .map(|pair| json!({"fromStep": pair[0], "toStep": pair[1]}))
            .collect();
        let steps: serde_json::Map<String, Value> = ids.iter().cloned().zip(steps).collect();
        json!({"entryPoint": ids[0], "steps": steps, "executionPlan": plan})
    }

    fn wait(id: &str, on_wait: Vec<Value>) -> Value {
        json!({"stepType": "WaitForSignal", "id": id, "onWait": graph(on_wait)})
    }

    fn split(id: &str, body: Vec<Value>) -> Value {
        json!({"stepType": "Split", "id": id,
               "config": {"value": {"valueType": "immediate", "value": [1, 2]}},
               "subgraph": graph(body)})
    }

    fn repeat(id: &str, body: Vec<Value>) -> Value {
        json!({"stepType": "While", "id": id,
               "condition": {"type": "operation", "op": "LT",
                             "arguments": [{"valueType": "reference", "value": "loop.index"},
                                           {"valueType": "immediate", "value": 2}]},
               "config": {"maxIterations": 2},
               "subgraph": graph(body)})
    }

    fn embed(id: &str) -> Value {
        json!({"stepType": "EmbedWorkflow", "id": id, "childWorkflowId": "child",
               "childVersion": 1, "inputMapping": {}})
    }

    /// Each E152 as (step id, places, graph path).
    fn reused(root: Vec<Value>) -> Vec<(String, Vec<String>, Vec<String>)> {
        let graph: ExecutionGraph = serde_json::from_value(graph(root)).expect("graph parses");
        let result = validate_workflow(&graph, &tests::test_catalog());
        result
            .errors
            .iter()
            .enumerate()
            .filter_map(|(index, error)| match error {
                ValidationError::OnWaitStepIdReused { step_id, places } => Some((
                    step_id.clone(),
                    places.clone(),
                    result.error_graph_path(index).to_vec(),
                )),
                _ => None,
            })
            .collect()
    }

    fn on_wait_of(wait: &str) -> String {
        format!("the onWait graph of WaitForSignal '{wait}'")
    }

    #[test]
    fn an_on_wait_step_reusing_an_id_of_the_graph_around_it_is_rejected() {
        let found = reused(vec![
            agent("x"),
            wait("w", vec![agent("x"), fin("notified")]),
            fin("done"),
        ]);
        assert_eq!(
            found,
            [(
                "x".to_string(),
                vec!["the workflow".to_string(), on_wait_of("w")],
                vec!["w".to_string()],
            )]
        );
    }

    #[test]
    fn steps_of_different_kinds_collide() {
        // An Embed in the workflow and a While with its id in onWait share a
        // position, though their checkpoints have different kinds.
        let found = reused(vec![
            embed("e"),
            wait("w", vec![repeat("e", vec![fin("pass")]), fin("notified")]),
            fin("done"),
        ]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, "e");
    }

    #[test]
    fn sibling_and_nested_on_wait_graphs_share_one_position() {
        let found = reused(vec![
            wait("w1", vec![agent("x"), fin("n1")]),
            wait("w2", vec![agent("x"), fin("n2")]),
            wait(
                "w3",
                vec![
                    wait("inner", vec![agent("y"), fin("n4")]),
                    agent("y"),
                    fin("n3"),
                ],
            ),
            fin("done"),
        ]);
        assert_eq!(
            found,
            [
                (
                    "x".to_string(),
                    vec![on_wait_of("w1"), on_wait_of("w2")],
                    vec!["w2".to_string()],
                ),
                (
                    "y".to_string(),
                    vec![on_wait_of("w3"), on_wait_of("inner")],
                    vec!["w3".to_string(), "inner".to_string()],
                ),
            ]
        );
    }

    #[test]
    fn an_id_used_three_times_is_reported_once() {
        let found = reused(vec![
            agent("x"),
            wait("w1", vec![agent("x"), fin("n1")]),
            wait("w2", vec![agent("x"), fin("n2")]),
            fin("done"),
        ]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].1.len(), 3);
    }

    #[test]
    fn a_loop_body_is_a_position_of_its_own() {
        // In the body, an onWait step reusing a body step's id collides...
        let found = reused(vec![
            split(
                "s",
                vec![
                    agent("y"),
                    wait("w", vec![agent("y"), fin("n")]),
                    fin("item"),
                ],
            ),
            fin("done"),
        ]);
        assert_eq!(
            found,
            [(
                "y".to_string(),
                vec!["the body of Split 's'".to_string(), on_wait_of("w")],
                vec!["s".to_string(), "w".to_string()],
            )]
        );
        // ...but the body's steps never collide with the workflow's: each
        // iteration extends the loop path.
        assert_eq!(
            reused(vec![
                agent("x"),
                split("s", vec![agent("x"), fin("item")]),
                repeat(
                    "r",
                    vec![wait("w", vec![agent("x"), fin("n")]), fin("pass")]
                ),
                fin("done"),
            ]),
            []
        );
    }

    #[test]
    fn steps_that_write_no_checkpoint_may_share_an_id() {
        // A Finish, Log or Error writes nothing keyed by its id, so it may
        // repeat an id at its position, also next to a step that does.
        let log = |id: &str| json!({"stepType": "Log", "id": id, "message": "hi"});
        assert_eq!(
            reused(vec![
                agent("x"),
                log("note"),
                wait("w", vec![fin("x"), log("note"), fin("done")]),
                fin("done"),
            ]),
            []
        );
    }

    #[test]
    fn a_breakpoint_makes_any_step_count() {
        let log = |breakpoint: bool| json!({"stepType": "Log", "id": "note", "message": "hi", "breakpoint": breakpoint});
        let found = reused(vec![
            log(true),
            wait("w", vec![log(true), fin("n")]),
            fin("done"),
        ]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, "note");
        assert_eq!(
            reused(vec![
                log(true),
                wait("w", vec![log(false), fin("n")]),
                fin("done")
            ]),
            []
        );
    }

    /// An AiAgent `ai` whose `approval` tool is WaitForSignal `tw`, its onWait
    /// running an Agent `x` like the workflow's; with `on_main_path`, the
    /// workflow also reaches `tw` as a step of its own.
    fn tool_wait(on_main_path: bool) -> Vec<(String, Vec<String>, Vec<String>)> {
        let mut plan = vec![
            json!({"fromStep": "x", "toStep": "ai"}),
            json!({"fromStep": "ai", "toStep": "tw", "label": "approval"}),
            json!({"fromStep": "ai", "toStep": "done", "label": "next"}),
        ];
        if on_main_path {
            plan.push(json!({"fromStep": "done_wait", "toStep": "tw"}));
        }
        let mut steps = json!({
            "x": agent("x"),
            "ai": {"id": "ai", "stepType": "AiAgent", "connectionId": "conn-1", "config": {
                "systemPrompt": {"valueType": "immediate", "value": "You are helpful"},
                "userPrompt": {"valueType": "immediate", "value": "Do the thing"}}},
            "tw": wait("tw", vec![agent("x"), fin("notified")]),
            "done": fin("done"),
        });
        if on_main_path {
            steps["done_wait"] = agent("done_wait");
        }
        let graph: ExecutionGraph = serde_json::from_value(
            json!({"entryPoint": "x", "steps": steps, "executionPlan": plan}),
        )
        .expect("graph parses");
        let result = validate_workflow(&graph, &tests::test_catalog());
        result
            .errors
            .iter()
            .enumerate()
            .filter_map(|(index, error)| match error {
                ValidationError::OnWaitStepIdReused { step_id, places } => Some((
                    step_id.clone(),
                    places.clone(),
                    result.error_graph_path(index).to_vec(),
                )),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_on_wait_of_a_wait_only_a_tool_reaches_never_runs() {
        assert_eq!(tool_wait(false), []);
        let found = tool_wait(true);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].2, ["tw"]);
    }

    #[test]
    fn the_message_names_both_places() {
        let error = ValidationError::OnWaitStepIdReused {
            step_id: "x".to_string(),
            places: vec!["the workflow".to_string(), on_wait_of("w")],
        };
        assert_eq!(error.code(), "E152");
        let message = error.to_string();
        assert!(
            message.starts_with(
                "[E152] Step id 'x' is used in the workflow and the onWait graph of \
                 WaitForSignal 'w'."
            ),
            "{message}"
        );
        assert!(message.contains("Rename one of them."), "{message}");
    }
}

#[cfg(test)]
mod ai_agent_tool_input_tests {
    use super::*;
    use serde_json::json;

    /// `kit:send` needs a `to` and a connection, `account`.
    fn catalog() -> runtara_dsl::agent_meta::AgentCatalog {
        runtara_dsl::agent_meta::AgentCatalog::from_json(
            r#"[{
              "id": "kit", "name": "Kit", "description": "", "hasSideEffects": true,
              "supportsConnections": false, "integrationIds": [],
              "capabilities": [{
                "id": "send", "name": "send", "inputType": "SendInput",
                "output": {"type": "object"},
                "hasSideEffects": true, "isIdempotent": false,
                "rateLimited": false, "trusted": false,
                "inputs": [
                  {"name": "to", "type": "string", "required": true},
                  {"name": "account", "type": "connection", "required": true}
                ]
              }]
            }]"#,
        )
        .expect("catalog parses")
    }

    /// An AiAgent step `ai` whose tool `send` runs `target`.
    fn graph(target: serde_json::Value, extra: serde_json::Value) -> ExecutionGraph {
        let mut steps = json!({
            "ai": {"id": "ai", "stepType": "AiAgent", "connectionId": "llm", "config": {
                "systemPrompt": {"valueType": "immediate", "value": "s"},
                "userPrompt": {"valueType": "immediate", "value": "u"}
            }},
            "target": target,
            "finish": {"id": "finish", "stepType": "Finish"}
        });
        if let (serde_json::Value::Object(steps), serde_json::Value::Object(extra)) =
            (&mut steps, extra)
        {
            steps.extend(extra);
        }
        serde_json::from_value(json!({
            "entryPoint": "ai",
            "steps": steps,
            "executionPlan": [
                {"fromStep": "ai", "toStep": "target", "label": "send"},
                {"fromStep": "ai", "toStep": "finish", "label": "next"}
            ]
        }))
        .expect("graph parses")
    }

    fn missing_inputs(result: &ValidationResult) -> Vec<String> {
        let mut missing: Vec<String> = result
            .errors
            .iter()
            .filter_map(|error| match error {
                ValidationError::MissingRequiredInput { input_name, .. } => {
                    Some(input_name.clone())
                }
                _ => None,
            })
            .collect();
        missing.sort();
        missing
    }

    #[test]
    fn a_tools_required_input_is_the_models_but_a_connection_is_not() {
        let tool = graph(
            json!({"id": "target", "stepType": "Agent", "agentId": "kit", "capabilityId": "send"}),
            json!({}),
        );
        let result = validate_workflow(&tool, &catalog());
        // `to` comes from the model; the connection id cannot.
        assert_eq!(missing_inputs(&result), vec!["account".to_string()]);

        let mapped = graph(
            json!({"id": "target", "stepType": "Agent", "agentId": "kit", "capabilityId": "send",
                   "inputMapping": {"account": {"valueType": "immediate", "value": "conn-1"}}}),
            json!({}),
        );
        assert!(missing_inputs(&validate_workflow(&mapped, &catalog())).is_empty());
    }

    #[test]
    fn an_mcp_providers_inputs_are_the_models_search_and_invoke() {
        let mut provider = graph(
            json!({"id": "target", "stepType": "Agent", "agentId": "kit", "capabilityId": "send"}),
            json!({}),
        );
        provider.execution_plan[0].label = Some("mcp.kit".to_string());
        assert!(missing_inputs(&validate_workflow(&provider, &catalog())).is_empty());
    }

    #[test]
    fn a_step_that_is_not_a_tool_still_maps_its_required_inputs() {
        let mut plain = graph(
            json!({"id": "target", "stepType": "Agent", "agentId": "kit", "capabilityId": "send"}),
            json!({}),
        );
        plain.execution_plan[0].label = None;
        let result = validate_workflow(&plain, &catalog());
        assert_eq!(
            missing_inputs(&result),
            vec!["account".to_string(), "to".to_string()]
        );
    }

    #[test]
    fn a_tools_mapped_inputs_are_named_as_fixed_arguments() {
        let tool = graph(
            json!({"id": "target", "stepType": "Agent", "agentId": "kit", "capabilityId": "send",
            "inputMapping": {
                "account": {"valueType": "immediate", "value": "conn-1"},
                "to": {"valueType": "immediate", "value": "ops"}
            }}),
            json!({}),
        );
        let result = validate_workflow(&tool, &catalog());
        let fixed: Vec<&ValidationWarning> = result
            .warnings
            .iter()
            .filter(|warning| warning.code() == "W094")
            .collect();
        assert_eq!(fixed.len(), 1, "{:?}", result.warnings);
        let message = fixed[0].to_string();
        assert!(message.contains("Step 'target'"), "{message}");
        assert!(message.contains("'account', 'to'"), "{message}");

        let unmapped = graph(
            json!({"id": "target", "stepType": "Agent", "agentId": "kit", "capabilityId": "send",
                   "inputMapping": {"account": {"valueType": "immediate", "value": "conn-1"}}}),
            json!({}),
        );
        let mut plain = unmapped.clone();
        plain.execution_plan[0].label = None;
        assert!(
            !validate_workflow(&plain, &catalog())
                .warnings
                .iter()
                .any(|warning| warning.code() == "W094"),
            "a step that is not a tool has no fixed arguments"
        );
    }

    #[test]
    fn an_embedded_tools_required_child_input_is_the_models_but_a_connection_is_not() {
        let tool = graph(
            json!({"id": "target", "stepType": "EmbedWorkflow",
                   "childWorkflowId": "child", "childVersion": "latest"}),
            json!({}),
        );
        let child: ExecutionGraph = serde_json::from_value(json!({
            "entryPoint": "done",
            "steps": {"done": {"id": "done", "stepType": "Finish"}},
            "executionPlan": [],
            "inputSchema": {
                "city": {"type": "string", "required": true},
                "account": {"type": "connection", "required": true}
            }
        }))
        .expect("child parses");
        let children = HashMap::from([("child".to_string(), child)]);
        let result = validate_workflow_with_children(&tool, &catalog(), &children);
        let missing: Vec<String> = result
            .errors
            .iter()
            .filter_map(|error| match error {
                ValidationError::MissingChildRequiredInputs { missing_fields, .. } => Some(
                    missing_fields
                        .iter()
                        .map(|field| field.name.clone())
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(missing, vec!["account".to_string()]);
    }
}

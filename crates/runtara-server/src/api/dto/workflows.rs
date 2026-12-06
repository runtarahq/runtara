/// Workflow-related DTOs
use crate::types::{ExecutionStatus, TerminationType};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

pub use runtara_workflows::input_validation::{
    WorkflowInputValidationError as InputValidationError, validate_workflow_inputs,
};

// ============================================================================
// Validation Error DTOs
// ============================================================================

/// Structured validation error with step context for frontend highlighting
#[derive(Debug, Serialize, Deserialize, ToSchema, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct ValidationErrorDto {
    /// Error code (e.g., "E023")
    pub code: String,
    /// Human-readable error message
    pub message: String,
    /// Step ID where the error occurred (if applicable)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    /// Field name with the error (if applicable)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field_name: Option<String>,
    /// Additional step IDs involved (for errors spanning multiple steps)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub related_step_ids: Option<Vec<String>>,
    /// Workflow the error belongs to when validation covered the full
    /// embed closure: absent for the saved/root workflow itself, set to the
    /// child workflow's id when the error lives in an embedded (grand)child.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    /// The Split, While or WaitForSignal steps whose bodies hold `step_id`,
    /// outermost first; absent for the root graph. Step ids are unique per
    /// graph only, so this tells same-named steps in different bodies apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph_path: Option<Vec<String>>,
    /// How to fix it, when the checker knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// 1-based line in the workflow's source where the error starts (the
    /// child's source when `workflow_id` is set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// 1-based column where the error starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub col: Option<usize>,
    /// 1-based line where the error ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<usize>,
    /// 1-based column where the error ends (exclusive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_col: Option<usize>,
    /// The error's line with two lines of context, numbered as `read_source`
    /// numbers them, and a caret line under the span.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
}

/// Response returned when workflow validation fails
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowValidationErrorResponse {
    /// Always false for error responses
    pub success: bool,
    /// Summary message describing the validation failure
    pub message: String,
    /// Detailed validation errors with step context
    pub validation_errors: Vec<ValidationErrorDto>,
}

impl ValidationErrorDto {
    /// Convert a runtara ValidationError to a structured DTO
    pub fn from_runtara_error(error: &runtara_workflows::validation::ValidationError) -> Self {
        use runtara_workflows::validation::ValidationError;

        if let ValidationError::Lisp(issue) = error {
            return Self::from_lisp_issue(issue);
        }
        let (message, step_id, field_name, related_step_ids) = match error {
            ValidationError::Lisp(_) => unreachable!("handled above"),
            ValidationError::StepIdMismatch { step_key, .. } => (
                error.to_string(),
                Some(step_key.clone()),
                Some("id".into()),
                None,
            ),
            ValidationError::EntryPointNotFound { entry_point, .. } => (
                format!("Entry point '{}' not found in steps", entry_point),
                Some(entry_point.clone()),
                None,
                None,
            ),
            ValidationError::UnreachableStep { step_id } => (
                format!("Step '{}' is unreachable from the entry point", step_id),
                Some(step_id.clone()),
                None,
                None,
            ),
            ValidationError::UnreachableFinish {
                step_id,
                entry_point,
                ..
            } => (
                format!(
                    "Finish step '{}' is defined but not reachable from entry point '{}'. \
                     Add an executionPlan edge ending at '{}', or remove the step.",
                    step_id, entry_point, step_id
                ),
                Some(step_id.clone()),
                None,
                None,
            ),
            ValidationError::EmptyWorkflow => (
                "Workflow has no steps defined".to_string(),
                None,
                None,
                None,
            ),
            ValidationError::FinishOutputMissingName { step_id } => (
                format!("Finish step '{}' has an output with no name", step_id),
                Some(step_id.clone()),
                Some("inputMapping".to_string()),
                None,
            ),
            ValidationError::FinishOutputMissingSource {
                step_id,
                output_name,
            } => (
                format!(
                    "Finish step '{}' output '{}' is missing a source",
                    step_id, output_name
                ),
                Some(step_id.clone()),
                Some(format!("inputMapping.{}.value", output_name)),
                None,
            ),
            ValidationError::InvalidStepReference {
                step_id,
                reference_path,
                referenced_step_id,
                ..
            } => (
                format!(
                    "Step '{}' references '{}' but step '{}' does not exist",
                    step_id, reference_path, referenced_step_id
                ),
                Some(step_id.clone()),
                None,
                Some(vec![referenced_step_id.clone()]),
            ),
            ValidationError::InvalidReferencePath {
                step_id,
                reference_path,
                reason,
            } => (
                format!(
                    "Step '{}' has invalid reference path '{}': {}",
                    step_id, reference_path, reason
                ),
                Some(step_id.clone()),
                None,
                None,
            ),
            ValidationError::UnknownAgent {
                step_id, agent_id, ..
            } => (
                format!("Step '{}' uses unknown agent '{}'", step_id, agent_id),
                Some(step_id.clone()),
                Some("agentId".to_string()),
                None,
            ),
            ValidationError::UnknownCapability {
                step_id,
                agent_id,
                capability_id,
                ..
            } => (
                format!(
                    "Step '{}' uses unknown capability '{}' for agent '{}'",
                    step_id, capability_id, agent_id
                ),
                Some(step_id.clone()),
                Some("capabilityId".to_string()),
                None,
            ),
            ValidationError::MissingRequiredInput {
                step_id,
                input_name,
                ..
            } => (
                format!(
                    "Step '{}' is missing required input '{}'",
                    step_id, input_name
                ),
                Some(step_id.clone()),
                Some(input_name.clone()),
                None,
            ),
            ValidationError::AgentMissingConnection {
                step_id,
                agent_id,
                capability_id,
            } => (
                format!(
                    "Step '{}' capability '{}:{}' requires connectionId",
                    step_id, agent_id, capability_id
                ),
                Some(step_id.clone()),
                Some("connectionId".to_string()),
                None,
            ),
            ValidationError::TypeMismatch {
                step_id,
                field_name,
                expected_type,
                actual_type,
            } => (
                format!(
                    "Step '{}': field '{}' expects type '{}' but got '{}'",
                    step_id, field_name, expected_type, actual_type
                ),
                Some(step_id.clone()),
                Some(field_name.clone()),
                None,
            ),
            ValidationError::InvalidEnumValue {
                step_id,
                field_name,
                value,
                allowed_values,
            } => (
                format!(
                    "Step '{}': field '{}' has invalid value '{}'. Allowed: {}",
                    step_id,
                    field_name,
                    value,
                    allowed_values.join(", ")
                ),
                Some(step_id.clone()),
                Some(field_name.clone()),
                None,
            ),
            ValidationError::InvalidConditionShape {
                step_id,
                field_name,
                path,
                message,
            } => (
                format!(
                    "Step '{}': condition input '{}' has invalid shape at {}: {}",
                    step_id, field_name, path, message
                ),
                Some(step_id.clone()),
                Some(field_name.clone()),
                None,
            ),
            ValidationError::QueryOnlyConditionOperator {
                step_id,
                location,
                operator,
            } => (
                format!(
                    "Step '{}': operator '{}' in {} is only valid inside object-model \
                     query conditions; the workflow runtime cannot evaluate it",
                    step_id, operator, location
                ),
                Some(step_id.clone()),
                None,
                None,
            ),
            ValidationError::RetryCountOverflow { step_id, .. } => (
                error.to_string(),
                Some(step_id.clone()),
                Some("maxRetries".to_string()),
                None,
            ),
            ValidationError::InvalidChildVersion {
                step_id,
                child_workflow_id,
                version,
                reason,
            } => (
                format!(
                    "Step '{}': invalid version '{}' for child workflow '{}': {}",
                    step_id, version, child_workflow_id, reason
                ),
                Some(step_id.clone()),
                Some("childVersion".to_string()),
                None,
            ),
            ValidationError::StepNotYetExecuted {
                step_id,
                referenced_step_id,
            } => (
                format!(
                    "Step '{}' references '{}' which hasn't executed yet",
                    step_id, referenced_step_id
                ),
                Some(step_id.clone()),
                None,
                Some(vec![referenced_step_id.clone()]),
            ),
            ValidationError::UnknownVariable {
                step_id,
                variable_name,
                ..
            } => (
                format!(
                    "Step '{}' references unknown variable '{}'",
                    step_id, variable_name
                ),
                Some(step_id.clone()),
                None,
                None,
            ),
            // One error per duplicate, naming that step first; the rest
            // are the steps it clashes with.
            ValidationError::DuplicateStepName { name, step_ids } => (
                format!(
                    "Multiple steps have the same name '{}': {}",
                    name,
                    step_ids.join(", ")
                ),
                step_ids.first().cloned(),
                None,
                Some(step_ids.iter().skip(1).cloned().collect()),
            ),
            ValidationError::DuplicateEdgePriority {
                from_step,
                priority,
                duplicate_targets,
                ..
            } => (
                format!(
                    "Step '{}' has duplicate edge priority {} for targets: {}",
                    from_step,
                    priority,
                    duplicate_targets.join(", ")
                ),
                Some(from_step.clone()),
                None,
                Some(duplicate_targets.clone()),
            ),
            ValidationError::MultipleDefaultEdges {
                from_step, targets, ..
            } => (
                format!(
                    "Step '{}' has multiple default edges to: {}",
                    from_step,
                    targets.join(", ")
                ),
                Some(from_step.clone()),
                None,
                Some(targets.clone()),
            ),
            ValidationError::ParallelFanoutNoMerge { from_step, targets } => (
                format!(
                    "Step '{}' fans out to parallel branches that never re-converge ({}); \
                     re-join them at a single merge step or make the edges conditional",
                    from_step,
                    targets.join(", ")
                ),
                Some(from_step.clone()),
                Some("executionPlan".to_string()),
                Some(targets.clone()),
            ),
            ValidationError::InvalidConditionalEdge {
                from_step,
                to_step,
                reason,
                ..
            } => (
                format!(
                    "Conditional step '{}' has invalid edge to '{}': {}",
                    from_step, to_step, reason
                ),
                Some(from_step.clone()),
                Some("executionPlan".to_string()),
                Some(vec![to_step.clone()]),
            ),
            ValidationError::UndefinedDataReference {
                step_id,
                reference,
                field_name,
                available_fields,
            } => (
                format!(
                    "Step '{}': field '{}' references '{}' but it's not defined in inputSchema. Available fields: {}",
                    step_id,
                    field_name,
                    reference,
                    available_fields.join(", ")
                ),
                Some(step_id.clone()),
                Some(field_name.clone()),
                None,
            ),
            ValidationError::MissingInputSchema { step_id, reference } => (
                format!(
                    "Step '{}' uses data reference '{}' but no inputSchema is defined",
                    step_id, reference
                ),
                Some(step_id.clone()),
                None,
                None,
            ),
            ValidationError::UndefinedVariableReference {
                step_id,
                reference,
                variable_name,
                available_variables,
            } => (
                format!(
                    "Step '{}' references variable '{}' (from '{}') but it's not defined. Available variables: {}",
                    step_id,
                    variable_name,
                    reference,
                    available_variables.join(", ")
                ),
                Some(step_id.clone()),
                None,
                None,
            ),
            ValidationError::UndefinedReferenceField {
                step_id,
                reference,
                known_prefix,
                missing_field,
                available_fields,
            } => (
                format!(
                    "Step '{}' references '{}' but '{}' has no field '{}'. Available fields: {}",
                    step_id,
                    reference,
                    known_prefix,
                    missing_field,
                    available_fields.join(", ")
                ),
                Some(step_id.clone()),
                Some(missing_field.clone()),
                None,
            ),
            ValidationError::ReferenceNonObjectTraversal {
                step_id,
                reference,
                known_prefix,
                actual_type,
                attempted_field,
            } => (
                format!(
                    "Step '{}' references '{}' but '{}' is '{}' and cannot be traversed to '{}'",
                    step_id, reference, known_prefix, actual_type, attempted_field
                ),
                Some(step_id.clone()),
                Some(attempted_field.clone()),
                None,
            ),
            ValidationError::UnknownReferenceRoot {
                step_id,
                reference,
                root,
                legal_roots,
            } => (
                format!(
                    "Step '{}' references '{}' but '{}' is not a recognized reference root. Legal roots: {}",
                    step_id,
                    reference,
                    root,
                    legal_roots.join(", ")
                ),
                Some(step_id.clone()),
                None,
                None,
            ),
            ValidationError::ReferenceRootOutOfScope {
                step_id,
                reference,
                root,
                reason,
            } => (
                format!(
                    "Step '{}' references '{}' but the '{}' root is not available here: {}",
                    step_id, reference, root, reason
                ),
                Some(step_id.clone()),
                None,
                None,
            ),
            ValidationError::ChildMissingInputSchema {
                step_id,
                child_workflow_id,
            } => (
                format!(
                    "Step '{}' provides inputs to child workflow '{}' but the child has no inputSchema defined",
                    step_id, child_workflow_id
                ),
                Some(step_id.clone()),
                None,
                None,
            ),
            ValidationError::MissingChildRequiredInputs {
                step_id,
                child_workflow_id,
                missing_fields,
                provided_fields,
            } => {
                let missing_names: Vec<String> = missing_fields
                    .iter()
                    .map(|f| format!("{} ({})", f.name, f.field_type))
                    .collect();
                (
                    format!(
                        "Step '{}' is missing required inputs for child workflow '{}'. Missing: {}. Provided: {}",
                        step_id,
                        child_workflow_id,
                        missing_names.join(", "),
                        provided_fields.join(", ")
                    ),
                    Some(step_id.clone()),
                    None,
                    None,
                )
            }
            ValidationError::CircularDependency { cycle_path } => (
                format!(
                    "Circular dependency detected in workflow chain: {}",
                    cycle_path.join(" -> ")
                ),
                None,
                None,
                Some(cycle_path.clone()),
            ),
            ValidationError::AiAgentDuplicateToolLabel { step_id, label } => (
                format!(
                    "AI Agent step '{}' has duplicate tool label '{}'",
                    step_id, label
                ),
                Some(step_id.clone()),
                Some("label".to_string()),
                None,
            ),
            ValidationError::AiAgentInvalidToolLabel { step_id, label } => (
                format!(
                    "AI Agent step '{}' has invalid tool label '{}' (must be alphanumeric/underscore)",
                    step_id, label
                ),
                Some(step_id.clone()),
                Some("label".to_string()),
                None,
            ),
            ValidationError::AiAgentMissingConnection { step_id } => (
                format!(
                    "AI Agent step '{}' is missing connection_id (required for LLM access)",
                    step_id
                ),
                Some(step_id.clone()),
                Some("connectionId".to_string()),
                None,
            ),
            ValidationError::AiAgentMultipleMemoryEdges { step_id } => (
                format!(
                    "AI Agent step '{}' has multiple 'memory' edges (at most one allowed)",
                    step_id
                ),
                Some(step_id.clone()),
                Some("memory".to_string()),
                None,
            ),
            ValidationError::AiAgentMemoryEdgeNotAgent {
                step_id,
                target_step_id,
            } => (
                format!(
                    "AI Agent step '{}' has a 'memory' edge pointing to '{}', which is not an Agent step",
                    step_id, target_step_id
                ),
                Some(step_id.clone()),
                Some("memory".to_string()),
                None,
            ),
            ValidationError::AiAgentMemoryConfigWithoutEdge { step_id } => (
                format!(
                    "AI Agent step '{}' has memory config but no 'memory' edge",
                    step_id
                ),
                Some(step_id.clone()),
                Some("memory".to_string()),
                None,
            ),
            ValidationError::AiAgentMemoryEdgeWithoutConfig { step_id } => (
                format!(
                    "AI Agent step '{}' has a 'memory' edge but no memory config",
                    step_id
                ),
                Some(step_id.clone()),
                Some("memory".to_string()),
                None,
            ),
            ValidationError::AiAgentMcpEdgeNotAgent {
                step_id,
                target_step_id,
                label,
            } => (
                format!(
                    "AI Agent step '{}' has an '{}' edge pointing to '{}', which is not an Agent step",
                    step_id, label, target_step_id
                ),
                Some(step_id.clone()),
                Some(label.clone()),
                Some(vec![target_step_id.clone()]),
            ),
            ValidationError::AiAgentMcpEdgeWrongAgentId {
                step_id,
                target_step_id,
                label,
                actual_agent_id,
            } => (
                format!(
                    "AI Agent step '{}' has an '{}' edge pointing to Agent step '{}' (agent_id = '{}'); MCP edges must target the 'mcp' agent",
                    step_id, label, target_step_id, actual_agent_id
                ),
                Some(step_id.clone()),
                Some(label.clone()),
                Some(vec![target_step_id.clone()]),
            ),
            ValidationError::AiAgentMcpEdgeEmptySuffix { step_id, label } => (
                format!(
                    "AI Agent step '{}' has an MCP edge with empty toolset suffix ('{}')",
                    step_id, label
                ),
                Some(step_id.clone()),
                Some(label.clone()),
                None,
            ),
            ValidationError::AiAgentMcpEdgeDuplicateSuffix { step_id, toolset } => (
                format!(
                    "AI Agent step '{}' has multiple MCP edges with the same toolset suffix '{}'",
                    step_id, toolset
                ),
                Some(step_id.clone()),
                Some(format!("mcp.{}", toolset)),
                None,
            ),
            ValidationError::EdgeReferencesUnknownStep {
                from_step,
                to_step,
                endpoint,
                missing_step,
                ..
            } => (
                format!(
                    "Execution plan edge '{}' -> '{}' references {} '{}', which does not exist in steps",
                    from_step, to_step, endpoint, missing_step
                ),
                Some(from_step.clone()),
                Some("executionPlan".to_string()),
                Some(vec![missing_step.clone()]),
            ),
            ValidationError::MissingChildWorkflow {
                step_id,
                child_workflow_id,
            } => (
                format!(
                    "EmbedWorkflow step '{}' references child workflow '{}', which was not found. The workflow cannot compile until the child exists.",
                    step_id, child_workflow_id
                ),
                Some(step_id.clone()),
                Some("childWorkflowId".to_string()),
                None,
            ),
            ValidationError::DuplicateEmbedStepId { step_id } => (
                format!(
                    "Step id '{}' is used by more than one EmbedWorkflow step across this workflow and its embedded children. Embed step ids must be unique across the whole closure — rename one of the steps.",
                    step_id
                ),
                Some(step_id.clone()),
                None,
                None,
            ),
            ValidationError::SuspendingCapabilityNotDurable { step_id, .. } => (
                error.to_string(),
                Some(step_id.clone()),
                Some("durable".to_string()),
                None,
            ),
            ValidationError::SuspendingCapabilityMissingTimeout { step_id, .. } => (
                error.to_string(),
                Some(step_id.clone()),
                Some("timeout".to_string()),
                None,
            ),
            ValidationError::SuspendingCapabilityUnsupportedContext { step_id, .. }
            | ValidationError::ControlCapabilityUnsupportedContext { step_id, .. } => {
                (error.to_string(), Some(step_id.clone()), None, None)
            }
            ValidationError::InvalidWaitForInstancesConfig { step_id, field, .. } => (
                error.to_string(),
                Some(step_id.clone()),
                Some(field.clone()),
                None,
            ),
            ValidationError::StateStepWithoutStateSchema { step_id, .. } => {
                (error.to_string(), Some(step_id.clone()), None, None)
            }
            ValidationError::UndeclaredStateField {
                step_id,
                field_name,
                ..
            } => (
                error.to_string(),
                Some(step_id.clone()),
                Some(format!("values.{field_name}")),
                None,
            ),
            ValidationError::ReservedStepId { step_id } => (
                error.to_string(),
                Some(step_id.clone()),
                Some("id".into()),
                None,
            ),
            ValidationError::InvalidStepId { step_id, .. } => (
                error.to_string(),
                Some(step_id.clone()),
                Some("id".into()),
                None,
            ),
            ValidationError::ReservedVariableName { name, .. } => (
                error.to_string(),
                None,
                Some(format!("variables.{name}")),
                None,
            ),
            ValidationError::UnsupportedGraphShape { step_id, .. } => {
                (error.to_string(), step_id.clone(), None, None)
            }
            ValidationError::ConditionedEdgesWithoutDefault { from_step }
            | ValidationError::UnknownEdgeLabel { from_step, .. } => (
                error.to_string(),
                Some(from_step.clone()),
                Some("executionPlan".into()),
                None,
            ),
            ValidationError::ConditionalMissingBranch { step_id, .. }
            | ValidationError::RoutingSwitchMissingDefault { step_id } => (
                error.to_string(),
                Some(step_id.clone()),
                Some("executionPlan".into()),
                None,
            ),
            ValidationError::OnErrorUnsupportedSource { step_id, .. } => (
                error.to_string(),
                Some(step_id.clone()),
                Some("executionPlan".into()),
                None,
            ),
            ValidationError::VariableTypeMismatch { name, .. } => (
                error.to_string(),
                None,
                Some(format!("variables.{name}")),
                None,
            ),
            ValidationError::FieldConditionWithoutTest { field, .. } => {
                (error.to_string(), None, Some(field.clone()), None)
            }
            ValidationError::OnWaitStepIdReused { step_id, .. } => {
                (error.to_string(), Some(step_id.clone()), None, None)
            }
            ValidationError::OnErrorNestingTooDeep { step_id, .. } => (
                error.to_string(),
                Some(step_id.clone()),
                Some("executionPlan".into()),
                None,
            ),
            ValidationError::InvalidTemplateSyntax { step_id, .. } => {
                (error.to_string(), Some(step_id.clone()), None, None)
            }
            ValidationError::MissingStepConfig { step_id, .. } => (
                error.to_string(),
                Some(step_id.clone()),
                Some("config".into()),
                None,
            ),
            ValidationError::InvalidMillisecondsValue { step_id, field, .. } => (
                error.to_string(),
                Some(step_id.clone()),
                Some(field.clone()),
                None,
            ),
            ValidationError::NonDurableDelay { step_id } => (
                error.to_string(),
                Some(step_id.clone()),
                Some("durable".into()),
                None,
            ),
            ValidationError::FanoutBranchConditionedExit {
                from_step,
                branch_step,
            } => (
                error.to_string(),
                Some(branch_step.clone()),
                Some("executionPlan".into()),
                Some(vec![from_step.clone()]),
            ),
        };

        Self {
            code: error.code().to_string(),
            message,
            step_id,
            field_name,
            related_step_ids,
            ..Self::default()
        }
    }

    /// A Lisp checker diagnostic, with its position.
    pub fn from_lisp_issue(issue: &runtara_workflows::LispIssue) -> Self {
        Self {
            code: issue.code.clone(),
            message: issue.message.clone(),
            step_id: issue.step_id.clone(),
            hint: issue.hint.clone(),
            line: Some(issue.line),
            col: Some(issue.col),
            end_line: Some(issue.end_line),
            end_col: Some(issue.end_col),
            ..Self::default()
        }
    }

    /// A Lisp diagnostic found directly against `source` (a parse error, or a
    /// check the server runs itself), with its position and excerpt.
    pub fn from_lisp_diagnostic(source: &str, diag: &runtara_lisp::Diagnostic) -> Self {
        Self::from_lisp_issue(&runtara_workflows::LispIssue::from_diagnostic(
            source,
            diag,
            &[],
        ))
        .with_excerpt(source)
    }

    /// Fill `excerpt` from the source the error's position is in.
    pub fn with_excerpt(mut self, source: &str) -> Self {
        if let (Some(line), Some(col)) = (self.line, self.col) {
            self.excerpt = Some(source_excerpt(
                source,
                line,
                col,
                self.end_line.unwrap_or(line),
                self.end_col.unwrap_or(col + 1),
            ));
        }
        self
    }
    /// Attribute this error to the body at `graph_path` (empty: the root).
    pub fn in_graph(mut self, graph_path: &[String]) -> Self {
        self.graph_path = (!graph_path.is_empty()).then(|| graph_path.to_vec());
        self
    }

    /// Attribute this error to a child workflow in a validated embed closure.
    pub fn in_workflow(mut self, workflow_id: &str) -> Self {
        self.workflow_id = Some(workflow_id.to_string());
        self
    }
}

/// The lines around `line` (two before and after), each rendered as
/// `"{n:>6}\t{text}"`, with a caret line under the span on `line`.
pub fn source_excerpt(
    source: &str,
    line: usize,
    col: usize,
    end_line: usize,
    end_col: usize,
) -> String {
    let lines: Vec<&str> = source.split('\n').collect();
    if line == 0 || line > lines.len() {
        return String::new();
    }
    let first = line.saturating_sub(2).max(1);
    let last = (line + 2).min(lines.len());
    let mut out = String::new();
    for n in first..=last {
        out.push_str(&format!(
            "{n:>6}\t{}\n",
            lines[n - 1].trim_end_matches('\r')
        ));
        if n == line {
            let text = lines[n - 1];
            let width = text.chars().count();
            let start = col.max(1).min(width + 1);
            let end = if end_line == line {
                end_col.max(start + 1).min(width + 1)
            } else {
                width + 1
            };
            let pad: String = text
                .chars()
                .take(start - 1)
                .map(|c| if c == '\t' { '\t' } else { ' ' })
                .collect();
            out.push_str(&format!(
                "      \t{pad}{}\n",
                "^".repeat(end.saturating_sub(start).max(1))
            ));
        }
    }
    out
}

// ============================================================================
// Workflow DTOs
// ============================================================================

/// Visual note/annotation for workflow canvas
#[allow(dead_code)]
#[derive(Debug, Serialize, Deserialize, ToSchema, Clone)]
pub struct Note {
    /// Unique identifier (UUID, client-generated or server-generated if missing)
    pub id: String,
    /// Note text content
    pub content: String,
    /// Optional user ID who created the note
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "userId")]
    pub user_id: Option<String>,
    /// X coordinate for visual positioning
    pub x: f64,
    /// Y coordinate for visual positioning
    pub y: f64,
    /// Additional flexible metadata (color, fontSize, etc.)
    #[serde(default)]
    pub metadata: Value,
}

impl Note {
    /// Ensure the note has a valid UUID, generating one if missing
    pub fn ensure_id(mut self) -> Self {
        if self.id.is_empty() {
            self.id = uuid::Uuid::new_v4().to_string();
        }
        self
    }

    /// Extract notes from execution graph JSON, ensuring all have IDs
    pub fn extract_from_execution_graph(execution_graph: &Value) -> Vec<Note> {
        execution_graph
            .get("notes")
            .and_then(|n| n.as_array())
            .map(|notes_array| {
                notes_array
                    .iter()
                    .filter_map(|note_value| {
                        serde_json::from_value::<Note>(note_value.clone()).ok()
                    })
                    .map(|note| note.ensure_id())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Whether a workflow's graph can hold a conversation.
///
/// A message typed into the chat surface only ever reaches a workflow through the
/// session bridge, which pops it off the session queue and delivers it as a signal
/// when the running instance asks for external input. Only a `WaitForSignal` step
/// asks. A graph without one still starts an instance for every message sent, but
/// nothing ever consumes what was typed — so chat there is a dead end.
///
/// The walk is a plain recursion over the stored JSON rather than a
/// `runtara_dsl::ExecutionGraph` parse: the step structs are `deny_unknown_fields`,
/// so a strict parse would turn any schema drift into "no chat" and hide a working
/// feature. Walking the raw value also covers `Split`/`While` subgraphs, a
/// `WaitForSignal`'s `onWait` branch, and AI Agent tool edges without naming them,
/// since all of those are inlined in the same definition.
///
/// One case it cannot see: an `EmbedWorkflow` step names its child by id, so a
/// child that waits is invisible here. The chat page stays reachable by direct URL
/// for exactly that reason.
pub fn graph_supports_chat(execution_graph: &Value) -> bool {
    /// Depth ceiling, so a pathological definition cannot blow the stack. Real
    /// graphs nest a handful of levels (subgraph within subgraph within onWait).
    const MAX_DEPTH: u32 = 64;

    fn walk(value: &Value, depth: u32) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        match value {
            Value::Object(map) => {
                if map.get("stepType").and_then(|v| v.as_str()) == Some("WaitForSignal") {
                    return true;
                }
                map.values().any(|child| walk(child, depth + 1))
            }
            Value::Array(items) => items.iter().any(|item| walk(item, depth + 1)),
            _ => false,
        }
    }

    walk(execution_graph, 0)
}

#[allow(dead_code)]
#[derive(Serialize, Deserialize, ToSchema, Clone)]
pub struct WorkflowDto {
    pub id: String,
    pub created: String,
    pub updated: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "executionTime")]
    pub execution_time: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "executionTimeout")]
    pub execution_timeout: Option<i64>,
    pub name: String,
    pub description: String,
    #[serde(rename = "executionGraph")]
    pub execution_graph: Value,
    /// Native DSL 4.0 Lisp workflow source when authored in Lisp.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "lispSource"
    )]
    pub lisp_source: Option<String>,
    /// Optional visual canvas layout sidecar decoupled from `lispSource`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "layoutSidecar"
    )]
    pub layout_sidecar: Option<Value>,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
    #[serde(rename = "outputSchema")]
    pub output_schema: Value,
    /// Typed state a run of this version exposes (`executionGraph.stateSchema`).
    /// A declaration only; `{}` when the version declares none.
    #[serde(rename = "stateSchema", default = "empty_schema")]
    pub state_schema: Value,
    /// Default variable values (can be overridden at execution time)
    #[serde(default)]
    pub variables: Value,
    /// The active/current version that will be used when executing this workflow
    /// Can be set explicitly via the set-current-version endpoint, otherwise defaults to latest_version
    #[serde(rename = "currentVersionNumber")]
    pub current_version_number: i32,
    /// The highest version number that exists for this workflow
    #[serde(rename = "lastVersionNumber")]
    pub last_version_number: i32,
    /// Linear memory a run of this version may use, in MiB.
    #[serde(default = "default_memory_mb")]
    #[serde(rename = "memoryMb")]
    pub memory_mb: u32,
    /// Whether this version is compiled with step-event tracking instrumentation
    #[serde(default)]
    #[serde(rename = "trackEvents")]
    pub track_events: bool,
    /// Visual notes/annotations for the workflow canvas
    #[serde(default)]
    pub notes: Vec<Note>,
    /// Folder path for organization (e.g., "/Sales/Shopify/")
    /// Defaults to "/" (root folder)
    #[serde(default = "default_path")]
    pub path: String,
    /// Stable, per-tenant-unique capability id — the workflow-as-agent exports
    /// `runtara:agent-<slug>/capabilities`. Auto-derived from the name at
    /// create time, editable via the dedicated slug endpoint, never re-derived
    /// on rename. `None` only for rows created before the slug backfill ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// Whether this version can hold a conversation, i.e. whether it contains a
    /// step that waits for a reply. See `graph_supports_chat`. Consumers use it
    /// to decide whether to offer chat at all, rather than opening a surface
    /// that accepts messages nothing will ever read.
    #[serde(default, rename = "supportsChat")]
    pub supports_chat: bool,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "spaceId")]
    pub space_id: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

fn default_path() -> String {
    "/".to_string()
}

#[allow(dead_code)]
#[derive(Serialize, Deserialize, ToSchema)]
pub struct WorkflowVersionInfoDto {
    #[serde(rename = "workflowId")]
    pub workflow_id: String,
    #[serde(rename = "versionId")]
    pub version_id: String,
    #[serde(rename = "versionNumber")]
    pub version_number: i32,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
    /// Whether step-event tracking is enabled for this version
    #[serde(rename = "trackEvents")]
    pub track_events: bool,
    /// Whether this is the current/active version used for execution
    #[serde(rename = "isActive")]
    pub is_active: bool,
    /// Whether this version has been compiled
    pub compiled: bool,
    /// Timestamp when this version was compiled (RFC3339 format, null if not compiled)
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "compiledAt")]
    pub compiled_at: Option<String>,
    /// Size of the composed `workflow.wasm` binary in bytes. Populated on
    /// successful compile; null if the version isn't compiled.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "wasmSize")]
    pub wasm_size: Option<i32>,
    /// Size of the generated workflow-logic crate source files in bytes
    /// (Cargo.toml + src/lib.rs + wit/world.wit + workflow.wac). Useful for
    /// gauging how large the codegen output is for a workflow. Null when
    /// the version pre-dates the column being added.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "packageSize")]
    pub package_size: Option<i32>,
    /// Linear memory the compiled workflow allocates when it starts, in
    /// bytes: its memory tier must be at least this. Null if the version
    /// isn't compiled or was compiled before the floor was recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "memoryFloorBytes")]
    pub memory_floor_bytes: Option<i64>,
    /// Raw compilation status from `workflow_compilations.compilation_status`.
    /// `"success"`, `"failed"`, or `"pending"`. Null when the worker has
    /// never written a row for this version (brand-new save). Lets the UI
    /// distinguish "build failed, retry available" from "compile worker
    /// hasn't picked it up yet".
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "compilationStatus")]
    pub compilation_status: Option<String>,
    /// Error message recorded by the worker when compilation failed. Only
    /// populated when `compilationStatus == "failed"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "errorMessage")]
    pub error_message: Option<String>,
}

// ============================================================================
// Workflow Instance DTOs
// ============================================================================

#[allow(dead_code)]
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct WorkflowInstanceDto {
    /// Optional immutable label supplied when the execution starts.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "runLabel")]
    pub run_label: Option<String>,
    /// The execution whose `control:start` step started this one; absent for
    /// executions started any other way.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "parentInstanceId"
    )]
    pub parent_instance_id: Option<String>,
    /// Runtime finish timestamp used by completion-date filters. May also be
    /// present for a suspended attempt; absent until the runtime records it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "completedAt"
    )]
    pub completed_at: Option<String>,
    pub id: String,
    pub created: String,
    pub updated: String,
    /// Current execution status
    #[schema(value_type = crate::api::dto::executions::RunStatus)]
    pub status: ExecutionStatus,
    /// Why a `suspended` execution is not running; absent otherwise. Only a
    /// `paused` run needs a resume: the others wake on their own (a signal,
    /// the runs they wait on, a timer, or recovery).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "suspensionReason"
    )]
    pub suspension_reason: Option<crate::types::SuspensionReason>,
    /// Where a live execution stands: `running`, `waiting_in_process` (its
    /// resources stay allocated while it waits), `suspended` (resources
    /// released, wakes on its own) or `paused` (only a resume relaunches it).
    /// Absent (`null`) for an execution that is not live.
    #[serde(default, rename = "executionPhase")]
    pub execution_phase: Option<crate::types::ExecutionPhase>,
    /// What the execution waits for, while it waits for its run label: the
    /// label, the run holding it, and how many runs wait ahead of it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "waitingFor"
    )]
    #[schema(value_type = Option<Object>)]
    pub waiting_for: Option<runtara_environment::launch_queue::LabelWait>,
    /// Reason for termination (set for all terminal states including successful completion)
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "terminationType")]
    pub termination_type: Option<TerminationType>,
    /// Instance-level failure reason. Carries the host-side crash reason (e.g. a
    /// guest trap such as "guest memory limit exceeded") for runs that died without
    /// the SDK reporting a terminal status, so the failure is not silent in the API.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Latest failed step's structured error, batched into list results.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "errorSummary"
    )]
    pub error_summary: Option<crate::api::dto::operations::OperationErrorSummary>,
    #[serde(rename = "workflowId")]
    pub workflow_id: String,
    /// Workflow name (populated when listing all executions)
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "workflowName")]
    pub workflow_name: Option<String>,
    pub inputs: InstanceInputs,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outputs: Option<Value>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(rename = "usedVersion")]
    pub used_version: i32,
    #[serde(default)]
    pub steps: Vec<WorkflowStepDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "executionDurationSeconds")]
    pub execution_duration_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "maxMemoryMb")]
    pub max_memory_mb: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "queueDurationSeconds")]
    pub queue_duration_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "processingOverheadSeconds")]
    pub processing_overhead_seconds: Option<f64>,
    /// Whether this execution has pending human input requests (AI Agent waiting for signal)
    #[serde(default, rename = "hasPendingInput")]
    pub has_pending_input: bool,
    /// The run's published state, as its SetState steps wrote it (declared by
    /// the workflow's `stateSchema`). Query lists return only explicitly selected fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
    /// When the published state last changed (RFC 3339).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "stateUpdatedAt"
    )]
    pub state_updated_at: Option<String>,
    /// What the run's guest wrote to stdout and stderr, as its runner captured
    /// it (the first capture is kept). Only on a single execution's detail;
    /// absent when the runner keeps no capture, as for a durable embedded run.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "guestOutput"
    )]
    pub guest_output: Option<String>,
    /// Workflow version number (alias for `usedVersion` on `RunDetail`).
    #[serde(default)]
    pub version: Option<i32>,
    /// Space ID containing the workflow, if assigned.
    #[serde(default, rename = "spaceId")]
    pub space_id: Option<String>,
    /// Space path below top-level dimension (`""` when directly inside the top space).
    #[serde(default, rename = "spacePath")]
    pub space_path: Option<String>,
    /// Trigger / initiator kind (`manual`, `schedule`, `webhook`, `child_run`, `sample`, `unknown`).
    #[serde(default, rename = "startedBy")]
    pub started_by: Option<String>,
    /// The person who asked for the run (their subject), when one did.
    #[serde(
        default,
        rename = "startedByUser",
        skip_serializing_if = "Option::is_none"
    )]
    pub started_by_user: Option<String>,
    /// UTC timestamp when execution actually started running (falls back to creation time when queued).
    #[serde(default, rename = "startedAt")]
    pub started_at: Option<String>,
    /// UTC timestamp when the run was initiated.
    #[serde(default, rename = "startedByAt")]
    pub started_by_at: Option<String>,
    /// Wall-clock duration in milliseconds (`null` while the run is live).
    #[serde(default, rename = "durationMs")]
    pub duration_ms: Option<i64>,
    /// Human-readable status subtitle (failure error, wait reason, pause note, etc.).
    #[serde(default, rename = "statusText")]
    pub status_text: Option<String>,
    /// Currently open human decision request ID, if waiting on a signal/decision.
    #[serde(default, rename = "decisionId")]
    pub decision_id: Option<String>,
    /// 1-based number of the step that failed when `status == "failed"`.
    #[serde(default, rename = "failedStep")]
    pub failed_step: Option<i32>,
    /// UTC timestamp of the most recent manual retry-from-step, if any.
    #[serde(default, rename = "retriedAt")]
    pub retried_at: Option<String>,
    /// 1-based step number requested on the most recent manual retry-from-step, if any.
    #[serde(default, rename = "retriedFromStep")]
    pub retried_from_step: Option<i32>,
}

/// Request body for `POST /api/runtime/workflows/instances/{instanceId}/retry`.
#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RetryInstanceRequest {
    /// 1-based step number (from `GET .../steps`) from which to resume execution.
    pub from_step: i32,
}

#[allow(dead_code)]
#[derive(Debug, Serialize, Deserialize, ToSchema, Clone)]
pub struct InstanceInputs {
    #[serde(default)]
    pub data: Value,
    #[serde(default)]
    pub variables: Value,
}

#[allow(dead_code)]
impl InstanceInputs {
    /// Create from flat JSON object (split or keep as data)
    pub fn from_value(value: Value) -> Self {
        Self {
            data: value,
            variables: Value::Object(serde_json::Map::new()),
        }
    }
}

#[allow(dead_code)]
#[derive(Debug, Serialize, Deserialize, ToSchema, Clone)]
pub struct WorkflowStepDto {
    pub id: String,
    pub created: String,
    pub updated: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "executionTime")]
    pub execution_time: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "executionTimeout")]
    pub execution_timeout: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "maxDepth")]
    pub max_depth: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "nextStepId")]
    pub next_step_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "workflowInstanceId")]
    pub workflow_instance_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "connectionDataId")]
    pub connection_data_id: Option<String>,
    // Note: Steps still use simplified state/status for backward compatibility
    // These are not stored in DB, only computed for API response
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "inputMapping")]
    pub input_mapping: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inputs: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outputs: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "stepType")]
    pub step_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "stepName")]
    pub step_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "stepLabel")]
    pub step_label: Option<String>,
    #[serde(default)]
    #[serde(rename = "subInstances")]
    pub sub_instances: Vec<String>,
}

// ============================================================================
// Checkpoint DTOs
// ============================================================================

/// One row of a checkpoint page.
#[allow(dead_code)]
#[derive(Serialize, Deserialize, ToSchema, Clone)]
pub struct CheckpointMetadataDto {
    /// Position in the full ordered list, not within this page: with
    /// `size=20`, `page=2` starts at `seq` 40.
    ///
    /// Derived from the offset that was asked for rather than from the row
    /// itself, so it identifies a row only within one request. Checkpoints
    /// written or removed between two requests shift the list under the
    /// offset, and a row can then repeat or be missed across pages — a
    /// property of offset pagination, not of this field.
    pub seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "stepId")]
    pub step_id: Option<String>,
    pub operation: String,
    #[serde(rename = "resultType")]
    pub result_type: String,
    #[serde(rename = "resultSize")]
    pub result_size: u64,
}

#[allow(dead_code)]
#[derive(Serialize, Deserialize, ToSchema)]
pub struct ListCheckpointsResponse {
    pub success: bool,
    #[serde(rename = "instanceId")]
    pub instance_id: String,
    pub checkpoints: Vec<CheckpointMetadataDto>,
    #[serde(rename = "totalCount")]
    pub total_count: usize,
    pub page: i32,
    pub size: i32,
    #[serde(rename = "totalPages")]
    pub total_pages: i32,
}

// ============================================================================
// Pagination DTOs
// ============================================================================

/// Paginated response for workflow listings (matches Spring Boot Page format)
#[derive(Serialize, Deserialize, ToSchema)]
pub struct PageWorkflowDto {
    pub content: Vec<WorkflowDto>,
    #[serde(rename = "totalPages")]
    pub total_pages: i32,
    #[serde(rename = "totalElements")]
    pub total_elements: i64,
    pub size: i32,
    /// Current page number (0-based)
    pub number: i32,
    pub first: bool,
    pub last: bool,
    #[serde(rename = "numberOfElements")]
    pub number_of_elements: i32,
}

impl PageWorkflowDto {
    /// Create a new paginated workflow response
    ///
    /// # Arguments
    /// * `content` - The workflows for this page
    /// * `total_elements` - Total number of workflows across all pages
    /// * `page` - Current page number (0-based, as requested)
    /// * `size` - Page size
    pub fn new(content: Vec<WorkflowDto>, total_elements: i64, page: i32, size: i32) -> Self {
        let total_pages = if total_elements == 0 {
            0
        } else {
            ((total_elements as f64) / (size as f64)).ceil() as i32
        };
        // Echoes the requested page so `number + 1` is the next page.
        let number = page.max(0);
        let number_of_elements = content.len() as i32;

        Self {
            content,
            total_pages,
            total_elements,
            size,
            number,
            first: number == 0,
            last: number >= total_pages - 1 || total_pages == 0,
            number_of_elements,
        }
    }
}

#[allow(dead_code)]
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct LegacyWorkflowInstanceDto {
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "runLabel")]
    pub run_label: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "parentInstanceId"
    )]
    pub parent_instance_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "completedAt"
    )]
    pub completed_at: Option<String>,
    pub id: String,
    pub created: String,
    pub updated: String,
    /// Legacy execution status (`queued`, `compiling`, `running`, `suspended`, `completed`, `failed`, `timeout`, `cancelled`)
    pub status: ExecutionStatus,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "suspensionReason"
    )]
    pub suspension_reason: Option<crate::types::SuspensionReason>,
    #[serde(default, rename = "executionPhase")]
    pub execution_phase: Option<crate::types::ExecutionPhase>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "waitingFor"
    )]
    #[schema(value_type = Option<Object>)]
    pub waiting_for: Option<runtara_environment::launch_queue::LabelWait>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "terminationType")]
    pub termination_type: Option<TerminationType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "errorSummary"
    )]
    pub error_summary: Option<crate::api::dto::operations::OperationErrorSummary>,
    #[serde(rename = "workflowId")]
    pub workflow_id: String,
    #[serde(skip_serializing_if = "Option::is_none", rename = "workflowName")]
    pub workflow_name: Option<String>,
    pub inputs: InstanceInputs,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outputs: Option<Value>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(rename = "usedVersion")]
    pub used_version: i32,
    #[serde(default)]
    pub steps: Vec<WorkflowStepDto>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        rename = "executionDurationSeconds"
    )]
    pub execution_duration_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "maxMemoryMb")]
    pub max_memory_mb: Option<f64>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        rename = "queueDurationSeconds"
    )]
    pub queue_duration_seconds: Option<f64>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        rename = "processingOverheadSeconds"
    )]
    pub processing_overhead_seconds: Option<f64>,
    #[serde(default, rename = "hasPendingInput")]
    pub has_pending_input: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "stateUpdatedAt"
    )]
    pub state_updated_at: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "guestOutput"
    )]
    pub guest_output: Option<String>,
}

#[allow(dead_code)]
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PageWorkflowInstanceHistoryDto {
    #[schema(value_type = Vec<LegacyWorkflowInstanceDto>)]
    pub content: Vec<WorkflowInstanceDto>,
    #[serde(rename = "totalPages")]
    pub total_pages: i32,
    #[serde(rename = "totalElements")]
    pub total_elements: i64,
    pub size: i32,
    pub number: i32,
    pub first: bool,
    pub last: bool,
    #[serde(rename = "numberOfElements")]
    pub number_of_elements: i32,
}

// ============================================================================
// Compilation DTOs
// ============================================================================

#[allow(dead_code)]
#[derive(Serialize, Deserialize, ToSchema)]
pub struct CompileWorkflowResponse {
    pub success: bool,
    pub message: String,
    #[serde(rename = "workflowId")]
    pub workflow_id: String,
    pub version: String,
    #[serde(rename = "translatedPath")]
    pub translated_path: String,
    #[serde(rename = "binarySize")]
    pub binary_size: usize,
    #[serde(rename = "binaryChecksum")]
    pub binary_checksum: String,
    pub timestamp: String,
}

// ============================================================================
// Execution DTOs
// ============================================================================

/// The run label an authenticated synchronous run may be given. Public
/// endpoints refuse one (`refused_publicly`).
#[derive(Debug, Default, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RunLabelQuery {
    /// Exact immutable reference: 1–1024 printable ASCII bytes, not all spaces.
    #[serde(default, rename = "runLabel")]
    pub run_label: Option<String>,
}

impl RunLabelQuery {
    /// The answer a public endpoint (a webhook, the synchronous trigger)
    /// gives a run label: what anyone may send does not name a record.
    pub fn refused_publicly() -> (axum::http::StatusCode, axum::Json<serde_json::Value>) {
        (
            axum::http::StatusCode::BAD_REQUEST,
            axum::Json(serde_json::json!({
                "success": false,
                "error": "public endpoints do not take a run label: start a labelled run with the execute API, MCP, or a workflow step (control:start)"
            })),
        )
    }
}

#[allow(dead_code)]
#[derive(Serialize, Deserialize, ToSchema)]
pub struct ExecuteWorkflowRequest {
    /// Immutable optional execution reference, validated at start.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "runLabel")]
    pub run_label: Option<String>,

    pub inputs: Value,

    /// When true, enables debug mode: execution pauses at steps with breakpoints.
    /// Use the resume endpoint to continue execution to the next breakpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug: Option<bool>,
}

#[allow(dead_code)]
#[derive(Serialize, Deserialize, ToSchema)]
pub struct UpdateTrackEventsRequest {
    /// Enable or disable step-event tracking for this workflow version
    #[serde(rename = "trackEvents")]
    pub track_events: bool,
}

#[allow(dead_code)]
#[derive(Serialize, Deserialize, ToSchema)]
pub struct ExecuteWorkflowResponse {
    #[serde(rename = "instanceId")]
    pub instance_id: String,
    pub status: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReplayInstanceResponse {
    pub instance_id: String,
    pub status: String,
    pub workflow_id: String,
    pub version: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum InstanceCommandEffect {
    Requested,
    Applied,
    Unchanged,
    AlreadyTerminal,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct InstanceCommandOutcomeDto {
    pub outcome: InstanceCommandEffect,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize, ToSchema)]
pub struct ListInstancesQuery {
    #[serde(default)]
    pub page: Option<i32>,
    #[serde(default)]
    pub size: Option<i32>,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize, ToSchema)]
pub struct ListCheckpointsQuery {
    #[serde(default)]
    pub page: Option<i32>,
    #[serde(default)]
    pub size: Option<i32>,
}

// ============================================================================
// Metadata DTOs
// ============================================================================

/// Step type information
#[allow(dead_code)]
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct StepTypeInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    pub category: String,
}

/// Response for listing all step types
#[allow(dead_code)]
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ListStepTypesResponse {
    pub step_types: Vec<StepTypeInfo>,
}

/// Execution event for step subinstances
#[allow(dead_code)]
#[derive(Debug, Serialize, ToSchema)]
pub struct StepEventDto {
    #[serde(rename = "eventId")]
    pub event_id: i64,
    #[serde(rename = "eventType")]
    pub event_type: String,
    #[serde(rename = "eventData")]
    pub event_data: Value,
    pub timestamp: String,
}

/// Response for step subinstances query
#[allow(dead_code)]
#[derive(Debug, Serialize, ToSchema)]
pub struct StepSubinstancesResponse {
    pub success: bool,
    #[serde(rename = "instanceId")]
    pub instance_id: String,
    #[serde(rename = "stepId")]
    pub step_id: String,
    pub subinstances: Vec<StepEventDto>,
    pub count: usize,
    pub timestamp: String,
}

// ============================================================================
// Step Events DTOs (Debug Mode)
// ============================================================================

/// Individual step execution event
#[allow(dead_code)]
#[derive(Debug, Serialize, ToSchema)]
pub struct StepEvent {
    /// Execution sequence number (0-indexed)
    pub sequence: i64,
    /// Step identifier from workflow definition
    #[serde(rename = "stepId")]
    pub step_id: String,
    /// Step type (Agent, Conditional, Split, etc.)
    #[serde(rename = "stepType")]
    pub step_type: String,
    /// Start time (Unix milliseconds)
    #[serde(rename = "timestampMs")]
    pub timestamp_ms: i64,
    /// Execution duration in milliseconds
    #[serde(rename = "durationMs")]
    pub duration_ms: Option<i64>,
    /// Step status: "running", "completed", "failed"
    pub status: String,
    /// Step inputs (JSON string, truncated at 100KB)
    pub inputs: String,
    /// Step outputs (JSON string, truncated at 100KB)
    pub outputs: String,
    /// Error message (only present if status is "failed")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Step events data container
#[allow(dead_code)]
#[derive(Debug, Serialize, ToSchema)]
pub struct StepEventsData {
    #[serde(rename = "workflowId")]
    pub workflow_id: String,
    #[serde(rename = "instanceId")]
    pub instance_id: String,
    pub events: Vec<StepEvent>,
    pub count: usize,
}

/// Response for get step events endpoint
#[allow(dead_code)]
#[derive(Debug, Serialize, ToSchema)]
pub struct GetStepEventsResponse {
    pub success: bool,
    pub message: String,
    pub data: StepEventsData,
}

// ============================================================================
// Workflow Dependencies DTOs
// ============================================================================

/// Workflow dependency record
#[allow(dead_code)]
#[derive(Debug, Serialize, Deserialize, ToSchema, Clone)]
pub struct WorkflowDependency {
    #[serde(rename = "parentVersion")]
    pub parent_version: i32,
    #[serde(rename = "childWorkflowId")]
    pub child_workflow_id: String,
    #[serde(rename = "childVersionRequested")]
    pub child_version_requested: String,
    #[serde(rename = "childVersionResolved")]
    pub child_version_resolved: i32,
    #[serde(rename = "stepId")]
    pub step_id: String,
}

/// Workflow dependent record (parent that depends on this workflow)
#[allow(dead_code)]
#[derive(Debug, Serialize, Deserialize, ToSchema, Clone)]
pub struct WorkflowDependent {
    #[serde(rename = "parentWorkflowId")]
    pub parent_workflow_id: String,
    #[serde(rename = "parentVersion")]
    pub parent_version: i32,
    #[serde(rename = "childVersionResolved")]
    pub child_version_resolved: i32,
    #[serde(rename = "stepId")]
    pub step_id: String,
}

/// Response for get dependencies endpoint
#[allow(dead_code)]
#[derive(Debug, Serialize, ToSchema)]
pub struct GetDependenciesResponse {
    pub success: bool,
    pub dependencies: Vec<WorkflowDependency>,
}

/// Response for get dependents endpoint
#[allow(dead_code)]
#[derive(Debug, Serialize, ToSchema)]
pub struct GetDependentsResponse {
    pub success: bool,
    pub dependents: Vec<WorkflowDependent>,
}

// ============================================================================
// Schema DTOs
// ============================================================================
// Version Schemas DTOs
// ============================================================================

/// Response containing schemas from a specific workflow version's execution graph
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct VersionSchemasResponse {
    /// Input schema definition from the execution graph
    pub input_schema: Value,
    /// Output schema definition from the execution graph
    pub output_schema: Value,
    /// State schema definition from the execution graph: the typed state a
    /// run exposes. `{}` when the version declares none.
    pub state_schema: Value,
    /// Variables defined in the execution graph
    pub variables: Value,
}

impl VersionSchemasResponse {
    /// Extract the schemas and variables from a stored version definition
    /// (the execution graph JSON). A missing input or output schema is
    /// `null`, a missing state schema `{}`, and missing variables `[]`.
    pub fn from_definition(execution_graph: &Value) -> Self {
        Self {
            input_schema: execution_graph
                .get("inputSchema")
                .cloned()
                .unwrap_or(Value::Null),
            output_schema: execution_graph
                .get("outputSchema")
                .cloned()
                .unwrap_or(Value::Null),
            state_schema: state_schema_from_definition(execution_graph),
            variables: execution_graph
                .get("variables")
                .cloned()
                .unwrap_or(Value::Array(vec![])),
        }
    }
}

/// The `stateSchema` of a stored version definition, or `{}` when absent.
pub fn state_schema_from_definition(execution_graph: &Value) -> Value {
    execution_graph
        .get("stateSchema")
        .filter(|schema| !schema.is_null())
        .cloned()
        .unwrap_or_else(empty_schema)
}

fn empty_schema() -> Value {
    Value::Object(serde_json::Map::new())
}

// ============================================================================
// Folder/Path DTOs
// ============================================================================

/// Request to move a workflow to a different folder
#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MoveWorkflowRequest {
    /// Target folder path (e.g., "/Sales/Shopify/")
    /// Must start and end with "/"
    pub path: String,
}

/// Request to change where a workflow sits: its space, and its tags (spaces of the other
/// dimensions). An absent field is left as it is; `tags` replaces the whole set.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateWorkflowPlacementRequest {
    #[serde(default)]
    pub space_id: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
}

/// Request to rename a folder (updates all workflows in that folder and subfolders)
#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RenameFolderRequest {
    /// Current folder path (e.g., "/Sales/")
    pub old_path: String,
    /// New folder path (e.g., "/Revenue/")
    pub new_path: String,
}

/// Workflows held directly at one folder path
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FolderWorkflowCount {
    /// Folder path (e.g., "/Sales/")
    pub path: String,
    /// Workflows whose `path` is exactly this folder — not including subfolders.
    /// Callers wanting a recursive total sum every entry whose path starts with
    /// this one.
    pub workflow_count: i64,
}

/// Response for listing folders
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FoldersResponse {
    /// List of distinct folder paths
    pub folders: Vec<String>,
    /// Per-path workflow counts, so callers do not have to page the whole
    /// tenant (or issue a request per folder) just to show how full a folder is
    pub counts: Vec<FolderWorkflowCount>,
}

/// Response for move workflow operation
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MoveWorkflowResponse {
    pub success: bool,
    #[serde(rename = "workflowId")]
    pub workflow_id: String,
    pub path: String,
}

/// Response for rename folder operation
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RenameFolderResponse {
    pub success: bool,
    #[serde(rename = "oldPath")]
    pub old_path: String,
    #[serde(rename = "newPath")]
    pub new_path: String,
    /// Number of workflows updated
    #[serde(rename = "workflowsUpdated")]
    pub workflows_updated: u64,
}

// ============================================================================
// Tests
// ============================================================================

fn default_memory_mb() -> u32 {
    crate::types::DEFAULT_MEMORY_MB
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_workflows::validation::ValidationError;
    use serde_json::json;

    fn owner_state_schema() -> Value {
        json!({
            "order":    { "type": "string", "label": "Order" },
            "customer": { "type": "string", "label": "Customer" },
            "amount":   { "type": "number", "label": "Amount", "format": "currency" },
            "stage":    {
                "type": "string",
                "label": "Stage",
                "enum": ["received", "credit_check", "approval", "fulfilment", "delivered"]
            },
            "dueAt":    { "type": "string", "format": "datetime", "label": "Due" }
        })
    }

    #[test]
    fn version_schemas_carry_the_state_schema() {
        let definition = json!({
            "name": "Orders",
            "steps": {},
            "entryPoint": "finish",
            "inputSchema": { "order": { "type": "string", "required": true } },
            "outputSchema": { "ok": { "type": "boolean" } },
            "stateSchema": owner_state_schema(),
            "variables": { "region": { "type": "string", "value": "eu" } }
        });

        let schemas = VersionSchemasResponse::from_definition(&definition);
        assert_eq!(schemas.state_schema, owner_state_schema());
        assert_eq!(schemas.input_schema, definition["inputSchema"]);
        assert_eq!(schemas.output_schema, definition["outputSchema"]);
        assert_eq!(schemas.variables, definition["variables"]);

        let wire = serde_json::to_value(&schemas).unwrap();
        assert_eq!(wire["stateSchema"]["amount"]["format"], "currency");
        assert_eq!(wire["stateSchema"]["dueAt"]["label"], "Due");
    }

    #[test]
    fn version_schemas_default_a_missing_state_schema_to_empty() {
        let schemas = VersionSchemasResponse::from_definition(&json!({ "steps": {} }));
        assert_eq!(schemas.state_schema, json!({}));
        assert_eq!(schemas.input_schema, Value::Null);
        assert_eq!(schemas.output_schema, Value::Null);
        assert_eq!(schemas.variables, json!([]));
        assert_eq!(
            state_schema_from_definition(&json!({ "stateSchema": null })),
            json!({})
        );
    }

    #[test]
    fn workflow_dto_serializes_state_schema_and_defaults_when_absent() {
        let mut wire = json!({
            "id": "wf", "created": "c", "updated": "u",
            "name": "Orders", "description": "",
            "executionGraph": { "stateSchema": owner_state_schema() },
            "inputSchema": {}, "outputSchema": {},
            "stateSchema": owner_state_schema(),
            "currentVersionNumber": 1, "lastVersionNumber": 1
        });
        let dto: WorkflowDto = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(dto.state_schema, owner_state_schema());
        let out = serde_json::to_value(&dto).unwrap();
        assert_eq!(out["stateSchema"], owner_state_schema());

        wire.as_object_mut().unwrap().remove("stateSchema");
        let dto: WorkflowDto = serde_json::from_value(wire).unwrap();
        assert_eq!(dto.state_schema, json!({}));
        assert_eq!(
            serde_json::to_value(&dto).unwrap()["stateSchema"],
            json!({})
        );
    }

    #[test]
    fn step_id_mismatch_maps_to_the_authored_key_and_id_field() {
        let dto = ValidationErrorDto::from_runtara_error(&ValidationError::StepIdMismatch {
            graph_path: "/steps/loop/subgraph".into(),
            step_key: "finish".into(),
            step_id: "wrong".into(),
        });
        assert_eq!(dto.code, "E130");
        assert_eq!(dto.step_id.as_deref(), Some("finish"));
        assert_eq!(dto.field_name.as_deref(), Some("id"));
        assert!(dto.message.contains("/steps/loop/subgraph"));
        assert!(dto.message.contains("wrong"));
        assert!(dto.message.contains("finish"));
    }

    #[test]
    fn retry_count_overflow_maps_to_a_stable_save_error() {
        let dto = ValidationErrorDto::from_runtara_error(&ValidationError::RetryCountOverflow {
            step_id: "call".into(),
            max_retries: u32::MAX,
        });
        assert_eq!(dto.code, "E129");
        assert_eq!(dto.step_id.as_deref(), Some("call"));
        assert_eq!(dto.field_name.as_deref(), Some("maxRetries"));
        assert!(dto.message.contains("4294967294"));
        assert!(dto.message.contains("4294967295"));
    }

    #[test]
    fn operation_scoped_errors_map_to_their_step_and_field() {
        let cases = [
            (
                ValidationError::SuspendingCapabilityNotDurable {
                    step_id: "pause".into(),
                    capability: "waiter:pause".into(),
                    child_workflow_id: None,
                },
                "E028",
                Some("durable"),
            ),
            (
                ValidationError::SuspendingCapabilityMissingTimeout {
                    step_id: "pause".into(),
                    capability: "waiter:pause".into(),
                },
                "E029",
                Some("timeout"),
            ),
            (
                ValidationError::SuspendingCapabilityUnsupportedContext {
                    step_id: "pause".into(),
                    capability: "waiter:pause".into(),
                    context: "on-wait".into(),
                    child_workflow_id: None,
                },
                "E131",
                None,
            ),
            (
                ValidationError::ControlCapabilityUnsupportedContext {
                    step_id: "pause".into(),
                    capability: "control:get".into(),
                    context: "ai-agent-tool".into(),
                    child_workflow_id: Some("child".into()),
                },
                "E132",
                None,
            ),
        ];
        for (error, code, field) in cases {
            let dto = ValidationErrorDto::from_runtara_error(&error);
            assert_eq!(dto.code, code);
            assert_eq!(dto.step_id.as_deref(), Some("pause"));
            assert_eq!(dto.field_name.as_deref(), field);
            assert!(
                dto.message.starts_with(&format!("[{code}]")),
                "{}",
                dto.message
            );
        }
    }

    #[test]
    fn test_note_extraction_with_missing_ids() {
        let execution_graph = json!({
            "name": "Test",
            "steps": {},
            "notes": [
                {
                    "id": "",
                    "content": "Note without ID",
                    "x": 100.5,
                    "y": 200.0,
                    "metadata": {"color": "yellow"}
                },
                {
                    "id": "existing-uuid",
                    "content": "Note with ID",
                    "x": 300.0,
                    "y": 400.0,
                    "metadata": {}
                }
            ]
        });

        let notes = Note::extract_from_execution_graph(&execution_graph);

        assert_eq!(notes.len(), 2);
        assert!(
            !notes[0].id.is_empty(),
            "First note should have generated ID"
        );
        assert_eq!(
            notes[1].id, "existing-uuid",
            "Second note should preserve existing ID"
        );
        assert_eq!(notes[0].x, 100.5);
        assert_eq!(notes[0].y, 200.0);
    }

    #[test]
    fn test_note_extraction_no_notes() {
        let execution_graph = json!({
            "name": "Test",
            "steps": {}
        });

        let notes = Note::extract_from_execution_graph(&execution_graph);
        assert_eq!(
            notes.len(),
            0,
            "Should return empty vector when no notes field"
        );
    }

    #[test]
    fn test_note_ensure_id() {
        let note_without_id = Note {
            id: "".to_string(),
            content: "Test".to_string(),
            user_id: None,
            x: 0.0,
            y: 0.0,
            metadata: json!({}),
        };

        let note_with_id = note_without_id.ensure_id();
        assert!(
            !note_with_id.id.is_empty(),
            "Should generate ID for empty string"
        );
        assert!(note_with_id.id.len() >= 32, "ID should be UUID format");
    }

    #[test]
    fn test_note_serialization() {
        let note = Note {
            id: "test-uuid".to_string(),
            content: "Test note".to_string(),
            user_id: Some("user-123".to_string()),
            x: 150.5,
            y: 250.0,
            metadata: json!({"color": "blue", "fontSize": 14}),
        };

        let serialized = serde_json::to_value(&note).unwrap();

        assert_eq!(serialized["id"], "test-uuid");
        assert_eq!(serialized["content"], "Test note");
        assert_eq!(serialized["userId"], "user-123"); // Check camelCase
        assert_eq!(serialized["x"], 150.5);
        assert_eq!(serialized["y"], 250.0);
    }

    #[test]
    fn test_note_deserialization_with_optional_fields() {
        let json_value = json!({
            "id": "uuid-123",
            "content": "Test",
            "x": 10.0,
            "y": 20.0
        });

        let note: Note = serde_json::from_value(json_value).unwrap();

        assert_eq!(note.id, "uuid-123");
        assert_eq!(note.content, "Test");
        assert_eq!(note.user_id, None);
        assert_eq!(note.x, 10.0);
        assert_eq!(note.y, 20.0);
        // metadata defaults to empty object
    }

    // =========================================================================
    // validate_workflow_inputs() tests
    // =========================================================================

    #[test]
    fn test_validate_workflow_inputs_valid_full_format() {
        // Valid: {"data": {...}, "variables": {...}}
        let input = json!({
            "data": {"foo": "bar"},
            "variables": {"var1": "value1"}
        });

        let result = validate_workflow_inputs(input).unwrap();

        assert_eq!(result["data"]["foo"], "bar");
        assert_eq!(result["variables"]["var1"], "value1");
    }

    #[test]
    fn test_validate_workflow_inputs_adds_missing_variables() {
        // Valid: {"data": {...}} - variables will be added
        let input = json!({
            "data": {"foo": "bar"}
        });

        let result = validate_workflow_inputs(input).unwrap();

        assert_eq!(result["data"]["foo"], "bar");
        assert!(result["variables"].is_object());
        assert!(result["variables"].as_object().unwrap().is_empty());
    }

    #[test]
    fn test_validate_workflow_inputs_data_can_be_null() {
        // Valid: {"data": null}
        let input = json!({
            "data": null
        });

        let result = validate_workflow_inputs(input).unwrap();

        assert!(result["data"].is_null());
        assert!(result["variables"].is_object());
    }

    #[test]
    fn test_validate_workflow_inputs_data_can_be_array() {
        // Valid: {"data": [1, 2, 3]}
        let input = json!({
            "data": [1, 2, 3]
        });

        let result = validate_workflow_inputs(input).unwrap();

        assert!(result["data"].is_array());
        assert_eq!(result["data"][0], 1);
    }

    #[test]
    fn test_validate_workflow_inputs_rejects_flat_object() {
        // Invalid: {"foo": "bar"} - missing "data" key
        let input = json!({"foo": "bar", "count": 42});

        let err = validate_workflow_inputs(input).unwrap_err();

        assert!(err.message.contains("data"));
    }

    #[test]
    fn test_validate_workflow_inputs_rejects_array() {
        // Invalid: [1, 2, 3] - not an object
        let input = json!([1, 2, 3]);

        let err = validate_workflow_inputs(input).unwrap_err();

        assert!(err.message.contains("object"));
    }

    #[test]
    fn test_validate_workflow_inputs_rejects_null() {
        // Invalid: null - not an object
        let input = json!(null);

        let err = validate_workflow_inputs(input).unwrap_err();

        assert!(err.message.contains("object"));
    }

    #[test]
    fn test_validate_workflow_inputs_rejects_string() {
        // Invalid: "hello" - not an object
        let input = json!("hello");

        let err = validate_workflow_inputs(input).unwrap_err();

        assert!(err.message.contains("object"));
    }

    #[test]
    fn test_validate_workflow_inputs_rejects_empty_object() {
        // Invalid: {} - missing "data" key
        let input = json!({});

        let err = validate_workflow_inputs(input).unwrap_err();

        assert!(err.message.contains("data"));
    }

    #[test]
    fn test_validate_workflow_inputs_rejects_nested_data_without_top_level() {
        // Invalid: {"request": {"data": "x"}} - no top-level "data" key
        let input = json!({
            "request": {
                "data": "nested value"
            }
        });

        let err = validate_workflow_inputs(input).unwrap_err();

        assert!(err.message.contains("data"));
    }

    /// `number` has to echo the page that was asked for, otherwise a client
    /// advancing with `number + 1` re-requests the page it just read. The
    /// workflow list used to report `page - 1` here while reading `page` as
    /// 1-based, which is exactly that loop.
    #[test]
    fn page_number_round_trips_the_requested_page() {
        for page in 0..4 {
            let dto = PageWorkflowDto::new(vec![], 100, page, 20);
            assert_eq!(dto.number, page, "page {page} should echo back");
        }

        let first = PageWorkflowDto::new(vec![], 100, 0, 20);
        assert!(first.first);
        assert!(!first.last);

        // Negative pages clamp to the first page rather than a negative offset.
        assert_eq!(PageWorkflowDto::new(vec![], 100, -3, 20).number, 0);

        let last = PageWorkflowDto::new(vec![], 100, 4, 20);
        assert!(last.last);
        assert!(!last.first);
    }

    #[test]
    fn a_top_level_wait_makes_a_workflow_chattable() {
        let graph = json!({
            "entryPoint": "ask",
            "steps": {
                "ask": {
                    "stepType": "WaitForSignal",
                    "id": "ask",
                    "responseSchema": {"message": {"type": "string"}}
                },
                "finish": {"stepType": "Finish", "id": "finish"}
            }
        });
        assert!(graph_supports_chat(&graph));
    }

    #[test]
    fn a_wait_nested_in_a_subgraph_still_counts() {
        // Split/While bodies and onWait branches are inlined in the same
        // definition, so the recursion reaches them without naming each shape.
        let graph = json!({
            "entryPoint": "loop",
            "steps": {
                "loop": {
                    "stepType": "While",
                    "id": "loop",
                    "subgraph": {
                        "entryPoint": "ask",
                        "steps": {
                            "ask": {"stepType": "WaitForSignal", "id": "ask"}
                        }
                    }
                }
            }
        });
        assert!(graph_supports_chat(&graph));
    }

    #[test]
    fn a_wait_reached_as_an_ai_agent_tool_counts() {
        // The agent's tools are labelled edges onto ordinary steps, so the wait
        // is a peer of the agent rather than nested inside it.
        let graph = json!({
            "entryPoint": "agent",
            "steps": {
                "agent": {"stepType": "AiAgent", "id": "agent", "model": "claude"},
                "ask_user": {"stepType": "WaitForSignal", "id": "ask_user"}
            },
            "executionPlan": [
                {"fromStep": "agent", "toStep": "ask_user", "label": "tool:ask_user"}
            ]
        });
        assert!(graph_supports_chat(&graph));
    }

    #[test]
    fn a_workflow_that_never_waits_is_not_chattable() {
        // The Log-only shape from the deep test: it runs, it finishes, and it
        // never gives the session bridge a signal to hand the message to.
        let graph = json!({
            "entryPoint": "log",
            "steps": {
                "log": {"stepType": "Log", "id": "log", "message": "hello"},
                "call": {
                    "stepType": "Agent",
                    "id": "call",
                    "agentId": "http",
                    "capabilityId": "request"
                },
                "finish": {"stepType": "Finish", "id": "finish"}
            }
        });
        assert!(!graph_supports_chat(&graph));
    }

    #[test]
    fn empty_and_malformed_graphs_are_not_chattable() {
        assert!(!graph_supports_chat(&json!({})));
        assert!(!graph_supports_chat(&json!({"steps": {}})));
        assert!(!graph_supports_chat(&json!({"nonsense": true})));
        assert!(!graph_supports_chat(&json!(null)));
        assert!(!graph_supports_chat(&json!("WaitForSignal")));
    }

    #[test]
    fn deep_nesting_terminates_instead_of_overflowing() {
        // Build a graph nested past the depth ceiling; the answer degrades to
        // "no chat", but the walk must return rather than blow the stack.
        let mut graph = json!({"stepType": "WaitForSignal", "id": "deep"});
        for _ in 0..200 {
            graph = json!({"subgraph": graph});
        }
        assert!(!graph_supports_chat(&graph));
    }
}
